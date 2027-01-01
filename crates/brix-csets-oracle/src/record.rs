//! Independently replay steps, selection guards and supported finish and
//! formula-gate checks. The fixture binds policy, parent rows and ancestors to
//! the base, and a retained migration intent is re-derived from them.
//! Unsupported gate formulae and decision evidence are refused.

mod decision;
mod finish;
mod gates;
pub(crate) mod ground;
mod intent;
mod wire;

pub(crate) use intent::{planned_adoptions, Meters, Past};

use brix_canon::{CanonWriter, Domain};

use crate::dpo::{apply, GRows};
use crate::json::{OErr, J};
use crate::model::{dec_rule2, Rule2};
use crate::policy::{Admitted, Change, Schema2, UnitParent};

type Id = (String, String);

pub(crate) fn tuple_bytes(
    key_field: &str,
    key: &str,
    fields: &std::collections::BTreeMap<String, String>,
) -> Vec<u8> {
    let mut tuple_fields = fields.clone();
    tuple_fields.insert(key_field.to_owned(), key.to_owned());
    let mut tuple = CanonWriter::new();
    tuple.write_bytes(b"brix.tuple@1\0");
    tuple.write_uint(tuple_fields.len() as u64);
    for (field, value) in tuple_fields {
        tuple.write_str(&field);
        tuple.write_bytes(value.as_bytes());
    }
    tuple.finish()
}

fn logical_digest(rows: &GRows, policy: &Schema2) -> Option<String> {
    let mut writer = CanonWriter::new();
    writer.write_tag("brix.world.transition.logical-result@1");
    writer.write_uint(rows.len() as u64);
    for ((relation, key), fields) in rows {
        let rel = policy.catalogue.relations.get(relation)?;
        writer.write_str(relation);
        writer.write_str(key);
        writer.write_bytes(&tuple_bytes(&rel.key_field, key, fields));
    }
    Some(crate::model::hex(writer.digest(Domain::Value).as_bytes()))
}

fn changes(before: &GRows, after: &GRows) -> Vec<(Id, Change)> {
    let mut out = Vec::new();
    for (id, f) in before {
        match after.get(id) {
            None => out.push((id.clone(), Change::Remove)),
            Some(o) if o != f => out.push((id.clone(), Change::Update)),
            Some(_) => {}
        }
    }
    for id in after.keys().filter(|id| !before.contains_key(*id)) {
        out.push((id.clone(), Change::Add));
    }
    out
}

fn text(j: Option<&J>) -> Option<&str> {
    match j {
        Some(J::Str(s)) => Some(s),
        _ => None,
    }
}

fn keys(j: &J, required: &[&str], optional: &[&str]) -> bool {
    let J::Obj(fields) = j else { return false };
    required
        .iter()
        .all(|key| fields.iter().any(|(k, _)| k == key))
        && fields
            .iter()
            .all(|(k, _)| required.contains(&k.as_str()) || optional.contains(&k.as_str()))
}

