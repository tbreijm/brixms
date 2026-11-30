# Alpha 10 studio delivery plan

**Performance implementation checkpoint, 2026-11-30.** Planned 2026-11-26. Base: alpha.9 source
`02e95637638cd93592810c30e80ae2a88f251c37`. Target: a release that makes the
Sweet Tea projection cheaper to maintain and simpler to express, while retaining
atomic writes, replayable evidence and host-authorized reads. The delivery
ledger records implemented scope; performance targets remain separate gates.

## Evidence and priorities

The downstream report is `docs/brix-boundaries.md` in Sweet Tea Studio's music
model checkout (`/Users/tonyreijm/Projects/sweet-tea-studio-model`, HEAD
`3a9ff30f98a6f3512c748f290e8facbebc112695`). Its B1–B13 reproductions are in
`crates/model/tests/boundaries.rs`. The checkout also has model changes outside
that commit; any performance reproduction must capture the actual source diff
and lockfile rather than assuming HEAD describes the measured model.

The report's 2026-11-26 release-build measurements use an Apple M1 Pro with
16 GB RAM and macOS 15.6.1. At 300 songs and 38,040 facts, the few-shared-
progression case retains 897 song pairs, loads in 11.2 seconds and uses 217 MB.
The common-progression case retains 111,011 pairs, loads in 63.1 seconds and
uses 873 MB. These are single downstream runs, not an alpha.10 comparison.
The reported rebuild budget is 15 seconds and 300 MB. Keep its units and disk
accounting explicit when reproducing it.

The first objective is to identify and remove unnecessary maintained work.
Enumerating all pairs still costs at least the size of the answer. Moving pairs
to named queries trades persistent maintenance for bounded read work; it does
not make a quadratic answer linear. Measure load, edits and reads together.

## Proposed release scope

Deliver in small reviewed slices. Estimates are relative engineering scope,
not calendar commitments. Freeze the final alpha.10 feature set after the first
measurement and semantics checkpoint; do not make all fifteen requests release
blockers.

| Slice | Priority and size | Deliverable | Dependency |
| --- | --- | --- | --- |
| A10-0 | Start now, small | Reproducible synthetic pair-cost comparison and downstream baseline capture | Exact alpha.9 baseline |
| A10-1 | Required, medium | Bounded operational diagnostics by operator and maintained view; measured cost reduction on the dominant view | A10-0 attribution design |
| A10-2 | Conditional, medium | Composite indexed absence and filtered zero counts, removing intermediate views for B6/B7 | Operator admission and index semantics review |
| A10-3 | Required, medium to large | Optional equality joins for the supported schema profile | Missing-value, multiplicity and witness ADR |
| A10-4 | Early design checkpoint, medium to large | Declared non-key uniqueness and an explicit ruling on per-entity conflict handling | Constraint scope and versioned conflict-policy ADR |
| A10-5 | Conditional feature, medium to large | Named queries over decisions recomputed from authorized inputs, lifting B12 | Scope/decision profile and bounded read evaluation |
| A10-6 | Follow-on, medium | Explain failed proposal conditions with actual observed values and dependencies, lifting B10 | Bounded explanation/evidence design |
| A10-7 | Follow-on, medium | Explicit verified rebuild into a new world for a changed program, addressing B11 ergonomics | Source/destination and cutover contract |

Required release floor: A10-0/1/3, the A10-4 design decision, and final
qualification. At the checkpoint, admit optional joins with complete lifecycle
coverage or explicitly re-scope the release as diagnostics and performance work;
do not describe that narrower release as meeting the Studio language target.
A10-2 is a useful independent slice where its semantics are settled, rather
than a prerequisite for every other task. A10-4 implementation and A10-5/6/7
enter only with their own accepted semantics and a bounded implementation.

## Acceptance points

### A10-0 and A10-1 measure and reduce maintained work

1. **A10-0/1:** A deterministic public synthetic workload accepts song count
   and progression-pool size, runs equivalent input loads with and without the
   pair view, checks expected cardinalities, and emits machine-readable results.
   Use tiny cases for correctness; the synthetic fixture is not the complete
   Studio model and does not establish its 15-second budget.
2. **A10-0/2:** Capture the full downstream synthetic model with few and common
   progressions, pairs maintained and on demand where admitted, at the same
   fact counts and commit history. Pin source, diff, lockfile, binary, command,
   machine and repetition count. Keep raw records and failures. Compare at
   least five repetitions by median and range before claiming improvement.
3. **A10-1/1:** Expose operator IDs and kinds, relation attribution, work,
   matches, deltas and output/support counts. Clearly distinguish inclusive
   producer cost from exclusive operator cost; shared dependencies must not be
   summed twice. Expensive state walks are explicit bounded diagnostics, never
   hidden scans on each commit.
