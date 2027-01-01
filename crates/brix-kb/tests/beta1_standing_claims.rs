//! A standing claim's dependency record must hold exactly what the gate's own
//! evaluation read: every lookup and every extent, hit or miss.

use brix_canon::{CanonWriter, Digest, Domain};
use brix_kb::world::categorical::PinnedStore;
use brix_kb::world::impact::classify::{extract, Evaluated, Extractors};
use brix_kb::world::transition_contract::{Extent, Point, WorldIds};
use brix_kb::world::transition_preview::proof_gate::instantiate::{
    formula_digest, judge_traced, FormulaInput, GateRead, Tweak,
};
use brix_kb::world::transition_preview::proof_gate::prop::{
    Formula, ProofLimits, PropOp, PropScalar, PropTerm, Scope, VarRef,
};
use brix_kb::world::transition_preview::proof_gate::wire::{GateBinding, Site};
use brix_kb::world::transition_preview::proof_gate::ProofGateRole;
use brix_kb::world::transition_preview::proof_publication::v2::{
    self, GateOn, GateV2, Grant, ProofPolicyV2, RelationActions,
};
use brix_kb::world::transition_preview::proof_publication::{
    self, ProofActions, ProofWorldPolicy, RemovePolicy,
};
use brix_kb::world::transition_preview::{AttrType, Base, Relation, RowId, Rows, Schema};
use brix_kernel::Budget;
use std::collections::{BTreeMap, BTreeSet};

