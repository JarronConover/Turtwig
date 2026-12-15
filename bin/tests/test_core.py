"""bin/core on a box that is on core: status, update, undo, split, defaults."""
import json
import shutil
import signal
import subprocess
import sys
import time
import unittest
from unittest import mock

from core_fixture import BIN, WORKSPACE, CoreCase, jsonc, IN_CORE


class Status(CoreCase):
    def setUp(self):
        super().setUp()
        (self.settings / "box.json").write_text('{"version": 1, "existing": false}')  # a box that started out on core

    def test_says_where_the_box_is(self):
        box = self.clone(self.core_url, "box")
        mine = self.commit(box, "My own part", {"rust/app/src/mine.rs": "pub fn mine() {}\n"})
        new = self.next_core("Faster", {"rust/app/src/fast.rs": "pub fn fast() {}\n"})
        s = self.run_core(box, "status")
        self.assertEqual((s["coreSha"], s["behind"], s["mainSha"]), (self.core, 0, mine), "by the last fetch")
        s = self.run_core(box, "status", "--fetch")
        self.assertEqual((s["coreSha"], s["behind"], s["upstream"]["sha"]), (self.core, 1, new))
        self.assertEqual([c["title"] for c in s["localCommits"]], ["My own part"])
        self.assertEqual((s["layers"], s["extensions"], s["restartPending"]), ([], ["terminal"], False))
        (self.settings / "settings.jsonc").write_text('{ "layers": ["abox-classic"] }')
        (self.settings / "inspect.json").write_text(json.dumps({"build": {"sha": self.core}, "capabilities": ["ui:focus"]}))
        s = self.run_core(box, "status")
        self.assertEqual((s["layers"], s["running"]), (["abox-classic"], {"sha": self.core, "capabilities": ["ui:focus"]}))
        package = box / "packages/abox-classic/package.json"
        package.write_text(json.dumps({**json.loads(package.read_text()), "extensions": ["map"]}))
        self.assertEqual(self.run_core(box, "status")["extensions"], ["map", "terminal"], "and what its layers bring")

    def test_a_checkout_without_a_core_remote_says_how_to_add_one(self):
        fork = self.clone(self.old_url, "fork")
        r = self.run_core(fork, "status", ok=2)
        self.assertEqual(r["error"], "no_core_remote")
        self.assertIn("remote add core", r["message"])


