//! F2 public `Schema2` / `Policy` / `Permits`: production against independent
//! oracle bytes, strictness, checked admission, and a managed round trip.

use std::collections::BTreeMap;
use std::path::PathBuf;

use brix_csets_oracle::policy as op;
use brix_kb::world::transition_contract as tc;
use brix_kb::world::transition_contract::{Meter, MeterLimits, Run};
use brix_kb::world::transition_policy as tp;
use brix_kb::world::transition_preview::proof_publication::v2 as proof;
use brix_kb::world::transition_preview::{current_base, PreviewError, RowId, Rows, Rule};
use brix_kernel::Budget;
use serde_json::{json, Value as J};

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

fn d(byte: &str) -> String {
    byte.repeat(32)
}

fn pat(rows: J, vars: J, tests: J) -> J {
    json!({"vars": vars, "rows": rows, "tests": tests})
}

fn var(name: &str) -> J {
    json!({"kind": "var", "value": name})
}

fn int(n: i64) -> J {
    json!({"kind": "const", "value": {"sort": {"kind": "attr", "ty": "int"}, "text": n.to_string()}})
}

fn r_pattern(tests: J) -> J {
    pat(
        json!({"r": {"relation": "R", "key": var("k"), "fields": {"n": var("n")}}}),
        json!({"k": {"kind": "key", "relation": "R"}, "n": {"kind": "attr", "ty": "int"}}),
        tests,
    )
}

fn template() -> tc::Template {
    serde_json::from_value(json!({
        "left": r_pattern(json!([])),
        "keep": [], "set_attrs": {}, "add": {}, "preserved_alias_groups": []
    }))
    .unwrap()
}

fn lookup(r: &tc::Ref) -> Option<tc::Template> {
    (r.digest == tc::doc_digest(&template()).unwrap()).then(template)
}

fn profile() -> J {
    serde_json::to_value(tc::doc_ref(&tc::ReplayProfile::BETA1).unwrap()).unwrap()
}

fn limits() -> J {
    json!({"nodes": 64, "extent_rows": 100, "bytes": 65536, "steps": 100000, "depth": 16})
}

fn subject_field(field: &str) -> J {
    json!({"kind": "field", "var": {"kind": "subject"}, "arrows": [], "field": field})
}

fn cmp(op: &str, lhs: J, rhs: J) -> J {
    json!({"kind": "cmp", "op": op, "lhs": lhs, "rhs": rhs})
}

fn lit(kind: &str, value: J) -> J {
    json!({"kind": "lit", "value": {"kind": kind, "value": value}})
}

fn gate(on: J, role: &str, prop: J) -> J {
    json!({"on": on, "role": role,
           "requirement": {"kind": "kernel_holds", "prop": prop, "limits": limits()}})
}

fn row_on(relation: &str, change: &str) -> J {
    json!({"kind": "row", "relation": relation, "change": change})
}

fn action(relation: &str, change: &str, grant: J) -> J {
    json!({"on": {"relation": relation, "change": change}, "grant": grant,
           "authorization": [], "integrity": [], "successors": [], "selection_guard": null})
}

fn permit_grant() -> J {
    json!({"kind": "schema_permit", "name": "open"})
}

fn relation(attributes: J, arrows: J) -> J {
    json!({"key_field": "id", "attributes": attributes, "arrows": arrows})
}

/// A policy the publisher can enforce completely. Relation `B` is denied.
fn admissible() -> J {
    let relations = json!({
        "A": relation(json!({"n": "int", "day": "date"}), json!({"b": "B"})),
        "B": relation(json!({"n": "int"}), json!({})),
        "N": relation(json!({}), json!({"a": "A", "b": "B"})),
        "R": relation(json!({"n": "int"}), json!({})),
    });
    let mut actions = Vec::new();
    for name in ["A", "B", "N", "R"] {
        for change in ["add", "remove", "update"] {
            let grant = if name == "B" {
                json!({"kind": "deny"})
            } else {
                permit_grant()
            };
            actions.push(action(name, change, grant));
        }
    }
    // R add is index 9, R remove index 10.
    actions[9]["authorization"] = json!(["r_auth"]);
    actions[9]["integrity"] = json!(["r_int"]);
    actions[10]["selection_guard"] = json!({
        "template": {"format": "brix.world.template@1",
                     "digest": tc::doc_digest(&template()).unwrap().to_hex()},
        "query": {"mode": "monic", "require": "unique", "seed": {}},
        "selection": {"kind": "unique"}
    });
    json!({"format": "brix.world.transition-schema@2", "body": {
        "catalogue": {
            "relations": relations,
            "equations": [{"source": "N", "left": ["a", "b"], "right": ["b"]},
                          {"source": "N", "left": ["b"], "right": ["b"]}],
        },
        "policy": {
            "actions": actions,
            "immutable_fields": [],
            "gates": {
                "r_auth": gate(row_on("R", "add"), "authorization",
                    cmp("ne", subject_field("id"), lit("str", json!("root")))),
                "r_int": gate(row_on("R", "add"), "integrity",
                    cmp("ge", subject_field("n"), lit("int", json!(0)))),
                "always": gate(json!({"kind": "every_unit"}), "integrity",
                    json!({"kind": "true"})),
                "done": gate(json!({"kind": "finish_integrity"}), "integrity",
                    json!({"kind": "true"})),
            },
            "denials": [r_pattern(json!([{"kind": "eq", "a": var("n"), "b": int(13)}]))],
        },
        "profile": profile(),
    }})
}

/// Uses every wire type and variant; it is wire-valid but not enforceable.
fn everything() -> J {
    let mut doc = admissible();
    let body = &mut doc["body"];
    let permits = json!({"format": "brix.world.permits@1", "digest": d("ab")});
    body["policy"]["immutable_fields"] =
        json!([{"relation": "A", "field": "n"}, {"relation": "B", "field": "id"}]);
    let actions = &mut body["policy"]["actions"];
    actions[0]["grant"] = json!({"kind": "protected", "permits": permits});
    // Escaping makes JSON byte order differ from string order here.
    actions[1]["authorization"] = json!(["a\"", "a#", "é"]);
    actions[1]["integrity"] = json!(["z", "b"]);
    let replacement = |victim: &str, key: J| {
        json!({"source": {"fixed": r_pattern(json!([])),
                          "observed": pat(json!({}), json!({}), json!([]))},
               "victim": victim, "into": "R", "key": key,
               "fields": {"n": var("n")}})
    };
    actions[2]["successors"] = json!([
        replacement("s", json!({"kind": "same"})),
        replacement("r", json!({"kind": "derived", "prefix": "p", "slot": "s"})),
        replacement("r", json!({"kind": "source", "value": var("k")})),
    ]);
    actions[10]["selection_guard"]["selection"] = json!({"kind": "explicit", "value": d("0f")});
    actions[10]["selection_guard"]["query"] = json!({"mode": "arbitrary", "require": "all",
        "seed": {"n": {"kind": "const", "value": {"sort": {"kind": "attr", "ty": "int"}, "text": "1"}}}});

    let fixed = json!({"kind": "fixed", "row": {"relation": "B", "key": "k"}, "field": "n"});
    let bound = json!({"kind": "field", "var": {"kind": "bound", "name": "x"},
                       "arrows": ["b"], "field": "n"});
    let all = json!({"kind": "for_all", "var": "x", "scope": {"kind": "all", "relation": "A"},
        "body": {"kind": "and",
                 "a": cmp("lt", bound.clone(), fixed),
                 "b": {"kind": "or", "a": {"kind": "true"}, "b": {"kind": "false"}}}});
    let incoming = json!({"kind": "exists", "var": "y",
        "scope": {"kind": "incoming", "relation": "A", "arrow": "b", "target": {"kind": "subject"}},
        "body": {"kind": "and",
                 "a": cmp("le", lit("bool", json!(true)), lit("date", json!("2026-02-28"))),
                 "b": {"kind": "and",
                       "a": cmp("gt", lit("int", json!(-7)), lit("str", json!("s"))),
                       "b": cmp("eq", lit("int", json!(1)), lit("int", json!(2)))}}});
    body["policy"]["gates"]["shapes"] = gate(
        row_on("A", "remove"),
        "authorization",
        json!({"kind": "or", "a": all, "b": incoming}),
    );
    let input = |read: J| json!({"read": read, "ty": "str"});
    body["policy"]["gates"]["decide"] = json!({
    "on": row_on("A", "update"), "role": "integrity",
    "requirement": {"kind": "decision_allows", "source": "src", "profile": permits,
        "inputs": {
            "a": input(json!({"kind": "fixed", "row": {"relation": "B", "key": "k"}, "field": "n"})),
            "b": input(json!({"kind": "subject", "field": "n"})),
            "c": input(json!({"kind": "path", "arrows": ["b"], "field": "n"})),
            "d": input(json!({"kind": "incoming_count", "relation": "N", "arrow": "a"})),
        }}});
    body["policy"]["denials"] = json!([
        r_pattern(json!([{"kind": "in", "a": var("n"), "choices": [
            {"sort": {"kind": "attr", "ty": "int"}, "text": "10"},
            {"sort": {"kind": "attr", "ty": "int"}, "text": "2"}]},
            {"kind": "lt", "a": var("n"), "b": int(3)},
            {"kind": "le", "a": var("n"), "b": int(3)},
            {"kind": "ne", "a": var("n"), "b": int(3)}])),
        r_pattern(json!([])),
    ]);
    doc
}

