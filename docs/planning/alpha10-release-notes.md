# Alpha 10 release notes

Release version: `0.1.0-alpha.10` (Python package `0.1.0a10`), qualified
2026-11-30. The release tag is `v0.1.0-alpha.10`; the release workflow builds,
smoke-tests and publishes macOS Apple Silicon and Linux x86_64 archives after
the tagged commit passes formatting, Clippy and the workspace test gate.

The sections below retain the original candidate measurements and successive
qualification checkpoints. The final performance checkpoint records the passing
pinned Studio workload; earlier budget misses remain historical evidence.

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
- Staged world evaluation reuses one guarded evaluator stack per batch and one
  immutable binding environment per projected row. Scheduler queue accounting
  is incremental; named-output delta retention follows actual decision
  subscribers. Per-expression limits and observable output indexes are retained.
- Explicit compact physical storage for new worlds, using compressed node
  blocks and compact derived indexes. Default writes remain V1. Canonical node
  bytes and revision identities are unchanged for the same program; V2 packs
  require a compatible reader. See [ADR-0050](../../spec/adr/ADR-0050_Compact_Physical_Packs.md).

## Studio results

The initial optional-only measurements below are preserved as historical
evidence. The [performance follow-up](../performance/alpha10-studio-followup.md)
records the later model rewrites, explicit compact-storage mode and all three
measurement stages.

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
one cache per canonical workspace root, respecting explicit overrides. Compiled
outputs are isolated between worktrees; registry downloads remain shared. Cooperating
builds serialize, and each benchmark retains its own executable snapshot.
Full variable debugging has a separate opt-in profile. Profile-specific,
previewable cleanup is documented in [CONTRIBUTING](../../CONTRIBUTING.md).

Follow-up validation passed 25 Python checks, 43 focused `brix-canon` tests and
its doctest phase, formatting, a fully reused repeat Cargo check, and two real
Cargo builds proving an earlier captured executable survives cache replacement.
The full Rust qualification above predates this workflow change; it was not
repeated. The saved candidate binary and source archive still identify the
original checkpoint.

## Adversarial review follow-up

Review target: `f6da6ec`, compared with alpha.9 `02e9563`. Luna cross-reviewed
join/count maintenance and profiling; Astra reviewed scoped input closures,
independent audit ownership and projection type admission. No new scoped
authorization bypass, support-maintenance error or false successful independent
audit was demonstrated. Source review is not exhaustive proof.

Five concrete findings were corrected:

- Optional projections rejected valid record fields from sum-pattern payloads
  as unknown relation aliases. Projection checks now use their lexical type
  checker, and rebinding a row alias clears its stale flattened field types.
  Regression cases assert the resulting schema and hand-calculated outputs
  through missing, matched and missing states against the independent evaluator.
- Qualified patterns from a different nominal sum could pass initialization
  and fail later on valid input. Admission now checks the pattern's nominal
  owner, including a positive control with identically named constructors.
- Human `world batch --profile` omitted the advertised whole-commit I/O
  metrics. Both output modes now use the same metrics serializer; cached
  replays do not claim fresh observations.
- The Studio summary omitted captured edit latency. It now reports the median
  and range of the five per-run commit medians, without treating them as read
  latency or controlled performance evidence. Existing raw captures are intact.
- Python tests could choose a stale per-worktree binary or skip despite a
  completed shared-cache build. Their default lookup now follows the shared
  cache policy, explicit `BRIX_BIN` wins, and a missing explicit binary fails.

The saved candidate binary reproduces both original projection admission
defects. Historical qualification artifacts remain unchanged; the reviewed
build is a separate candidate. Existing performance-budget misses and the
previously listed unrun scale matrix remain open.

After the projection fixes, the workspace gate passed 2,304 unit/integration
tests and all 13 doctests, with the same 28 ignored tests and separately
qualified `collect_size_5000` excluded. The subsequent CLI reporting fix passed
both profiling integration tests. Final formatting, workspace Clippy with
warnings denied, all 27 script checks and all 50 SDK tests pass; the SDK suite
was repeated against the saved reviewed release binary. That binary also
restores and independently verifies the pinned alpha.9 world, preserving its
program, HEAD and genesis checksums.

All 16 positive pinned Studio model tests and the 11 unchanged boundary probes
pass in independent scratch. The initial complete boundary run failed only
B6/B7, whose assertions require composite absence and filtered zero counts to
remain unsupported. Those two obsolete assertions were explicitly excluded
from the boundary rerun; their new functionality is covered by the workspace
acceptance tests. The original Studio checkout was not modified. Neither the
large scale matrix nor `collect_size_5000` was repeated during this review.

## Performance implementation checkpoint, 2026-11-30

The runtime removes repeated evaluator-thread creation, shares immutable row
bindings across projected fields, maintains the weighted queue count directly,
and retains output delta vectors only for decision subscribers. The pinned
Studio rewrite attaches song ordinals before pair expansion and factors
signature witnesses out of motif-neighbor joins. All signature-bearing public
rows remain maintained. The [adoption patch](../performance/alpha10-studio-adoption.patch)
targets the pinned Studio source; building it requires this alpha.10 dependency
and a fresh world. The artist's checkout was not changed.

Compact storage is explicit and limited to revision zero. Mixed V1/V2 readers,
read-only opening, missing-index repair, malformed framing, corruption after
cache warming, larger nodes and all five GC crash boundaries are covered.
The same factored program preserves all 28 program, HEAD and revision files
byte for byte after the runtime and physical-storage changes.

Final validation passed 2,329 workspace tests and all 13 doctests, formatting,
workspace Clippy with warnings denied, all 34 script tests and all 51 Python
SDK tests against the saved release binary. The separate 5,000-child lifecycle
passed in release in 364.15 seconds, including fresh-process audits and replay
after every accepted or rejected batch. All 16 positive full Studio model tests
pass with the rewrites and compact storage. The saved binary restores and
independently audits the pinned alpha.9 world, preserving its program, HEAD and
genesis bytes, and restores and verifies the full 300-song compact world.
The canonical cross-check reproduces all 69 frozen vectors; trusted-core and
semantic-law checks pass.

Storage reaches 282.93 decimal MB after the fixed twenty edits, with all
revision history retained and no GC. Earlier five-run compact builds recorded
14.04-second and 15.22-second medians. The latest allocation changes measured
18.27 seconds on a host the user confirmed was running other work. All raw
captures remain available. A subsequent requested rerun of the same saved
executable passed both budgets: five common-progression runs have a median of
13.57 seconds (range 13.46–13.84) and all use 282.93 MB; five sparse-progression
runs have a median of 5.34 seconds and all use 135.47 MB. This completes the
timing reproduction for the pinned full workload under the recorded conditions;
these figures do not establish a causal speedup or regression.

The 28 existing ignored tests and full thirty-run alpha.9 scale matrix remain
unrepeated. The older debug 5,000-child qualification is historical; this
checkpoint repeated that lifecycle in release. Source, measured executables,
adoption patch and verification logs are saved separately from compiler caches.
