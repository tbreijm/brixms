//! Evaluate state-only proof gates and denials against one authenticated pin.
//! Authorization asks whether this pin can serve as a parent. Finish gates
//! ask whether the pin meets the final integrity requirement. Neither claim
//! proves an edge. Row triggers and template guards require an actual change.
use super::super::categorical::{
    check_pattern, find, Catalogue, CheckedPattern, Instance, PinnedStore,
};
use super::super::transition_contract::{
    DepError, Engine, Limit, Matches, Meter, MeterLimits, Mode, Query, ReadMode, Require, Run,
    WorldIds, D,
};
use super::super::transition_preview::proof_gate::decision::{
    self, DecisionInputs, DecisionRequirement,
};
use super::super::transition_preview::proof_gate::instantiate::{
    formula_digest, judge_traced_capped, FormulaInput, GateRead, Tweak,
};
use super::super::transition_preview::proof_gate::prop::{Formula, ProofLimits};
use super::super::transition_preview::proof_gate::wire::{GateBinding, Site};
use super::super::transition_preview::proof_gate::ProofGateRole;
use super::super::transition_preview::proof_publication::v2::{GateOn, ProofPolicyV2, Requirement};
use super::super::transition_preview::proof_publication::{load_any, AnyPolicy};
use super::super::transition_preview::{
    result_digest, Base, GateSource, PreviewError, Rows, Schema,
};
use super::classify::{
    ClaimEvaluator, ClaimKey, ClaimKind, DepIdentity, Evaluated, Extractors, ReadView,
};
use brix_canon::{CanonWriter, Digest, Domain};
use std::collections::{BTreeMap, BTreeSet};

const EVALUATOR_TAG: &str = "brix.world.standing-claim-evaluator@1";
const VALUE_TAG: &str = "brix.world.standing-claim-value@1";
const DECISION_GATE_TAG: &str = "brix.world.gate-decision@1";

enum StandingGate {
    Kernel {
        formula: Formula,
        limits: ProofLimits,
    },
    Decision(DecisionRequirement),
}

