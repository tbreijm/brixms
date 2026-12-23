//! Categorical operations over the Beta 1 frozen F1 types.
//!
//! * [`pattern`]: the catalogue, pattern admission and normalization;
//! * [`match_search`]: the typed symbolic [`Instance`], the deterministic
//!   matcher ([`find`]) and verified scans ([`scan_at`]);
//! * [`template`]: template admission and instantiation of concrete
//!   [`Rule2`](super::transition_contract::Rule2) values;
//! * [`dpo`]: the pure row fragment of DPO (complement, gluing, dangling,
//!   identification) and sequential independence.
//! * [`chase`]: bounded constraint checking and deterministic replay for a
//!   pinned, arrow-free world. Replay takes the expected goal separately from
//!   the proposed log and proves nothing about publication.

pub mod chase;
pub mod compose;
pub mod delta;
pub mod dpo;
pub mod execute;
pub mod final_goal;
pub mod independence;
pub mod match_search;
pub mod migrate_chase;
pub mod migrate_constraints;
pub mod migration;
pub mod morphism;
pub mod pattern;
pub mod pi;
pub mod plot;
mod refutation;
pub mod sigma;
pub mod template;
pub mod template_plot;
mod witness;

pub use compose::{compose_sequence, Composition, Guard};
pub use dpo::{apply_rule2, DpoRefusal, DpoStage};
pub use independence::{
    independent, independent_checked, independent_rows, prove_independence, qualify_sequence,
    verify_independence_proof, verify_sequence_proof, IndependenceProof, SequenceProof,
    SequenceVerdict,
};
pub use match_search::{
    find, find_ordered, scan_at, verify_match, Instance, JoinOrder, PinnedStore, VerifiedInstance,
};
pub use pattern::{check_pattern, Catalogue, CheckedPattern, RESERVED_PREFIX};
pub use template::{check_template, instantiate, instantiate_detailed, CheckedTemplate};