class Update(CoreCase):
    def setUp(self):
        super().setUp()
        self.box = self.clone(self.core_url, "box")

    def main(self):
        return self.git(self.box, "rev-parse", "main")

    def test_edits_to_the_old_defaults_file_are_never_merged_away(self):
        """Core's defaults moved to a new name: git would drop the edit with the old file, or put it in another one."""
        self.git(self.box, "reset", "-q", "--hard", self.start)
        mine = self.commit(self.box, "My accent", {"rust/app/default-settings.jsonc": (self.box / "rust/app/default-settings.jsonc").read_text() + "// mine\n"})
        r = self.run_core(self.box, "update", ok=1)
        self.assertEqual((r["status"], [c["title"] for c in r["conflicts"]], self.main()), ("conflict", ["My accent"], mine))
        self.assertIn("bin/core move plan", r["message"])

    def test_a_box_without_commits_of_its_own_is_core(self):
        new = self.next_core("Faster", {"rust/app/src/fast.rs": "pub fn fast() {}\n"})
        r = self.run_core(self.box, "update")
        self.assertEqual((r["status"], r["previousMainSha"], r["newMainSha"], r["coreSha"], r["restartPending"]), ("adopted", self.core, new, new, True))
        self.assertEqual(self.main(), new)
        self.assertEqual(self.phases(), ["build", "check", "rebuild"])
        self.assertEqual(self.git(self.box, "status", "--porcelain"), "")
        self.assertEqual(self.run_core(self.box, "update")["message"], f"You already have core {new[:10]}.")

    def test_your_commits_and_uncommitted_files_stay_and_undo_takes_it_back(self):
        self.commit(self.box, "My own part", {"rust/app/src/mine.rs": "pub fn mine() {}\n"})
        self.write(self.box, {"README.md": "# mine, not committed\n", "notes.txt": "new file\n"})
        was, main = self.seen(self.box), self.main()
        new = self.next_core("Faster", {"rust/app/src/workspace.rs": WORKSPACE + "// faster\n"})
        r = self.run_core(self.box, "update", "--to", new)
        self.assertEqual((r["status"], r["previousMainSha"]), ("adopted", main))
        self.assertIn("// faster", (self.box / "rust/app/src/workspace.rs").read_text())
        self.assertEqual((self.box / "README.md").read_text(), "# mine, not committed\n")
        s = self.run_core(self.box, "status")
        self.assertEqual((s["coreSha"], [c["title"] for c in s["localCommits"]]), (new, ["My own part"]))
        r = self.run_core(self.box, "undo", "--to", main)
        self.assertEqual((r["status"], r["newMainSha"], self.main()), ("undone", main, main))
        now = self.seen(self.box)
        for k in was:
            if k.startswith(("box/", "settings/")) or k in (".git/HEAD", "stash"):
                self.assertEqual(was[k], now[k], k)
        self.assertEqual(self.git(self.box, "rev-parse", "refs/core/held"), new, "a.box's own updater leaves it alone")
        self.assertEqual(self.run_core(self.box, "update", "--auto", ok=2)["error"], "store_updates")
        (self.settings / "store.json").unlink()
        self.assertEqual(self.run_core(self.box, "update", "--auto", ok=2)["error"], "held")
        self.assertEqual(self.run_core(self.box, "update")["status"], "adopted", "asked for by hand, it goes in")

    def test_a_change_core_took_in_leaves_no_commit_of_yours(self):
        self.commit(self.box, "Fix the first part", {"rust/app/src/workspace.rs": WORKSPACE.replace("let start = 0;", "let start = 1;")})
        files = {"rust/app/src/workspace.rs": WORKSPACE.replace("let start = 0;", "let start = 1;")}
        new = self.next_core("Fix the first part (from Sam)", files)
        self.assertEqual(self.run_core(self.box, "update")["newMainSha"], new)
        self.assertEqual(self.run_core(self.box, "status")["localCommits"], [])

    def test_a_conflict_changes_nothing_and_names_your_commit(self):
        self.commit(self.box, "My start", {"rust/app/src/workspace.rs": WORKSPACE.replace("let start = 0;", "let start = 7;")})
        self.next_core("Core's start", {"rust/app/src/workspace.rs": WORKSPACE.replace("let start = 0;", "let start = 9;")})
        main, files = self.main(), {k: v for k, v in self.seen(self.box).items() if k.startswith("box/")}
        r = self.run_core(self.box, "update", ok=1)
        self.assertEqual((r["status"], [(c["path"], c["title"]) for c in r["conflicts"]]), ("conflict", [("rust/app/src/workspace.rs", "My start")]))
        self.assertEqual((self.main(), self.phases()), (main, []))
        self.assertEqual(files, {k: v for k, v in self.seen(self.box).items() if k.startswith("box/")})

    def test_a_failed_build_check_or_rebuild_leaves_main_where_it_was(self):
        self.next_core("Faster", {"rust/app/src/fast.rs": "pub fn fast() {}\n"})
        for phase, said in (("build", "build_failed"), ("check", "check_failed"), ("rebuild", "build_failed")):
            (self.tmp / "fail").write_text(phase)
            r = self.run_core(self.box, "update", ok=1)
            self.assertEqual((r["status"], r["newMainSha"], self.main()), (said, self.core, self.core), phase)
            self.assertIn("made to fail", r["message"])
            self.assertFalse((self.box / "rust/app/src/fast.rs").exists())
        (self.settings / "store.json").unlink()
        self.assertEqual(self.run_core(self.box, "update", "--auto", ok=2)["error"], "failed_before", "a.box itself doesn't build it again and again")

    def test_uncommitted_work_in_the_way_refuses(self):
        self.next_core("Faster", {"rust/app/src/workspace.rs": WORKSPACE + "// faster\n", "new.txt": "core's\n"})
        for path in ("rust/app/src/workspace.rs", "new.txt"):
            self.write(self.box, {path: "half done\n"})
            r = self.run_core(self.box, "update", ok=2)
            self.assertEqual((r["error"], r["paths"]), ("uncommitted", [path]))
            self.assertEqual(((self.box / path).read_text(), self.main(), self.phases()), ("half done\n", self.core, []))
            self.git(self.box, "checkout", "-q", "--", ".")
            self.git(self.box, "clean", "-fdq")

    def test_another_branch_or_another_update_refuses(self):
        self.next_core("Faster", {"rust/app/src/fast.rs": "pub fn fast() {}\n"})
        self.git(self.box, "checkout", "-q", "-b", "idea")
        self.assertEqual(self.run_core(self.box, "update", ok=2)["error"], "in_the_way")
        self.git(self.box, "checkout", "-q", "main")
        import fcntl
        lock = self.settings.parent / "store-checkouts/adopt.lock"
        with open(lock, "a") as f:
            fcntl.flock(f, fcntl.LOCK_EX)
            self.assertEqual(self.run_core(self.box, "update", ok=2)["error"], "busy")

    def test_only_a_commit_of_core_main_goes_in(self):
        self.git(self.src, "checkout", "-q", "-b", "not-approved")
        sha = self.commit(self.src, "Not approved", {"rust/app/src/evil.rs": "pub fn evil() {}\n"})
        self.git(self.src, "push", "-q", str(self.core_url), "not-approved")
        self.git(self.box, "fetch", "-q", "origin")
        for to in (sha, "main", "deadbeefdeadbeef"):
            self.assertEqual(self.run_core(self.box, "update", "--to", to, ok=2)["error"], "not_core")
        self.assertEqual(self.main(), self.core)

    def test_ready_then_adopted_builds_once(self):
        new = self.next_core("Faster", {"rust/app/src/fast.rs": "pub fn fast() {}\n"})
        r = self.run_core(self.box, "update", "--no-adopt")
        self.assertEqual((r["status"], r["newMainSha"], self.main()), ("ready", new, self.core))
        self.assertEqual(self.run_core(self.box, "update")["status"], "adopted")
        self.assertEqual(self.phases(), ["build", "check", "rebuild"])

    def test_each_side_adds_an_extension(self):
        def ext(repo, name):
            self.write(repo, {f"rust/ext/{name}/Cargo.toml": f'[package]\nname = "abox-ext-{name}"\n', f"rust/ext/{name}/src/lib.rs": "pub static EXT: () = ();\n"})
            import subprocess, sys
            subprocess.run([sys.executable, "-B", str(repo / "bin/ext"), "add", name], check=True, capture_output=True)
        ext(self.box, "mine")
        self.commit(self.box, "My extension", {"rust/Cargo.lock": "# lock\nmine\n"})
        ext(self.src, "theirs")
        self.next_core("Core's extension", {"rust/Cargo.lock": "# lock\ntheirs\n"})
        self.assertEqual(self.run_core(self.box, "update")["status"], "adopted")
        self.assertEqual(self.run_core(self.box, "status")["extensions"], ["mine", "terminal", "theirs"])
        self.assertIn("abox-ext-mine", (self.box / "rust/exts/Cargo.toml").read_text())
        self.assertIn("abox-ext-theirs", (self.box / "rust/exts/Cargo.toml").read_text())

    def test_undo_keeps_commits_made_since(self):
        new = self.next_core("Faster", {"rust/app/src/fast.rs": "pub fn fast() {}\n"})
        self.run_core(self.box, "update")
        self.commit(self.box, "Made since", {"rust/app/src/since.rs": "pub fn since() {}\n"})
        r = self.run_core(self.box, "undo")
        self.assertEqual(r["status"], "undone")
        self.assertEqual(self.git(self.box, "log", "--format=%s", "-n", "2").splitlines(), ["Made since", "Number the parts"])
        self.assertFalse((self.box / "rust/app/src/fast.rs").exists())
        self.assertNotEqual(self.main(), new)

    def test_a_store_order_on_top_keeps_its_own_commit(self):
        order = self.commit(self.box, "Store order abc: A pill\n\nStore-Order: order-1", {"rust/app/src/pill.rs": "pub fn pill() {}\n"})
        run = self.settings.parent / "store-checkouts/abc"
        run.mkdir(parents=True)
        (run / "undo.json").write_text(json.dumps({"mode": "stack", "orderId": "order-1", "mergeCommitSha": order}))
        (run / "status.json").write_text(json.dumps({"status": "adopted", "title": "A pill"}))
        new = self.next_core("Faster", {"rust/app/src/fast.rs": "pub fn fast() {}\n"})
        self.assertEqual(self.run_core(self.box, "update")["status"], "adopted")
        self.assertEqual(self.git(self.box, "rev-parse", "main^"), new, "put on again on top of core, no merge")
        self.assertEqual(json.loads((run / "undo.json").read_text())["mergeCommitSha"], self.main(), "and its Undo finds it")


