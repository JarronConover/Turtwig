"""bin/install with stand-ins for the Mac's tools: what it asks for, and that it leaves an a.box that is here alone."""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

BIN = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(BIN))
import abxcfg  # noqa: E402


class Install(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="install-test-")).resolve()
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.home, self.repo, self.tools = self.tmp / "home", self.tmp / "core", self.tmp / "tools"
        for d in (self.home, self.repo / "bin", self.repo / "rust/app", self.tools, self.tmp / "rust/lib/rustlib/wasm32-unknown-unknown"):
            d.mkdir(parents=True)
        for f in ("install", "abxcfg.py", "env.sh"):
            shutil.copy2(BIN / f, self.repo / "bin" / f)
        (self.repo / "rust/app/bundle.sh").write_text(f"#!/bin/sh\necho built >> {self.tmp}/did\nmkdir -p {self.repo}/rust/target/release && : > {self.repo}/rust/target/release/agent-box\n")
        (self.repo / "rust/app/bundle.sh").chmod(0o755)
        for name, body in {"uname": "echo Darwin", "xcode-select": "echo /clt", "cargo": ":", "rustc": f"echo {self.tmp}/rust", "cmake": ":",
                           "open": f"echo opened >> {self.tmp}/did"}.items():
            self.tool(name, body)
        for real in ("bash", "sh", "sed", "dirname", "mkdir", "python3"):  # nothing else: what is missing here is missing
            (self.tools / real).symlink_to(shutil.which(real))
        self.settings = self.home / ".agent-box/state/settings"

    def tool(self, name, body):
        (self.tools / name).write_text(f"#!/bin/sh\n{body}\n")
        (self.tools / name).chmod(0o755)

    def run_it(self, *args, repo=None):
        r = subprocess.run([str((repo or self.repo) / "bin/install"), *args], capture_output=True, text=True, stdin=subprocess.DEVNULL,
                           env={"HOME": str(self.home), "PATH": str(self.tools)})
        return r.returncode, r.stdout + r.stderr

    def did(self):
        return (self.tmp / "did").read_text().split() if (self.tmp / "did").exists() else []

    def test_says_everything_that_is_missing_and_builds_nothing(self):
        for t in ("cargo", "cmake"):
            (self.tools / t).unlink()
        self.tool("xcode-select", "exit 2")
        if any(Path(d, t).exists() for d in ("/usr/local/bin", "/opt/homebrew/bin") for t in ("cargo", "cmake")):
            self.skipTest("this machine has them where install looks")
        code, out = self.run_it()
        self.assertEqual((code, self.did()), (1, []), out)
        for text in ("xcode-select --install", "sh.rustup.rs", "wasm32-unknown-unknown", "brew install cmake", "run this again"):
            self.assertIn(text, out)

    def test_the_wasm_target(self):
        shutil.rmtree(self.tmp / "rust")
        code, out = self.run_it("--check")
        self.assertEqual(code, 1)
        self.assertIn("rustup target add wasm32-unknown-unknown", out)

    def test_a_new_box_elsewhere_knows_where_it_is_and_starts_bare(self):
        code, out = self.run_it()
        self.assertEqual((code, self.did()), (0, ["built", "opened"]), out)
        self.assertFalse(json.loads((self.settings / "box.json").read_text())["existing"])
        s = abxcfg.jsonc((self.settings / "settings.jsonc").read_text())
        self.assertEqual(s["app"]["source_dir"], str(self.repo))
        self.assertEqual(abxcfg.box_layers(self.settings), [])
        self.assertEqual(self.run_it()[0], 0, "again, to rebuild")

    def test_a_new_box_at_the_usual_place_needs_no_settings(self):
        usual = self.home / "dev/agent-box"
        usual.parent.mkdir()
        shutil.copytree(self.repo, usual)
        code, out = self.run_it(repo=usual)
        self.assertEqual((code, self.settings.exists()), (0, False), out)

    def test_an_a_box_that_is_here_is_left_alone(self):
        self.settings.mkdir(parents=True)
        (self.settings / "settings.jsonc").write_text('{ "theme": {} } // mine\n')
        code, out = self.run_it()
        self.assertEqual((code, self.did()), (1, []), out)
        self.assertIn(f"core move plan --from {self.home}/dev/agent-box", out)
        self.assertEqual((self.settings / "settings.jsonc").read_text(), '{ "theme": {} } // mine\n')
        code, out = self.run_it("--yes")
        self.assertEqual((code, self.did()), (0, ["built", "opened"]), out)
        self.assertEqual((self.settings / "settings.jsonc").read_text(), '{ "theme": {} } // mine\n')

    def test_an_a_box_built_somewhere_its_settings_do_not_say(self):
        """Core cloned to the usual place, next to a fork that is kept elsewhere."""
        usual = self.home / "dev/agent-box"
        usual.parent.mkdir()
        shutil.copytree(self.repo, usual)
        (self.home / "Applications/a.box.app").mkdir(parents=True)
        code, out = self.run_it(repo=usual)
        self.assertEqual((code, self.did()), (1, []), out)
        self.assertIn("built from another folder", out)
        self.assertIn("core move plan --from THAT_FOLDER", out)
        (usual / "rust/target/release").mkdir(parents=True)
        (usual / "rust/target/release/agent-box").touch()
        self.assertEqual(self.run_it(repo=usual)[0], 0, "its own build: again, to rebuild")

    def test_not_on_a_mac(self):
        self.tool("uname", "echo Linux")
        self.assertEqual(self.run_it()[0], 1)


if __name__ == "__main__":
    unittest.main()
