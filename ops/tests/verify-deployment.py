import os
from pathlib import Path
import runpy
import unittest
from unittest.mock import patch

verify = runpy.run_path(str(Path(__file__).parents[1] / "verify-deployment.py"))["verify"]


class Verification(unittest.TestCase):
    def test_refuse_empty_or_health_only(self):
        for probes in ([], [{"kind": "health"}]):
            with self.assertRaises(ValueError):
                verify(probes)

    def test_refuse_untrusted_transport(self):
        for url in ("http://example.org", "https://user:token@example.org", "file:///tmp/x"):
            result = verify([{"kind": kind, "url": url, "name": kind} for kind in ("page", "health")])
            self.assertFalse(result["ok"])
            self.assertNotIn("token", str(result))

    def test_do_not_expose_private_responses(self):
        checks = [{"kind": "health", "name": "process", "url": "https://example.org"},
                  {"kind": "page", "name": "publication", "url": "https://example.org", "sha256": "bad"},
                  {"kind": "query", "name": "row", "url": "https://example.org", "action": "entries.mine",
                   "cookieEnv": "TEST_SESSION", "expected": []}]
        with patch.dict(os.environ, TEST_SESSION="session=secret"), patch.dict(
            verify.__globals__, fetch=lambda *args: b'{"ok":true,"rows":"sensitive"}'
        ):
            result = verify(checks)
        self.assertEqual([True, False, False], [row["ok"] for row in result["checks"]])
        self.assertNotIn("secret", str(result))
        self.assertNotIn("sensitive", str(result))


if __name__ == "__main__":
    unittest.main()
