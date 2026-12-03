# Alpha 10 release contract

Candidate scope, 2026-11-28. Base: alpha.9
`02e95637638cd93592810c30e80ae2a88f251c37`. This contract implements the core
of the [Studio delivery plan](../docs/planning/alpha10-studio-plan.md).
Publishing a release remains separate from local build and qualification.

## Optional equality joins

```brix
config Confirmation = ConfirmedRun(Str) | NoConfirmation
rel input subjects: { id: Str } key id
rel input runs: { id: Str, subject: Str, run: Str } key id
rel derived confirmed = select { id: s.id, run: ConfirmedRun(r.run) }
  from s in subjects optional r in runs on r.subject == s.id
  otherwise { id: s.id, run: NoConfirmation }
```

The initial profile admits exactly one left source and one optional right
source. The predicate is a conjunction of indexed, typed field equalities
between those sources. It does not combine an optional clause with `where`,
`not exists`, grouping, or more source bindings in the same query. Compose
derived relations for those operations.

For each left row, one or more matches evaluate the first projection for each
matching pair; zero matches evaluate `otherwise` once. Both projections must
have the same field names and resolved field types. The fallback can refer
only to the left binding. The result has set semantics and preserves multiple
independent supports. Retracting the final right match restores the fallback;
removing the left row removes its outputs. The author supplies typed absence
using existing values or nominal sums; there is no implicit null value or
arbitrary first-match selection.

The surface lowers to existing equality join, anti-join, projection and distinct
union operators. Authorization applies to both input closures before testing
presence. A right match in another tenant cannot suppress authorized absence.
Existing work and storage limits still apply atomically.

Acceptance: A10-3/1–4 in the delivery plan, parser and refusal cases in
`brix-syntax/tests/optional_join.rs`, lifecycle and persistence cases in
`brix-kb/tests/world_optional_join.rs`, scoped reads in `world_scoped_query.rs`,
and the Studio-shaped prefix equivalence fixture in
`world_optional_join_studio.rs`. The latter checks candidate, value, coverage
and contributing input facts for belief, harmony and lift-goal patterns; it is
not a claim that every full downstream model has been rewritten and verified.

Projection admission supports resolved scalar fields, literals, existing
constructors, scalar operators, matches and nonrecursive first-order helpers
whose arguments and result agree with their declarations. Unsupported higher
order expressions and recursive helpers in optional projections fail admission;
this does not change the helper profile for existing ordinary relations.
Pattern payloads have lexical scope, including when they shadow row aliases;
qualified patterns must belong to the scrutinee's nominal sum. Helper result
schemas use the existing annotation-based inference; add parameter or return
annotations where that inference cannot resolve a helper's result.

## Composite absence and filtered zero counts

`not exists` admits a conjunction of correlated typed equalities. All
components match the same right row; independent partial matches do not
suppress absence. Multiple complete supports suppress the left output until
their final removal. Existing single-equality programs retain their lowering.

`count_or_zero()` admits child-local filters alongside its one parent-child
equality. The parent remains an input relation correlated by its complete
single-field key, with grouping by that key and projections of the key and
count. Filtered-out children leave the parent at zero. Predicates depending
on the outer parent beyond that equality are rejected in this profile.
The additional filter uses the existing Filter and ParentCount operators.

Acceptance: A10-2/1–3, `world_composite_absence.rs` and
`world_filtered_zero_count.rs`, together with existing absence, count,
scoped-read and cold-restore regression cases.

## Commit cost diagnostics

`WorldSession::last_commit_profile` carries an observational
`CommitCostProfileV1` for a fresh network-backed commit. The CLI exposes it via
`brix world batch --profile --json DIR BATCH`, the server accepts a Boolean
`profile` parameter on `world.batch`, and Python accepts the keyword-only
`world_batch(..., profile=True)`.

`cost_profile` uses schema `brix.world.cost-profile@1` and records direct work
and fanout by operator, delta counts and producer attribution for every named
output, inclusive/shared work, and constant-time current output-row counts.
Zero-output filters are included even when their delta count is zero. Shared
work means structural overlap among reported outputs, including idle consumers;
it does not prove every consumer executed. Inclusive work overlaps views and
must not be summed as exclusive work. Total
derivation support counts remain unavailable. `commit_metrics` reports existing
phase timing and whole-commit state I/O; it does not assign physical bytes to
views.

The metadata walk is bounded. Exceeding attribution limits reports an unavailable
reason rather than failing the semantic commit or implying that a partial sum
is complete. The profiler does not scan retained tuples. On idempotent replay,
the CLI/server profile fields are null because no new work was performed;
legacy responses omit them when profiling was not requested. The Rust session
retains its last actual commit observation across a cached replay.

Diagnostics do not enter manifests, receipts, evidence or revision identities.
Acceptance: A10-1/1–2 and the runtime, CLI and Python `world_cost_profile` tests.

## Compatibility and conflicts

Existing source without the optional clause retains its old debug representation,
which participates in exported relation interface identity. Old lowering and
persisted value encodings remain in use. No frozen artifact is regenerated.
Optional programs bind both projections and the predicate into their new
program identities and use new worlds when the program changes.

Conflicting values for the same candidate and entity still refuse the complete
batch. Same-value independent supports remain valid. Alpha.10 adds no contested
policy or secondary uniqueness declaration. The
[conflict ruling](../docs/planning/alpha10-conflicts.md) distinguishes composite
primary-key slot identity from secondary uniqueness on stable placement IDs.

Named queries over decisions, failed-proposal condition evidence, in-place
program evolution, visibility labels, bounded recursive relations, range joins,
string concatenation/order, lighter durability and list-valued relation fields
remain outside this candidate scope. Their existing refusals and guarantees
remain explicit.

## Measurement and qualification

The pinned full Studio fixture and the small pair probe serve different purposes.
The capture scripts preserve source identity, commands, raw outputs, build
logs and lockfile/binary fingerprints. Optional model rewrites happen only in
scratch snapshots, never in the artist's checkout.

The proposed full-model pass remains a median rebuild of at most 15 seconds and
at most 300 decimal MB for 300 songs with common progressions. Record misses
explicitly. Fewer authored helper views do not establish lower operator count,
storage or latency. A load-only gain cannot substitute for usable bounded reads.

Before a release, require workspace tests and doctests, formatting, Clippy with
warnings denied, canonical cross-checks, trusted-core and semantic-law gates,
CLI/Python coverage, fresh-process legacy verification and the affected scale
tests. Record the tested source state and remaining qualification limits in
the release notes. Do not call a local candidate a published release.
