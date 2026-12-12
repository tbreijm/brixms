//! Injective canonical storage codecs for persisted network state (R0 Phase 2, M0).
//!
//! Version tag: [`STATE_CODEC_VERSION`] (`brix.world.state-value@3`).
//!
//! Unlike `Value::to_bytes` (Display-based, so `Int(1)` and `Str("1")` collide), every
//! encoding here is typed and injective: distinct values encode to distinct bytes, and the
//! decoders accept exactly the canonical encoding (minimal integers, strictly sorted field
//! names, no trailing bytes, normalized decimals, no negative-zero / non-finite floats).
//!
//! `DerivationId::digest()` is intentionally untouched: this is a *storage* codec only.

#![deny(unsafe_code)]

use std::collections::BTreeMap;
use std::fmt;

use brix_canon::{
    CanonDecode, CanonError, CanonReader, CanonWriter, Canonical, Decimal, Digest, FiniteF64,
};
use brix_lower::relation_dag::OperatorId;
use soc_core::calendar::Key;

use super::codec::TupleRecord;
use super::compact_deriv::CompactDeriv;
use super::network::{compute_candidate_calendar_key, CandidateEntry, IntermediateTuple, Value};
use super::types::WorldKey;

/// `@3` adds bounded nominal record/variant values. Scalar encodings are unchanged;
/// the network validity key includes this version, so older state is replayed before reuse.
pub const STATE_CODEC_VERSION: &str = "brix.world.state-value@3";

/// Failure decoding a persisted state value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateCodecError {
    /// Underlying canonical reader failure (EOF, non-minimal integer, bad length, bad UTF-8).
    Canon(CanonError),
    /// Bytes remained after a complete value.
    TrailingBytes,
    /// Unknown variant tag.
    UnknownTag(u64),
    /// Well-formed but not the canonical encoding of its value.
    NonCanonical(String),
}

impl fmt::Display for StateCodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Canon(e) => write!(f, "state codec: canonical read error: {e:?}"),
            Self::TrailingBytes => write!(f, "state codec: trailing bytes"),
            Self::UnknownTag(t) => write!(f, "state codec: unknown tag {t}"),
            Self::NonCanonical(m) => write!(f, "state codec: non-canonical encoding: {m}"),
        }
    }
}

impl std::error::Error for StateCodecError {}

impl From<CanonError> for StateCodecError {
    fn from(e: CanonError) -> Self {
        Self::Canon(e)
    }
}

type Res<T> = Result<T, StateCodecError>;

pub(super) fn noncanon<T>(msg: &str) -> Res<T> {
    Err(StateCodecError::NonCanonical(msg.to_string()))
}

pub(super) fn read_string(r: &mut CanonReader<'_>) -> Res<String> {
    let b = r.read_bytes()?;
    std::str::from_utf8(b)
        .map(str::to_owned)
        .map_err(|_| StateCodecError::Canon(CanonError::BadLength))
}

pub(super) fn read_digest(r: &mut CanonReader<'_>) -> Res<Digest> {
    let b = r.read_bytes()?;
    let arr: [u8; 32] = b
        .try_into()
        .map_err(|_| StateCodecError::Canon(CanonError::BadLength))?;
    Ok(Digest::from_bytes(arr))
}

fn finish<T>(r: &CanonReader<'_>, v: T) -> Res<T> {
    if r.is_empty() {
        Ok(v)
    } else {
        Err(StateCodecError::TrailingBytes)
    }
}

