import json
import tempfile
import unittest
from pathlib import Path

from compare import expected, parse
from report import analyze, compare, summarize, write_report


def pairs(changes):
    return [
        {
            "order": "BA" if i % 2 else "AB",
            "base": {"cache/round_ns/p50": 10000},
            "candidate": {"cache/round_ns/p50": 10000 + change},
        }
        for i, change in enumerate(changes)
    ]


class Reports(unittest.TestCase):
    def test_requires_both_orders_and_absolute_cost(self):
        for changes in [[20000, 0] * 4, [0] * 7 + [200000], [999] * 8]:
            self.assertNotEqual(analyze(pairs(changes))[0]["status"], "review")
        self.assertEqual(analyze(pairs([1500] * 6 + [0, 0]))[0]["status"], "review")
        self.assertEqual(analyze(pairs([5000] * 2))[0]["status"], "pilot")
        self.assertEqual(compare("upload/p50", [(1000000, 1002000)] * 8)["status"], "below")

    def test_paired_delta_and_dispersion(self):
        row = compare("duration", [(1000, 2000), (2000, 10000), (20000, 21000)] * 2)
        self.assertEqual(row["delta"], 1)
        self.assertEqual(row["mad"], 0)
        self.assertNotEqual(row["candidate"] - row["base"], row["delta"])

    def test_tail_and_reload_without_dividing_by_zero(self):
        values = summarize({"x": list(range(1, 61))})
        self.assertEqual(values, {"x/p50": 30.5, "x/p95": 57})
        self.assertEqual(compare("x/p95", [(10000, 11999)] * 8)["status"], "below")
        row = compare("cache/pressure/small_reloads", [(0, 12)] * 8)
        self.assertIsNone(row["percent"])
        self.assertEqual((row["status"], row["delta"]), ("review", 12))

    def test_incomplete_pairs_order_and_missing_cases(self):
        for data in [[], pairs([1000])]:
            with self.assertRaises(ValueError):
                analyze(data)
        for key, value in [("candidate", {}), ("order", "BA")]:
            data = pairs([1000] * 8)
            data[0][key] = value
            with self.assertRaises(ValueError):
                analyze(data)

    def test_no_timing_gate_and_no_silent_correctness_failure(self):
        with tempfile.TemporaryDirectory() as root:
            folder = Path(root)
            for ok in (True, False):
                data = {
                    "base": "x",
                    "candidate": "y",
                    "rounds": pairs([3000] * 8),
                    "requested_pairs": 8,
                    "checks": {"base/rename": False, "candidate/rename": ok},
                }
                (folder / "paired.json").write_text(json.dumps(data))
                self.assertEqual(write_report(folder), ok)
                report = (folder / "report.md").read_text()
                self.assertIn("1 flagged for review", report)
                self.assertEqual("Incorrect results" in report, not ok)

    def test_partial_run_cannot_claim_success(self):
        with tempfile.TemporaryDirectory() as root:
            folder = Path(root)
            data = {"requested_pairs": 8, "rounds": pairs([0] * 6)}
            (folder / "paired.json").write_text(json.dumps(data))
            with self.assertRaisesRegex(ValueError, "Incomplete"):
                write_report(folder)

    def test_malformed_observations(self):
        for samples in ([], [True], [-10], [0.5]):
            with self.assertRaises(ValueError):
                summarize({"x": samples})
        valid = [
            "KONAE_SAMPLE " + json.dumps([*key.rsplit("/", 1), [500] * n])
            for key, n in expected("one").items()
        ]
        self.assertEqual(len(parse("one", "\n".join(valid))), 6)
        for lines in [valid[:-1], valid + valid[:1], [valid[0].replace("[500]", "[]"), *valid[1:]]]:
            with self.assertRaises(ValueError):
                parse("one", "\n".join(lines))

    def test_correctness_regression_is_independent_of_elapsed_time(self):
        with tempfile.TemporaryDirectory() as root:
            folder = Path(root)
            data = {
                "base": "x",
                "candidate": "y",
                "rounds": pairs([-5000] * 8),
                "requested_pairs": 8,
                "checks": {"base/rename": True, "candidate/rename": False},
            }
            (folder / "paired.json").write_text(json.dumps(data))
            self.assertFalse(write_report(folder))
            self.assertIn("rename regression", (folder / "report.md").read_text())

    def test_existing_controls_convert_to_nanoseconds(self):
        self.assertEqual(
            parse("starter", "parse=803 ns/op, cached lookup=19 ns/op"),
            {"starter/parse/mean": 803, "starter/hit/mean": 19},
        )
        self.assertEqual(
            parse("files", "median lookup without index cache 1234 us, with cache 10 us"),
            {"files/cold/p50": 1234000, "files/hot/p50": 10000},
        )
        with self.assertRaises(ValueError):
            parse("sqlite", "sequential insert: n=2 p50=1.000ms p95=1.000ms p99=1.000ms")

    def test_submicrosecond_regressions_need_both_a_doubling_and_250_ns(self):
        for before, after, status in [(100, 900, "review"), (100, 300, "below"), (700, 1000, "below")]:
            row = compare("starter/hit/mean", [(before, after)] * 8)
            self.assertEqual(row["status"], status)
