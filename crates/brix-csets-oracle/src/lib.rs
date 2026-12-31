//! `brix-csets-oracle`: the independent reference implementation for the
//! Beta 1 categorical-sets contract (F0/F1).
//!
//! Independence rules: this crate uses `brix-canon` for the digest primitive,
//! and the public finite-decision bundle checker of `brix-lower` to qualify
//! retained decision evidence, as contract F8 allows. It has its own JSON
//! parser and canonical writer
//! ([`json`]), its own DTOs and codec ([`model`]), its own Cartesian
//! matcher ([`matcher`]), set-theoretic DPO ([`dpo`]) and positive TGD chase
//! ([`chase`]). Nothing is shared with `brix-kb`; the comparison tests live
//! on the `brix-kb` side.

pub mod chase;
pub mod decision_deps;
pub mod delta;
pub mod dpo;
pub mod equality;
pub mod fixture;
pub mod gate;
pub mod goal;
pub mod impact;
pub mod iso;
pub mod json;
pub mod matcher;
pub mod migrate;
pub mod model;
pub mod morphism;
pub mod pi;
pub mod plan;
pub mod policy;
mod record;
pub mod sigma;
