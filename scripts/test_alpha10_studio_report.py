"""Regression tests for the published alpha.10 synthetic report."""

import json
import contextlib
import io
import math
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from scripts import alpha10_studio_report as report


def capture(
    path: Path,
    rewritten: bool,
    *,
    latencies=None,
    ordinal_prejoin=False,
    factor_pair_witnesses=False,
    compact_storage=False,
):
    latencies = latencies or {}
    with path.open("w", encoding="utf-8") as output:
        for progressions in (40, 1_000_000):
            for repetition in range(1, 6):
                row = {
                    "phase": "run",
                    "returncode": 0,
                    "songs": 300,
                    "facts": 38_040,
                    "optional_join_rewrite": rewritten,
                    "ordinal_prejoin_rewrite": ordinal_prejoin,
                    "factored_pair_witnesses": factor_pair_witnesses,
                    "compact_storage": compact_storage,
                    "progressions": progressions,
                    "repetition": repetition,
                    "binary_sha256": "one-binary",
                    "load_seconds": 10.0 + repetition,
                    "disk_mb": 100.0,
                    "commit_median_ms": latencies.get((progressions, repetition), 5.0),
                    "stdout": "music::result: 1 rows\nread 300 goal decisions\n",
                }
                output.write(json.dumps(row) + "\n")


class StudioReportTests(unittest.TestCase):
    def test_compact_storage_results_require_explicit_report_mode(self):
        with tempfile.TemporaryDirectory(prefix="a10-report-compact-") as tmp:
            path = Path(tmp) / "candidate.jsonl"
            capture(path, True, compact_storage=True)
            with self.assertRaisesRegex(ValueError, "compact-storage mode"):
                report.load(path, True)
            self.assertEqual(
                set(report.load(path, True, compact_storage=True)),
                {40, 1_000_000},
            )

    def test_ordinal_prejoin_results_cannot_be_mislabeled_as_optional_only(self):
        with tempfile.TemporaryDirectory(prefix="a10-report-mode-") as tmp:
            path = Path(tmp) / "candidate.jsonl"
            capture(path, True, ordinal_prejoin=True)
            with self.assertRaisesRegex(ValueError, "ordinal-prejoin mode"):
                report.load(path, True)
            self.assertEqual(set(report.load(path, True, True)), {40, 1_000_000})

    def test_factored_pair_results_require_explicit_report_mode(self):
        with tempfile.TemporaryDirectory(prefix="a10-report-factored-") as tmp:
            path = Path(tmp) / "candidate.jsonl"
            capture(path, True, ordinal_prejoin=True, factor_pair_witnesses=True)
            with self.assertRaisesRegex(ValueError, "pair-witness factoring mode"):
                report.load(path, True, True)
            self.assertEqual(set(report.load(path, True, True, True)), {40, 1_000_000})

    def test_report_summarizes_per_run_commit_medians_without_calling_them_reads(self):
        with tempfile.TemporaryDirectory(prefix="a10-studio-report-") as tmp:
            root = Path(tmp)
            baseline = root / "baseline.jsonl"
            candidate = root / "candidate.jsonl"
            values = {(40, index): index * 10.0 for index in range(1, 6)}
            capture(baseline, False)
            capture(candidate, True, latencies=values)
            output = root / "summary.json"
            markdown = root / "summary.md"
            with patch(
                "sys.argv",
                [
                    "alpha10_studio_report.py",
                    "--baseline", str(baseline),
                    "--candidate", str(candidate),
                    "--output", str(output),
                    "--markdown", str(markdown),
                ],
            ):
                with contextlib.redirect_stdout(io.StringIO()):
                    report.main()

            summary = json.loads(output.read_text())
            cell = next(
                row for row in summary["cells"]
                if row["progressions"] == 40 and row["case"] == "alpha.10 optional rewrite"
            )
            self.assertEqual(cell["commit_median_ms_across_runs"], 30.0)
            self.assertEqual(cell["commit_median_ms_across_runs_range"], [10.0, 50.0])
            markdown_text = markdown.read_text()
            self.assertIn("Median of per-run commit medians ms [range]", markdown_text)
            self.assertIn("30.0 [10.0, 50.0]", markdown_text)
            self.assertIn("not a read-latency measurement", markdown_text)
            self.assertIn("meets both recorded budgets", markdown_text)

    def test_report_rejects_missing_nonfinite_and_negative_commit_medians(self):
        invalid = [None, math.nan, math.inf, -0.1, True]
        for bad_value in invalid:
            with self.subTest(value=bad_value), tempfile.TemporaryDirectory(
                prefix="a10-studio-report-invalid-"
            ) as tmp:
                path = Path(tmp) / "capture.jsonl"
                capture(path, False)
                rows = [json.loads(line) for line in path.read_text().splitlines()]
                rows[0]["commit_median_ms"] = bad_value
                path.write_text("".join(json.dumps(row) + "\n" for row in rows))
                with self.assertRaisesRegex(ValueError, "commit median"):
                    report.load(path, False)


if __name__ == "__main__":
    unittest.main()
