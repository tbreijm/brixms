//! Independent F6 impact classification (`impact`).
//!
//! Given the rows at two points, the identity coordinates that changed, and
//! each claim's retained dependency footprint (`Deps`) with its target at the
//! source, the oracle reconstructs the exact delta by a full scan-diff, then
//! classifies every claim:
//!
//! * `Stable` only for a complete, comparable footprint (every locus is the
//!   source point on the source side), with no read row, scan extent or
//!   identity coordinate touched by the delta, and identities attested when
//!   the footprint carries any;
//! * `MayChange` with the exact hits (row, whole-relation scan, keyed
//!   incoming extent hit by the old or the new side of an edit, identity);
//! * `Changed` when a hit exists and the complete destination reevaluation
//!   (supplied by the harness as the claim's target there) differs from the
//!   source target;
//! * `Unknown` with named reasons for anything not comparable or complete.
//!
//! Membership follows the endpoint inventories: absence counts only in a
//! complete endpoint inventory. The verification of the retained footprint
//! (an independent extractor replay) is the caller's: a footprint it could
//! not verify is passed as `null` and is `Unknown`.
//!
//! A verified footprint supplies `loci`, `rows`, `scans`, `idents`, `gaps` and
//! `complete` from the replayed dependencies.
//!
//! Input (`claims`, `brix.oracle.impact@1`):
//! `{"from":Point,"to":Point,"identities":[{dimension,name,old,new}],
//! "identities_attested":bool,"before_complete":bool,"after_complete":bool,
//! "claims":[{"key":ClaimKey,"before":{"target_id":hex}|null,
//! "after":{"target_id":hex}|null,"deps":Deps|null,"after_value":hex|null}]}`;
//! `before` and `after` are `brix.oracle.rows@1` documents.

use std::collections::BTreeSet;

use crate::dpo::GRows;
use crate::json::{canon, sort_set_by_canon, OErr, J};
use crate::matcher::Work;

type Id = (String, String);

fn err<T>(path: &str, why: &str) -> Result<T, OErr> {
    Err(OErr::new(path, why))
}

fn text(j: Option<&J>, path: &str) -> Result<String, OErr> {
    match j {
        Some(J::Str(s)) => Ok(s.clone()),
        _ => err(path, "expected a string"),
    }
}

fn id_of(j: Option<&J>, path: &str) -> Result<Id, OErr> {
    let Some(j) = j else {
        return err(path, "missing row id");
    };
    Ok((
        text(j.get("relation"), &format!("{path}.relation"))?,
        text(j.get("key"), &format!("{path}.key"))?,
    ))
}

fn id_j(id: &Id) -> J {
    J::obj(vec![("relation", J::s(&id.0)), ("key", J::s(&id.1))])
}

fn fields_j(f: &Option<std::collections::BTreeMap<String, String>>) -> J {
    match f {
        None => J::Null,
        Some(m) => J::Obj(m.iter().map(|(k, v)| (k.clone(), J::s(v))).collect()),
    }
}

/// One edit of the exact delta.
struct Edit {
    id: Id,
    old: Option<std::collections::BTreeMap<String, String>>,
    new: Option<std::collections::BTreeMap<String, String>>,
}

/// Every difference between two ground row maps, by row id.
fn scan_diff(before: &GRows, after: &GRows) -> Vec<Edit> {
    let ids: BTreeSet<&Id> = before.keys().chain(after.keys()).collect();
    ids.into_iter()
        .filter(|i| before.get(*i) != after.get(*i))
        .map(|i| Edit {
            id: i.clone(),
            old: before.get(i).cloned(),
            new: after.get(i).cloned(),
        })
        .collect()
}

struct IdChange {
    dimension: String,
    name: String,
    old: J,
    new: J,
}

fn field_is(
    f: &Option<std::collections::BTreeMap<String, String>>,
    arrow: &str,
    key: &str,
) -> bool {
    f.as_ref()
        .and_then(|m| m.get(arrow))
        .is_some_and(|v| v == key)
}

