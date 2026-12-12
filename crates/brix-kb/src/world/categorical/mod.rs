//! Lane M0: homomorphism matcher and concrete DPO checks over the Beta 1
//! frozen F1 types.
//!
//! * [`pattern`]: the catalogue, pattern admission and normalization;
//! * [`match_search`]: the typed symbolic [`Instance`], the deterministic
//!   matcher ([`find`]) and verified scans ([`scan_at`]);
//! * [`template`]: template admission and instantiation of concrete
//!   [`Rule2`](super::transition_contract::Rule2) values;
//! * [`dpo`]: the pure row fragment of DPO (complement, gluing, dangling,
//!   identification) and sequential independence.

pub mod dpo;
pub mod match_search;
pub mod pattern;
pub mod template;

pub use dpo::{apply_rule2, independent, independent_rows, DpoRefusal, DpoStage};
pub use match_search::{
    find, find_ordered, scan_at, verify_match, Instance, JoinOrder, PinnedStore, VerifiedInstance,
};
pub use pattern::{check_pattern, Catalogue, CheckedPattern, RESERVED_PREFIX};
pub use template::{check_template, instantiate, instantiate_detailed, CheckedTemplate};
