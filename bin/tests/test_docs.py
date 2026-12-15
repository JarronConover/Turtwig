"""The examples in docs/building-on-core.md: they parse, go onto core's defaults without a problem, and name things that exist.
(Compiling them: ABOX_DOCS_CARGO=1, a few minutes the first time.)"""
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

BIN = Path(__file__).resolve().parent.parent
ROOT = BIN.parent
sys.path.insert(0, str(BIN))
import abxcfg  # noqa: E402
import settings_port  # noqa: E402
from jsonc import jsonc_load  # noqa: E402

EXAMPLES = dict(re.findall(r"<!-- example: (\S+) -->\n```\w+\n(.*?)```", (ROOT / "docs/building-on-core.md").read_text(), re.S))


class Docs(unittest.TestCase):
    def test_the_settings_go_onto_core(self):
        core = abxcfg.app_defaults(ROOT)
        for name in ("settings.jsonc", "packages/day/settings.jsonc"):
            out, problems = settings_port.effective(core, jsonc_load(EXAMPLES[name]))
            self.assertEqual(problems, [], name)
            self.assertIn("Counter" if name == "settings.jsonc" else "DayList", str(out["components"].keys()) + str(out["views"]))

    def test_the_package_names_its_files(self):
        p = jsonc_load(EXAMPLES["packages/day/package.json"])
        for f in [p["settings"], *(s["file"] for s in p["scripts"])]:
            self.assertIn(f"packages/day/{f}", EXAMPLES)

    def test_actions_the_settings_use_are_in_the_scripts(self):
        for settings, script, action in (("settings.jsonc", "scripts/counter.rs", "counter.add"), ("packages/day/settings.jsonc", "packages/day/scripts/day.rs", "day.add")):
            self.assertIn(f'"{action}"', EXAMPLES[settings])
            self.assertIn(f'ab::action("{action}"', EXAMPLES[script])

    def test_what_the_text_names_is_there(self):
        for path in ("bin/abx", "bin/ext", "bin/core", "bin/store-checkout", "core-paths.txt", "packages/abox-classic", "rust/ext-api/src/lib.rs", "rust/script-sdk/src/lib.rs"):
            self.assertTrue((ROOT / path).exists(), path)

    @unittest.skipUnless(os.environ.get("ABOX_DOCS_CARGO"), "set ABOX_DOCS_CARGO=1 to compile the examples")
    def test_the_scripts_compile(self):
        with tempfile.TemporaryDirectory() as t:
            for name in ("scripts/counter.rs", "packages/day/scripts/day.rs"):
                d = Path(t) / Path(name).stem
                (d / "src").mkdir(parents=True)
                (d / "Cargo.toml").write_text(f'[package]\nname = "{d.name}"\nversion = "0.1.0"\nedition = "2021"\n[lib]\ncrate-type = ["cdylib"]\n'
                                              f'[dependencies]\nab = {{ path = "{ROOT}/rust/script-sdk" }}\n[workspace]\n')
                (d / "src/script.rs").write_text(EXAMPLES[name])
                (d / "src/lib.rs").write_text('#![allow(unused_imports, dead_code)]\nuse ab::{json, Value};\ninclude!("script.rs");\nab::script!(init);\n')
                r = subprocess.run([shutil.which("cargo") or str(Path.home() / ".cargo/bin/cargo"), "build", "-q", "--target", "wasm32-unknown-unknown", "--target-dir", f"{t}/target"],
                                   cwd=d, capture_output=True, text=True)
                self.assertEqual(r.returncode, 0, r.stderr)


if __name__ == "__main__":
    unittest.main()
