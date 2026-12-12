//! Beta 1 frozen contract, stable part: F0 (identity, wire codec, resource
//! boundary) and F1 (patterns, matches, concrete rules, composition).
//!
//! Source of truth: `beta1-contract.md` §3 F0 and F1, with the owner rulings
//! and the R-7 amendment. Everything here is *types and wire rules*; the
//! behaviour that belongs to later lanes (matcher search, DPO instantiation,
//! independence checking, pattern/template admission) is declared with the
//! contract signature and a body of `unimplemented!("lane M0")`.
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

use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use brix_canon::{CanonWriter, Date, Digest, Domain};
use serde::de::{DeserializeOwned, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::transition_preview::{Base, RowId, Rows};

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
pub const FORMAT_RULE2: &str = "brix.world.rule@2";
pub const FORMAT_TEMPLATE_FRESH_KEY: &str = "brix.world.template-fresh-key@1";

/// Every format tag introduced by F0/F1. Pairwise distinct and disjoint from
/// the `brix_canon::Domain` tags (tested).
pub const FORMAT_TAGS: [&str; 6] = [
    FORMAT_REPLAY_PROFILE,
    FORMAT_PATTERN,
    FORMAT_TEMPLATE,
    FORMAT_MATCH_CERT,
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

/// `Vec<Set<T>>` (an ordered array of sets): the array order is preserved,
/// each member set follows the R-7 byte-sort rule.
pub mod wire_set_json_vec {
    use super::*;

    pub fn serialize<S: Serializer, T: Serialize>(
        v: &[BTreeSet<T>],
        s: S,
    ) -> Result<S::Ok, S::Error> {
        s.collect_seq(v.iter().map(JsonSetRef))
    }

    pub fn deserialize<'de, De, T>(de: De) -> Result<Vec<BTreeSet<T>>, De::Error>
    where
        De: Deserializer<'de>,
        T: Deserialize<'de> + Serialize + Ord,
    {
        Ok(Vec::<JsonSetOwned<T>>::deserialize(de)?
            .into_iter()
            .map(|s| s.0)
            .collect())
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
    /// Beta 1 profile: `document_bytes` and `json_depth` come from
    /// [`ReplayProfile::BETA1`].
    // CONTRACT-QUESTION: the contract gives versioned *byte and depth* limits
    // through ReplayProfile but no numbers for node count or fan-out. Chosen:
    // 262_144 nodes, 65_536 members per array/object.
    pub const V1: WireLimits = WireLimits {
        max_bytes: ReplayProfile::BETA1.document_bytes as usize,
        max_nodes: 262_144,
        max_fan_out: 65_536,
        max_depth: ReplayProfile::BETA1.json_depth as usize,
    };
}

struct ParseBudget {
    limits: WireLimits,
    nodes: Cell<usize>,
}

impl ParseBudget {
    fn node<E: serde::de::Error>(&self) -> Result<(), E> {
        let n = self.nodes.get() + 1;
        if n > self.limits.max_nodes {
            return Err(E::custom("node limit exceeded"));
        }
        self.nodes.set(n);
        Ok(())
    }
}

struct StrictSeed<'a> {
    budget: &'a ParseBudget,
    depth: usize,
}

impl<'de> DeserializeSeed<'de> for StrictSeed<'_> {
    type Value = serde_json::Value;

    fn deserialize<De: Deserializer<'de>>(self, de: De) -> Result<Self::Value, De::Error> {
        self.budget.node::<De::Error>()?;
        de.deserialize_any(StrictVisitor {
            budget: self.budget,
            depth: self.depth,
        })
    }
}

