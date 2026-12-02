# Studio world latency follow-up for the next BrixMS release

The consolidated Sweet Tea Studio model pins BrixMS alpha.10 at
`91029d94ad1268330f6c9156d476b0ed52e2667c`. Its 300-song synthetic benchmark
measured a median reopen of 1,207 ms against 500 ms and a median per-run edit p95
of 117 ms against 100 ms. The five-run p95 range was 115–334 ms. The fixture
includes 47,722 facts, a pool of 40 progressions, twenty confirmation edits and
all retained history in compact packs. See Studio's
`docs/performance/raw/consolidated-alpha10.json` at `80816fc` for the
consolidated capture. The smaller [alpha.10 release fixture](alpha10-studio-followup.md)
reports edit medians and uses a different program and workload.

## Reopen compiles the program more than once

A direct alpha.10 probe on 2026-12-02 used disposable copies of the benchmark's
second world at revision 26. The Apple M1 Pro ran macOS 15.6.1 and rustc 1.96.1.
The client used `-O -C lto=thin` with the pinned release `brix-kb` library.
Each attempt started a new process. The two paths ran in alternating order
over five rounds. Power, background activity and filesystem cache state
were uncontrolled.

| Brix path | Median | Range |
| --- | ---: | ---: |
| `WorldSession::from_program_with_sources` using the fixture's exact source closure | 1,155 ms | 1,112–1,193 ms |
| `WorldSession::open` on the same HEAD | 483 ms | 460–1,654 ms |
| Time outside the inner `open`, within the source-bound call | 687 ms | 656–697 ms |

Every attempt reported `Restored` with no replay reason and the same revision.
The read fixture's HEAD SHA-256 stayed
`8e38021dcf4d0a7216b92b1613f28f463ec75e9e354c58d7bf5b6d3c8c805156`.
The source-bound call used by Studio links the supplied closure, opens the
stored closure and builds its network, builds the supplied network again to
compare fingerprints, then links and builds again in `save_program_closure`.
For a populated world with the same closure, saving the closure ultimately
returns without writing. The timing isolates the cost outside the inner open
and does not divide it among those repeated passes. See
[`from_program_ordering` and `from_program_with_sources` in alpha.10](https://github.com/tbreijm/brixms/blob/91029d94ad1268330f6c9156d476b0ed52e2667c/crates/brix-kb/src/world/session.rs#L4325)
and [`save_program_closure` in alpha.10](https://github.com/tbreijm/brixms/blob/91029d94ad1268330f6c9156d476b0ed52e2667c/crates/brix-kb/src/world/session.rs#L3801).

**Release work.** Give the source-bound constructor a single verified
link/compile path for an existing world. Carry the expected closure identity
through open and restore, compare it with the stored closure, manifest and
revision binding, and reuse the admitted network. Skip closure publication
when a populated world already has the authenticated program. Profile the
remaining inner open separately, including pack-index loading and network
restoration. Preserve rejection of mismatched programs, invalid execution
profiles and corrupt state, and preserve legacy replay and revision-zero
program creation. Include tests that count admission or network builds and
that successful read-only-in-effect reopen preserves HEAD and program bytes.
Keep the same public Studio constructor call.

### Alpha.11 implementation

The source-bound constructor now matches the caller's root and reachable
module bytes against the revision-bound stored closure. It reuses the admitted
network from open. Alpha.11 accepts the recorded alpha.10 execution profile for
world restore, audit and decision evidence. The test suite checks that a
source-only change in a reachable module is refused and that unused caller
modules stay outside the closure.

| Paired series, seven samples per version | Alpha.10 median [range] | Alpha.11 median [range] |
| --- | ---: | ---: |
| Workspace tests active | 1,207 [1,047–1,448] ms | 487 [429–534] ms |
| Builds, Clippy and doctests complete, two collect scale tests active | 1,222 [1,086–1,347] ms | 555 [438–969] ms |
| After this task's builds and tests stopped | 1,036 [1,027–1,282] ms | 424 [422–522] ms |

Both versions used a single release executable and the same 300-song
revision-26 fixture. Runs alternated order after one warm-up per version.
Every open restored the alpha.10 profile and exposed the same 300 lift rows.
The HEAD, manifest, program and revision file hashes stayed identical.
The final series met the 500 ms median budget with six of seven alpha.11
samples within 500 ms. The series under load varied, and cold filesystem
caching was uncontrolled. See the [raw timings](raw/alpha11-studio-reopen.json).
The commit tail below remains separate release work.

## Commit tail in the evaluator and durable publication

On a second disposable copy at revision 26, twenty fresh Brix batches each
upserted one `claims::confirmed` row for songs `i = 7n + 1` for
`0 <= n < 20`, using `subject=form@r<i>` and `run=form-r<i>`. These are
previously unconfirmed subjects in the fixture. Every receipt reported exactly
one changed key. The diagnostic commits were run directly through
`WorldSession::apply_batch`, with no Studio ledger or definition gate.

| Direct Brix diagnostic | Result |
| --- | ---: |
| Commit total median / nearest-rank p95 / max | 167 / 218 / 269 ms |
| Incremental evaluation and settlement, median | 110 ms |
| Flush, median | 15 ms |
| Durable publication, median | 36 ms |
| At p95, evaluation / flush / publication | 156 / 15 / 41 ms |

This is one direct run on an already populated history, with different
subjects from Studio's original twenty edits. It locates an over-budget
cost inside Brix and does not replace the five-run 117 ms baseline. Host
contention and fsync variance were uncontrolled.

**Release work.** Run the original edits and a longer confirmation series
with Brix's phase and bounded operator attribution. Identify which maintained
joins, settlements and state-store reads account for the slow batches.
Compare generic evaluator improvements and durable-publication changes
against the same fixture. Retain all history and the current durability and
crash-recovery contract. Verify derived rows, decision evidence, idempotency
and revision identities before and after each candidate.

## Reproduction and acceptance

From Sweet Tea Studio's consolidated base, run
`PROGRESSIONS=40 cargo run --release --locked --offline -p tea-model --example scale -- NEW_DIR 300`
with a new synthetic world directory. Copy it for each diagnostic. Compare
fresh-process `WorldSession::open` with
`WorldSession::from_program_with_sources` using the `root_module` and
`sources` from the generated `program.json`. Read `open_ms`, `open_mode`
and `replay_reason` after each call. Issue the confirmation upserts above
through the standard batch envelope and record `last_commit_profile` per
edit. Use five repeated worlds, report raw samples and p95 within each run,
and retain the same source and data fingerprints across baseline/candidate
comparisons.

The target is a restored, source-bound reopen within 500 ms and a model edit
p95 within 100 ms on this fixture, with the Studio end-to-end save measured
separately. The 1 ms Studio explanation-read budget has a separate local
fix for full-table scans. A future native-index API can expose explicit
secondary indexes when constructing a world from a source closure. Alpha.10
already supports querying declared indexes but its source constructor
builds the relation declarations with empty index lists.
