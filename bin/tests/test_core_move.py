"""`core move`: an a.box fork onto core and back, on real git repos (core_fixture)."""
import fcntl
import json
import os
import subprocess
import sys
import unittest
from pathlib import Path

from core_fixture import BIN, CUT, DEFAULTS, SETTINGS, TERMINAL, WORKSPACE, CoreCase, jsonc

sys.path.insert(0, str(BIN))
import abxcfg  # noqa: E402
import corelib  # noqa: E402
import settings_port  # noqa: E402
from jsonc import jsonc_load  # noqa: E402

BOTH = "rust/app/src/workspace.rs"


def edited(**change):
    d = json.loads(json.dumps(DEFAULTS))
    for k, v in change.items():
        d[k] = v
    return d


class MoveCase(CoreCase):
    def setUp(self):
        super().setUp()
        self.fork = self.clone(self.old_url, "fork")
        self.tool = self.clone(self.core_url, "fresh-core")  # the fork has no bin/core: run from a core checkout
        self.state = self.settings.parent / "core/move"

    def step(self, name, *args, **kw):
        fork = ["--from", self.fork] if name in ("plan", "apply") and "--resolved" not in args else []
        return self.run_core(self.tool, "move", name, *fork, *args, **kw)

    def main(self):
        return self.git(self.fork, "rev-parse", "main")

    def read(self, path):
        return (self.fork / path).read_text()

    def looks(self, repo, layers=None, settings=None):
        """What the app ends up with: the default settings of a checkout with the person's settings on them."""
        mine = jsonc_load(settings if settings is not None else (self.settings / "settings.jsonc").read_text())
        out, problems = settings_port.effective(abxcfg.app_defaults(repo, layers if layers is not None else mine.get("layers") or []), mine)
        self.assertEqual(problems, [])
        return {k: v for k, v in out.items() if k not in ("layers", "patch")}

    def to(self, r, kind):
        return [i["what"] for i in r["items"] if i["to"] == kind]

    def there_and_back(self, *apply_args):
        """plan, apply and adopt, each leaving what it should alone; then undo, to the byte. Returns the fork moved once more."""
        was = self.seen(self.fork)
        plan = self.step("plan", *apply_args)
        self.assertFalse(self.state.parent.exists(), "plan leaves nothing behind")
        self.assertSame(was, self.seen(self.fork))
        r = self.step("apply", *apply_args)
        self.assertEqual(r["status"], "ready", r.get("text"))
        self.assertSame(was, self.seen(self.fork))
        self.assertFalse((self.state / "settings/store.json").exists(), "its tokens stay out of the copy")
        self.assertEqual([i["what"] for i in plan["items"]], [i["what"] for i in r["items"]])
        self.assertEqual(self.step("undo")["status"], "undone")
        self.assertSame(was, self.seen(self.fork))
        self.assertFalse(self.state.exists())
        self.step("apply", *apply_args)
        a = self.step("adopt")
        self.assertEqual((a["status"], a["previousMainSha"], a["newMainSha"]), ("adopted", self.git(self.fork, "rev-parse", "refs/core-move/before^"), self.main()))
        (self.settings / "box.json").write_text('{"version": 1, "existing": true}')  # what a.box writes when it starts
        self.assertEqual(self.step("undo")["status"], "undone")
        self.assertSame(was, self.seen(self.fork))
        self.step("apply", *apply_args)
        self.step("adopt")
        self.assertFalse((self.fork / "rust/app/default-settings.jsonc").exists(), "an old a.box still running would read it")
        return plan


class TheLine(MoveCase):
    def test_the_readmes_line_gets_core_and_plans_and_can_run_again(self):
        """Word for word, with core's address standing for the test's repo, and the fork where a.box lives."""
        line = next(x for x in (BIN.parent / "README.md").read_text().splitlines() if "move plan" in x and "git clone" in x)
        self.assertIn(corelib.CORE_URL, line)
        files = {f"bin/{f.name}": f.read_text() for f in BIN.iterdir() if f.is_file() and (f.suffix == ".py" or f.name in ("core", "store-checkout", "ext"))}
        self.write(self.src, files)
        (self.src / "bin/core").chmod(0o755)
        self.next_core("bin/core", {})
        home = Path(self.env["HOME"])
        self.commit(self.fork, "Mine", {"rust/app/src/mine.rs": "pub fn mine() {}\n"})
        (home / "dev").mkdir(exist_ok=True)
        os.rename(self.fork, home / "dev/agent-box")
        was = self.seen(home / "dev/agent-box")
        self.git(self.tmp, "config", "--global", f"url.{self.core_url}.insteadOf", corelib.CORE_URL)
        env = {**self.env, "AGENT_BOX_SETTINGS_DIR": str(self.settings)}
        for _ in range(2):
            r = subprocess.run(["sh", "-c", line], capture_output=True, text=True, env=env, cwd=str(self.tmp))
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            self.assertIn(f"{home}/dev/agent-box: 1 commit of your own", r.stdout)
            self.assertIn(f"{home}/dev/abox-core/bin/core move apply --from {home}/dev/agent-box", r.stdout)
            self.assertSame(was, self.seen(home / "dev/agent-box"))