/// A type with an injective canonical storage encoding.
pub trait StateCodec: Sized {
    fn state_write(&self, w: &mut CanonWriter);
    fn state_read(r: &mut CanonReader<'_>) -> Res<Self>;

    fn state_bytes(&self) -> Vec<u8> {
        let mut w = CanonWriter::new();
        self.state_write(&mut w);
        w.finish()
    }

    /// Decode a complete value; trailing bytes are an error.
    fn state_from_bytes(bytes: &[u8]) -> Res<Self> {
        let mut r = CanonReader::new(bytes);
        let v = Self::state_read(&mut r)?;
        finish(&r, v)
    }
}

/// Adapter making any [`StateCodec`] type usable as a `TrieMap` key or value.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct St<T>(pub T);

impl<T: StateCodec> Canonical for St<T> {
    fn canon_write(&self, w: &mut CanonWriter) {
        self.0.state_write(w);
    }
}

impl<T: StateCodec> CanonDecode for St<T> {
    fn canon_read(r: &mut CanonReader<'_>) -> Result<Self, CanonError> {
        // Trie node decoding only surfaces `CanonError`; the typed cause is collapsed to
        // `BadLength` there and reported as `CorruptedNode` by the store.
        T::state_read(r).map(St).map_err(|e| match e {
            StateCodecError::Canon(c) => c,
            _ => CanonError::BadLength,
        })
    }
}

// ---------------------------------------------------------------------------
// Value
// ---------------------------------------------------------------------------

const V_NULL: u64 = 0;
const V_BOOL: u64 = 1;
const V_INT: u64 = 2;
const V_STR: u64 = 3;
const V_F64: u64 = 4;
const V_DECIMAL: u64 = 5;
const V_RECORD: u64 = 6;
const V_VARIANT: u64 = 7;
const V_LIST: u64 = 8;
/// Beta 1 native Date (append-only code 9; one canonical ISO string).
const V_DATE: u64 = 9;

// Match the structured settlement decoder's admission bounds. Charge depth on
// entry and child counts before allocation or iteration, including nested values.
//
// Alpha.8 recovery note (A9-1 / ADR-0047):
// In alpha.8, `state_write` already wrote valid `brix.world.state-value@3` canonical
// encodings for `collect` groups with > 256 members; cold open failed solely because
// `state_read` capped `Value::List` at `MAX_INPUT_CONTAINER_WIDTH` (256). Raising
// `VALUE_MAX_LIST_ELEMENTS` to `MAX_COLLECTION_ELEMENTS` (65,536) allows existing
// alpha.8 worlds within the admitted bound to open directly without rewriting state.
// Genuinely damaged state or worlds whose persisted derived cache is unreadable are
// never silently rewritten in place; they fail closed with `WorldError::CorruptState`
// and can be recovered into a separate destination directory by replaying verified
// journal batches (`WorldSession::replay_batches` / fresh `apply_batch`).
const VALUE_MAX_DEPTH: usize = brix_lower::input::MAX_INPUT_VALUE_DEPTH;
const VALUE_MAX_NODES: usize = brix_lower::input::MAX_WORLD_VALUE_NODES;
const VALUE_MAX_CHILDREN: usize = brix_lower::input::MAX_INPUT_CONTAINER_WIDTH;
const VALUE_MAX_LIST_ELEMENTS: usize = brix_lower::input::MAX_COLLECTION_ELEMENTS;

impl StateCodec for Value {
    fn state_write(&self, w: &mut CanonWriter) {
        match self {
            Value::List(items) => {
                w.write_uint(V_LIST);
                w.write_uint(items.len() as u64);
                for item in items {
                    item.state_write(w);
                }
            }
            Value::Null => w.write_uint(V_NULL),
            Value::Bool(b) => {
                w.write_uint(V_BOOL);
                w.write_bool(*b);
            }
            Value::Int(i) => {
                w.write_uint(V_INT);
                w.write_int(*i);
            }
            Value::Str(s) => {
                w.write_uint(V_STR);
                w.write_str(s);
            }
            Value::F64(f) => {
                w.write_uint(V_F64);
                w.write_uint(f.bits());
            }
            Value::Date(d) => {
                w.write_uint(V_DATE);
                w.write_str(&d.as_iso());
            }
            Value::Decimal(d) => {
                w.write_uint(V_DECIMAL);
                w.write_int128(d.unscaled());
                w.write_uint(u64::from(d.scale()));
            }
            Value::Record { nominal, fields } => {
                w.write_uint(V_RECORD);
                w.write_str(nominal);
                w.write_uint(fields.len() as u64);
                for (name, value) in fields {
                    w.write_str(name);
                    value.state_write(w);
                }
            }
            Value::Variant {
                nominal,
                variant,
                args,
            } => {
                w.write_uint(V_VARIANT);
                w.write_str(nominal);
                w.write_str(variant);
                w.write_uint(args.len() as u64);
                for value in args {
                    value.state_write(w);
                }
            }
        }
    }

