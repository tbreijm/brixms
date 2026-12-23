//! Beta 1 frozen contract, stable part: F0 (identity, wire codec, resource
//! boundary) and F1 (patterns, matches, concrete rules, composition).
//!
//! Source of truth: `beta1-contract.md` §3 F0 and F1, with the owner rulings
//! and the R-7 amendment. Everything here is *types and wire rules*; the
//! matcher, DPO instantiation, independence checking and pattern/template
//! admission live in `world::categorical` (lane M0) and are re-exported at
//! the end of this module.
//!
//! # Wire rules implemented
//!
//! * strict UTF-8 JSON, duplicate object keys rejected *before* serde
//!   ([`parse_strict`]), floats rejected, versioned byte/node/fan-out/depth
//!   limits applied while parsing ([`WireLimits`]);
//! * closed structs (`deny_unknown_fields`), unknown tags rejected;
//! * unit-only enums are snake_case strings, one-unnamed-field enums are
//!   `{"kind":..,"value":..}`, named-field variants are flat
//!   `{"kind":..,...fields}`, unit variants of mixed enums are `{"kind":..}`;
//! * `Option` is a value or an explicit `null` (a missing key is an error);
//! * digests are 64 lowercase hex characters;
//! * canonical JSON: recursively byte-sorted keys, compact, serde_json string
//!   escaping, decimal integers ([`canonical_json`]);
//! * R-7 set ordering: `Set<Id>`/`Set<RowKey>` by `(relation, key)`
//!   ([`wire_set_ord`]); every other `Set<T>` by the byte order of each
//!   element's canonical JSON, deduplicated on those bytes
//!   ([`wire_set_json`]). Never Rust derive order;
//! * `Doc` digest: `write_tag(format)`, then `write_bytes(canonical_json(Doc))`,
//!   digested in `Domain::Value` ([`doc_digest`]).

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::Arc;

use brix_canon::{CanonWriter, Date, Digest, Domain};
use serde::de::{
    DeserializeOwned, DeserializeSeed, IntoDeserializer, MapAccess, SeqAccess, Visitor,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::transition_preview::{Base, RowId};

// ---------------------------------------------------------------------------
// Aliases (F0)
// ---------------------------------------------------------------------------

/// Full digest.
pub type D = Digest;
/// Pinned revision: manifest digest, revision sequence, revision digest.
pub type Pin = Base;
/// Row identity: relation plus key text.
pub type Id = RowId;
pub type Map<T> = BTreeMap<String, T>;
pub type Set<T> = BTreeSet<T>;

// ---------------------------------------------------------------------------
// Format tags
// ---------------------------------------------------------------------------

pub const FORMAT_REPLAY_PROFILE: &str = "brix.world.replay-profile@1";
pub const FORMAT_PATTERN: &str = "brix.world.pattern@1";
pub const FORMAT_TEMPLATE: &str = "brix.world.template@1";
pub const FORMAT_MATCH_CERT: &str = "brix.world.match-cert@1";
pub const FORMAT_MATCH: &str = "brix.world.match@1";
pub const FORMAT_RULE2: &str = "brix.world.rule@2";
pub const FORMAT_TEMPLATE_FRESH_KEY: &str = "brix.world.template-fresh-key@1";

/// Every format tag introduced by F0/F1. Pairwise distinct and disjoint from
/// the `brix_canon::Domain` tags (tested).
pub const FORMAT_TAGS: [&str; 7] = [
    FORMAT_REPLAY_PROFILE,
    FORMAT_PATTERN,
    FORMAT_TEMPLATE,
    FORMAT_MATCH_CERT,
    FORMAT_MATCH,
    FORMAT_RULE2,
    FORMAT_TEMPLATE_FRESH_KEY,
];

/// A body type that is carried in a tagged [`Doc`].
pub trait WireDoc: Serialize + DeserializeOwned {
    const FORMAT: &'static str;
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// A malformed document: typed input error, never a search outcome.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputError {
    pub path: String,
    pub reason: String,
}

impl InputError {
    pub fn new(path: impl Into<String>, reason: impl Into<String>) -> Self {
        InputError {
            path: path.into(),
            reason: reason.into(),
        }
    }
}

impl fmt::Display for InputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path, self.reason)
    }
}

impl std::error::Error for InputError {}

/// F0 `ScalarError`. Mirrors `brix_canon::ScalarError` (which `Date` returns)
/// so that the wire shape (snake_case string) lives in this crate.
// CONTRACT-QUESTION: F0 declares `ScalarError` here while F5 has
// `Date::parse_iso -> Result<_, ScalarError>` in brix-canon. brix-canon cannot
// depend on this crate and has no serde, so the canon type is the semantic
// source and this enum is a lossless wire mirror (`From` both ways).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScalarError {
    InvalidDate,
    InvalidSort,
    NonCanonical,
    TooLong,
}

impl From<brix_canon::ScalarError> for ScalarError {
    fn from(e: brix_canon::ScalarError) -> Self {
        match e {
            brix_canon::ScalarError::InvalidDate => ScalarError::InvalidDate,
            brix_canon::ScalarError::InvalidSort => ScalarError::InvalidSort,
            brix_canon::ScalarError::NonCanonical => ScalarError::NonCanonical,
            brix_canon::ScalarError::TooLong => ScalarError::TooLong,
        }
    }
}

impl From<ScalarError> for brix_canon::ScalarError {
    fn from(e: ScalarError) -> Self {
        match e {
            ScalarError::InvalidDate => brix_canon::ScalarError::InvalidDate,
            ScalarError::InvalidSort => brix_canon::ScalarError::InvalidSort,
            ScalarError::NonCanonical => brix_canon::ScalarError::NonCanonical,
            ScalarError::TooLong => brix_canon::ScalarError::TooLong,
        }
    }
}

impl fmt::Display for ScalarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        brix_canon::ScalarError::from(*self).fmt(f)
    }
}

impl std::error::Error for ScalarError {}

// ---------------------------------------------------------------------------
// Serde helpers: digests, pins, required options, sets
// ---------------------------------------------------------------------------

/// `D` as 64 lowercase hex characters.
pub mod digest_hex {
    use super::*;

    pub fn serialize<S: Serializer>(d: &Digest, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&d.to_hex())
    }

    pub fn deserialize<'de, De: Deserializer<'de>>(de: De) -> Result<Digest, De::Error> {
        let text = String::deserialize(de)?;
        parse_digest_hex(&text).map_err(serde::de::Error::custom)
    }
}

/// Strict digest parse: exactly 64 characters, `0-9a-f` only.
pub fn parse_digest_hex(text: &str) -> Result<Digest, &'static str> {
    if text.len() != 64 {
        return Err("digest must be 64 lowercase hex characters");
    }
    let mut out = [0u8; 32];
    let b = text.as_bytes();
    let nib = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            _ => None,
        }
    };
    for (i, byte) in out.iter_mut().enumerate() {
        match (nib(b[2 * i]), nib(b[2 * i + 1])) {
            (Some(h), Some(l)) => *byte = (h << 4) | l,
            _ => return Err("digest must be 64 lowercase hex characters"),
        }
    }
    Ok(Digest::from_bytes(out))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PinWire {
    #[serde(with = "digest_hex")]
    manifest_digest: Digest,
    revision_seq: u64,
    #[serde(with = "digest_hex")]
    revision_digest: Digest,
}

impl From<PinWire> for Pin {
    fn from(w: PinWire) -> Pin {
        Pin {
            manifest_digest: w.manifest_digest,
            revision_seq: w.revision_seq,
            revision_digest: w.revision_digest,
        }
    }
}

/// `Pin` with strict lowercase digests (the existing `Base` reader also
/// accepts uppercase hex, which the F0 wire rules forbid).
pub mod pin_strict {
    use super::*;

    pub fn serialize<S: Serializer>(p: &Pin, s: S) -> Result<S::Ok, S::Error> {
        p.serialize(s)
    }

    pub fn deserialize<'de, De: Deserializer<'de>>(de: De) -> Result<Pin, De::Error> {
        PinWire::deserialize(de).map(Pin::from)
    }
}

/// `Vec<Pin>` with strict lowercase digests; order preserved.
pub mod pin_vec {
    use super::*;

    pub fn serialize<S: Serializer>(v: &[Pin], s: S) -> Result<S::Ok, S::Error> {
        v.serialize(s)
    }

    pub fn deserialize<'de, De: Deserializer<'de>>(de: De) -> Result<Vec<Pin>, De::Error> {
        Ok(Vec::<PinWire>::deserialize(de)?
            .into_iter()
            .map(Pin::from)
            .collect())
    }
}

/// `Option<T>` that must be present on the wire: a missing key is an error,
/// `null` is `None` ("`Option` is value or explicit null").
pub fn required_option<'de, De, T>(de: De) -> Result<Option<T>, De::Error>
where
    De: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(de)
}

fn element_bytes<T: Serialize>(t: &T) -> Result<(Vec<u8>, serde_json::Value), String> {
    let v = serde_json::to_value(t).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    write_canonical_value(&v, &mut out).map_err(|e| e.reason)?;
    Ok((out, v))
}

