import json
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

smoke = Path(__file__).parents[2] / "tests/smoke"
module = runpy.run_path(str(smoke / "qualify-images.py"))
qualify, release_failures = module["qualify"], module["release_failures"]


class SmokeCommands(unittest.TestCase):
    @unittest.skipUnless(shutil.which("rustfs") and shutil.which("mc"), "requires rustfs and mc on PATH")
    def test_rustfs_meter_counts_upload_and_preserves_command_output(self):
        command = [sys.executable, smoke / "with-rustfs.py", sys.executable, smoke / "s3-measure.py",
                   "sh", "-ec", "mc pipe lab/konae-test/files/probe >/dev/null && mc cat lab/konae-test/files/probe"]
        result = subprocess.run(command, input=b"probe\n", capture_output=True, timeout=60, check=True)
        payload, report = result.stdout.splitlines(keepends=True)
        self.assertEqual(payload, b"probe\n")
        counts = json.loads(report)["s3ProxyCounters"]
        self.assertGreaterEqual(counts["PUT"], 1)
        self.assertGreaterEqual(counts["GET"], 1)
        self.assertGreaterEqual(counts["receivedBytes"], len(payload))
        self.assertGreaterEqual(counts["sentBytes"], len(payload))

    def test_require_assertions_before_starting_a_drill(self):
        for script in ("app-recovery.py", "block-retention.py", "copy-health.py", "upgrade.py"):
            with self.subTest(script=script):
                result = subprocess.run([sys.executable, "-BO", smoke / script], capture_output=True, text=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("Smoke tests require assertions", result.stderr)


class Placement(unittest.TestCase):
    def test_isolation_groups_smt_threads_and_keeps_small_workers_shared(self):
        with patch.object(sys, "path", [str(smoke), *sys.path]):
            isolate = runpy.run_path(str(smoke / "with-rustfs.py"))["isolate_load_generator"]
        with patch.object(sys, "platform", "linux"), \
                patch("os.sched_getaffinity", create=True, side_effect=[{0, 1}, {0, 1, 2, 3}]), \
                patch("os.sched_setaffinity", create=True) as place, \
                patch.object(Path, "is_file", return_value=True), \
                patch.object(Path, "read_text", side_effect=["0,2", "1,3", "0,2", "1,3"]):
            self.assertIsNone(isolate())
            place.assert_not_called()
            self.assertEqual(isolate(), "0,2")
            place.assert_called_once_with(0, {1, 3})


class Qualification(unittest.TestCase):
    def simulate(self, root, release, reference=None):
        self.runs, self.copied = [], []
        self.delayed = True

        def measure(work, name, test, binary, *args):
            if test == "traffic-restart.py":
                self.assertEqual(args, ("--cycles", "30"))
                return {"ok": True}
            self.runs.append((binary.name, int(args[1])))
            if binary.name == "baseline":
                return {"ok": False, "exitCode": 1}
            if self.delayed:
                self.delayed = False
                return {"ok": False, "functionalOk": True, "generatorDelayed": True}
            return {"ok": True}

        def mock_output(cmd, **kwargs):
            if cmd[1] == "create":
                self.copied.append(cmd[-1])
            return b"amd64" if cmd[1] == "image" else "container"

        def run(cmd, **kwargs):
            if cmd[1] == "cp":
                cmd[-1].write_bytes(b"fixture")

        with patch.dict(qualify.__globals__, measure=measure), \
                patch("subprocess.check_output", mock_output), patch("subprocess.run", run):
            return qualify(root, {"steps": [{"image": "old"}, {"image": "new"}]}, "amd64", release, reference)

    def test_release_runs_five_pairs_and_keeps_the_failed_baseline(self):
        with tempfile.TemporaryDirectory() as tmp:
            report = self.simulate(Path(tmp), True)
        self.assertEqual(len(report["baseline"]), 5)
        self.assertFalse(any(row["ok"] for row in report["baseline"]))
        self.assertEqual(report["capacity"], [{"ok": True}] * 5)
        self.assertEqual(len(report["inconclusive"]), 1)
        self.assertEqual([role for role, _ in self.runs[:5]], ["baseline", "candidate", "candidate", "candidate", "baseline"])

    def test_unattended_rehearsal_stops_before_load_when_sign_in_is_required(self):
        upgrade = {"requiresSignIn": ["candidate", "rollback"]}
        with tempfile.TemporaryDirectory() as tmp, patch("subprocess.check_output") as docker:
            report = qualify(Path(tmp), upgrade, "amd64")
        docker.assert_not_called()
        self.assertTrue(report["maintenanceRequired"])
        self.assertEqual(report["upgrade"], upgrade)

    def test_a_release_is_measured_against_the_reference_image(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.simulate(Path(tmp), True, "reference")
        self.assertEqual(self.copied, ["reference", "new"])

    def test_operator_measures_three_scales(self):
        with tempfile.TemporaryDirectory() as tmp:
            report = self.simulate(Path(tmp), False)
        self.assertEqual(len(report["capacity"]), 15)
        self.assertEqual({size for _, size in self.runs}, {1, 100, 1000})


class ReleaseLatency(unittest.TestCase):
    def failures(self, candidate, reference, **changes):
        def runs(ratios):
            return [{"functionalOk": True, "generatorDelayed": False, "budgetFailures": [],
                     "neighborP95Ratio": {"writers1": 1.05, "writers8": 1.1, "files": ratio}} for ratio in ratios]
        report = {"traffic": {"ok": True}, "capacity": runs(candidate), "baseline": runs(reference)}
        report["capacity"][0].update(changes)
        return release_failures(report)

    def test_a_slow_worker_that_slows_both_versions_does_not_block(self):
        self.assertEqual(self.failures([1.335, 1.357, 1.287, 1.132, 1.119], [1.233, 1.436, 1.084, 1.227, 1.166]), [])

    def test_one_slow_run_does_not_block(self):
        self.assertEqual(self.failures([1.9, 1.05, 1.06, 1.04, 1.05], [1.05] * 5), [])

    def test_a_candidate_ten_percent_worse_than_the_reference_blocks(self):
        self.assertEqual(self.failures([1.33] * 5, [1.2] * 5), ["files is 10.8% worse than the reference"])

    def test_a_loss_below_the_budget_does_not_block(self):
        self.assertEqual(self.failures([1.19] * 5, [1.0] * 5), [])

    def test_other_failures_of_one_run_still_block(self):
        self.assertTrue(self.failures([1.0] * 5, [1.0] * 5, functionalOk=False))
        self.assertTrue(self.failures([1.0] * 5, [1.0] * 5, generatorDelayed=True))
        self.assertTrue(self.failures([1.0] * 5, [1.0] * 5, budgetFailures=["neighborIdle"]))

    def test_a_partial_candidate_report_cannot_qualify_the_release(self):
        self.assertEqual(self.failures([1.0] * 4, [1.0] * 5), ["too few valid runs to compare"])

    def test_a_reference_that_cannot_be_measured_blocks(self):
        self.assertEqual(self.failures([1.0] * 5, [1.0] * 2), ["too few valid runs to compare"])


if __name__ == "__main__":
    unittest.main()