fn rel(arrows: &[(&str, &str)], attrs: &[&str]) -> Relation {
    Relation {
        key_field: "id".into(),
        attributes: attrs.iter().map(|a| ((*a).into(), AttrType::Str)).collect(),
        arrows: arrows
            .iter()
            .map(|(a, b)| ((*a).into(), (*b).into()))
            .collect(),
    }
}
fn schema() -> Schema {
    Schema {
        relations: BTreeMap::from([
            ("motif".into(), rel(&[], &["label"])),
            ("use".into(), rel(&[("motif", "motif")], &[])),
            ("grant".into(), rel(&[], &["for_row"])),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    }
}
fn limits() -> ProofLimits {
    ProofLimits {
        nodes: 4096,
        extent_rows: 256,
        bytes: 65536,
        steps: 100_000,
        depth: 64,
    }
}
fn row(r: &str, k: &str) -> RowId {
    RowId {
        relation: r.into(),
        key: k.into(),
    }
}
fn lit(value: &str) -> PropTerm {
    PropTerm::Lit {
        value: PropScalar::Str {
            value: value.into(),
        },
    }
}
fn field(var: &str, arrows: &[&str], field: &str) -> PropTerm {
    PropTerm::Field {
        var: VarRef::Bound { name: var.into() },
        arrows: arrows.iter().map(|a| (*a).into()).collect(),
        field: field.into(),
    }
}
fn eq(lhs: PropTerm, rhs: PropTerm) -> Formula {
    Formula::Cmp {
        op: PropOp::Eq,
        lhs,
        rhs,
    }
}
fn all(relation: &str) -> Scope {
    Scope::All {
        relation: relation.into(),
    }
}
fn forall(var: &str, scope: Scope, body: Formula) -> Formula {
    Formula::ForAll {
        var: var.into(),
        scope,
        body: Box::new(body),
    }
}
fn exists(var: &str, scope: Scope, body: Formula) -> Formula {
    Formula::Exists {
        var: var.into(),
        scope,
        body: Box::new(body),
    }
}
fn fixed(key: &str) -> Formula {
    eq(
        PropTerm::Fixed {
            row: row("motif", key),
            field: "label".into(),
        },
        lit("a"),
    )
}

fn formulas() -> BTreeMap<String, Formula> {
    let incoming = Scope::Incoming {
        relation: "use".into(),
        arrow: "motif".into(),
        target: VarRef::Bound { name: "m".into() },
    };
    BTreeMap::from([
        (
            "path".into(),
            forall(
                "u",
                all("use"),
                eq(field("u", &["motif"], "label"), lit("a")),
            ),
        ),
        (
            "nested-incoming".into(),
            forall(
                "m",
                all("motif"),
                exists("u", incoming, forall("g", all("grant"), Formula::True)),
            ),
        ),
        // Both branches of a disjunction are read even once one holds.
        (
            "or".into(),
            Formula::Or {
                a: Box::new(Formula::True),
                b: Box::new(exists("g", all("grant"), Formula::True)),
            },
        ),
        // Evaluation stops at the missing row: the extent is never reached.
        (
            "early-stop".into(),
            Formula::And {
                a: Box::new(fixed("absent")),
                b: Box::new(exists("g", all("grant"), Formula::True)),
            },
        ),
    ])
}

/// A policy of the older generation has no covered gate and says so.
#[test]
fn older_policy_generation_is_named_as_uncovered() {
    let policy = ProofWorldPolicy {
        schema: schema(),
        actions: ["motif", "use", "grant"]
            .into_iter()
            .map(|r| {
                let actions = ProofActions {
                    add: true,
                    remove: RemovePolicy::Permit,
                };
                (r.to_owned(), actions)
            })
            .collect(),
        gates: BTreeMap::new(),
    };
    let dir = std::env::temp_dir().join(format!("brix-standing-v1-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    proof_publication::init(&dir, "w", &policy).unwrap();
    let (store, _) = PinnedStore::open_proof_world(&dir).unwrap();
    let ex = Extractors::for_world(&store).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let named: Vec<String> = ex.all().flat_map(|e| e.uncovered()).collect();
    assert_eq!(named, ["uncovered_policy_v1_gates"]);
}

/// The gate's own footprint digest, rebuilt from the recorded reads alone.
fn footprint(trace: &[GateRead], schema: &Schema, rows: &Rows) -> Digest {
    let mut w = CanonWriter::new();
    w.write_tag("brix.world.gate-reads@1");
    for read in trace {
        match read {
            GateRead::Lookup { row, field } => {
                w.write_tag("lookup");
                w.write_str(&row.relation);
                w.write_str(&row.key);
                w.write_str(field);
                w.write_str(if *field == schema.relations[&row.relation].key_field {
                    &row.key
                } else {
                    &rows[row][field]
                });
            }
            GateRead::All { relation } => {
                w.write_tag("extent");
                w.write_tag("all");
                w.write_str(relation);
                let keys: Vec<&String> = rows
                    .keys()
                    .filter(|id| id.relation == *relation)
                    .map(|id| &id.key)
                    .collect();
                w.write_uint(keys.len() as u64);
                keys.iter().for_each(|k| w.write_str(k));
            }
            GateRead::Incoming {
                relation,
                arrow,
                key,
            } => {
                w.write_tag("extent");
                w.write_tag("incoming");
                w.write_str(relation);
                w.write_str(arrow);
                w.write_str(&schema.relations[relation].arrows[arrow]);
                w.write_str(key);
                let keys: Vec<&String> = rows
                    .iter()
                    .filter(|(id, f)| id.relation == *relation && f.get(arrow) == Some(key))
                    .map(|(id, _)| &id.key)
                    .collect();
                w.write_uint(keys.len() as u64);
                keys.iter().for_each(|k| w.write_str(k));
            }
        }
    }
    w.digest(Domain::Value)
}

#[test]
fn standing_claim_reads_equal_the_gate_footprint() {
    let permit = || RelationActions {
        add: Grant::Permit,
        remove: Grant::Permit,
        update: Grant::Permit,
    };
    let policy = ProofPolicyV2::new(
        schema(),
        ["motif", "use", "grant"]
            .into_iter()
            .map(|r| (r.to_owned(), permit()))
            .collect(),
        formulas()
            .into_iter()
            .map(|(name, f)| {
                let gate = GateV2::kernel(GateOn::EveryUnit, ProofGateRole::Integrity, f, limits());
                (name, gate)
            })
            .collect(),
        vec![],
    );
    let dir = std::env::temp_dir().join(format!("brix-standing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let base = v2::init(&dir, "w", &policy).unwrap();
    let (store, _) = PinnedStore::open_proof_world(&dir).unwrap();
    let ex = Extractors::for_world(&store).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let fields = |f: &[(&str, &str)]| -> BTreeMap<String, String> {
        f.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()
    };
    let rows = Rows::from([
        (row("motif", "m1"), fields(&[("label", "a")])),
        (row("motif", "m2"), fields(&[("label", "b")])),
        (row("use", "u1"), fields(&[("motif", "m1")])),
        (row("use", "u2"), fields(&[("motif", "m1")])),
    ]);
    let keys = ex.all().next().unwrap().enumerate(&rows).unwrap();
    assert_eq!(keys.len(), formulas().len());
    let schema = schema();
    let at = Point::Published(base);
    for (name, formula) in formulas() {
        let key = keys
            .iter()
            .find(|k| k.name == format!("gate/{name}"))
            .unwrap();
        let none = Digest::from_bytes([0; 32]);
        let binding = GateBinding {
            ids: WorldIds {
                schema: none,
                policy: none,
                program: none,
                profile: none,
            },
            parent: Base {
                manifest_digest: none,
                revision_seq: 0,
                revision_digest: none,
            },
            request: none,
            site: Site::Net,
            site_before: none,
            site_after: none,
            unit_result: none,
            action: None,
            subject: None,
            gate: name.clone(),
            role: ProofGateRole::Integrity,
            gate_program: formula_digest(&formula).unwrap(),
        };
        let mut trace = Vec::new();
        let judged = judge_traced(
            &FormulaInput {
                schema: &schema,
                binding: &binding,
                formula: &formula,
                limits: limits(),
                rows: &rows,
            },
            &mut Budget::new(5_000_000, 64),
            &Tweak::default(),
            &mut trace,
        );
        let (out, deps) = extract(&ex, key, &rows, &at).unwrap();
        match &judged {
            Ok(j) => {
                assert_eq!(
                    footprint(&trace, &schema, &rows),
                    j.reads.footprint,
                    "{name}"
                );
                assert_eq!(matches!(out, Evaluated::Value(_)), j.holds(), "{name}");
                assert!(deps.complete, "{name}: {:?}", deps.gaps);
            }
            Err(_) => {
                assert_eq!(name, "early-stop");
                assert!(matches!(out, Evaluated::Failed(_)), "{out:?}");
                assert!(!deps.complete);
            }
        }
        let looked: BTreeSet<(String, String)> = trace
            .iter()
            .filter_map(|r| match r {
                GateRead::Lookup { row, .. } => Some((row.relation.clone(), row.key.clone())),
                _ => None,
            })
            .collect();
        let recorded: BTreeSet<(String, String)> = deps
            .rows
            .iter()
            .map(|r| (r.row.relation.clone(), r.row.key.clone()))
            .collect();
        assert_eq!(recorded, looked, "{name}");
        let scanned: BTreeSet<Extent> = trace
            .iter()
            .filter_map(|r| match r {
                GateRead::Lookup { .. } => None,
                GateRead::All { relation } => Some(Extent::All {
                    relation: relation.clone(),
                }),
                GateRead::Incoming {
                    relation,
                    arrow,
                    key,
                } => Some(Extent::Incoming {
                    relation: relation.clone(),
                    arrow: arrow.clone(),
                    key: key.clone(),
                }),
            })
            .collect();
        let recorded: BTreeSet<Extent> = deps.scans.iter().map(|s| s.extent.clone()).collect();
        assert_eq!(recorded, scanned, "{name}");
        // Each formula exercises what its name says.
        match name.as_str() {
            "path" => assert_eq!((looked.len(), scanned.len()), (3, 1)),
            "nested-incoming" => assert_eq!(scanned.len(), 4, "{scanned:?}"),
            "or" => assert_eq!(scanned.len(), 1),
            "early-stop" => assert_eq!((looked.len(), scanned.len()), (1, 0)),
            other => panic!("unexpected {other}"),
        }
    }
}

#[test]
fn standing_decision_allows_every_unit_integrity_gate_is_covered_and_metered() {
    use brix_kb::world::impact::transport::{
        verify_inventory, ClaimRef, ClaimSource, Inventory, InventoryScope,
    };
    use brix_kb::world::transition_contract::{Limit, Meter, MeterLimits, Ref, Run};
    use brix_kb::world::transition_preview::proof_gate::decision::{
        profile_ref, DecisionInput, DecisionRequirement,
    };
    use brix_kb::world::transition_preview::GateSource;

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
        fn retained_deps(&self, _: &ClaimRef) -> Option<Ref> {
            None
        }
        fn blob(&self, _: &Ref) -> Option<Vec<u8>> {
            None
        }
    }

    let permit = || RelationActions {
        add: Grant::Permit,
        remove: Grant::Permit,
        update: Grant::Permit,
    };
    let decision_gate = GateV2::decision(
        GateOn::EveryUnit,
        ProofGateRole::Integrity,
        DecisionRequirement {
            source: "input label: Str\npropose ok() priority 1 when label == \"a\" = true\npropose no() priority 2 when true = false\ncommit c from (ok, no)\n".into(),
            inputs: BTreeMap::from([(
                "label".into(),
                DecisionInput {
                    read: GateSource::Fixed {
                        row: row("motif", "m1"),
                        field: "label".into(),
                    },
                    ty: AttrType::Str,
                },
            )]),
            profile: profile_ref(),
        },
    );
    let policy = ProofPolicyV2::new(
        schema(),
        ["motif", "use", "grant"]
            .into_iter()
            .map(|r| (r.to_owned(), permit()))
            .collect(),
        BTreeMap::from([("motif_m1_is_a".into(), decision_gate)]),
        vec![],
    );
    let dir = std::env::temp_dir().join(format!("brix-standing-dec-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let base = v2::init(&dir, "w", &policy).unwrap();
    let seed = brix_kb::world::transition_preview::Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: Rows::from([(
            row("motif", "m1"),
            BTreeMap::from([("label".into(), "a".into())]),
        )]),
    };
    let req = v2::preview_unit(
        &dir,
        base,
        vec![seed],
        "seed",
        v2::Purpose::Direct,
        Budget::new(5_000_000, 64),
    )
    .unwrap();
    let seeded = v2::apply_unit(&dir, &req, Budget::new(5_000_000, 64)).unwrap();

    let (store, _) = PinnedStore::open_proof_world(&dir).unwrap();
    let mut exhausted = Meter::new(MeterLimits {
        work: 0,
        ..MeterLimits::default()
    });
    assert!(matches!(
        Extractors::for_world_metered(&store, &mut exhausted).unwrap(),
        Run::Unfinished(stop) if stop.limit == Limit::Work
    ));

    let mut generous = Meter::new(MeterLimits {
        work: 100_000,
        bytes: 1 << 20,
        rows: 1024,
        depth: 64,
        ..MeterLimits::default()
    });
    let Run::Finished(ex) = Extractors::for_world_metered(&store, &mut generous).unwrap() else {
        panic!("expected finished registry");
    };
    assert!(generous.used().work > 0);
    assert!(ex.all().flat_map(|e| e.uncovered()).next().is_none());
    let Run::Finished(verified) = verify_inventory(
        &store,
        &ex,
        &Point::Published(seeded.child),
        &InventoryScope::RegisteredWorld,
        &Empty,
        &mut generous,
    )
    .unwrap() else {
        panic!("expected finished inventory");
    };
    assert!(verified.inventory().complete);
    assert_eq!(verified.inventory().claims.len(), 1);
    std::fs::remove_dir_all(&dir).unwrap();
}