struct Standing {
    ids: WorldIds,
    schema: Schema,
    catalogue: Catalogue,
    gates: BTreeMap<ClaimKey, (String, ProofGateRole, Site, StandingGate)>,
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

fn decision_digest(req: &DecisionRequirement) -> Result<Digest, DepError> {
    let bytes = serde_json::to_vec(req).map_err(invalid)?;
    let mut writer = CanonWriter::new();
    writer.write_tag(DECISION_GATE_TAG);
    writer.write_bytes(&bytes);
    Ok(writer.digest(Domain::Value))
}

fn generous_meter() -> Meter {
    Meter::new(MeterLimits {
        work: 50_000_000,
        bytes: 1 << 26,
        firings: 5_000_000,
        unions: 5_000_000,
        rows: 1 << 20,
        nulls: 1 << 16,
        depth: 256,
        matches: 5_000_000,
        attempts: 5_000_000,
    })
}

impl Standing {
    fn new_metered(
        ids: WorldIds,
        catalogue: &Catalogue,
        schema: &Schema,
        v2: Option<&ProofPolicyV2>,
        meter: &mut Meter,
    ) -> Result<Run<Self>, DepError> {
        // Account for registry entries before copying or hashing them. Denial
        // pattern checking and later claim evaluation spend additional work.
        if let Some(policy) = v2 {
            let entries = policy.gates.len() + policy.guards.len() + policy.denials.len();
            if let Err(limit) = meter.charge(Limit::Work, entries as u64) {
                return super::delta::unfinished(limit);
            }
        }
        let mut out = Standing {
            ids,
            schema: schema.clone(),
            catalogue: catalogue.clone(),
            gates: BTreeMap::new(),
            denials: BTreeMap::new(),
            uncovered: BTreeSet::new(),
        };
        let Some(v2) = v2 else {
            out.uncovered.insert("uncovered_policy_v1_gates".into());
            return Ok(Run::Finished(out));
        };
        for (name, gate) in &v2.gates {
            let site = if matches!(gate.on, GateOn::FinishIntegrity) {
                Site::Finish
            } else {
                Site::Net
            };
            match (&gate.on, &gate.requirement) {
                (
                    GateOn::EveryUnit | GateOn::FinishIntegrity,
                    Requirement::KernelHolds { prop, limits },
                ) => {
                    let params = formula_digest(prop).map_err(invalid)?;
                    out.gates.insert(
                        key(format!("gate/{name}"), params),
                        (
                            name.clone(),
                            gate.role,
                            site,
                            StandingGate::Kernel {
                                formula: prop.clone(),
                                limits: *limits,
                            },
                        ),
                    );
                }
                (GateOn::EveryUnit | GateOn::FinishIntegrity, Requirement::DecisionAllows(req)) => {
                    let params = decision_digest(req)?;
                    out.gates.insert(
                        key(format!("gate/{name}"), params),
                        (
                            name.clone(),
                            gate.role,
                            site,
                            StandingGate::Decision(req.clone()),
                        ),
                    );
                }
                _ => {
                    out.uncovered.insert(format!("uncovered_gate:{name}"));
                }
            }
        }
        for pattern in &v2.denials {
            let checked = match check_pattern(catalogue, pattern.clone(), meter) {
                Ok(Run::Finished(c)) => c,
                Ok(Run::Unfinished(stop)) => return Ok(Run::Unfinished(stop)),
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
        Ok(Run::Finished(out))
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

    fn standing_binding(
        &self,
        key: &ClaimKey,
        name: &str,
        role: ProofGateRole,
        site: Site,
        rows: &Rows,
    ) -> GateBinding {
        let none = D::from_bytes([0; 32]);
        let judged_rows = result_digest(rows, &self.schema);
        GateBinding {
            ids: self.ids,
            parent: Base {
                manifest_digest: none,
                revision_seq: 0,
                revision_digest: none,
            },
            request: none,
            site,
            site_before: judged_rows,
            site_after: judged_rows,
            unit_result: judged_rows,
            action: None,
            subject: None,
            gate: name.to_owned(),
            role,
            gate_program: key.params,
        }
    }

    fn gate_metered(
        &self,
        key: &ClaimKey,
        entry: &(String, ProofGateRole, Site, StandingGate),
        view: &mut ReadView<'_>,
        meter: &mut Meter,
    ) -> Result<Evaluated, Limit> {
        meter.charge(Limit::Work, 1)?;
        let rows = view.rows();
        let (name, role, site, gate) = entry;
        let binding = self.standing_binding(key, name, *role, site.clone(), rows);
        match gate {
            StandingGate::Kernel { formula, limits } => {
                let remaining_work = meter.limits().work.saturating_sub(meter.used().work);
                let mut kb = meter.kernel_budget();
                let input = FormulaInput {
                    schema: &self.schema,
                    binding: &binding,
                    formula,
                    limits: *limits,
                    rows,
                };
                let mut trace = Vec::new();
                let judged = judge_traced_capped(
                    &input,
                    &mut kb,
                    remaining_work,
                    &Tweak::default(),
                    &mut trace,
                );
                meter.restore_kernel_budget(kb);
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
                    Ok((j, used_work)) => {
                        meter.charge(Limit::Work, used_work)?;
                        Ok(self.value(key, j.holds()))
                    }
                    Err(PreviewError::BudgetExceeded) => Err(Limit::Work),
                    Err(PreviewError::GateInconclusive { reason, .. }) => {
                        Ok(Evaluated::Failed(reason))
                    }
                    Err(e) => Ok(Evaluated::Failed(e.to_string())),
                }
            }
            StandingGate::Decision(req) => {
                for input in req.inputs.values() {
                    meter.charge(Limit::Work, 1)?;
                    if let GateSource::Fixed { row, .. } = &input.read {
                        if view.get(&row.relation, &row.key).is_none() {
                            break;
                        }
                    }
                }
                meter.charge(Limit::Work, decision::judgment_cost(req, rows) as u64)?;
                let mut kb = meter.kernel_budget();
                let judged = decision::judge(
                    &DecisionInputs {
                        schema: &self.schema,
                        binding: &binding,
                        requirement: req,
                        rows,
                    },
                    &mut kb,
                );
                meter.restore_kernel_budget(kb);
                match judged {
                    Ok(j) => Ok(self.value(key, j.proof.allowed)),
                    Err(PreviewError::BudgetExceeded) => Err(Limit::Work),
                    Err(PreviewError::GateInconclusive { reason, .. }) => {
                        Ok(Evaluated::Failed(reason))
                    }
                    Err(e) => Ok(Evaluated::Failed(e.to_string())),
                }
            }
        }
    }

    fn denial_metered(
        &self,
        key: &ClaimKey,
        pattern: &CheckedPattern,
        view: &mut ReadView<'_>,
        meter: &mut Meter,
    ) -> Result<Evaluated, Limit> {
        meter.charge(Limit::Work, 1)?;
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
            return Ok(Evaluated::Failed("rows do not form an instance".into()));
        };
        let query = Query {
            mode: Mode::Arbitrary,
            require: Require::Absent,
            seed: BTreeMap::new(),
        };
        match find(&instance, pattern, &query, Engine::Scan, meter) {
            Ok(found) => match found.result {
                Run::Finished(Matches::NoMatch) => Ok(self.value(key, true)),
                Run::Finished(_) => Ok(self.value(key, false)),
                Run::Unfinished(stop) => Err(stop.limit),
            },
            Err(e) => Ok(Evaluated::Failed(format!("denial search: {e:?}"))),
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
        w.write_str(&self.ids.policy.to_hex());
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
        let mut meter = generous_meter();
        match self.evaluate_metered(key, view, &mut meter) {
            Ok(v) => v,
            Err(limit) => Evaluated::Failed(format!("standing claim limit: {limit:?}")),
        }
    }
    fn evaluate_metered(
        &self,
        key: &ClaimKey,
        view: &mut ReadView<'_>,
        meter: &mut Meter,
    ) -> Result<Evaluated, Limit> {
        if let Some(entry) = self.gates.get(key) {
            self.gate_metered(key, entry, view, meter)
        } else if let Some(pattern) = self.denials.get(key) {
            self.denial_metered(key, pattern, view, meter)
        } else {
            Ok(Evaluated::Failed("unknown standing claim".into()))
        }
    }
    fn idents(&self) -> Vec<DepIdentity> {
        vec![
            DepIdentity {
                dimension: "policy".into(),
                name: "policy".into(),
                value: self.ids.policy,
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
    /// Metered registry construction from the authenticated policy of `store`.
    pub fn for_world_metered(
        store: &PinnedStore,
        meter: &mut Meter,
    ) -> Result<Run<Self>, DepError> {
        let mut out = Extractors::new();
        let Some(world) = store.proof_world() else {
            return Ok(Run::Finished(out));
        };
        let loaded = load_any(world).map_err(invalid)?;
        let ids = store
            .attested_ids()
            .ok_or_else(|| invalid("missing world identities"))?;
        let v2 = match &loaded {
            AnyPolicy::V2(p) => Some(p.as_ref()),
            AnyPolicy::V1(_) => None,
        };
        match Standing::new_metered(ids, store.catalogue(), loaded.schema(), v2, meter)? {
            Run::Finished(s) => {
                out.register(Box::new(s));
                Ok(Run::Finished(out))
            }
            Run::Unfinished(stop) => Ok(Run::Unfinished(stop)),
        }
    }

    /// The trusted evaluators of the world behind `store`, built only from its
    /// authenticated policy. A store that is not a managed proof world has
    /// none.
    pub fn for_world(store: &PinnedStore) -> Result<Self, DepError> {
        let mut meter = generous_meter();
        match Self::for_world_metered(store, &mut meter)? {
            Run::Finished(out) => Ok(out),
            Run::Unfinished(_) => Err(invalid("policy exceeds the check allowance")),
        }
    }
}
