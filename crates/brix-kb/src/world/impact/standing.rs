//! Standing policy claims of a managed proof world: the propositions its
//! pinned policy requires of EVERY published result, so each has a truth value
//! at any published pin.
//!
//! Covered: `EveryUnit` Integrity gates with a `KernelHolds` requirement, and
//! the policy denials. Every other gate and every guard judges a change or a
//! finish; each is named as an uncovered scope. A value from this evaluator is
//! never a destination grade.
use super::super::categorical::{
    check_pattern, find, Catalogue, CheckedPattern, Instance, PinnedStore,
};
use super::super::transition_contract::{
    DepError, Engine, Matches, Meter, MeterLimits, Mode, Query, ReadMode, Require, Run, WorldIds, D,
};
use super::super::transition_preview::proof_gate::instantiate::{
    formula_digest, judge_traced, FormulaInput, GateRead, Tweak,
};
use super::super::transition_preview::proof_gate::prop::{Formula, ProofLimits};
use super::super::transition_preview::proof_gate::wire::{GateBinding, Site};
use super::super::transition_preview::proof_gate::ProofGateRole;
use super::super::transition_preview::proof_publication::v2::{GateOn, ProofPolicyV2, Requirement};
use super::super::transition_preview::proof_publication::{load_any, AnyPolicy};
use super::super::transition_preview::{result_digest, Base, PreviewError, Rows, Schema};
use super::classify::{
    ClaimEvaluator, ClaimKey, ClaimKind, DepIdentity, Evaluated, Extractors, ReadView,
};
use brix_canon::{CanonWriter, Domain};
use brix_kernel::Budget;
use std::collections::{BTreeMap, BTreeSet};

const EVALUATOR_TAG: &str = "brix.world.standing-claim-evaluator@1";
const VALUE_TAG: &str = "brix.world.standing-claim-value@1";
const STEPS: usize = 5_000_000;
const DEPTH: usize = 64;

struct Gate {
    formula: Formula,
    limits: ProofLimits,
}

struct Standing {
    policy: D,
    schema: Schema,
    catalogue: Catalogue,
    gates: BTreeMap<ClaimKey, (String, Gate)>,
    denials: BTreeMap<ClaimKey, CheckedPattern>,
    uncovered: BTreeSet<String>,
}

fn key(name: String, params: D) -> ClaimKey {
    ClaimKey {
        kind: ClaimKind::ProofGate,
        name,
        entity: String::new(),
        params,
    }
}

fn invalid(e: impl std::fmt::Display) -> DepError {
    DepError::Invalid {
        reason: format!("policy claim registry: {e}"),
    }
}

fn meter() -> Meter {
    let work = STEPS as u64;
    Meter::new(MeterLimits {
        work,
        bytes: 1 << 26,
        firings: work,
        unions: work,
        rows: 1 << 20,
        nulls: 1 << 16,
        depth: 256,
        matches: work,
        attempts: work,
    })
}

impl Standing {
    fn new(
        policy: D,
        catalogue: &Catalogue,
        schema: &Schema,
        v2: Option<&ProofPolicyV2>,
    ) -> Result<Self, DepError> {
        let mut out = Standing {
            policy,
            schema: schema.clone(),
            catalogue: catalogue.clone(),
            gates: BTreeMap::new(),
            denials: BTreeMap::new(),
            uncovered: BTreeSet::new(),
        };
        let Some(v2) = v2 else {
            out.uncovered.insert("uncovered_policy_v1_gates".into());
            return Ok(out);
        };
        for (name, gate) in &v2.gates {
            match (&gate.on, gate.role, &gate.requirement) {
                (
                    GateOn::EveryUnit,
                    ProofGateRole::Integrity,
                    Requirement::KernelHolds { prop, limits },
                ) => {
                    let params = formula_digest(prop).map_err(invalid)?;
                    out.gates.insert(
                        key(format!("gate/{name}"), params),
                        (
                            name.clone(),
                            Gate {
                                formula: prop.clone(),
                                limits: *limits,
                            },
                        ),
                    );
                }
                _ => {
                    out.uncovered.insert(format!("uncovered_gate:{name}"));
                }
            }
        }
        for pattern in &v2.denials {
            let checked = match check_pattern(catalogue, pattern.clone(), &mut meter()) {
                Ok(Run::Finished(c)) => c,
                Ok(Run::Unfinished(_)) => {
                    return Err(invalid("denial exceeds the check allowance"))
                }
                Err(e) => return Err(invalid(format!("{e:?}"))),
            };
            let digest = checked.digest();
            out.denials
                .insert(key(format!("denial/{}", digest.to_hex()), digest), checked);
        }
        for guard in &v2.guards {
            out.uncovered.insert(format!(
                "uncovered_guard:{}/{:?}",
                guard.relation, guard.change
            ));
        }
        if v2.gates.is_empty() && v2.denials.is_empty() {
            out.uncovered.insert("empty_claim_registry".into());
        }
        Ok(out)
    }

    fn value(&self, key: &ClaimKey, holds: bool) -> Evaluated {
        let mut w = CanonWriter::new();
        w.write_tag(VALUE_TAG);
        w.write_str(&key.name);
        w.write_str(&key.params.to_hex());
        w.write_bool(holds);
        let digest = w.digest(Domain::Value);
        if holds {
            Evaluated::Value(digest)
        } else {
            Evaluated::Violated(digest)
        }
    }

