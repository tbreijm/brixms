//! Reconstruct a transition revision from the expected pin and supplied rows.
//! Compute each relation root in bulk from sorted paths, independently of
//! the persistent store's incremental writes and lazy node representation.

use super::{keys_exact, text, unhex};
use crate::dpo::GRows;
use crate::json::{OErr, J};
use crate::matcher::Work;
use crate::model::{digest, Digest32, Pin};
use crate::policy::Schema2;
use brix_canon::{CanonWriter, Digest, Domain};
use std::collections::BTreeMap;

const REVISION: &str = "brix.world.transition.revision@1";
const AT: &str = "$.revision";

struct Entry {
    path: Digest32,
    key: Vec<u8>,
    tuple: Vec<u8>,
}

impl Entry {
    fn digit(&self, n: usize) -> u8 {
        if n.is_multiple_of(2) {
            self.path[n / 2] >> 4
        } else {
            self.path[n / 2] & 15
        }
    }
}

fn root(entries: &[Entry], depth: usize) -> Digest {
    let Some(first) = entries.first() else {
        return Digest::of(Domain::Value, b"brix:trie:empty:v1");
    };
    let mut w = CanonWriter::new();
    if first.path == entries[entries.len() - 1].path {
        let single = entries.len() == 1;
        w.write_tag(if single {
            "brix:trie:leaf:v1"
        } else {
            "brix:trie:collision:v1"
        });
        w.write_bytes(&first.path);
        if !single {
            w.write_uint(entries.len() as u64);
        }
        for e in entries {
            w.write_bytes(&e.key);
            w.write_bytes(&e.tuple);
        }
    } else {
        // Sorted endpoints determine the exact shared prefix of the range.
        let last = &entries[entries.len() - 1];
        let split = (depth..64)
            .find(|&n| first.digit(n) != last.digit(n))
            .expect("distinct paths");
        w.write_tag("brix:trie:branch:v1");
        w.write_uint((split - depth) as u64);
        for n in depth..split {
            w.write_uint(first.digit(n) as u64);
        }
        let mut bitmap = 0u16;
        let mut children = Vec::new();
        for group in entries.chunk_by(|a, b| a.digit(split) == b.digit(split)) {
            bitmap |= 1 << group[0].digit(split);
            children.push(root(group, split + 1));
        }
        w.write_uint(u64::from(bitmap));
        for child in children {
            w.write_bytes(child.as_bytes());
        }
    }
    w.digest(Domain::Value)
}

fn header(seq: u64, timestamp: &str, idempotency_key: &str) -> CanonWriter {
    let mut w = CanonWriter::new();
    w.write_tag("brix.world.revision@1");
    w.write_ident(REVISION);
    w.write_uint(seq);
    w.write_str(timestamp);
    w.write_uint(seq.saturating_sub(1));
    w.write_str(idempotency_key);
    w
}

fn genesis(pin: &Pin) -> bool {
    let mut w = header(0, "genesis", "genesis");
    // No batch, predecessor, relation roots, indexes, decisions or changes.
    for _ in 0..6 {
        w.write_uint(0);
    }
    w.write_uint(1); // committed
    w.write_bytes(&pin.manifest_digest);
    w.write_uint(0); // no transition
    w.digest(Domain::Value).as_bytes() == &pin.revision_digest
}

fn charge(work: &mut Work, units: usize) -> Result<(), OErr> {
    work.charge(units as u64)
        .then_some(())
        .ok_or_else(|| OErr::new(AT, "work"))
}

