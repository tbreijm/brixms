//! GatePropV1 grounding, role split and kernel acceptance (lane GP, G half).
use brix_canon::Digest;
use brix_kb::world::transition_contract::WorldIds;
use brix_kb::world::transition_preview::proof_gate::instantiate::{self, FormulaInput};
use brix_kb::world::transition_preview::proof_gate::prop::{
    AdmitCtx, Formula, ProofLimits, PropOp, PropScalar, PropTerm, Scope, VarRef,
};
use brix_kb::world::transition_preview::proof_gate::wire::{GateBinding, Site};
use brix_kb::world::transition_preview::proof_gate::{ProofGatePolarity, ProofGateRole};
use brix_kb::world::transition_preview::{
    AttrType, Base, PreviewError, Relation, RowId, Rows, Schema,
};
use brix_kernel::Budget;
use std::collections::BTreeMap;

pub fn schema() -> Schema {
    Schema {
        relations: BTreeMap::from([
            (
                "motif".into(),
                Relation {
                    key_field: "id".into(),
                    attributes: BTreeMap::from([
                        ("approved".into(), AttrType::Bool),
                        ("rank".into(), AttrType::Int),
                        ("label".into(), AttrType::Str),
                        ("since".into(), AttrType::Date),
                    ]),
                    arrows: BTreeMap::new(),
                },
            ),
            (
                "use".into(),
                Relation {
                    key_field: "id".into(),
                    attributes: BTreeMap::new(),
                    arrows: BTreeMap::from([("motif".into(), "motif".into())]),
                },
            ),
            (
                "grant".into(),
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

fn id(relation: &str, key: &str) -> RowId {
    RowId {
        relation: relation.into(),
        key: key.into(),
    }
}
fn row(relation: &str, key: &str, fields: &[(&str, &str)]) -> (RowId, BTreeMap<String, String>) {
    (
        id(relation, key),
        fields
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
    )
}
fn dig(n: u8) -> Digest {
    Digest::from_bytes([n; 32])
}
fn base() -> Base {
    Base {
        manifest_digest: dig(1),
        revision_seq: 3,
        revision_digest: dig(2),
    }
}
fn limits() -> ProofLimits {
    ProofLimits {
        nodes: 4096,
        extent_rows: 256,
        bytes: 65536,
        steps: 10_000,
        depth: 64,
    }
}
fn lit_i(v: i64) -> PropTerm {
    PropTerm::Lit {
        value: PropScalar::Int { value: v },
    }
}
fn lit_s(v: &str) -> PropTerm {
    PropTerm::Lit {
        value: PropScalar::Str { value: v.into() },
    }
}
fn field(var: VarRef, f: &str) -> PropTerm {
    PropTerm::Field {
        var,
        arrows: vec![],
        field: f.into(),
    }
}
fn bound(n: &str) -> VarRef {
    VarRef::Bound { name: n.into() }
}
fn cmp(op: PropOp, lhs: PropTerm, rhs: PropTerm) -> Formula {
    Formula::Cmp { op, lhs, rhs }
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
fn uses_of_subject() -> Scope {
    Scope::Incoming {
        relation: "use".into(),
        arrow: "motif".into(),
        target: VarRef::Subject,
    }
}
fn grants_all() -> Scope {
    Scope::All {
        relation: "grant".into(),
    }
}
/// Some grant row points at the subject: the removal is explicitly granted.
fn granted() -> Formula {
    exists(
        "g",
        grants_all(),
        cmp(
            PropOp::Eq,
            field(bound("g"), "motif"),
            field(VarRef::Subject, "id"),
        ),
    )
}

struct Fixture {
    schema: Schema,
    rows: Rows,
    formula: Formula,
    subject: Option<RowId>,
    role: ProofGateRole,
    limits: ProofLimits,
    parent: Base,
    program: Digest,
    policy: Digest,
    site: u32,
}
impl Fixture {
    fn new(formula: Formula, rows: Rows) -> Self {
        Self {
            schema: schema(),
            rows,
            formula,
            subject: Some(id("motif", "m1")),
            role: ProofGateRole::Authorization,
            limits: limits(),
            parent: base(),
            program: dig(7),
            policy: dig(8),
            site: 0,
        }
    }
    fn binding(&self) -> GateBinding {
        GateBinding {
            ids: WorldIds {
                schema: self.schema.digest().unwrap(),
                policy: self.policy,
                program: self.program,
                profile: dig(6),
            },
            parent: self.parent,
            request: dig(9),
            site: Site::Step { index: self.site },
            site_before: dig(10),
            site_after: dig(11),
            unit_result: dig(12),
            action: None,
            subject: self.subject.clone(),
            gate: "g".into(),
            role: self.role,
            gate_program: instantiate::formula_digest(&self.formula).unwrap(),
        }
    }
    fn input<'a>(&'a self, binding: &'a GateBinding) -> FormulaInput<'a> {
        FormulaInput {
            schema: &self.schema,
            binding,
            formula: &self.formula,
            limits: self.limits,
            rows: &self.rows,
        }
    }
    fn judge(&self) -> Result<instantiate::Judged, PreviewError> {
        let b = self.binding();
        instantiate::judge(&self.input(&b), &mut Budget::new(1_000_000, 256))
    }
}

fn base_rows() -> Rows {
    Rows::from([
        row(
            "motif",
            "m1",
            &[
                ("approved", "false"),
                ("rank", "5"),
                ("label", "b"),
                ("since", "2024-03-01"),
            ],
        ),
        row("use", "u1", &[("motif", "m1")]),
        row("use", "u2", &[("motif", "m1")]),
        row("use", "u3", &[("motif", "m2")]),
    ])
}

#[test]
fn formulas_over_typed_scalars_and_extents_are_proved_by_the_kernel() {
    let m1 = |f: &str| field(VarRef::Subject, f);
    let truth = |formula: Formula| {
        let fx = Fixture::new(formula, base_rows());
        let judged = fx.judge().unwrap();
        // The positive branch carries a grade; the dual never does.
        assert_eq!(judged.holds(), judged.proof.grade.is_some());
        assert_eq!(judged.proof.trusted_components, ["brix-kernel", "inst"]);
        judged.holds()
    };
    // Every operator over Int, Str and Date, true and false.
    for (op, rhs, expect) in [
        (PropOp::Lt, 6, true),
        (PropOp::Lt, 5, false),
        (PropOp::Le, 5, true),
        (PropOp::Gt, 4, true),
        (PropOp::Gt, 5, false),
        (PropOp::Ge, 5, true),
        (PropOp::Eq, 5, true),
        (PropOp::Eq, 4, false),
        (PropOp::Ne, 4, true),
        (PropOp::Ne, 5, false),
    ] {
        assert_eq!(
            truth(cmp(op, m1("rank"), lit_i(rhs))),
            expect,
            "{op:?} {rhs}"
        );
    }
    assert!(truth(cmp(PropOp::Lt, m1("label"), lit_s("c"))));
    assert!(!truth(cmp(PropOp::Lt, m1("label"), lit_s("a"))));
    let date = |s: &str| PropTerm::Lit {
        value: PropScalar::Date { value: s.into() },
    };
    assert!(truth(cmp(PropOp::Gt, m1("since"), date("2024-02-29"))));
    assert!(!truth(cmp(PropOp::Gt, m1("since"), date("2024-03-01"))));
    assert!(truth(cmp(
        PropOp::Eq,
        m1("approved"),
        PropTerm::Lit {
            value: PropScalar::Bool { value: false }
        }
    )));
    // Connectives, with the left-first injection convention in the term.
    let t = || Formula::True;
    let f = || Formula::False;
    let and = |a, b| Formula::And {
        a: Box::new(a),
        b: Box::new(b),
    };
    let or = |a, b| Formula::Or {
        a: Box::new(a),
        b: Box::new(b),
    };
    assert!(truth(and(t(), t())));
    assert!(!truth(and(t(), f())));
    assert!(!truth(and(f(), t())));
    assert!(truth(or(f(), t())));
    assert!(truth(or(t(), t())), "two identical true disjuncts");
    assert!(!truth(or(f(), f())));
    // Quantifiers over incoming extents: u1 and u2 point at m1.
    assert!(!truth(forall("u", uses_of_subject(), Formula::False)));
    assert!(truth(exists("u", uses_of_subject(), Formula::True)));
    assert!(truth(forall(
        "u",
        uses_of_subject(),
        cmp(PropOp::Eq, field(bound("u"), "motif"), m1("id"))
    )));
    // A path from a bound variable through an arrow.
    let via = PropTerm::Field {
        var: bound("u"),
        arrows: vec!["motif".into()],
        field: "rank".into(),
    };
    assert!(truth(forall(
        "u",
        uses_of_subject(),
        cmp(PropOp::Eq, via, lit_i(5))
    )));
}

#[test]
fn proposed_approved_field_is_only_integrity() {
    let approved = || {
        cmp(
            PropOp::Eq,
            field(VarRef::Subject, "approved"),
            PropTerm::Lit {
                value: PropScalar::Bool { value: true },
            },
        )
    };
    let s = schema();
    let ctx = |role, add| AdmitCtx {
        schema: &s,
        subject: Some("motif"),
        role,
        add,
    };
    // An add authorization may address the key but may not read proposed fields.
    assert!(approved()
        .admit(&ctx(ProofGateRole::Authorization, true), &limits())
        .is_err());
    assert!(cmp(PropOp::Eq, field(VarRef::Subject, "id"), lit_s("m9"))
        .admit(&ctx(ProofGateRole::Authorization, true), &limits())
        .is_ok());
    assert!(approved()
        .admit(&ctx(ProofGateRole::Integrity, true), &limits())
        .is_ok());
    // Even if admission were bypassed, the parent has no such row: unresolved,
    // never a pass. At the result the proposed field resolves.
    let parent = Rows::new();
    let mut fx = Fixture::new(approved(), parent);
    fx.subject = Some(id("motif", "m9"));
    assert!(matches!(
        fx.judge().map(|_| ()),
        Err(PreviewError::GateInconclusive { .. })
    ));
    let mut fx = Fixture::new(
        approved(),
        Rows::from([row(
            "motif",
            "m9",
            &[
                ("approved", "true"),
                ("rank", "1"),
                ("label", "x"),
                ("since", "2024-01-01"),
            ],
        )]),
    );
    fx.subject = Some(id("motif", "m9"));
    fx.role = ProofGateRole::Integrity;
    assert!(fx.judge().unwrap().holds());
}

#[test]
fn splitting_migration_cannot_mint_its_own_grant() {
    // The unit adds the grant and removes the motif. Authorization is judged at
    // the exact parent, which has no grant, so the minted grant authorizes nothing.
    let parent = Rows::from([row(
        "motif",
        "m1",
        &[
            ("approved", "false"),
            ("rank", "1"),
            ("label", "x"),
            ("since", "2024-01-01"),
        ],
    )]);
    let mut result = parent.clone();
    result.extend([row("grant", "g1", &[("motif", "m1")])]);

    let auth = Fixture::new(granted(), parent.clone());
    let judged = auth.judge().unwrap();
    assert!(!judged.holds(), "no grant exists at the parent");
    assert_eq!(judged.proof.polarity, ProofGatePolarity::DualHolds);
    assert_eq!(judged.proof.grade, None);

    // The same statement read at the result (an integrity read) does hold, which
    // is exactly why it may never serve as authority.
    let mut integrity = Fixture::new(granted(), result);
    integrity.role = ProofGateRole::Integrity;
    assert!(integrity.judge().unwrap().holds());
}

#[test]
fn same_rows_other_parent_or_program_rejects_proof() {
    let fx = Fixture::new(granted(), {
        let mut r = base_rows();
        r.extend([row("grant", "g1", &[("motif", "m1")])]);
        r
    });
    let evidence = fx.judge().unwrap();
    let check = |fx: &Fixture, e: &instantiate::Judged| {
        let b = fx.binding();
        instantiate::verify(
            &fx.input(&b),
            &e.proof,
            &e.locus,
            &e.reads,
            &mut Budget::new(1_000_000, 256),
        )
    };
    check(&fx, &evidence).unwrap();

    let mut other = Fixture::new(granted(), fx.rows.clone());
    other.parent = Base {
        revision_seq: 4,
        ..base()
    };
    assert!(check(&other, &evidence).is_err(), "other parent pin");
    let mut other = Fixture::new(granted(), fx.rows.clone());
    other.program = dig(70);
    assert!(check(&other, &evidence).is_err(), "other program");
    let mut other = Fixture::new(granted(), fx.rows.clone());
    other.policy = dig(80);
    assert!(check(&other, &evidence).is_err(), "other policy");
    let mut other = Fixture::new(granted(), fx.rows.clone());
    other.site = 1;
    assert!(check(&other, &evidence).is_err(), "other site");
    let mut other = Fixture::new(granted(), fx.rows.clone());
    other.subject = Some(id("motif", "m2"));
    assert!(check(&other, &evidence).is_err(), "other subject");
    // Same-shaped rows with another grant target change the grounded proposition.
    let mut rows = fx.rows.clone();
    rows.insert(
        id("grant", "g1"),
        BTreeMap::from([("motif".to_owned(), "m2".to_owned())]),
    );
    let other = Fixture::new(granted(), rows);
    assert!(check(&other, &evidence).is_err(), "other rows");
    // A mutated term or id is rejected.
    let mut forged = instantiate::Judged {
        proof: evidence.proof.clone(),
        locus: evidence.locus.clone(),
        reads: evidence.reads.clone(),
    };
    forged.proof.term_hex.push_str("00");
    assert!(check(&fx, &forged).is_err());
}

#[test]
fn refuted_never_satisfies_positive_audited_gate() {
    // A false statement is only ever a Violated dual: never a graded positive.
    let fx = Fixture::new(forall("u", uses_of_subject(), Formula::False), base_rows());
    let judged = fx.judge().unwrap();
    assert!(!judged.holds());
    assert_eq!(judged.proof.grade, None);
    assert_eq!(judged.proof.polarity, ProofGatePolarity::DualHolds);
    // Relabelling the dual as a positive proof cannot pass replay.
    let mut forged = judged.proof.clone();
    forged.polarity = ProofGatePolarity::Holds;
    forged.grade = Some("proven".into());
    let b = fx.binding();
    assert!(instantiate::verify(
        &fx.input(&b),
        &forged,
        &judged.locus,
        &judged.reads,
        &mut Budget::new(1_000_000, 256)
    )
    .is_err());
}

#[test]
fn empty_extent_and_proof_resource_limit_are_distinct() {
    let never = forall("u", uses_of_subject(), Formula::False);
    // Empty extent: a positive proof of the vacuous universal.
    let fx = Fixture::new(
        never.clone(),
        Rows::from([row("use", "u3", &[("motif", "m2")])]),
    );
    assert!(fx.judge().unwrap().holds());
    // Same statement, extent over the policy bound: inconclusive, not Holds/Dual.
    let mut fx = Fixture::new(never.clone(), base_rows());
    fx.limits.extent_rows = 1;
    match fx.judge().map(|_| ()) {
        Err(PreviewError::GateInconclusive { reason, .. }) => {
            assert!(reason.contains("extent_rows"), "{reason}")
        }
        other => panic!("{other:?}"),
    }
    // A run-meter interruption is a different outcome again.
    let fx = Fixture::new(never.clone(), base_rows());
    let b = fx.binding();
    assert!(matches!(
        instantiate::judge(&fx.input(&b), &mut Budget::new(1, 256)).map(|_| ()),
        Err(PreviewError::BudgetExceeded)
    ));
    // Semantic nodes / bytes / steps bounds are inconclusive too.
    let mut fx = Fixture::new(never, base_rows());
    fx.limits.bytes = 1;
    assert!(matches!(
        fx.judge().map(|_| ()),
        Err(PreviewError::GateInconclusive { .. })
    ));
}

#[test]
fn admission_rejects_ill_typed_and_unhygienic_formulas() {
    let s = schema();
    let ctx = AdmitCtx {
        schema: &s,
        subject: Some("motif"),
        role: ProofGateRole::Integrity,
        add: false,
    };
    let bad = |f: Formula| assert!(f.admit(&ctx, &limits()).is_err(), "{f:?}");
    // Sort mismatch, Bool ordering, unknown field/relation/arrow, unbound var.
    bad(cmp(PropOp::Eq, field(VarRef::Subject, "rank"), lit_s("5")));
    bad(cmp(
        PropOp::Lt,
        field(VarRef::Subject, "approved"),
        PropTerm::Lit {
            value: PropScalar::Bool { value: true },
        },
    ));
    bad(cmp(PropOp::Eq, field(VarRef::Subject, "nope"), lit_i(1)));
    bad(forall(
        "u",
        Scope::All {
            relation: "nope".into(),
        },
        Formula::True,
    ));
    bad(cmp(PropOp::Eq, field(bound("u"), "id"), lit_s("a")));
    // The incoming arrow must target the subject's relation.
    bad(forall(
        "u",
        Scope::Incoming {
            relation: "use".into(),
            arrow: "nope".into(),
            target: VarRef::Subject,
        },
        Formula::True,
    ));
    // Binders are disjoint.
    bad(forall(
        "u",
        uses_of_subject(),
        forall("u", uses_of_subject(), Formula::True),
    ));
    // A subject variable needs a subject.
    let no_subject = AdmitCtx {
        subject: None,
        ..ctx
    };
    assert!(forall("u", uses_of_subject(), Formula::True)
        .admit(&no_subject, &limits())
        .is_err());
    // Bad date literal.
    bad(cmp(
        PropOp::Eq,
        field(VarRef::Subject, "since"),
        PropTerm::Lit {
            value: PropScalar::Date {
                value: "2024-02-30".into(),
            },
        },
    ));
    // Zero limits are rejected.
    let mut l = limits();
    l.steps = 0;
    assert!(Formula::True.admit(&ctx, &l).is_err());
}
