"""Check the per-app Usage barrier without starting k6."""

import json
import sqlite3
import sys
import tempfile
import unittest
from contextlib import closing
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import benchmark


class UsageBarrier(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        self.apps = [{"folder": str(root / f"app {i}")} for i in range(2)]
        self.summary = root / "trial.json"
        self.summary.write_text(json.dumps({
            "valid{app:0}": {"values": {"count": 3}},
            "invalid{app:0}": {"values": {"count": 2}},
            "valid{app:1}": {"values": {"count": 1}},
            "invalid{app:1}": {"values": {"count": 0}},
            "http_reqs": {"values": {"count": 6}},
            "dropped_iterations": {"values": {"count": 10}},
        }))

    def store(self, totals):
        for app, total in zip(self.apps, totals):
            path = Path(app["folder"]) / "data/usage.sqlite"
            path.parent.mkdir(exist_ok=True, parents=True)
            with closing(sqlite3.connect(path)) as db, db:
                db.execute("CREATE TABLE usage_daily(kind TEXT, count INTEGER)")
                db.executemany("INSERT INTO usage_daily VALUES (?, ?)", [
                    ("function", 1), ("function", total - 1), ("action", 100),
                ])

    def test_waits_for_each_app_including_rejections_and_preflight(self):
        initial = benchmark.counts(self.apps)
        self.assertEqual(initial, [0, 0])
        with patch.object(benchmark.time, "sleep", side_effect=lambda _: self.store([8, 4])) as wait:
            result = benchmark.wait_counts(self.apps, initial, self.summary, checks=3)
        wait.assert_called_once()
        self.assertEqual(result["counts"], [8, 4])

    def test_equal_aggregate_does_not_hide_wrong_app(self):
        self.store([4, 2])
        with self.assertRaisesRegex(RuntimeError, "Usage totals differ"):
            benchmark.wait_counts(self.apps, [0, 0], self.summary)

    def test_missing_rejection_times_out(self):
        self.store([4, 1])
        with self.assertRaisesRegex(RuntimeError, "Usage totals differ"):
            benchmark.wait_counts(self.apps, [0, 0], self.summary, timeout=0)

    def test_missing_app_tag_fails_before_polling(self):
        with self.assertRaisesRegex(RuntimeError, "per-app counters"):
            benchmark.wait_counts(self.apps[:1], [0], self.summary)


if __name__ == "__main__":
    unittest.main()
