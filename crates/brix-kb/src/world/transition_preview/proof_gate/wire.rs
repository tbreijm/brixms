//! F4 wire shapes shared by kernel and decision gates: the exact gate binding,
//! the judged locus, the two evidence variants and `GateReport2`.
use super::ProofGateRole;
use crate::world::transition_contract::{Ref, WorldIds};
use crate::world::transition_preview::publication::digest_json;
use crate::world::transition_preview::{Base, RowId};
use brix_canon::Digest;
use serde::{Deserialize, Serialize};

pub use super::kernel::ProofGatePolarity as Polarity;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    Add,
    Remove,
    Update,
}
impl Change {
    pub fn label(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Remove => "remove",
            Self::Update => "update",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trigger {
    pub relation: String,
    pub change: Change,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Site {
    Step { index: u32 },
    Net,
    Finish,
}
impl Site {
    pub fn tag(&self) -> String {
        match self {
            Self::Step { index } => format!("step:{index}"),
            Self::Net => "net".into(),
            Self::Finish => "finish".into(),
        }
    }
}

/// Which world a judgment read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Parent,
    Result,
}

/// The exact world one gate judgment was made in (`GateReport2.judged_at`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Locus {
    pub side: Side,
    pub parent: Base,
    #[serde(with = "digest_json")]
    pub rows: Digest,
}

/// `brix.world.gate-binding@1`: exactly the F4 fields, nothing else.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateBinding {
    pub ids: WorldIds,
    pub parent: Base,
    #[serde(with = "digest_json")]
    pub request: Digest,
    pub site: Site,
    #[serde(with = "digest_json")]
    pub site_before: Digest,
    #[serde(with = "digest_json")]
    pub site_after: Digest,
    #[serde(with = "digest_json")]
    pub unit_result: Digest,
    pub action: Option<Trigger>,
    pub subject: Option<RowId>,
    pub gate: String,
    pub role: ProofGateRole,
    #[serde(with = "digest_json")]
    pub gate_program: Digest,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KernelProof {
    #[serde(with = "digest_json")]
    pub binding: Digest,
    pub context: Ref,
    #[serde(with = "digest_json")]
    pub context_id: Digest,
    #[serde(with = "digest_json")]
    pub proposition_id: Digest,
    pub polarity: Polarity,
    /// `Some("proven")` only for a positive proof; a dual has no grade.
    pub grade: Option<String>,
    pub trusted_components: Vec<String>,
    pub term_hex: String,
    #[serde(with = "digest_json")]
    pub verifier: Digest,
    #[serde(with = "digest_json")]
    pub certificate: Digest,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionProof {
    #[serde(with = "digest_json")]
    pub binding: Digest,
    #[serde(with = "digest_json")]
    pub expected_program: Digest,
    pub inputs: Ref,
    pub bundle: Ref,
    #[serde(with = "digest_json")]
    pub decision_context: Digest,
    pub candidate: String,
    pub allowed: bool,
    #[serde(with = "digest_json")]
    pub receipt: Digest,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GateEvidence {
    Decision { proof: DecisionProof },
    Kernel { proof: KernelProof },
}

/// Footprint of everything the judgment read, including empty extents.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reads {
    #[serde(with = "digest_json")]
    pub footprint: Digest,
    pub extents: u64,
    pub lookups: u64,
}

/// Retained exact bytes of a decision gate's input shard and audit bundle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionBlobs {
    pub inputs_hex: String,
    pub bundle_hex: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateReport2 {
    pub target: GateBinding,
    pub judged_at: Locus,
    pub reads: Reads,
    pub evidence: GateEvidence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blobs: Option<DecisionBlobs>,
}

impl GateReport2 {
    /// Positive and checked: kernel `Holds` or an audited `allowed` decision.
    pub fn is_positive(&self) -> bool {
        match &self.evidence {
            GateEvidence::Kernel { proof } => proof.polarity == Polarity::Holds,
            GateEvidence::Decision { proof } => proof.allowed,
        }
    }
}