    fn state_read(r: &mut CanonReader<'_>) -> Res<Self> {
        let mut remaining = VALUE_MAX_NODES;
        read_value(r, 0, &mut remaining)
    }
}

fn value_child_count(r: &mut CanonReader<'_>, max_children: usize, remaining: usize) -> Res<usize> {
    let count = usize::try_from(r.read_uint()?)
        .map_err(|_| StateCodecError::Canon(CanonError::BadLength))?;
    if count > max_children || count > remaining {
        return noncanon("structured value child count exceeds its decode budget");
    }
    Ok(count)
}

fn read_value(r: &mut CanonReader<'_>, depth: usize, remaining: &mut usize) -> Res<Value> {
    if depth >= VALUE_MAX_DEPTH || *remaining == 0 {
        return noncanon("structured value depth or node decode budget exhausted");
    }
    *remaining -= 1;
    match r.read_uint()? {
        V_LIST => {
            let count = value_child_count(r, VALUE_MAX_LIST_ELEMENTS, *remaining)?;
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                items.push(read_value(r, depth + 1, remaining)?);
            }
            Ok(Value::List(items))
        }
        V_NULL => Ok(Value::Null),
        V_BOOL => Ok(Value::Bool(r.read_bool()?)),
        V_INT => Ok(Value::Int(r.read_int()?)),
        V_STR => Ok(Value::Str(read_string(r)?)),
        V_F64 => {
            let bits = r.read_uint()?;
            let f = FiniteF64::from_bits(bits)
                .map_err(|_| StateCodecError::NonCanonical("non-finite f64".into()))?;
            if f.bits() != bits {
                return noncanon("f64 bits not normalized (negative zero)");
            }
            Ok(Value::F64(f))
        }
        V_DATE => {
            let text = read_string(r)?;
            brix_canon::Date::parse_iso(&text)
                .map(Value::Date)
                .map_err(|_| StateCodecError::NonCanonical("invalid or non-canonical date".into()))
        }
        V_DECIMAL => {
            let unscaled = r.read_int128()?;
            let scale = u8::try_from(r.read_uint()?)
                .map_err(|_| StateCodecError::Canon(CanonError::BadLength))?;
            let d = Decimal::new(unscaled, scale);
            if d.unscaled() != unscaled || d.scale() != scale {
                return noncanon("decimal not normalized");
            }
            Ok(Value::Decimal(d))
        }
        V_RECORD => {
            let nominal = read_string(r)?;
            let n = value_child_count(r, VALUE_MAX_CHILDREN, *remaining)?;
            let mut fields = BTreeMap::new();
            let mut previous: Option<String> = None;
            for _ in 0..n {
                let name = read_string(r)?;
                if previous.as_ref().is_some_and(|p| p >= &name) {
                    return noncanon("record fields are not strictly sorted");
                }
                previous = Some(name.clone());
                fields.insert(name, read_value(r, depth + 1, remaining)?);
            }
            Ok(Value::Record { nominal, fields })
        }
        V_VARIANT => {
            let nominal = read_string(r)?;
            let variant = read_string(r)?;
            let n = value_child_count(r, VALUE_MAX_CHILDREN, *remaining)?;
            let mut args = Vec::with_capacity(n);
            for _ in 0..n {
                args.push(read_value(r, depth + 1, remaining)?);
            }
            Ok(Value::Variant {
                nominal,
                variant,
                args,
            })
        }
        t => Err(StateCodecError::UnknownTag(t)),
    }
}

/// An ordered list of values (group keys, join keys).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct ValueList(pub Vec<Value>);

impl StateCodec for ValueList {
    fn state_write(&self, w: &mut CanonWriter) {
        w.write_uint(self.0.len() as u64);
        for v in &self.0 {
            v.state_write(w);
        }
    }
    fn state_read(r: &mut CanonReader<'_>) -> Res<Self> {
        let n = r.read_uint()?;
        let mut out = Vec::new();
        for _ in 0..n {
            out.push(Value::state_read(r)?);
        }
        Ok(ValueList(out))
    }
}

// ---------------------------------------------------------------------------
// Primitive adapters
// ---------------------------------------------------------------------------

impl StateCodec for () {
    fn state_write(&self, _w: &mut CanonWriter) {}
    fn state_read(_r: &mut CanonReader<'_>) -> Res<Self> {
        Ok(())
    }
}

impl StateCodec for u64 {
    fn state_write(&self, w: &mut CanonWriter) {
        w.write_uint(*self);
    }
    fn state_read(r: &mut CanonReader<'_>) -> Res<Self> {
        Ok(r.read_uint()?)
    }
}

impl StateCodec for String {
    fn state_write(&self, w: &mut CanonWriter) {
        w.write_str(self);
    }
    fn state_read(r: &mut CanonReader<'_>) -> Res<Self> {
        read_string(r)
    }
}

impl StateCodec for WorldKey {
    fn state_write(&self, w: &mut CanonWriter) {
        w.write_bytes(&self.0);
    }
    fn state_read(r: &mut CanonReader<'_>) -> Res<Self> {
        Ok(WorldKey(r.read_bytes()?.to_vec()))
    }
}

impl StateCodec for Digest {
    fn state_write(&self, w: &mut CanonWriter) {
        w.write_bytes(self.as_bytes());
    }
    fn state_read(r: &mut CanonReader<'_>) -> Res<Self> {
        read_digest(r)
    }
}

// ---------------------------------------------------------------------------
// Operator ids / JoinEntry
// ---------------------------------------------------------------------------

