mod common;
use brix_csets_oracle::{
    dpo::OSchema,
    json::{parse, Limits, J},
    matcher::{find, find_checked, FindOutcome},
    model::*,
};
use common::*;

#[test]
fn public_find_does_not_certify_symbolic_absence() {
    let i = inst(vec![row("R", "a", &[("n", nullv(isort(), 1))])]);
    let p = pat(
        &[("k", ksort("R")), ("v", isort())],
        &[("a", atom("R", var("k"), &[("n", var("v"))]))],
        vec![Test::Lt(var("v"), Term::Const(ic(1)))],
    );
    let q = query(Mode::Monic, Require::Absent);
    assert!(matches!(find_checked(&i,&p,&q),Ok(FindOutcome::Undecided(found)) if found.is_empty()));
    assert!(
        !matches!(find(&i, &p, &q), Ok(Matches::NoMatch)),
        "same symbolic candidate discharged absence via public find"
    );
}

fn cert(deps: J) -> MatchCert {
    MatchCert {
        view: At {
            pin: Pin {
                manifest_digest: [1; 32],
                revision_digest: [2; 32],
                revision_seq: 1,
            },
            logical: [3; 32],
        },
        pattern: Ref {
            format: F_PATTERN.to_owned(),
            digest: [4; 32],
        },
        query: query(Mode::Monic, Require::All),
        selection: Selection::ForEach,
        selected: vec![],
        outcome: Matches::NoMatch,
        deps,
    }
}
fn deps(gaps: &str, scans: &str, loci: &str) -> J {
    let d = "11".repeat(32);
    let json = format!(
        r#"{{"subject":"{d}","extractor":{{"format":"ref","digest":"{d}"}},"rows":[],"scans":{scans},"idents":[],"loci":{loci},"gaps":{gaps},"complete":false}}"#
    );
    parse(json.as_bytes(), &Limits::BETA1).unwrap()
}
fn canonical_deps(d: J) -> Result<MatchCert, brix_csets_oracle::json::OErr> {
    let bytes = doc_bytes(F_MATCH_CERT, &enc_match_cert(&cert(d)));
    decode_canonical_doc(
        &bytes,
        F_MATCH_CERT,
        |v, p| dec_match_cert(v, p, DepsMode::Full),
        enc_match_cert,
    )
}
#[test]
fn full_deps_validates_nested_field_types() {
    assert!(canonical_deps(deps(r#"["a","z"]"#, "[]", "[]")).is_ok());
    let d = "22".repeat(32);
    let pin = format!(r#"{{"revision_seq":1,"manifest_digest":"{d}","revision_digest":"{d}"}}"#);
    let locus = format!(r#"{{"side":"world","at":{{"kind":"published","value":{pin}}}}}"#);
    let scans = format!(
        r#"[{{"locus":{locus},"extent":{{"kind":"all","relation":false}},"mode":"positive"}}]"#
    );
    let loci = format!(
        r#"[{{"side":"world","at":{{"kind":"candidate","parent":{pin},"logical":"{d}","step":4294967296}}}}]"#
    );
    let accepted: Vec<_> = [
        ("bool relation", deps("[]", &scans, "[]")),
        ("oversize u32", deps("[]", "[]", &loci)),
    ]
    .into_iter()
    .filter(|(_, d)| canonical_deps(d.clone()).is_ok())
    .map(|(name, _)| name)
    .collect();
    assert!(
        accepted.is_empty(),
        "Full canonical MatchCert admitted {accepted:?}"
    );
}

#[test]
fn alias_groups_reject_duplicates_on_admission() {
    let decode = |groups: &str| {
        let bytes = format!(
            r#"{{"format":"brix.world.template@1","body":{{"left":{{"rows":{{}},"vars":{{}},"tests":[]}},"keep":[],"set_attrs":{{}},"add":{{}},"preserved_alias_groups":{groups}}}}}"#
        );
        decode_admit_doc(bytes.as_bytes(), F_TEMPLATE, dec_template)
    };
    let failures: Vec<_> = [r#"[["a","b"],["a","b"]]"#]
        .into_iter()
        .filter(|g| decode(g).is_ok())
        .collect();
    assert!(
        failures.is_empty(),
        "admitted invalid partitions: {failures:?}"
    );
}

#[test]
fn malformed_schema_paths_do_not_disappear_at_oracle_admission() {
    let malformed = br#"{"relations":{"R":{"key_field":"id","attributes":{},"arrows":{}}},"equations":[{"source":"R","left":[false],"right":[]}]}"#;
    assert!(
        OSchema::from_json(malformed).is_err(),
        "an invalid path was reduced to the empty identity path"
    );
}