class Whole(MoveCase):
    def test_an_untouched_old_fork_becomes_core(self):
        was = self.looks(self.fork)
        plan = self.there_and_back()
        self.assertEqual([i["to"] for i in plan["items"]], ["kept"], plan["items"])
        self.assertEqual(plan["cantPlace"], [])
        self.assertEqual((self.main(), self.git(self.fork, "status", "--porcelain")), (self.core, ""))
        self.assertEqual(self.looks(self.fork), was)
        self.assertEqual(jsonc_load((self.settings / "settings.jsonc").read_text())["layers"], ["abox-classic", "store-tools"])
        self.assertIn("// Brand in capitals.", (self.settings / "settings.jsonc").read_text())
        self.assertEqual(self.git(self.fork, "remote", "get-url", "origin"), str(self.core_url))
        self.assertEqual(self.git(self.fork, "remote", "get-url", "fork"), str(self.old_url))
        s = self.run_core(self.fork, "status")
        self.assertEqual((s["coreSha"], s["behind"], s["localCommits"], s["layers"]), (self.core, 0, [], ["abox-classic", "store-tools"]))

    def test_layers_of_your_own_stay_as_they_are(self):
        (self.settings / "settings.jsonc").write_text('{ "layers": ["abox-classic"] }\n')
        self.there_and_back()
        self.assertEqual((self.settings / "settings.jsonc").read_text(), '{ "layers": ["abox-classic"] }\n')

    def test_settings_only_changes_become_settings_of_your_own(self):
        d = edited(theme={**DEFAULTS["theme"], "accent": "#ff8800"}, keys=[*DEFAULTS["keys"], {"key": "cmd-j", "do": "note.new"}])
        d["components"]["Sidebar"]["children"].insert(1, {"type": "text", "id": "clock", "text": "12:00"})
        d["components"]["MainArea"]["children"][0]["text"] = "Pick something"
        d["views"]["side"] = {"type": "text", "text": "A view of mine"}
        self.commit(self.fork, "My look", {"rust/app/default-settings.jsonc": jsonc(d)})
        was = self.looks(self.fork)
        plan = self.there_and_back()
        self.assertEqual((self.to(plan, "core"), plan["cantPlace"]), ([], []))
        self.assertEqual(len(self.to(plan, "template")), 5, self.to(plan, "template"))
        self.assertEqual(self.main(), self.core, "no commit of yours is left to carry")
        self.assertEqual(self.looks(self.fork), was)
        self.next_core("Core's new text and key", {"packages/abox-classic/settings.jsonc": self.read("packages/abox-classic/settings.jsonc").replace('"Projects"', '"Your projects"')})
        self.assertEqual(self.run_core(self.fork, "update")["status"], "adopted")
        now = self.looks(self.fork)
        self.assertEqual([c["text"] for c in now["components"]["Sidebar"]["children"]], ["MY BOX", "12:00", "Your projects", "Sections"], "core's updates still arrive")

    def test_rust_changes_in_core_in_what_became_an_extension_and_mixed(self):
        key = TERMINAL.replace('        "escape"', '        "backspace" => Some(b"\\x7f"),\n        "escape"')
        self.commit(self.fork, "Part 3 starts at 31", {BOTH: WORKSPACE.replace("let start = 30;", "let start = 31;")}, author="Alex Example <alex@example.invalid>")
        self.commit(self.fork, "Backspace", {"rust/app/src/terminal.rs": key})
        mixed = self.commit(self.fork, "Wider screens and part 9", {
            "rust/app/src/terminal.rs": key.replace("cols.max(1)", "cols.max(40)"), BOTH: self.read(BOTH).replace("let start = 90;", "let start = 99;"),
            "scripts/mine.rs": "fn init() {}\n", "notes/plan.md": "my notes\n"})
        plan = self.there_and_back()
        self.assertEqual(plan["cantPlace"], [])
        self.assertEqual(self.to(plan, "extension"), ["Backspace", "Wider screens and part 9"])
        self.assertEqual(self.to(plan, "core"), ["Part 3 starts at 31", "Wider screens and part 9"])
        self.assertEqual(self.to(plan, "template"), ["Wider screens and part 9"])
        self.assertIn("backspace", self.read("rust/ext/terminal/src/lib.rs"))
        self.assertIn("cols.max(40)", self.read("rust/ext/terminal/src/screen.rs"))
        self.assertFalse((self.fork / "rust/app/src/terminal.rs").exists())
        self.assertIn("part by part", self.read(BOTH), "core's own change is there too")
        self.assertIn("let start = 99;", self.read(BOTH))
        log = self.git(self.fork, "log", "--reverse", "--format=%an|%s", f"{self.core}..main").splitlines()
        self.assertEqual(log, ["Alex Example|Part 3 starts at 31", "Sam Example|Backspace", "Sam Example|Wider screens and part 9 (core part)",
                               "Sam Example|Wider screens and part 9 (extension terminal)", "Sam Example|Wider screens and part 9 (scripts)",
                               "Sam Example|Wider screens and part 9 (your own files)"])
        split = self.run_core(self.fork, "split", "--base", self.core, "--head", "main")
        self.assertEqual((split["mixedCommits"], list(split["extensions"])), ([], ["terminal"]), "each commit can be sent on its own")
        self.assertTrue(mixed)
        # And core moves on: a second update after the move.
        new = self.next_core("Part 1 starts at 11", {BOTH: (self.src / BOTH).read_text().replace("let start = 10;", "let start = 11;")})
        r = self.run_core(self.fork, "update")
        self.assertEqual((r["status"], r["coreSha"]), ("adopted", new))
        for text in ("let start = 11;", "let start = 31;", "let start = 99;"):
            self.assertIn(text, self.read(BOTH))
        self.assertEqual(self.run_core(self.fork, "undo")["status"], "undone")

    def test_uncommitted_changes_stay_uncommitted(self):
        self.commit(self.fork, "Part 3", {BOTH: WORKSPACE.replace("let start = 30;", "let start = 31;")})
        d = edited(theme={**DEFAULTS["theme"], "window": "#000000"})
        self.write(self.fork, {BOTH: self.read(BOTH).replace("let start = 70;", "let start = 77;"), "rust/app/default-settings.jsonc": jsonc(d),
                               "rust/app/src/terminal.rs": TERMINAL.replace("10_000", "50_000"), "idea.txt": "new\n", "local.txt": "ignored\n", "README.md": None})
        self.write(self.fork, {"rust/app/src/pill.rs": "staged\n"})
        self.git(self.fork, "add", "rust/app/src/pill.rs")
        self.write(self.fork, {"rust/app/src/pill.rs": "staged, then changed\n", "rust/app/src/run.sh": "#!/bin/sh\n"})
        (self.fork / "rust/app/src/run.sh").chmod(0o755)
        (self.fork / "link").symlink_to("idea.txt")
        was = self.looks(self.fork)
        self.there_and_back()
        self.assertEqual(sorted(self.git(self.fork, "status", "--porcelain").replace(" ", "").splitlines()),
                         ["??idea.txt", "??link", "??rust/app/src/pill.rs", "??rust/app/src/run.sh", "DREADME.md", "M" + BOTH, "Mrust/ext/terminal/src/screen.rs"])
        self.assertEqual(self.git(self.fork, "log", "--format=%s", f"{self.core}..main"), "Part 3")
        self.assertEqual((self.read("local.txt"), self.read("idea.txt")), ("ignored\n", "new\n"))
        self.assertEqual(self.looks(self.fork), was)

    def test_the_forks_own_extension_and_an_ignored_file_in_the_way(self):
        """A fork from after extensions, whose checkout has an ignored file where core now has one of its own."""
        box = self.fork = self.clone(self.core_url, "later-fork")
        self.write(box, {"rust/ext/mine/Cargo.toml": '[package]\nname = "abox-ext-mine"\n', "rust/ext/mine/src/lib.rs": "pub static EXT: () = ();\n"})
        import subprocess
        subprocess.run([sys.executable, "-B", str(box / "bin/ext"), "add", "mine"], check=True, capture_output=True)
        self.commit(box, "An extension of mine", {})
        self.write(box, {"local.txt": "ignored here\n"})
        self.write(self.src, {"local.txt": "core's\n"})
        self.git(self.src, "add", "-f", "local.txt")
        self.core = self.next_core("A file you ignore", {"rust/app/src/new.rs": "pub fn new() {}\n"})
        plan = self.there_and_back()
        self.assertIn("The extension mine compiled in", self.to(plan, "kept"))
        self.assertEqual(self.read("local.txt"), "core's\n")
        self.assertEqual(self.run_core(box, "status")["extensions"], ["mine", "terminal"])
        self.assertIn("abox-ext-mine", self.read("rust/exts/Cargo.toml"))
        self.assertNotIn("fork", self.git(box, "remote"), "origin was core already")