pub(super) fn read_op(r: &mut CanonReader<'_>) -> Res<OperatorId> {
    let n = usize::try_from(r.read_uint()?)
        .map_err(|_| StateCodecError::Canon(CanonError::BadLength))?;
    Ok(OperatorId(n))
}

/// Join-index entry: the matched tuple plus its compact derivation (keyed in the index by
/// the derivation's digest).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinEntry {
    pub tuple: IntermediateTuple,
    pub deriv: CompactDeriv,
}

impl StateCodec for JoinEntry {
    fn state_write(&self, w: &mut CanonWriter) {
        self.tuple.state_write(w);
        self.deriv.state_write(w);
    }
    fn state_read(r: &mut CanonReader<'_>) -> Res<Self> {
        let tuple = IntermediateTuple::state_read(r)?;
        let deriv = CompactDeriv::state_read(r)?;
        Ok(JoinEntry { tuple, deriv })
    }
}

// ---------------------------------------------------------------------------
// IntermediateTuple / TupleRecord
// ---------------------------------------------------------------------------

impl StateCodec for IntermediateTuple {
    fn state_write(&self, w: &mut CanonWriter) {
        w.write_uint(self.fields.len() as u64);
        for (k, v) in &self.fields {
            w.write_str(k);
            v.state_write(w);
        }
    }
    fn state_read(r: &mut CanonReader<'_>) -> Res<Self> {
        let n = r.read_uint()?;
        let mut fields = BTreeMap::new();
        let mut prev: Option<String> = None;
        for _ in 0..n {
            let name = read_string(r)?;
            if prev.as_ref().is_some_and(|p| *p >= name) {
                return noncanon("tuple fields not strictly sorted (unsorted or duplicate)");
            }
            let v = Value::state_read(r)?;
            prev = Some(name.clone());
            fields.insert(name, v);
        }
        Ok(IntermediateTuple { fields })
    }
}

impl StateCodec for TupleRecord {
    fn state_write(&self, w: &mut CanonWriter) {
        w.write_uint(self.fields.len() as u64);
        for (k, v) in &self.fields {
            w.write_str(k);
            w.write_bytes(v);
        }
    }
    fn state_read(r: &mut CanonReader<'_>) -> Res<Self> {
        let n = r.read_uint()?;
        let mut fields = BTreeMap::new();
        let mut prev: Option<String> = None;
        for _ in 0..n {
            let name = read_string(r)?;
            if prev.as_ref().is_some_and(|p| *p >= name) {
                return noncanon("record fields not strictly sorted (unsorted or duplicate)");
            }
            let v = r.read_bytes()?.to_vec();
            prev = Some(name.clone());
            fields.insert(name, v);
        }
        Ok(TupleRecord { fields })
    }
}

// ---------------------------------------------------------------------------
// SubRoot
// ---------------------------------------------------------------------------

/// Reference to a nested persisted collection: its trie root digest and entry count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SubRoot {
    pub root: Digest,
    pub len: u64,
}

impl SubRoot {
    /// The empty collection.
    pub fn empty() -> Self {
        Self {
            root: Digest::of(brix_canon::Domain::Value, b"brix:trie:empty:v1"),
            len: 0,
        }
    }
}

impl StateCodec for SubRoot {
    fn state_write(&self, w: &mut CanonWriter) {
        w.write_bytes(self.root.as_bytes());
        w.write_uint(self.len);
    }
    fn state_read(r: &mut CanonReader<'_>) -> Res<Self> {
        let root = read_digest(r)?;
        let len = r.read_uint()?;
        Ok(SubRoot { root, len })
    }
}

/// One support stored in a support index: identified by a digest; the inner set stores
/// `id -> Val` (`Val` is `()` when the id alone is enough).
pub trait SupportItem: StateCodec + Clone + PartialEq + fmt::Debug + 'static + Send + Sync {
    type Val: StateCodec + Clone + 'static + Send + Sync;
    fn id(&self) -> Digest;
    fn val(&self) -> Self::Val;
    fn from_parts(id: Digest, v: Self::Val) -> Self;
}

impl SupportItem for Digest {
    type Val = ();
    fn id(&self) -> Digest {
        *self
    }
    fn val(&self) {}
    fn from_parts(id: Digest, _: ()) -> Self {
        id
    }
}

impl SupportItem for CompactDeriv {
    type Val = CompactDeriv;
    fn id(&self) -> Digest {
        self.digest()
    }
    fn val(&self) -> CompactDeriv {
        self.clone()
    }
    fn from_parts(_: Digest, v: CompactDeriv) -> Self {
        v
    }
}

