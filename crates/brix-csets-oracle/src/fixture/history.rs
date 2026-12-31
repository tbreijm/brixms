//! Authenticate the ancestors a retained migration intent reads. A revision
//! digest commits to its predecessor, so walking back from the trusted base
//! fixes every earlier pin. Row sets are accepted only where they rebuild the
//! relation roots of their revision. Neither step judges how an ancestor was
//! published: that remains relative to the trusted base.
use std::collections::BTreeMap;

use super::{ground, keys_exact, parent};
use crate::dpo::GRows;
use crate::json::{OErr, J};
use crate::matcher::Work;
use crate::model::{digest, Pin};
use crate::policy::Schema2;
use crate::record::Past;

const AT: &str = "$.history";

/// `brix.oracle.history@1` holds `revisions`, contiguous and ending just below
/// the base, and `snapshots`, a list of `{seq, rows}`. `Ok(None)` means the
/// supplied chain is not the base's own history.
pub(super) fn authenticate(
    base: (&Pin, Option<&J>, GRows),
    history: Option<&J>,
    schema: &Schema2,
    work: &mut Work,
    row_limit: u64,
) -> Result<Option<Past>, OErr> {
    let (pin, revision, rows) = base;
    let mut past = Past::new(pin, rows);
    let Some(history) = history else {
        return Ok(Some(past));
    };
    let parts = keys_exact(history, AT, &["revisions", "snapshots"])?;
    let (J::Arr(revisions), J::Arr(items)) = (parts[0], parts[1]) else {
        return Err(OErr::new(AT, "expected arrays"));
    };
    let mut snapshots = BTreeMap::new();
    for item in items {
        let parts = keys_exact(item, AT, &["seq", "rows"])?;
        let J::Int(seq) = parts[0] else {
            return Err(OErr::new(AT, "expected a revision number"));
        };
        let rows = ground(&J::obj(vec![("rows", parts[1].clone())]))?;
        if rows.len() as u64 > row_limit {
            return Err(OErr::new(AT, "rows"));
        }
        if snapshots.insert(*seq, rows).is_some() {
            return Err(OErr::new(AT, "duplicate snapshot"));
        }
    }
    let mut child = revision;
    let mut seq = pin.revision_seq;
    for revision in revisions.iter().rev() {
        let previous = match child.and_then(|c| c.get("previous_revision_digest")) {
            Some(j @ J::Str(_)) if seq > 0 => digest(j, AT)?,
            _ => return Ok(None),
        };
        seq -= 1;
        let ancestor = Pin {
            manifest_digest: pin.manifest_digest,
            revision_seq: seq,
            revision_digest: previous,
        };
        let rows = snapshots.remove(&i128::from(seq));
        if !parent::check(&ancestor, Some(revision), rows.as_ref(), schema, work)? {
            return Ok(None);
        }
        past.insert(&ancestor, rows);
        child = Some(revision);
    }
    // A snapshot of no supplied revision has nothing to be checked against.
    Ok(snapshots.is_empty().then_some(past))
}