class Conflicts(MoveCase):
    def setUp(self):
        super().setUp()
        self.next_core("Core's start", {BOTH: (self.src / BOTH).read_text().replace("let start = 0;", "let start = 9;")})
        self.commit(self.fork, "My start", {BOTH: WORKSPACE.replace("let start = 0;", "let start = 7;"), "rust/daemon/src/main.rs": "fn main() {\n    serve();\n    mine();\n}\n"})

    def test_settled_by_hand(self):
        was = self.seen(self.fork)
        plan = self.step("plan")
        self.assertEqual([(c["what"], c["blocks"]) for c in plan["cantPlace"]], [(BOTH, True)])
        self.assertIn("Nothing was changed", plan["text"])
        r = self.step("apply", ok=1)
        self.assertEqual((r["status"], [c["path"] for c in r["conflicts"]]), ("conflicts", [BOTH]))
        self.assertSame(was, self.seen(self.fork))
        self.assertEqual(self.step("adopt", ok=2)["error"], "wrong_step")
        self.assertEqual(self.step("apply", "--resolved", ok=2)["error"], "unsettled")
        f = self.state / "checkout" / BOTH
        text = f.read_text()
        self.assertIn("<<<<<<< core", text)
        a, rest = text.split("<<<<<<< core", 1)
        f.write_text(a + "    let start = 16;" + rest.split(">>>>>>> your fork", 1)[1])
        self.assertEqual(self.step("apply", "--resolved")["status"], "ready")
        self.assertEqual(self.step("adopt")["status"], "adopted")
        self.assertIn("let start = 16;", self.read(BOTH))
        self.assertIn("mine();", self.read("rust/daemon/src/main.rs"))
        self.assertEqual(self.step("undo")["status"], "undone")
        self.assertSame(was, self.seen(self.fork))

    def test_left_out_and_kept_as_a_patch(self):
        self.step("apply", ok=1)
        r = self.step("apply", "--resolved", "--leave-out", BOTH)
        self.assertEqual(r["status"], "ready")
        self.step("adopt")
        self.assertIn("let start = 9;", self.read(BOTH))
        self.assertIn("+    let start = 7;", (self.state / "left-out" / (BOTH.replace("/", "__") + ".patch")).read_text())

    def test_uncommitted_work_that_conflicts(self):
        self.git(self.fork, "reset", "-q", "--hard", self.start)
        self.write(self.fork, {BOTH: WORKSPACE.replace("let start = 0;", "let start = 5;")})
        was = self.seen(self.fork)
        self.assertEqual(self.step("apply", ok=1)["status"], "conflicts")
        f = self.state / "checkout" / BOTH
        a, rest = f.read_text().split("<<<<<<< core", 1)
        f.write_text(a + "    let start = 5;" + rest.split(">>>>>>> your fork", 1)[1])
        self.step("apply", "--resolved")
        self.step("adopt")
        self.assertEqual(self.git(self.fork, "status", "--porcelain").strip(), "M " + BOTH)
        self.assertIn("let start = 5;", self.read(BOTH))
        self.step("undo")
        self.assertSame(was, self.seen(self.fork))