struct StrictVisitor<'a> {
    budget: &'a ParseBudget,
    depth: usize,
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
            return Err(serde::de::Error::custom("depth limit exceeded"));
        }
        let mut out = Vec::new();
        while let Some(v) = seq.next_element_seed(StrictSeed {
            budget: self.budget,
            depth,
        })? {
            if out.len() >= self.budget.limits.max_fan_out {
                return Err(serde::de::Error::custom("fan-out limit exceeded"));
            }
            out.push(v);
        }
        Ok(serde_json::Value::Array(out))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let depth = self.depth + 1;
        if depth > self.budget.limits.max_depth {
            return Err(serde::de::Error::custom("depth limit exceeded"));
        }
        let mut out = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if out.len() >= self.budget.limits.max_fan_out {
                return Err(serde::de::Error::custom("fan-out limit exceeded"));
            }
            if out.contains_key(&key) {
                return Err(serde::de::Error::custom(format!(
                    "duplicate object key `{key}`"
                )));
            }
            let v = map.next_value_seed(StrictSeed {
                budget: self.budget,
                depth,
            })?;
            out.insert(key, v);
        }
        Ok(serde_json::Value::Object(out))
    }
}

/// Parse strict JSON: UTF-8, bounded, no floats, no duplicate object keys,
/// no trailing content.
pub fn parse_strict(bytes: &[u8], limits: &WireLimits) -> Result<serde_json::Value, InputError> {
    if bytes.len() > limits.max_bytes {
        return Err(InputError::new("$", "document byte limit exceeded"));
    }
    let budget = ParseBudget {
        limits: *limits,
        nodes: Cell::new(0),
    };
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let v = StrictSeed {
        budget: &budget,
        depth: 0,
    }
    .deserialize(&mut de)
    .map_err(|e| InputError::new("$", e.to_string()))?;
    de.end().map_err(|e| InputError::new("$", e.to_string()))?;
    Ok(v)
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
pub fn decode_admit<T: DeserializeOwned>(
    bytes: &[u8],
    limits: &WireLimits,
) -> Result<T, InputError> {
    let value = parse_strict(bytes, limits)?;
    serde_json::from_value(value).map_err(|e| InputError::new("$", e.to_string()))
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
    Ok(out)
}

fn check_format<T: WireDoc>(doc: Doc<T>) -> Result<T, InputError> {
    if doc.format != T::FORMAT {
        return Err(InputError::new(
            "format",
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
}

// CONTRACT-QUESTION: `Point` is declared in F6 but F0's `WorkScope::Subtree`
// needs it. F6 is out of scope for this run; the F6 text declaration is
// implemented verbatim here (only the type, no behaviour) because F0 cannot
// compile without it.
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
}

impl From<PointWire> for Point {
    fn from(w: PointWire) -> Point {
        match w {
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

// CONTRACT-QUESTION: `Obligation` and `Conflict` (F3), `ApplyReceipt` (F2),
// `Deps` (F6) and `Refusal` (F2) are referenced by F0/F1 but defined in
// frozen interfaces that are out of scope and still under review. They are
// declared as empty closed structs (`{}` on the wire) so F0/F1 compile; later
// lanes replace them. No golden vector may depend on their shape.
macro_rules! placeholder {
    ($($(#[$m:meta])* $name:ident),* $(,)?) => {$(
        $(#[$m])*
        #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct $name {}
    )*};
}

placeholder!(
    /// F3 placeholder.
    Obligation,
    /// F3 placeholder.
    Conflict,
    /// F2 placeholder.
    ApplyReceipt,
    /// F6 placeholder.
    Deps,
    /// F2 placeholder.
    Refusal,
);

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

/// Resource meter. Private counters; charging uses checked arithmetic
/// **before** work (F0). A fresh standalone command constructs one, internal
/// calls borrow it, a retry/replan sequence shares it.
#[derive(Clone, Debug)]
pub struct Meter {
    limits: MeterLimits,
    used: MeterLimits,
    depth_now: u32,
}

impl Meter {
    pub fn new(limits: MeterLimits) -> Self {
        Meter {
            limits,
            used: MeterLimits::default(),
            depth_now: 0,
        }
    }

    pub fn limits(&self) -> &MeterLimits {
        &self.limits
    }

    /// Consumption so far (`depth` is the high-water mark).
    pub fn used(&self) -> &MeterLimits {
        &self.used
    }

    /// Charge `n` units against a counted limit before doing the work. On
    /// refusal nothing is consumed and the exhausted [`Limit`] is returned.
    /// `Depth` is charged with [`Meter::enter`], `Profile` never by count.
    pub fn charge(&mut self, limit: Limit, n: u64) -> Result<(), Limit> {
        let (used, cap) = match limit {
            Limit::Work => (&mut self.used.work, self.limits.work),
            Limit::Bytes => (&mut self.used.bytes, self.limits.bytes),
            Limit::Firings => (&mut self.used.firings, self.limits.firings),
            Limit::Unions => (&mut self.used.unions, self.limits.unions),
            Limit::Rows => (&mut self.used.rows, self.limits.rows),
            Limit::Nulls => (&mut self.used.nulls, self.limits.nulls),
            Limit::Matches => (&mut self.used.matches, self.limits.matches),
            Limit::Attempts => (&mut self.used.attempts, self.limits.attempts),
            Limit::Depth | Limit::Profile => return Err(limit),
        };
        match used.checked_add(n) {
            Some(next) if next <= cap => {
                *used = next;
                Ok(())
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
impl Ord for Const {
    fn cmp(&self, other: &Self) -> Ordering {
        self.sort.cmp(&other.sort).then_with(|| {
            if matches!(self.sort, Sort::Attr { ty: Attr::Int }) {
                let key = |t: &str| t.parse::<i64>().ok();
                match (key(&self.text), key(&other.text)) {
                    (Some(a), Some(b)) => a.cmp(&b),
                    (None, Some(_)) => Ordering::Less,
                    (Some(_), None) => Ordering::Greater,
                    (None, None) => Ordering::Equal,
                }
                .then_with(|| self.text.as_bytes().cmp(other.text.as_bytes()))
            } else {
                self.text.as_bytes().cmp(other.text.as_bytes())
            }
        })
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

/// Constant before null (declaration order is the value order here).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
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
    pub left: Vec<Row>,
    pub interface: Vec<Row>,
    pub right: Vec<Row>,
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
// Declared-only interfaces (later lanes)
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

macro_rules! opaque {
    ($($(#[$m:meta])* $name:ident),* $(,)?) => {$(
        $(#[$m])*
        #[derive(Debug)]
        pub struct $name {
            _lane: (),
        }
    )*};
}

opaque!(
    /// Current schema's relations and equations (lane M0).
    Catalogue,
    /// Typed symbolic instance, one FD-normalized row per canonical key (lane M0).
    Instance,
    /// Verified scans and retained object resolution (lane P/E).
    PinnedStore,
    /// Result of a verified `scan_at` (lane M0).
    VerifiedInstance,
    /// Output of `check_pattern` (lane M0).
    CheckedPattern,
    /// Output of `check_template` (lane M0).
    CheckedTemplate,
);

pub fn check_pattern(_s: &Catalogue, _p: Pattern) -> Result<CheckedPattern, InputError> {
    unimplemented!("lane M0")
}

pub fn check_template(_s: &Catalogue, _t: Template) -> Result<CheckedTemplate, InputError> {
    unimplemented!("lane M0")
}

pub fn scan_at(
    _store: &PinnedStore,
    _pin: Pin,
    _expected: &WorldIds,
    _m: &mut Meter,
) -> Result<Run<VerifiedInstance>, Refusal> {
    unimplemented!("lane M0")
}

pub fn find(
    _i: &Instance,
    _p: &CheckedPattern,
    _q: &Query,
    _e: Engine,
    _m: &mut Meter,
) -> Result<MatchResult, InputError> {
    unimplemented!("lane M0")
}

pub fn instantiate(
    _at: &Scoped,
    _rows: &Rows,
    _t: &CheckedTemplate,
    _sel: &Selection,
    _found: &MatchResult,
    _m: &mut Meter,
) -> Result<Run<Vec<Rule2>>, Refusal> {
    unimplemented!("lane M0")
}

pub fn independent(
    _p: &PinnedStore,
    _base: Pin,
    _a: &Rule2,
    _b: &Rule2,
    _mode: OrderMode,
    _m: &mut Meter,
) -> Result<Run<Indep>, Refusal> {
    unimplemented!("lane M0")
}