/// Check a revision against its pin. With `rows`, the relation roots and counts
/// are rebuilt. Without them only the revision's own commitment is checked,
/// which is enough to follow the chain to its predecessor.
pub(super) fn check(
    pin: &Pin,
    revision: Option<&J>,
    rows: Option<&GRows>,
    schema: &Schema2,
    work: &mut Work,
) -> Result<bool, OErr> {
    charge(work, 1 + rows.map_or(0, GRows::len))?;
    let empty = rows.is_none_or(GRows::is_empty);
    if pin.revision_seq == 0 && revision.is_none() {
        return Ok(empty && genesis(pin));
    }
    let Some(rev) = revision else {
        return Ok(false);
    };
    keys_exact(
        rev,
        AT,
        &[
            "schema",
            "seq",
            "timestamp",
            "expected_base_revision",
            "idempotency_key",
            "batch_digest",
            "program_digest",
            "previous_revision_digest",
            "relation_roots",
            "relation_cardinalities",
            "secondary_index_roots",
            "decision_root",
            "changed_keys",
            "status",
            "decision_delta_digest",
            "exec_profile_digest",
            "revision_digest",
            "transition_manifest_digest",
            "transition_digest",
        ],
    )?;
    let get = |k| rev.get(k).expect("checked revision fields");
    let seq = pin.revision_seq;
    if get("schema") != &J::s(REVISION)
        || get("seq") != &J::Int(i128::from(seq))
        || get("expected_base_revision") != &J::Int(i128::from(seq.saturating_sub(1)))
        || digest(get("transition_manifest_digest"), AT)? != pin.manifest_digest
        || digest(get("revision_digest"), AT)? != pin.revision_digest
        || get("status") != &J::obj(vec![("status", J::s("committed"))])
        || get("secondary_index_roots") != &J::obj(vec![])
        || [
            "program_digest",
            "decision_root",
            "decision_delta_digest",
            "exec_profile_digest",
        ]
        .iter()
        .any(|k| get(k) != &J::Null)
    {
        return Ok(false);
    }
    let timestamp = text(get("timestamp"), AT)?;
    let key = text(get("idempotency_key"), AT)?;
    let (J::Obj(roots), J::Obj(cards), J::Obj(changed)) = (
        get("relation_roots"),
        get("relation_cardinalities"),
        get("changed_keys"),
    ) else {
        return Ok(false);
    };
    if seq == 0 {
        return Ok(empty
            && genesis(pin)
            && timestamp == "genesis"
            && key == "genesis"
            && roots.is_empty()
            && cards.is_empty()
            && changed.is_empty()
            && [
                "previous_revision_digest",
                "batch_digest",
                "transition_digest",
            ]
            .iter()
            .all(|k| get(k) == &J::Null));
    }
    let relations = &schema.catalogue.relations;
    if roots.len() != relations.len() || cards.len() != relations.len() {
        return Ok(false);
    }
    let mut w = header(seq, timestamp, key);
    for field in ["batch_digest", "previous_revision_digest"] {
        w.write_uint(1);
        w.write_bytes(&digest(get(field), AT)?);
    }
    let mut by_relation: BTreeMap<&str, Vec<Entry>> = BTreeMap::new();
    for ((name, key), fields) in rows.into_iter().flatten() {
        let Some(rel) = relations.get(name) else {
            return Ok(false);
        };
        let mut raw = CanonWriter::new();
        raw.write_str(key);
        let encoded = raw.finish();
        let mut path = CanonWriter::new();
        path.write_bytes(&encoded);
        by_relation.entry(name).or_default().push(Entry {
            path: *path.digest(Domain::Value).as_bytes(),
            key: encoded,
            tuple: crate::record::tuple_bytes(&rel.key_field, key, fields),
        });
    }
    w.write_uint(relations.len() as u64);
    for name in relations.keys() {
        let mut entries = by_relation.remove(name.as_str()).unwrap_or_default();
        entries.sort_unstable_by(|a, b| (&a.path, &a.key).cmp(&(&b.path, &b.key)));
        let (Some(claimed), Some(J::Int(count))) = (
            get("relation_roots").get(name),
            get("relation_cardinalities").get(name),
        ) else {
            return Ok(false);
        };
        let (claimed, Ok(count)) = (digest(claimed, AT)?, u64::try_from(*count)) else {
            return Ok(false);
        };
        if rows.is_some()
            && (&claimed != root(&entries, 0).as_bytes() || count != entries.len() as u64)
        {
            return Ok(false);
        }
        w.write_ident(name);
        w.write_bytes(&claimed);
        w.write_uint(count);
    }
    w.write_uint(0); // no indexes
    w.write_uint(0); // no decision root
    w.write_uint(changed.len() as u64);
    for (name, keys) in changed
        .iter()
        .map(|(k, v)| (k, v))
        .collect::<BTreeMap<_, _>>()
    {
        let J::Arr(keys) = keys else { return Ok(false) };
        if !relations.contains_key(name) {
            return Ok(false);
        }
        charge(work, keys.len())?;
        w.write_ident(name);
        w.write_uint(keys.len() as u64);
        for key in keys {
            w.write_bytes(&unhex(text(key, AT)?, AT)?);
        }
    }
    w.write_uint(1); // committed
    w.write_bytes(&pin.manifest_digest);
    w.write_uint(1);
    w.write_bytes(&digest(get("transition_digest"), AT)?);
    Ok(w.digest(Domain::Value).as_bytes() == &pin.revision_digest)
}
