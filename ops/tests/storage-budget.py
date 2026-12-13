import os
from pathlib import Path
import runpy
import tempfile
import unittest

budget = runpy.run_path(str(Path(__file__).parents[1] / "storage-budget.py"))


class Budget(unittest.TestCase):
    def test_per_app_limits_include_journals_without_disclosing_names(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            for name in ("abc/data/live.sqlite", "abc/data/live.sqlite-wal", "xyz/data/usage.sqlite"):
                file = root / "apps" / name
                file.parent.mkdir(parents=True, exist_ok=True)
                file.write_bytes(b"x" * 8192)
            result = budget["measure"](root)
            self.assertNotIn("abc", str(result))
            largest = sum(p.stat().st_blocks * 512 for p in (root / "apps/abc/data").iterdir())
            self.assertEqual(result["maxAppSQLiteBytes"], largest)
            self.assertEqual(budget["evaluate"](result, {"maxAppSQLiteBytes": largest, "maxAppBytes": largest-1}),
                             ["maxAppBytes"])

    def test_isolate_classes_and_skip_links(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            for name in (".s3-app-quarantine/old", "apps/demo/dist/file", "apps/demo/data/data.sqlite-wal"):
                path = root / name
                path.parent.mkdir(parents=True)
                path.write_bytes(b"x" * 8192)
            os.link(path, path.parent / "other.sqlite-wal")
            (root / "link").symlink_to(root)
            result = budget["measure"](root)
            self.assertEqual(set(result["bytes"]), {"quarantine", "builds", "journals"})
            self.assertEqual(result["bytes"]["journals"], path.stat().st_blocks * 512)
            self.assertEqual(budget["evaluate"](result, {"freeBytes": 0}), [])
            self.assertEqual(budget["evaluate"](result, {"freeBytes": result["freeBytes"]+1}), ["freeBytes"])
            with self.assertRaises(ValueError):
                budget["evaluate"](result, {"unknown": 10})


if __name__ == "__main__":
    unittest.main()
