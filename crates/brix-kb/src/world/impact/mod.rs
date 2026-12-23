//! Beta 1 lane I: verified dependencies, impact and proof transport (F6).
//!
//! * [`delta`]: exact row deltas between two pinned (or candidate) points and
//!   the verified edge replay that yields the intermediate maps;
//! * [`classify`]: dependency records ([`classify::Deps`]), the trusted
//!   extraction harness ([`classify::ClaimEvaluator`]) and the stability rule;
//! * [`transport`]: claim inventories, per-key impact, edge reports and
//!   `recheck_at`.
//!
//! Nothing here trusts a retained dependency record, an index or a provider
//! inventory: every positive statement is re-derived from the pinned rows by a
//! registered evaluator, and every failure to verify is a named `Unknown`.

pub mod classify;
pub mod decision;
pub mod delta;
pub(crate) mod eligibility;
pub mod standing;
pub mod transport;