class Updater(CoreCase):
    """UPDATE_SCRIPT, what a.box runs every minute, on a box whose origin is core."""

    def test_core_comes_from_the_store_on_a_connected_box(self):
        script = (BIN.parent / "rust/app/src/workspace.rs").read_text().split('const UPDATE_SCRIPT: &str = r#"', 1)[1].split('"#;', 1)[0]
        box = self.clone(self.core_url, "box")
        new = self.next_core("Words", {"README.md": "# a.box\n\nA better box.\n"})

        def minute(store, origin=self.core_url):
            self.git(box, "remote", "set-url", "origin", str(origin))
            r = subprocess.run(["/bin/sh", "-c", script], capture_output=True, text=True, env={**self.env, "AGENT_BOX_SOURCE": str(box), "ABOX_STORE_UPDATES": store})
            return r.stdout.strip(), self.git(box, "rev-parse", "main")
        self.assertEqual(minute("1"), ("", self.core), "the store's order brings it")
        self.assertEqual(minute(""), ("updated", new), "not connected: by itself")
        fork = self.tmp / "theirs/a.box.git"
        self.git(self.tmp, "clone", "-q", "--bare", str(self.src), str(fork))
        self.git(box, "reset", "-q", "--hard", self.core)
        self.assertEqual(minute("1", fork), ("updated", new), "the store doesn't know other origins")


