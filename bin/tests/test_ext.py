"""bin/ext: rust/extensions.toml decides what the generated crates and SDK file hold."""
import json, os, shutil, socket, subprocess, sys, tempfile, threading, unittest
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
        for f, text in {"Cargo.toml": '[workspace]\n[patch.crates-io]\nx = { path = "vendor/x" }\n', "Cargo.lock": "# lock\n",
                        "app/src/main.rs": "", "script-sdk/Cargo.toml": "", "script-sdk/src/lib.rs": ""}.items():
            (self.rust / f).parent.mkdir(parents=True, exist_ok=True)
            (self.rust / f).write_text(text)
        self.home = self.root / "home"
        self.settings = self.root / "settings"
        self.crate("page-view", sdk=True)
        self.crate("plain")
        self.crate("terminal", daemon=True, offers='nodes = ["terminal"]\nactions = ["terminal.new", "terminal.close"]\n')
        self.ok("sync")

    def crate(self, name, sdk=False, daemon=False, offers=""):
        d = self.rust / "ext" / name
        d.mkdir(parents=True)
        (d / "Cargo.toml").write_text(f'[package]\nname = "abox-ext-{name}"\n' + (f"\n[package.metadata.abox]\n{offers}\n[dependencies]\n" if offers else ""))
        if sdk:
            (d / "sdk.rs").write_text("pub fn hi() {}\n")
        if daemon:
            (d / "daemon").mkdir()
            (d / "daemon/Cargo.toml").write_text(f'[package]\nname = "abox-ext-{name}-daemon"\n')

    def run_ext(self, *a, **more):
        env = {**os.environ, "AGENT_BOX_HOME": str(self.home), "AGENT_BOX_SETTINGS_DIR": str(self.settings),
               "PATH": f"{self.root / 'tools'}:{os.environ['PATH']}"}
        env.pop("ABOX_CARGO_WRAP", None)
        env.pop("ABOX_LAYERS", None)
        env.pop("CARGO_TARGET_DIR", None)
        env.update(more)
        return subprocess.run([sys.executable, str(self.root / "bin/ext"), *a], capture_output=True, text=True, env=env)

    def write(self, f, v):
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_text(v if isinstance(v, str) else json.dumps(v))

    def names(self):
        """What `list --layers` names."""
        return self.ok("list", "--layers").split()[::2]

    def ok(self, *a, **env):
        r = self.run_ext(*a, **env)
        self.assertEqual(r.returncode, 0, r.stderr)
        return r.stdout

    def read(self, p):
        return (self.rust / p).read_text()

    def test_add_links_the_crate_and_its_sdk_and_remove_undoes_it(self):
        before = {p: self.read(p) for p in ("exts/Cargo.toml", "exts/src/lib.rs", "exts-daemon/Cargo.toml", "exts-daemon/src/lib.rs", "script-sdk/src/ext.rs", "extensions.toml")}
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

    def test_a_daemon_half_goes_into_the_daemons_crate_only(self):
        self.ok("add", "plain")
        self.ok("add", "terminal")
        self.assertIn('abox-ext-terminal-daemon = { path = "../ext/terminal/daemon" }', self.read("exts-daemon/Cargo.toml"))
        self.assertIn("&abox_ext_terminal_daemon::EXT", self.read("exts-daemon/src/lib.rs"))
        self.assertNotIn("plain", self.read("exts-daemon/Cargo.toml") + self.read("exts-daemon/src/lib.rs"))
        self.assertNotIn("daemon", self.read("exts/Cargo.toml"))

    def test_an_extension_left_out_is_still_known_by_what_it_offers(self):
        self.assertIn('("terminal", &["terminal", "terminal.new", "terminal.close"])', self.read("exts/src/lib.rs"))
        self.assertIn("EXTS: &[&dyn abox_ext::AppExt] = &[];", self.read("exts/src/lib.rs"))

    # What a box is, and so what its build needs.

    def test_a_box_from_before_layers_gets_the_terminal(self):
        for f in ("settings.jsonc", "ui-state.json", "designer-session"):
            with self.subTest(f):
                self.write(self.settings / f, "{}")
                self.assertEqual(self.names(), ["terminal"])
                shutil.rmtree(self.settings)

    def test_first_start_says_whether_the_box_was_in_use(self):
        self.write(self.settings / "settings.jsonc", "{}")
        self.write(self.settings / "box.json", {"version": 1, "existing": False, "steps": ["layers"]})
        self.assertEqual(self.names(), [])
        # A box in use before layers has the classic one until its `layers` says otherwise.
        self.write(self.settings / "box.json", {"version": 1, "existing": True, "steps": ["layers"]})
        self.assertEqual(self.names(), ["terminal"])
        self.write(self.settings / "settings.jsonc", '{ "layers": [')
        self.assertEqual(self.names(), ["terminal"], "a file that can't be read says nothing")
        self.write(self.settings / "settings.jsonc", {"layers": []})
        self.assertEqual(self.names(), [])

    def test_layers_bring_what_their_packages_list(self):
        self.write(self.root / "packages/pages/package.json", {"extensions": ["page-view"]})
        self.write(self.root / "packages/abox-classic/package.json", {"extensions": ["terminal", "plain"]})
        self.write(self.settings / "settings.jsonc", '{\n  // mine: "layers": []\n  "layers": ["abox-classic", "pages", "gone",],\n}')
        r = self.run_ext("list", "--layers")
        self.assertEqual(r.stdout.split()[::2], ["terminal", "plain", "page-view"])
        self.assertIn("no package gone", r.stderr)
        self.write(self.settings / "settings.jsonc", '{\n  // "layers": ["abox-classic"],\n  "layers": ["pages"],\n  "theme": { "accent": \n}')
        self.assertEqual(self.names(), ["page-view"], "a typo elsewhere doesn't hide them")
        self.write(self.settings / "settings.jsonc", {"layers": []})
        self.assertEqual(self.names(), [])
        self.assertEqual(self.ok("list"), "")

    def cargo(self, *a, **env):
        """`ext cargo`, with a cargo that writes down how it was called."""
        self.write(self.root / "tools/cargo", f'#!/bin/sh\npwd > "{self.root}/called"\nprintf "%s\\n" "$@" >> "{self.root}/called"\n')
        (self.root / "tools/cargo").chmod(0o755)
        self.ok("cargo", *a, **env)
        return (self.root / "called").read_text().splitlines()

    def test_cargo_builds_what_the_layers_need_and_leaves_the_checkout_alone(self):
        self.write(self.settings / "settings.jsonc", {"layers": ["abox-classic"]})
        before = {p: p.read_text() for p in self.rust.rglob("*") if p.is_file()}
        cwd, *args = self.cargo("build", "-p", "agent-box-app", "--", "x")
        boxed = self.rust / "target/boxed/rust"
        self.assertEqual(cwd, str(self.rust.resolve()))
        self.assertEqual(args, ["build", "-p", "agent-box-app", "--manifest-path", str(boxed.resolve() / "Cargo.toml"), "--target-dir", str(self.rust.resolve() / "target"), "--", "x"])
        self.assertEqual(before, {p: p.read_text() for p in before})
        self.assertIn("&abox_ext_terminal::EXT", (boxed / "exts/src/lib.rs").read_text())
        self.assertIn("&abox_ext_terminal_daemon::EXT", (boxed / "exts-daemon/src/lib.rs").read_text())
        self.assertIn(f'path = "{self.rust.resolve()}/vendor/x"', (boxed / "Cargo.toml").read_text())
        self.assertEqual((boxed / "app").resolve(), (self.rust / "app").resolve())
        # A second build touches nothing (cargo would build it again), and follows what the checkout gained and lost.
        stamp = (boxed / "exts/src/lib.rs").stat().st_mtime_ns
        self.write(self.rust / "new/Cargo.toml", "")
        shutil.rmtree(self.rust / "ext/plain")
        self.cargo("build")
        self.assertEqual((boxed / "exts/src/lib.rs").stat().st_mtime_ns, stamp)
        self.assertTrue((boxed / "new/Cargo.toml").exists())

    def test_checkouts_that_share_a_target_folder_keep_out_of_each_others_way(self):
        self.write(self.settings / "settings.jsonc", {"layers": ["abox-classic"]})
        shared = self.root / "shared"
        args = self.cargo("build", "-p", "agent-box-app", CARGO_TARGET_DIR=str(shared))
        manifest = Path(args[args.index("--manifest-path") + 1])
        self.assertEqual((args[-1], manifest.parents[2]), (str(shared), shared))
        self.assertNotEqual(manifest.parents[1].name, "boxed")
        self.assertFalse((self.rust / "target").exists())

    def test_all_has_every_extension_here(self):
        self.write(self.settings / "settings.jsonc", {"layers": []})
        self.assertIn("--manifest-path", self.cargo("--all", "build"))
        made = (self.rust / "target/boxed/rust/exts/src/lib.rs").read_text()
        self.assertEqual([n for n in ("page_view", "plain", "terminal") if f"&abox_ext_{n}::EXT" in made], ["page_view", "plain", "terminal"])

    def test_layers_can_be_named_where_the_settings_cannot_be_read(self):
        self.write(self.settings / "settings.jsonc", {"layers": []})
        self.assertIn("--manifest-path", self.cargo("build", ABOX_LAYERS="abox-classic"))
        self.write(self.settings / "settings.jsonc", {"layers": ["abox-classic"]})
        self.assertNotIn("--manifest-path", self.cargo("build", ABOX_LAYERS=""))

    def test_cargo_is_plain_cargo_when_the_list_has_it_all(self):
        self.ok("add", "terminal")
        self.write(self.settings / "settings.jsonc", {"layers": ["abox-classic"]})
        self.assertEqual(self.cargo("build", "-p", "agent-box-app")[1:], ["build", "-p", "agent-box-app"])
        self.assertFalse((self.rust / "target/boxed").exists())

    def test_a_daemon_for_another_machines_app_can_run_terminals(self):
        self.assertIn("--manifest-path", self.cargo("build", "-p", "agent-boxd"))
        self.assertNotIn("--manifest-path", self.cargo("build", "-p", "agent-box-app", "-p", "agent-boxd"), "a new box's app")

    def test_a_needed_extension_that_is_not_here_fails_the_build(self):
        self.write(self.root / "packages/abox-classic/package.json", {"extensions": ["missing"]})
        self.write(self.settings / "settings.jsonc", {"layers": ["abox-classic"]})
        r = self.run_ext("cargo", "build")
        self.assertEqual(r.returncode, 1)
        self.assertIn("missing: no crate", r.stderr)

    def test_end_daemon_ends_only_this_boxs(self):
        # It was `pkill -f '[a]gent-boxd run'`: an update of a test copy ended the daemon of the a.box in use.
        code = "import socket, sys, time; s = socket.socket(socket.AF_UNIX); s.bind(sys.argv[1]); s.listen(); print(1, flush=True); time.sleep(60)"
        def daemon(home):
            home.mkdir(parents=True)
            p = subprocess.Popen([sys.executable, "-c", code, "boxd.sock", "agent-boxd run"], cwd=home, stdout=subprocess.PIPE)
            self.addCleanup(lambda: (p.kill(), p.wait(), p.stdout.close()))
            p.stdout.readline()
            return p
        self.ok("end-daemon")  # none runs
        mine, other = daemon(self.home), daemon(self.root / "other")
        self.ok("end-daemon")
        self.assertIsNotNone(mine.wait(10))
        self.assertIsNone(other.poll())
        self.ok("end-daemon")  # its socket is still there, nobody on it

    def test_nothing_ends_a_daemon_by_name(self):
        for f in (BIN / "store-checkout", BIN / "ext", BIN.parent / "rust/app/src/workspace.rs"):
            self.assertNotRegex(f.read_text(), r"pkill[^\n]*gent-boxd", f.name)

    def renewed(self, hello):
        """Whether `renew-daemon` ends a daemon that answers `hello` so."""
        self.home.mkdir(exist_ok=True)
        old = subprocess.Popen(["sleep", "60"])
        self.addCleanup(old.wait)
        self.addCleanup(old.kill)
        with socket.socket(socket.AF_UNIX) as s:
            s.bind(str(self.home / "boxd.sock"))
            s.listen(1)

            def answer():
                conn, _ = s.accept()
                with conn:
                    conn.makefile().readline()
                    conn.sendall(json.dumps({"id": 1, "result": {**hello, "pid": old.pid}}).encode() + b"\n")

            t = threading.Thread(target=answer)
            t.start()
            self.ok("renew-daemon")
            t.join()
        (self.home / "boxd.sock").unlink()
        try:
            return old.wait(0.3) is not None
        except subprocess.TimeoutExpired:
            return False

    def test_a_daemon_without_a_needed_extension_makes_way(self):
        self.write(self.settings / "settings.jsonc", {"layers": ["abox-classic"]})
        self.assertTrue(self.renewed({"extensions": []}))
        self.assertFalse(self.renewed({"extensions": ["terminal"]}))
        self.assertFalse(self.renewed({}), "one from before extensions has terminals built in")
        self.write(self.settings / "settings.jsonc", {"layers": []})
        self.assertFalse(self.renewed({"extensions": []}))


class Checkout(unittest.TestCase):
    """This checkout itself."""

    def test_the_classic_layer_asks_for_the_terminal(self):
        f = BIN.parent / "packages/abox-classic/package.json"
        if not f.is_file():
            self.skipTest("no classic layer here")
        self.assertIn("terminal", json.loads(f.read_text())["extensions"])


if __name__ == "__main__":
    unittest.main()