fn serialize_set_json<S, T>(set: &BTreeSet<T>, s: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
    T: Serialize,
{
    let mut items: Vec<(Vec<u8>, serde_json::Value)> = Vec::with_capacity(set.len());
    for t in set {
        items.push(element_bytes(t).map_err(serde::ser::Error::custom)?);
    }
    items.sort_by(|a, b| a.0.cmp(&b.0));
    items.dedup_by(|a, b| a.0 == b.0);
    s.collect_seq(items.into_iter().map(|(_, v)| v))
}

fn deserialize_set_json<'de, De, T>(de: De) -> Result<BTreeSet<T>, De::Error>
where
    De: Deserializer<'de>,
    T: Deserialize<'de> + Serialize + Ord,
{
    let items = Vec::<T>::deserialize(de)?;
    let mut seen: BTreeSet<Vec<u8>> = BTreeSet::new();
    let mut out = BTreeSet::new();
    for t in items {
        let (bytes, _) = element_bytes(&t).map_err(serde::de::Error::custom)?;
        if !seen.insert(bytes) {
            return Err(serde::de::Error::custom("duplicate set member"));
        }
        out.insert(t);
    }
    Ok(out)
}

/// R-7: `Set<T>` for every `T` other than `Id`/`RowKey`: wire order is the
/// lexicographic byte order of each element's canonical JSON, deduplicated on
/// those bytes. Input arrays may be in any order (normalized at admission);
/// duplicates are rejected.
pub mod wire_set_json {
    use super::*;

    pub fn serialize<S: Serializer, T: Serialize>(
        set: &BTreeSet<T>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        serialize_set_json(set, s)
    }

    pub fn deserialize<'de, De, T>(de: De) -> Result<BTreeSet<T>, De::Error>
    where
        De: Deserializer<'de>,
        T: Deserialize<'de> + Serialize + Ord,
    {
        deserialize_set_json(de)
    }
}

// These sets contain structured members (including points) without an Ord
// implementation. Use the same canonical bytes for storage and comparison.
pub(crate) mod wire_set_members {
    use super::*;

    fn ordered<T: Serialize>(values: impl IntoIterator<Item = T>) -> Result<Vec<T>, String> {
        let mut keyed = BTreeMap::new();
        for value in values {
            let bytes = canonical_json(&value).map_err(|e| e.reason)?;
            if keyed.insert(bytes, value).is_some() {
                return Err("duplicate set member".into());
            }
        }
        Ok(keyed.into_values().collect())
    }

    pub fn serialize<S: Serializer, T: Serialize>(values: &[T], s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(ordered(values).map_err(serde::ser::Error::custom)?)
    }

    pub fn deserialize<'de, De, T>(de: De) -> Result<Vec<T>, De::Error>
    where
        De: Deserializer<'de>,
        T: Deserialize<'de> + Serialize,
    {
        ordered(Vec::<T>::deserialize(de)?).map_err(serde::de::Error::custom)
    }
}

struct JsonSetRef<'a, T>(&'a BTreeSet<T>);

impl<T: Serialize> Serialize for JsonSetRef<'_, T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        serialize_set_json(self.0, s)
    }
}

struct JsonSetOwned<T>(BTreeSet<T>);

impl<'de, T: Deserialize<'de> + Serialize + Ord> Deserialize<'de> for JsonSetOwned<T> {
    fn deserialize<De: Deserializer<'de>>(de: De) -> Result<Self, De::Error> {
        deserialize_set_json(de).map(JsonSetOwned)
    }
}

/// `Vec<Set<T>>` (a partition: a set of sets): groups are normalized to the
/// canonical byte order of their JSON, each member set follows the R-7
/// byte-sort rule.
pub mod wire_set_json_vec {
    use super::*;

    pub fn serialize<S: Serializer, T: Serialize>(
        v: &[BTreeSet<T>],
        s: S,
    ) -> Result<S::Ok, S::Error> {
        // The outer array is itself a set of groups: canonical order is the
        // byte order of each group's canonical JSON.
        let mut items: Vec<(Vec<u8>, serde_json::Value)> = Vec::with_capacity(v.len());
        for group in v {
            let value =
                serde_json::to_value(JsonSetRef(group)).map_err(serde::ser::Error::custom)?;
            let mut bytes = Vec::new();
            write_canonical_value(&value, &mut bytes)
                .map_err(|e| serde::ser::Error::custom(e.reason))?;
            items.push((bytes, value));
        }
        items.sort_by(|a, b| a.0.cmp(&b.0));
        s.collect_seq(items.into_iter().map(|(_, v)| v))
    }

    pub fn deserialize<'de, De, T>(de: De) -> Result<Vec<BTreeSet<T>>, De::Error>
    where
        De: Deserializer<'de>,
        T: Deserialize<'de> + Serialize + Ord,
    {
        let mut groups: Vec<(Vec<u8>, BTreeSet<T>)> = Vec::new();
        for g in Vec::<JsonSetOwned<T>>::deserialize(de)? {
            let (bytes, _) = element_bytes(&JsonSetRef(&g.0)).map_err(serde::de::Error::custom)?;
            groups.push((bytes, g.0));
        }
        groups.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(groups.into_iter().map(|(_, g)| g).collect())
    }
}

/// R-7: `Set<Id>` and `Set<RowKey>`: wire order is the type's `Ord`, that is
/// `(relation, key)` (using F1 `Value` order for `RowKey`), *not* the byte
/// order of the element's JSON (which would sort `key` before `relation`).
/// Duplicates are rejected; input order is normalized at admission.
pub mod wire_set_ord {
    use super::*;

    pub fn serialize<S: Serializer, T: Serialize>(
        set: &BTreeSet<T>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        s.collect_seq(set.iter())
    }

    pub fn deserialize<'de, De, T>(de: De) -> Result<BTreeSet<T>, De::Error>
    where
        De: Deserializer<'de>,
        T: Deserialize<'de> + Ord,
    {
        let items = Vec::<T>::deserialize(de)?;
        let mut out = BTreeSet::new();
        for t in items {
            if !out.insert(t) {
                return Err(serde::de::Error::custom("duplicate set member"));
            }
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// Strict parsing and canonical JSON
// ---------------------------------------------------------------------------

/// Versioned parse limits, applied while parsing and before recursive
/// allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WireLimits {
    pub max_bytes: usize,
    pub max_nodes: usize,
    pub max_fan_out: usize,
    pub max_depth: usize,
}

impl WireLimits {
    /// Beta 1 profile: every bound comes from [`ReplayProfile::BETA1`], so the
    /// profile identity commits to all of them.
    // CONTRACT-QUESTION: the contract gives no numbers for node count or
    // fan-out. Chosen: 262_144 nodes, 65_536 members per array/object.
    pub const V1: WireLimits = WireLimits {
        max_bytes: ReplayProfile::BETA1.document_bytes as usize,
        max_nodes: ReplayProfile::BETA1.json_nodes as usize,
        max_fan_out: ReplayProfile::BETA1.json_fan_out as usize,
        max_depth: ReplayProfile::BETA1.json_depth as usize,
    };
}

struct ParseBudget {
    limits: WireLimits,
    nodes: Cell<usize>,
    /// Path of the first (deepest) error raised while parsing.
    err_path: RefCell<Option<String>>,
}

impl ParseBudget {
    fn note(&self, path: &str) {
        let mut slot = self.err_path.borrow_mut();
        if slot.is_none() {
            *slot = Some(path.to_owned());
        }
    }

    fn node<E: serde::de::Error>(&self, path: &str) -> Result<(), E> {
        let n = self.nodes.get() + 1;
        if n > self.limits.max_nodes {
            self.note(path);
            return Err(E::custom("node limit exceeded"));
        }
        self.nodes.set(n);
        Ok(())
    }
}

/// JSONPath-like child of an object member.
fn child_key(path: &str, key: &str) -> String {
    let plain = !key.is_empty()
        && key
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-');
    if plain {
        format!("{path}.{key}")
    } else {
        format!(
            "{path}[{}]",
            serde_json::to_string(key).unwrap_or_else(|_| "\"?\"".into())
        )
    }
}

fn child_index(path: &str, index: usize) -> String {
    format!("{path}[{index}]")
}

struct StrictSeed<'a> {
    budget: &'a ParseBudget,
    depth: usize,
    path: String,
    /// Zero-based member index inside an array: the fan-out limit is checked
    /// at the member boundary, before descending into the member.
    member: Option<usize>,
}

impl<'de> DeserializeSeed<'de> for StrictSeed<'_> {
    type Value = serde_json::Value;

    fn deserialize<De: Deserializer<'de>>(self, de: De) -> Result<Self::Value, De::Error> {
        if let Some(index) = self.member {
            if index >= self.budget.limits.max_fan_out {
                self.budget.note(&self.path);
                return Err(serde::de::Error::custom("fan-out limit exceeded"));
            }
        }
        self.budget.node::<De::Error>(&self.path)?;
        let r = de.deserialize_any(StrictVisitor {
            budget: self.budget,
            depth: self.depth,
            path: &self.path,
        });
        if r.is_err() {
            self.budget.note(&self.path);
        }
        r
    }
}