/// Reverse every array that the contract treats as a set, and the actions.
fn reverse_sets(v: &mut J) {
    match v {
        J::Object(map) => {
            for (key, child) in map {
                if let J::Array(items) = child {
                    if [
                        "actions",
                        "immutable_fields",
                        "equations",
                        "denials",
                        "authorization",
                        "integrity",
                        "successors",
                        "tests",
                        "choices",
                    ]
                    .contains(&key.as_str())
                    {
                        items.reverse();
                    }
                }
                reverse_sets(child);
            }
        }
        J::Array(items) => items.iter_mut().for_each(reverse_sets),
        _ => {}
    }
}

fn bytes(v: &J) -> Vec<u8> {
    serde_json::to_vec(v).unwrap()
}

fn prod(v: &J) -> Result<tp::Schema2, tc::InputError> {
    tc::decode_doc_admit(&bytes(v), &tc::WireLimits::V1)
}

fn big() -> MeterLimits {
    MeterLimits {
        work: 1 << 40,
        bytes: 1 << 40,
        firings: 1 << 40,
        unions: 1 << 40,
        rows: 1 << 40,
        nulls: 1 << 40,
        depth: 1 << 10,
        matches: 1 << 40,
        attempts: 1 << 40,
    }
}

fn admit(schema: &tp::Schema2) -> Result<tp::AdmittedSchema, tp::AdmitError> {
    match tp::admit_schema2(schema, lookup, &mut Meter::new(big()))? {
        Run::Finished(a) => Ok(a),
        Run::Unfinished(stop) => panic!("unfinished: {stop:?}"),
    }
}

// ---------------------------------------------------------------------------
// Bytes and normalization
// ---------------------------------------------------------------------------

#[test]
fn schema_and_policy_bytes_and_digests_match_the_oracle() {
    let input = bytes(&everything());
    let p: tp::Schema2 = tc::decode_doc_admit(&input, &tc::WireLimits::V1).unwrap();
    let o = op::admit_schema(&input).unwrap();

    let p_bytes = tc::encode_doc(&p).unwrap();
    assert_eq!(p_bytes, op::schema_bytes(&o));
    assert_eq!(
        tc::doc_digest(&p).unwrap().as_bytes(),
        &op::schema_digest(&o)
    );
    assert_eq!(
        tc::encode_doc(&p.policy).unwrap(),
        op::policy_bytes(&o.policy)
    );
    assert_eq!(
        tc::doc_digest(&p.policy).unwrap().as_bytes(),
        &op::policy_digest(&o.policy)
    );

    // Each side reads the other's stored bytes.
    let back: tp::Schema2 = tc::decode_doc_canonical(&p_bytes, &tc::WireLimits::V1).unwrap();
    assert_eq!(back, p);
    assert_eq!(op::read_schema(&p_bytes).unwrap(), o_normalized(&o));
}

fn o_normalized(o: &op::Schema2) -> op::Schema2 {
    op::admit_schema(&op::schema_bytes(o)).unwrap()
}

#[test]
fn permits_document_matches_the_oracle_and_a_literal() {
    let input = json!({"format": "brix.world.permits@1", "body": [
        {"action": {"relation": "R", "change": "update"}, "subject": {"relation": "R", "key": "k"}},
        {"action": {"relation": "R", "change": "add"}, "subject": null},
    ]});
    let p: tp::Permits = tc::decode_doc_admit(&bytes(&input), &tc::WireLimits::V1).unwrap();
    let o = op::dec_permits(
        &brix_csets_oracle::model::open_doc(&bytes(&input), op::PERMITS_FORMAT).unwrap(),
        "$.body",
    )
    .unwrap();
    let expected = concat!(
        r#"{"body":[{"action":{"change":"add","relation":"R"},"subject":null},"#,
        r#"{"action":{"change":"update","relation":"R"},"subject":{"key":"k","relation":"R"}}],"#,
        r#""format":"brix.world.permits@1"}"#
    );
    assert_eq!(tc::encode_doc(&p).unwrap(), expected.as_bytes());
    assert_eq!(op::permits_bytes(&o), expected.as_bytes());
    assert_eq!(
        tc::doc_digest(&p).unwrap().as_bytes(),
        &op::permits_digest(&o)
    );
    assert_eq!(
        tc::Ref {
            format: tp::FORMAT_PERMITS.into(),
            digest: tc::doc_digest(&p).unwrap()
        },
        tc::doc_ref(&p).unwrap()
    );

    let mut twice = input.clone();
    let first = twice["body"][0].clone();
    twice["body"].as_array_mut().unwrap().push(first);
    assert!(tc::decode_doc_admit::<tp::Permits>(&bytes(&twice), &tc::WireLimits::V1).is_err());
    assert!(op::read_permits(&bytes(&twice)).is_err());
    let mut missing = input;
    missing["body"][1]
        .as_object_mut()
        .unwrap()
        .remove("subject");
    let err =
        tc::decode_doc_admit::<tp::Permits>(&bytes(&missing), &tc::WireLimits::V1).unwrap_err();
    assert_eq!(err.path, "$.body[1].subject");
}

