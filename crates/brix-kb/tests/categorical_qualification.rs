//! Beta 1 qualification (V-12, lane Q): separate-process runs that vary
//! insertion order, array order, matcher engine and (sufficient) budgets, and
//! byte-compare the plan, the chase log, their identities and match results.
//! The oracle executable's library entry point answers the same match and DPO
//! questions independently.
//!
//! A child run is this test binary re-executed with `QUAL_VARIANT` set; the
//! parent never shares process state (statics, caches, allocator order) with
//! it.
use brix_kb::world::categorical::execute::{plot, Plot};
use brix_kb::world::categorical::plot::{Goal, MigrationSpec, Rewire};
use brix_kb::world::categorical::{check_pattern, find, scan_at, PinnedStore};
use brix_kb::world::transition_contract::{
    canonical_json, doc_ref, Engine, Meter, MeterLimits, Pattern, Query, Run,
};
use brix_kb::world::transition_preview::proof_gate::prop::{
    Formula, ProofLimits, PropOp, PropScalar, PropTerm, Scope, VarRef,
};
use brix_kb::world::transition_preview::proof_gate::ProofGateRole;
use brix_kb::world::transition_preview::proof_publication::v2::{
    self, Change, GateOn, GateV2, Grant, ProofPolicyV2, Purpose, RelationActions,
};
use brix_kb::world::transition_preview::{AttrType, Relation, RowId, Rows, Rule, Schema};
use brix_kernel::Budget;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;

const ENV: &str = "QUAL_VARIANT";