    fn gate(&self, key: &ClaimKey, name: &str, gate: &Gate, view: &mut ReadView<'_>) -> Evaluated {
        let rows = view.rows();
        // The judgment is used for its polarity only, so the binding names no
        // unit: a standing claim has none.
        let none = D::from_bytes([0; 32]);
        let judged_rows = result_digest(rows, &self.schema);
        let binding = GateBinding {
            ids: WorldIds {
                schema: self.catalogue.digest(),
                policy: self.policy,
                program: self.policy,
                profile: none,
            },
            parent: Base {
                manifest_digest: none,
                revision_seq: 0,
                revision_digest: none,
            },
            request: none,
            site: Site::Net,
            site_before: judged_rows,
            site_after: judged_rows,
            unit_result: judged_rows,
            action: None,
            subject: None,
            gate: name.to_owned(),
            role: ProofGateRole::Integrity,
            gate_program: key.params,
        };
        let input = FormulaInput {
            schema: &self.schema,
            binding: &binding,
            formula: &gate.formula,
            limits: gate.limits,
            rows,
        };
        let mut trace = Vec::new();
        let judged = judge_traced(
            &input,
            &mut Budget::new(STEPS, DEPTH),
            &Tweak::default(),
            &mut trace,
        );
        for read in trace {
            match read {
                GateRead::Lookup { row, .. } => {
                    view.get(&row.relation, &row.key);
                }
                GateRead::All { relation } => {
                    view.scan(&relation, ReadMode::Aggregate);
                }
                GateRead::Incoming {
                    relation,
                    arrow,
                    key,
                } => {
                    view.incoming(&relation, &arrow, &key, ReadMode::Aggregate);
                }
            }
        }
        match judged {
            Ok(j) => self.value(key, j.holds()),
            Err(PreviewError::GateInconclusive { reason, .. }) => Evaluated::Failed(reason),
            Err(e) => Evaluated::Failed(e.to_string()),
        }
    }

    fn denial(
        &self,
        key: &ClaimKey,
        pattern: &CheckedPattern,
        view: &mut ReadView<'_>,
    ) -> Evaluated {
        // Every relation the pattern ranges over: an insert in any of them
        // could create a match.
        let relations: BTreeSet<&str> = pattern
            .pattern()
            .rows
            .values()
            .map(|a| a.relation.as_str())
            .collect();
        for relation in relations {
            view.scan(relation, ReadMode::Negative);
        }
        let Ok(instance) = Instance::from_rows(&self.catalogue, view.rows()) else {
            return Evaluated::Failed("rows do not form an instance".into());
        };
        let query = Query {
            mode: Mode::Arbitrary,
            require: Require::Absent,
            seed: BTreeMap::new(),
        };
        match find(&instance, pattern, &query, Engine::Scan, &mut meter()) {
            Ok(found) => match found.result {
                Run::Finished(Matches::NoMatch) => self.value(key, true),
                Run::Finished(_) => self.value(key, false),
                Run::Unfinished(_) => Evaluated::Failed("denial search limit".into()),
            },
            Err(e) => Evaluated::Failed(format!("denial search: {e:?}")),
        }
    }
}

impl ClaimEvaluator for Standing {
    fn kind(&self) -> ClaimKind {
        ClaimKind::ProofGate
    }
    fn identity(&self) -> D {
        let mut w = CanonWriter::new();
        w.write_tag(EVALUATOR_TAG);
        w.write_str(&self.policy.to_hex());
        w.digest(Domain::Value)
    }
    fn enumerate(&self, _rows: &Rows) -> Option<Vec<ClaimKey>> {
        Some(
            self.gates
                .keys()
                .chain(self.denials.keys())
                .cloned()
                .collect(),
        )
    }
    fn uncovered(&self) -> Vec<String> {
        self.uncovered.iter().cloned().collect()
    }
    fn grades_destination(&self) -> bool {
        false
    }
    fn evaluate(&self, key: &ClaimKey, view: &mut ReadView<'_>) -> Evaluated {
        if let Some((name, gate)) = self.gates.get(key) {
            self.gate(key, name, gate, view)
        } else if let Some(pattern) = self.denials.get(key) {
            self.denial(key, pattern, view)
        } else {
            Evaluated::Failed("unknown standing claim".into())
        }
    }
    fn idents(&self) -> Vec<DepIdentity> {
        vec![
            DepIdentity {
                dimension: "policy".into(),
                name: "policy".into(),
                value: self.policy,
            },
            DepIdentity {
                dimension: "evaluator".into(),
                name: EVALUATOR_TAG.into(),
                value: self.identity(),
            },
        ]
    }
}

impl Extractors {
    /// The trusted evaluators of the world behind `store`, built only from its
    /// authenticated policy. A store that is not a managed proof world has
    /// none.
    pub fn for_world(store: &PinnedStore) -> Result<Self, DepError> {
        let mut out = Extractors::new();
        let Some(world) = store.proof_world() else {
            return Ok(out);
        };
        let loaded = load_any(world).map_err(invalid)?;
        let v2 = match &loaded {
            AnyPolicy::V2(p) => Some(p),
            AnyPolicy::V1(_) => None,
        };
        out.register(Box::new(Standing::new(
            world.manifest().program_digest,
            store.catalogue(),
            loaded.schema(),
            v2,
        )?));
        Ok(out)
    }
}