struct StrictVisitor<'a> {
    budget: &'a ParseBudget,
    depth: usize,
    path: &'a str,
}

impl<'de> Visitor<'de> for StrictVisitor<'_> {
    type Value = serde_json::Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("strict JSON (no floats, no duplicate keys)")
    }

    fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Self::Value, E> {
        Ok(serde_json::Value::Bool(v))
    }

    fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
        Ok(serde_json::Value::from(v))
    }

    fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
        Ok(serde_json::Value::from(v))
    }

    fn visit_f64<E: serde::de::Error>(self, _v: f64) -> Result<Self::Value, E> {
        self.budget.note(self.path);
        Err(E::custom("floating-point numbers are not allowed"))
    }

    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(serde_json::Value::String(v.to_owned()))
    }

    fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
        Ok(serde_json::Value::String(v))
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(serde_json::Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let depth = self.depth + 1;
        if depth > self.budget.limits.max_depth {
            self.budget.note(self.path);
            return Err(serde::de::Error::custom("depth limit exceeded"));
        }
        let mut out = Vec::new();
        // The seed runs only when a member exists, and checks the fan-out
        // limit before descending into it.
        while let Some(v) = seq.next_element_seed(StrictSeed {
            budget: self.budget,
            depth,
            path: child_index(self.path, out.len()),
            member: Some(out.len()),
        })? {
            out.push(v);
        }
        Ok(serde_json::Value::Array(out))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let depth = self.depth + 1;
        if depth > self.budget.limits.max_depth {
            self.budget.note(self.path);
            return Err(serde::de::Error::custom("depth limit exceeded"));
        }
        let mut out = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            let path = child_key(self.path, &key);
            if out.len() >= self.budget.limits.max_fan_out {
                self.budget.note(&path);
                return Err(serde::de::Error::custom("fan-out limit exceeded"));
            }
            if out.contains_key(&key) {
                self.budget.note(&path);
                return Err(serde::de::Error::custom(format!(
                    "duplicate object key `{key}`"
                )));
            }
            let v = map.next_value_seed(StrictSeed {
                budget: self.budget,
                depth,
                path,
                member: None,
            })?;
            out.insert(key, v);
        }
        Ok(serde_json::Value::Object(out))
    }
}

/// Parse strict JSON: UTF-8, bounded, no floats, no duplicate object keys,
/// no trailing content. Errors carry the JSONPath-like location of the
/// offending member.
pub fn parse_strict(bytes: &[u8], limits: &WireLimits) -> Result<serde_json::Value, InputError> {
    if bytes.len() > limits.max_bytes {
        return Err(InputError::new("$", "document byte limit exceeded"));
    }
    let budget = ParseBudget {
        limits: *limits,
        nodes: Cell::new(0),
        err_path: RefCell::new(None),
    };
    let fail = |e: serde_json::Error| {
        let path = budget
            .err_path
            .borrow_mut()
            .take()
            .unwrap_or_else(|| "$".to_owned());
        InputError::new(path, e.to_string())
    };
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let v = StrictSeed {
        budget: &budget,
        depth: 0,
        path: "$".to_owned(),
        member: None,
    }
    .deserialize(&mut de)
    .map_err(fail)?;
    de.end().map_err(|e| InputError::new("$", e.to_string()))?;
    Ok(v)
}

// ---------------------------------------------------------------------------
// Typed decode with field paths
// ---------------------------------------------------------------------------

/// A `Deserializer` over an owned parsed value that remembers the path of the
/// first (deepest) failing member. Shapes are also enforced here: a struct
/// needs an object and a unit-only enum needs a string.
struct PathDe<'a> {
    v: serde_json::Value,
    path: String,
    cell: &'a RefCell<Option<String>>,
}

impl PathDe<'_> {
    fn note(&self, path: String) {
        let mut slot = self.cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(path);
        }
    }

    fn error_path(&self, e: &serde_json::Error) -> String {
        let msg = e.to_string();
        if let Some(rest) = msg.strip_prefix("missing field `") {
            if let Some(end) = rest.find('`') {
                return child_key(&self.path, &rest[..end]);
            }
        }
        self.path.clone()
    }
}

struct PathSeq<'a> {
    iter: std::iter::Enumerate<std::vec::IntoIter<serde_json::Value>>,
    path: String,
    cell: &'a RefCell<Option<String>>,
}

impl<'de> SeqAccess<'de> for PathSeq<'_> {
    type Error = serde_json::Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Self::Error> {
        let Some((i, v)) = self.iter.next() else {
            return Ok(None);
        };
        let path = child_index(&self.path, i);
        let r = seed.deserialize(PathDe {
            v,
            path: path.clone(),
            cell: self.cell,
        });
        if r.is_err() {
            let mut slot = self.cell.borrow_mut();
            if slot.is_none() {
                *slot = Some(path);
            }
        }
        r.map(Some)
    }
}

struct PathMap<'a> {
    iter: serde_json::map::IntoIter,
    pending: Option<(String, serde_json::Value)>,
    path: String,
    cell: &'a RefCell<Option<String>>,
}

impl<'de> MapAccess<'de> for PathMap<'_> {
    type Error = serde_json::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        let Some((k, v)) = self.iter.next() else {
            return Ok(None);
        };
        let kd: serde::de::value::StringDeserializer<serde_json::Error> =
            k.clone().into_deserializer();
        let r = seed.deserialize(kd);
        if r.is_err() {
            let mut slot = self.cell.borrow_mut();
            if slot.is_none() {
                *slot = Some(child_key(&self.path, &k));
            }
        }
        self.pending = Some((k, v));
        r.map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        let (k, v) = self
            .pending
            .take()
            .ok_or_else(|| serde::de::Error::custom("value without key"))?;
        let path = child_key(&self.path, &k);
        let r = seed.deserialize(PathDe {
            v,
            path: path.clone(),
            cell: self.cell,
        });
        if r.is_err() {
            let mut slot = self.cell.borrow_mut();
            if slot.is_none() {
                *slot = Some(path);
            }
        }
        r
    }
}

impl<'de> Deserializer<'de> for PathDe<'_> {
    type Error = serde_json::Error;

    fn deserialize_any<V: Visitor<'de>>(self, vis: V) -> Result<V::Value, Self::Error> {
        use serde_json::Value as J;
        let path = self.path.clone();
        let cell = self.cell;
        let probe = PathDe {
            v: J::Null,
            path: self.path.clone(),
            cell,
        };
        let r = match self.v {
            J::Null => vis.visit_unit(),
            J::Bool(b) => vis.visit_bool(b),
            J::Number(n) => {
                if let Some(u) = n.as_u64() {
                    vis.visit_u64(u)
                } else if let Some(i) = n.as_i64() {
                    vis.visit_i64(i)
                } else {
                    vis.visit_f64(n.as_f64().unwrap_or(0.0))
                }
            }
            J::String(s) => vis.visit_string(s),
            J::Array(a) => vis.visit_seq(PathSeq {
                iter: a.into_iter().enumerate(),
                path,
                cell,
            }),
            J::Object(m) => vis.visit_map(PathMap {
                iter: m.into_iter(),
                pending: None,
                path,
                cell,
            }),
        };
        if let Err(e) = &r {
            probe.note(probe.error_path(e));
        }
        r
    }

    fn deserialize_option<V: Visitor<'de>>(self, vis: V) -> Result<V::Value, Self::Error> {
        if self.v.is_null() {
            vis.visit_none()
        } else {
            vis.visit_some(self)
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        vis: V,
    ) -> Result<V::Value, Self::Error> {
        vis.visit_newtype_struct(self)
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        vis: V,
    ) -> Result<V::Value, Self::Error> {
        if !self.v.is_object() {
            self.note(self.path.clone());
            return Err(serde::de::Error::custom("expected an object"));
        }
        self.deserialize_any(vis)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        vis: V,
    ) -> Result<V::Value, Self::Error> {
        let PathDe { v, path, cell } = self;
        let me = PathDe {
            v: serde_json::Value::Null,
            path,
            cell,
        };
        match v {
            serde_json::Value::String(s) => {
                let sd: serde::de::value::StringDeserializer<serde_json::Error> =
                    s.into_deserializer();
                vis.visit_enum(sd).inspect_err(|_| me.note(me.path.clone()))
            }
            _ => {
                me.note(me.path.clone());
                Err(serde::de::Error::custom("expected a string"))
            }
        }
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf unit unit_struct seq tuple tuple_struct map identifier
        ignored_any
    }
}

