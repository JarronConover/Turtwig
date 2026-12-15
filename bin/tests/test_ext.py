"""bin/ext: rust/extensions.toml decides what the generated crates and SDK file hold."""
import shutil, subprocess, sys, tempfile, unittest
from pathlib import Path

BIN = Path(__file__).resolve().parent.parent


class Ext(unittest.TestCase):
    def setUp(self):
        self.root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.root)
        (self.root / "bin").mkdir()
        shutil.copy(BIN / "ext", self.root / "bin/ext")
        self.rust = self.root / "rust"
        self.rust.mkdir()
        (self.rust / "extensions.toml").write_text("# note\n\n[extensions]\n")
        self.crate("page-view", sdk=True)
        self.crate("plain")
        self.ok("sync")

    def crate(self, name, sdk=False):
        d = self.rust / "ext" / name
        d.mkdir(parents=True)
        (d / "Cargo.toml").write_text(f'[package]\nname = "abox-ext-{name}"\n')
        if sdk:
            (d / "sdk.rs").write_text("pub fn hi() {}\n")

    def run_ext(self, *a):
        return subprocess.run([sys.executable, str(self.root / "bin/ext"), *a], capture_output=True, text=True)

    def ok(self, *a):
        r = self.run_ext(*a)
        self.assertEqual(r.returncode, 0, r.stderr)
        return r.stdout

    def read(self, p):
        return (self.rust / p).read_text()

    def test_add_links_the_crate_and_its_sdk_and_remove_undoes_it(self):
        before = {p: self.read(p) for p in ("exts/Cargo.toml", "exts/src/lib.rs", "script-sdk/src/ext.rs", "extensions.toml")}
        self.ok("add", "page-view")
        self.ok("add", "plain", "ext/plain")
        self.assertEqual(self.ok("list").split(), ["page-view", "ext/page-view", "plain", "ext/plain"])
        self.assertIn('abox-ext-page-view = { path = "../ext/page-view" }', self.read("exts/Cargo.toml"))
        self.assertIn("&abox_ext_page_view::EXT", self.read("exts/src/lib.rs"))
        sdk = self.read("script-sdk/src/ext.rs")
        self.assertIn('#[path = "../../ext/page-view/sdk.rs"]', sdk)
        self.assertNotIn("plain", sdk)
        self.ok("check")
        self.ok("remove", "page-view")
        self.ok("remove", "plain")
        self.assertEqual(before, {p: self.read(p) for p in before})

    def test_a_bad_add_changes_nothing(self):
        before = self.read("extensions.toml")
        for args in (["missing"], ["Bad Name"], ["plain", '../x"; evil']):
            self.assertNotEqual(self.run_ext("add", *args).returncode, 0, args)
        self.assertEqual(self.read("extensions.toml"), before)
        self.ok("check")

    def test_check_fails_when_a_generated_file_is_stale(self):
        (self.rust / "exts/src/lib.rs").write_text("edited by hand")
        r = self.run_ext("check")
        self.assertEqual(r.returncode, 1)
        self.assertIn("rust/exts/src/lib.rs", r.stderr)


if __name__ == "__main__":
    unittest.main()