#[test]
fn reversed_actions_sets_and_equations_normalize_on_both_sides() {
    let forward = everything();
    let mut backward = forward.clone();
    reverse_sets(&mut backward);
    assert_ne!(forward, backward);

    let a = prod(&forward).unwrap();
    let b = prod(&backward).unwrap();
    assert_eq!(a, b);
    let canonical = tc::encode_doc(&a).unwrap();
    assert_eq!(canonical, tc::encode_doc(&b).unwrap());
    assert_eq!(tc::doc_digest(&a).unwrap(), tc::doc_digest(&b).unwrap());

    let oa = op::admit_schema(&bytes(&forward)).unwrap();
    let ob = op::admit_schema(&bytes(&backward)).unwrap();
    assert_eq!(op::schema_bytes(&oa), canonical);
    assert_eq!(op::schema_bytes(&ob), canonical);
    assert_eq!(op::schema_digest(&oa), op::schema_digest(&ob));

    // A value assembled out of order in memory still writes the one encoding.
    let mut unsorted = a.clone();
    unsorted.policy.actions.reverse();
    assert_eq!(tc::encode_doc(&unsorted).unwrap(), canonical);
    let mut unsorted = oa.clone();
    unsorted.policy.actions.reverse();
    assert_eq!(op::schema_bytes(&unsorted), canonical);

    // The stored-bytes reader refuses the unnormalized input, one set at a time.
    let normal: J = serde_json::from_slice(&canonical).unwrap();
    for pointer in [
        "/body/policy/actions",
        "/body/policy/immutable_fields",
        "/body/policy/denials",
        "/body/catalogue/equations",
        "/body/policy/actions/1/authorization",
        "/body/policy/actions/2/successors",
    ] {
        let mut swapped = normal.clone();
        let items = swapped
            .pointer_mut(pointer)
            .unwrap()
            .as_array_mut()
            .unwrap();
        assert!(items.len() > 1, "{pointer}");
        items.reverse();
        let swapped = canonical_bytes(&swapped);
        assert!(
            tc::decode_doc_canonical::<tp::Schema2>(&swapped, &tc::WireLimits::V1).is_err(),
            "{pointer}"
        );
        assert!(op::read_schema(&swapped).is_err(), "{pointer}");
    }
}

fn canonical_bytes(v: &J) -> Vec<u8> {
    tc::canonical_json(v).unwrap()
}

#[test]
fn duplicate_triggers_and_set_members_are_rejected() {
    for (pointer, path) in [
        ("/body/policy/actions", "$.body.policy.actions"),
        (
            "/body/policy/immutable_fields",
            "$.body.policy.immutable_fields",
        ),
        ("/body/policy/denials", "$.body.policy.denials"),
        ("/body/catalogue/equations", "$.body.catalogue.equations"),
        (
            "/body/policy/actions/1/authorization",
            "$.body.policy.actions[1].authorization",
        ),
        (
            "/body/policy/actions/2/successors",
            "$.body.policy.actions[2].successors",
        ),
    ] {
        let mut doc = everything();
        let items = doc.pointer_mut(pointer).unwrap().as_array_mut().unwrap();
        items.push(items[0].clone());
        assert_eq!(prod(&doc).unwrap_err().path, path);
        assert!(op::admit_schema(&bytes(&doc)).is_err(), "{pointer}");
    }
    // Same trigger, different rule.
    let mut doc = everything();
    let mut other = doc["body"]["policy"]["actions"][0].clone();
    other["grant"] = json!({"kind": "deny"});
    doc["body"]["policy"]["actions"]
        .as_array_mut()
        .unwrap()
        .push(other);
    assert!(prod(&doc)
        .unwrap_err()
        .reason
        .contains("duplicate trigger key"));
    assert!(op::admit_schema(&bytes(&doc)).is_err());
}

// ---------------------------------------------------------------------------
// Strictness at every struct level
// ---------------------------------------------------------------------------

/// Pointers of every struct object: objects that are not string-keyed maps.
fn structs(v: &J, pointer: String, is_map: bool, out: &mut Vec<String>) {
    match v {
        J::Object(map) => {
            if !is_map {
                out.push(pointer.clone());
            }
            for (key, child) in map {
                let child_is_map = !is_map
                    && child.is_object()
                    && [
                        "relations",
                        "attributes",
                        "arrows",
                        "gates",
                        "vars",
                        "rows",
                        "fields",
                        "inputs",
                        "seed",
                    ]
                    .contains(&key.as_str());
                structs(child, format!("{pointer}/{key}"), child_is_map, out);
            }
        }
        J::Array(items) => {
            for (i, child) in items.iter().enumerate() {
                structs(child, format!("{pointer}/{i}"), false, out);
            }
        }
        _ => {}
    }
}

