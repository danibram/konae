import copy
import json
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch

ops = runpy.run_path(str(Path(__file__).resolve().parents[1] / "rollout.py"))
operate = ops["operate"]
old, new = ("image@sha256:" + letter * 64 for letter in "ab")
sha = "f" * 64


def example():
    neighbor = {"count": 500, "p95Ms": 3.1}
    run = {"binarySha256": sha, "generatorDelayed": False, "ok": True, "functionalOk": True, "budgetFailures": [],
           "delayMs": 30, "confirmedAfterRestart": 90, "neighborIdle": {"count": 500, "p95Ms": 3},
           "installationProbe": {"readCompletedDuringHold": True},
           **{k: {"neighbor": neighbor} for k in ("writers1", "writers8", "files")}}
    return {
        "architecture": "amd64", "candidateBinarySha256": sha,
        "upgrade": {"ok": True, "steps": [
            {"ok": True, "image": image, "phase": stage, "verification": {"ok": True},
             "confirmed": count, "sessionPreserved": True, "restartPreserved": True}
            for count, (stage, image) in enumerate(zip(("baseline", "candidate", "rollback"), (old, new, old)), 1)]},
        "traffic": {"binarySha256": sha, "ok": True, "p95Ms": 1800,
                    "cycles": [{"queuedWrite": f"handoff-{i:03}"} for i in range(30)]},
        "capacity": [dict(copy.deepcopy(run), runId=str(index), restart={"additionalDormantApps": scale, "dormantRequests": 0,
                                                       "historyGets": 0}) for index, scale in enumerate([1, 100, 1000] * 5)],
    }


class Rollout(unittest.TestCase):
    def setUp(self):
        self.current = old
        self.ok = True
        self.evidence = example()
        self.config = {"previous": old, "candidate": new, "architecture": "amd64", "probes": []}
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.state = Path(tmp.name) / "state.json"
        mock = patch.dict(operate.__globals__, command=self.command, verify=lambda _: {"ok": self.ok, "checks": []})
        mock.start()
        self.addCleanup(mock.stop)

    def command(self, config, name, *args):
        if name == "running":
            return self.current
        if name == "rehearse":
            Path(args[-1]).write_text(json.dumps(self.evidence))
        if name in ("apply", "rollback"):
            self.assertEqual(self.current, args[0])
            self.current = args[1]

    def action(self, mode):
        return operate(mode, self.config, self.state)

    def test_interrupted_rollback_and_stopped_candidate(self):
        self.action("rehearse")
        self.action("apply")
        self.current = "stopped"
        self.action("rollback")
        self.assertEqual(self.current, old)
        state = json.loads(self.state.read_text())
        state["phase"] = "reverting"
        self.state.write_text(json.dumps(state))
        self.action("rollback")
        self.assertEqual(self.current, old)

    def test_rejects_repeated_measurements(self):
        self.evidence["capacity"][3] = self.evidence["capacity"][0]
        self.assertRaises(RuntimeError, self.action, "rehearse")

    def test_round_trip(self):
        for action in ("check", "rehearse", "apply", "rollback"):
            self.assertTrue(self.action(action)["ok"])
        self.assertEqual(self.action("status")["phase"], "rolledBack")
        self.assertEqual(self.current, old)
        self.assertRaises(RuntimeError, self.action, "apply")

    def test_rejects_failed_rerun_and_changed_config(self):
        self.action("rehearse")
        self.config["probes"].append("different")
        self.assertRaises(RuntimeError, self.action, "apply")
        self.config["probes"].clear()
        self.evidence["capacity"][4]["files"]["neighbor"]["p95Ms"] = 4
        self.assertRaises(RuntimeError, self.action, "rehearse")
        self.assertRaises(RuntimeError, self.action, "apply")
        self.assertEqual(self.current, old)

    def test_requires_candidate_restart_proof(self):
        del self.evidence["upgrade"]["steps"][1]["restartPreserved"]
        self.assertRaisesRegex(RuntimeError, "candidate restart", self.action, "rehearse")
        self.assertEqual(self.current, old)

    def test_rejects_wrong_image_and_lost_session(self):
        self.evidence["upgrade"]["steps"][2]["sessionPreserved"] = False
        self.assertRaises(RuntimeError, self.action, "rehearse")
        self.current = new
        self.assertRaises(RuntimeError, self.action, "check")
        self.assertRaises(RuntimeError, self.action, "rollback")

    def test_probe_failure_before_and_after_activation(self):
        self.action("rehearse")
        self.ok = False
        self.assertRaises(RuntimeError, self.action, "apply")
        self.assertEqual(self.current, old)
        self.ok = True
        with patch.dict(operate.__globals__, verify=lambda _: {"ok": self.current == old, "checks": []}):
            self.assertRaises(RuntimeError, self.action, "apply")
            self.assertEqual(self.current, new)
            self.action("rollback")
        self.assertEqual(self.current, old)


if __name__ == "__main__":
    unittest.main()
