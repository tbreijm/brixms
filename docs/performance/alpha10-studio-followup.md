# Alpha 10 Studio measurements

Five repetitions per cell of the full pinned public synthetic Studio model: 300 songs, 38,040 facts, twenty fixed edit commits. The candidate rewrites belief, harmony-plan and lift-goal helper views using optional joins. Song-pair maintenance remains enabled. The candidate also attaches song ordinals before expanding shared-progression pairs; its program and proof identities differ from the earlier optional-only capture. The candidate also shares distinct song-pair witnesses before the motif joins; this changes immediate proof shape while retaining the exposed signature rows. The candidate explicitly enables compressed physical packs and compact indexes, retaining canonical node bytes and all revision history. This storage mode requires a compatible reader.

| Progressions | Program | Median rebuild s [range] | Median disk MB | Median of per-run commit medians ms [range] | Rebuild ≤15 s | Disk ≤300 MB |
| --- | --- | ---: | ---: | ---: | --- | --- |
| 1,000,000 | alpha.9 | 18.3 [12.6, 43.9] | 217 | 110.0 [93.0, 134.0] | miss | pass |
| 1,000,000 | alpha.10 optional + ordinal prejoin + factored pair witnesses + compact storage | 5.3 [5.3, 5.4] | 135 | 60.7 [59.9, 63.6] | pass | pass |
| 40 | alpha.9 | 86.4 [76.4, 87.5] | 873 | 87.0 [78.0, 141.0] | miss | miss |
| 40 | alpha.10 optional + ordinal prejoin + factored pair witnesses + compact storage | 13.6 [13.5, 13.8] | 283 | 63.1 [62.0, 66.8] | pass | pass |

The common-progression candidate meets both recorded budgets in these runs. Fewer authored helper views are an expressiveness improvement; they do not remove the quadratic pair dependency. No general performance qualification or controlled speedup is claimed.

The commit column summarizes the scale example's per-run median across its fixed edit commits, then reports the median and range across five runs. It describes those edits only; it is not a read-latency measurement.

The capture preserves the reported view row counts and 300 goal decisions across all cells. Separate tests compare candidate, value and supporting input facts through edits for three Studio-shaped patterns; all 16 positive downstream model tests also pass against the rewritten full fixture.

Host activity: User requested this rerun after the earlier busy-host measurements. Host power, thermal state and background activity were not independently controlled.

The profiler was also exercised on a separate 3-song copy of the full original program: 131 named outputs and 466 operators were reported without hitting attribution bounds, including 118 outputs with zero deltas. This is a diagnostic check, not the 300-song benchmark. Its [record](raw/alpha10-studio-cost-profile.json) keeps the highest inclusive-work entries and their shared-cost labels.

## Method and limits

Source fixture: Studio commit `3a9ff30f98a6f3512c748f290e8facbebc112695`. Baseline runtime: BrixMS `02e95637638cd93592810c30e80ae2a88f251c37`. Candidate runtime and source fingerprints, OS/architecture, build commands, binary/lockfile hashes, stdout and failures are recorded in the raw files. This branch contains the rewrite and capture scripts.

Disk uses recursive file lengths in decimal MB after the fixed edit history. Earlier captures use the original example's rounded MB and tenths of a second. Current captures additionally emit the existing timer values at full precision and cross-check exact recursive disk bytes independently. Rebuild time includes world initialization. Host power, thermal state and cache state were uncontrolled. Timing differences therefore are exploratory, not a causal speedup estimate. Peak process memory and per-view physical retained bytes were not measured.

Generated benchmark worlds are removed only after their successful measurements are saved. Source snapshots, patches, source fingerprints, build logs and raw records remain in scratch. External Studio sources were read only.

## Reproduction

Run `scripts/alpha10_studio_capture.py --help` with the pinned Studio checkout, a local `brix-kb` crate, a new scratch directory and a new JSONL output. Use five repetitions with pools `40 1000000`. Add `--optional-joins --ordinal-prejoin --factor-pair-witnesses --compact-storage` for the alpha.10 capture. Use `scripts/alpha10_studio_report.py` with both complete raw files and `--ordinal-prejoin --factor-pair-witnesses --compact-storage` to validate counts and regenerate this report.

Raw records: [baseline](raw/alpha10-studio-baseline.jsonl), [candidate](raw/alpha10-studio-timing-20261130.jsonl), [validated summary](raw/alpha10-studio-timing-20261130-summary.json).

## Implementation and adoption

The runtime now enters the existing guarded evaluator stack once per staged
batch, maintains the weighted scheduler queue count incrementally, retains
named-output delta vectors only for decision subscribers, and reuses immutable
row bindings across projection fields. Expression budgets remain independent.
These runtime changes preserve the identities of an unchanged program.

The model rewrites attach song ordinals to progression memberships before pair
expansion and share distinct song-neighbor witnesses before motif joins. The
111,011 signature-bearing shared-progression rows remain exposed. A thirteen-
prefix test compares exposed rows, selected candidates, values and contributing
input facts, including signature churn, ties, missing metadata and final-witness
retractions. These authored rewrites change the program and immediate proofs;
adoption rebuilds a fresh world from the ledger.

The [adoption patch](alpha10-studio-adoption.patch) applies cleanly to Studio
commit `3a9ff30f98a6f3512c748f290e8facbebc112695`. It includes the optional-join
and pair rewrites and calls `WorldSession::enable_compact_storage()` before the
first fact commit. The artist's checkout was not edited. Capture-only package
names and precise-timer printing are excluded from that patch.
Point Studio's `brix-kb` dependency at this qualified alpha.10 candidate before
building it; the patch does not change the existing alpha.9 dependency pin.

[Compact storage](../../spec/adr/ADR-0050_Compact_Physical_Packs.md) compresses
physical node blocks and replaces duplicate full sidecar records with derived
digest/slot records. Default writes remain V1; the explicit opt-in persists for
future opens and GC. Readers support mixed V1/V2 packs. Old readers cannot open
V2 packs. Canonical node bytes remain unchanged: all 28 program, HEAD and
revision files of the instrumented compact run match the same factored program
before compression, byte for byte.

The compact diagnostic world reconciles to 232,996,608 pack bytes, 46,666,140
derived index bytes and 3,267,565 other bytes: 282,930,313 bytes total. This
includes all twenty edits and every retained revision, without GC or a reduced
retention policy. These are physical file lengths, not per-view storage or
filesystem allocation.

The earlier [optional-only report](alpha10-studio.md) and its raw captures remain
unchanged. The first common-progression world and source/build evidence are
retained in scratch. Timed repetitions ran serially without this task's builds
or tests. The user requested this rerun after the earlier busy-host capture.
The exact saved executable from checkpoint `16507ba` was reused, with no rebuild.
The common-progression median is 13.568568 seconds, range 13.458873–13.835185,
and every run uses 282,930,313 bytes. The sparse-progression median is 5.343068
seconds and every run uses 135,473,842 bytes. Both reproduced cells meet the
15-second/300-MB budget. Power, thermal state, caches and background activity
were not independently controlled; this qualifies the pinned workload under
the recorded conditions, without a causal speedup claim.

Earlier captures are preserved separately: the [initial compact
build](raw/alpha10-studio-performance-initial.jsonl) recorded a 14.04-second
median, and the [read-only integration
build](raw/alpha10-studio-performance-before-owned.jsonl) recorded 15.22 seconds.
The [busy-host capture](raw/alpha10-studio-performance.jsonl) of this same
executable recorded an 18.27-second median while other work was running. The
primary table uses the requested rerun. Earlier records remain unchanged;
these measurements do not establish a causal timing regression or speedup.
