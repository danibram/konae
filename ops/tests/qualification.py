from pathlib import Path
import runpy
import sys
import tempfile
import unittest
from unittest.mock import patch

qualify = runpy.run_path(str(Path(__file__).parents[2] / "tests/smoke/qualify-images.py"))["qualify"]


class Placement(unittest.TestCase):
    def test_isolation_groups_smt_threads_and_keeps_small_workers_shared(self):
        smoke = Path(__file__).parents[2] / "tests/smoke"
        with patch.object(sys, "path", [str(smoke), *sys.path]):
            isolate = runpy.run_path(str(smoke / "with-minio.py"))["isolate_load_generator"]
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
    def simulate(self, root, release):
        self.runs = []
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
            return b"amd64" if cmd[1] == "image" else "container"

        def run(cmd, **kwargs):
            if cmd[1] == "cp":
                cmd[-1].write_bytes(b"fixture")

        with patch.dict(qualify.__globals__, measure=measure), \
                patch("subprocess.check_output", mock_output), patch("subprocess.run", run):
            return qualify(root, {"steps": [{"image": "old"}, {"image": "new"}]}, "amd64", release)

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

    def test_operator_measures_three_scales(self):
        with tempfile.TemporaryDirectory() as tmp:
            report = self.simulate(Path(tmp), False)
        self.assertEqual(len(report["capacity"]), 15)
        self.assertEqual({size for _, size in self.runs}, {1, 100, 1000})


if __name__ == "__main__":
    unittest.main()
