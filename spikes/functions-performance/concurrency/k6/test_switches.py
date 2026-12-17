"""Check Linux thread accounting across the warmup and measurement boundary."""

import os
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import benchmark
import summarize


class SwitchesTest(unittest.TestCase):
    def setUp(self):
        self.before = {"switches": {
            "4/100": ["kernel", 10, 4], "7/200": ["kernel", 80, 90],
            "9/300": ["worker", 4, 8], "11/350": ["worker", 1, 0],
        }}
        self.after = {"switches": {
            "4/100": ["kernel", 30, 8], "7/400": ["kernel", 5, 6],
            "9/300": ["worker", 18, 8], "11/350": ["worker", 3, 5],
        }}

    def test_separates_new_threads_from_stable_threads_even_if_tid_reused(self):
        rows = list(summarize.switch_rows("read", [self.before, self.after], 10))
        self.assertEqual(rows, [
            ("read", "kernel", 10, 1, 1, 1, 2.0, 0.4, 0.5, 0.6),
            ("read", "worker", 10, 2, 0, 0, 1.6, 0.5, 0.0, 0.0),
        ])

    def test_refuses_decreasing_worker_counter(self):
        self.after["switches"]["9/300"][1] = 3
        with self.assertRaisesRegex(ValueError, "decreasing"):
            list(summarize.switch_rows("read", [self.before, self.after], 10))

    def test_older_reports_have_no_switch_measurements(self):
        self.assertEqual(list(summarize.switch_rows("old", [{}, {}], 10)), [])

    @unittest.skipUnless(sys.platform == "linux", "requires Linux procfs")
    def test_linux_records_process_leader_and_start_time(self):
        pid = os.getpid()
        counters = benchmark.context_switches({pid: {"role": "kernel"}})
        start = Path("/proc/self/stat").read_text().rsplit(") ", 1)[1].split()[19]
        role, voluntary, involuntary = counters[f"{pid}/{start}"]
        self.assertEqual(role, "kernel")
        self.assertGreaterEqual(min(voluntary, involuntary), 0)
