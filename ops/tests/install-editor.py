import hashlib
import json
from pathlib import Path
import runpy
import tempfile
import unittest

install = runpy.run_path(str(Path(__file__).parents[1] / "install-editor.py"))["install"]


def build(root, version):
    source = root / version
    (source / "assets").mkdir(parents=True)
    (source / "index.html").write_text(f'<script type="module" src="/assets/{version}.js"></script>')
    (source / f"assets/{version}.js").write_text(f'import("./{version}-lazy.js")')
    (source / f"assets/{version}-lazy.js").write_text(f'export default "{version}"')
    inventory(source)
    return source


def inventory(source):
    digests = {item.relative_to(source).as_posix(): hashlib.sha256(item.read_bytes()).hexdigest()
               for item in source.rglob("*") if item.is_file() and item.name != "editor-sha256.json"}
    (source / "editor-sha256.json").write_text(json.dumps(digests))


class EditorActivation(unittest.TestCase):
    def test_incomplete_or_corrupt_build_keeps_the_served_tree(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            active = root / "editor"
            previous = build(root, "first")
            install(previous, active)
            candidate = build(root, "next")
            lazy = candidate / "assets/next-lazy.js"
            for corrupt in (lambda: lazy.write_text("changed"), lazy.unlink):
                corrupt()
                with self.assertRaisesRegex(ValueError, "inventory"):
                    install(candidate, active)
                self.assertEqual((active / "index.html").read_bytes(), (previous / "index.html").read_bytes())
                self.assertFalse((active / "assets/next.js").exists())

    def test_even_a_complete_build_cannot_replace_an_immutable_asset(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            active = root / "editor"
            install(build(root, "first"), active)
            candidate = build(root, "next")
            (candidate / "assets/first.js").write_text("different")
            inventory(candidate)
            with self.assertRaisesRegex(ValueError, "immutable"):
                install(candidate, active)

    def test_refuse_an_index_without_a_script(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            candidate = build(root, "next")
            (candidate / "index.html").write_text('<link href="/assets/next.js">')
            inventory(candidate)
            with self.assertRaises(ValueError):
                install(candidate, root / "editor")


if __name__ == "__main__":
    unittest.main()