/// Order-insensitive view of a wire tree: every array sorted by the canonical
/// bytes of its (normalized) members.
fn normalize_wire(v: &serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::Array(items) => {
            let mut keyed: Vec<(Vec<u8>, serde_json::Value)> = items
                .iter()
                .map(|i| {
                    let n = normalize_wire(i);
                    let mut bytes = Vec::new();
                    let _ = write_canonical_value(&n, &mut bytes);
                    (bytes, n)
                })
                .collect();
            keyed.sort_by(|a, b| a.0.cmp(&b.0));
            serde_json::Value::Array(keyed.into_iter().map(|(_, n)| n).collect())
        }
        serde_json::Value::Object(map) => serde_json::Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), normalize_wire(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn first_shape_diff(a: &serde_json::Value, b: &serde_json::Value, path: &str) -> String {
    use serde_json::Value as J;
    match (a, b) {
        (J::Object(x), J::Object(y)) => {
            for (k, xv) in x {
                match y.get(k) {
                    Some(yv) if xv == yv => {}
                    Some(yv) => return first_shape_diff(xv, yv, &child_key(path, k)),
                    None => return child_key(path, k),
                }
            }
            for k in y.keys() {
                if !x.contains_key(k) {
                    return child_key(path, k);
                }
            }
            path.to_owned()
        }
        (J::Array(x), J::Array(y)) if x.len() == y.len() => {
            for (i, (xv, yv)) in x.iter().zip(y).enumerate() {
                if xv != yv {
                    return first_shape_diff(xv, yv, &child_index(path, i));
                }
            }
            path.to_owned()
        }
        _ => path.to_owned(),
    }
}

/// Write the canonical JSON of a parsed value: byte-sorted keys, compact,
/// serde_json string escaping, decimal integers. Floats are an error.
pub fn write_canonical_value(v: &serde_json::Value, out: &mut Vec<u8>) -> Result<(), InputError> {
    match v {
        serde_json::Value::Null => out.extend_from_slice(b"null"),
        serde_json::Value::Bool(true) => out.extend_from_slice(b"true"),
        serde_json::Value::Bool(false) => out.extend_from_slice(b"false"),
        serde_json::Value::Number(n) => {
            if n.is_f64() {
                return Err(InputError::new(
                    "$",
                    "floating-point numbers are not allowed",
                ));
            }
            out.extend_from_slice(n.to_string().as_bytes());
        }
        serde_json::Value::String(s) => {
            serde_json::to_writer(&mut *out, s).map_err(|e| InputError::new("$", e.to_string()))?;
        }
        serde_json::Value::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_canonical_value(item, out)?;
            }
            out.push(b']');
        }
        serde_json::Value::Object(map) => {
            let mut entries: Vec<(&String, &serde_json::Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
            out.push(b'{');
            for (i, (k, val)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                serde_json::to_writer(&mut *out, k)
                    .map_err(|e| InputError::new("$", e.to_string()))?;
                out.push(b':');
                write_canonical_value(val, out)?;
            }
            out.push(b'}');
        }
    }
    Ok(())
}

/// Canonical JSON bytes of any wire value.
pub fn canonical_json<T: Serialize>(v: &T) -> Result<Vec<u8>, InputError> {
    let value = serde_json::to_value(v).map_err(|e| InputError::new("$", e.to_string()))?;
    let mut out = Vec::new();
    write_canonical_value(&value, &mut out)?;
    Ok(out)
}

/// Admission decode: strict parse, typed decode (unknown fields and tags
/// rejected, set arrays normalized).
///
/// Strictness beyond serde: the typed value is re-serialized and its wire
/// tree must equal the input tree up to array order (set normalization). A
/// positional struct, an object-shaped unit enum or a lenient digest spelling
/// therefore never survive admission, wherever they occur.
pub fn decode_admit<T: DeserializeOwned + Serialize>(
    bytes: &[u8],
    limits: &WireLimits,
) -> Result<T, InputError> {
    let value = parse_strict(bytes, limits)?;
    let cell = RefCell::new(None);
    let decoded = T::deserialize(PathDe {
        v: value.clone(),
        path: "$".to_owned(),
        cell: &cell,
    });
    let t = decoded.map_err(|e| {
        let path = cell.borrow_mut().take().unwrap_or_else(|| "$".to_owned());
        InputError::new(path, e.to_string())
    })?;
    let out = serde_json::to_value(&t).map_err(|e| InputError::new("$", e.to_string()))?;
    let (a, b) = (normalize_wire(&value), normalize_wire(&out));
    if a != b {
        return Err(InputError::new(
            first_shape_diff(&a, &b, "$"),
            "wire shape is not the declared shape",
        ));
    }
    Ok(t)
}

/// Decode stored canonical output: admission decode, then re-encode and
/// require byte equality with the input.
pub fn decode_canonical<T: DeserializeOwned + Serialize>(
    bytes: &[u8],
    limits: &WireLimits,
) -> Result<T, InputError> {
    let t: T = decode_admit(bytes, limits)?;
    if canonical_json(&t)? != bytes {
        return Err(InputError::new(
            "$",
            "document is not in canonical form (re-encoding differs)",
        ));
    }
    Ok(t)
}

/// Internally tagged enums do not enforce `deny_unknown_fields` on their unit
/// variants, so enums with a unit variant are decoded through a `Value` first
/// and a unit variant carrying any extra key is rejected.
fn reject_unit_extras(v: &serde_json::Value, unit_kinds: &[&str]) -> Result<(), String> {
    if let Some(o) = v.as_object() {
        if let Some(kind) = o.get("kind").and_then(serde_json::Value::as_str) {
            if unit_kinds.contains(&kind) && o.len() != 1 {
                return Err(format!("unit variant `{kind}` takes no fields"));
            }
        }
    }
    Ok(())
}

fn decode_strict_unit<W: DeserializeOwned>(
    v: serde_json::Value,
    unit_kinds: &[&str],
) -> Result<W, String> {
    reject_unit_extras(&v, unit_kinds)?;
    serde_json::from_value(v).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Doc, Ref, digests (F0)
// ---------------------------------------------------------------------------

/// Tagged document envelope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Doc<T> {
    pub format: String,
    pub body: T,
}

/// Reference to a document by format and digest. Lives outside the document it
/// identifies.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ref {
    pub format: String,
    #[serde(with = "digest_hex")]
    pub digest: D,
}

impl<T: WireDoc> Doc<T> {
    pub fn wrap(body: T) -> Self {
        Doc {
            format: T::FORMAT.to_owned(),
            body,
        }
    }
}

/// Canonical JSON of `Doc{format, body}`.
pub fn encode_doc<T: WireDoc>(body: &T) -> Result<Vec<u8>, InputError> {
    let value = serde_json::json!({
        "format": T::FORMAT,
        "body": serde_json::to_value(body).map_err(|e| InputError::new("$", e.to_string()))?,
    });
    let mut out = Vec::new();
    write_canonical_value(&value, &mut out)?;
    // Validate on write: never emit bytes (or an identity) that the canonical
    // decoder would reject.
    decode_doc_canonical::<T>(&out, &WireLimits::V1)?;
    Ok(out)
}

fn check_format<T: WireDoc>(doc: Doc<T>) -> Result<T, InputError> {
    if doc.format != T::FORMAT {
        return Err(InputError::new(
            "$.format",
            format!("expected `{}`, found `{}`", T::FORMAT, doc.format),
        ));
    }
    Ok(doc.body)
}

/// Admission decode of a tagged document (set arrays normalized).
pub fn decode_doc_admit<T: WireDoc>(bytes: &[u8], limits: &WireLimits) -> Result<T, InputError> {
    check_format(decode_admit::<Doc<T>>(bytes, limits)?)
}

/// Decode a stored tagged document and verify its bytes are canonical.
pub fn decode_doc_canonical<T: WireDoc>(
    bytes: &[u8],
    limits: &WireLimits,
) -> Result<T, InputError> {
    check_format(decode_canonical::<Doc<T>>(bytes, limits)?)
}

/// `Doc` identity: `write_tag(format)`, `write_bytes(canonical_json(Doc))`,
/// digest in `Domain::Value`.
pub fn doc_digest_of_bytes(format: &str, canonical_doc_json: &[u8]) -> D {
    let mut w = CanonWriter::new();
    w.write_tag(format);
    w.write_bytes(canonical_doc_json);
    w.digest(Domain::Value)
}

pub fn doc_digest<T: WireDoc>(body: &T) -> Result<D, InputError> {
    Ok(doc_digest_of_bytes(T::FORMAT, &encode_doc(body)?))
}

pub fn doc_ref<T: WireDoc>(body: &T) -> Result<Ref, InputError> {
    Ok(Ref {
        format: T::FORMAT.to_owned(),
        digest: doc_digest(body)?,
    })
}