/// `Ok(Ok(summary))` is a record the oracle independently accepts;
/// `Ok(Err(why))` names the first semantic discrepancy.
pub(crate) fn verify(
    record: &J,
    admitted: &Admitted,
    parent: &GRows,
    past: &Past,
    meters: &mut Meters,
    row_limit: u64,
    program_digest: crate::model::Digest32,
) -> Result<Result<J, String>, OErr> {
    let policy = &admitted.schema;
    let refuse = |why: &str| Ok(Err(why.to_owned()));
    if !keys(record, &["format", "request", "sites", "finish"], &[]) {
        return refuse("record_shape_invalid");
    }
    if text(record.get("format")) != Some("brix.world.proof-transition-record@2") {
        return refuse("record_has_the_wrong_format");
    }
    let Some(request) = record.get("request") else {
        return refuse("record_has_no_request");
    };
    if !keys(
        request,
        &[
            "base",
            "request_key",
            "expected_result_digest",
            "purpose",
            "steps",
        ],
        &["intent"],
    ) {
        return refuse("request_shape_invalid");
    }
    let Some(base) = request.get("base") else {
        return refuse("request_base_invalid");
    };
    let digest = |v: Option<&J>| matches!(v, Some(J::Str(s)) if s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    if !keys(
        base,
        &["manifest_digest", "revision_seq", "revision_digest"],
        &[],
    ) || !digest(base.get("manifest_digest"))
        || !digest(base.get("revision_digest"))
        || !matches!(base.get("revision_seq"), Some(J::Int(n)) if *n >= 0 && *n <= u64::MAX as i128)
    {
        return refuse("request_base_invalid");
    }
    let Some(J::Arr(steps)) = request.get("steps") else {
        return refuse("request_has_no_steps");
    };
    if steps.is_empty() || steps.len() > 64 {
        return refuse("request_step_count_is_out_of_bounds");
    }
    let Some(key) = text(request.get("request_key")) else {
        return refuse("request_key_invalid");
    };
    let issuing = key.starts_with("issue:");
    if key.is_empty() || key.len() > 256 {
        return refuse("request_key_invalid");
    }
    let purpose = request.get("purpose").expect("checked request shape");
    let finish_report = record.get("finish").expect("checked record shape");
    let purpose_finish = match text(purpose.get("kind")) {
        Some("direct") if keys(purpose, &["kind"], &[]) && matches!(finish_report, J::Null) => {
            false
        }
        Some("finish") if !issuing => true,
        Some("continue")
            if !issuing
                && keys(purpose, &["kind", "goal", "bindings", "adoptions"], &[])
                && matches!(finish_report, J::Null) =>
        {
            false
        }
        _ => return refuse("record_purpose_unsupported_or_invalid"),
    };
    // A Continue always retains its goal. A finish does exactly when it names
    // one, and a direct unit never does.
    let names_goal = match text(purpose.get("kind")) {
        Some("continue") => true,
        Some("finish") => purpose
            .get("goal")
            .is_some_and(|g| g.get("intent").is_some()),
        _ => false,
    };
    let pin = crate::model::dec_pin(base, "$.record.base")?;
    match (names_goal, request.get("intent")) {
        (false, None) => {}
        (true, Some(retained)) => {
            if let Err(why) = intent::check(purpose, retained, policy, &pin, past, meters)? {
                return Ok(Err(why));
            }
        }
        (true, None) => return refuse("named_goal_is_not_retained"),
        (false, Some(_)) => return refuse("retained_goal_is_not_named"),
    }
    let work = &mut *meters.work;

    // Re-stage every step with the oracle's own checked application.
    let mut results: Vec<GRows> = Vec::new();
    let mut rules = Vec::new();
    let mut step_changes: Vec<Vec<(Id, Change)>> = Vec::new();
    if parent.len() as u64 > row_limit {
        return Err(OErr::new("$.record", "rows"));
    }
    for (i, s) in steps.iter().enumerate() {
        let before = results.last().unwrap_or(parent);
        if !work.charge(1 + before.len() as u64) {
            return Err(OErr::new("$.record", "work"));
        }
        let (body, legacy) = match s.get("form") {
            Some(J::Str(f)) if f == "rule2" && keys(s, &["form", "rule"], &[]) => {
                (s.get("rule").unwrap(), false)
            }
            None if keys(s, &["left", "interface", "right"], &[]) => (s, true),
            _ => return refuse("step_shape_invalid"),
        };
        let rule: Rule2 = dec_rule2(body, &format!("$.request.steps[{i}]"))?;
        if [&rule.left, &rule.interface, &rule.right]
            .iter()
            .any(|side| {
                side.windows(2)
                    .any(|w| (&w[0].relation, &w[0].key) >= (&w[1].relation, &w[1].key))
            })
        {
            return refuse("step_rows_not_canonical");
        }
        if legacy
            && rule
                .interface
                .iter()
                .any(|row| !rule.left.contains(row) || !rule.right.contains(row))
        {
            return refuse("legacy_interface_must_match_complete_rows");
        }
        if !work.charge((rule.left.len() + rule.interface.len() + rule.right.len()) as u64) {
            return Err(OErr::new("$.record", "work"));
        }
        let after = match apply(&admitted.dpo, before, &rule) {
            Ok(a) => a,
            Err(r) => return refuse(&format!("step_{i}_is_refused_by_the_checked_dpo:{r:?}")),
        };
        if after.len() as u64 > row_limit {
            return Err(OErr::new("$.record", "rows"));
        }
        step_changes.push(changes(before, &after));
        results.push(after);
        rules.push(rule);
    }
    if step_changes.iter().all(Vec::is_empty) {
        return refuse("an_identity_trace_is_never_a_revision");
    }
    let last = results.last().expect("non-empty");
    let net = changes(parent, last);
    if !admitted.check_ordered_unit(
        (parent, &results, &rules),
        UnitParent::Pinned(&pin),
        issuing,
        work,
    )? {
        return refuse("unit_policy_denied");
    }
    let Some(parent_digest) = logical_digest(parent, policy) else {
        return refuse("parent_has_unknown_relation");
    };
    let mut digests = Vec::with_capacity(results.len());
    for rows in &results {
        let Some(digest) = logical_digest(rows, policy) else {
            return refuse("result_has_unknown_relation");
        };
        digests.push(digest);
    }
    if text(request.get("expected_result_digest")) != digests.last().map(String::as_str) {
        return refuse("expected_result_digest_mismatch");
    }

    // Sites: one per step, then Net, then Finish iff the purpose is a finish.
    if purpose_finish {
        if let Err(why) = finish::check(purpose, finish_report, policy, last, work)? {
            return Ok(Err(why));
        }
    }
    let Some(J::Arr(sites)) = record.get("sites") else {
        return refuse("record_has_no_sites");
    };
    let expected_sites = steps.len() + 1 + usize::from(purpose_finish);
    if sites.len() != expected_sites {
        return refuse("site_count_differs_from_the_derivation");
    }
    // Every report binds the same request, regardless of site.
    let request_digest = if policy.policy.gates.is_empty() {
        None
    } else {
        gates::request_digest(request)
    };
    for (n, site) in sites.iter().enumerate() {
        if !keys(site, &["site", "before", "after", "reports"], &[]) {
            return refuse(&format!("site_{n}_shape_invalid"));
        }
        let want = if n < steps.len() {
            ("step", Some(n as i128))
        } else if n == steps.len() {
            ("net", None)
        } else {
            ("finish", None)
        };
        let s = site.get("site");
        if s.is_none_or(|s| {
            !keys(
                s,
                if n < steps.len() {
                    &["kind", "index"]
                } else {
                    &["kind"]
                },
                &[],
            )
        }) {
            return refuse(&format!("site_{n}_tag_invalid"));
        }
        let kind = text(s.and_then(|x| x.get("kind")));
        let idx = match s.and_then(|x| x.get("index")) {
            Some(J::Int(i)) => Some(*i),
            _ => None,
        };
        if kind != Some(want.0) || idx != want.1 {
            return refuse(&format!("site_{n}_is_misplaced"));
        }
        let (before, after) = if n < steps.len() {
            (
                if n == 0 {
                    &parent_digest
                } else {
                    &digests[n - 1]
                },
                &digests[n],
            )
        } else if n == steps.len() {
            (&parent_digest, digests.last().expect("non-empty"))
        } else {
            let last = digests.last().expect("non-empty");
            (last, last)
        };
        if text(site.get("before")) != Some(before) || text(site.get("after")) != Some(after) {
            return refuse(&format!("site_{n}_digest_mismatch"));
        }
        // Required gates at this site, derived from the policy alone.
        let set: &[(Id, Change)] = if n < steps.len() {
            &step_changes[n]
        } else if n == steps.len() {
            &net
        } else {
            &[]
        };
        let Some(reports) = site.get("reports") else {
            return refuse("gate_reports_malformed");
        };
        let gate_site = gates::Site {
            policy,
            base,
            request_digest,
            site: s.expect("checked site"),
            before,
            after,
            unit_result: digests.last().expect("nonempty"),
            parent_digest: &parent_digest,
            changes: set,
            net: n == steps.len(),
            finish: want.0 == "finish",
            program: program_digest,
            parent,
            result: if n < steps.len() { &results[n] } else { last },
        };
        if let Err(why) = gates::check(gate_site, reports, work)? {
            return Ok(Err(why));
        }
    }
    Ok(Ok(J::obj(vec![
        ("verified", J::Bool(true)),
        ("scope", J::s("relative_to_supplied_base")),
        ("steps", J::Int(steps.len() as i128)),
        ("sites", J::Int(sites.len() as i128)),
        ("intent_checked", J::Bool(names_goal)),
    ])))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::{parse, Limits};
    use crate::matcher::Work;
    use crate::model::{doc_digest, hex};

    fn j(s: &str) -> J {
        parse(s.as_bytes(), &Limits::BETA1).unwrap()
    }

    #[test]
    fn direct_add_is_verified_conditionally_and_tampered_result_is_refused() {
        let profile = j(
            r#"{"relations":64,"fields":32,"path":16,"rows":10000,"scan_bytes":8388608,"record_bytes":1048576,"document_bytes":8388608,"json_depth":64,"json_nodes":262144,"json_fan_out":65536,"pattern_rows":32,"pattern_vars":128,"tests":64,"path_classes":4096}"#,
        );
        let profile_digest = hex(&doc_digest("brix.world.replay-profile@1", &profile));
        let schema_json = format!(
            r#"{{"catalogue":{{"relations":{{"A":{{"key_field":"id","attributes":{{}},"arrows":{{}}}}}},"equations":[]}},"policy":{{"actions":[{{"on":{{"relation":"A","change":"add"}},"grant":{{"kind":"schema_permit","name":"add"}},"authorization":[],"integrity":[],"successors":[],"selection_guard":null}},{{"on":{{"relation":"A","change":"remove"}},"grant":{{"kind":"deny"}},"authorization":[],"integrity":[],"successors":[],"selection_guard":null}},{{"on":{{"relation":"A","change":"update"}},"grant":{{"kind":"deny"}},"authorization":[],"integrity":[],"successors":[],"selection_guard":null}}],"immutable_fields":[],"gates":{{}},"denials":[]}},"profile":{{"format":"brix.world.replay-profile@1","digest":"{profile_digest}"}}}}"#
        );
        let policy = crate::policy::dec_schema(&j(&schema_json), "$").unwrap();
        let admitted = Admitted::new(policy, |_| None).unwrap();
        let parent = GRows::new();
        let mut after = GRows::new();
        after.insert(("A".into(), "a".into()), Default::default());
        let before_digest = logical_digest(&parent, &admitted.schema).unwrap();
        let after_digest = logical_digest(&after, &admitted.schema).unwrap();
        let record = j(&format!(
            r#"{{"format":"brix.world.proof-transition-record@2","request":{{"base":{{"manifest_digest":"{before_digest}","revision_seq":0,"revision_digest":"{before_digest}"}},"request_key":"request","expected_result_digest":"{after_digest}","purpose":{{"kind":"direct"}},"steps":[{{"form":"rule2","rule":{{"left":[],"interface":[],"right":[{{"id":{{"relation":"A","key":"a"}},"fields":{{}}}}]}}}}]}},"sites":[{{"site":{{"kind":"step","index":0}},"before":"{before_digest}","after":"{after_digest}","reports":[]}},{{"site":{{"kind":"net"}},"before":"{before_digest}","after":"{after_digest}","reports":[]}}],"finish":null}}"#
        ));
        let base = crate::model::Pin {
            manifest_digest: [0; 32],
            revision_seq: 0,
            revision_digest: [0; 32],
        };
        let past = Past::new(&base, parent.clone());
        let run = |record: &J, mut work: Work, row_limit: u64| {
            let mut meters = Meters {
                work: &mut work,
                firings: &mut Work::unbounded(),
                unions: &mut Work::unbounded(),
            };
            verify(
                record,
                &admitted,
                &parent,
                &past,
                &mut meters,
                row_limit,
                [0; 32],
            )
        };
        let check = |r: &J| run(r, Work::unbounded(), u64::MAX).unwrap();
        assert!(check(&record).is_ok());
        for key in [String::new(), "a".repeat(257)] {
            let mut invalid = record.clone();
            if let J::Obj(fields) = &mut invalid {
                if let J::Obj(request) =
                    &mut fields.iter_mut().find(|(k, _)| k == "request").unwrap().1
                {
                    request
                        .iter_mut()
                        .find(|(k, _)| k == "request_key")
                        .unwrap()
                        .1 = J::Str(key);
                }
            }
            assert_eq!(check(&invalid).unwrap_err(), "request_key_invalid");
        }
        let mut partial_interface = record.clone();
        if let J::Obj(fields) = &mut partial_interface {
            if let J::Obj(request) = &mut fields.iter_mut().find(|(k, _)| k == "request").unwrap().1
            {
                request.iter_mut().find(|(k, _)| k == "steps").unwrap().1 = j(
                    r#"[{"left":[{"id":{"relation":"A","key":"a"},"fields":{"x":"1"}}],"interface":[{"id":{"relation":"A","key":"a"},"fields":{}}],"right":[{"id":{"relation":"A","key":"a"},"fields":{"x":"1"}}]}]"#,
                );
            }
        }
        assert_eq!(
            check(&partial_interface).unwrap_err(),
            "legacy_interface_must_match_complete_rows"
        );
        assert_eq!(
            run(&record, Work::unbounded(), 0).unwrap_err().reason,
            "rows"
        );
        assert_eq!(
            run(&record, Work::new(0), u64::MAX).unwrap_err().reason,
            "work"
        );
        let mut tampered = record.clone();
        if let J::Obj(fields) = &mut tampered {
            if let J::Arr(sites) = &mut fields.iter_mut().find(|(k, _)| k == "sites").unwrap().1 {
                if let J::Obj(site) = &mut sites[1] {
                    site.iter_mut().find(|(k, _)| k == "after").unwrap().1 = J::s(&before_digest);
                }
            }
        }
        assert!(check(&tampered).is_err());
    }
}
