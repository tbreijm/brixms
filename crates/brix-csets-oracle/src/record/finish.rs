//! Check the read-only spec, row obligations and source-to-target witnesses.
//! Unrecognized constraints never produce a satisfied finish.
mod constraints;

use super::{keys, text};
use crate::dpo::GRows;
use crate::json::{canon, write_str, OErr, J};
use crate::matcher::Work;
use crate::model::hex;
use crate::policy::Schema2;
use brix_canon::{CanonWriter, Domain};

// FinalGoal has the publication wire format (compact struct order, sorted
// field maps). Unlike ReadOnlySpec it is hashed without a Doc wrapper.
fn append_field(out: &mut Vec<u8>, first: &mut bool, name: &str, value: &[u8]) {
    if !*first {
        out.push(b',');
    }
    *first = false;
    write_str(out, name);
    out.push(b':');
    out.extend_from_slice(value);
}

fn ordered_object(item: &J, names: &[&str], atom_arrays: &[&str]) -> Vec<u8> {
    let mut out = vec![b'{'];
    let mut first = true;
    for name in names {
        let Some(value) = item.get(name) else {
            continue;
        };
        let bytes = if atom_arrays.contains(name) {
            atom_array(value)
        } else {
            canon(value)
        };
        append_field(&mut out, &mut first, name, &bytes);
    }
    out.push(b'}');
    out
}

fn atom_array(value: &J) -> Vec<u8> {
    let J::Arr(items) = value else {
        return canon(value);
    };
    let mut out = vec![b'['];
    for (index, item) in items.iter().enumerate() {
        if index != 0 {
            out.push(b',');
        }
        out.extend_from_slice(&ordered_object(item, &["relation", "key", "fields"], &[]));
    }
    out.push(b']');
    out
}