fn id(r: &str, k: &str) -> RowId {
    RowId {
        relation: r.into(),
        key: k.into(),
    }
}
fn fields(f: &[(&str, &str)]) -> BTreeMap<String, String> {
    f.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()
}
fn rel(arrows: &[(&str, &str)]) -> Relation {
    Relation {
        key_field: "id".into(),
        attributes: BTreeMap::<String, AttrType>::new(),
        arrows: arrows
            .iter()
            .map(|(a, b)| ((*a).into(), (*b).into()))
            .collect(),
    }
}
fn schema() -> Schema {
    Schema {
        relations: BTreeMap::from([
            ("motif".into(), rel(&[])),
            ("song".into(), rel(&[])),
            ("use".into(), rel(&[("motif", "motif"), ("song", "song")])),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    }
}
/// Motif removal needs a (canonical, two) use at the parent: a two-unit plan.
fn policy() -> ProofPolicyV2 {
    let var = |arrow: &str| PropTerm::Field {
        var: VarRef::Bound { name: "u".into() },
        arrows: vec![arrow.into()],
        field: "id".into(),
    };
    let lit = |s: &str| PropTerm::Lit {
        value: PropScalar::Str { value: s.into() },
    };
    let eq = |a, b| Formula::Cmp {
        op: PropOp::Eq,
        lhs: a,
        rhs: b,
    };
    let f = Formula::Exists {
        var: "u".into(),
        scope: Scope::All {
            relation: "use".into(),
        },
        body: Box::new(Formula::And {
            a: Box::new(eq(var("motif"), lit("canonical"))),
            b: Box::new(eq(var("song"), lit("two"))),
        }),
    };
    let a = |remove| RelationActions {
        add: Grant::Permit,
        remove,
        update: Grant::Permit,
    };
    ProofPolicyV2::new(
        schema(),
        BTreeMap::from([
            ("motif".into(), a(Grant::RequireProof)),
            ("song".into(), a(Grant::Permit)),
            ("use".into(), a(Grant::Permit)),
        ]),
        BTreeMap::from([(
            "motif-removal".into(),
            GateV2::kernel(
                GateOn::Row {
                    relation: "motif".into(),
                    change: Change::Remove,
                },
                ProofGateRole::Authorization,
                f,
                ProofLimits {
                    nodes: 4096,
                    extent_rows: 256,
                    bytes: 65536,
                    steps: 100_000,
                    depth: 64,
                },
            ),
        )]),
        vec![],
    )
}

fn meter(work: u64, matches: u64) -> Meter {
    Meter::new(MeterLimits {
        work,
        bytes: 50_000_000,
        firings: 1_000_000,
        unions: 1_000_000,
        rows: 1_000_000,
        nulls: 100_000,
        depth: 256,
        matches,
        attempts: 1_000_000,
    })
}

fn pattern() -> Pattern {
    serde_json::from_value(json!({
        "vars": {"k": {"kind":"key","relation":"use"}, "m": {"kind":"key","relation":"motif"}},
        "rows": {"u": {"relation":"use","key":{"kind":"var","value":"k"},
                       "fields":{"motif":{"kind":"var","value":"m"}}}},
        "tests": []}))
    .unwrap()
}
fn query() -> Query {
    serde_json::from_value(json!({"mode":"arbitrary","require":"all","seed":{}})).unwrap()
}

/// The child: build the world in the requested insertion/array order, then
/// print `plan id, plan bytes, chase-log bytes, match bytes` as hex.
#[test]
fn qualification_child() {
    let Ok(raw) = std::env::var(ENV) else { return };
    let v: Value = serde_json::from_str(&raw).unwrap();
    let reverse = v["reverse"].as_bool().unwrap();
    let engine = if v["engine"] == "scan" {
        Engine::Scan
    } else {
        Engine::Indexed
    };
    let work = v["work"].as_u64().unwrap();
    let dir = std::env::temp_dir().join(format!("brix-qual-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.join("world");
    let genesis = v2::init(&root, "w", &policy()).unwrap();
    let mut rows: Vec<(RowId, BTreeMap<String, String>)> = vec![
        (id("motif", "canonical"), fields(&[])),
        (id("motif", "draft"), fields(&[])),
        (id("motif", "draft2"), fields(&[])),
        (id("song", "one"), fields(&[])),
        (id("song", "two"), fields(&[])),
        (
            id("use", "a"),
            fields(&[("motif", "draft"), ("song", "one")]),
        ),
        (
            id("use", "b"),
            fields(&[("motif", "draft2"), ("song", "two")]),
        ),
        (
            id("use", "u0"),
            fields(&[("motif", "canonical"), ("song", "one")]),
        ),
    ];
    let mut rewires = vec![
        Rewire {
            victim: id("motif", "draft"),
            into: id("motif", "canonical"),
        },
        Rewire {
            victim: id("motif", "draft2"),
            into: id("motif", "canonical"),
        },
    ];
    if reverse {
        rows.reverse();
        rewires.reverse();
    }
    let seed = v2::preview_unit(
        &root,
        genesis,
        vec![Rule {
            left: Rows::new(),
            interface: Rows::new(),
            right: rows.into_iter().collect(),
        }],
        "seed",
        Purpose::Direct,
        Budget::new(5_000_000, 64),
    )
    .unwrap();
    let pin = v2::apply_unit(&root, &seed, Budget::new(5_000_000, 64))
        .unwrap()
        .child;
    let goal = Goal {
        origin: pin,
        dest_origin: pin,
        enrolled: vec![],
        spec_ref: None,
        spec: MigrationSpec {
            refutation_profile: Default::default(),
            target_births: Default::default(),
            egd_order: Default::default(),
            rewires,
            ..Default::default()
        },
    };
    let mut m = meter(work, 1_000_000);
    let Run::Finished(Plot::Ready(plan)) =
        plot(&root, &goal, pin, &[], &mut m, Budget::new(5_000_000, 64)).unwrap()
    else {
        panic!("a sufficient budget must produce a plan")
    };
    let (store, ids) = PinnedStore::open_proof_world(&root).unwrap();
    let checked = match check_pattern(store.catalogue(), pattern(), &mut m).unwrap() {
        Run::Finished(c) => c,
        Run::Unfinished(_) => panic!("pattern admission interrupted"),
    };
    let Run::Finished(inst) = scan_at(&store, pin, &ids, &mut m).unwrap() else {
        panic!("scan interrupted")
    };
    let found = find(inst.instance(), &checked, &query(), engine, &mut m).unwrap();
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    println!(
        "QUAL {} {} {} {} {}",
        hex(&canonical_json(&pin).unwrap()),
        plan.id().unwrap().to_hex(),
        hex(&plan.canonical_bytes().unwrap()),
        hex(&canonical_json(&plan.chase.log).unwrap()),
        hex(&canonical_json(&found).unwrap()),
    );
    let _ = doc_ref(&goal);
    let _ = std::fs::remove_dir_all(&dir);
}

fn child(variant: Value) -> Vec<String> {
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "qualification_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(ENV, variant.to_string())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "child {variant}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let at = text
        .find("QUAL ")
        .unwrap_or_else(|| panic!("child {variant} printed no result:\n{text}"));
    text[at..]
        .lines()
        .next()
        .unwrap()
        .split(' ')
        .skip(1)
        .map(str::to_string)
        .collect()
}

#[test]
fn plan_log_ids_and_matches_are_byte_stable_across_processes_orders_engines_and_budgets() {
    let base = child(json!({"reverse": false, "engine": "indexed", "work": 50_000_000u64}));
    let (pin, id, plan, log, found) = (&base[0], &base[1], &base[2], &base[3], &base[4]);
    for variant in [
        json!({"reverse": true, "engine": "indexed", "work": 50_000_000u64}),
        json!({"reverse": false, "engine": "scan", "work": 50_000_000u64}),
        json!({"reverse": true, "engine": "scan", "work": 9_000_000u64}),
        json!({"reverse": false, "engine": "indexed", "work": 123_456_789u64}),
    ] {
        let got = child(variant.clone());
        // Rewire order is part of the goal's identity, so the plan (which names
        // its goal) differs only when `reverse` flips it; everything the goal
        // does not name must still agree byte for byte.
        assert_eq!(
            &got[0], pin,
            "{variant}: the pin depends on insertion order"
        );
        assert_eq!(&got[4], found, "{variant}: match bytes");
        if variant["reverse"] == false {
            assert_eq!(&got[1], id, "{variant}: plan id");
            assert_eq!(&got[2], plan, "{variant}: plan bytes");
            assert_eq!(&got[3], log, "{variant}: chase log bytes");
        } else {
            let (a, b): (Value, Value) = (
                serde_json::from_slice(&unhex(plan)).unwrap(),
                serde_json::from_slice(&unhex(&got[2])).unwrap(),
            );
            for k in ["steps", "edges", "units", "chase", "deps", "current"] {
                assert_eq!(a["body"][k], b["body"][k], "{variant}: plan field {k}");
            }
        }
    }
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

#[test]
fn oracle_executable_entry_point_agrees_with_production_match() {
    use brix_csets_oracle::fixture::answer_bytes;
    use brix_csets_oracle::json::{canon, parse, Limits, J};
    use brix_csets_oracle::model::{doc_bytes, doc_digest, hex};
    // Objects: pattern (production F1 doc), query, instance, schema, rows, rule.
    let doc = |format: &str, body: Value| -> (Value, Value) {
        let j = parse(body.to_string().as_bytes(), &Limits::BETA1).unwrap();
        let digest = hex(&doc_digest(format, &j));
        let bytes: String = doc_bytes(format, &j)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        (
            json!({"format": format, "digest": digest}),
            json!({"reference": {"format": format, "digest": digest}, "bytes_hex": bytes}),
        )
    };
    let key = |r: &str, k: &str| json!({"kind":"const","value":{"sort":{"kind":"key","relation":r},"text":k}});
    let row = |r: &str, k: &str, f: Value| json!({"id": {"relation": r, "key": key(r, k)["value"]}, "fields": f});
    let sym =
        |r: &str, k: &str, f: Value| json!({"id": {"relation": r, "key": key(r, k)}, "fields": f});
    let _ = row;
    let (pat_ref, pat_obj) = doc(
        "brix.world.pattern@1",
        serde_json::to_value(pattern()).unwrap(),
    );
    let (q_ref, q_obj) = doc(
        "brix.oracle.query@1",
        serde_json::to_value(query()).unwrap(),
    );
    let inst_rows = vec![
        sym("motif", "canonical", json!({})),
        sym(
            "use",
            "a",
            json!({"motif": key("motif", "canonical"), "song": key("song", "one")}),
        ),
    ];
    let (i_ref, i_obj) = doc(
        "brix.oracle.instance@1",
        json!({"pin": null, "rows": inst_rows}),
    );
    let fixture = |op: &str, inputs: Value, objects: Vec<Value>| {
        json!({"format": "brix.oracle.fixture@1", "body": {
            "operation": op, "inputs": inputs, "roots": [], "objects": objects,
            "limits": {"firings": 1000}}})
    };
    let answer = |f: Value| -> (Value, i32) {
        let (bytes, code) = answer_bytes(f.to_string().as_bytes());
        (serde_json::from_slice(&bytes).unwrap(), code)
    };
    let (a, code) = answer(fixture(
        "match",
        json!({"pattern": pat_ref, "query": q_ref, "instance": i_ref}),
        vec![pat_obj.clone(), q_obj.clone(), i_obj.clone()],
    ));
    assert_eq!(code, 0, "{a}");
    assert_eq!(a["body"]["status"], "completed", "{a}");
    // The answer's bytes hash to its Ref, and the production matcher agrees.
    let result_bytes = unhex(a["body"]["bytes_hex"].as_str().unwrap());
    let parsed = parse(&result_bytes, &Limits::BETA1).unwrap();
    assert_eq!(
        hex(&doc_digest(
            "brix.oracle.result@1",
            parsed.get("body").unwrap()
        )),
        a["body"]["result"]["digest"]
    );
    let production = {
        let cat = brix_kb::world::categorical::Catalogue::new(schema()).unwrap();
        let rows: Rows = [
            (id("motif", "canonical"), fields(&[])),
            (
                id("use", "a"),
                fields(&[("motif", "canonical"), ("song", "one")]),
            ),
        ]
        .into_iter()
        .collect();
        let _ = (&cat, &rows);
        // Production matcher over the same symbolic instance.
        let inst = brix_kb::world::categorical::Instance::from_rows(&cat, &rows).unwrap();
        let mut m = meter(1_000_000, 1_000_000);
        let Run::Finished(p) = check_pattern(&cat, pattern(), &mut m).unwrap() else {
            panic!()
        };
        find(&inst, &p, &query(), Engine::Scan, &mut m).unwrap()
    };
    let oracle_matches: Value =
        serde_json::from_slice(&canon(parsed.get("body").unwrap())).unwrap();
    let prod: Value = serde_json::to_value(&production.result).unwrap();
    assert_eq!(
        oracle_matches["value"], prod["value"]["value"],
        "oracle {oracle_matches} vs production {prod}"
    );
    // Missing object: refused with exit 2 and a named witness, never a result.
    let (bad, code) = answer(fixture(
        "match",
        json!({"pattern": pat_ref, "query": q_ref, "instance": i_ref}),
        vec![pat_obj.clone(), q_obj.clone()],
    ));
    assert_eq!(code, 2);
    assert_eq!(bad["body"]["status"], "invalid");
    assert_eq!(bad["body"]["result"], Value::Null);
    // Every contract operation has a handler: absent inputs are malformed,
    // never an unconditional "unsupported" with exit 0 (review2 B30).
    let (u, code) = answer(fixture("gate", json!({}), vec![]));
    assert_eq!(code, 2);
    assert_eq!(u["body"]["status"], "invalid");
    // Tampered object bytes (digest no longer matches the reference).
    let mut tampered = i_obj.clone();
    tampered["bytes_hex"] = json!(format!("{}00", tampered["bytes_hex"].as_str().unwrap()));
    let (t, code) = answer(fixture(
        "match",
        json!({"pattern": pat_ref, "query": q_ref, "instance": i_ref}),
        vec![pat_obj, q_obj, tampered],
    ));
    assert_eq!(code, 2, "{t}");
    let _ = (J::Null, PathBuf::new());
}