class NoPlace(MoveCase):
    def test_lines_core_took_out_are_a_conflict_not_a_guess(self):
        self.next_core("No more colors", {"rust/ext/terminal/src/lib.rs": (self.src / "rust/ext/terminal/src/lib.rs").read_text().split("/// The color")[0]})
        self.commit(self.fork, "Black fallback", {"rust/app/src/terminal.rs": TERMINAL.replace("0xffffff", "0x000000").replace("10_000", "50_000")})
        plan = self.step("plan")
        self.assertEqual([(c["path"], c["blocks"]) for c in plan["cantPlace"]], [("rust/app/src/terminal.rs", True)])
        r = self.step("apply", ok=1)
        self.assertIn(".patch", r["text"])
        self.assertEqual(self.step("apply", "--resolved")["status"], "ready", "nothing has markers: going on without it is fine")
        self.step("adopt")
        self.assertIn("50_000", self.read("rust/ext/terminal/src/screen.rs"), "the edit that has a place is in")
        self.assertIn("0x000000", (self.state / "left-out/rust__app__src__terminal.rs.patch").read_text())

    def test_a_default_setting_core_dropped_is_listed(self):
        self.next_core("No more area", {"packages/abox-classic/settings.jsonc": (self.src / "packages/abox-classic/settings.jsonc").read_text().replace('"id": "hello"', '"id": "hi"')})
        d = edited()
        d["components"]["MainArea"]["children"][0]["text"] = "Pick something"
        self.commit(self.fork, "My text", {"rust/app/default-settings.jsonc": jsonc(d)})
        plan = self.step("plan")
        self.assertTrue(plan["cantPlace"] or self.to(plan, "template"), plan)
        self.assertEqual([c for c in plan["cantPlace"] if c["blocks"]], [])


