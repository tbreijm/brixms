//! Lane P: the public pinned-row reader (G3) and the F8 projection (G5).
//!
//! A managed (policy @2) source world and an ordinary program world are
//! driven through a declared `ProjectionMap`; `verify_projection` recomputes
//! everything from the rows the readers return.
use brix_canon::Digest;
use brix_kb::world::categorical::PinnedStore;
use brix_kb::world::impact::delta::Edge;
use brix_kb::world::impact::transport::InventoryScope;
use brix_kb::world::projection::{
    build_projection_receipt, read_managed_rows, read_program_rows, verify_projection,
    FootprintImpact, MemoryProgram, ProgramEvidence, ProgramReader, ProjectionMap,
    ProjectionReceipt, ProjectionTarget, Provenance, RelationMap, VerifiedProjection, WorldProgram,
};
use brix_kb::world::transition_contract::Extent;
use brix_kb::world::transition_contract::{
    decode_doc_canonical, doc_ref, encode_doc, DepError, Meter, MeterLimits, Pin, Run, WireLimits,
};
use brix_kb::world::transition_preview::proof_publication::v2::{
    self, Grant, ProofPolicyV2, Purpose, RelationActions,
};
use brix_kb::world::transition_preview::{AttrType, Relation, RowId, Rows, Rule, Schema};
use brix_kb::world::{TupleRecord, WorldBatch, WorldBatchOp, WorldKey, WorldSession};
use brix_kernel::Budget;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn meter() -> Meter {
    Meter::new(MeterLimits {
        work: 50_000_000,
        bytes: 1 << 28,
        rows: 1 << 22,
        depth: 256,
        ..MeterLimits::default()
    })
}
fn fin<T>(r: Run<T>) -> T {
    match r {
        Run::Finished(v) => v,
        Run::Unfinished(s) => panic!("unfinished: {s:?}"),
    }
}
fn id(r: &str, k: &str) -> RowId {
    RowId {
        relation: r.into(),
        key: k.into(),
    }
}
fn f(kv: &[(&str, &str)]) -> BTreeMap<String, String> {
    kv.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()
}

