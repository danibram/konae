import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch


OPS = Path(__file__).resolve().parents[1]
permissions = runpy.run_path(str(OPS / "recovery-permissions.py"))
drill = runpy.run_path(str(OPS / "recovery-drill.py"))


class Canaries:
    def __init__(self, *, allow_reader_marker=False, deny_with_wrong_reason=False):
        self.allow_reader_marker = allow_reader_marker
        self.deny_with_wrong_reason = deny_with_wrong_reason
        self.objects = {}
        self.reader_markers = 0

    def run(self, command, *, env, **_):
        assert env["AWS_CONFIG_FILE"] == "fixture-profiles"
        assert env["AWS_EC2_METADATA_DISABLED"] == "true"
        assert "AWS_ACCESS_KEY_ID" not in env
        assert "AWS_SECRET_ACCESS_KEY" not in env
        profile = command[command.index("--profile") + 1]
        operation = command[command.index("s3api") + 1]
        key = command[command.index("--key") + 1]
        assert profile in {"writer", "reader"}
        if operation == "put-object" and profile == "writer":
            self.objects[key] = Path(command[command.index("--body") + 1]).read_bytes()
        elif operation == "get-object":
            assert profile == "reader"
            Path(command[-1]).write_bytes(self.objects[key])
        else:
            if profile == "reader" and operation == "delete-object" and "--version-id" not in command:
                self.reader_markers += 1
                if self.allow_reader_marker:
                    return subprocess.CompletedProcess(command, 0)
                if self.deny_with_wrong_reason:
                    return subprocess.CompletedProcess(command, 1, stderr=b"endpoint disconnected")
            api = {"put-object": "PutObject", "delete-object": "DeleteObject"}[operation]
            denial = f"An error occurred (AccessDenied) when calling the {api} operation".encode()
            return subprocess.CompletedProcess(command, 1, stderr=denial)
        return subprocess.CompletedProcess(command, 0, stdout=b'{"VersionId":"fixture-version"}')


class RecoveryToolsTest(unittest.TestCase):
    def run_permissions(self, canaries):
        args = SimpleNamespace(reader="reader", writer="writer", region="us-east-1", endpoint=None, bucket="fixture")
        with patch.dict(os.environ, {"AWS_CONFIG_FILE": "fixture-profiles", "AWS_ACCESS_KEY_ID": "inherited-test-id",
                                     "AWS_SECRET_ACCESS_KEY": "inherited-test-secret"}, clear=True):
            with patch.object(subprocess, "run", side_effect=canaries.run):
                return permissions["probe"](args)

    def test_reader_delete_markers_must_be_denied_for_both_canaries(self):
        canaries = Canaries()
        self.assertEqual(self.run_permissions(canaries), {
            "canariesReadBack": 2, "deniedDeleteRequests": 6, "deniedReaderWrites": 6,
        })
        self.assertEqual(canaries.reader_markers, 2)

    def test_reader_who_can_create_a_delete_marker_fails_the_probe(self):
        with self.assertRaisesRegex(permissions["ProbeFailure"], "^reader-wrote-canary$"):
            self.run_permissions(Canaries(allow_reader_marker=True))

    def test_a_transport_error_does_not_count_as_access_denied(self):
        with self.assertRaisesRegex(permissions["ProbeFailure"], "^access-denial-unconfirmed$"):
            self.run_permissions(Canaries(deny_with_wrong_reason=True))

    def test_malformed_health_shape_fails_with_a_controlled_reason(self):
        cases = [
            ([], "invalid-health-check"),
            ({"loadedDeployments": True, "version": "0.14.4"}, "deployment-count-mismatch"),
            ({"loadedDeployments": 1, "version": 42}, "unknown-version"),
        ]
        for health, reason in cases:
            with self.subTest(reason=reason):
                self.check_health_refusal(health, reason)

    def test_child_diagnostics_stay_out_of_public_reports(self):
        private_detail = "/private/fixture/child-diagnostic"
        timeout = subprocess.TimeoutExpired(["fixture", private_detail], 1, stderr=private_detail.encode())
        arguments = [
            "recovery-drill.py", "--binary", "fixture", "--binary-sha256", "fixture",
            "--source", "fixture", "--copy", "fixture", "--witness", "fixture",
            "--scenario", "primary", "--material", "lab",
        ]
        output = io.StringIO()
        with patch.object(sys, "argv", arguments), patch.object(sys, "platform", "darwin"), patch.object(os, "geteuid", return_value=1000):
            with patch.object(os, "umask"), patch.object(drill["resource"], "setrlimit"), contextlib.redirect_stdout(output):
                with patch.dict(drill["main"].__globals__, {"exercise": Mock(side_effect=timeout)}):
                    self.assertEqual(drill["main"](), 1)
        self.assertNotIn(private_detail, output.getvalue())
        report = json.loads(output.getvalue())
        self.assertEqual((report["result"], report["reason"]), ("failed", "TimeoutExpired"))

    def check_health_refusal(self, health, reason):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            point = "2026-03-04T05-06-07.123Z"
            source = root / "copies"
            (source / point).mkdir(parents=True)
            (source / "revocations").mkdir()
            binary = root / "kernel"
            binary.write_bytes(b"fixture")
            args = SimpleNamespace(binary=binary, binary_sha256=hashlib.sha256(b"fixture").hexdigest(),
                                   size_gib=1, copy=point, witness="a" * 64, source=str(source), endpoint=None)
            scratch = root / "scratch"
            scratch.mkdir()
            responses = [
                SimpleNamespace(returncode=0, stdout=b"1 Deployments, 2 files, checksums verified\nApplied the revocation record: 1 rows changed"),
                SimpleNamespace(returncode=0, stdout=json.dumps(health).encode()),
            ]
            with patch.dict(drill["exercise"].__globals__, {
                "volume": lambda *_: contextlib.nullcontext(scratch),
                "restricted": lambda *_: responses.pop(0),
            }):
                with self.assertRaisesRegex(drill["DrillFailure"], f"^{reason}$"):
                    drill["exercise"](args, {})


if __name__ == "__main__":
    unittest.main()
