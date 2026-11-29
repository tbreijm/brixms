# Alpha 10 candidate

Local development candidate, 2026-11-28. The workspace and Python package
versions are `0.1.0-alpha.10` and `0.1.0a10`. No tag or hosted release is
created by this build.

## Implemented

- Optional equality joins with an explicit typed fallback projection, multiple
  right matches, set semantics, support maintenance and scoped reads. The
  supported profile and syntax are in [ADR-0049](../../spec/adr/ADR-0049_Optional_Equality_Joins.md).
- Composite correlated absence. Each complete equality tuple must match one
  right row; partial matches across different rows do not suppress absence.
- Child-local filters for `count_or_zero()`, preserving parents at zero after
  their final eligible child disappears.
- Bounded observational operator/view cost profiles, exposed by Rust and by
  `world batch --profile`, `world.batch` and Python's keyword-only
  `world_batch(..., profile=True)`. Shared work is explicit; output cardinality
  uses existing index lengths. Views that perform work but emit no rows are
  included. Per-view physical retained bytes and total
  support counts are unavailable.
- Continued acceptance of alpha.9 audit/runtime profiles after the version
  bump, alongside frozen alpha.8 profiles. Existing source without the optional
  clause retains its old exported-query debug identity.
- An independent audit resolver repair for grouped producers reused by unary
  consumer views. A tiny reproducer failed before the repair and passes after
  it. The original alpha.9 verifier also exhibits the defect. The repair stops
  producer-identity lookup at an intervening named relation; it does not change
  production state, canonical values or receipts. The separate production
  resolver for ordered collection identity is outside this repair.

## Studio results

Three Studio-shaped ledger fixtures preserve candidate, value and contributing
input facts for belief, harmony plans and lift goals after each edit, including
uncovered entities, confirmation changes and retractions. All 16 original
positive model tests pass against a scratch rewrite of the full pinned Studio
model. The artist's source checkout is unchanged.

Five repetitions of the full 300-song, 38,040-fact common-progression fixture
report a median rebuild of 78.7 seconds and 868 decimal MB, compared with
86.4 seconds and 873 MB on the alpha.9 capture. Power, caches and competing
work were uncontrolled; this is not a controlled speedup claim. The proposed
15-second/300-MB Studio budget is missed. Pair maintenance remains quadratic.
The [report and raw records](../performance/alpha10-studio.md) retain all runs.
Those benchmark binaries precede the final legacy-profile allowlist,
independent-verifier repairs and all-output cost reporting; their recorded
hashes identify the measured code.

## Scope retained for later work

Atomic refusal remains the default for conflicting values of one candidate
and entity. Secondary uniqueness and a contested result policy are not added;
the [conflict ruling](alpha10-conflicts.md) explains why a composite slot key
differs from rejecting collisions between stable placement IDs.

Named queries over decisions, failed-guard explanations, changed-program
rebuild tooling, general bounded graph operations, range joins, string order
or concatenation, visibility labels, lighter durability, explicit retention of
unread inputs and list-valued relation fields remain deferred.

## Qualification

The [candidate contract](../../spec/Alpha10_Release_Contract.md) names the
acceptance points. Focused optional-join, composite-absence, filtered-count,
profiling, rollback, self-join, schema-admission and scope tests pass. The Python
SDK suite passes all 45 tests. Canonical cross-checks reproduce all 69 vectors;
the semantic-law and trusted-core dependency checks pass.

The clean final workspace run passed 2,300 unit/integration tests and all 13
doctests. It excluded only `collect_size_5000` beyond the 28 existing ignored
cases. That complete 5,000-child lifecycle passed separately in debug
(1,341.495 seconds) and release (308.02 seconds), including fresh-process
checks, overflow refusal, replacement, retraction and reinsertion. The final
metadata cap and zero-output regressions also pass. Workspace Clippy with
warnings denied, formatting and whitespace checks pass.

The final release binary opens and independently audits a world produced by
the pinned alpha.9 runtime, preserving its program, HEAD and genesis bytes;
the [record](../performance/raw/alpha10-legacy-compat.json) includes binary and
preserved-file fingerprints. The SDK suite was also run against that release
binary, not just a debug build.

The initial full run caught a version assertion and missing explicit alpha.9
allowlist entry after the release bump; both are repaired. One follow-up run
exhausted available disk space and is not qualification evidence. The debug
cache was cleared before the clean successful rerun. Only generated artifacts
from this build were removed.

The full thirty-run alpha.9 8k/80k/800k matrix and the 28 ignored cases were
not repeated here. This is functional qualification of a local candidate,
not a published release or a claim to meet the Studio performance budget.

## Local build workflow follow-up

The disk audit after candidate checkpoint `3a226235` found 79 GiB of allocated
space in the old default debug cache: 42 GiB incremental data and 36 GiB
dependencies/test binaries. Milestone caches were also retained alongside
release packages and a separate Git checkout. Those saved sources and artifacts
must survive compiler-cache cleanup.

Routine development/tests now use line-table debug information without
incremental data. The local Cargo wrapper, test runner and Studio capture reuse
one cache across Git worktrees, respecting explicit overrides. Cooperating
builds serialize, and each benchmark retains its own executable snapshot.
Full variable debugging has a separate opt-in profile. Profile-specific,
previewable cleanup is documented in [CONTRIBUTING](../../CONTRIBUTING.md).

Follow-up validation passed 25 Python checks, 43 focused `brix-canon` tests and
its doctest phase, formatting, a fully reused repeat Cargo check, and two real
Cargo builds proving an earlier captured executable survives cache replacement.
The full Rust qualification above predates this workflow change; it was not
repeated. The saved candidate binary and source archive still identify the
original checkpoint.