4. **A10-1/2:** Distinguish retained logical world bytes, shared state, physical
   bytes written during a commit and filesystem allocation. Shared objects
   cannot honestly be assigned as exclusive bytes to each view. Report shared
   or unattributed bytes and reconcile totals; do not label revision-log bytes
   as total world size. Diagnostics never enter semantic digests or receipts.
5. **A10-1/3:** Use attribution to choose a specific optimization or move an
   eligible pair query on demand. Verify identical answers at a pinned revision
   against the maintained version, including update and retraction. Publish
   the change in load, retained bytes, commit latency and read cost. Declare
   success against the Studio budget only for its reproduced full workload.
6. **A10-1/4:** The proposed Studio performance pass requires the full 300-song
   common-progression model, identical answers and a fixed edit history, with
   median rebuild at most 15 seconds and disk at most 300 MB. Record each missed
   target explicitly. Before optimizing, fix the disk accounting and, if pairs
   move on demand, a numerical latency/work budget for a representative lookup
   and its page size. Publish read amplification against maintained lookup;
   a load-only win cannot qualify an unusable read path.

Existing hooks are `NetworkDeltaReport::diagnostics` in
`crates/brix-kb/src/world/network.rs`, `CommitProfile` and
`WorldSession::last_commit_profile` in `world/session.rs`, and state-store I/O
counters. Internal diagnostics already include work by operator, deltas by
relation and join fanout; the session's commit profile publishes aggregate
totals. Mapping these counters to maintained-view cost and shared storage is
additional work.
`measure_retained_bytes` covers revision records only.

### A10-2 absence and zero counts

1. **A10-2/1:** Admit indexed equality over an ordered tuple of fields for
   `not exists`. Check full composite keys; two rows matching only separate
   key components must not count as a match. Preserve absence until the first
   complete match, and restore it after the last complete support retracts.
2. **A10-2/2:** Allow bounded child-local filters alongside the correlated
   parent equality for `count_or_zero()`. Keep parents with no qualifying
   children at zero. Updates that change filter truth, duplicate supports,
   child reparenting and parent deletion agree with independent recomputation.
3. **A10-2/3:** Cover insertion permutations, replacement, chunking, refusal
   atomicity, cold reopen, audit/oracle and scoped execution. Existing admitted
   single-key programs retain their identities and results.

The principal admission restrictions are in
`crates/brix-lower/src/relation_dag.rs`. Review `AntiJoin` and `ParentCount`
runtime indexes and the independent oracle before assuming that wider syntax
alone implements these cases.

### A10-3 optional joins

1. **A10-3/1:** Ratify a typed absence representation before syntax or encoding
   changes. Define zero matches and multiple matches explicitly. Recommended
   relational semantics: one typed missing row for zero right matches and one
   present row per right match. A narrower unique-right-hand-side profile must
   validate the declared key; it must never silently select a first row.
2. **A10-3/2:** For general multiplicity, verify `0 → 1 → 2 → 1 → 0` right matches, duplicate supports,
   last-witness retraction, left removal, right-key changes and same-batch
   replacement against independent recomputation and cold reopen. For a unique
   right-hand-side profile, instead verify link-time or atomic admission refusal
   of duplicates and prove that the profile can express the Studio fixtures.
3. **A10-3/3:** Authorize input rows before testing presence. A match that exists
   only outside the authorized partition cannot suppress the missing row.
   Account fanout against resource limits and retain atomic overflow refusal.
4. **A10-3/4:** Shadow-run the alpha.9 workaround and optional-join rewrites of
   Studio's belief, harmony-plan and lift-goal decisions over identical synthetic
   ledger prefixes. Assert equal entity coverage, candidate, status, value and
   referenced supporting input facts after every edit. Program and derivation
   hashes may differ. Record removed maintained helper views, work and bytes.
   Start with `content.brix`, `music.brix` and `crates/model/tests/model.rs` in
   the downstream model checkout; retain its current code as the comparison.

### A10-4 uniqueness and conflicting proposals

1. **A10-4/1:** Make a concrete schema proposal for uniqueness on non-key input
   fields, including composite fields. Validate final batch state atomically;
   key swaps within a batch must not fail because of transient operation order.
   A refusal identifies the relation, declared constraint and conflicting keys
   without publishing unrelated writes. Validate reopen and authoritative replay.
2. **A10-4/2:** Decide whether alpha.10 adds an opt-in contested entity result.
   Preserve alpha.9 refusal as the default. Define competing values within one
   candidate, priority against other candidates, and how downstream relations
   observe contested entities. Never choose a value by insertion order.
3. **A10-4/3:** Before admitting a new policy, version its identity and persisted
   decision/evidence representation, extend independent verification, and test
   final support multisets across permutations and chunk boundaries. Remove
   the conflict by retraction and demonstrate deterministic recovery. A conflict
   resolved within the same batch cannot leave a transient contested result.