fn hit(precision: &str, row: Option<&Id>, extent: Option<&J>, dimension: Option<&str>) -> J {
    J::obj(vec![
        ("precision", J::s(precision)),
        ("row", row.map_or(J::Null, id_j)),
        ("extent", extent.cloned().unwrap_or(J::Null)),
        ("dimension", dimension.map_or(J::Null, J::s)),
    ])
}

fn list<'a>(j: &'a J, key: &str) -> &'a [J] {
    match j.get(key) {
        Some(J::Arr(v)) => v,
        _ => &[],
    }
}

/// Every place the footprint meets the delta.
fn hits(deps: &J, edits: &[Edit], idents: &[IdChange]) -> Result<Vec<J>, OErr> {
    let mut out = Vec::new();
    for e in edits {
        for r in list(deps, "rows") {
            if id_of(r.get("row"), "$.deps.rows.row")? == e.id {
                out.push(hit("row", Some(&e.id), None, None));
            }
        }
        for s in list(deps, "scans") {
            let ext = s
                .get("extent")
                .ok_or_else(|| OErr::new("$.deps.scans.extent", "missing field"))?;
            let rel = text(ext.get("relation"), "$.deps.scans.extent.relation")?;
            let (hit_it, precision) = match text(ext.get("kind"), "$.deps.scans.extent.kind")?
                .as_str()
            {
                "all" => (rel == e.id.0, "relation"),
                "incoming" => {
                    let arrow = text(ext.get("arrow"), "$.deps.scans.extent.arrow")?;
                    let key = text(ext.get("key"), "$.deps.scans.extent.key")?;
                    (
                        rel == e.id.0
                            && (field_is(&e.old, &arrow, &key) || field_is(&e.new, &arrow, &key)),
                        "extent",
                    )
                }
                _ => return err("$.deps.scans.extent.kind", "unknown extent"),
            };
            if hit_it {
                out.push(hit(precision, Some(&e.id), Some(ext), None));
            }
        }
    }
    for i in list(deps, "idents") {
        let (dimension, name) = (
            text(i.get("dimension"), "$.deps.idents.dimension")?,
            text(i.get("name"), "$.deps.idents.name")?,
        );
        for c in idents {
            if c.dimension == dimension && c.name == name && canon(&c.old) != canon(&c.new) {
                out.push(hit("identity", None, None, Some(&dimension)));
            }
        }
    }
    Ok(sort_set_by_canon(out))
}

fn unknown(reasons: BTreeSet<String>) -> J {
    J::kind(
        "unknown",
        vec![("reasons", J::Arr(reasons.into_iter().map(J::Str).collect()))],
    )
}

/// Classify one footprint against the exact delta.
#[allow(clippy::too_many_arguments)]
fn classify(
    deps: &J,
    from: &J,
    edits: &[Edit],
    idents: &[IdChange],
    attested: bool,
) -> Result<J, OErr> {
    let mut reasons = BTreeSet::new();
    let loci = list(deps, "loci");
    for l in loci {
        let side = text(l.get("side"), "$.deps.loci.side")?;
        if side != "source" {
            reasons.insert(format!("unaligned_locus:{side}"));
        } else if l.get("at").map(canon) != Some(canon(from)) {
            reasons.insert("deps_point_is_not_delta_source".to_owned());
        }
    }
    if loci.is_empty() {
        reasons.insert("no_locus".to_owned());
    }
    if !reasons.is_empty() {
        return Ok(unknown(reasons));
    }
    let found = hits(deps, edits, idents)?;
    if !found.is_empty() {
        return Ok(J::kind("may_change", vec![("hits", J::Arr(found))]));
    }
    if !matches!(deps.get("complete"), Some(J::Bool(true))) {
        let mut r: BTreeSet<String> = list(deps, "gaps")
            .iter()
            .filter_map(|g| match g {
                J::Str(s) => Some(s.clone()),
                _ => None,
            })
            .collect();
        r.insert("incomplete_dependency_record".to_owned());
        return Ok(unknown(r));
    }
    if !list(deps, "idents").is_empty() && !attested {
        return Ok(unknown(BTreeSet::from([
            "identity_coordinates_unattested".to_owned()
        ])));
    }
    Ok(J::kind("stable", vec![]))
}

