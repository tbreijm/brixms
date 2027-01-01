use brix_canon::{CanonWriter, Digest, Domain};
use brix_kb::world::transition_contract::*;

#[test]
fn semantic_value_order_compares_sort_before_constant_or_null() {
    let key_null = Value::Null(Null {
        sort: Sort::Key {
            relation: "R".into(),
        },
        birth: Digest::from_bytes([0; 32]),
    });
    let int_constant = Value::Const(Const::int(0));
    assert!(
        key_null < int_constant,
        "Key(R) null must precede Int constant"
    );
}

#[test]
fn admission_requires_object_shape_for_nested_structs() {
    let bytes = br#"{"format":"brix.world.rule@2","body":[[],[],[]]}"#;
    let result = decode_doc_admit::<Rule2>(bytes, &WireLimits::V1);
    assert!(
        result.is_err(),
        "positional Rule2 body admitted: {result:?}"
    );
}

#[test]
fn unit_only_enums_require_string_wire_shape() {
    let result = decode_admit::<Mode>(br#"{"monic":null}"#, &WireLimits::V1);
    assert!(result.is_err(), "object-shaped Mode admitted: {result:?}");
}

#[test]
fn first_excess_array_member_is_refused_before_descent() {
    let limits = WireLimits {
        max_depth: 1,
        max_fan_out: 1,
        ..WireLimits::V1
    };
    assert!(parse_strict(b"[1]", &limits).is_ok());
    let object_error = parse_strict(br#"{"a":1,"b":[]}"#, &limits).unwrap_err();
    assert!(object_error.reason.contains("fan-out"), "{object_error}");
    let array_error = parse_strict(b"[1,[]]", &limits).unwrap_err();
    assert!(array_error.reason.contains("fan-out"), "{array_error}");
}

#[test]
fn field_errors_identify_the_offending_path_in_the_document() {
    let duplicate =
        br#"{"format":"brix.world.rule@2","body":{"left":[],"right":[],"interface":[],"left":[]}}"#;
    let missing = br#"{"format":"brix.world.rule@2","body":{"left":[],"right":[]}}"#;
    let unknown =
        br#"{"format":"brix.world.rule@2","body":{"left":[],"right":[],"interface":[],"typo":[]}}"#;
    let wrong_format = br#"{"format":"other","body":{"left":[],"right":[],"interface":[]}}"#;
    let got = [duplicate.as_slice(), missing, unknown, wrong_format].map(|wire| {
        decode_doc_admit::<Rule2>(wire, &WireLimits::V1)
            .unwrap_err()
            .path
    });
    assert_eq!(
        got,
        ["$.body.left", "$.body.interface", "$.body.typo", "$.format"]
    );
}

#[test]
fn every_digested_pattern_includes_only_round_trippable_scalars() {
    let mut int = Const::int(1);
    int.text = "+1".into();
    let pattern = Pattern {
        vars: Map::new(),
        rows: Map::new(),
        tests: Set::from([Test::Eq {
            a: Term::Const(int.clone()),
            b: Term::Const(int),
        }]),
    };
    let Ok(digest) = doc_digest(&pattern) else {
        return;
    };
    let wire = encode_doc(&pattern).expect("a digested pattern must encode");
    let replay = decode_doc_canonical::<Pattern>(&wire, &WireLimits::V1);
    assert_eq!(
        replay.as_ref().ok(),
        Some(&pattern),
        "digest {} has unreplayable bytes: {replay:?}",
        digest.to_hex()
    );
}

#[test]
fn independently_framed_rule_digest_survives_input_reordering() {
    let wire = br#"{"body":{"interface":[],"left":[],"right":[]},"format":"brix.world.rule@2"}"#;
    let reordered =
        br#"{ "format":"brix.world.rule@2", "body":{"right":[],"left":[],"interface":[]} }"#;
    let rule = decode_doc_admit::<Rule2>(reordered, &WireLimits::V1).unwrap();
    assert_eq!(encode_doc(&rule).unwrap(), wire);
    assert_eq!(
        decode_doc_canonical::<Rule2>(wire, &WireLimits::V1).unwrap(),
        rule
    );
    assert!(decode_doc_canonical::<Rule2>(reordered, &WireLimits::V1).is_err());
    let mut independent = CanonWriter::new();
    independent.write_tag("brix.world.rule@2");
    independent.write_bytes(wire);
    assert_eq!(
        doc_digest(&rule).unwrap(),
        independent.digest(Domain::Value)
    );
}

#[test]
fn profile_id_commits_to_node_and_fan_out_bounds() {
    let wire = br#"{"body":{"document_bytes":8388608,"fields":32,"json_depth":64,"json_fan_out":65536,"json_nodes":262144,"path":16,"path_classes":4096,"pattern_rows":32,"pattern_vars":128,"record_bytes":1048576,"relations":64,"rows":10000,"scan_bytes":8388608,"tests":64},"format":"brix.world.replay-profile@1"}"#;
    let mut independent = CanonWriter::new();
    independent.write_tag("brix.world.replay-profile@1");
    independent.write_bytes(wire);
    assert_eq!(
        doc_digest(&ReplayProfile::BETA1).unwrap().to_hex(),
        independent.digest(Domain::Value).to_hex(),
        "profile ID must bind all fourteen replay bounds"
    );
    assert_eq!(encode_doc(&ReplayProfile::BETA1).unwrap(), wire);
}

#[test]
fn interrupted_run_preserves_named_obligations_and_rejects_empty_ones() {
    let stop = |obligation| {
        format!(
            r#"{{"kind":"unfinished","value":{{"limit":"work","checkpoint":null,"outstanding":[{obligation}],"contradicted":[],"found":[],"unsearched":[{{"phase":"scan","scope":{{"kind":"range","list":{{"format":"list","digest":"{}"}},"first":0,"end":1}}}}]}}}}"#,
            "00".repeat(32)
        )
    };
    let named = stop(r#"{"kind":"retire","value":{"relation":"R","key":"k"}}"#);
    let empty = stop("{}");
    let admit = |s: &str| decode_admit::<Run<Matches>>(s.as_bytes(), &WireLimits::V1);
    let actual = (admit(&named).is_ok(), admit(&empty).is_ok());
    assert_eq!(
        actual,
        (true, false),
        "(named obligation admitted, empty obligation admitted)"
    );
    let original = admit(&named).unwrap();
    let canonical = canonical_json(&original).unwrap();
    assert_eq!(
        decode_canonical::<Run<Matches>>(&canonical, &WireLimits::V1).unwrap(),
        original
    );
}

#[test]
fn pin_digest_grammar_is_identical_at_root_and_nested() {
    let lower = "ab".repeat(32);
    let upper = "AB".repeat(32);
    let pin =
        format!(r#"{{"manifest_digest":"{upper}","revision_seq":1,"revision_digest":"{lower}"}}"#);
    let nested = format!(r#"{{"pin":{pin},"logical":"{lower}"}}"#);
    let standalone_ok = decode_admit::<Pin>(pin.as_bytes(), &WireLimits::V1).is_ok();
    let nested_ok = decode_admit::<At>(nested.as_bytes(), &WireLimits::V1).is_ok();
    assert_eq!(
        (standalone_ok, nested_ok),
        (false, false),
        "(standalone Pin admitted, nested Pin admitted)"
    );
}

#[test]
fn inclusive_parse_limits_count_values_exclude_keys_and_preserve_escaped_text() {
    let wire = br#"{"a":[0,"\u00e9"]}"#;
    let exact = WireLimits {
        max_bytes: wire.len(),
        max_nodes: 4,
        max_fan_out: 2,
        max_depth: 2,
    };
    let value = parse_strict(wire, &exact).unwrap();
    assert_eq!(value["a"][1], "é");
    for (limits, expected) in [
        (
            WireLimits {
                max_bytes: wire.len() - 1,
                ..exact
            },
            "byte",
        ),
        (
            WireLimits {
                max_nodes: 3,
                ..exact
            },
            "node",
        ),
        (
            WireLimits {
                max_fan_out: 1,
                ..exact
            },
            "fan-out",
        ),
        (
            WireLimits {
                max_depth: 1,
                ..exact
            },
            "depth",
        ),
    ] {
        assert!(parse_strict(wire, &limits)
            .unwrap_err()
            .reason
            .contains(expected));
    }
}

#[test]
fn escaped_duplicate_names_unknown_tags_and_duplicate_set_members_are_rejected() {
    let limits = WireLimits::V1;
    assert!(parse_strict(br#"{"outer":{"x":1,"\u0078":2}}"#, &limits).is_err());
    assert!(decode_admit::<Sort>(br#"{"kind":"outer","relation":"R"}"#, &limits).is_err());
    assert!(decode_admit::<Selection>(br#"{"kind":"unique","extra":0}"#, &limits).is_err());
    let duplicate_choices = br#"{"kind":"in","a":{"kind":"var","value":"s"},"choices":[{"sort":{"kind":"attr","ty":"str"},"text":"x"},{"text":"\u0078","sort":{"ty":"str","kind":"attr"}}]}"#;
    assert!(decode_admit::<Test>(duplicate_choices, &limits).is_err());
}

#[test]
fn int_choice_sets_use_json_bytes_while_int_values_use_numeric_order() {
    let low = Const::int(2);
    let high = Const::int(10);
    assert!(Value::Const(low.clone()) < Value::Const(high.clone()));
    let test = Test::In {
        a: Term::Var("x".into()),
        choices: [low, high].into_iter().collect(),
    };
    let wire = canonical_json(&test).unwrap();
    let tree: serde_json::Value = serde_json::from_slice(&wire).unwrap();
    assert_eq!(tree["choices"][0]["text"], "10");
    assert_eq!(tree["choices"][1]["text"], "2");
    assert_eq!(
        decode_canonical::<Test>(&wire, &WireLimits::V1).unwrap(),
        test
    );
}
