# Alpha 10 Studio measurements

Five repetitions per cell of the full pinned public synthetic Studio model: 300 songs, 38,040 facts, twenty fixed edit commits. The candidate rewrites belief, harmony-plan and lift-goal helper views using optional joins. Song-pair maintenance remains enabled.

| Progressions | Program | Median rebuild s [range] | Median disk MB | Median of per-run commit medians ms [range] | Rebuild ≤15 s | Disk ≤300 MB |
| --- | --- | ---: | ---: | ---: | --- | --- |
| 1,000,000 | alpha.9 | 18.3 [12.6, 43.9] | 217 | 110.0 [93.0, 134.0] | miss | pass |
| 1,000,000 | alpha.10 optional rewrite | 17.2 [12.5, 18.2] | 212 | 71.0 [68.0, 114.0] | miss | pass |
| 40 | alpha.9 | 86.4 [76.4, 87.5] | 873 | 87.0 [78.0, 141.0] | miss | miss |
| 40 | alpha.10 optional rewrite | 78.7 [71.9, 98.3] | 868 | 92.0 [80.0, 192.0] | miss | miss |

The common-progression workload still misses the Studio budget. Fewer authored helper views are an expressiveness improvement; they do not remove the quadratic pair dependency. No general performance qualification or controlled speedup is claimed.

The commit column summarizes the scale example's per-run median across its fixed edit commits, then reports the median and range across five runs. It describes those edits only; it is not a read-latency measurement.

The capture preserves the reported view row counts and 300 goal decisions across all cells. Separate tests compare candidate, value and supporting input facts through edits for three Studio-shaped patterns; all 16 positive downstream model tests also pass against the rewritten full fixture.

The final profiler was also exercised on a separate 3-song copy of the full original program: 131 named outputs and 466 operators were reported without hitting attribution bounds, including 118 outputs with zero deltas. This is a diagnostic check, not the 300-song benchmark. Its [record](raw/alpha10-studio-cost-profile.json) keeps the highest inclusive-work entries and their shared-cost labels.

## Method and limits

Source fixture: Studio commit `3a9ff30f98a6f3512c748f290e8facbebc112695`. Baseline runtime: BrixMS `02e95637638cd93592810c30e80ae2a88f251c37`. Candidate runtime and source fingerprints, OS/architecture, build commands, binary/lockfile hashes, stdout and failures are recorded in the raw files. This branch contains the rewrite and capture scripts.

Disk uses recursive file lengths in decimal MB after the fixed edit history. The original example rounds disk to MB and rebuild time to tenths of a second. It includes world initialization in rebuild time. Host power, thermal state, cache state and competing builds/test processes were uncontrolled. Timing differences therefore are exploratory, not a causal speedup estimate. Peak process memory and per-view physical retained bytes were not measured.

Generated benchmark worlds are removed only after their successful measurements are saved. Source snapshots, patches, source fingerprints, build logs and raw records remain in scratch. External Studio sources were read only.

## Reproduction

Run `scripts/alpha10_studio_capture.py --help` with the pinned Studio checkout, a local `brix-kb` crate, a new scratch directory and a new JSONL output. Use five repetitions with pools `40 1000000`. Add `--optional-joins` only for the alpha.10 capture. Use `scripts/alpha10_studio_report.py` with both complete raw files to validate counts and regenerate this report.

Raw records: [baseline](raw/alpha10-studio-baseline.jsonl), [candidate](raw/alpha10-studio-candidate.jsonl), [validated summary](raw/alpha10-studio-summary.json).