pub fn impact(
    claims: &J,
    before: &GRows,
    after: &GRows,
    work: &mut Work,
) -> Result<Result<J, &'static str>, OErr> {
    if !work.charge((before.len() + after.len()) as u64 + 1) {
        return Ok(Err("work"));
    }
    let from = claims
        .get("from")
        .ok_or_else(|| OErr::new("$.claims.from", "missing field"))?;
    let edits = scan_diff(before, after);
    let mut idents = Vec::new();
    for (i, c) in list(claims, "identities").iter().enumerate() {
        let p = format!("$.claims.identities[{i}]");
        idents.push(IdChange {
            dimension: text(c.get("dimension"), &p)?,
            name: text(c.get("name"), &p)?,
            old: c.get("old").cloned().unwrap_or(J::Null),
            new: c.get("new").cloned().unwrap_or(J::Null),
        });
    }
    let flag = |k: &str| matches!(claims.get(k), Some(J::Bool(true)));
    let (attested, before_complete, after_complete) = (
        flag("identities_attested"),
        flag("before_complete"),
        flag("after_complete"),
    );
    let mut out = Vec::new();
    for (i, c) in list(claims, "claims").iter().enumerate() {
        if !work.charge(1) {
            return Ok(Err("work"));
        }
        let p = format!("$.claims.claims[{i}]");
        let key = c
            .get("key")
            .ok_or_else(|| OErr::new(format!("{p}.key"), "missing field"))?;
        let target = |side: &str| -> Result<Option<String>, OErr> {
            match c.get(side) {
                None | Some(J::Null) => Ok(None),
                Some(o) => Ok(Some(text(
                    o.get("target_id"),
                    &format!("{p}.{side}.target_id"),
                )?)),
            }
        };
        let (b, a) = (target("before")?, target("after")?);
        let membership = match (&b, &a) {
            (Some(_), Some(_)) => "present_both",
            (None, Some(_)) if before_complete => "appeared",
            (Some(_), None) if after_complete => "disappeared",
            _ => "unknown",
        };
        let mut value = match (&b, c.get("deps")) {
            (None, _) => unknown(BTreeSet::from(["no_source_claim".to_owned()])),
            (Some(_), None | Some(J::Null)) => unknown(BTreeSet::from(["missing_deps".to_owned()])),
            (Some(_), Some(deps)) => classify(deps, from, &edits, &idents, attested)?,
        };
        if membership == "disappeared"
            && matches!(value.get("kind"), Some(J::Str(k)) if k == "stable")
        {
            value = unknown(BTreeSet::from([
                "disappeared_without_dependency_hit".to_owned()
            ]));
        }
        if let (Some(J::Str(k)), Some(b)) = (value.get("kind"), &b) {
            if k == "may_change" {
                if let Some(J::Str(now)) = c.get("after_value") {
                    if now != b {
                        value = J::kind("changed", vec![("before", J::s(b)), ("after", J::s(now))]);
                    }
                }
            }
        }
        out.push(J::obj(vec![
            ("key", key.clone()),
            ("membership", J::s(membership)),
            ("value_impact", value),
        ]));
    }
    let edits_j = J::Arr(
        edits
            .iter()
            .map(|e| {
                J::obj(vec![
                    ("id", id_j(&e.id)),
                    ("old", fields_j(&e.old)),
                    ("new", fields_j(&e.new)),
                ])
            })
            .collect(),
    );
    out.sort_by_key(|c| canon(c.get("key").unwrap_or(&J::Null)));
    Ok(Ok(J::obj(vec![
        ("edits", edits_j),
        ("claims", J::Arr(out)),
    ])))
}