/// Outer value of a support index: a single support is stored inline, two or more as a
/// nested set. The representation is canonical: `Inline` iff exactly one support, `Sub`
/// (with `len >= 2`) otherwise, so a given support set always has one encoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SupportRef<I: SupportItem> {
    Inline(I),
    Sub(SubRoot),
}

impl<I: SupportItem> StateCodec for SupportRef<I> {
    fn state_write(&self, w: &mut CanonWriter) {
        match self {
            SupportRef::Inline(d) => {
                w.write_uint(0);
                d.state_write(w);
            }
            SupportRef::Sub(s) => {
                w.write_uint(1);
                s.state_write(w);
            }
        }
    }
    fn state_read(r: &mut CanonReader<'_>) -> Res<Self> {
        match r.read_uint()? {
            0 => Ok(SupportRef::Inline(I::state_read(r)?)),
            1 => {
                let s = SubRoot::state_read(r)?;
                if s.len < 2 {
                    return noncanon("support sub-set with fewer than two members");
                }
                Ok(SupportRef::Sub(s))
            }
            _ => noncanon("unknown support ref tag"),
        }
    }
}

// ---------------------------------------------------------------------------
// Decision keys / candidate frontier (stored form)
// ---------------------------------------------------------------------------

/// Key of a frontier bucket: one entity of one decide block.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FrontierKey {
    pub decide: String,
    pub entity: String,
}

impl FrontierKey {
    pub fn new(decide: &str, entity: &str) -> Self {
        Self {
            decide: decide.to_string(),
            entity: entity.to_string(),
        }
    }
}

impl StateCodec for FrontierKey {
    fn state_write(&self, w: &mut CanonWriter) {
        w.write_str(&self.decide);
        w.write_str(&self.entity);
    }
    fn state_read(r: &mut CanonReader<'_>) -> Res<Self> {
        Ok(Self {
            decide: read_string(r)?,
            entity: read_string(r)?,
        })
    }
}

/// Key of one candidate's support set: decide block, entity and candidate name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CandKey {
    pub decide: String,
    pub entity: String,
    pub candidate: String,
}

impl CandKey {
    pub fn new(decide: &str, entity: &str, candidate: &str) -> Self {
        Self {
            decide: decide.to_string(),
            entity: entity.to_string(),
            candidate: candidate.to_string(),
        }
    }
}

impl StateCodec for CandKey {
    fn state_write(&self, w: &mut CanonWriter) {
        w.write_str(&self.decide);
        w.write_str(&self.entity);
        w.write_str(&self.candidate);
    }
    fn state_read(r: &mut CanonReader<'_>) -> Res<Self> {
        Ok(Self {
            decide: read_string(r)?,
            entity: read_string(r)?,
            candidate: read_string(r)?,
        })
    }
}

/// Head of a [`CandidateEntry`]: everything but its identity (decide, entity, name, which
/// are the keys) and its supports. The calendar key is stored and re-checked against its
/// recomputation on every read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateHead {
    pub priority: u64,
    pub phase: u64,
    pub value: Value,
    pub calendar_key: Key,
}

impl CandidateHead {
    pub fn from_entry(entry: &CandidateEntry) -> Self {
        Self {
            priority: entry.priority,
            phase: entry.phase,
            value: entry.value.clone(),
            calendar_key: entry.calendar_key,
        }
    }

    /// Check the stored calendar key against the recomputed one.
    pub fn verify(&self, decide: &str, entity: &str, candidate: &str) -> Res<()> {
        let expect = compute_candidate_calendar_key(
            self.phase,
            self.priority,
            decide,
            entity,
            candidate,
            &self.value,
        );
        if expect != self.calendar_key {
            return noncanon("candidate calendar_key does not match recomputed key");
        }
        Ok(())
    }
}

impl StateCodec for CandidateHead {
    fn state_write(&self, w: &mut CanonWriter) {
        w.write_uint(self.priority);
        w.write_uint(self.phase);
        self.value.state_write(w);
        w.write_uint(self.calendar_key.phase);
        w.write_uint(self.calendar_key.priority);
        w.write_bytes(self.calendar_key.tiebreak.as_bytes());
    }
    fn state_read(r: &mut CanonReader<'_>) -> Res<Self> {
        let priority = r.read_uint()?;
        let phase = r.read_uint()?;
        let value = Value::state_read(r)?;
        let kphase = r.read_uint()?;
        let kprio = r.read_uint()?;
        let tiebreak = read_digest(r)?;
        Ok(Self {
            priority,
            phase,
            value,
            calendar_key: Key::new(kphase, kprio, tiebreak),
        })
    }
}