fn goal_bytes(goal: &J) -> Vec<u8> {
    let mut bytes = vec![b'{'];
    for kind in [
        "tgds",
        "egds",
        "denials",
        "revisions",
        "st",
        "frame",
        "absent",
        "present",
    ] {
        let Some(J::Arr(items)) = goal.get(kind) else {
            continue;
        };
        if bytes.len() > 1 {
            bytes.push(b',');
        }
        write_str(&mut bytes, kind);
        bytes.extend_from_slice(b":[");
        for (index, item) in items.iter().enumerate() {
            if index != 0 {
                bytes.push(b',');
            }
            let names = match kind {
                "tgds" => &["name", "body", "head", "exists"][..],
                "egds" => &["name", "body", "a", "b"][..],
                "denials" => &["name", "body"][..],
                _ => &["item", "relation", "key", "fields", "head"][..],
            };
            let atom_arrays = if kind == "tgds" {
                &["body", "head"][..]
            } else if kind == "egds" || kind == "denials" {
                &["body"][..]
            } else {
                &[][..]
            };
            bytes.extend_from_slice(&ordered_object(item, names, atom_arrays));
        }
        bytes.push(b']');
    }
    if let Some(bound) = goal.get("intent").and_then(super::wire::bound) {
        if bytes.len() > 1 {
            bytes.push(b',');
        }
        bytes.extend_from_slice(br#""intent":"#);
        bytes.extend(bound);
    }
    bytes.push(b'}');
    bytes
}

fn goal_digest_of(goal: &J) -> String {
    let bytes = goal_bytes(goal);
    let mut writer = CanonWriter::new();
    writer.write_tag("brix.world.finish-goal@1");
    writer.write_bytes(&bytes);
    hex(writer.digest(Domain::Value).as_bytes())
}

// The request binds the declared spec in wire order, before normalization.
// Only tests are sets. Maps are sorted and atoms follow struct field order.
fn pattern_bytes(pattern: &J) -> Option<Vec<u8>> {
    let J::Obj(rows) = pattern.get("rows")? else {
        return None;
    };
    let J::Arr(tests) = pattern.get("tests")? else {
        return None;
    };
    let mut entries: Vec<_> = rows.iter().collect();
    entries.sort_by_key(|(label, _)| label);
    let mut bytes = br#"{"vars":"#.to_vec();
    bytes.extend(canon(pattern.get("vars")?));
    bytes.extend_from_slice(br#","rows":{"#);
    let mut first = true;
    for (label, atom) in entries {
        let row = ordered_object(atom, &["relation", "key", "fields"], &[]);
        append_field(&mut bytes, &mut first, label, &row);
    }
    bytes.extend_from_slice(br#"},"tests":"#);
    bytes.extend(canon(&J::Arr(crate::json::sort_set_by_canon(
        tests.clone(),
    ))));
    bytes.push(b'}');
    Some(bytes)
}

/// Called after the spec and goal have passed their closed shape checks.
pub(super) fn purpose_bytes(purpose: &J) -> Option<Vec<u8>> {
    let spec = purpose.get("spec")?;
    let mut bytes = br#"{"kind":"finish","spec":{"#.to_vec();
    for (index, kind) in ["target", "denials", "equalities"].iter().enumerate() {
        let J::Arr(items) = spec.get(kind)? else {
            return None;
        };
        if index != 0 {
            bytes.push(b',');
        }
        write_str(&mut bytes, kind);
        bytes.extend_from_slice(b":[");
        for (i, item) in items.iter().enumerate() {
            if i != 0 {
                bytes.push(b',');
            }
            if *kind == "denials" {
                bytes.extend(pattern_bytes(item)?);
                continue;
            }
            bytes.extend_from_slice(br#"{"body":"#);
            bytes.extend(pattern_bytes(item.get("body")?)?);
            if *kind == "target" {
                bytes.extend_from_slice(br#","head":"#);
                bytes.extend(pattern_bytes(item.get("head")?)?);
                bytes.extend_from_slice(br#","exists":"#);
                bytes.extend(canon(item.get("exists")?));
            } else {
                bytes.extend_from_slice(br#","a":"#);
                bytes.extend(canon(item.get("a")?));
                bytes.extend_from_slice(br#","b":"#);
                bytes.extend(canon(item.get("b")?));
            }
            bytes.push(b'}');
        }
        bytes.push(b']');
    }
    bytes.push(b'}');
    if let Some(goal) = purpose.get("goal") {
        bytes.extend_from_slice(br#","goal":"#);
        bytes.extend(goal_bytes(goal));
    }
    bytes.push(b'}');
    Some(bytes)
}

pub(super) fn check(
    purpose: &J,
    report: &J,
    policy: &Schema2,
    rows: &GRows,
    work: &mut Work,
) -> Result<Result<(), String>, OErr> {
    let refuse = |why: &str| Ok(Err(why.to_owned()));
    if !keys(purpose, &["kind", "spec"], &["goal"]) {
        return refuse("finish_purpose_invalid");
    }
    let Some(spec) = purpose.get("spec") else {
        return refuse("finish_spec_invalid");
    };
    let Some(spec_digest) = constraints::verified_digest(spec, policy, rows, work)? else {
        return refuse("finish_spec_violated");
    };
    let mut goal_digest = None;
    if let Some(goal) = purpose.get("goal") {
        let allowed = [
            "tgds",
            "egds",
            "denials",
            "revisions",
            "st",
            "frame",
            "present",
            "absent",
            "intent",
        ];
        let J::Obj(fields) = goal else {
            return refuse("finish_goal_invalid");
        };
        if fields.is_empty() || fields.iter().any(|(k, _)| !allowed.contains(&k.as_str())) {
            return refuse("finish_goal_not_yet_supported");
        }
        match constraints::check_final_goal(goal, policy, rows, work)? {
            Ok(()) => {}
            Err(reason) => return refuse(&reason),
        }
        for (kind, items) in fields {
            // Compared with the retained goal before the finish is checked.
            if kind == "intent" {
                continue;
            }
            let J::Arr(items) = items else {
                return refuse("finish_goal_invalid");
            };
            if items.is_empty() {
                return refuse("finish_goal_not_canonical");
            }
            // The logical constraints were already evaluated as a group
            // above, including the shared namespace of their names.
            if matches!(kind.as_str(), "tgds" | "egds" | "denials") {
                continue;
            }
            for item in items {
                if !work.charge(1) {
                    return Err(OErr::new("$.record.finish", "work"));
                }
                if kind == "st" {
                    if !keys(item, &["item", "relation", "head"], &["key"])
                        || text(item.get("item")).is_none()
                    {
                        return refuse("finish_goal_invalid");
                    }
                    let (Some(relation), Some(J::Obj(head))) =
                        (text(item.get("relation")), item.get("head"))
                    else {
                        return refuse("finish_goal_invalid");
                    };
                    let Some(rel) = policy.catalogue.relations.get(relation) else {
                        return refuse("finish_goal_unknown_relation");
                    };
                    if !head.iter().all(|(f, v)| {
                        (rel.attributes.contains_key(f) || rel.arrows.contains_key(f))
                            && matches!(v, J::Str(_))
                    }) {
                        return refuse("finish_goal_invalid");
                    }
                    let carries = |fields: &std::collections::BTreeMap<String, String>| {
                        head.iter().all(|(field, value)| {
                            text(Some(value)) == fields.get(field).map(String::as_str)
                        })
                    };
                    let found = match item.get("key") {
                        Some(J::Str(key)) => rows
                            .get(&(relation.to_owned(), key.clone()))
                            .is_some_and(carries),
                        None => {
                            if !work.charge(rows.len() as u64) {
                                return Err(OErr::new("$.record.finish", "work"));
                            }
                            rows.iter()
                                .any(|((r, _), fields)| r == relation && carries(fields))
                        }
                        _ => return refuse("finish_goal_invalid"),
                    };
                    if !found {
                        return refuse("finish_goal_violated");
                    }
                    continue;
                }
                let shape: &[&str] = match kind.as_str() {
                    "revisions" | "frame" => &["relation", "key", "fields"],
                    "present" => &["item", "relation", "key", "fields"],
                    "absent" => &["item", "relation", "key"],
                    _ => return refuse("finish_goal_not_yet_supported"),
                };
                if !keys(item, shape, &[]) {
                    return refuse("finish_goal_invalid");
                }
                if matches!(kind.as_str(), "present" | "absent") && text(item.get("item")).is_none()
                {
                    return refuse("finish_goal_invalid");
                }
                let (Some(relation), Some(key)) =
                    (text(item.get("relation")), text(item.get("key")))
                else {
                    return refuse("finish_goal_invalid");
                };
                if !policy.catalogue.relations.contains_key(relation) {
                    return refuse("finish_goal_unknown_relation");
                }
                let actual = rows.get(&(relation.to_owned(), key.to_owned()));
                if kind == "absent" {
                    if actual.is_some() {
                        return refuse("finish_goal_violated");
                    }
                } else {
                    let Some(J::Obj(expected)) = item.get("fields") else {
                        return refuse("finish_goal_violated");
                    };
                    if actual.is_none_or(|a| {
                        a.len() != expected.len()
                            || expected.iter().any(
                                |(k, v)| !matches!(v, J::Str(value) if a.get(k) == Some(value)),
                            )
                    }) {
                        return refuse("finish_goal_violated");
                    }
                }
            }
        }
        goal_digest = Some(goal_digest_of(goal));
    }
    if !keys(
        report,
        &["spec", "outcome"],
        if goal_digest.is_some() {
            &["goal"]
        } else {
            &[]
        },
    ) || text(report.get("spec")) != Some(spec_digest.as_str())
        || text(report.get("outcome")) != Some("satisfied")
        || text(report.get("goal")) != goal_digest.as_deref()
    {
        return refuse("finish_check_mismatch");
    }
    Ok(Ok(()))
}