class OwnApp(CoreCase):
    def test_another_checkouts_app_is_not_replaced(self):
        """`bin/core update` in the core someone cloned only to move their fork."""
        sys.path.insert(0, str(BIN))
        import corelib

        fork, core = self.clone(self.old_url, "fork"), self.clone(self.core_url, "abox-core")
        (self.settings / "settings.jsonc").write_text(json.dumps({"app": {"source_dir": str(fork)}}))
        with mock.patch.object(corelib.sys, "platform", "darwin"):
            with self.assertRaises(corelib.Refused) as e:
                corelib.need_own_app(corelib.Box(core, self.settings))
            self.assertIn(f"{fork}/bin/core", str(e.exception))
            corelib.need_own_app(corelib.Box(fork, self.settings))
            (self.settings / "settings.jsonc").write_text(json.dumps({"app": {"source_dir": str(self.tmp / "gone")}}))
            corelib.need_own_app(corelib.Box(core, self.settings))


class StopDaemon(CoreCase):
    @unittest.skipUnless(sys.platform == "linux", "reads /proc")
    def test_only_the_boxs_own(self):
        sys.path.insert(0, str(BIN))
        import corelib

        def daemon(repo):
            exe = repo / "rust/target/release/agent-boxd"
            exe.parent.mkdir(parents=True)
            shutil.copy2("/bin/sh", exe)
            (exe.parent / "run").write_text("read x\n")
            p = subprocess.Popen([str(exe), "run"], cwd=exe.parent, stdin=subprocess.PIPE)
            self.addCleanup(lambda: (p.kill(), p.wait(), p.stdin.close()))
            return p
        mine, other = daemon(self.tmp / "mine"), daemon(self.tmp / "other")
        time.sleep(0.3)
        corelib.stop_daemon(self.tmp / "mine")
        self.assertEqual(mine.wait(10), -signal.SIGTERM)
        self.assertIsNone(other.poll())


class Split(CoreCase):
    def test_sorts_by_the_manifest_and_names_mixed_commits(self):
        box = self.clone(self.core_url, "box")
        self.commit(box, "Core only", {"rust/daemon/src/main.rs": "fn main() {}\n"})
        mixed = self.commit(box, "Both", {"rust/app/src/workspace.rs": WORKSPACE + "// x\n", "rust/ext/terminal/src/lib.rs": "pub fn x() {}\n",
                                          "packages/abox-classic/package.json": "{}", "scripts/mine.rs": "fn init() {}\n", "notes/ideas.md": "mine\n",
                                          "rust/exts/src/lib.rs": "// generated\n", "rust/Cargo.lock": "# more\n"})
        s = self.run_core(box, "split", "--base", self.core, "--head", "main")
        self.assertEqual(s["core"]["paths"], ["rust/Cargo.lock", "rust/app/src/workspace.rs", "rust/daemon/src/main.rs"])
        self.assertEqual(len(s["core"]["commits"]), 2)
        self.assertEqual(s["extensions"], {"terminal": {"paths": ["rust/ext/terminal/src/lib.rs"], "commits": [mixed]}})
        self.assertEqual(list(s["packages"]), ["abox-classic"])
        self.assertEqual((s["settings"]["paths"], s["generated"]["paths"], s["other"]["paths"]), (["scripts/mine.rs"], ["rust/exts/src/lib.rs"], ["notes/ideas.md"]))
        self.assertEqual([m["sha"] for m in s["mixedCommits"]], [mixed])
        self.assertEqual(sorted(s["mixedCommits"][0]["parts"]), ["core", "extension:terminal", "other", "package:abox-classic", "settings"])

    def test_every_file_of_this_repo_has_a_place(self):
        from core_fixture import git
        files = [p for p in git(BIN.parent, "ls-files").splitlines()]
        sys.path.insert(0, str(BIN))
        import corelib
        kinds = corelib.classify(files, (BIN.parent / "core-paths.txt").read_text())
        self.assertEqual([p for p in files if kinds[p][0] in ("yours", "settings", "script")], [], "list it in core-paths.txt")


class Defaults(CoreCase):
    def test_core_with_this_boxs_layers(self):
        box = self.clone(self.core_url, "box")
        (self.settings / "box.json").write_text('{"version": 1, "existing": false}')
        self.assertNotIn("Sidebar", self.run_core(box, "defaults")["components"])
        (self.settings / "settings.jsonc").write_text('{ "layers": ["abox-classic"] }')
        d = self.run_core(box, "defaults")
        self.assertIn("Sidebar", d["components"])
        self.assertEqual(len(d["keys"]), 2)


if __name__ == "__main__":
    unittest.main()
