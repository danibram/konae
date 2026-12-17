"""Check which limits reach the Kernel and the k6 worker census."""

import json
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import benchmark


class QueueLimitsTest(unittest.TestCase):
    def test_per_app_and_global_limits_are_independent(self):
        ref = SimpleNamespace(unused_port=lambda: 8000)
        limits = benchmark.QueueLimits(admissions=4, threads=2, instances=9)
        env, _ = benchmark.config(ref, Path("/tmp/fixture"), 2, limits.workers(2), limits)
        self.assertEqual(env["KONAE_FUNCTIONS_DEPLOYMENT_ADMISSION"], "4")
        self.assertEqual(env["KONAE_FUNCTIONS_INSTANCES"], "9")
        self.assertEqual(env["KONAE_FUNCTIONS_APP_SLOTS"], "2")
        self.assertEqual(env["TOKIO_WORKER_THREADS"], "2")
        self.assertEqual(env["KONAE_FUNCTIONS_DEVELOPMENT"], "0")
        self.assertEqual(env["KONAE_FUNCTIONS_UID"], "10002")

    def test_target_defaults_and_overrides_are_saved(self):
        for slots, limits, workers in [
            (1, benchmark.QueueLimits(), 6),
            (2, benchmark.QueueLimits(), 12),
            (2, benchmark.QueueLimits(4, 2, 8), 8),
        ]:
            with self.subTest(slots=slots, limits=limits), tempfile.TemporaryDirectory() as work:
                root = Path(work)
                with patch.object(benchmark, "OUT", root), patch.object(benchmark, "read_trial") as trial:
                    benchmark.target_reads(None, root, [], 12000, slots=slots, limits=limits)
                saved = json.loads((root / "queue.json").read_text())
                self.assertEqual(saved["instances"], workers)
                self.assertEqual(saved["admissions"], limits.admissions)
                self.assertEqual(saved["threads"], limits.threads)
                self.assertEqual(trial.call_count, 2)
                self.assertEqual(trial.call_args.kwargs["limits"], limits)

    def test_queue_tail_keeps_refusals_separate(self):
        import sqlite3
        from contextlib import closing

        with tempfile.TemporaryDirectory() as work:
            folder = Path(work)
            (folder / "data").mkdir()
            with closing(sqlite3.connect(folder / "data/usage.sqlite")) as db, db:
                db.execute("""CREATE TABLE function_latency(
                    id INTEGER PRIMARY KEY, total_us, queue_us,
                    initialization_us, execution_us, cold, outcome)""")
                db.executemany("INSERT INTO function_latency VALUES(NULL, ?, ?, 0, 1, 0, ?)",
                               [(q + 1, q, "ok") for q in range(1, 21)] + [(2, 1, "refused")])
            outcomes = benchmark.sample([folder])[0]["outcomes"]
            self.assertEqual(outcomes["ok"]["queue_us"], 10.5)
            self.assertEqual(outcomes["ok"]["queue_p95_us"], 19)
            self.assertEqual(outcomes["refused"]["queue_p95_us"], 1)
