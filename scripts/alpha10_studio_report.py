#!/usr/bin/env python3
"""Validate and summarize complete five-repetition Studio captures."""

import argparse
from collections import defaultdict
import json
import math
import os
from pathlib import Path
import re
import statistics


def load(path, rewritten, ordinal_prejoin=False, factor_pair_witnesses=False, compact_storage=False):
    records = [json.loads(line) for line in path.read_text().splitlines()]
    if any(row.get("phase") == "build-failed" for row in records):
        raise ValueError(f"build failure in {path}")
    groups = defaultdict(list)
    for row in records:
        if row["phase"] != "run":
            continue
        if row["returncode"] != 0 or row["songs"] != 300 or row["facts"] != 38040:
            raise ValueError(f"unsuccessful or unexpected full-model workload in {path}")
        if row.get("optional_join_rewrite", False) != rewritten:
            raise ValueError(f"unexpected rewrite mode in {path}")
        if row.get("ordinal_prejoin_rewrite", False) != ordinal_prejoin:
            raise ValueError(f"unexpected ordinal-prejoin mode in {path}")
        if row.get("factored_pair_witnesses", False) != factor_pair_witnesses:
            raise ValueError(f"unexpected pair-witness factoring mode in {path}")
        if row.get("compact_storage", False) != compact_storage:
            raise ValueError(f"unexpected compact-storage mode in {path}")
        commit_median_ms = row.get("commit_median_ms")
        if (
            isinstance(commit_median_ms, bool)
            or not isinstance(commit_median_ms, (int, float))
            or not math.isfinite(commit_median_ms)
            or commit_median_ms < 0
        ):
            raise ValueError(f"missing or invalid per-run commit median in {path}")
        groups[row["progressions"]].append(row)
    if set(groups) != {40, 1000000}:
        raise ValueError(f"incomplete progression matrix in {path}")
    for pool, rows in groups.items():
        if sorted(row["repetition"] for row in rows) != [1, 2, 3, 4, 5]:
            raise ValueError(f"expected five unique repetitions for pool {pool} in {path}")
        if len({row["binary_sha256"] for row in rows}) != 1:
            raise ValueError(f"binary changed between repetitions in {path}")
    return groups