/// Write `v` with the first key of the object at `target` repeated.
fn with_duplicate_key(v: &J, at: &str, target: &str, out: &mut String) {
    match v {
        J::Object(map) => {
            out.push('{');
            let mut parts = Vec::new();
            for (key, child) in map {
                let mut part = format!("{}:", J::from(key.as_str()));
                with_duplicate_key(child, &format!("{at}/{key}"), target, &mut part);
                parts.push(part);
            }
            if at == target {
                parts.push(parts[0].clone());
            }
            out.push_str(&parts.join(","));
            out.push('}');
        }
        J::Array(items) => {
            out.push('[');
            for (i, child) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                with_duplicate_key(child, &format!("{at}/{i}"), target, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

fn both_reject(input: &[u8], what: &str) {
    assert!(
        tc::decode_doc_admit::<tp::Schema2>(input, &tc::WireLimits::V1).is_err(),
        "production accepted {what}"
    );
    assert!(op::admit_schema(input).is_err(), "oracle accepted {what}");
}

#[test]
fn missing_unknown_duplicate_and_empty_are_rejected_at_every_struct_level() {
    let doc = everything();
    let mut pointers = Vec::new();
    structs(&doc, String::new(), false, &mut pointers);
    assert!(pointers.len() > 150, "{}", pointers.len());

    for pointer in &pointers {
        let object = doc.pointer(pointer).unwrap().as_object().unwrap().clone();
        for key in object.keys() {
            let mut missing = doc.clone();
            missing
                .pointer_mut(pointer)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove(key);
            both_reject(&bytes(&missing), &format!("{pointer} without {key}"));
        }
        for extra in ["zzz", "capability", "checked"] {
            let mut unknown = doc.clone();
            unknown.pointer_mut(pointer).unwrap()[extra] = json!(true);
            both_reject(&bytes(&unknown), &format!("{pointer} with {extra}"));
        }
        if !object.is_empty() {
            let mut text = String::new();
            with_duplicate_key(&doc, "", pointer, &mut text);
            both_reject(text.as_bytes(), &format!("{pointer} duplicate key"));
            let mut empty = doc.clone();
            *empty.pointer_mut(pointer).unwrap() = json!({});
            both_reject(&bytes(&empty), &format!("{pointer} as {{}}"));
        }
    }
    both_reject(b"{}", "an empty document");
}

#[test]
fn strictness_errors_name_the_offending_field() {
    let doc = everything();
    let check = |input: &[u8], path: &str| {
        let p = tc::decode_doc_admit::<tp::Schema2>(input, &tc::WireLimits::V1).unwrap_err();
        assert_eq!(p.path, path, "production: {}", p.reason);
        assert_eq!(op::admit_schema(input).unwrap_err().path, path, "oracle");
    };
    let without = |pointer: &str, key: &str| {
        let mut v = doc.clone();
        v.pointer_mut(pointer)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove(key);
        bytes(&v)
    };
    let with = |pointer: &str| {
        let mut v = doc.clone();
        v.pointer_mut(pointer).unwrap()["capability"] = json!({"checked": true});
        bytes(&v)
    };
    check(
        &without("/body/policy/actions/0", "selection_guard"),
        "$.body.policy.actions[0].selection_guard",
    );
    check(
        &without("/body/catalogue/relations/R", "key_field"),
        "$.body.catalogue.relations.R.key_field",
    );
    check(&without("/body/profile", "digest"), "$.body.profile.digest");
    check(
        &without("/body/policy/gates/r_int", "role"),
        "$.body.policy.gates.r_int.role",
    );
    check(&with("/body"), "$.body.capability");
    check(&with("/body/policy"), "$.body.policy.capability");
    check(
        &with("/body/policy/actions/3/on"),
        "$.body.policy.actions[3].on.capability",
    );
    check(&with(""), "$.capability");
    let mut text = String::new();
    with_duplicate_key(&doc, "", "/body/policy", &mut text);
    check(text.as_bytes(), "$.body.policy.actions");
}

// ---------------------------------------------------------------------------
// Admission
// ---------------------------------------------------------------------------

fn invalid_at(schema: &tp::Schema2, path: &str) {
    match admit(schema) {
        Err(tp::AdmitError::Invalid(e)) => assert_eq!(e.path, path, "{}", e.reason),
        other => panic!("expected an invalid document at {path}, got {other:?}"),
    }
}

fn oracle_admit(doc: &J) -> Result<op::Admitted, brix_csets_oracle::json::OErr> {
    let source = op::admit_schema(&bytes(doc))?;
    let template = brix_csets_oracle::model::open_doc(
        &tc::encode_doc(&template()).unwrap(),
        "brix.world.template@1",
    )?;
    op::Admitted::new(source, |_| Some(&template))
}

#[test]
fn unused_selection_guard_with_a_dangling_keep_label_is_invalid_at_admission() {
    // Bind the malformed template by its actual digest. Both checkers must
    // reject the template itself even before a unit triggers the guard.
    let mut malformed = template();
    malformed.keep.insert("no-such-label".into());
    let mut doc = admissible();
    doc["body"]["policy"]["actions"][10]["selection_guard"]["template"] =
        json!(tc::doc_ref(&malformed).unwrap());
    let schema = prod(&doc).unwrap();
    assert!(
        tp::admit_schema2(&schema, |_| Some(malformed.clone()), &mut Meter::new(big())).is_err()
    );
    let source = op::admit_schema(&bytes(&doc)).unwrap();
    let body = brix_csets_oracle::model::open_doc(
        &tc::encode_doc(&malformed).unwrap(),
        "brix.world.template@1",
    )
    .unwrap();
    let result = op::Admitted::new(source, |_| Some(&body));
    assert_eq!(result.err().unwrap().reason, "invalid selection template");
}

fn oracle_rows(key: &str, n: &str) -> brix_csets_oracle::dpo::GRows {
    BTreeMap::from([(
        ("R".into(), key.into()),
        BTreeMap::from([("n".into(), n.into())]),
    )])
}

fn oracle_allows(
    admitted: &op::Admitted,
    before: &brix_csets_oracle::dpo::GRows,
    results: &[brix_csets_oracle::dpo::GRows],
) -> bool {
    admitted
        .check_unit(
            before,
            results,
            false,
            &mut brix_csets_oracle::matcher::Work::unbounded(),
        )
        .unwrap()
}

/// Decode the admissible document after `edit` and expect a refusal at `path`.
fn refused(edit: impl FnOnce(&mut J), path: &str) {
    let mut doc = admissible();
    edit(&mut doc["body"]);
    invalid_at(&prod(&doc).unwrap(), path);
    assert!(
        oracle_admit(&doc).is_err(),
        "oracle accepted invalid {path}"
    );
}

#[test]
fn the_admissible_policy_is_admitted_with_both_identities() {
    let schema = prod(&admissible()).unwrap();
    let admitted = admit(&schema).unwrap();
    assert_eq!(admitted.schema_digest(), tc::doc_digest(&schema).unwrap());
    assert_eq!(
        admitted.policy_digest(),
        tc::doc_digest(&schema.policy).unwrap()
    );
    let independent = oracle_admit(&admissible()).unwrap();
    assert_eq!(
        op::schema_digest(independent.schema()),
        *admitted.schema_digest().as_bytes()
    );
    assert!(!oracle_allows(
        &independent,
        &Default::default(),
        &[oracle_rows("r1", "13"), oracle_rows("r1", "2")]
    ));
    let lowered = admitted.policy();
    assert_eq!(lowered.gates, schema.policy.gates);
    assert_eq!(lowered.denials.len(), 1);
    assert_eq!(lowered.guards.len(), 1);
    assert_eq!(lowered.actions["B"].add, proof::Grant::Deny);
    assert_eq!(lowered.actions["A"].add, proof::Grant::Permit);
    assert_eq!(lowered.actions["R"].add, proof::Grant::RequireProof);
    assert!(lowered.credentials.is_empty() && lowered.preconditions.is_empty());
    assert_eq!(admitted.catalogue().schema().equations.len(), 2);
}

#[test]
fn admission_requires_one_rule_per_relation_and_change() {
    refused(
        |b| {
            b["policy"]["actions"].as_array_mut().unwrap().remove(4);
        },
        "$.body.policy.actions",
    );
    let schema = prod(&admissible()).unwrap();
    let mut extra = schema.clone();
    let repeated = extra.policy.actions[0].clone();
    extra.policy.actions.push(repeated);
    invalid_at(&extra, "$.body.policy.actions[1].on");
    refused(
        |b| b["policy"]["actions"][11]["on"]["relation"] = json!("Z"),
        "$.body.policy.actions[11].on.relation",
    );
    // The trigger remains invalid when the policy also declares immutable fields.
    refused(
        |b| {
            b["policy"]["actions"][11]["on"]["relation"] = json!("Z");
            b["policy"]["immutable_fields"] = json!([{"relation": "A", "field": "n"}]);
        },
        "$.body.policy.actions[11].on.relation",
    );
}

#[test]
fn admission_checks_the_profile_and_catalogue_names() {
    refused(
        |b| b["profile"]["digest"] = json!(d("00")),
        "$.body.profile",
    );
    refused(
        |b| b["catalogue"]["relations"]["A"]["arrows"]["b"] = json!("Z"),
        "$.body.catalogue.relations.A.arrows.b",
    );
    refused(
        |b| b["catalogue"]["relations"]["A"]["arrows"]["n"] = json!("B"),
        "$.body.catalogue.relations.A.arrows.n",
    );
    refused(
        |b| b["catalogue"]["relations"]["B"]["attributes"]["id"] = json!("int"),
        "$.body.catalogue.relations.B.key_field",
    );
    refused(
        |b| b["catalogue"]["equations"][0]["left"] = json!(["a"]),
        "$.body.catalogue.equations[0]",
    );
    refused(
        |b| {
            b["catalogue"]["relations"][""] = relation(json!({}), json!({}));
            let rules = b["policy"]["actions"].as_array_mut().unwrap();
            for change in ["add", "remove", "update"] {
                rules.push(action("", change, json!({"kind": "deny"})));
            }
        },
        "$.body.catalogue.relations.",
    );
    refused(
        |b| b["catalogue"]["relations"]["B"]["attributes"][""] = json!("int"),
        "$.body.catalogue.relations.B.attributes",
    );
    refused(
        |b| b["catalogue"]["relations"]["B"]["arrows"][""] = json!("A"),
        "$.body.catalogue.relations.B.arrows.",
    );
    // An arrow cycle is left to the existing catalogue check.
    refused(
        |b| b["catalogue"]["relations"]["B"]["arrows"]["back"] = json!("A"),
        "$.body.catalogue",
    );
    refused(
        |b| b["policy"]["immutable_fields"] = json!([{"relation": "A", "field": "nope"}]),
        "$.body.policy.immutable_fields[0]",
    );
}

#[test]
fn admission_binds_every_row_gate_to_its_trigger_and_role() {
    refused(
        |b| b["policy"]["actions"][9]["integrity"] = json!([]),
        "$.body.policy.gates.r_int",
    );
    refused(
        |b| b["policy"]["actions"][9]["authorization"] = json!(["r_auth", "ghost"]),
        "$.body.policy.actions[9].authorization",
    );
    // Wrong role.
    refused(
        |b| b["policy"]["actions"][9]["integrity"] = json!(["r_int", "r_auth"]),
        "$.body.policy.actions[9].integrity",
    );
    // Wrong trigger: a second action may not claim the same gate.
    refused(
        |b| b["policy"]["actions"][0]["integrity"] = json!(["r_int"]),
        "$.body.policy.actions[0].integrity",
    );
    // A global gate is not a row requirement.
    refused(
        |b| b["policy"]["actions"][9]["integrity"] = json!(["r_int", "always"]),
        "$.body.policy.actions[9].integrity",
    );
    refused(
        |b| b["policy"]["gates"]["done"]["role"] = json!("authorization"),
        "$.body.policy.gates.done.role",
    );
    refused(
        |b| b["policy"]["gates"]["r_int"]["on"]["relation"] = json!("Z"),
        "$.body.policy.gates.r_int.on.relation",
    );
    refused(
        |b| b["policy"]["gates"]["r_int"]["requirement"]["prop"]["lhs"]["field"] = json!("nope"),
        "$.body.policy.gates.r_int.requirement",
    );
    // A new row's proposed attribute is not authority.
    refused(
        |b| {
            b["policy"]["gates"]["r_auth"]["requirement"]["prop"] =
                cmp("ge", subject_field("n"), lit("int", json!(0)));
        },
        "$.body.policy.gates.r_auth.requirement",
    );
    // A decision requirement is admitted by the same rules as at init.
    refused(
        |b| {
            b["policy"]["gates"]["always"]["requirement"] = json!({"kind": "decision_allows",
                "source": "x", "inputs": {},
                "profile": {"format": "brix.world.finite-decision-profile@1", "digest": d("44")}});
        },
        "$.body.policy.gates.always.requirement",
    );
    refused(
        |b| {
            let gate = b["policy"]["gates"]["always"].clone();
            b["policy"]["gates"][""] = gate;
        },
        "$.body.policy.gates.",
    );
}

#[test]
fn admission_checks_denials_and_guards() {
    refused(
        |b| b["policy"]["denials"][0]["rows"]["r"]["relation"] = json!("Z"),
        "$.body.policy.denials[0].rows.r.relation",
    );
    for (require, selection) in [
        ("all", json!({"kind": "unique"})),
        ("unique", json!({"kind": "for_each"})),
        ("exists", json!({"kind": "explicit", "value": d("11")})),
    ] {
        refused(
            |b| {
                let guard = &mut b["policy"]["actions"][10]["selection_guard"];
                guard["query"]["require"] = json!(require);
                guard["selection"] = selection;
            },
            "$.body.policy.actions[10].selection_guard.selection",
        );
    }
    for (require, selection) in [
        ("all", json!({"kind": "for_each"})),
        ("all", json!({"kind": "explicit", "value": d("11")})),
    ] {
        let mut doc = admissible();
        let guard = &mut doc["body"]["policy"]["actions"][10]["selection_guard"];
        guard["query"]["require"] = json!(require);
        guard["selection"] = selection;
        admit(&prod(&doc).unwrap()).unwrap();
    }
    refused(
        |b| b["policy"]["actions"][10]["selection_guard"]["template"]["digest"] = json!(d("22")),
        "$.body.policy.actions[10].selection_guard.template",
    );
    refused(
        |b| {
            b["policy"]["actions"][10]["selection_guard"]["template"]["format"] =
                json!("brix.world.pattern@1")
        },
        "$.body.policy.actions[10].selection_guard.template.format",
    );
    refused(
        |b| {
            b["policy"]["actions"][10]["selection_guard"]["query"]["seed"] = json!({"x": {
            "kind": "const", "value": {"sort": {"kind": "attr", "ty": "int"}, "text": "1"}}})
        },
        "$.body.policy.actions[10].selection_guard.query.seed.x",
    );
    // The resolver's answer is checked against the reference, not trusted.
    let schema = prod(&admissible()).unwrap();
    let mut other = template();
    other.keep.insert("r".into());
    let err =
        tp::admit_schema2(&schema, |_| Some(other.clone()), &mut Meter::new(big())).unwrap_err();
    assert_eq!(
        err.path(),
        "$.body.policy.actions[10].selection_guard.template.digest"
    );
    // A template that is content-addressed but ill-formed is refused.
    let mut bad = template();
    bad.keep.insert("ghost".into());
    let mut doc = admissible();
    doc["body"]["policy"]["actions"][10]["selection_guard"]["template"]["digest"] =
        json!(tc::doc_digest(&bad).unwrap().to_hex());
    let err = tp::admit_schema2(
        &prod(&doc).unwrap(),
        |_| Some(bad.clone()),
        &mut Meter::new(big()),
    )
    .unwrap_err();
    assert_eq!(
        err.path(),
        "$.body.policy.actions[10].selection_guard.template.keep"
    );
}

#[test]
fn admission_charges_the_borrowed_meter() {
    let schema = prod(&admissible()).unwrap();
    let mut meter = Meter::new(big());
    tp::admit_schema2(&schema, lookup, &mut meter).unwrap();
    let used = *meter.used();
    assert!(used.work > 0 && used.bytes > 0);
    for short in [
        MeterLimits { work: 0, ..big() },
        MeterLimits { bytes: 0, ..big() },
        MeterLimits {
            work: used.work - 1,
            ..big()
        },
    ] {
        let run = tp::admit_schema2(&schema, lookup, &mut Meter::new(short)).unwrap();
        assert!(matches!(run, Run::Unfinished(_)));
    }
    // With no denial or guard to check, admission's own charges still apply.
    let mut doc = admissible();
    doc["body"]["policy"]["denials"] = json!([]);
    doc["body"]["policy"]["actions"][10]["selection_guard"] = J::Null;
    let plain = prod(&doc).unwrap();
    for short in [
        MeterLimits { work: 0, ..big() },
        MeterLimits { bytes: 0, ..big() },
    ] {
        let run = tp::admit_schema2(&plain, lookup, &mut Meter::new(short)).unwrap();
        assert!(matches!(run, Run::Unfinished(_)));
    }
}

#[test]
fn immutable_fields_survive_updates_and_recreation() {
    use brix_kb::world::transition_preview::proof_publication;

    let mut doc = admissible();
    // Make R.n immutable and remove R's selection guard on remove so we can test both Rule2 update and delete+re-add.
    doc["body"]["policy"]["immutable_fields"] = json!([{"relation": "R", "field": "n"}]);
    doc["body"]["policy"]["actions"][10]["selection_guard"] = J::Null;
    let admitted = admit(&prod(&doc).unwrap()).unwrap();
    let independent = oracle_admit(&doc).unwrap();
    let original = oracle_rows("r1", "5");
    assert!(!oracle_allows(
        &independent,
        &original,
        &[oracle_rows("r1", "6")]
    ));
    assert!(!oracle_allows(
        &independent,
        &original,
        &[Default::default(), oracle_rows("r1", "6")]
    ));
    assert!(oracle_allows(
        &independent,
        &original,
        &[Default::default(), oracle_rows("r1", "5")]
    ));
    let root = fresh_root("immutable");
    let base0 = proof::init(&root, "immutable-world", admitted.policy()).unwrap();
    let seed_req = preview(&root, "seed", add("R", "r1", &[("n", "5")])).unwrap();
    let seeded = proof::apply_unit(&root, &seed_req, Budget::new(5_000_000, 64)).unwrap();
    proof_publication::verify(&root, &seeded, Budget::new(5_000_000, 64)).unwrap();

    // In-place Rule2 update mutating immutable R.n is refused.
    let update_step = proof::StepDto::Rule2(tc::Rule2 {
        left: vec![tc::Row {
            id: RowId {
                relation: "R".into(),
                key: "r1".into(),
            },
            fields: BTreeMap::from([("n".into(), "5".into())]),
        }],
        interface: vec![tc::Row {
            id: RowId {
                relation: "R".into(),
                key: "r1".into(),
            },
            fields: BTreeMap::new(),
        }],
        right: vec![tc::Row {
            id: RowId {
                relation: "R".into(),
                key: "r1".into(),
            },
            fields: BTreeMap::from([("n".into(), "9".into())]),
        }],
    });
    let refused_update = proof::preview_steps(
        &root,
        seeded.child,
        vec![update_step],
        "mutate-immutable",
        proof::Purpose::Direct,
        Budget::new(5_000_000, 64),
    );
    assert!(
        matches!(
            refused_update,
            Err(PreviewError::PolicyDenied {
                change: "immutable_field",
                ..
            })
        ),
        "{refused_update:?}"
    );

    // Two-step delete + re-add of the same key with a different immutable field value is also refused.
    let del_r1 = Rule {
        left: [(
            RowId {
                relation: "R".into(),
                key: "r1".into(),
            },
            BTreeMap::from([("n".into(), "5".into())]),
        )]
        .into(),
        interface: Rows::new(),
        right: Rows::new(),
    };
    let refused_readd = proof::preview_unit(
        &root,
        seeded.child,
        vec![del_r1, add("R", "r1", &[("n", "9")])],
        "delete-readd-mutate",
        proof::Purpose::Direct,
        Budget::new(5_000_000, 64),
    );
    assert!(
        matches!(
            refused_readd,
            Err(PreviewError::PolicyDenied {
                change: "immutable_field",
                ..
            })
        ),
        "{refused_readd:?}"
    );
    assert_eq!(current_base(&root).unwrap(), seeded.child);
    let _ = std::fs::remove_dir_all(&root);
    let _ = base0;
}

#[test]
fn removals_require_matching_successors() {
    use brix_kb::world::transition_preview::proof_publication;

    let mut doc = admissible();
    // Removing R/r1 requires a successor at the fixed source key r1_succ with the same n.
    doc["body"]["policy"]["actions"][10]["selection_guard"] = J::Null;
    doc["body"]["policy"]["actions"][10]["successors"] = json!([{
        "source": {
            "fixed": r_pattern(json!([])),
            "observed": pat(json!({}), json!({}), json!([]))
        },
        "victim": "r",
        "into": "R",
        "key": {"kind": "source", "value": {"kind": "const", "value": {"sort": {"kind": "attr", "ty": "str"}, "text": "r1_succ"}}},
        "fields": {"n": var("n")}
    }]);
    let admitted = admit(&prod(&doc).unwrap()).unwrap();
    let independent = oracle_admit(&doc).unwrap();
    let original = oracle_rows("r1", "7");
    assert!(!oracle_allows(
        &independent,
        &original,
        &[Default::default()]
    ));
    assert!(!oracle_allows(
        &independent,
        &original,
        &[oracle_rows("r1_succ", "8")]
    ));
    assert!(oracle_allows(
        &independent,
        &original,
        &[oracle_rows("r1_succ", "7")]
    ));
    let root = fresh_root("successors");
    let _ = proof::init(&root, "successors-world", admitted.policy()).unwrap();
    let seed_req = preview(&root, "seed", add("R", "r1", &[("n", "7")])).unwrap();
    let seeded = proof::apply_unit(&root, &seed_req, Budget::new(5_000_000, 64)).unwrap();

    let remove_only = Rule {
        left: [(
            RowId {
                relation: "R".into(),
                key: "r1".into(),
            },
            BTreeMap::from([("n".into(), "7".into())]),
        )]
        .into(),
        interface: Rows::new(),
        right: Rows::new(),
    };
    // Removing r1 without supplying the required successor is refused.
    let refused = preview(&root, "retire-without-succ", remove_only.clone());
    assert!(
        matches!(
            refused,
            Err(PreviewError::PolicyDenied {
                change: "successor",
                ..
            })
        ),
        "{refused:?}"
    );
    assert_eq!(current_base(&root).unwrap(), seeded.child);

    // Removing r1 while creating r1_succ with matching field n=7 succeeds and verifies.
    let mut with_succ = remove_only;
    with_succ.right.insert(
        RowId {
            relation: "R".into(),
            key: "r1_succ".into(),
        },
        BTreeMap::from([("n".into(), "7".into())]),
    );
    let ok_req = preview(&root, "retire-with-succ", with_succ).unwrap();
    let committed = proof::apply_unit(&root, &ok_req, Budget::new(5_000_000, 64)).unwrap();
    proof_publication::verify(&root, &committed, Budget::new(5_000_000, 64)).unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn protected_grants_require_the_named_subject() {
    use brix_kb::world::transition_preview::proof_publication;

    let permits_json = json!({"format": "brix.world.permits@1", "body": [
        {"action": {"relation": "R", "change": "add"}, "subject": {"relation": "R", "key": "allowed"}}
    ]});
    let permits_doc: tp::Permits =
        tc::decode_doc_admit(&bytes(&permits_json), &tc::WireLimits::V1).unwrap();
    let permits_ref = tc::doc_ref(&permits_doc).unwrap();

    let mut doc = admissible();
    doc["body"]["policy"]["actions"][9]["grant"] = json!({
        "kind": "protected",
        "permits": serde_json::to_value(&permits_ref).unwrap()
    });
    let schema = prod(&doc).unwrap();

    // Without the permits document available, admission refuses at the permits path.
    let missing_err = tp::admit_schema2(&schema, lookup, &mut Meter::new(big())).unwrap_err();
    assert_eq!(missing_err.path(), "$.body.policy.actions[9].grant.permits");

    // With the verified permits document resolved, admission succeeds and enforces subject scope.
    let Run::Finished(admitted) = tp::admit_schema2_with_permits(
        &schema,
        lookup,
        |r| (*r == permits_ref).then(|| permits_doc.clone()),
        &mut Meter::new(big()),
    )
    .unwrap() else {
        panic!("expected finished admission")
    };
    let template = brix_csets_oracle::model::open_doc(
        &tc::encode_doc(&template()).unwrap(),
        "brix.world.template@1",
    )
    .unwrap();
    let permits =
        brix_csets_oracle::model::open_doc(&bytes(&permits_json), op::PERMITS_FORMAT).unwrap();
    let independent = op::Admitted::new(op::admit_schema(&bytes(&doc)).unwrap(), |r| {
        if r.format == op::PERMITS_FORMAT {
            Some(&permits)
        } else {
            Some(&template)
        }
    })
    .unwrap();
    assert!(!oracle_allows(
        &independent,
        &Default::default(),
        &[oracle_rows("other", "2")]
    ));
    assert!(oracle_allows(
        &independent,
        &Default::default(),
        &[oracle_rows("allowed", "2")]
    ));
    let root = fresh_root("protected");
    let base = proof::init(&root, "protected-world", admitted.policy()).unwrap();

    // Subject outside the permit list is denied.
    let denied = preview(&root, "unlisted", add("R", "other", &[("n", "2")]));
    assert!(matches!(
        denied,
        Err(PreviewError::PolicyDenied { change: "add", .. })
    ));
    assert_eq!(current_base(&root).unwrap(), base);

    // Listed subject ("allowed") passes grant + gates and verifies on replay.
    let allowed_req = preview(&root, "listed", add("R", "allowed", &[("n", "2")])).unwrap();
    let committed = proof::apply_unit(&root, &allowed_req, Budget::new(5_000_000, 64)).unwrap();
    proof_publication::verify(&root, &committed, Budget::new(5_000_000, 64)).unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn integrity_only_grants_enforce_the_result_gate() {
    use brix_kb::world::transition_preview::proof_publication;

    let mut doc = admissible();
    doc["body"]["policy"]["actions"][9]["authorization"] = json!([]);
    doc["body"]["policy"]["gates"]
        .as_object_mut()
        .unwrap()
        .remove("r_auth");
    let admitted = admit(&prod(&doc).unwrap()).unwrap();
    let root = fresh_root("integrity-only");
    let base = proof::init(&root, "integrity-only-world", admitted.policy()).unwrap();

    // Violating `r_int` (n >= 0) is still refused with ProofViolated.
    assert!(matches!(
        preview(&root, "neg", add("R", "r1", &[("n", "-3")])),
        Err(PreviewError::ProofViolated { gate, .. }) if gate == "r_int"
    ));
    assert_eq!(current_base(&root).unwrap(), base);

    // Satisfying `r_int` commits and verifies.
    let req = preview(&root, "pos", add("R", "r1", &[("n", "4")])).unwrap();
    let receipt = proof::apply_unit(&root, &req, Budget::new(5_000_000, 64)).unwrap();
    proof_publication::verify(&root, &receipt, Budget::new(5_000_000, 64)).unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn row_gates_cannot_override_a_denied_action() {
    let mut doc = admissible();
    doc["body"]["policy"]["actions"][9]["grant"] = json!({"kind": "deny"});
    let admitted = admit(&prod(&doc).unwrap()).unwrap();
    let root = fresh_root("gates-on-deny");
    let base = proof::init(&root, "gates-on-deny-world", admitted.policy()).unwrap();
    let denied = preview(&root, "still-denied", add("R", "r1", &[("n", "2")]));
    assert!(matches!(
        denied,
        Err(PreviewError::PolicyDenied { change: "add", .. })
    ));
    assert_eq!(current_base(&root).unwrap(), base);
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// Managed round trip
// ---------------------------------------------------------------------------

fn fresh_root(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "brix-transition-policy-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn add(relation: &str, key: &str, fields: &[(&str, &str)]) -> Rule {
    let row = RowId {
        relation: relation.into(),
        key: key.into(),
    };
    let fields: BTreeMap<String, String> = fields
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: [(row, fields)].into(),
    }
}

fn preview(
    root: &std::path::Path,
    key: &str,
    rule: Rule,
) -> Result<proof::UnitRequest, PreviewError> {
    proof::preview_unit(
        root,
        current_base(root).unwrap(),
        vec![rule],
        key,
        proof::Purpose::Direct,
        Budget::new(5_000_000, 64),
    )
}

#[test]
fn schema2_policy_round_trip_issues_no_capability() {
    // Stored bytes come back as data; a smuggled authority claim does not parse.
    let stored = tc::encode_doc(&prod(&admissible()).unwrap()).unwrap();
    assert_eq!(stored, op::schema_bytes(&op::read_schema(&stored).unwrap()));
    let schema: tp::Schema2 = tc::decode_doc_canonical(&stored, &tc::WireLimits::V1).unwrap();
    for claim in ["capability", "checked"] {
        let mut forged: J = serde_json::from_slice(&stored).unwrap();
        forged["body"][claim] = json!(true);
        both_reject(&bytes(&forged), claim);
    }

    let admitted = admit(&schema).unwrap();
    let root = fresh_root("round-trip");
    let base = proof::init(&root, "schema2-round-trip", admitted.policy()).unwrap();

    let denied = preview(&root, "denied", add("B", "blocked", &[("n", "1")]));
    assert!(matches!(
        denied,
        Err(PreviewError::PolicyDenied { change: "add", .. })
    ));
    assert_eq!(current_base(&root).unwrap(), base);

    // The integrity gate, the authorization gate and the denial all survive.
    for (key, row, n) in [("negative", "r1", "-1"), ("root", "root", "1")] {
        assert!(matches!(
            preview(&root, key, add("R", row, &[("n", n)])),
            Err(PreviewError::ProofViolated { .. })
        ));
    }
    assert!(matches!(
        preview(&root, "unlucky", add("R", "r1", &[("n", "13")])),
        Err(PreviewError::PolicyDenied {
            change: "denial",
            ..
        })
    ));
    assert_eq!(current_base(&root).unwrap(), base);

    let request = preview(&root, "permitted", add("R", "r1", &[("n", "2")])).unwrap();
    let receipt = proof::apply_unit(&root, &request, Budget::new(5_000_000, 64)).unwrap();
    assert_eq!(receipt.child.revision_seq, 1);
    assert_eq!(current_base(&root).unwrap().revision_seq, 1);
    let _ = std::fs::remove_dir_all(&root);
}

/// `Policy` declares no credential list, so only inference protects approvals:
/// a relation an authorization quantifier matches against the subject is not
/// writable by an ordinary unit, whatever its grant says.
#[test]
fn inferred_credentials_stay_unwritable_after_lowering() {
    let mut doc = admissible();
    let body = &mut doc["body"];
    // Actions 3..6 are relation `B`: permit its adds.
    body["policy"]["actions"][3]["grant"] = permit_grant();
    body["policy"]["gates"]["r_auth"]["requirement"]["prop"] = json!({
        "kind": "exists", "var": "x", "scope": {"kind": "all", "relation": "B"},
        "body": cmp("eq",
            json!({"kind": "field", "var": {"kind": "bound", "name": "x"}, "arrows": [], "field": "id"}),
            subject_field("id"))});
    let admitted = admit(&prod(&doc).unwrap()).unwrap();
    assert_eq!(admitted.policy().actions["B"].add, proof::Grant::Permit);
    let root = fresh_root("credential");
    let base = proof::init(&root, "schema2-credential", admitted.policy()).unwrap();
    let refused = preview(&root, "self-issue", add("B", "r1", &[("n", "1")]));
    assert!(
        matches!(
            &refused,
            Err(PreviewError::PolicyDenied { subject, change: "add" }) if subject.relation == "B"
        ),
        "{refused:?}"
    );
    assert_eq!(current_base(&root).unwrap(), base);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn review_grant_name_changes_publication_identity() {
    let a = admissible();
    let mut b = a.clone();
    b["body"]["policy"]["actions"][9]["grant"]["name"] = json!("other_authority");
    let left = admit(&prod(&a).unwrap()).unwrap();
    let right = admit(&prod(&b).unwrap()).unwrap();
    assert_ne!(left.schema_digest(), right.schema_digest());
    assert_ne!(left.policy_digest(), right.policy_digest());
    let x = fresh_root("left");
    let y = fresh_root("right");
    let p = proof::init(&x, "same", left.policy()).unwrap();
    let q = proof::init(&y, "same", right.policy()).unwrap();
    let (store, ids) = brix_kb::world::categorical::PinnedStore::open_proof_world(&x).unwrap();
    assert_eq!(ids.schema, left.schema_digest());
    assert_eq!(ids.schema, store.catalogue().digest());
    assert_eq!(ids.policy, left.policy_digest());
    assert_eq!(ids.program, left.policy().digest().unwrap());
    let req = preview(&x, "permit", add("R", "r1", &[("n", "2")])).unwrap();
    proof::apply_unit(&x, &req, Budget::new(5_000_000, 64)).unwrap();
    let result = proof::apply_unit(&y, &req, Budget::new(5_000_000, 64));
    let head = current_base(&y).unwrap();
    println!("equal lowered digests = {}, equal genesis = {}, cross-apply succeeded = {}, right HEAD = {}", left.policy().digest().unwrap() == right.policy().digest().unwrap(), p == q, result.is_ok(), head.revision_seq);
    let _ = std::fs::remove_dir_all(&x);
    let _ = std::fs::remove_dir_all(&y);
    assert!(
        result.is_err(),
        "request from another admitted policy was committed"
    );
    assert_eq!(head, q);
    assert_ne!(p, q, "world should distinguish the two policies");
}

#[test]
fn review_inventory_meter() {
    use brix_kb::world::categorical::PinnedStore;
    use brix_kb::world::impact::{classify::Extractors, transport::*};
    use tc::Point;
    struct Empty;
    impl ClaimSource for Empty {
        fn inventory(&self, _: &Point) -> Inventory {
            Inventory {
                scope: InventoryScope::RegisteredWorld,
                claims: vec![],
                complete: false,
                missing_scopes: Default::default(),
            }
        }
        fn retained_deps(&self, _: &ClaimRef) -> Option<tc::Ref> {
            None
        }
        fn blob(&self, _: &tc::Ref) -> Option<Vec<u8>> {
            None
        }
    }
    for n in [1, 32] {
        let mut doc = admissible();
        let p = &mut doc["body"]["policy"];
        let g = p["gates"]["always"].clone();
        p["gates"] = json!({});
        p["denials"] = json!([]);
        p["actions"][9]["authorization"] = json!([]);
        p["actions"][9]["integrity"] = json!([]);
        p["actions"][10]["selection_guard"] = J::Null;
        for i in 0..n {
            p["gates"][format!("always{i}")] = g.clone();
        }
        let a = admit(&prod(&doc).unwrap()).unwrap();
        let x = fresh_root("review-meter");
        let base = proof::init(&x, "meter-world", a.policy()).unwrap();
        let (st, _) = PinnedStore::open_proof_world(&x).unwrap();
        let ex = Extractors::for_world(&st).unwrap();
        let mut control = Meter::new(big());
        let Run::Finished(verified) = verify_inventory(
            &st,
            &ex,
            &Point::Published(base),
            &InventoryScope::RegisteredWorld,
            &Empty,
            &mut control,
        )
        .unwrap() else {
            panic!("sufficient allowance")
        };
        assert_eq!(verified.inventory().claims.len(), n);
        assert!(verified.inventory().complete);
        let mut l = big();
        l.work = 5;
        let mut m = Meter::new(l);
        let v = verify_inventory(
            &st,
            &ex,
            &Point::Published(base),
            &InventoryScope::RegisteredWorld,
            &Empty,
            &mut m,
        )
        .unwrap();
        let _ = std::fs::remove_dir_all(&x);
        assert!(m.used().work <= 5);
        match (n, v) {
            (1, Run::Finished(inv)) => {
                assert!(inv.inventory().complete);
                assert_eq!(inv.inventory().claims.len(), 1);
            }
            (32, Run::Unfinished(_)) => {}
            _ => panic!("unexpected inventory outcome for {n} gates with five work units"),
        }
    }
}

#[test]
fn add_then_remove_in_one_unit_does_not_skip_the_add_successor() {
    use brix_kb::world::transition_preview::proof_publication;

    let mut doc = admissible();
    doc["body"]["policy"]["actions"][10]["selection_guard"] = J::Null;
    doc["body"]["policy"]["actions"][9]["successors"] = json!([{
        "source": {
            "fixed": pat(json!({}), json!({}), json!([])),
            "observed": r_pattern(json!([]))
        },
        "victim": "r",
        "into": "B",
        "key": {"kind": "source", "value": {"kind": "const", "value": {
            "sort": {"kind": "attr", "ty": "str"}, "text": "successor"
        }}},
        "fields": {"n": var("n")}
    }]);
    for action_index in 3..6 {
        doc["body"]["policy"]["actions"][action_index]["grant"] = permit_grant();
    }
    let admitted = admit(&prod(&doc).unwrap()).unwrap();
    let independent = oracle_admit(&doc).unwrap();
    let first = oracle_rows("r1", "7");
    assert!(!oracle_allows(
        &independent,
        &Default::default(),
        &[first.clone(), Default::default()]
    ));
    let successor = BTreeMap::from([(
        ("B".into(), "successor".into()),
        BTreeMap::from([("n".into(), "7".into())]),
    )]);
    assert!(oracle_allows(
        &independent,
        &Default::default(),
        &[first, successor]
    ));
    let root = fresh_root("add-remove-successor");
    proof::init(&root, "add-remove-successor", admitted.policy()).unwrap();

    let added = add("R", "r1", &[("n", "7")]);
    let remove = Rule {
        left: added.right.clone(),
        interface: Rows::new(),
        right: Rows::new(),
    };
    let refused = proof::preview_unit(
        &root,
        current_base(&root).unwrap(),
        vec![added.clone(), remove.clone()],
        "add-remove-without-successor",
        proof::Purpose::Direct,
        Budget::new(5_000_000, 64),
    );
    assert!(
        matches!(
            refused,
            Err(PreviewError::PolicyDenied {
                change: "successor",
                ..
            })
        ),
        "add then remove erased the intermediate add successor obligation: {refused:?}"
    );

    let with_successor = Rule {
        left: remove.left,
        interface: Rows::new(),
        right: add("B", "successor", &[("n", "7")]).right,
    };
    let request = proof::preview_unit(
        &root,
        current_base(&root).unwrap(),
        vec![added, with_successor],
        "add-remove-with-successor",
        proof::Purpose::Direct,
        Budget::new(5_000_000, 64),
    )
    .unwrap();
    let receipt = proof::apply_unit(&root, &request, Budget::new(5_000_000, 64)).unwrap();
    proof_publication::verify(&root, &receipt, Budget::new(5_000_000, 64)).unwrap();
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn derived_successor_key_agrees_with_oracle_and_replay() {
    use brix_kb::world::transition_preview::proof_publication;
    let mut doc = admissible();
    let action = &mut doc["body"]["policy"]["actions"][10];
    action["selection_guard"] = J::Null;
    let replacement = json!({
        "source": {"fixed": r_pattern(json!([])), "observed": pat(json!({}), json!({}), json!([]))},
        "victim":"r", "into":"R", "key":{"kind":"derived","prefix":"next-","slot":"s"},
        "fields":{"n":var("n")}
    });
    action["successors"] = json!([replacement]);
    // Derive the expected address independently from the wire documents.
    let digest = |format: &str, body: &J| {
        let wire = tc::canonical_json(&json!({"format":format,"body":body})).unwrap();
        tc::doc_digest_of_bytes(format, &wire).to_hex()
    };
    let rule = digest("brix.world.policy-replacement@1", &replacement);
    let birth = digest(
        "brix.world.chase-null@1",
        &json!({
            "frontier":{
                "k":{"kind":"const","value":{"sort":{"kind":"key","relation":"R"},"text":"r1"}},
                "n":int(7)
            }, "rule":rule, "slot":"s"
        }),
    );
    let key = format!("next-{birth}");
    let independent = oracle_admit(&doc).unwrap();
    let original = oracle_rows("r1", "7");
    assert!(oracle_allows(
        &independent,
        &original,
        &[oracle_rows(&key, "7")]
    ));
    assert!(!oracle_allows(
        &independent,
        &original,
        &[oracle_rows("next-forged", "7")]
    ));
    let root = fresh_root("derived-successor");
    let admitted = admit(&prod(&doc).unwrap()).unwrap();
    proof::init(&root, "derived-successor", admitted.policy()).unwrap();
    let seed = preview(&root, "seed", add("R", "r1", &[("n", "7")])).unwrap();
    proof::apply_unit(&root, &seed, Budget::new(5_000_000, 64)).unwrap();
    let replace = |to: &str| Rule {
        left: add("R", "r1", &[("n", "7")]).right,
        interface: Rows::new(),
        right: add("R", to, &[("n", "7")]).right,
    };
    assert!(matches!(
        preview(&root, "forged", replace("next-forged")),
        Err(PreviewError::PolicyDenied {
            change: "successor",
            ..
        })
    ));
    let request = preview(&root, "replace", replace(&key)).unwrap();
    let receipt = proof::apply_unit(&root, &request, Budget::new(5_000_000, 64)).unwrap();
    proof_publication::verify(&root, &receipt, Budget::new(5_000_000, 64)).unwrap();
    std::fs::remove_dir_all(&root).unwrap();
}
