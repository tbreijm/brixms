use super::super::publication::digest_json;
use super::{KernelGateInput, PreviewError, ProofGateRole};
use crate::world::WorldKey;
use brix_canon::{CanonWriter, Canonical, Digest, Domain};
use brix_kernel::{
    check_gate_term, Budget, ExplicitTerm, ObjectTerm, Prop, TermKind, Verdict, GATE_PROFILE_V1,
    NO_AXIOMS_PROFILE_V1, PROOF_REGIME_PROFILE_V1,
};
use brix_semantic::{
    encode_context_model_v2, ArtifactRefV2, ContextDimensionsV2, ContextId, ContextModelV2,
    ContextResolverV2, PropositionId, ScenarioModeV2,
};
use serde::{Deserialize, Serialize};

const PROGRAM_KIND: &str = "brix.world.gate-program-summary@1";
const BINDING_KIND: &str = "brix.world.gate-binding@1";
const PROFILE: &str = "brix.world.proof-gate.incoming-empty.preview@1";
const CONTEXT_STEPS: u64 = 32_768;
const CONTEXT_DEPTH: u64 = 32;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProofGatePolarity {
    Holds,
    DualHolds,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GateKernelEvidence {
    pub polarity: ProofGatePolarity,
    #[serde(with = "digest_json")]
    pub context_id: Digest,
    #[serde(with = "digest_json")]
    pub proposition_id: Digest,
    #[serde(with = "digest_json")]
    pub verifier: Digest,
    #[serde(with = "digest_json")]
    pub certificate_id: Digest,
    pub term_hex: String,
}

fn proof_depth(leaves: usize) -> usize {
    (usize::BITS - (leaves - 1).leading_zeros() + 1) as usize
}

pub(super) fn proof_steps(witness_count: usize) -> usize {
    let leaves = witness_count.max(1);
    // Visit the entire proposition and then the leftmost proof path.
    leaves
        .saturating_mul(2)
        .saturating_sub(1)
        .saturating_add(proof_depth(leaves))
}

pub(super) fn prove(
    input: &KernelGateInput,
    budget: Budget,
) -> Result<Option<GateKernelEvidence>, PreviewError> {
    // The policy is ∀ use in Incoming(subject). False. Over the exact empty
    // extent it grounds to TOP. Otherwise its dual is the canonical balanced
    // sum of one TOP per witness. The leftmost witness determines the term.
    let leaves = input.incoming_rows.len().max(1);
    let depth = proof_depth(leaves);
    let steps = proof_steps(input.incoming_rows.len());
    if steps > budget.max_steps.min(CONTEXT_STEPS as usize)
        || depth > budget.max_depth.min(CONTEXT_DEPTH as usize)
    {
        return Ok(None);
    }

    let top = ObjectTerm::Const(PropositionId::from_canon(b"brix.kernel.gate.top@1"));
    let proposition = balanced_top_sum(&top, leaves);
    let kind = (1..depth).fold(TermKind::Refl(top), |inner, _| {
        TermKind::Inl(Box::new(inner))
    });
    let polarity = if input.incoming_rows.is_empty() {
        ProofGatePolarity::Holds
    } else {
        ProofGatePolarity::DualHolds
    };

    let artifacts = GateArtifacts::new(input);
    let model = artifacts.context()?;
    let term = ExplicitTerm::new(model.id(), kind);
    let verdict = check_gate_term(
        &encode_context_model_v2(&model),
        model.id(),
        model.dimensions(),
        &proposition,
        &term,
        &artifacts,
        budget,
    )
    .map_err(|_| PreviewError::InvalidRecord)?
    .into_verdict();
    match verdict {
        Verdict::Accepted(certificate) => Ok(Some(GateKernelEvidence {
            polarity,
            context_id: model.id().digest(),
            proposition_id: proposition.proposition_id().digest(),
            verifier: certificate.verifier.digest(),
            certificate_id: certificate.certificate_id.digest(),
            term_hex: WorldKey::new(term.canon_bytes()).to_hex(),
        })),
        Verdict::ResourceExhausted(_) => Ok(None),
        _ => Err(PreviewError::InvalidRecord),
    }
}

pub(super) fn verify(
    input: &KernelGateInput,
    evidence: &GateKernelEvidence,
    budget: Budget,
) -> Result<Option<()>, PreviewError> {
    // Canonical elaboration re-runs acceptance with the independently derived
    // context and proposition. The equality check includes every term byte.
    match prove(input, budget)? {
        Some(expected) if expected == *evidence => Ok(Some(())),
        Some(_) => Err(PreviewError::InvalidRecord),
        None => Ok(None),
    }
}

fn balanced_top_sum(top: &ObjectTerm, leaves: usize) -> Prop {
    if leaves == 1 {
        return Prop::Eq(top.clone(), top.clone());
    }
    let mid = leaves.div_ceil(2);
    Prop::Sum(
        Box::new(balanced_top_sum(top, mid)),
        Box::new(balanced_top_sum(top, leaves - mid)),
    )
}

struct GateArtifacts {
    program: (ArtifactRefV2, Vec<u8>),
    binding: (ArtifactRefV2, Vec<u8>),
}

impl GateArtifacts {
    fn new(input: &KernelGateInput) -> Self {
        let mut program = CanonWriter::new();
        program.write_tag(PROGRAM_KIND);
        program.write_tag(PROFILE);
        program.write_bytes(input.schema_digest.as_bytes());
        program.write_bytes(input.policy.as_bytes());

        let mut subject = CanonWriter::new();
        subject.write_tag("brix.world.proof-gate.subject.preview@1");
        subject.write_str(&input.subject.relation);
        subject.write_str(&input.subject.key);

        let mut extent = CanonWriter::new();
        extent.write_tag("brix.world.proof-gate.incoming-extent.preview@1");
        extent.write_uint(input.incoming_rows.len() as u64);
        for row in &input.incoming_rows {
            extent.write_str(&row.relation);
            extent.write_str(&row.key);
        }

        let mut binding = CanonWriter::new();
        binding.write_tag(BINDING_KIND);
        binding.write_tag(PROFILE);
        binding.write_bytes(input.base.manifest_digest.as_bytes());
        binding.write_uint(input.base.revision_seq);
        binding.write_bytes(input.base.revision_digest.as_bytes());
        binding.write_bytes(input.policy.as_bytes());
        binding.write_bytes(input.rule_digest.as_bytes());
        binding.write_bytes(input.result_digest.as_bytes());
        binding.write_tag(match input.role {
            ProofGateRole::Authorization => "authorization",
            ProofGateRole::Integrity => "integrity",
        });
        binding.write_bytes(subject.digest(Domain::Value).as_bytes());
        binding.write_bytes(extent.digest(Domain::Value).as_bytes());
        if let Some(request) = input.publication_request {
            binding.write_tag("brix.world.proof-gate.publication-request@1");
            binding.write_bytes(request.as_bytes());
        }

        Self {
            program: artifact(PROGRAM_KIND, program.finish()),
            binding: artifact(BINDING_KIND, binding.finish()),
        }
    }

    fn context(&self) -> Result<ContextModelV2, PreviewError> {
        let dimension = "brix.world.transition";
        ContextModelV2::new(
            ContextDimensionsV2 {
                parent: None,
                program: Some(self.program.0.clone()),
                world: Some(self.binding.0.clone()),
                namespace: dimension.into(),
                tenant: dimension.into(),
                principal: dimension.into(),
                capability_view: dimension.into(),
                scenario_mode: ScenarioModeV2::Production,
                branch: None,
                valid_time_start: 0,
                valid_time_end: u64::MAX,
                transaction_time: None,
                correction_time: None,
                simulation_time: None,
                observation_profile: dimension.into(),
                redaction_profile: dimension.into(),
                kernel_profile: GATE_PROFILE_V1.into(),
                regime_profile: PROOF_REGIME_PROFILE_V1.into(),
                axiom_profile: NO_AXIOMS_PROFILE_V1.into(),
                validity_start: 0,
                validity_end: u64::MAX,
                step_budget: CONTEXT_STEPS,
                depth_budget: CONTEXT_DEPTH,
            },
            vec![],
        )
        .map_err(|_| PreviewError::InvalidRecord)
    }
}

impl ContextResolverV2 for GateArtifacts {
    fn context_bytes(&self, _: &ContextId) -> Option<Vec<u8>> {
        None
    }

    fn artifact_bytes(&self, reference: &ArtifactRefV2) -> Option<Vec<u8>> {
        [&self.program, &self.binding]
            .into_iter()
            .find(|(artifact, _)| artifact == reference)
            .map(|(_, bytes)| bytes.clone())
    }
}

fn artifact(kind: &str, bytes: Vec<u8>) -> (ArtifactRefV2, Vec<u8>) {
    (
        ArtifactRefV2 {
            kind: kind.into(),
            digest: Digest::of(Domain::Value, &bytes),
        },
        bytes,
    )
}
