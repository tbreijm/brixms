//! Lane P through the real `brix` binary: `recheck-claim` gate targets and
//! `verify-projection`. Every run is a separate process.
use brix_kb::world::impact::delta::{diff_edits, Edit};
use brix_kb::world::projection::{
    build_projection_receipt, read_managed_rows, ProjectionMap, RelationMap, WorldProgram,
};
use brix_kb::world::transition_contract::{doc_ref, encode_doc, Meter, MeterLimits, Run};
use brix_kb::world::transition_preview::proof_gate::prop::{
    Formula, ProofLimits, PropOp, PropTerm, Scope, VarRef,
};
use brix_kb::world::transition_preview::proof_gate::ProofGateRole;
use brix_kb::world::transition_preview::proof_publication::v2::{
    self, Change, GateOn, GateV2, Grant, ProofPolicyV2, Purpose, RelationActions,
};
use brix_kb::world::transition_preview::Base as Pin;
use brix_kb::world::transition_preview::{AttrType, Relation, RowId, Rows, Rule, Schema};
use brix_kb::world::{TupleRecord, WorldBatch, WorldBatchOp, WorldKey, WorldSession};
use brix_kernel::Budget;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

fn budget() -> Budget {
    Budget::new(5_000_000, 64)
}
fn rid(r: &str, k: &str) -> RowId {
    RowId {
        relation: r.into(),
        key: k.into(),
    }
}
fn flds(f: &[(&str, &str)]) -> BTreeMap<String, String> {
    f.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()
}
fn rel(attrs: &[(&str, AttrType)]) -> Relation {
    Relation {
        key_field: "id".into(),
        attributes: attrs.iter().map(|(k, v)| ((*k).into(), *v)).collect(),
        arrows: BTreeMap::new(),
    }
}
fn limits64() -> ProofLimits {
    ProofLimits {
        nodes: 4096,
        extent_rows: 256,
        bytes: 65536,
        steps: 100_000,
        depth: 64,
    }
}
/// A motif may be removed only while a grant row names it.
fn grant_policy() -> ProofPolicyV2 {
    let schema = Schema {
        relations: BTreeMap::from([
            ("motif".into(), rel(&[])),
            ("grant".into(), rel(&[("for_row", AttrType::Str)])),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    };
    let granted = Formula::Exists {
        var: "g".into(),
        scope: Scope::All {
            relation: "grant".into(),
        },
        body: Box::new(Formula::Cmp {
            op: PropOp::Eq,
            lhs: PropTerm::Field {
                var: VarRef::Bound { name: "g".into() },
                arrows: vec![],
                field: "for_row".into(),
            },
            rhs: PropTerm::Field {
                var: VarRef::Subject,
                arrows: vec![],
                field: "id".into(),
            },
        }),
    };
    let a = |remove| RelationActions {
        add: Grant::Permit,
        remove,
        update: Grant::Permit,
    };
    let mut p = ProofPolicyV2::new(
        schema,
        BTreeMap::from([
            ("motif".into(), a(Grant::RequireProof)),
            ("grant".into(), a(Grant::Permit)),
        ]),
        BTreeMap::new(),
        vec![],
    );
    p.gates.insert(
        "needs-grant".into(),
        GateV2::kernel(
            GateOn::Row {
                relation: "motif".into(),
                change: Change::Remove,
            },
            ProofGateRole::Authorization,
            granted,
            limits64(),
        ),
    );
    p
}

struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn scratch(tag: &str) -> Dir {
    static N: AtomicU64 = AtomicU64::new(0);
    let p = std::env::temp_dir().join(format!(
        "brix-p-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&p).unwrap();
    Dir(p)
}
fn add(rows: &[(RowId, BTreeMap<String, String>)]) -> Rule {
    Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: rows.iter().cloned().collect(),
    }
}
fn remove(rows: &[(RowId, BTreeMap<String, String>)]) -> Rule {
    Rule {
        left: rows.iter().cloned().collect(),
        interface: Rows::new(),
        right: Rows::new(),
    }
}
fn pin_json(p: Pin) -> Value {
    serde_json::to_value(p).unwrap()
}
fn bin() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_brix")
        .or_else(|| std::env::var_os("NEXTEST_BIN_EXE_brix"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_brix")))
}

struct Ran {
    code: i32,
    stdout: String,
    json: Value,
}
impl Ran {
    fn body(&self) -> &Value {
        &self.json["body"]
    }
    fn value(&self) -> &Value {
        &self.json["body"]["outcome"]["value"]
    }
}
fn run(dir: &Path, world: &Path, cmd: &str, input: &Value, extra: &[&str]) -> Ran {
    static N: AtomicU64 = AtomicU64::new(0);
    let file = dir.join(format!("in-{}.json", N.fetch_add(1, Ordering::Relaxed)));
    fs::write(&file, input.to_string()).unwrap();
    let out = Command::new(bin())
        .args(["world", "transition", cmd, "--world"])
        .arg(world)
        .arg("--input")
        .arg(&file)
        .args(extra)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let json: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
        panic!(
            "{cmd}: not JSON ({e}): {stdout}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    Ran {
        code: out.status.code().unwrap(),
        stdout,
        json,
    }
}
fn tree(root: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        let mut es: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        es.sort();
        for p in es {
            if p.is_dir() {
                walk(base, &p, out);
            } else {
                out.push((
                    p.strip_prefix(base).unwrap().display().to_string(),
                    fs::read(&p).unwrap(),
                ));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out
}

// ---------------------------------------------------------------------------
// recheck-claim: gate targets
// ---------------------------------------------------------------------------

struct GateWorld {
    dir: Dir,
    root: PathBuf,
    p0: Pin,
    p1: Pin,
    p2: Pin,
}
/// p1 seeds motifs m1, m2 and a grant for m1; p2 removes m1 (authorized).
fn gate_world() -> GateWorld {
    let dir = scratch("gate");
    let root = dir.0.join("world");
    let p0 = v2::init(&root, "w", &grant_policy()).unwrap();
    let seed = vec![
        (rid("motif", "m1"), flds(&[])),
        (rid("motif", "m2"), flds(&[])),
    ];
    let r = v2::preview_unit(
        &root,
        p0,
        vec![add(&seed)],
        "seed",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    let seeded = v2::apply_unit(&root, &r, budget()).unwrap().child;
    // The credential is issued by the owner entry point, never by a managed
    // transition (C-1 l.95-99).
    let p1 = v2::issue_credentials(
        &root,
        seeded,
        vec![add(&[(rid("grant", "g1"), flds(&[("for_row", "m1")]))])],
        "grant-m1",
        budget(),
    )
    .unwrap()
    .child;
    let r = v2::preview_unit(
        &root,
        p1,
        vec![remove(&[(rid("motif", "m1"), flds(&[]))])],
        "retire-m1",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    let p2 = v2::apply_unit(&root, &r, budget()).unwrap().child;
    GateWorld {
        dir,
        root,
        p0,
        p1,
        p2,
    }
}

fn applied(
    _w: &GateWorld,
    parent: Pin,
    child: Pin,
    site: Value,
    gate: &str,
    subject: Value,
) -> Value {
    json!({"target": {"kind": "applied_gate",
        "edge": {"parent": pin_json(parent), "child": pin_json(child)},
        "site": site, "gate": gate, "subject": subject}})
}

#[test]
fn recheck_applied_gate_establishes_from_the_replayed_record_and_fails_closed() {
    let w = gate_world();
    let step0 = json!({"kind": "step", "index": 0});
    let m1 = json!({"relation": "motif", "key": "m1"});
    let before = tree(&w.root);
    let ok = run(
        &w.dir.0,
        &w.root,
        "recheck-claim",
        &applied(&w, w.p1, w.p2, step0.clone(), "needs-grant", m1.clone()),
        &[],
    );
    assert_eq!(ok.code, 0, "{}", ok.stdout);
    assert_eq!(ok.value()["kind"], "established");
    let grade = &ok.value()["grade"];
    assert_eq!(grade["grade"], "proven");
    assert_eq!(
        grade["at"],
        json!({"kind": "published", "value": pin_json(w.p1)}),
        "authorization was checked at the parent"
    );
    assert_eq!(grade["published_child"], pin_json(w.p2));
    assert_eq!(grade["role"], "authorization");
    assert!(grade["context"].as_str().is_some());
    assert!(grade["proposition"].as_str().is_some());
    assert_eq!(
        grade["evidence"]["format"],
        "brix.world.publication-record@2"
    );
    // An unnamed subject is unambiguous here (one removal): same verdict.
    let any = run(
        &w.dir.0,
        &w.root,
        "recheck-claim",
        &applied(&w, w.p1, w.p2, step0.clone(), "needs-grant", Value::Null),
        &[],
    );
    assert_eq!(any.code, 0, "{}", any.stdout);
    assert_eq!(any.value()["grade"]["target"], grade["target"]);

    // Everything else is Pending (no grade), exit 1, and says why.
    let pending = |input: Value, reason: &str| {
        let r = run(&w.dir.0, &w.root, "recheck-claim", &input, &[]);
        assert_eq!(r.code, 1, "{}", r.stdout);
        assert_eq!(r.value()["kind"], "pending", "{}", r.stdout);
        assert_eq!(r.value()["reason"], reason);
        assert!(r.value().get("grade").is_none());
    };
    pending(
        applied(&w, w.p1, w.p2, step0.clone(), "no-such-gate", Value::Null),
        "no_such_gate_at_site",
    );
    pending(
        applied(
            &w,
            w.p1,
            w.p2,
            json!({"kind": "step", "index": 7}),
            "needs-grant",
            Value::Null,
        ),
        "no_such_gate_at_site",
    );
    pending(
        applied(
            &w,
            w.p1,
            w.p2,
            step0.clone(),
            "needs-grant",
            json!({"relation": "motif", "key": "m2"}),
        ),
        "no_such_gate_at_site",
    );
    // Not a single published unit: a bare pin pair is not a gate site.
    pending(
        applied(&w, w.p0, w.p2, step0.clone(), "needs-grant", m1.clone()),
        "edge_is_not_one_published_unit",
    );
    // Read-only: no file of the world changed.
    assert_eq!(tree(&w.root), before);

    // A forged parent pin is a refusal, not a pending or an established.
    let mut forged = w.p1;
    forged.revision_digest = w.p0.revision_digest;
    let r = run(
        &w.dir.0,
        &w.root,
        "recheck-claim",
        &applied(&w, forged, w.p2, step0.clone(), "needs-grant", m1.clone()),
        &[],
    );
    assert_eq!(r.code, 1, "{}", r.stdout);
    assert_eq!(r.json["format"], "brix.cli.transition-error@2");
    // An interrupted replay is never a verdict.
    let cut = run(
        &w.dir.0,
        &w.root,
        "recheck-claim",
        &applied(&w, w.p1, w.p2, step0.clone(), "needs-grant", m1.clone()),
        &["--limit", "kernel_steps=1"],
    );
    assert_eq!(cut.code, 1, "{}", cut.stdout);
    assert_ne!(cut.value()["kind"], "established", "{}", cut.stdout);
    assert_eq!(tree(&w.root), before);
}

#[test]
fn a_tampered_retained_record_is_never_established() {
    let w = gate_world();
    let mut record = None;
    fn walk(dir: &Path, out: &mut Option<PathBuf>) {
        for e in fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.file_name().is_some_and(|n| n == "3.transition") {
                *out = Some(p);
            }
        }
    }
    walk(&w.root, &mut record);
    let record = record.expect(
        "retained record of revision 3 (the retirement; revision 2 is the owner-issued grant)",
    );
    let mut bytes = fs::read(&record).unwrap();
    let at = bytes.len() / 2;
    bytes[at] ^= 1;
    fs::write(&record, bytes).unwrap();
    let r = run(
        &w.dir.0,
        &w.root,
        "recheck-claim",
        &applied(
            &w,
            w.p1,
            w.p2,
            json!({"kind": "step", "index": 0}),
            "needs-grant",
            json!({"relation": "motif", "key": "m1"}),
        ),
        &[],
    );
    assert_eq!(r.code, 1, "{}", r.stdout);
    assert_eq!(r.json["format"], "brix.cli.transition-error@2");
}

#[test]
fn recheck_proposed_gate_replays_an_unpublished_unit_and_never_publishes() {
    let w = gate_world();
    let step0 = json!({"kind": "step", "index": 0});
    let m2 = json!({"relation": "motif", "key": "m2"});
    // Retiring m2 has no grant: the gate is violated, with a dual and no grade.
    let bad = v2::unchecked_request(
        &w.root,
        w.p2,
        vec![remove(&[(rid("motif", "m2"), flds(&[]))])],
        "retire-m2",
        Purpose::Direct,
    )
    .unwrap();
    let named = |req: &v2::UnitRequest| {
        json!({"format": "brix.world.transition.request@2",
               "digest": req.digest().unwrap().to_hex()})
    };
    let target = |req: &v2::UnitRequest| {
        json!({"target": {"kind": "proposed_gate", "request": named(req),
                          "site": step0.clone(), "gate": "needs-grant", "subject": m2.clone()}})
    };
    let file = w.dir.0.join("bad-request.json");
    fs::write(&file, serde_json::to_vec(&bad).unwrap()).unwrap();
    let before = tree(&w.root);
    let v = run(
        &w.dir.0,
        &w.root,
        "recheck-claim",
        &target(&bad),
        &["--artifact", file.to_str().unwrap()],
    );
    assert_eq!(v.code, 1, "{}", v.stdout);
    assert_eq!(v.value()["kind"], "violated");
    assert_eq!(v.value()["grade"], Value::Null);
    assert_eq!(v.value()["polarity"], "dual_holds");
    // A grant added first makes the same retirement establish at ITS parent.
    let p3 = v2::issue_credentials(
        &w.root,
        w.p2,
        vec![add(&[(rid("grant", "g2"), flds(&[("for_row", "m2")]))])],
        "grant-m2",
        budget(),
    )
    .unwrap()
    .child;
    let good = v2::unchecked_request(
        &w.root,
        p3,
        vec![remove(&[(rid("motif", "m2"), flds(&[]))])],
        "retire-m2-granted",
        Purpose::Direct,
    )
    .unwrap();
    let gfile = w.dir.0.join("good-request.json");
    fs::write(&gfile, serde_json::to_vec(&good).unwrap()).unwrap();
    let head_before = fs::read(w.root.join("HEAD")).unwrap();
    let before_good = tree(&w.root);
    let e = run(
        &w.dir.0,
        &w.root,
        "recheck-claim",
        &target(&good),
        &["--artifact", gfile.to_str().unwrap()],
    );
    assert_eq!(e.code, 0, "{}", e.stdout);
    assert_eq!(e.value()["kind"], "established");
    assert_eq!(
        e.value()["grade"]["at"],
        json!({"kind": "published", "value": pin_json(p3)})
    );
    assert!(e.value()["grade"]["published_child"].is_null());
    assert_eq!(fs::read(w.root.join("HEAD")).unwrap(), head_before);
    assert_eq!(tree(&w.root), before_good, "nothing was published");
    // The document must be the one the target names.
    let swapped = run(
        &w.dir.0,
        &w.root,
        "recheck-claim",
        &target(&bad),
        &["--artifact", gfile.to_str().unwrap()],
    );
    assert_eq!(swapped.code, 1, "{}", swapped.stdout);
    assert_eq!(swapped.json["format"], "brix.cli.transition-error@2");
    // Without the document the CLI says so (usage), never a verdict.
    let missing = run(&w.dir.0, &w.root, "recheck-claim", &target(&good), &[]);
    assert_eq!(missing.code, 2, "{}", missing.stdout);
    // A refused-at-another-gate unit is Pending, not this gate's verdict.
    let other = run(
        &w.dir.0,
        &w.root,
        "recheck-claim",
        &json!({"target": {"kind": "proposed_gate", "request": named(&good),
                           "site": step0.clone(), "gate": "no-such-gate", "subject": null}}),
        &["--artifact", gfile.to_str().unwrap()],
    );
    assert_eq!(other.code, 1, "{}", other.stdout);
    assert_eq!(other.value()["kind"], "pending");
    let _ = before;
}

// ---------------------------------------------------------------------------
// verify-projection
// ---------------------------------------------------------------------------

fn proj_schema() -> Schema {
    Schema {
        relations: BTreeMap::from([
            ("motif".into(), rel(&[("status", AttrType::Str)])),
            (
                "use".into(),
                Relation {
                    key_field: "id".into(),
                    attributes: BTreeMap::new(),
                    arrows: BTreeMap::from([("motif".into(), "motif".into())]),
                },
            ),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    }
}
const PROGRAM: &str = r#"
rel input motifs: { id: Str } key id
rel input uses: { id: Str, motif: Str } key id
"#;
fn proj_map() -> ProjectionMap {
    ProjectionMap {
        relations: vec![
            RelationMap {
                source: "motif".into(),
                dest: "root::motifs".into(),
                key_field: "id".into(),
                fields: BTreeMap::new(),
                dropped_fields: BTreeSet::from(["status".into()]),
            },
            RelationMap {
                source: "use".into(),
                dest: "root::uses".into(),
                key_field: "id".into(),
                fields: BTreeMap::from([("motif".into(), "motif".into())]),
                dropped_fields: BTreeSet::new(),
            },
        ],
        excluded_relations: BTreeSet::new(),
    }
}

struct ProjWorld {
    dir: Dir,
    managed: PathBuf,
    program: PathBuf,
    edge: (Pin, Pin),
    q: (Pin, Pin),
}
fn proj_world() -> ProjWorld {
    let dir = scratch("proj");
    let managed = dir.0.join("managed");
    let all = RelationActions {
        add: Grant::Permit,
        remove: Grant::Permit,
        update: Grant::Permit,
    };
    let policy = ProofPolicyV2::new(
        proj_schema(),
        BTreeMap::from([("motif".into(), all.clone()), ("use".into(), all)]),
        BTreeMap::new(),
        vec![],
    );
    let p0 = v2::init(&managed, "m", &policy).unwrap();
    let seed = vec![
        (rid("motif", "old"), flds(&[("status", "draft")])),
        (rid("motif", "new"), flds(&[("status", "canonical")])),
        (rid("use", "u-old"), flds(&[("motif", "old")])),
    ];
    let r = v2::preview_unit(
        &managed,
        p0,
        vec![add(&seed)],
        "seed",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    let p1 = v2::apply_unit(&managed, &r, budget()).unwrap().child;
    let ctx =
        |m: &str, s: &str| -> Rows { Rows::from([(rid("motif", m), flds(&[("status", s)]))]) };
    let (c_new, c_old) = (ctx("new", "canonical"), ctx("old", "draft"));
    let mut r_add = c_new.clone();
    r_add.insert(rid("use", "u-new"), flds(&[("motif", "new")]));
    let mut l_del = c_old.clone();
    l_del.insert(rid("use", "u-old"), flds(&[("motif", "old")]));
    let r = v2::preview_unit(
        &managed,
        p1,
        vec![
            Rule {
                left: c_new.clone(),
                interface: c_new,
                right: r_add,
            },
            Rule {
                left: l_del,
                interface: c_old.clone(),
                right: c_old,
            },
        ],
        "rewire",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    let p2 = v2::apply_unit(&managed, &r, budget()).unwrap().child;

    let program = dir.0.join("program");
    let sources = BTreeMap::from([("root".to_string(), PROGRAM.to_string())]);
    let mut world = WorldSession::from_program_with_sources(&program, "root", &sources).unwrap();
    let map = proj_map();
    let mut m = Meter::new(MeterLimits {
        work: 10_000_000,
        rows: 1 << 20,
        ..MeterLimits::default()
    });
    let rows = |p: Pin, m: &mut Meter| match read_managed_rows(&managed, p, m).unwrap() {
        Run::Finished(r) => r.into_rows(),
        _ => panic!(),
    };
    let (r1, r2) = (rows(p1, &mut m), rows(p2, &mut m));
    let ops = |edits: &[Edit]| -> Vec<WorldBatchOp> {
        edits
            .iter()
            .map(|e| match &e.new {
                Some(f) => {
                    let mut rec = TupleRecord::new();
                    for (k, v) in f {
                        rec.set_str(k, v);
                    }
                    WorldBatchOp::Upsert {
                        relation: e.id.relation.clone(),
                        key: WorldKey::from_str(&e.id.key),
                        tuple: rec.to_tuple(),
                    }
                }
                None => WorldBatchOp::Remove {
                    relation: e.id.relation.clone(),
                    key: WorldKey::from_str(&e.id.key),
                },
            })
            .collect()
    };
    let pin_of = |w: &WorldSession| Pin {
        manifest_digest: w.manifest().digest(),
        revision_seq: w.current_revision(),
        revision_digest: w.current_revision_digest().unwrap(),
    };
    let seed_edits = diff_edits(&Rows::new(), &map.apply(&r1).rows);
    world
        .apply_batch(WorldBatch::new(0, "seed", ops(&seed_edits)))
        .unwrap();
    let q1 = pin_of(&world);
    world
        .apply_batch(WorldBatch::new(1, "mig", ops(&map.mapped_edits(&r1, &r2))))
        .unwrap();
    let q2 = pin_of(&world);
    ProjWorld {
        dir,
        managed,
        program,
        edge: (p1, p2),
        q: (q1, q2),
    }
}

fn proj_input(pw: &ProjWorld, map: &ProjectionMap, mutate: impl Fn(&mut Value)) -> Value {
    let (store, _) =
        brix_kb::world::categorical::PinnedStore::open_proof_world(&pw.managed).unwrap();
    let mut m = Meter::new(MeterLimits {
        work: 10_000_000,
        rows: 1 << 20,
        ..MeterLimits::default()
    });
    let edge = brix_kb::world::impact::delta::Edge {
        parent: pw.edge.0,
        child: pw.edge.1,
    };
    let receipt = match build_projection_receipt(
        &store,
        &WorldProgram {
            root: pw.program.clone(),
        },
        map,
        edge,
        pw.q.0,
        pw.q.1,
        &mut m,
    )
    .unwrap()
    {
        Run::Finished(r) => r,
        _ => panic!(),
    };
    let doc = |bytes: Vec<u8>| -> Value { serde_json::from_slice(&bytes).unwrap() };
    let mut v = json!({
        "target": {
            "source": {"parent": pin_json(pw.edge.0), "child": pin_json(pw.edge.1)},
            "program_before": pin_json(pw.q.0),
            "program_after": pin_json(pw.q.1),
            "mapping": serde_json::to_value(doc_ref(map).unwrap()).unwrap(),
            "required_scope": {"kind": "explicit", "keys": []},
        },
        "receipt": doc(encode_doc(&receipt).unwrap()),
        "map": doc(encode_doc(map).unwrap()),
        "program_world": pw.program.to_str().unwrap(),
    });
    mutate(&mut v);
    v
}

#[test]
fn verify_projection_exit_codes_partial_coverage_and_refusals() {
    let pw = proj_world();
    let map = proj_map();
    let run_it = |input: &Value| run(&pw.dir.0, &pw.managed, "verify-projection", input, &[]);
    let before_managed = tree(&pw.managed);
    let before_program = tree(&pw.program);

    // A mapped deletion verifies: exit 0, complete coverage, named relations.
    let ok = run_it(&proj_input(&pw, &map, |_| {}));
    assert_eq!(ok.code, 0, "{}", ok.stdout);
    assert_eq!(ok.json["format"], "brix.cli.transition-result@2");
    assert_eq!(ok.value()["coverage"], "complete");
    assert_eq!(
        ok.value()["covered_relations"],
        json!(["root::motifs", "root::uses"])
    );
    assert_eq!(ok.value()["mapped_edits"], 2, "u-old removed, u-new added");
    assert_eq!(
        ok.value()["artifact"]["format"],
        "brix.world.projection-receipt@1"
    );
    // Pins are carried in the run report, never conflated across worlds.
    assert_eq!(ok.body()["run"]["pins"].as_array().unwrap().len(), 4);

    // Empty gap sets do not make coverage complete: a registered-world scope
    // must resolve its inventory at both endpoints, and with no registered
    // extractors it cannot. Exit 1, named missing scope, never "complete".
    let reg = run_it(&proj_input(&pw, &map, |v| {
        v["target"]["required_scope"] = json!({"kind": "registered_world"});
    }));
    assert_eq!(reg.code, 1, "{}", reg.stdout);
    assert_eq!(reg.value()["coverage"], "partial");
    assert!(reg.value()["source_gaps"].as_array().unwrap().is_empty());
    assert!(reg.value()["destination_gaps"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        reg.value()["expected_inventory"]["before"]["complete"],
        false
    );
    assert!(reg.value()["expected_inventory"]["after"]["missing_scopes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "no_registered_extractors"));
    assert_eq!(reg.value()["program_evidence"], "authenticated_pin");

    // An EMPTY map is refused whichever side names it.
    let empty = ProjectionMap {
        relations: vec![],
        excluded_relations: BTreeSet::new(),
    };
    let swapped = run_it(&proj_input(&pw, &map, |v| {
        v["map"] = serde_json::from_slice(&encode_doc(&empty).unwrap()).unwrap();
    }));
    assert_eq!(swapped.code, 1, "{}", swapped.stdout);
    assert_eq!(swapped.json["format"], "brix.cli.transition-error@2");
    assert_eq!(swapped.body()["error"]["reason"], "projection_invalid");
    assert_eq!(
        swapped.body()["error"]["message"],
        "mapping_document_mismatch"
    );

    // A wrong before-pin (the AFTER pin) is refused.
    let wrong = run_it(&proj_input(&pw, &map, |v| {
        v["target"]["program_before"] = pin_json(pw.q.1);
    }));
    assert_eq!(wrong.code, 1, "{}", wrong.stdout);
    assert_eq!(wrong.body()["error"]["reason"], "projection_invalid");

    // A tampered receipt digest is refused.
    let tampered = run_it(&proj_input(&pw, &map, |v| {
        v["receipt"]["body"]["mapped_after"] = json!("0".repeat(64));
    }));
    assert_eq!(tampered.code, 1, "{}", tampered.stdout);
    assert_eq!(tampered.body()["error"]["message"], "mapped_after_mismatch");

    // Strict wire: an unknown field in the request or the receipt is refused.
    let extra = run_it(&proj_input(&pw, &map, |v| {
        v["receipt"]["body"]["smuggled"] = json!(1);
    }));
    assert_eq!(extra.code, 1, "{}", extra.stdout);
    let extra_top = run_it(&proj_input(&pw, &map, |v| {
        v["extra"] = json!(true);
    }));
    assert_eq!(extra_top.code, 1, "{}", extra_top.stdout);

    // A pin that is not on the program world's journal is refused.
    let forged = run_it(&proj_input(&pw, &map, |v| {
        v["target"]["program_after"]["revision_digest"] = json!("1".repeat(64));
    }));
    assert_eq!(forged.code, 1, "{}", forged.stdout);

    // A verified but PARTIAL projection (a field the map neither maps nor
    // drops) exits 1 with its gaps listed: a declared drop is not a gap, an
    // undeclared one is.
    let mut partial = proj_map();
    partial.relations[0].dropped_fields.clear();
    let p = run_it(&proj_input(&pw, &partial, |_| {}));
    assert_eq!(p.code, 1, "{}", p.stdout);
    assert_eq!(p.json["format"], "brix.cli.transition-result@2");
    assert_eq!(p.value()["coverage"], "partial");
    assert_eq!(
        p.value()["source_gaps"],
        json!(["unmapped_field:motif.status"])
    );
    assert_eq!(p.value()["destination_gaps"], json!(["root::motifs"]));

    // Read-only: neither world changed.
    assert_eq!(tree(&pw.managed), before_managed);
    assert_eq!(tree(&pw.program), before_program);
}

#[test]
fn verify_projection_without_a_world_is_a_usage_error() {
    let out = Command::new(bin())
        .args(["world", "transition", "verify-projection"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn review2_cli_inventory_and_provenance() {
    let pw = proj_world();
    let map = proj_map();
    let call = |input: &Value| run(&pw.dir.0, &pw.managed, "verify-projection", input, &[]);
    let key = json!({"kind":"data_claim","name":"read","entity":"draft","params":"0".repeat(64)});
    let r = call(&proj_input(&pw, &map, |v| {
        v["target"]["required_scope"] = json!({"kind":"explicit","keys":[key]})
    }));
    assert_eq!(r.code, 1, "{}", r.stdout);
    for endpoint in ["before", "after"] {
        assert_eq!(r.value()["expected_inventory"][endpoint]["complete"], false);
    }
    let mut wrong = proj_input(&pw, &map, |_| {});
    wrong["program_world"] = json!(pw.managed);
    let r = call(&wrong);
    assert_ne!(r.code, 0, "{}", r.stdout);
    assert_ne!(r.value()["program_evidence"], "authenticated_pin");
}