/// One live candidate as stored: its head and its supports, a single support inline and two
/// or more as the [`SubRoot`] of a nested set (canonical, like every support index).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateRec {
    pub head: CandidateHead,
    pub supports: SupportRef<CompactDeriv>,
}

impl StateCodec for CandidateRec {
    fn state_write(&self, w: &mut CanonWriter) {
        self.head.state_write(w);
        self.supports.state_write(w);
    }
    fn state_read(r: &mut CanonReader<'_>) -> Res<Self> {
        Ok(Self {
            head: CandidateHead::state_read(r)?,
            supports: SupportRef::state_read(r)?,
        })
    }
}

/// All live candidates of one entity (never empty: an entity without candidates has no
/// bucket), by candidate name.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct FrontierBucket(pub BTreeMap<String, CandidateRec>);

impl StateCodec for FrontierBucket {
    fn state_write(&self, w: &mut CanonWriter) {
        w.write_uint(self.0.len() as u64);
        for (name, rec) in &self.0 {
            w.write_str(name);
            rec.state_write(w);
        }
    }
    fn state_read(r: &mut CanonReader<'_>) -> Res<Self> {
        let n = r.read_uint()?;
        if n == 0 {
            return noncanon("empty frontier bucket");
        }
        let mut out = BTreeMap::new();
        let mut prev: Option<String> = None;
        for _ in 0..n {
            let name = read_string(r)?;
            if prev.as_ref().is_some_and(|p| *p >= name) {
                return noncanon("frontier candidates not strictly sorted (unsorted or duplicate)");
            }
            let rec = CandidateRec::state_read(r)?;
            prev = Some(name.clone());
            out.insert(name, rec);
        }
        Ok(FrontierBucket(out))
    }
}