class Trouble(MoveCase):
    def setUp(self):
        super().setUp()
        self.commit(self.fork, "Part 3", {BOTH: WORKSPACE.replace("let start = 30;", "let start = 31;")})
        self.write(self.fork, {"idea.txt": "new\n"})
        self.was = self.seen(self.fork)

    def test_a_build_that_fails_is_fixed_in_the_new_checkout(self):
        self.commit(self.fork, "Broken on core", {"rust/app/src/mine.rs": "BROKEN\n"})
        self.write(self.fork, {"idea.txt": "newer\n"})
        was = self.seen(self.fork)
        r = self.step("apply", ok=1)
        self.assertEqual(r["status"], "build_failed")
        self.assertSame(was, self.seen(self.fork))
        (self.state / "checkout/rust/app/src/mine.rs").write_text("pub fn mine() {}\n")
        self.assertEqual(self.step("apply", "--resolved")["status"], "ready")
        self.step("adopt")
        self.assertEqual(self.git(self.fork, "log", "-1", "--format=%s"), "Fixes for the move onto core")
        self.assertEqual(self.git(self.fork, "status", "--porcelain").strip(), "M idea.txt")
        self.step("undo")
        self.assertSame(was, self.seen(self.fork))

    def test_a_rebuild_that_fails_puts_everything_back(self):
        self.step("apply")
        (self.tmp / "fail").write_text("rebuild")
        self.assertEqual(self.step("adopt", ok=1)["status"], "build_failed")
        self.assertSame(self.was, self.seen(self.fork))
        (self.tmp / "fail").unlink()
        self.assertEqual(self.step("adopt")["status"], "adopted", "and it can be tried again")

    def test_stopped_halfway_undo_still_puts_everything_back(self):
        for after in ("record", "put_files", "to_core_origin", "switch_settings"):
            self.step("apply")
            self.step("adopt", ok=None, ABOX_CORE_STOP_AFTER=after)
            self.assertEqual(self.step("undo")["status"], "undone", after)
            self.assertSame(self.was, self.seen(self.fork))

    def test_the_fork_changed_since_apply(self):
        self.step("apply")
        self.write(self.fork, {"idea.txt": "newer\n"})
        self.assertEqual(self.step("adopt", ok=2)["error"], "changed")
        self.assertEqual(self.read("idea.txt"), "newer\n")

    def test_settings_changed_between_apply_and_adopt_stay(self):
        self.step("apply")
        (self.settings / "settings.jsonc").write_text(SETTINGS.replace("#eeeeee", "#dddddd"))
        self.step("adopt")
        self.assertIn("#dddddd", (self.settings / "settings.jsonc").read_text())
        self.step("undo")
        self.assertEqual((self.settings / "settings.jsonc").read_text(), SETTINGS.replace("#eeeeee", "#dddddd"))

    def test_undo_keeps_what_you_did_since(self):
        d = edited(theme={**DEFAULTS["theme"], "window": "#000000"})
        self.commit(self.fork, "Black", {"rust/app/default-settings.jsonc": jsonc(d)})
        was = self.seen(self.fork)
        self.step("apply")
        self.step("adopt")
        made = self.commit(self.fork, "Made after the move", {"rust/app/src/after.rs": "pub fn after() {}\n"})
        self.write(self.fork, {"half.txt": "half done\n"})
        f = self.settings / "settings.jsonc"
        f.write_text(f.read_text().replace("#eeeeee", "#cccccc"))
        r = self.step("undo")
        branch = next(b for b in self.git(self.fork, "branch", "--format=%(refname:short)").splitlines() if b.startswith("after-core-move"))
        self.assertEqual(self.git(self.fork, "show", f"{branch}:half.txt"), "half done")
        self.assertEqual(self.git(self.fork, "rev-parse", f"{branch}^"), made)
        self.assertEqual(len(r["kept"]), 2, r["kept"])
        text = f.read_text()
        self.assertEqual(jsonc_load(text), jsonc_load(SETTINGS.replace("#eeeeee", "#cccccc")), text)
        self.assertIn("// Brand in capitals.", text)
        now = self.seen(self.fork)
        for k in was:
            if k not in ("settings/settings.jsonc", "refs"):
                self.assertEqual(was[k], now[k], k)

    def test_one_step_at_a_time(self):
        self.state.parent.mkdir(parents=True, exist_ok=True)
        with open(self.state.parent / "move.lock", "a") as held:
            fcntl.flock(held, fcntl.LOCK_EX)
            self.assertEqual(self.step("apply", ok=2)["error"], "busy")
            self.assertFalse(self.state.exists())
            self.step("plan")
        self.assertEqual(self.step("apply")["status"], "ready")

    def test_what_has_to_be_finished_first(self):
        self.git(self.fork, "checkout", "-q", "-b", "idea")
        self.assertIn("on the branch idea", self.step("plan")["blockers"][0])
        self.assertEqual(self.step("apply", ok=2)["error"], "blocked")
        self.git(self.fork, "checkout", "-q", "main")
        self.assertEqual(self.step("adopt", ok=2)["error"], "no_move")
        self.assertEqual(self.step("plan", "--base", "0" * 40, ok=2)["error"], "bad_base")
        other = self.tmp / "other"
        self.git(self.tmp, "init", "-q", str(other))
        self.commit(other, "Something else", {"a.txt": "a\n"})
        self.assertEqual(self.run_core(self.tool, "move", "plan", "--from", other, ok=2)["error"], "not_abox")