def visible_counts(row):
    result = dict(re.findall(r"^(\S+::\S+): (\d+) rows$", row["stdout"], re.M))
    goals = re.search(r"read (\d+) goal decisions", row["stdout"])
    if not goals:
        raise ValueError("missing goal count")
    result["goal_decisions"] = goals.group(1)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", required=True, type=Path)
    parser.add_argument("--candidate", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--markdown", required=True, type=Path)
    parser.add_argument("--ordinal-prejoin", action="store_true", help="candidate capture also uses the ordinal-prejoin rewrite")
    parser.add_argument("--factor-pair-witnesses", action="store_true", help="candidate capture also factors song-pair witnesses before the motif joins")
    parser.add_argument("--compact-storage", action="store_true", help="candidate capture uses compressed packs and compact indexes")
    args = parser.parse_args()
    baseline = load(args.baseline, False)
    candidate = load(args.candidate, True, args.ordinal_prejoin, args.factor_pair_witnesses, args.compact_storage)
    candidate_case = "alpha.10 optional + ordinal prejoin" if args.ordinal_prejoin else "alpha.10 optional rewrite"
    if args.factor_pair_witnesses:
        candidate_case += " + factored pair witnesses"
    if args.compact_storage:
        candidate_case += " + compact storage"
    experiment_flags = [flag for enabled, flag in [
        (args.ordinal_prejoin, "--ordinal-prejoin"),
        (args.factor_pair_witnesses, "--factor-pair-witnesses"),
        (args.compact_storage, "--compact-storage"),
    ] if enabled]
    cells = []
    for pool in [1000000, 40]:
        expected = visible_counts(baseline[pool][0])
        for row in baseline[pool] + candidate[pool]:
            if visible_counts(row) != expected:
                raise ValueError(f"visible result counts changed for pool {pool}")
        for name, rows in [("alpha.9", baseline[pool]), (candidate_case, candidate[pool])]:
            times = [row["load_seconds"] for row in rows]
            disks = [row["disk_mb"] for row in rows]
            commit_medians = [row["commit_median_ms"] for row in rows]
            cells.append({
                "progressions": pool, "case": name, "repetitions": 5,
                "load_median_seconds": statistics.median(times),
                "load_range_seconds": [min(times), max(times)],
                "disk_median_mb": statistics.median(disks),
                "disk_range_mb": [min(disks), max(disks)],
                "commit_median_ms_across_runs": statistics.median(commit_medians),
                "commit_median_ms_across_runs_range": [min(commit_medians), max(commit_medians)],
                "load_target_met": statistics.median(times) <= 15,
                "disk_target_met": max(disks) <= 300,
                "reported_result_counts": expected,
            })
    summary = {"schema": "brix.alpha10.studio-summary@1", "cells": cells}
    args.output.write_text(json.dumps(summary, indent=2) + "\n")
    lines = [
        "# Alpha 10 Studio measurements", "",
        "Five repetitions per cell of the full pinned public synthetic Studio model: 300 songs, 38,040 facts, twenty fixed edit commits. The candidate rewrites belief, harmony-plan and lift-goal helper views using optional joins. Song-pair maintenance remains enabled.", "",
        "| Progressions | Program | Median rebuild s [range] | Median disk MB | Median of per-run commit medians ms [range] | Rebuild ≤15 s | Disk ≤300 MB |",
        "| --- | --- | ---: | ---: | ---: | --- | --- |",
    ]
    if args.ordinal_prejoin:
        lines[2] += " The candidate also attaches song ordinals before expanding shared-progression pairs; its program and proof identities differ from the earlier optional-only capture."
    if args.factor_pair_witnesses:
        lines[2] += " The candidate also shares distinct song-pair witnesses before the motif joins; this changes immediate proof shape while retaining the exposed signature rows."
    if args.compact_storage:
        lines[2] += " The candidate explicitly enables compressed physical packs and compact indexes, retaining canonical node bytes and all revision history. This storage mode requires a compatible reader."
    for cell in cells:
        low, high = cell["load_range_seconds"]
        commit_low, commit_high = cell["commit_median_ms_across_runs_range"]
        lines.append(f'| {cell["progressions"]:,} | {cell["case"]} | {cell["load_median_seconds"]:.1f} [{low:.1f}, {high:.1f}] | {cell["disk_median_mb"]:.0f} | {cell["commit_median_ms_across_runs"]:.1f} [{commit_low:.1f}, {commit_high:.1f}] | {"pass" if cell["load_target_met"] else "miss"} | {"pass" if cell["disk_target_met"] else "miss"} |')
    common_candidate = next(cell for cell in cells if cell["progressions"] == 40 and cell["case"] == candidate_case)
    budget_result = (
        "The common-progression candidate meets both recorded budgets in these runs."
        if common_candidate["load_target_met"] and common_candidate["disk_target_met"]
        else "The common-progression workload still misses the Studio budget."
    )
    lines.extend([
        "", budget_result + " Fewer authored helper views are an expressiveness improvement; they do not remove the quadratic pair dependency. No general performance qualification or controlled speedup is claimed.", "",
        "The commit column summarizes the scale example's per-run median across its fixed edit commits, then reports the median and range across five runs. It describes those edits only; it is not a read-latency measurement.", "",
        "The capture preserves the reported view row counts and 300 goal decisions across all cells. Separate tests compare candidate, value and supporting input facts through edits for three Studio-shaped patterns; all 16 positive downstream model tests also pass against the rewritten full fixture.", "",
        "## Method and limits", "",
        "Source fixture: Studio commit `3a9ff30f98a6f3512c748f290e8facbebc112695`. Baseline runtime: BrixMS `02e95637638cd93592810c30e80ae2a88f251c37`. Candidate runtime and source fingerprints, OS/architecture, build commands, binary/lockfile hashes, stdout and failures are recorded in the raw files. This branch contains the rewrite and capture scripts.", "",
        "Disk uses recursive file lengths in decimal MB after the fixed edit history. Earlier captures use the original example's rounded MB and tenths of a second. Current captures additionally emit the existing timer values at full precision and cross-check exact recursive disk bytes independently. Rebuild time includes world initialization. Host power, thermal state and cache state were uncontrolled. Timing differences therefore are exploratory, not a causal speedup estimate. Peak process memory and per-view physical retained bytes were not measured.", "",
        "Generated benchmark worlds are removed only after their successful measurements are saved. Source snapshots, patches, source fingerprints, build logs and raw records remain in scratch. External Studio sources were read only.", "",
        "## Reproduction", "",
        "Run `scripts/alpha10_studio_capture.py --help` with the pinned Studio checkout, a local `brix-kb` crate, a new scratch directory and a new JSONL output. Use five repetitions with pools `40 1000000`. Add `" + " ".join(["--optional-joins", *experiment_flags]) + "` for the alpha.10 capture. Use `scripts/alpha10_studio_report.py` with both complete raw files" + (" and `" + " ".join(experiment_flags) + "`" if experiment_flags else "") + " to validate counts and regenerate this report.", "",
        "Raw records: " + ", ".join(
            f"[{label}]({Path(os.path.relpath(path.resolve(), args.markdown.parent.resolve())).as_posix()})"
            for label, path in [("baseline", args.baseline), ("candidate", args.candidate), ("validated summary", args.output)]
        ) + ".", "",
    ])
    host_notes = sorted({
        row["host_activity_note"] for rows in candidate.values() for row in rows
        if row.get("host_activity_note")
    })
    if host_notes:
        where = lines.index("## Method and limits")
        lines[where:where] = ["Host activity: " + " ".join(host_notes), ""]
    probe_path = args.markdown.parent / "raw/alpha10-studio-cost-profile.json"
    if probe_path.is_file():
        probe = json.loads(probe_path.read_text())
        if probe["attribution_unavailable_reason"] is None:
            paragraph = (
                f'The profiler was also exercised on a separate {probe["songs"]}-song copy '
                f'of the full original program: {probe["reported_relations"]} named outputs and '
                f'{probe["reported_operators"]} operators were reported without hitting attribution '
                f'bounds, including {probe["zero_delta_relations"]} outputs with zero deltas. '
                'This is a diagnostic check, not the 300-song benchmark. Its '
                '[record](raw/alpha10-studio-cost-profile.json) keeps the highest inclusive-work '
                'entries and their shared-cost labels.'
            )
            where = lines.index("## Method and limits")
            lines[where:where] = [paragraph, ""]
    args.markdown.write_text("\n".join(lines))
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