struct Dir(PathBuf);
impl Dir {
    fn new(label: &str) -> Dir {
        let p = std::env::temp_dir().join(format!("brix-pf8-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Dir(p)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn rel(arrows: &[(&str, &str)], attrs: &[(&str, AttrType)]) -> Relation {
    Relation {
        key_field: "id".into(),
        attributes: attrs.iter().map(|(k, t)| ((*k).into(), *t)).collect(),
        arrows: arrows
            .iter()
            .map(|(a, b)| ((*a).into(), (*b).into()))
            .collect(),
    }
}
fn schema() -> Schema {
    Schema {
        relations: BTreeMap::from([
            ("motif".into(), rel(&[], &[("status", AttrType::Str)])),
            ("song".into(), rel(&[], &[])),
            (
                "use".into(),
                rel(&[("motif", "motif"), ("song", "song")], &[]),
            ),
            (
                "cons".into(),
                rel(&[("from", "motif"), ("into", "motif")], &[]),
            ),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    }
}
fn budget() -> Budget {
    Budget::new(5_000_000, 64)
}
fn add(rows: &[(RowId, BTreeMap<String, String>)]) -> Rule {
    Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: rows.iter().cloned().collect(),
    }
}
fn publish(root: &Path, base: Pin, rules: Vec<Rule>, key: &str) -> Pin {
    let req = v2::preview_unit(root, base, rules, key, Purpose::Direct, budget()).unwrap();
    v2::apply_unit(root, &req, budget()).unwrap().child
}

const PROGRAM: &str = r#"
rel input motifs: { id: Str } key id
rel input songs: { id: Str } key id
rel input uses: { id: Str, motif: Str, song: Str } key id
rel input notes: { id: Str, about: Str } key id
"#;

/// The declared map: `status` and the directive relation have no program form.
fn map() -> ProjectionMap {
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
                source: "song".into(),
                dest: "root::songs".into(),
                key_field: "id".into(),
                fields: BTreeMap::new(),
                dropped_fields: BTreeSet::new(),
            },
            RelationMap {
                source: "use".into(),
                dest: "root::uses".into(),
                key_field: "id".into(),
                fields: BTreeMap::from([
                    ("motif".into(), "motif".into()),
                    ("song".into(), "song".into()),
                ]),
                dropped_fields: BTreeSet::new(),
            },
        ],
        excluded_relations: BTreeSet::from(["cons".into()]),
    }
}

fn ops_of(edits: &[brix_kb::world::impact::delta::Edit]) -> Vec<WorldBatchOp> {
    edits
        .iter()
        .map(|e| match &e.new {
            Some(fields) => {
                let mut rec = TupleRecord::new();
                for (k, v) in fields {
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
}

fn pin_of(w: &WorldSession) -> Pin {
    Pin {
        manifest_digest: w.manifest().digest(),
        revision_seq: w.current_revision(),
        revision_digest: w.current_revision_digest().unwrap(),
    }
}

struct Fx {
    _dir: Dir,
    root: PathBuf,
    prog_root: PathBuf,
    /// managed pins: seed, after the migration, after an unrelated change
    p_seed: Pin,
    p_mig: Pin,
    p_head: Pin,
    /// program pins: seed, after the mapped delta, after a program-only edit
    q_seed: Pin,
    q_mig: Pin,
    q_head: Pin,
}

fn fixture(label: &str) -> Fx {
    let dir = Dir::new(label);
    let root = dir.0.join("managed");
    let all = RelationActions {
        add: Grant::Permit,
        remove: Grant::Permit,
        update: Grant::Permit,
    };
    let policy = ProofPolicyV2::new(
        schema(),
        ["motif", "song", "use", "cons"]
            .into_iter()
            .map(|r| (r.to_string(), all.clone()))
            .collect(),
        BTreeMap::new(),
        vec![],
    );
    let p0 = v2::init(&root, "managed", &policy).unwrap();
    let seed = vec![
        (id("motif", "draft"), f(&[("status", "draft")])),
        (id("motif", "canon"), f(&[("status", "canonical")])),
        (
            id("cons", "cons-1"),
            f(&[("from", "draft"), ("into", "canon")]),
        ),
        (id("song", "song-a"), f(&[])),
        (id("song", "song-b"), f(&[])),
        (
            id("use", "use-a-old"),
            f(&[("motif", "draft"), ("song", "song-a")]),
        ),
        (
            id("use", "use-b-old"),
            f(&[("motif", "draft"), ("song", "song-b")]),
        ),
    ];
    let p_seed = publish(&root, p0, vec![add(&seed)], "seed");
    // The migration: rewire song-b's use, delete the old one (a mapped deletion).
    let ctx = |motif: &str, status: &str| -> Rows {
        Rows::from([
            (id("motif", motif), f(&[("status", status)])),
            (id("song", "song-b"), f(&[])),
        ])
    };
    let new_use = (
        id("use", "use-b-new"),
        f(&[("motif", "canon"), ("song", "song-b")]),
    );
    let old_use = (
        id("use", "use-b-old"),
        f(&[("motif", "draft"), ("song", "song-b")]),
    );
    let c1 = ctx("canon", "canonical");
    let mut r1 = c1.clone();
    r1.insert(new_use.0.clone(), new_use.1.clone());
    let c2 = ctx("draft", "draft");
    let mut l2 = c2.clone();
    l2.insert(old_use.0.clone(), old_use.1.clone());
    let p_mig = publish(
        &root,
        p_seed,
        vec![
            Rule {
                left: c1.clone(),
                interface: c1,
                right: r1,
            },
            Rule {
                left: l2,
                interface: c2.clone(),
                right: c2,
            },
        ],
        "migrate",
    );
    // HEAD moves on: the exact-pin readers must not follow it.
    let p_head = publish(
        &root,
        p_mig,
        vec![add(&[(id("song", "song-c"), f(&[]))])],
        "later",
    );

    let prog_root = dir.0.join("program");
    let sources = BTreeMap::from([("root".to_string(), PROGRAM.to_string())]);
    let mut world = WorldSession::from_program_with_sources(&prog_root, "root", &sources).unwrap();
    let m = map();
    let rows_at = |p: Pin| fin(read_managed_rows(&root, p, &mut meter()).unwrap()).into_rows();
    let mapped_seed = m.apply(&rows_at(p_seed)).rows;
    let seed_edits = brix_kb::world::impact::delta::diff_edits(&Rows::new(), &mapped_seed);
    let mut ops = ops_of(&seed_edits);
    ops.extend(ops_of(&[brix_kb::world::impact::delta::Edit {
        id: id("root::notes", "n1"),
        old: None,
        new: Some(f(&[("id", "n1"), ("about", "use-a-old")])),
    }]));
    world.apply_batch(WorldBatch::new(0, "seed", ops)).unwrap();
    let q_seed = pin_of(&world);
    let edits = m.mapped_edits(&rows_at(p_seed), &rows_at(p_mig));
    world
        .apply_batch(WorldBatch::new(q_seed.revision_seq, "mig", ops_of(&edits)))
        .unwrap();
    let q_mig = pin_of(&world);
    world
        .apply_batch(WorldBatch::new(
            q_mig.revision_seq,
            "note",
            ops_of(&[brix_kb::world::impact::delta::Edit {
                id: id("root::notes", "n1"),
                old: Some(f(&[("id", "n1"), ("about", "use-a-old")])),
                new: Some(f(&[("id", "n1"), ("about", "elsewhere")])),
            }]),
        ))
        .unwrap();
    let q_head = pin_of(&world);
    Fx {
        _dir: dir,
        root,
        prog_root,
        p_seed,
        p_mig,
        p_head,
        q_seed,
        q_mig,
        q_head,
    }
}

fn target(fx: &Fx, m: &ProjectionMap) -> ProjectionTarget {
    ProjectionTarget {
        source: Edge {
            parent: fx.p_seed,
            child: fx.p_mig,
        },
        program_before: fx.q_seed,
        program_after: fx.q_mig,
        mapping: doc_ref(m).unwrap(),
        required_scope: InventoryScope::RegisteredWorld,
    }
}

fn build(fx: &Fx, m: &ProjectionMap) -> ProjectionReceipt {
    let (store, _) = PinnedStore::open_proof_world(&fx.root).unwrap();
    fin(build_projection_receipt(
        &store,
        &WorldProgram {
            root: fx.prog_root.clone(),
        },
        m,
        Edge {
            parent: fx.p_seed,
            child: fx.p_mig,
        },
        fx.q_seed,
        fx.q_mig,
        &mut meter(),
    )
    .unwrap())
}

fn verify(
    fx: &Fx,
    t: &ProjectionTarget,
    r: &ProjectionReceipt,
    m: &ProjectionMap,
) -> Result<VerifiedProjection, DepError> {
    let (store, _) = PinnedStore::open_proof_world(&fx.root).unwrap();
    verify_projection(
        &store,
        &WorldProgram {
            root: fx.prog_root.clone(),
        },
        t,
        r,
        m,
        &mut meter(),
    )
    .map(fin)
}

fn reason(e: DepError) -> String {
    match e {
        DepError::Invalid { reason } => reason,
        other => format!("{other:?}"),
    }
}

// ---------------------------------------------------------------------------
// G3: the public reader
// ---------------------------------------------------------------------------

#[test]
fn managed_reader_reads_the_exact_pin_after_head_advanced() {
    let fx = fixture("reader");
    let head = fin(read_managed_rows(&fx.root, fx.p_head, &mut meter()).unwrap());
    let mig = fin(read_managed_rows(&fx.root, fx.p_mig, &mut meter()).unwrap());
    let seed = fin(read_managed_rows(&fx.root, fx.p_seed, &mut meter()).unwrap());
    // HEAD has song-c; the historical pins do not.
    assert!(head.rows().contains_key(&id("song", "song-c")));
    assert!(!mig.rows().contains_key(&id("song", "song-c")));
    // Exact content at each pin, not at HEAD.
    assert!(seed.rows().contains_key(&id("use", "use-b-old")));
    assert!(!seed.rows().contains_key(&id("use", "use-b-new")));
    assert!(!mig.rows().contains_key(&id("use", "use-b-old")));
    assert!(mig.rows().contains_key(&id("use", "use-b-new")));
    assert_eq!(mig.pin(), fx.p_mig);
    assert_ne!(seed.digest(), mig.digest());
    assert_ne!(mig.digest(), head.digest());
}

#[test]
fn readers_refuse_unknown_forged_and_foreign_pins() {
    let fx = fixture("forged");
    let mut bad_seq = fx.p_mig;
    bad_seq.revision_seq = 99;
    let mut forged = fx.p_mig;
    forged.revision_digest = Digest::from_bytes([9; 32]);
    let mut foreign = fx.p_mig;
    foreign.manifest_digest = Digest::from_bytes([7; 32]);
    // A real revision number carrying a neighbour's digest is a forgery too.
    let mut swapped = fx.p_mig;
    swapped.revision_digest = fx.p_seed.revision_digest;
    for pin in [bad_seq, forged, foreign, swapped] {
        assert!(
            read_managed_rows(&fx.root, pin, &mut meter()).is_err(),
            "managed reader accepted {pin:?}"
        );
    }
    let mut pbad = fx.q_mig;
    pbad.revision_seq = 99;
    let mut pforged = fx.q_mig;
    pforged.revision_digest = Digest::from_bytes([9; 32]);
    let mut pswapped = fx.q_mig;
    pswapped.revision_digest = fx.q_seed.revision_digest;
    for pin in [pbad, pforged, pswapped] {
        assert!(
            read_program_rows(&fx.prog_root, pin, &mut meter()).is_err(),
            "program reader accepted {pin:?}"
        );
    }
    // A managed world is not a program world, whichever reader is asked.
    assert!(matches!(
        read_program_rows(&fx.root, fx.p_mig, &mut meter()),
        Err(DepError::Incompatible { .. })
    ));
    assert!(read_managed_rows(&fx.prog_root, fx.q_mig, &mut meter()).is_err());
}

#[test]
fn program_reader_reads_the_exact_pin_not_head() {
    let fx = fixture("progreader");
    let seed = fin(read_program_rows(&fx.prog_root, fx.q_seed, &mut meter()).unwrap());
    let mig = fin(read_program_rows(&fx.prog_root, fx.q_mig, &mut meter()).unwrap());
    let head = fin(read_program_rows(&fx.prog_root, fx.q_head, &mut meter()).unwrap());
    let note = id("root::notes", "n1");
    assert_eq!(mig.rows()[&note]["about"], "use-a-old");
    assert_eq!(head.rows()[&note]["about"], "elsewhere");
    assert!(seed.rows().contains_key(&id("root::uses", "use-b-old")));
    assert!(!mig.rows().contains_key(&id("root::uses", "use-b-old")));
    assert_eq!(
        mig.rows()[&id("root::uses", "use-b-new")],
        f(&[("id", "use-b-new"), ("motif", "canon"), ("song", "song-b")])
    );
    // A tight meter interrupts instead of returning a prefix.
    let mut tight = Meter::new(MeterLimits {
        work: 2,
        ..MeterLimits::default()
    });
    assert!(matches!(
        read_program_rows(&fx.prog_root, fx.q_mig, &mut tight).unwrap(),
        Run::Unfinished(_)
    ));
}

// ---------------------------------------------------------------------------
// G5: the projection
// ---------------------------------------------------------------------------

#[test]
fn a_mapped_deletion_verifies_and_the_receipt_round_trips() {
    let fx = fixture("verify");
    let m = map();
    let t = target(&fx, &m);
    let r = build(&fx, &m);
    let vp = verify(&fx, &t, &r, &m).expect("the genuine receipt verifies");
    // The deletion of use-b-old and the new use are in the verified delta.
    let ids: Vec<_> = vp.mapped_delta().iter().map(|e| e.id.clone()).collect();
    assert!(ids.contains(&id("root::uses", "use-b-old")));
    assert!(ids.contains(&id("root::uses", "use-b-new")));
    let gone = vp
        .mapped_delta()
        .iter()
        .find(|e| e.id == id("root::uses", "use-b-old"))
        .unwrap();
    assert!(gone.old.is_some() && gone.new.is_none());
    // The directive relation is a DECLARED exclusion, not a gap.
    assert!(vp.excluded_relations().contains("cons"));
    assert!(vp.source_gaps().is_empty() && vp.destination_gaps().is_empty());
    assert_eq!(vp.receipt(), &doc_ref(&r).unwrap());
    // Wire: strict, canonical, round-tripping; unknown fields refused.
    let bytes = encode_doc(&r).unwrap();
    let back: ProjectionReceipt = decode_doc_canonical(&bytes, &WireLimits::V1).unwrap();
    assert_eq!(back, r);
    let mut value = serde_json::to_value(&r).unwrap();
    value["smuggled"] = serde_json::json!(1);
    assert!(serde_json::from_value::<ProjectionReceipt>(value).is_err());
    let mbytes = encode_doc(&m).unwrap();
    let mback: ProjectionMap = decode_doc_canonical(&mbytes, &WireLimits::V1).unwrap();
    assert_eq!(mback, m);
}

#[test]
fn empty_map_and_wrong_before_pin_are_rejected() {
    let fx = fixture("subst");
    let m = map();
    let t = target(&fx, &m);
    let r = build(&fx, &m);
    // (1) an empty map substituted for the real one: refused when the
    // consumer expects the real map ...
    let empty = ProjectionMap {
        relations: vec![],
        excluded_relations: BTreeSet::new(),
    };
    assert_eq!(
        reason(verify(&fx, &t, &r, &empty).unwrap_err()),
        "mapping_document_mismatch"
    );
    // ... and refused even when receipt AND expectation both name it.
    let mut te = target(&fx, &empty);
    te.mapping = doc_ref(&empty).unwrap();
    let mut re = r.clone();
    re.mapping = te.mapping.clone();
    assert_eq!(
        reason(verify(&fx, &te, &re, &empty).unwrap_err()),
        "empty_map"
    );
    // (2) a wrong before-pin: the receipt names the AFTER pin (the deleted
    // row is already gone there) -> rejected against the expectation ...
    let mut rw = r.clone();
    rw.program_before = fx.q_mig;
    assert_eq!(
        reason(verify(&fx, &t, &rw, &m).unwrap_err()),
        "program_before_pin_mismatch"
    );
    // ... and rejected on content when the consumer is talked into the same
    // wrong pin: the world no longer holds the mapped source's before state.
    let mut tw = t.clone();
    tw.program_before = fx.q_head;
    let mut rw2 = r.clone();
    rw2.program_before = fx.q_head;
    let e = reason(verify(&fx, &tw, &rw2, &m).unwrap_err());
    assert!(e.contains("program_before") || e.contains("forward"), "{e}");
    // A before-pin from the right world but the wrong moment: head content
    // differs from the mapped source, so even a recomputed receipt fails.
    let mut tw2 = t.clone();
    tw2.program_before = fx.q_mig;
    tw2.program_after = fx.q_head;
    let (store, _) = PinnedStore::open_proof_world(&fx.root).unwrap();
    let rr = fin(build_projection_receipt(
        &store,
        &WorldProgram {
            root: fx.prog_root.clone(),
        },
        &m,
        tw2.source,
        tw2.program_before,
        tw2.program_after,
        &mut meter(),
    )
    .unwrap());
    assert_eq!(
        reason(verify(&fx, &tw2, &rr, &m).unwrap_err()),
        "program_before_differs_from_mapped_source"
    );
    // The genuine receipt still verifies (no state was consumed).
    assert!(verify(&fx, &t, &r, &m).is_ok());
}

#[test]
fn every_bound_digest_and_pin_is_checked() {
    let fx = fixture("tamper");
    let m = map();
    let t = target(&fx, &m);
    let r = build(&fx, &m);
    let flip = |d: Digest| {
        let mut b = *d.as_bytes();
        b[0] ^= 1;
        Digest::from_bytes(b)
    };
    type Edit = Box<dyn Fn(&mut ProjectionReceipt)>;
    let edits: Vec<(&str, Edit)> = vec![
        (
            "source_delta",
            Box::new(move |r| r.source_delta = flip(r.source_delta)),
        ),
        (
            "projected_delta",
            Box::new(move |r| r.projected_delta = flip(r.projected_delta)),
        ),
        (
            "source_before_rows",
            Box::new(move |r| r.source_before_rows = flip(r.source_before_rows)),
        ),
        (
            "source_after_rows",
            Box::new(move |r| r.source_after_rows = flip(r.source_after_rows)),
        ),
        (
            "mapped_before",
            Box::new(move |r| r.mapped_before = flip(r.mapped_before)),
        ),
        (
            "mapped_after",
            Box::new(move |r| r.mapped_after = flip(r.mapped_after)),
        ),
        (
            "program_before_rows",
            Box::new(move |r| r.program_before_rows = flip(r.program_before_rows)),
        ),
        (
            "program_after_rows",
            Box::new(move |r| r.program_after_rows = flip(r.program_after_rows)),
        ),
        (
            "source_edge",
            Box::new(|r| r.source.child = r.source.parent),
        ),
        (
            "program_after",
            Box::new(|r| r.program_after = r.program_before),
        ),
    ];
    for (name, edit) in edits {
        let mut bad = r.clone();
        edit(&mut bad);
        let e = verify(&fx, &t, &bad, &m).unwrap_err();
        assert!(
            matches!(e, DepError::Invalid { .. }),
            "{name}: tampering was not rejected: {e:?}"
        );
    }
}

#[test]
fn a_program_row_that_differs_from_the_mapped_source_is_rejected() {
    // The program world holds a use for song-b under a DIFFERENT motif than
    // the source maps: equality on the declared coordinates fails.
    let fx = fixture("diverge");
    let m = map();
    let mut world = WorldSession::open(&fx.prog_root).unwrap();
    let head = pin_of(&world);
    world
        .apply_batch(WorldBatch::new(
            head.revision_seq,
            "diverge",
            ops_of(&[brix_kb::world::impact::delta::Edit {
                id: id("root::uses", "use-b-new"),
                old: None,
                new: Some(f(&[
                    ("id", "use-b-new"),
                    ("motif", "draft"),
                    ("song", "song-b"),
                ])),
            }]),
        ))
        .unwrap();
    let q_bad = pin_of(&world);
    let mut t = target(&fx, &m);
    t.program_after = q_bad;
    let (store, _) = PinnedStore::open_proof_world(&fx.root).unwrap();
    let r = fin(build_projection_receipt(
        &store,
        &WorldProgram {
            root: fx.prog_root.clone(),
        },
        &m,
        t.source,
        t.program_before,
        t.program_after,
        &mut meter(),
    )
    .unwrap());
    assert_eq!(
        reason(verify(&fx, &t, &r, &m).unwrap_err()),
        "program_after_differs_from_mapped_source"
    );
}

#[test]
fn a_claim_outside_an_explicitly_partial_map_is_unknown() {
    let fx = fixture("partial");
    // Partial by declaration: only motifs and songs are mapped; `use` and the
    // directive are explicitly excluded.
    let mut m = map();
    m.relations.retain(|r| r.source != "use");
    m.excluded_relations.insert("use".into());
    let t = target(&fx, &m);
    let r = build(&fx, &m);
    let vp = verify(&fx, &t, &r, &m).expect("a partial map still verifies what it covers");
    assert!(vp.excluded_relations().contains("use"));
    let one = |rel: &str| BTreeSet::from([rel.to_string()]);
    // Inside the map and untouched by the delta: Stable.
    assert_eq!(vp.footprint(&one("root::motifs")), FootprintImpact::Stable);
    // Outside the map: Unknown, never Stable (V-2) -- even though the
    // program world really did change there.
    match vp.footprint(&one("root::uses")) {
        FootprintImpact::Unknown { reasons } => {
            assert!(reasons.contains("outside_projection:root::uses"))
        }
        other => panic!("{other:?}"),
    }
    // A footprint straddling both is Unknown, and the empty footprint is too.
    assert!(matches!(
        vp.footprint(&BTreeSet::from([
            "root::motifs".into(),
            "root::uses".into()
        ])),
        FootprintImpact::Unknown { .. }
    ));
    assert!(matches!(
        vp.footprint(&BTreeSet::new()),
        FootprintImpact::Unknown { .. }
    ));
    // With the full map the same `use` footprint is covered: MayChange.
    let full = map();
    let vf = verify(&fx, &target(&fx, &full), &build(&fx, &full), &full).unwrap();
    assert!(matches!(
        vf.footprint(&one("root::uses")),
        FootprintImpact::MayChange { .. }
    ));
}

#[test]
fn program_changes_the_source_does_not_explain_become_named_gaps() {
    let fx = fixture("gaps");
    let m = map();
    // Between q_mig and q_head only the program-only `notes` relation changed.
    let mut t = target(&fx, &m);
    t.source = Edge {
        parent: fx.p_seed,
        child: fx.p_seed,
    };
    // (source edge must move forward)
    let (store, _) = PinnedStore::open_proof_world(&fx.root).unwrap();
    let e = verify_projection(
        &store,
        &WorldProgram {
            root: fx.prog_root.clone(),
        },
        &t,
        &build(&fx, &m),
        &m,
        &mut meter(),
    )
    .unwrap_err();
    assert!(matches!(e, DepError::Invalid { .. }));
    // A forward source edge p_mig -> p_head (song-c added) against the
    // program pair q_mig -> q_head (only a note changed): song-c has no
    // program counterpart yet, so the verification must fail closed...
    let t2 = ProjectionTarget {
        source: Edge {
            parent: fx.p_mig,
            child: fx.p_head,
        },
        program_before: fx.q_mig,
        program_after: fx.q_head,
        mapping: doc_ref(&m).unwrap(),
        required_scope: InventoryScope::RegisteredWorld,
    };
    let r2 = fin(build_projection_receipt(
        &store,
        &WorldProgram {
            root: fx.prog_root.clone(),
        },
        &m,
        t2.source,
        t2.program_before,
        t2.program_after,
        &mut meter(),
    )
    .unwrap());
    assert_eq!(
        reason(verify(&fx, &t2, &r2, &m).unwrap_err()),
        "program_after_differs_from_mapped_source"
    );
    // ... while an in-memory program that applied song-c AND changed a
    // program-only relation verifies, with the extra change named as a gap.
    let (src, _) = PinnedStore::open_proof_world(&fx.root).unwrap();
    let pre = fin(read_program_rows(&fx.prog_root, fx.q_mig, &mut meter()).unwrap()).into_rows();
    let mut post = pre.clone();
    post.insert(id("root::songs", "song-c"), f(&[("id", "song-c")]));
    post.insert(id("root::notes", "n9"), f(&[("id", "n9"), ("about", "x")]));
    let (b, a) = (fx.q_mig, fx.q_head);
    let mem = MemoryProgram(vec![(b, pre), (a, post)]);
    let r3 = fin(build_projection_receipt(&src, &mem, &m, t2.source, b, a, &mut meter()).unwrap());
    let vp = fin(verify_projection(&src, &mem, &t2, &r3, &m, &mut meter()).unwrap());
    assert!(vp.destination_gaps().contains("root::notes"));
    assert!(matches!(
        vp.footprint(&BTreeSet::from(["root::notes".into()])),
        FootprintImpact::Unknown { .. }
    ));
    let _ = (&mem as &dyn ProgramReader, vp);
}

#[test]
fn an_unmapped_field_is_a_named_gap_on_its_relation() {
    let fx = fixture("field");
    // `motif` map forgets to declare `status` as dropped.
    let mut m = map();
    m.relations[0].dropped_fields.clear();
    let vp = verify(&fx, &target(&fx, &m), &build(&fx, &m), &m).unwrap();
    assert!(vp.source_gaps().contains("unmapped_field:motif.status"));
    assert!(vp.destination_gaps().contains("root::motifs"));
    assert!(matches!(
        vp.footprint(&BTreeSet::from(["root::motifs".into()])),
        FootprintImpact::Unknown { .. }
    ));
}

#[test]
fn review_changed_unmapped_field_real_pins() {
    let mut fx = fixture("omitted-field");
    let newroot = fx._dir.0.join("program-extra");
    let program = PROGRAM.replace("songs: { id: Str }", "songs: { id: Str, caption: Str }");
    let sources = BTreeMap::from([("root".into(), program)]);
    let mut world = WorldSession::from_program_with_sources(&newroot, "root", &sources).unwrap();
    let m = map();
    let mut before = m
        .apply(fin(read_managed_rows(&fx.root, fx.p_seed, &mut meter()).unwrap()).rows())
        .rows;
    let mut after = m
        .apply(fin(read_managed_rows(&fx.root, fx.p_mig, &mut meter()).unwrap()).rows())
        .rows;
    for song in ["song-a", "song-b"] {
        before
            .get_mut(&id("root::songs", song))
            .unwrap()
            .insert("caption".into(), "before".into());
        after
            .get_mut(&id("root::songs", song))
            .unwrap()
            .insert("caption".into(), "after".into());
    }
    use brix_kb::world::impact::delta::diff_edits;
    world
        .apply_batch(WorldBatch::new(
            0,
            "seed",
            ops_of(&diff_edits(&Rows::new(), &before)),
        ))
        .unwrap();
    fx.q_seed = pin_of(&world);
    world
        .apply_batch(WorldBatch::new(
            1,
            "mig",
            ops_of(&diff_edits(&before, &after)),
        ))
        .unwrap();
    fx.q_mig = pin_of(&world);
    drop(world);
    fx.prog_root = newroot;
    let vp = verify(&fx, &target(&fx, &m), &build(&fx, &m), &m).unwrap();
    let cap = |pin: Pin| {
        fin(read_program_rows(&fx.prog_root, pin, &mut meter()).unwrap()).rows()
            [&id("root::songs", "song-a")]["caption"]
            .clone()
    };
    let fp = vp.footprint(&BTreeSet::from(["root::songs".to_string()]));
    eprintln!(
        "real program caption {}->{} gaps={:?}/{:?} songs footprint={fp:?}",
        cap(fx.q_seed),
        cap(fx.q_mig),
        vp.source_gaps(),
        vp.destination_gaps()
    );
    let FootprintImpact::Unknown { reasons } = fp else {
        panic!("an unexplained field change must be Unknown, got {fp:?}");
    };
    assert!(reasons.contains("unexplained_destination_change:root::songs"));
    assert!(vp
        .destination_field_gaps()
        .contains("unmapped_destination_field:root::songs.caption"));
    assert!(vp.authenticated_pin_evidence());
}

/// Program rows of the default fixture at its two pins, plus `edit` applied to
/// both (a stable program-side addition), served as caller-attested rows.
fn memory_with(fx: &Fx, edit: impl Fn(&mut Rows)) -> MemoryProgram {
    let read = |p: Pin| fin(read_program_rows(&fx.prog_root, p, &mut meter()).unwrap()).into_rows();
    let (mut b, mut a) = (read(fx.q_seed), read(fx.q_mig));
    edit(&mut b);
    edit(&mut a);
    MemoryProgram(vec![(fx.q_seed, b), (fx.q_mig, a)])
}

fn verify_memory(fx: &Fx, mem: &MemoryProgram, m: &ProjectionMap) -> VerifiedProjection {
    let t = target(fx, m);
    let (src, _) = PinnedStore::open_proof_world(&fx.root).unwrap();
    let r = fin(build_projection_receipt(
        &src,
        mem,
        m,
        t.source,
        t.program_before,
        t.program_after,
        &mut meter(),
    )
    .unwrap());
    fin(verify_projection(&src, mem, &t, &r, m, &mut meter()).unwrap())
}

#[test]
fn positive_control_a_covering_map_stays_stable_or_changed() {
    let fx = fixture("positive");
    let m = map();
    let vp = verify(&fx, &target(&fx, &m), &build(&fx, &m), &m).unwrap();
    let one = |rel: &str| BTreeSet::from([rel.to_string()]);
    assert!(vp.authenticated_pin_evidence());
    assert!(vp.destination_field_gaps().is_empty() && vp.unaccounted_members().is_empty());
    assert_eq!(vp.footprint(&one("root::songs")), FootprintImpact::Stable);
    assert!(matches!(
        vp.footprint(&one("root::uses")),
        FootprintImpact::MayChange { .. }
    ));
}

#[test]
fn stable_extra_member_in_a_covered_relation_is_unknown_for_a_scan_only() {
    let fx = fixture("extra-member");
    let m = map();
    let mem = memory_with(&fx, |rows| {
        rows.insert(
            id("root::songs", "program-only"),
            f(&[("id", "program-only")]),
        );
    });
    let vp = verify_memory(&fx, &mem, &m);
    let one = |rel: &str| BTreeSet::from([rel.to_string()]);
    let FootprintImpact::Unknown { reasons } = vp.footprint(&one("root::songs")) else {
        panic!("a scan of a relation with an unaccounted member must be Unknown");
    };
    assert!(reasons.contains("unaccounted_member:root::songs"));
    assert!(vp
        .unaccounted_members()
        .contains(&id("root::songs", "program-only")));
    // Another covered relation with no extra member is unaffected.
    assert_eq!(vp.footprint(&one("root::motifs")), FootprintImpact::Stable);
}

#[test]
fn stable_extra_field_on_a_mapped_row_is_not_a_gap() {
    let fx = fixture("extra-field");
    let m = map();
    let mem = memory_with(&fx, |rows| {
        for (k, fields) in rows.iter_mut() {
            if k.relation == "root::songs" {
                fields.insert("caption".into(), "same".into());
            }
        }
    });
    let vp = verify_memory(&fx, &mem, &m);
    assert!(vp.destination_field_gaps().is_empty());
    assert_eq!(
        vp.footprint(&BTreeSet::from(["root::songs".to_string()])),
        FootprintImpact::Stable
    );
}

#[test]
fn program_provenance_is_checked_not_assumed() {
    let fx = fixture("provenance");
    let m = map();
    let real = verify(&fx, &target(&fx, &m), &build(&fx, &m), &m).unwrap();
    assert_eq!(real.program_evidence(), ProgramEvidence::AuthenticatedPin);
    let mem = memory_with(&fx, |_| {});
    assert!(matches!(mem.provenance(), Provenance::CallerAttested));
    let attested = verify_memory(&fx, &mem, &m);
    assert_eq!(attested.program_evidence(), ProgramEvidence::CallerAttested);
    assert!(!attested.authenticated_pin_evidence());
}

#[test]
fn row_lookup_of_an_unaccounted_member_is_unknown_and_a_mapped_row_is_stable() {
    // Kills: disabling the row-lookup check in `classify` (`if false && ...`).
    let fx = fixture("row-lookup");
    let m = map();
    let mem = memory_with(&fx, |rows| {
        rows.insert(
            id("root::songs", "program-only"),
            f(&[("id", "program-only")]),
        );
    });
    let vp = verify_memory(&fx, &mem, &m);
    let FootprintImpact::Unknown { reasons } =
        vp.classify_reads(&[id("root::songs", "program-only")], &[])
    else {
        panic!("a lookup of an unaccounted program-only row must be Unknown");
    };
    assert!(reasons.contains("unaccounted_member:root::songs"));
    // Control: a mapped row of the SAME relation, no scan, stays Stable.
    assert_eq!(
        vp.classify_reads(&[id("root::songs", "song-a")], &[]),
        FootprintImpact::Stable
    );
}

#[test]
fn incoming_selection_hits_only_the_unaccounted_members_it_selects() {
    // Kills: disabling the Incoming arrow/key match in `extent_has_unaccounted`
    // (always-true makes the control Unknown; always-false makes the hit Stable).
    let fx = fixture("incoming");
    let m = map();
    let mem = memory_with(&fx, |rows| {
        rows.insert(
            id("root::songs", "program-only"),
            f(&[("id", "program-only"), ("caption", "x")]),
        );
    });
    let vp = verify_memory(&fx, &mem, &m);
    let incoming = |key: &str| Extent::Incoming {
        relation: "root::songs".into(),
        arrow: "caption".into(),
        key: key.into(),
    };
    assert!(matches!(
        vp.classify_reads(&[], &[incoming("x")]),
        FootprintImpact::Unknown { .. }
    ));
    assert_eq!(
        vp.classify_reads(&[], &[incoming("y")]),
        FootprintImpact::Stable
    );
}

#[test]
fn review2_reader_cannot_relabel_attested_rows() {
    struct Supplied(MemoryProgram);
    impl ProgramReader for Supplied {
        fn rows_at(&self, pin: &Pin, m: &mut Meter) -> Result<Run<Rows>, DepError> {
            self.0.rows_at(pin, m)
        }
        fn provenance(&self) -> Provenance {
            WorldProgram {
                root: PathBuf::new(),
            }
            .provenance()
        }
    }
    let fx = fixture("attested");
    let map = map();
    // Serve rows under real program pins where the journal actually differs.
    let mut t = target(&fx, &map);
    t.program_before = fx.q_mig;
    t.program_after = fx.q_head;
    let (store, _) = PinnedStore::open_proof_world(&fx.root).unwrap();
    let mut mem = memory_with(&fx, |_| {});
    mem.0[0].0 = t.program_before;
    mem.0[1].0 = t.program_after;
    let reader = Supplied(mem);
    let receipt = fin(build_projection_receipt(
        &store,
        &reader,
        &map,
        t.source,
        t.program_before,
        t.program_after,
        &mut meter(),
    )
    .unwrap());
    assert!(verify(&fx, &t, &receipt, &map).is_err());
    if let Ok(Run::Finished(v)) =
        verify_projection(&store, &reader, &t, &receipt, &map, &mut meter())
    {
        assert!(
            !v.authenticated_pin_evidence(),
            "caller-chosen rows labeled {:?}",
            v.program_evidence()
        );
    }
}

#[test]
fn review2_stable_unmapped_selection_real_pins() {
    use brix_kb::world::impact::delta::diff_edits;
    let mut fx = fixture("uncovered-selector");
    let mut m = map();
    m.relations[0].dropped_fields.clear();
    m.relations[0]
        .fields
        .insert("status".into(), "state".into());
    let root = fx._dir.0.join("program-extra");
    let program = PROGRAM
        .replace("motifs: { id: Str }", "motifs: { id: Str, state: Str }")
        .replace("songs: { id: Str }", "songs: { id: Str, owner: Str }");
    let mut world = WorldSession::from_program_with_sources(
        &root,
        "root",
        &BTreeMap::from([("root".into(), program)]),
    )
    .unwrap();
    let actual = |pin| {
        let mut rows = m
            .apply(fin(read_managed_rows(&fx.root, pin, &mut meter()).unwrap()).rows())
            .rows;
        for key in ["song-a", "song-b"] {
            rows.get_mut(&id("root::songs", key))
                .unwrap()
                .insert("owner".into(), "draft".into());
        }
        rows
    };
    let (b, a) = (actual(fx.p_seed), actual(fx.p_mig));
    world
        .apply_batch(WorldBatch::new(
            0,
            "seed",
            ops_of(&diff_edits(&Rows::new(), &b)),
        ))
        .unwrap();
    fx.q_seed = pin_of(&world);
    world
        .apply_batch(WorldBatch::new(1, "mig", ops_of(&diff_edits(&b, &a))))
        .unwrap();
    fx.q_mig = pin_of(&world);
    drop(world);
    fx.prog_root = root;
    let v = verify(&fx, &target(&fx, &m), &build(&fx, &m), &m).unwrap();
    assert!(v.authenticated_pin_evidence());
    let select = |r: &str, field: &str| Extent::Incoming {
        relation: r.into(),
        arrow: field.into(),
        key: "draft".into(),
    };
    assert_eq!(
        v.classify_reads(&[], &[select("root::motifs", "state")]),
        FootprintImpact::Stable
    );
    let count = |rows: &Rows| {
        rows.values()
            .filter(|f| f.get("owner").is_some_and(|x| x == "draft"))
            .count()
    };
    for (p, q) in [(fx.p_seed, fx.q_seed), (fx.p_mig, fx.q_mig)] {
        assert_eq!(
            count(fin(read_program_rows(&fx.prog_root, q, &mut meter()).unwrap()).rows()),
            2
        );
        assert_eq!(
            count(
                &m.apply(fin(read_managed_rows(&fx.root, p, &mut meter()).unwrap()).rows())
                    .rows
            ),
            0
        );
    }
    let hit = v.classify_reads(&[], &[select("root::songs", "owner")]);
    assert!(
        matches!(hit, FootprintImpact::Unknown { .. }),
        "owner=draft selects 2 actual vs 0 mapped at both pins: {hit:?}"
    );
}