impl StateCodec for super::types::WorldTuple {
    fn state_write(&self, w: &mut CanonWriter) {
        w.write_bytes(&self.0);
    }
    fn state_read(r: &mut CanonReader<'_>) -> Res<Self> {
        Ok(super::types::WorldTuple(r.read_bytes()?.to_vec()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn rt<T: StateCodec + PartialEq + fmt::Debug>(v: &T) {
        let b = v.state_bytes();
        let back = T::state_from_bytes(&b).expect("decode");
        assert_eq!(&back, v);
        assert_eq!(back.state_bytes(), b, "re-encode must be identical");
        let mut extra = b.clone();
        extra.push(0);
        assert_eq!(
            T::state_from_bytes(&extra).err(),
            Some(StateCodecError::TrailingBytes)
        );
    }

    fn arb_value() -> impl Strategy<Value = super::Value> {
        prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::Bool),
            any::<i64>().prop_map(Value::Int),
            ".{0,12}".prop_map(Value::Str),
            any::<f64>().prop_filter_map("finite", |f| FiniteF64::from_bits(f.to_bits())
                .ok()
                .map(Value::F64)),
            (any::<i128>(), 0u8..40).prop_map(|(u, s)| Value::Decimal(Decimal::new(u, s))),
        ]
        .prop_recursive(4, 32, 4, |inner| {
            prop_oneof![
                (
                    "[a-z]{1,6}",
                    proptest::collection::btree_map("[a-z]{1,6}", inner.clone(), 0..4)
                )
                    .prop_map(|(nominal, fields)| Value::Record { nominal, fields }),
                (
                    "[a-z]{1,6}",
                    "[A-Z]{1,6}",
                    proptest::collection::vec(inner, 0..4)
                )
                    .prop_map(|(nominal, variant, args)| Value::Variant {
                        nominal,
                        variant,
                        args
                    }),
            ]
        })
    }

    proptest! {
        #[test]
        fn value_roundtrip(v in arb_value()) { rt(&v); }

        #[test]
        fn value_encoding_injective(a in arb_value(), b in arb_value()) {
            prop_assert_eq!(a == b, a.state_bytes() == b.state_bytes());
        }

        #[test]
        fn tuple_roundtrip(fields in proptest::collection::btree_map("[a-z.]{1,6}", arb_value(), 0..5)) {
            rt(&IntermediateTuple { fields });
        }

        #[test]
        fn record_roundtrip(fields in proptest::collection::btree_map("[a-z]{1,6}", proptest::collection::vec(any::<u8>(), 0..8), 0..5)) {
            rt(&TupleRecord { fields });
        }
    }

    #[test]
    fn int_and_str_one_are_distinct() {
        assert_ne!(
            Value::Int(1).state_bytes(),
            Value::Str("1".into()).state_bytes()
        );
        assert_eq!(Value::Int(1).to_bytes(), Value::Str("1".into()).to_bytes());
    }

    #[test]
    fn structured_identity_binds_nominal_variant_and_payload() {
        let record = Value::Record {
            nominal: "a::Quote".into(),
            fields: BTreeMap::from([("total".into(), Value::Int(12))]),
        };
        let other_nominal = Value::Record {
            nominal: "b::Quote".into(),
            fields: BTreeMap::from([("total".into(), Value::Int(12))]),
        };
        assert_ne!(record.state_bytes(), other_nominal.state_bytes());
        let tagged = |nominal: &str, variant: &str, value: Value| Value::Variant {
            nominal: nominal.into(),
            variant: variant.into(),
            args: vec![value],
        };
        let value = tagged("a::Result", "Quoted", record.clone());
        rt(&value);
        for other in [
            tagged("b::Result", "Quoted", record.clone()),
            tagged("a::Result", "Other", record),
            tagged("a::Result", "Quoted", other_nominal),
        ] {
            assert_ne!(value.state_bytes(), other.state_bytes());
        }
    }

    #[test]
    fn structured_field_order_and_truncation_are_rejected() {
        for names in [["b", "a"], ["a", "a"]] {
            let mut w = CanonWriter::new();
            w.write_uint(V_RECORD);
            w.write_str("m::Record");
            w.write_uint(2);
            for name in names {
                w.write_str(name);
                Value::Int(1).state_write(&mut w);
            }
            assert!(matches!(
                Value::state_from_bytes(&w.finish()),
                Err(StateCodecError::NonCanonical(_))
            ));
        }
        let value = Value::Variant {
            nominal: "m::Result".into(),
            variant: "Found".into(),
            args: vec![Value::Record {
                nominal: "m::Record".into(),
                fields: BTreeMap::from([("id".into(), Value::Str("item".into()))]),
            }],
        };
        let bytes = value.state_bytes();
        for end in 0..bytes.len() {
            assert!(
                Value::state_from_bytes(&bytes[..end]).is_err(),
                "prefix {end}"
            );
        }
    }

    #[test]
    fn structured_decode_checks_counts_before_payloads() {
        for tag in [V_RECORD, V_VARIANT] {
            for count in [257, u64::MAX] {
                let mut w = CanonWriter::new();
                w.write_uint(tag);
                w.write_str("m::T");
                if tag == V_VARIANT {
                    w.write_str("C");
                }
                w.write_uint(count);
                // No child bytes: a bound error, rather than EOF, establishes
                // that the count is refused before allocating/reading children.
                assert!(matches!(
                    Value::state_from_bytes(&w.finish()),
                    Err(StateCodecError::NonCanonical(_))
                ));
            }
        }
    }

    #[test]
    fn structured_decode_enforces_depth_and_cumulative_nodes() {
        let wrap = |value| Value::Variant {
            nominal: "m::T".into(),
            variant: "C".into(),
            args: vec![value],
        };
        let mut value = Value::Null;
        for _ in 1..VALUE_MAX_DEPTH {
            value = wrap(value);
        }
        rt(&value);
        assert!(Value::state_from_bytes(&wrap(value).state_bytes()).is_err());

        let branch = |children| Value::List(vec![Value::Null; children]);
        let mut branches = vec![branch(65535); 16];
        branches[0] = branch(65534);
        // 1 root + 16 lists + (15 * 65535 + 65534) leaves = 1,048,576 nodes (VALUE_MAX_NODES).
        rt(&Value::Variant {
            nominal: "m::T".into(),
            variant: "C".into(),
            args: branches,
        });
        assert!(Value::state_from_bytes(
            &Value::Variant {
                nominal: "m::T".into(),
                variant: "C".into(),
                args: vec![branch(65535); 16],
            }
            .state_bytes()
        )
        .is_err());
    }

    #[test]
    fn negative_zero_and_nonfinite_rejected() {
        let mut w = CanonWriter::new();
        w.write_uint(V_F64);
        w.write_uint((-0.0f64).to_bits());
        assert!(matches!(
            Value::state_from_bytes(&w.finish()),
            Err(StateCodecError::NonCanonical(_))
        ));
        let mut w = CanonWriter::new();
        w.write_uint(V_F64);
        w.write_uint(f64::NAN.to_bits());
        assert!(Value::state_from_bytes(&w.finish()).is_err());
    }

    #[test]
    fn unnormalized_decimal_rejected() {
        let mut w = CanonWriter::new();
        w.write_uint(V_DECIMAL);
        w.write_int128(10);
        w.write_uint(1); // 1.0 -> normalizes to 1, scale 0
        assert!(matches!(
            Value::state_from_bytes(&w.finish()),
            Err(StateCodecError::NonCanonical(_))
        ));
        rt(&Value::Decimal(Decimal::new(12345, 3)));
    }

    #[test]
    fn unsorted_or_duplicate_fields_rejected() {
        for names in [["b", "a"], ["a", "a"]] {
            let mut w = CanonWriter::new();
            w.write_uint(2);
            for n in names {
                w.write_str(n);
                Value::Int(1).state_write(&mut w);
            }
            assert!(matches!(
                IntermediateTuple::state_from_bytes(&w.finish()),
                Err(StateCodecError::NonCanonical(_))
            ));
            let mut w = CanonWriter::new();
            w.write_uint(2);
            for n in names {
                w.write_str(n);
                w.write_bytes(b"x");
            }
            assert!(matches!(
                TupleRecord::state_from_bytes(&w.finish()),
                Err(StateCodecError::NonCanonical(_))
            ));
        }
    }

    #[test]
    fn non_minimal_and_unknown_tag_rejected() {
        let mut w = CanonWriter::new();
        w.write_uint(99);
        assert_eq!(
            Value::state_from_bytes(&w.finish()),
            Err(StateCodecError::UnknownTag(99))
        );
        assert!(Value::state_from_bytes(&[]).is_err());
        assert!(Value::state_from_bytes(&[0xff]).is_err());
    }

    #[test]
    fn frontier_codecs_roundtrip_and_key_check() {
        rt(&FrontierKey::new("d", "e"));
        rt(&CandKey::new("d", "e", "c"));
        let value = Value::Int(5);
        let key = compute_candidate_calendar_key(2, 1, "dec", "e1", "c1", &value);
        let head = CandidateHead {
            priority: 1,
            phase: 2,
            value,
            calendar_key: key,
        };
        rt(&head);
        head.verify("dec", "e1", "c1").unwrap();
        assert!(head.verify("other", "e1", "c1").is_err());
        assert!(head.verify("dec", "e1", "c2").is_err());
        let mut bad = head.clone();
        bad.calendar_key = Key::new(2, 1, Digest::from_bytes([9; 32]));
        assert!(bad.verify("dec", "e1", "c1").is_err());
        let mut bucket = FrontierBucket::default();
        bucket.0.insert(
            "c1".into(),
            CandidateRec {
                head: head.clone(),
                supports: SupportRef::Sub(SubRoot {
                    root: Digest::from_bytes([3; 32]),
                    len: 2,
                }),
            },
        );
        bucket.0.insert(
            "c2".into(),
            CandidateRec {
                head,
                supports: SupportRef::Inline(CompactDeriv::from_derivation(
                    &super::super::network::DerivationId::Base {
                        relation: "r".into(),
                        key: WorldKey(vec![1]),
                    },
                )),
            },
        );
        rt(&bucket);
    }

    #[test]
    fn frontier_bucket_rejects_empty_unsorted_and_duplicates() {
        let head = CandidateHead {
            priority: 0,
            phase: 0,
            value: Value::Null,
            calendar_key: Key::new(0, 0, Digest::from_bytes([1; 32])),
        };
        assert!(
            FrontierBucket::state_from_bytes(&FrontierBucket::default().state_bytes()).is_err()
        );
        let rec = CandidateRec {
            head,
            supports: SupportRef::Sub(SubRoot {
                root: Digest::from_bytes([3; 32]),
                len: 2,
            }),
        };
        for names in [["b", "a"], ["a", "a"]] {
            let mut w = CanonWriter::new();
            w.write_uint(2);
            for n in names {
                w.write_str(n);
                rec.state_write(&mut w);
            }
            assert!(matches!(
                FrontierBucket::state_from_bytes(&w.finish()),
                Err(StateCodecError::NonCanonical(_))
            ));
        }
        // A one-member Sub set is non-canonical (must be inline).
        let mut single = rec.clone();
        single.supports = SupportRef::Sub(SubRoot {
            root: Digest::from_bytes([3; 32]),
            len: 1,
        });
        assert!(CandidateRec::state_from_bytes(&single.state_bytes()).is_err());
    }

    #[test]
    fn world_tuple_codec_matches_canonical_trie_encoding() {
        // The decision trie keeps its pre-M3 node encoding: WorldKey/WorldTuple state
        // encodings equal their `Canonical` encodings, so decision roots do not change.
        use brix_canon::Canonical;
        let t = super::super::types::WorldTuple(vec![1, 2, 3]);
        let mut w = CanonWriter::new();
        t.canon_write(&mut w);
        assert_eq!(t.state_bytes(), w.finish());
        let k = WorldKey(vec![9, 8]);
        let mut w = CanonWriter::new();
        k.canon_write(&mut w);
        assert_eq!(k.state_bytes(), w.finish());
    }
}
