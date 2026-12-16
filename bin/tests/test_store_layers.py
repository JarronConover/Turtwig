"""What a layer adds to store-checkout (bin/store_layers.py), with made-up layers in a folder of their own."""
import contextlib
import io
import json
import os
import subprocess
import sys
import tempfile
import types
import unittest
from pathlib import Path
from unittest import mock

BIN = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(BIN))
import store_layers as layers  # noqa: E402


class LayerTests(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory(prefix="store-layers-")
        self.addCleanup(t.cleanup)
        self.tmp, self.settings = Path(t.name), Path(t.name) / "settings"
        self.settings.mkdir()
        for p in (mock.patch.object(layers, "PACKAGES", self.tmp / "packages"), mock.patch.object(layers, "loaded", {}), mock.patch.object(sys, "path", list(sys.path))):
            p.start()
            self.addCleanup(p.stop)
        self.layer("looks", {"settings": "settings.jsonc"})
        self.layer("extra", {"store": {"code": "extra.py", "commands": ["wave"]}}, "def capabilities(box, core):\n    return {'runner:wave'}\n")
        self.box = types.SimpleNamespace(settings=self.settings)

    def layer(self, name, package, code=None):
        d = self.tmp / "packages" / name
        d.mkdir(parents=True)
        (d / "package.json").write_text(json.dumps({"name": name, **package}))
        if code is not None:
            (d / "extra.py").write_text(code)

    def have(self, *names):
        (self.settings / "settings.jsonc").write_text(json.dumps({"layers": names}))

    def caps(self):
        return list(layers.call(self.box, "capabilities", self.box, None))

    def test_its_code_runs_only_while_the_box_has_it(self):
        self.have("looks")
        self.assertEqual((self.caps(), layers.loaded), ([], {}))
        self.have("looks", "extra")
        self.assertEqual(self.caps(), [{"runner:wave"}])
        self.assertEqual(list(layers.call(self.box, "idle", self.box, None)), [])  # it has no such function
        self.have("looks")
        self.assertEqual(self.caps(), [])

    def test_one_that_is_off_is_named_in_one_sentence(self):
        self.have("looks")
        self.assertEqual(layers.needed_for(self.settings, "wave"), "`wave` is part of the layer extra, which is off on this box; `bin/store-checkout turn-on extra` turns it on.")
        self.assertIsNone(layers.needed_for(self.settings, "run"))
        self.assertIsNone(layers.needed_for(self.settings, None))
        self.have("extra")
        self.assertIsNone(layers.needed_for(self.settings, "wave"))

    def test_turning_one_on_keeps_the_rest_of_the_file(self):
        f = self.settings / "settings.jsonc"
        f.write_text('{\n  // mine\n  "theme": { "accent": "#fff" }\n}\n')  # in use from before layers, so it has those of abxcfg.IN_USE
        layers.turn_on(self.settings, "extra")
        self.assertIn("// mine", f.read_text())
        self.assertEqual(layers.abxcfg.box_layers(self.settings), ["abox-classic", "store-tools", "extra"])
        before = f.read_text()
        self.assertIn("already", layers.turn_on(self.settings, "extra"))
        self.assertEqual(f.read_text(), before)
        for name in ("looks", "nope", "../extra"):
            with self.assertRaises(ValueError):
                layers.turn_on(self.settings, name)

    def test_one_that_is_broken_keeps_nothing_else_from_working(self):
        self.layer("broken", {"store": {"code": "extra.py"}}, "import nothing_like_it\n")
        self.layer("outside", {"store": {"code": "../extra/extra.py"}})
        (self.tmp / "packages/garbage").mkdir()
        (self.tmp / "packages/garbage/package.json").write_text("{")
        self.have("broken", "outside", "garbage", "gone", "extra")
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            self.assertEqual(self.caps(), [{"runner:wave"}])
            self.caps()
        self.assertEqual(err.getvalue().count("broken didn't load"), 1)

    def test_the_command_line_names_the_layer(self):
        self.have()
        command = next(c for t in json.loads(subprocess.run([sys.executable, "-c", f"import sys, json; sys.path.insert(0, {str(BIN)!r}); import store_layers; "
                                                              "print(json.dumps(list(store_layers.offered().values())))"], capture_output=True, text=True).stdout) for c in t["commands"])
        p = subprocess.run([sys.executable, str(BIN / "store-checkout"), "--settings-dir", str(self.settings), command], capture_output=True, text=True,
                           env={**os.environ, "HOME": str(self.tmp)})
        self.assertEqual((p.returncode, p.stderr.count("\n")), (1, 1))
        self.assertIn("bin/store-checkout turn-on ", p.stderr)


if __name__ == "__main__":
    unittest.main()
