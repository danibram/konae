from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch

qualify = runpy.run_path(str(Path(__file__).parents[2] / "tests/smoke/qualify-images.py"))["qualify"]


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

    def test_operator_measures_three_scales(self):
        with tempfile.TemporaryDirectory() as tmp:
            report = self.simulate(Path(tmp), False)
        self.assertEqual(len(report["capacity"]), 15)
        self.assertEqual({size for _, size in self.runs}, {1, 100, 1000})


if __name__ == "__main__":
    unittest.main()