class History(MoveCase):
    def test_commits_that_undo_each_other_go_over_as_one_per_kind(self):
        """A commit that conflicts on its own, though what it all comes to doesn't."""
        self.next_core("Core's start", {BOTH: (self.src / BOTH).read_text().replace("let start = 0;", "let start = 9;")})
        self.commit(self.fork, "Try 7", {BOTH: WORKSPACE.replace("let start = 0;", "let start = 7;")})
        self.commit(self.fork, "Back to 0, and part 3", {BOTH: WORKSPACE.replace("let start = 30;", "let start = 31;")}, author="Alex Example <alex@example.invalid>")
        plan = self.there_and_back()
        self.assertEqual(plan["cantPlace"], [])
        body = self.git(self.fork, "log", "-1", "--format=%B")
        self.assertIn("Try 7", body)
        self.assertIn("Co-authored-by:", body)
        self.assertIn("let start = 9;", self.read(BOTH))

    def test_merged_with_a_newer_abox_and_a_change_core_took_in(self):
        """The fork merged core's older main once, and one of its commits is in core by now."""
        self.commit(self.fork, "Part 5", {BOTH: WORKSPACE.replace("let start = 50;", "let start = 55;")})
        self.commit(self.fork, "Mine", {"rust/app/src/mine.rs": "pub fn mine() {}\n"})
        self.git(self.fork, "pull", "-q", "--no-rebase", "--no-edit", str(self.core_url), "main")
        self.core = self.next_core("Part 5 (from Sam)", {BOTH: (self.src / BOTH).read_text().replace("let start = 50;", "let start = 55;")})
        plan = self.there_and_back()
        self.assertEqual(self.to(plan, "core"), ["Mine"])
        self.assertTrue(any("Already in core" in n for n in plan["notes"]), plan["notes"])
        self.assertEqual(self.git(self.fork, "log", "--format=%s", f"{self.core}..main"), "Mine")


if __name__ == "__main__":
    unittest.main()