// ---------------------------------------------------------------------------
// F0 structs
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct At {
    #[serde(with = "pin_strict")]
    pub pin: Pin,
    #[serde(with = "digest_hex")]
    pub logical: D,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldIds {
    #[serde(with = "digest_hex")]
    pub schema: D,
    #[serde(with = "digest_hex")]
    pub policy: D,
    #[serde(with = "digest_hex")]
    pub program: D,
    #[serde(with = "digest_hex")]
    pub profile: D,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scoped {
    pub at: At,
    pub ids: WorldIds,
}

/// Replay profile, tag `brix.world.replay-profile@1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayProfile {
    pub relations: u32,
    pub fields: u32,
    pub path: u32,
    pub rows: u32,
    pub scan_bytes: u64,
    pub record_bytes: u64,
    pub document_bytes: u64,
    pub json_depth: u32,
    pub json_nodes: u32,
    pub json_fan_out: u32,
    pub pattern_rows: u32,
    pub pattern_vars: u32,
    pub tests: u32,
    pub path_classes: u32,
}

impl ReplayProfile {
    /// The Beta 1 values, in declaration order.
    pub const BETA1: ReplayProfile = ReplayProfile {
        relations: 64,
        fields: 32,
        path: 16,
        rows: 10_000,
        scan_bytes: 8_388_608,
        record_bytes: 1_048_576,
        document_bytes: 8_388_608,
        json_depth: 64,
        json_nodes: 262_144,
        json_fan_out: 65_536,
        pattern_rows: 32,
        pattern_vars: 128,
        tests: 64,
        path_classes: 4_096,
    };
}

impl WireDoc for ReplayProfile {
    const FORMAT: &'static str = FORMAT_REPLAY_PROFILE;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DepError {
    Missing { artifact: Ref },
    Incompatible { dimension: String },
    Invalid { reason: String },
    Store { reason: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeterLimits {
    pub work: u64,
    pub bytes: u64,
    pub firings: u64,
    pub unions: u64,
    pub rows: u64,
    pub nulls: u64,
    pub depth: u32,
    pub matches: u64,
    pub attempts: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Limit {
    Work,
    Bytes,
    Firings,
    Unions,
    Rows,
    Nulls,
    Depth,
    Matches,
    Attempts,
    Profile,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Admission,
    Scan,
    Retire,
    SourceBody,
    TargetBody,
    HeadExtension,
    Equality,
    Rebuild,
    Plot,
    Gate,
    Finish,
    Mapping,
    Impact,
    Retry,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Point {
    Published(Pin),
    Candidate {
        parent: Pin,
        logical: D,
        step: Option<u32>,
    },
    Simulated {
        base: Pin,
        unit: u32,
        step: Option<u32>,
        logical: D,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum PointWire {
    Published {
        #[serde(with = "pin_strict")]
        value: Pin,
    },
    Candidate {
        #[serde(with = "pin_strict")]
        parent: Pin,
        #[serde(with = "digest_hex")]
        logical: D,
        #[serde(deserialize_with = "required_option")]
        step: Option<u32>,
    },
    Simulated {
        #[serde(with = "pin_strict")]
        base: Pin,
        unit: u32,
        #[serde(deserialize_with = "required_option")]
        step: Option<u32>,
        #[serde(with = "digest_hex")]
        logical: D,
    },
}

impl From<PointWire> for Point {
    fn from(w: PointWire) -> Point {
        match w {
            PointWire::Simulated {
                base,
                unit,
                step,
                logical,
            } => Point::Simulated {
                base,
                unit,
                step,
                logical,
            },
            PointWire::Published { value } => Point::Published(value),
            PointWire::Candidate {
                parent,
                logical,
                step,
            } => Point::Candidate {
                parent,
                logical,
                step,
            },
        }
    }
}

impl From<Point> for PointWire {
    fn from(p: Point) -> PointWire {
        match p {
            Point::Simulated {
                base,
                unit,
                step,
                logical,
            } => PointWire::Simulated {
                base,
                unit,
                step,
                logical,
            },
            Point::Published(value) => PointWire::Published { value },
            Point::Candidate {
                parent,
                logical,
                step,
            } => PointWire::Candidate {
                parent,
                logical,
                step,
            },
        }
    }
}

impl Serialize for Point {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        PointWire::from(self.clone()).serialize(s)
    }
}

impl<'de> Deserialize<'de> for Point {
    fn deserialize<De: Deserializer<'de>>(de: De) -> Result<Self, De::Error> {
        PointWire::deserialize(de).map(Point::from)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkScope {
    Whole {
        input: Ref,
    },
    Subtree {
        at: Point,
        #[serde(with = "digest_hex")]
        constraint: D,
        prefix: Map<Value>,
        label: String,
        #[serde(deserialize_with = "required_option")]
        first_key: Option<Value>,
    },
    Range {
        list: Ref,
        first: u64,
        end: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cursor {
    pub phase: Phase,
    pub scope: WorkScope,
}

pub use super::transition_preview::proof_publication::v2::{ApplyReceipt, FailureKind, Refusal};

/// What a read covered (F6 `Extent`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Extent {
    All {
        relation: String,
    },
    Incoming {
        relation: String,
        arrow: String,
        key: String,
    },
}

/// How a read was used (F6 `ReadMode`). `Negative` records the extent whose
/// emptiness a "no match" or absence claim depends on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadMode {
    Positive,
    Negative,
    Aggregate,
}

pub use super::impact::classify::{DepIdentity, Deps, Locus, ReadRow, ReadSide, ScanRead};

/// An operator binding of one typed null class.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bind {
    pub null: Null,
    pub value: Const,
}

fn required_optional_pin<'de, De: Deserializer<'de>>(de: De) -> Result<Option<Pin>, De::Error> {
    Ok(Option::<PinWire>::deserialize(de)?.map(Pin::from))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriggerId {
    #[serde(with = "digest_hex")]
    pub constraint: D,
    pub binding: Map<Value>,
    #[serde(deserialize_with = "required_optional_pin")]
    pub source: Option<Pin>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum CauseWire {
    Frame {
        #[serde(with = "pin_strict")]
        pin: Pin,
        row: Id,
    },
    Trigger {
        value: TriggerId,
    },
    KeyFd {
        relation: String,
        field: String,
    },
    Equation {
        #[serde(with = "digest_hex")]
        schema: D,
        #[serde(with = "digest_hex")]
        equation: D,
    },
    Prior {
        event: u64,
    },
    SourceObligation {
        obligation: Ref,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "CauseWire", into = "CauseWire")]
pub enum Cause {
    Frame { pin: Pin, row: Id },
    Trigger(TriggerId),
    KeyFd { relation: String, field: String },
    Equation { schema: D, equation: D },
    Prior { event: u64 },
    SourceObligation { obligation: Ref },
}

impl From<CauseWire> for Cause {
    fn from(value: CauseWire) -> Self {
        match value {
            CauseWire::Frame { pin, row } => Self::Frame { pin, row },
            CauseWire::Trigger { value } => Self::Trigger(value),
            CauseWire::KeyFd { relation, field } => Self::KeyFd { relation, field },
            CauseWire::Equation { schema, equation } => Self::Equation { schema, equation },
            CauseWire::Prior { event } => Self::Prior { event },
            CauseWire::SourceObligation { obligation } => Self::SourceObligation { obligation },
        }
    }
}

impl From<Cause> for CauseWire {
    fn from(value: Cause) -> Self {
        match value {
            Cause::Frame { pin, row } => Self::Frame { pin, row },
            Cause::Trigger(value) => Self::Trigger { value },
            Cause::KeyFd { relation, field } => Self::KeyFd { relation, field },
            Cause::Equation { schema, equation } => Self::Equation { schema, equation },
            Cause::Prior { event } => Self::Prior { event },
            Cause::SourceObligation { obligation } => Self::SourceObligation { obligation },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRow {
    #[serde(with = "pin_strict")]
    pub pin: Pin,
    pub id: Id,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConflictScope {
    OriginalGoal,
    UnderInputs {
        goal: Ref,
        #[serde(with = "pin_strict")]
        target: Pin,
        bindings: Vec<Bind>,
        adoptions: Vec<Ref>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Conflict {
    pub cause: Cause,
    #[serde(deserialize_with = "required_option")]
    pub trigger: Option<TriggerId>,
    pub a: Const,
    pub b: Const,
    pub origins: Vec<Cause>,
    #[serde(with = "wire_set_json")]
    pub events: Set<u64>,
    #[serde(with = "wire_set_members")]
    pub support: Vec<SourceRow>,
    pub scope: ConflictScope,
}

/// F3 `Head`: the image a required successor has to have.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Head {
    pub exists: Map<Sort>,
    pub rows: Map<Atom>,
}

/// F4 `Role`: the existing proof-gate role already has the declared wire form.
pub use super::transition_preview::proof_gate::ProofGateRole as Role;

mod digest_vec {
    use super::*;

    pub fn serialize<S: Serializer>(v: &[D], s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(v.iter().map(D::to_hex))
    }

    pub fn deserialize<'de, De: Deserializer<'de>>(de: De) -> Result<Vec<D>, De::Error> {
        Vec::<String>::deserialize(de)?
            .iter()
            .map(|t| parse_digest_hex(t).map_err(serde::de::Error::custom))
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
// Mirrors `Obligation`, so it inherits its variant sizes.
#[allow(clippy::large_enum_variant)]
enum ObligationWire {
    Tgd {
        value: TriggerId,
    },
    Unify {
        cause: Cause,
        a: Value,
        b: Value,
    },
    Egd {
        value: Conflict,
    },
    Denial {
        value: TriggerId,
    },
    Frame {
        value: SourceRow,
    },
    Dangling {
        row: RowKey,
        field: String,
        target: RowKey,
    },
    Retire {
        value: Id,
    },
    Successor {
        old: SourceRow,
        required: Head,
    },
    Binding {
        null: Null,
        uses: Vec<RowKey>,
    },
    ForeignEdit {
        value: Id,
    },
    Gate {
        name: String,
        #[serde(deserialize_with = "required_option")]
        subject: Option<Id>,
        role: Role,
    },
    Premise {
        name: String,
        scope: String,
    },
    Unit {
        reason: String,
        #[serde(with = "wire_set_ord")]
        rows: Set<Id>,
    },
    FutureParent {
        template: Ref,
        #[serde(with = "digest_vec")]
        prerequisite_steps: Vec<D>,
        slot: String,
    },
}

/// F3 obligation: what still has to be done, with the identity needed to
/// resume or report it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "ObligationWire", into = "ObligationWire")]
// The contract declares `Egd(Conflict)` by value.
#[allow(clippy::large_enum_variant)]
pub enum Obligation {
    Tgd(TriggerId),
    Unify {
        cause: Cause,
        a: Value,
        b: Value,
    },
    Egd(Conflict),
    Denial(TriggerId),
    Frame(SourceRow),
    Dangling {
        row: RowKey,
        field: String,
        target: RowKey,
    },
    /// The named row still has to be retired.
    Retire(Id),
    Successor {
        old: SourceRow,
        required: Head,
    },
    Binding {
        null: Null,
        uses: Vec<RowKey>,
    },
    ForeignEdit(Id),
    Gate {
        name: String,
        subject: Option<Id>,
        role: Role,
    },
    Premise {
        name: String,
        scope: String,
    },
    Unit {
        reason: String,
        rows: Set<Id>,
    },
    /// The expansion needs an unallocated pin in a `Fresh` key.
    FutureParent {
        template: Ref,
        prerequisite_steps: Vec<D>,
        slot: String,
    },
}

impl From<ObligationWire> for Obligation {
    fn from(value: ObligationWire) -> Self {
        match value {
            ObligationWire::Tgd { value } => Self::Tgd(value),
            ObligationWire::Unify { cause, a, b } => Self::Unify { cause, a, b },
            ObligationWire::Egd { value } => Self::Egd(value),
            ObligationWire::Denial { value } => Self::Denial(value),
            ObligationWire::Frame { value } => Self::Frame(value),
            ObligationWire::Dangling { row, field, target } => {
                Self::Dangling { row, field, target }
            }
            ObligationWire::Retire { value } => Self::Retire(value),
            ObligationWire::Successor { old, required } => Self::Successor { old, required },
            ObligationWire::Binding { null, uses } => Self::Binding { null, uses },
            ObligationWire::ForeignEdit { value } => Self::ForeignEdit(value),
            ObligationWire::Gate {
                name,
                subject,
                role,
            } => Self::Gate {
                name,
                subject,
                role,
            },
            ObligationWire::Premise { name, scope } => Self::Premise { name, scope },
            ObligationWire::Unit { reason, rows } => Self::Unit { reason, rows },
            ObligationWire::FutureParent {
                template,
                prerequisite_steps,
                slot,
            } => Self::FutureParent {
                template,
                prerequisite_steps,
                slot,
            },
        }
    }
}

impl From<Obligation> for ObligationWire {
    fn from(value: Obligation) -> Self {
        match value {
            Obligation::Tgd(value) => Self::Tgd { value },
            Obligation::Unify { cause, a, b } => Self::Unify { cause, a, b },
            Obligation::Egd(value) => Self::Egd { value },
            Obligation::Denial(value) => Self::Denial { value },
            Obligation::Frame(value) => Self::Frame { value },
            Obligation::Dangling { row, field, target } => Self::Dangling { row, field, target },
            Obligation::Retire(value) => Self::Retire { value },
            Obligation::Successor { old, required } => Self::Successor { old, required },
            Obligation::Binding { null, uses } => Self::Binding { null, uses },
            Obligation::ForeignEdit(value) => Self::ForeignEdit { value },
            Obligation::Gate {
                name,
                subject,
                role,
            } => Self::Gate {
                name,
                subject,
                role,
            },
            Obligation::Premise { name, scope } => Self::Premise { name, scope },
            Obligation::Unit { reason, rows } => Self::Unit { reason, rows },
            Obligation::FutureParent {
                template,
                prerequisite_steps,
                slot,
            } => Self::FutureParent {
                template,
                prerequisite_steps,
                slot,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stop {
    pub limit: Limit,
    #[serde(deserialize_with = "required_option")]
    pub checkpoint: Option<Ref>,
    pub outstanding: Vec<Obligation>,
    pub contradicted: Vec<Conflict>,
    pub found: Vec<Match>,
    pub unsearched: Vec<Cursor>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunReport {
    pub inputs: Map<Ref>,
    #[serde(with = "pin_vec")]
    pub pins: Vec<Pin>,
    #[serde(deserialize_with = "required_option")]
    pub plan: Option<Ref>,
    pub engine: String,
    pub limits: MeterLimits,
    pub used: MeterLimits,
    #[serde(deserialize_with = "required_option")]
    pub stop: Option<Stop>,
    pub committed: Vec<ApplyReceipt>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Run<T> {
    Finished(T),
    Unfinished(Stop),
}

/// F8 `Response<T>`: the body of a normal `brix.cli.transition-result@2`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Response<T> {
    pub outcome: Run<T>,
    pub run: RunReport,
}

/// F8 `ApplyError`: why a command did not produce its answer. `Refused`
/// carries the F2 refusal of a gate or policy; `Rejected` names any other
/// refusal (`reason` is a stable snake_case name such as `invalid_input`,
/// `artifact_digest`, `missing_target`, `interrupted`, `unfinished`, `blocked`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ApplyError {
    Refused {
        refusal: super::transition_preview::proof_publication::v2::Refusal,
    },
    /// The post-HEAD outcome is unknown: the original key and intent are kept.
    DeliveryIndeterminate {
        #[serde(with = "pin_strict")]
        base: Pin,
        #[serde(with = "digest_hex")]
        intent: D,
        request_key: String,
    },
    Rejected {
        reason: String,
        message: String,
    },
    Unsupported {
        what: String,
        reason: String,
    },
    Usage {
        message: String,
    },
    Io {
        message: String,
    },
}

/// F8 `Residual`: what is still outstanding after a failure.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Residual {
    Blocked {
        blockers: Vec<super::categorical::plot::Blocker>,
    },
    Remaining {
        items: Vec<super::categorical::execute::CheckItem>,
    },
    /// Work that was not evaluated: the named obligation (step ids of the next
    /// unit), the sizes of the remaining units and the unexamined cursors.
    Unevaluated {
        obligation: Vec<String>,
        remaining_units: Vec<u64>,
        cursor: Vec<Cursor>,
    },
    /// A unit that was refused, with the same obligation and remaining scope.
    RefusedUnit {
        obligation: Vec<String>,
        remaining_units: Vec<u64>,
    },
    Recheck {
        state: String,
    },
    /// Operator-key null classes that still need a binding (`Plot::NeedsBindings`).
    NeedsBindings {
        open: Vec<super::categorical::migrate_chase::NullClass>,
    },
    /// A genuine contradiction: the chase stopped at its first clash. `origins`
    /// names every source of both clashing sides, `under_inputs` says whether
    /// it depends on operator bindings or retained foreign rows, and
    /// `unexamined` is the honest remainder of the chase.
    Contradicted {
        event: u64,
        clash: Box<super::categorical::migrate_chase::MEvent>,
        origins: Vec<super::categorical::migrate_chase::Origin>,
        under_inputs: bool,
        unexamined: Vec<RowId>,
        constraints_unexamined: bool,
    },
}

/// F8 `RunFailure`: the body of `brix.cli.transition-error@2`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunFailure {
    pub error: ApplyError,
    pub run: RunReport,
    #[serde(deserialize_with = "required_option")]
    pub residual: Option<Residual>,
}

/// A reservation of live rows or nulls. Dropping it releases the allowance
/// exactly once; clones of the owning value share one lease.
#[derive(Debug)]
pub struct Lease {
    live: Arc<AtomicU64>,
    n: u64,
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.live.fetch_sub(self.n, AtomicOrdering::SeqCst);
    }
}

/// Resource meter. Private counters; charging uses checked arithmetic
/// **before** work (F0). A fresh standalone command constructs one, internal
/// calls borrow it, a retry/replan sequence shares it.
///
/// Work, bytes, firings, unions, matches and attempts are cumulative. Rows and
/// nulls are *live* counts: [`Meter::reserve`] returns a [`Lease`] that gives
/// the allowance back when dropped, and `used` reports their high-water mark.
/// [`Meter::charge`] on rows or nulls is a reservation that is never released.
#[derive(Debug)]
pub struct Meter {
    limits: MeterLimits,
    used: MeterLimits,
    depth_now: u32,
    live_rows: Arc<AtomicU64>,
    live_nulls: Arc<AtomicU64>,
    /// The operator's kernel proof allowance (`--limit kernel_steps`), when
    /// one was set. Read paths that replay policy gates draw it down instead
    /// of creating a fresh budget.
    kernel: Option<brix_kernel::Budget>,
}

impl Meter {
    pub fn new(limits: MeterLimits) -> Self {
        Meter {
            limits,
            used: MeterLimits::default(),
            depth_now: 0,
            live_rows: Arc::new(AtomicU64::new(0)),
            live_nulls: Arc::new(AtomicU64::new(0)),
            kernel: None,
        }
    }

    /// Set the remaining kernel proof allowance for gate replays on this meter.
    pub fn set_kernel_budget(&mut self, budget: brix_kernel::Budget) {
        self.kernel = Some(budget);
    }

    /// The remaining kernel proof allowance: the operator's when set, else the
    /// default replay allowance.
    pub fn kernel_budget(&self) -> brix_kernel::Budget {
        self.kernel
            .unwrap_or_else(|| brix_kernel::Budget::new(5_000_000, 64))
    }

    /// Record what a gate replay left of the kernel allowance.
    pub fn restore_kernel_budget(&mut self, remaining: brix_kernel::Budget) {
        self.kernel = Some(remaining);
    }

    pub fn limits(&self) -> &MeterLimits {
        &self.limits
    }

    /// Consumption so far (`depth`, `rows` and `nulls` are high-water marks).
    pub fn used(&self) -> &MeterLimits {
        &self.used
    }

    /// Charge `n` units against a counted limit before doing the work. On
    /// refusal nothing is consumed and the exhausted [`Limit`] is returned.
    /// `Depth` is charged with [`Meter::enter`], `Profile` never by count.
    pub fn charge(&mut self, limit: Limit, n: u64) -> Result<(), Limit> {
        if matches!(limit, Limit::Rows | Limit::Nulls) {
            std::mem::forget(self.reserve(limit, n)?);
            return Ok(());
        }
        let (used, cap) = match limit {
            Limit::Work => (&mut self.used.work, self.limits.work),
            Limit::Bytes => (&mut self.used.bytes, self.limits.bytes),
            Limit::Firings => (&mut self.used.firings, self.limits.firings),
            Limit::Unions => (&mut self.used.unions, self.limits.unions),
            Limit::Matches => (&mut self.used.matches, self.limits.matches),
            Limit::Attempts => (&mut self.used.attempts, self.limits.attempts),
            Limit::Rows | Limit::Nulls | Limit::Depth | Limit::Profile => return Err(limit),
        };
        match used.checked_add(n) {
            Some(next) if next <= cap => {
                *used = next;
                Ok(())
            }
            _ => Err(limit),
        }
    }

    /// Reserve `n` live rows or nulls before allocating them. The returned
    /// lease releases them on drop.
    pub fn reserve(&mut self, limit: Limit, n: u64) -> Result<Lease, Limit> {
        let (live, used, cap) = match limit {
            Limit::Rows => (&self.live_rows, &mut self.used.rows, self.limits.rows),
            Limit::Nulls => (&self.live_nulls, &mut self.used.nulls, self.limits.nulls),
            _ => return Err(limit),
        };
        let now = live.load(AtomicOrdering::SeqCst);
        match now.checked_add(n) {
            Some(next) if next <= cap => {
                live.store(next, AtomicOrdering::SeqCst);
                *used = (*used).max(next);
                Ok(Lease {
                    live: Arc::clone(live),
                    n,
                })
            }
            _ => Err(limit),
        }
    }

    /// Enter one nesting level.
    pub fn enter(&mut self) -> Result<(), Limit> {
        let next = self.depth_now.checked_add(1).ok_or(Limit::Depth)?;
        if next > self.limits.depth {
            return Err(Limit::Depth);
        }
        self.depth_now = next;
        self.used.depth = self.used.depth.max(next);
        Ok(())
    }

    pub fn leave(&mut self) {
        self.depth_now = self.depth_now.saturating_sub(1);
    }
}

// ---------------------------------------------------------------------------
// F1: sorts, constants, values
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Attr {
    Str,
    Int,
    Bool,
    Date,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Sort {
    Key { relation: String },
    Attr { ty: Attr },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConstWire {
    sort: Sort,
    text: String,
}

/// A typed constant, canonical after validation: `Int` is a canonical `i64`
/// decimal, `Bool` is `true`/`false`, `Date` is canonical ISO, `Str` and `Key`
/// text are opaque (no normalization of user strings).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "ConstWire")]
pub struct Const {
    pub sort: Sort,
    pub text: String,
}

impl TryFrom<ConstWire> for Const {
    type Error = ScalarError;

    fn try_from(w: ConstWire) -> Result<Const, ScalarError> {
        Const::new(w.sort, w.text)
    }
}

fn validate_int(text: &str) -> Result<i64, ScalarError> {
    let (neg, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return Err(ScalarError::InvalidSort);
    }
    if text.starts_with('+')
        || (digits.len() > 1 && digits.starts_with('0'))
        || (neg && digits == "0")
    {
        return Err(ScalarError::NonCanonical);
    }
    text.parse::<i64>().map_err(|_| ScalarError::TooLong)
}

impl Const {
    /// Validate `text` against `sort`.
    pub fn new(sort: Sort, text: impl Into<String>) -> Result<Const, ScalarError> {
        let text = text.into();
        match &sort {
            Sort::Key { .. } | Sort::Attr { ty: Attr::Str } => {}
            Sort::Attr { ty: Attr::Int } => {
                validate_int(&text)?;
            }
            Sort::Attr { ty: Attr::Bool } => {
                if text != "true" && text != "false" {
                    return Err(
                        if text.eq_ignore_ascii_case("true") || text.eq_ignore_ascii_case("false") {
                            ScalarError::NonCanonical
                        } else {
                            ScalarError::InvalidSort
                        },
                    );
                }
            }
            Sort::Attr { ty: Attr::Date } => {
                Date::parse_iso(&text)?;
            }
        }
        Ok(Const { sort, text })
    }

    pub fn str(text: impl Into<String>) -> Const {
        Const {
            sort: Sort::Attr { ty: Attr::Str },
            text: text.into(),
        }
    }

    pub fn int(v: i64) -> Const {
        Const {
            sort: Sort::Attr { ty: Attr::Int },
            text: v.to_string(),
        }
    }

    pub fn bool(v: bool) -> Const {
        Const {
            sort: Sort::Attr { ty: Attr::Bool },
            text: v.to_string(),
        }
    }

    pub fn date(d: Date) -> Const {
        Const {
            sort: Sort::Attr { ty: Attr::Date },
            text: d.as_iso(),
        }
    }

    pub fn key(relation: impl Into<String>, key: impl Into<String>) -> Const {
        Const {
            sort: Sort::Key {
                relation: relation.into(),
            },
            text: key.into(),
        }
    }
}

// CONTRACT-QUESTION: F1 orders values "by sort, constant before null, then
// canonical value bytes/full birth ID". `brix_canon::CanonWriter::write_str`
// is length-prefixed, so its bytes do not order strings bytewise, and the
// canon Int bytes are not what the contract calls "value bytes" for text.
// Literal reading adopted: within one sort, Int compares numerically,
// Bool false<true, Date chronologically (== ISO text), Str and Key by raw
// UTF-8 bytes (D-CMP-1: "Str (byte order)"). Unparsable Int text (only
// reachable by bypassing `Const::new`) sorts before every valid Int, then
// by bytes.
pub(crate) fn compare_const_text(sort: &Sort, left: &str, right: &str) -> Ordering {
    if matches!(sort, Sort::Attr { ty: Attr::Int }) {
        let int = |s: &str| s.parse::<i64>().ok();
        int(left).cmp(&int(right)).then_with(|| left.cmp(right))
    } else {
        left.cmp(right)
    }
}

impl Ord for Const {
    fn cmp(&self, other: &Self) -> Ordering {
        self.sort
            .cmp(&other.sort)
            .then_with(|| compare_const_text(&self.sort, &self.text, &other.text))
    }
}

impl PartialOrd for Const {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// A labelled null; the full term preimage is retained in the log.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Null {
    pub sort: Sort,
    #[serde(with = "digest_hex")]
    pub birth: D,
}

/// Value order: sort first, then constant before null, then the payload
/// (constant order, or the full birth ID for nulls).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Value {
    Const(Const),
    Null(Null),
}

impl Value {
    pub fn sort(&self) -> &Sort {
        match self {
            Value::Const(c) => &c.sort,
            Value::Null(n) => &n.sort,
        }
    }
}

impl Ord for Value {
    fn cmp(&self, other: &Self) -> Ordering {
        self.sort()
            .cmp(other.sort())
            .then_with(|| match (self, other) {
                (Value::Const(a), Value::Const(b)) => a.cmp(b),
                (Value::Const(_), Value::Null(_)) => Ordering::Less,
                (Value::Null(_), Value::Const(_)) => Ordering::Greater,
                (Value::Null(a), Value::Null(b)) => a.birth.cmp(&b.birth),
            })
    }
}

impl PartialOrd for Value {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Term {
    Var(String),
    Const(Const),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Atom {
    pub relation: String,
    pub key: Term,
    pub fields: Map<Term>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Test {
    Eq {
        a: Term,
        b: Term,
    },
    Ne {
        a: Term,
        b: Term,
    },
    Lt {
        a: Term,
        b: Term,
    },
    Le {
        a: Term,
        b: Term,
    },
    In {
        a: Term,
        #[serde(with = "wire_set_json")]
        choices: Set<Const>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pattern {
    pub vars: Map<Sort>,
    pub rows: Map<Atom>,
    #[serde(with = "wire_set_json")]
    pub tests: Set<Test>,
}

impl WireDoc for Pattern {
    const FORMAT: &'static str = FORMAT_PATTERN;
}

/// Row identity in a symbolic instance: relation plus key `Value`.
/// Ordered by `(relation, key)` using `Value` order (R-7).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RowKey {
    pub relation: String,
    pub key: Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SymRow {
    pub id: RowKey,
    pub fields: Map<Value>,
}

/// "Order matches by complete labeled row map then bindings, including empty
/// maps": the derived order is exactly `rows` then `bindings`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Match {
    pub rows: Map<RowKey>,
    pub bindings: Map<Value>,
}

impl WireDoc for Match {
    const FORMAT: &'static str = FORMAT_MATCH;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Arbitrary,
    Monic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Require {
    Exists,
    Absent,
    Unique,
    All,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Query {
    pub mode: Mode,
    pub require: Require,
    pub seed: Map<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum MatchesWire {
    Witness { value: Match },
    Exhaustive { value: Vec<Match> },
    NoMatch,
    Ambiguous { first: Match, second: Match },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "serde_json::Value", into = "MatchesWire")]
pub enum Matches {
    Witness(Match),
    Exhaustive(Vec<Match>),
    NoMatch,
    Ambiguous { first: Match, second: Match },
}

impl TryFrom<serde_json::Value> for Matches {
    type Error = String;

    fn try_from(v: serde_json::Value) -> Result<Matches, String> {
        decode_strict_unit::<MatchesWire>(v, &["no_match"]).map(Matches::from)
    }
}

impl From<MatchesWire> for Matches {
    fn from(w: MatchesWire) -> Matches {
        match w {
            MatchesWire::Witness { value } => Matches::Witness(value),
            MatchesWire::Exhaustive { value } => Matches::Exhaustive(value),
            MatchesWire::NoMatch => Matches::NoMatch,
            MatchesWire::Ambiguous { first, second } => Matches::Ambiguous { first, second },
        }
    }
}

impl From<Matches> for MatchesWire {
    fn from(m: Matches) -> MatchesWire {
        match m {
            Matches::Witness(value) => MatchesWire::Witness { value },
            Matches::Exhaustive(value) => MatchesWire::Exhaustive { value },
            Matches::NoMatch => MatchesWire::NoMatch,
            Matches::Ambiguous { first, second } => MatchesWire::Ambiguous { first, second },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MatchResult {
    pub result: Run<Matches>,
    pub deps: Deps,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum SelectionWire {
    Unique,
    Explicit {
        #[serde(with = "digest_hex")]
        value: D,
    },
    ForEach,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "serde_json::Value", into = "SelectionWire")]
pub enum Selection {
    Unique,
    Explicit(D),
    ForEach,
}

impl TryFrom<serde_json::Value> for Selection {
    type Error = String;

    fn try_from(v: serde_json::Value) -> Result<Selection, String> {
        decode_strict_unit::<SelectionWire>(v, &["unique", "for_each"]).map(Selection::from)
    }
}

impl From<SelectionWire> for Selection {
    fn from(w: SelectionWire) -> Selection {
        match w {
            SelectionWire::Unique => Selection::Unique,
            SelectionWire::Explicit { value } => Selection::Explicit(value),
            SelectionWire::ForEach => Selection::ForEach,
        }
    }
}

impl From<Selection> for SelectionWire {
    fn from(s: Selection) -> SelectionWire {
        match s {
            Selection::Unique => SelectionWire::Unique,
            Selection::Explicit(value) => SelectionWire::Explicit { value },
            Selection::ForEach => SelectionWire::ForEach,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MatchCert {
    pub view: At,
    pub pattern: Ref,
    pub query: Query,
    pub selection: Selection,
    pub selected: Vec<Match>,
    pub outcome: Matches,
    pub deps: Deps,
}

impl WireDoc for MatchCert {
    const FORMAT: &'static str = FORMAT_MATCH_CERT;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum KeyExprWire {
    Term { value: Term },
    Fresh { slot: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "KeyExprWire", into = "KeyExprWire")]
pub enum KeyExpr {
    Term(Term),
    Fresh { slot: String },
}

impl From<KeyExprWire> for KeyExpr {
    fn from(w: KeyExprWire) -> KeyExpr {
        match w {
            KeyExprWire::Term { value } => KeyExpr::Term(value),
            KeyExprWire::Fresh { slot } => KeyExpr::Fresh { slot },
        }
    }
}

impl From<KeyExpr> for KeyExprWire {
    fn from(k: KeyExpr) -> KeyExprWire {
        match k {
            KeyExpr::Term(value) => KeyExprWire::Term { value },
            KeyExpr::Fresh { slot } => KeyExprWire::Fresh { slot },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewRow {
    pub relation: String,
    pub key: KeyExpr,
    pub fields: Map<Term>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Template {
    pub left: Pattern,
    #[serde(with = "wire_set_json")]
    pub keep: Set<String>,
    pub set_attrs: Map<Map<Term>>,
    pub add: Map<NewRow>,
    #[serde(with = "wire_set_json_vec")]
    pub preserved_alias_groups: Vec<Set<String>>,
}

impl WireDoc for Template {
    const FORMAT: &'static str = FORMAT_TEMPLATE;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Row {
    pub id: Id,
    pub fields: Map<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule2 {
    #[serde(with = "wire_rows")]
    pub left: Vec<Row>,
    #[serde(with = "wire_rows")]
    pub interface: Vec<Row>,
    #[serde(with = "wire_rows")]
    pub right: Vec<Row>,
}

/// A rule side is a row map: canonically sorted by `(relation, key)`, row IDs
/// unique. Input order is normalized at admission; duplicates are rejected on
/// read and on write.
pub mod wire_rows {
    use super::*;

    pub fn serialize<S: Serializer>(rows: &[Row], s: S) -> Result<S::Ok, S::Error> {
        let mut sorted: Vec<&Row> = rows.iter().collect();
        sorted.sort_by(|a, b| a.id.cmp(&b.id));
        if sorted.windows(2).any(|w| w[0].id == w[1].id) {
            return Err(serde::ser::Error::custom("duplicate row id"));
        }
        s.collect_seq(sorted)
    }

    pub fn deserialize<'de, De: Deserializer<'de>>(de: De) -> Result<Vec<Row>, De::Error> {
        let mut rows = Vec::<Row>::deserialize(de)?;
        rows.sort_by(|a, b| a.id.cmp(&b.id));
        if rows.windows(2).any(|w| w[0].id == w[1].id) {
            return Err(serde::de::Error::custom("duplicate row id"));
        }
        Ok(rows)
    }
}

impl WireDoc for Rule2 {
    const FORMAT: &'static str = FORMAT_RULE2;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AtStep {
    pub step: u32,
    #[serde(with = "digest_hex")]
    pub before: D,
    #[serde(with = "digest_hex")]
    pub after: D,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum IndepWire {
    Confirmed,
    Conflict {
        reason: String,
        #[serde(with = "wire_set_ord")]
        rows: Set<Id>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "serde_json::Value", into = "IndepWire")]
pub enum Indep {
    Confirmed,
    Conflict { reason: String, rows: Set<Id> },
}

impl TryFrom<serde_json::Value> for Indep {
    type Error = String;

    fn try_from(v: serde_json::Value) -> Result<Indep, String> {
        decode_strict_unit::<IndepWire>(v, &["confirmed"]).map(Indep::from)
    }
}

impl From<IndepWire> for Indep {
    fn from(w: IndepWire) -> Indep {
        match w {
            IndepWire::Confirmed => Indep::Confirmed,
            IndepWire::Conflict { reason, rows } => Indep::Conflict { reason, rows },
        }
    }
}

impl From<Indep> for IndepWire {
    fn from(i: Indep) -> IndepWire {
        match i {
            Indep::Confirmed => IndepWire::Confirmed,
            Indep::Conflict { reason, rows } => IndepWire::Conflict { reason, rows },
        }
    }
}

// ---------------------------------------------------------------------------
// Template fresh keys
// ---------------------------------------------------------------------------

/// Preimage of a fresh key: `{"base":Pin,"binding":Match,"relation":String,
/// "slot":String,"template":D}` under `brix.world.template-fresh-key@1`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FreshKeyPreimage {
    #[serde(with = "pin_strict")]
    pub base: Pin,
    pub binding: Match,
    pub relation: String,
    pub slot: String,
    #[serde(with = "digest_hex")]
    pub template: D,
}

impl WireDoc for FreshKeyPreimage {
    const FORMAT: &'static str = FORMAT_TEMPLATE_FRESH_KEY;
}

/// Fresh key: lowercase hex `Doc` digest of the preimage. The collision check
/// ("plus a collision check") belongs to `instantiate`.
pub fn template_fresh_key(pre: &FreshKeyPreimage) -> Result<String, InputError> {
    Ok(doc_digest(pre)?.to_hex())
}

// ---------------------------------------------------------------------------
// Engine, order mode and the lane M0 entry points
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    Scan,
    Indexed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderMode {
    Parallel,
    Sequential,
}

pub use super::categorical::{
    check_pattern, check_template, find, independent, instantiate, scan_at, Catalogue,
    CheckedPattern, CheckedTemplate, Instance, PinnedStore, VerifiedInstance,
};