Uniqueness can prevent declared input conflicts. It cannot prove that an
arbitrary derived join produces one value per candidate. The current single-value
candidate invariant is enforced in `world/network.rs`; existing refusal tests
in `world_p6_core.rs` and `r0_chunked_persist.rs` remain required.

### A10-5 named queries over decisions

1. **A10-5/1:** Traverse the complete input/derived/decision dependency closure
   and admit a declared scope profile. Recompute decisions from authorized base
   rows in the ephemeral read network; never filter globally settled winners
   afterward and call them tenant-local decisions.
2. **A10-5/2:** Cover priorities, negative dependencies, decisions feeding
   decisions, unrelated unselected branches and cross-tenant candidate rows.
   Unsupported closure shapes still fail admission.
3. **A10-5/3:** Preserve pinned revisions, typed arguments, bounded work/output,
   cursor bindings, portable verification where applicable, and read-only disk
   behavior. Add CLI, server and Python coverage before exposing the new profile.

Both `relation_dag.rs::prune_query_relations` and
`world/session.rs::scoped_query_input_relations` deliberately reject B12 today.
Removing these guards alone is not a valid implementation.

### A10-6 explanations and A10-7 program changes

- **A10-6/1:** Failed proposals distinguish false conditions from evaluation
  errors and missing input. Report the condition, observed values, available
  dependencies and pinned revision within explicit limits. Never fabricate a
  proposal value or positive support for an expression that was not evaluated.
  Preserve legacy evidence formats or introduce an explicit new profile.
- **A10-7/1:** Keep exact-program reopen checks. Rebuild authorized source facts
  into a separate destination world, record both program identities and the
  source revision, and compare the destination to clean authoritative replay.
  Failures leave the source usable and never expose an incomplete destination
  as current. Declare revision/history continuity and cutover behavior. This
  simplifies upgrades but does not eliminate full replay cost or implement an
  in-place migration.

## Disposition of every studio request

| Studio priority | Need | Alpha.10 disposition |
| --- | --- | --- |
| 1 | Cheaper views and cost per view | Required A10-0/1; optimize the measured dominant cost |
| 2 | Optional joins | Required A10-3 after semantics checkpoint |
| 3 | Conflicting rows | Required A10-4 design decision; implementation gated on complete conflict semantics |
| 4 | Changed program | A10-7 follow-on; explicit rebuild, no promise of cheap in-place evolution |
| 5 | Failed-candidate reasons | A10-6 follow-on |
| 6 | Composite absence and filtered zero counts | Conditional A10-2; useful independent slice |
| 7 | Bounded chains | Defer; depth, cycles, incremental deletion and cumulative work need a separate graph profile |
| 8 | Ordered neighbours | Defer range joins; evaluate a bounded computed-equality-key slice after core work |
| 9 | String order and concatenation | Defer; preserve explicit rejection until bounded encoding/order semantics are accepted |
| 10 | Visibility labels | Separate design; SAF-08 remains unsatisfied by naming conventions or query tenant scope |
| 11 | Named queries over decisions | A10-5 conditional; existing relation-only named queries can already avoid some maintained pair views |
| 12 | Non-key uniqueness | A10-4 schema proposal and gated implementation |
| 13 | Lighter commits | Measure phases in A10-1; retain durability guarantees until a separate mode is specified |
| 14 | Retain unread exported inputs | Defer explicit retain-input syntax/profile; preserve module pruning as a cost control |
| 15 | List fields | Defer; codec, bounds, equality and index semantics require separate work |

Visibility labels must propagate through every derived dependency and be
enforced by each query/export boundary before claiming SAF-08. Until that work
ships, private facts must stay outside any untrusted export or hosted-model
path. Host partition authorization is a different property.

## Execution and review

Luna owns the first synthetic harness and narrow implementation slices with
explicit acceptance points. Codex owns integration, the plan and independent
checks. Consult Astra for join/missing-value semantics, conflicts, scope,
persisted identities and any disputed invariant. Keep agent edits in disjoint
files and review each slice before building the next one.

At the first checkpoint, use A10-0 evidence to select the dominant optimization,
approve the diagnostics accounting model, and record the ADR decisions for
A10-2/3/4. Add the scope ADR before A10-5. Changes that alter a governing law or
frozen encoding follow `CONTRIBUTING.md`'s erratum process; benchmark and
behavior-preserving diagnostic work can proceed immediately.

Run focused lifecycle and oracle tests per slice. Before release, run workspace
tests, formatting, Clippy with warnings denied, canonical cross-checks, trusted
core and semantic-law gates, the affected ignored scale cases, and CLI/Python
tests for changed public surfaces. Preserve frozen alpha.8/9 artifacts. Re-run
the existing alpha.9 scale workload as a compatibility baseline and publish the
Studio comparison separately. New budgets and benchmark success cannot replace
correctness, retraction, cold-open or audit checks.

## Delivery ledger

| Item | State | Evidence |
| --- | --- | --- |
| Baseline | Located | Clean `codex/alpha10-plan` worktree based on exact downstream alpha.9 commit |
| Studio boundary review | Read and cross-checked in code | B6/B7 admission restrictions; B12 scope guards; B13 candidate invariant; exact-program checks |
| A10-0 synthetic harness | Implemented by Luna; reviewed by Codex | `crates/brix-kb/examples/music_pairs_probe.rs`; exact pair/survivor checks and existing work counters; ephemeral networks only |
| Architecture review | Consulted Astra | Preserve default conflict refusal; define optional-join multiplicity; scope before decision evaluation; explicit rebuild limits |
| A10-0 full fixture capture | Complete | Five repetitions each for baseline/candidate and few/common progressions; [raw data and report](../performance/alpha10-studio.md) |
| A10-1 costs | Implemented | Bounded operator/view work and output cardinalities; opt-in CLI/server/Python; per-view physical bytes and total support counts unavailable |
| A10-1 Studio budget | Met for the pinned full workload | Requested five-run rerun: common-progression median 13.57 s (13.46–13.84) and 282.93 MB; sparse median 5.34 s and 135.47 MB. Same saved executable, all outputs/history retained; [all captures and limits](../performance/alpha10-studio-followup.md) |
| A10-2 | Implemented | Composite absence and child-local filtered zero counts; retraction, scoped absence and cold-reopen tests |
| A10-3 | Implemented | Typed optional join lifecycle and scope; exact candidate/value/input-support equivalence for three Studio-shaped patterns; all 16 full downstream positive tests pass |
| A10-4 | Ruled; new policies deferred | [Atomic refusal and input-key distinction](alpha10-conflicts.md); no contested result or secondary uniqueness syntax |
| A10-5–7 | Deferred | No decision-query profile, failed-guard evidence or program-change rebuild command added |
| Functional qualification | Passed | 2,300 ordinary Rust tests, 13 doctests; 5,000-child gate separately debug/release; 45 release-binary SDK tests; 16 downstream tests; [qualification limits](alpha10-release-notes.md) |
| Adversarial follow-up | Five findings fixed | Projection lexical scope and nominal patterns, human I/O metrics, edit-latency report, shared-cache SDK test lookup; 2,304 workspace tests plus final CLI regressions, 50 release-binary SDK tests; [review and qualification](alpha10-release-notes.md#adversarial-review-follow-up) |
| Studio performance follow-up | Implemented and qualified for the pinned workload | Queue accounting, guarded evaluator reuse, immutable row environments, ordinal prejoin, shared pair witnesses, and opt-in compact physical storage. 2,329 workspace tests, 13 doctests, 51 release-binary SDK tests, 16 Studio tests and the release 5,000-child lifecycle pass. The requested timing rerun meets both budgets. |

The reviewed feature checkpoint is `3c643d7`. The performance follow-up is
separate and does not replace its saved qualification evidence. Earlier
five-run compact builds measured medians of 14.04 s and 15.22 s; the latest
allocation changes were first measured on a busy host. The subsequent requested
rerun of the same saved executable records 13.57 s / 282.93 MB. The raw records
preserve every stage, without a controlled speedup claim.
[ADR-0050](../../spec/adr/ADR-0050_Compact_Physical_Packs.md) records the explicit
physical-storage opt-in; default V1 worlds and canonical encodings remain
unchanged.

### First executable slice

Run from this branch:

```sh
cargo run -p brix-kb --example music_pairs_probe -- \
  --songs 300 --progressions 40 --check-retraction
```

The example compares the same song facts with and without a maintained
same-progression pair view. Its JSON includes source fingerprints, exact pair
counts, encoded payload bytes and existing per-operator work/fanout counters.
Initialization and input application are included in `load_ms`; validation and
optional retraction are outside that timing. Payload bytes exclude indexes,
heap overhead and persistence. The fixture has one progression per song and
does not reproduce Studio's ten sections per song or its other views.

Correctness smoke cases: `(songs, progressions)` of `(1, 1)`, `(8, 1)`, `(8, 8)`,
`(12, 3)`, `(9, 2)` and `(300, 40)` produce respectively 0, 28, 0, 18, 16 and
980 pairs. Exact retraction survivors are checked with `--check-retraction`.
All six cases passed with retraction checks, and four invalid argument cases
were rejected. Workspace formatting, focused example Clippy with warnings
denied, and whitespace checks passed. These debug runs establish fixture
correctness only. The subsequent full downstream capture and optional-join
rewrite are documented in the performance report. Physical attribution by
view and meeting the Studio budget remain open under A10-1.
