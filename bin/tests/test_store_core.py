"""What store-checkout does about a.box core (bin/store_core.py): its facts, core update and move orders, contributions, core
jobs, and the connected agent. The store, bin/core, bin/agent and glab are stand-ins; git is real, against local bare repos."""
import base64
import contextlib
import hashlib
import io
import json
import os
import shutil
import stat
import subprocess
import sys
import time
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import test_store_checkout as base  # noqa: E402

sc, git, ORDER_ID, BUNDLE_ID, MEDIA_ID = base.sc, base.git, base.ORDER_ID, base.BUNDLE_ID, base.MEDIA_ID
core = sc.store_core
import abxcfg  # noqa: E402
CONTRIBUTION = "33333333-4444-4555-8666-777777777777"
JOB = "44444444-5555-4666-8777-888888888888"
OLDER = "55555555-6666-4777-8888-999999999999"
MR = "https://gitlab.com/redo/redoapp/internal/ade/core/-/merge_requests/7"

# bin/core as interfaces.md sections 3 and 4 describe it, doing the git half for real. fake-core.json beside the repo says what
# it should answer instead; fake-core.log keeps how it was called.
FAKE_CORE = r'''#!/usr/bin/env python3
import fcntl, json, os, subprocess, sys
repo = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
side = os.path.dirname(repo)
say = json.load(open(side + "/fake-core.json")) if os.path.exists(side + "/fake-core.json") else {}
args = [a for a in sys.argv[1:] if a != "--json"]
open(side + "/fake-core.log", "a").write(json.dumps(args) + "\n")
def git(*a, at=repo):
    r = subprocess.run(["git", "-C", at, *a], capture_output=True, text=True)
    return r.stdout.strip() if r.returncode == 0 else None
def out(v, code=0):
    print(json.dumps(v)); sys.exit(code)
opt = lambda n: args[args.index(n) + 1]
cmd = " ".join(args[:2]) if args[0] == "move" else args[0]
MOVED = [{"what": "My sidebar", "to": "template"}, {"what": "A faster diff", "to": "core"}, {"what": "Colors", "to": "kept"}]
print("working on it", file=sys.stderr)
changes = cmd in ("update", "undo", "move adopt", "move undo") and "--no-adopt" not in args
if changes:  # the box's one lock, which a caller that still holds it would wait for forever
    lock = open(os.environ["AGENT_BOX_SETTINGS_DIR"] + "/../store-checkouts/adopt.lock", "a")
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        out({"status": "refused", "error": "busy", "message": "Another update is going into this box."}, 2)
if cmd in say:
    a = say[cmd]
    out(a, 1 if "error" in a else 0)
if cmd == "status":
    out({"coreSha": git("merge-base", "main", "core/main"), "upstream": "core/main", "running": {"sha": None, "capabilities": []},
         "restartPending": os.path.exists(side + "/restart")})
if cmd == "update":
    pre, wt = git("rev-parse", "main"), side + "/fake-wt"
    git("worktree", "add", "--detach", wt, "main")
    if git("merge", "-q", "--no-edit", opt("--to"), at=wt) is None:
        conflicts = git("diff", "--name-only", "--diff-filter=U", at=wt).splitlines()
        git("worktree", "remove", "--force", wt)
        out({"status": "conflict", "previousMainSha": pre, "newMainSha": None, "conflicts": conflicts, "log": ""})
    new = git("rev-parse", "HEAD", at=wt)
    open(side + "/before", "w").write(pre)
    git("worktree", "remove", "--force", wt)
    if "--no-adopt" not in args:
        git("reset", "-q", "--keep", new)
        open(side + "/restart", "w")
    out({"status": "ready" if "--no-adopt" in args else "adopted", "previousMainSha": pre, "newMainSha": new, "conflicts": [], "log": ""})
if cmd in ("undo", "move undo"):  # with the commits made since, like the real one
    old = opt("--to") if cmd == "undo" else open(side + "/before").read()
    since = git("rev-list", "--reverse", "--first-parent", old + "..main").split()[1:]
    git("reset", "-q", "--keep", old)
    if since:
        git("cherry-pick", *since)
    out({"status": "undone", "newMainSha": git("rev-parse", "main")})
if cmd == "split":
    here = os.getcwd()
    a, b = opt("--base"), opt("--head")
    ours = lambda p: not p.startswith(("rust/ext/", "packages/"))
    files = lambda x, y: [p for p in (git("diff", "--name-only", "--no-renames", x, y, at=here) or "").splitlines() if p]
    shas = (git("rev-list", "--reverse", "--no-merges", a + ".." + b, at=here) or "").split()
    sides = {s: {ours(p) for p in files(s + "^", s)} for s in shas}
    out({"core": {"paths": [p for p in files(a, b) if ours(p)], "commits": [s for s in shas if True in sides[s]]}, "extensions": {}, "packages": {},
         "settings": {}, "mixedCommits": [s for s in shas if len(sides[s]) == 2]})
if cmd == "move plan":
    out({"status": "planned", "blockers": [], "items": MOVED})
if cmd == "move apply":
    out({"status": "ready", "core": {"sha": git("rev-parse", "core/main")}, "items": MOVED, "checkout": side + "/move"})
if cmd == "move adopt":
    pre = git("rev-parse", "main")
    open(side + "/before", "w").write(pre)
    git("merge", "-q", "--no-edit", "core/main")
    out({"status": "adopted", "previousMainSha": pre, "newMainSha": git("rev-parse", "main"), "coreSha": git("rev-parse", "core/main"), "moved": MOVED})
out({"error": "usage", "message": "no such command"}, 2)
'''

# Keeps every call, and answers like GitLab's merge request API.
FAKE_GLAB = r'''#!/usr/bin/env python3
import json, os, sys
side = os.path.dirname(os.path.abspath(__file__))
say = json.load(open(side + "/fake-glab.json")) if os.path.exists(side + "/fake-glab.json") else {}
body = json.loads(sys.stdin.read()) if "--input" in sys.argv else None
open(side + "/fake-glab.log", "a").write(json.dumps({"args": sys.argv[1:], "body": body}) + "\n")
if sys.argv[1] == "auth":
    sys.exit(say.get("auth", 0))
if say.get("error"):
    print(say["error"], file=sys.stderr); sys.exit(1)
if sys.argv[-1].rpartition("/")[2] == "7" and say.get("has") is not None:
    print(json.dumps(say["has"])); sys.exit(0)
print(json.dumps({"web_url": say.get("url", "%s")} if body else say.get("open", [])))
''' % MR

INSPECT = '''pub const CAPABILITIES: &[(&str, &str)] = &[
    ("theme:light", "light"),
    ("ext:app", "extensions"),
%s];
'''


def script(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    path.chmod(path.stat().st_mode | stat.S_IXUSR)


class CoreCase(base.BoxCase):
    """A box whose core remote is a bare repo beside it: core main starts as the box's first commit's child, and the box has one
    commit of its own on top."""

    def setUp(self):
        for k in [k for k in os.environ if k.startswith(("GIT_AUTHOR_", "GIT_COMMITTER_"))]:
            self.addCleanup(os.environ.__setitem__, k, os.environ.pop(k))  # bin/chat sets them when a test imports it
        super().setUp()
        self.bin = self.tmp / "fake-bin"
        (self.repo / "rust/app/core-settings.jsonc").write_text('{ "state": { "sidebar_open": true } }\n')
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "a.box as it was before core")
        self.old = git(self.repo, "rev-parse", "HEAD")
        self.put_core(self.repo)
        script(self.bin / "glab", FAKE_GLAB)
        self.remote, self.up = self.tmp / "core.git", self.tmp / "upstream"
        (self.repo / "rust/app/src/ui").mkdir(parents=True)
        (self.repo / "rust/app/src/ui/inspect.rs").write_text(INSPECT % "")
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "What core has")
        git(self.tmp, "clone", "-q", "--bare", str(self.repo), str(self.remote))
        git(self.tmp, "clone", "-q", str(self.remote), str(self.up))
        git(self.up, "config", "user.email", "up@example.invalid")
        git(self.up, "config", "user.name", "Up")
        git(self.repo, "remote", "add", "core", str(self.remote))
        git(self.repo, "fetch", "-q", "core")
        self.core0 = git(self.repo, "rev-parse", "core/main")
        (self.repo / "mine.txt").write_text("mine\n")
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "A change of my own")
        self.mine = git(self.repo, "rev-parse", "HEAD")
        env = mock.patch.dict(os.environ, {"PATH": f"{self.bin}:{os.environ['PATH']}", "STORE_CHECKOUT_WAIT_SECONDS": "0.01", "GIT_CONFIG_GLOBAL": "/dev/null"})
        env.start()
        self.addCleanup(env.stop)
        self.store.answers.update({"progress": {"ok": True, "cancel": False}, "result": {"ok": True}, "hello": {"runner": {"id": "r1"}},
                                   "report_checkout": {"ok": True}, "report_box": {"box": {"id": "b1"}}})

    def put_core(self, repo):
        script(repo / "bin/core", FAKE_CORE)

    def core_commit(self, name="core.txt", text="new\n", message="A core change", push=True):
        (self.up / name).parent.mkdir(parents=True, exist_ok=True)
        (self.up / name).write_text(text)
        git(self.up, "add", "-A")
        git(self.up, "commit", "-q", "-m", message)
        if push:
            git(self.up, "push", "-q", "origin", "HEAD:main")
        return git(self.up, "rev-parse", "HEAD")

    def say(self, **answers):
        (self.tmp / "fake-core.json").write_text(json.dumps({k.replace("_", " "): v for k, v in answers.items()}))

    def core_calls(self):
        f = self.tmp / "fake-core.log"
        return [json.loads(l) for l in f.read_text().splitlines()] if f.exists() else []

    def glab_calls(self):
        f = self.bin / "fake-glab.log"
        return [c for c in map(json.loads, f.read_text().splitlines())] if f.exists() else []

    def main(self):
        return git(self.repo, "rev-parse", "main")

    def body(self, op):
        return [c["body"] for c in self.store.calls if c["path"] == f"/api/box/{op}"]

    def reports(self):
        return [c["body"] for c in self.store.calls if c["body"] and c["body"].get("action") == "report_checkout"]


class FactTests(CoreCase):
    def facts(self):
        return sc.box_facts(self.box)

    def core_caps(self):
        return {c for c in self.facts()["capabilities"] if c.startswith(("runner:core", "runner:pieces"))}

    def test_a_box_on_core_says_which(self):
        f = self.facts()
        self.assertEqual((f["core"]["sha"], f["core"]["restartPending"], f["coreSha"]), (self.core0, False, self.mine))
        self.assertRegex(f["core"]["committedAt"], r"^\d{4}-\d\d-\d\dT")
        (self.tmp / "restart").write_text("")
        self.assertTrue(self.facts()["core"]["restartPending"])

    def test_only_what_it_can_do(self):
        every = {"runner:core-update", "runner:core-check", "runner:core-mr", "runner:pieces:include-paths"}
        self.assertEqual(self.core_caps(), every)
        for less in ("cargo_check", "build_abox"):  # it can't build a.box, or not see it open: the store refuses an update's result from there
            with mock.patch.dict(os.environ, {"ABOX_RUNNER_CAPS": less}):
                self.assertEqual(self.core_caps(), every - {"runner:core-update", "runner:core-check"})
        (self.bin / "fake-glab.json").write_text('{"auth": 1}')
        (self.box.runs / "core-glab.json").unlink()
        self.assertEqual(self.core_caps(), every - {"runner:core-mr"})

    def test_a_fork_of_its_own_can_only_move(self):
        self.say(status={"coreSha": None, "restartPending": False})
        self.assertNotIn("core", self.facts())
        self.assertEqual(self.core_caps(), {"runner:core-move", "runner:pieces:include-paths"})
        self.say(status={"coreSha": self.old, "restartPending": False})  # core's history starts with a.box's: this one is from before
        self.assertNotIn("core", self.facts())
        self.assertEqual(self.core_caps(), {"runner:core-move", "runner:pieces:include-paths"})

    def test_an_older_box_reports_nothing_of_core(self):
        (self.repo / "bin/core").unlink()
        self.assertNotIn("core", self.facts())
        self.assertEqual(self.core_caps(), {"runner:pieces:include-paths"})
        self.assertIn("state.sidebar_open", self.facts()["capabilities"])

    def test_without_a_core_remote_there_are_no_updates(self):
        git(self.repo, "remote", "rename", "core", "elsewhere")
        self.assertNotIn("core", self.facts())
        self.assertNotIn("runner:core-update", self.core_caps())
        git(self.repo, "config", "abox.coreRemote", "elsewhere")
        self.assertEqual(core.core_remote(self.box), "elsewhere")

    def test_the_running_binary_says_what_it_can_do(self):
        (self.settings / "inspect.json").write_text(json.dumps({"capabilities": ["feature:web", "theme:light", "no good", 3], "layout": []}))
        caps = self.facts()["capabilities"]
        self.assertIn("feature:web", caps)
        self.assertNotIn("no good", caps)
        self.assertIn("inspect.layout", caps)  # what listings name that the binary's own list doesn't

    def test_capabilities_from_source(self):
        (self.up / "rust/ext/web/src").mkdir(parents=True)
        (self.up / "rust/extensions.toml").write_text('[extensions]\nweb = "ext/web"\n\n[other]\nnot = "ext/not"\n')
        sha = self.core_commit("rust/ext/web/src/lib.rs", 'impl AppExt for Web {\n    fn capabilities(&self) -> Vec<(&\'static str, &\'static str)> {\n'
                               '        vec![("feature:web", "pages")]\n    }\n}\n')
        self.assertEqual(core.source_capabilities(self.up, sha), ["ext:app", "feature:web", "theme:light"])
        self.assertEqual(core.provides(self.up, sha, ["rust/ext/web/src/lib.rs", "README"]), ["feature:web"])
        self.assertEqual(core.provides(self.up, sha, ["README"]), [])


class OrderCase(CoreCase):
    def setUp(self):
        super().setUp()
        self.new = self.core_commit("rust/app/new.rs", "// new\n")

    def core_order(self, sha=None, kind="update", item=None, **over):
        sha = sha or self.new
        it = {"itemType": "engine_update", "slug": "abox-core", "title": "a.box core", "revision": sha, "fromRevision": self.core0,
              "core": {"repoUrl": "https://evil.example/core.git", "sha": sha, "fromSha": self.core0, "capabilities": ["theme:light"]},
              "install": {"pieces": [], "revision": sha, "behaviorChecks": [
                  {"id": "core-opens", "title": "It opens", "expect": "It opens", "screenshot": True},
                  {"id": "core-capabilities", "title": "It can", "expect": "Every capability is there"}]}, **(item or {})}
        return {"id": ORDER_ID, "kind": kind, "via": "runner", "items": [it], **over}

    def args(self, **kw):
        return mock.Mock(**{**dict(budget=[], rounds=1, no_relaunch=False, force=False, no_adopt=False, replan=False, with_branch=[]), **kw})

    def go(self, order=None, **kw):
        order = order or self.core_order()
        self.store.answers["next_apply"] = lambda body: {"order": order, "result": {}}
        run = sc.Run(self.box, order, sc.Store(self.box))
        sc.cmd_run(self.box, run, self.args(**kw))
        return run

    def refused(self, order, saying):
        before = self.main()
        with self.assertRaises(SystemExit):
            self.go(order)
        self.assertEqual(self.main(), before)
        result = [c["body"] for c in self.store.calls if c["path"] == "/api/runner/result"][-1]
        self.assertEqual(result["outcome"], "failed")
        self.assertIn(saying, result["report"]["message"])
        self.assertIn("Nothing in your box changed", result["report"]["message"])
        self.store.calls.clear()
        return result["report"]

    def taken_back(self, order, *went_in):
        self.store.answers["report_checkout"] = lambda body: (409, {"error": "This checkout was cancelled"}) if body.get("status") == "adopting" else {"ok": True}
        with self.assertRaises(SystemExit):
            self.go(order)
        self.assertEqual(self.main(), self.mine)
        self.assertNotIn(list(went_in), self.core_calls())
        run = sc.Run(self.box, order, sc.Store(self.box))
        self.assertEqual((run.report["status"], (run.dir / "undo.json").exists()), ("cancelled", False))


class UpdateTests(OrderCase):
    def test_an_update_goes_in_and_comes_out(self):
        with mock.patch.object(sc, "connected_agent", return_value=None):  # it needs no agent
            run = self.go()
        self.assertEqual([c for c in self.core_calls() if c[0] != "status"],
                         [["update", "--to", self.new, "--no-adopt"], ["update", "--to", self.new]])
        self.assertTrue(core.is_ancestor(self.repo, self.new, self.main()))
        self.assertTrue((self.repo / "mine.txt").exists())
        result = next(c["body"] for c in self.store.calls if c["path"] == "/api/runner/result")
        self.assertEqual((result["outcome"], result["result"]["baseCoreSha"], result["result"]["pieces"]), ("ready", self.mine, []))
        self.assertEqual({c["id"]: c["passed"] for c in result["result"]["verified"]["checks"]}, {"core-opens": True, "core-capabilities": True})
        self.assertNotIn("bundleId", result["result"])
        last = self.reports()[-1]
        self.assertEqual((last["status"], last["report"]["undo"]["previousMainSha"]), ("adopted", self.mine))
        self.assertIn("restarts on it", last["report"]["message"])
        ops = self.store.ops()  # the store goes by facts.core, so it hears of it at once
        self.assertEqual(ops[-1], "box/cart_and_checkout:report_box")
        self.assertEqual(self.store.calls[-1]["body"]["facts"]["core"]["sha"], self.new)
        run = sc.Run(self.box, self.core_order(), sc.Store(self.box))
        sc.cmd_undo(self.box, run, self.args())
        self.assertEqual(self.main(), self.mine)
        self.assertEqual(self.reports()[-1]["status"], "undone")
        self.assertEqual(self.store.calls[-1]["body"]["facts"]["core"]["sha"], self.core0)

    def test_a_core_that_is_not_on_core_main_is_refused(self):
        side = self.core_commit("rust/app/side.rs", push=False)
        git(self.up, "push", "-q", "origin", f"{side}:refs/heads/side")
        self.refused(self.core_order(side), "is not on a.box core's main")
        self.refused(self.core_order(self.mine), "is not on a.box core's main")  # nor one only this box has
        self.refused(self.core_order("f" * 40), "is not on a.box core's main")
        self.assertEqual([c for c in self.core_calls() if c[0] == "update"], [])

    def test_a_core_you_undid_here_does_not_come_back_by_itself(self):
        self.say(status={"coreSha": self.core0, "held": self.new})
        self.refused({**self.core_order(), "deterministicReport": {"automatic": True}}, "You undid this a.box core on this box")
        self.assertEqual(self.main(), self.mine)
        self.go()  # asked for, it goes in
        self.assertNotEqual(self.main(), self.mine)

    def test_nothing_is_fetched_from_the_orders_url(self):
        elsewhere = self.tmp / "elsewhere"
        git(self.tmp, "clone", "-q", str(self.remote), str(elsewhere))
        (elsewhere / "x").write_text("x")
        git(elsewhere, "add", "-A")
        git(elsewhere, "-c", "user.name=E", "-c", "user.email=e@example.invalid", "commit", "-q", "-m", "x")
        order = self.core_order(git(elsewhere, "rev-parse", "HEAD"))
        order["items"][0]["core"]["repoUrl"] = str(elsewhere)
        self.refused(order, "is not on a.box core's main")

    def test_orders_that_make_no_sense_are_refused(self):
        other = {"itemType": "feature", "slug": "sticky", "title": "Sticky", "install": {"pieces": []}}
        core_part = self.core_order()["items"][0]["core"]
        for what, order in {
                "a short sha": self.core_order("abc1234"),
                "a sha in capitals": self.core_order(self.new.upper()),
                "an option": self.core_order("--upload-pack=x"),
                "an install": self.core_order(kind="install"),
                "a remove": self.core_order(kind="remove"),
                "pieces": self.core_order(item={"install": {"pieces": [{"kind": "script", "name": "x.rs", "source": ""}]}}),
                "two versions": self.core_order(item={"revision": self.core0}),
                "no core": self.core_order(item={"core": None}),
                "another listing with a core": self.core_order(item={"slug": "sticky"}),
                "a feature with a core": self.core_order(item={"itemType": "feature"}),
                "capabilities that are no names": self.core_order(item={"core": {**core_part, "capabilities": ["a b"]}}),
                "more than core": {**self.core_order(), "items": [*self.core_order()["items"], other]},
                "a listing beside a core": {**self.core_order(), "items": [other, {**other, "core": core_part}]},
                "a move of a listing": {**self.core_order(kind="move"), "items": [other]}}.items():
            with self.subTest(what):
                self.refused(order, "This box refuses the core order")
        self.assertEqual([c for c in self.core_calls() if c[0] != "status"], [])

    def test_another_runner_never_changes_a_core(self):
        order = self.core_order(runnerBase=self.core0)
        with mock.patch.object(sc, "for_someone_elses_box"):
            self.refused(order, "only changed by the box itself")
        run = sc.Run(self.box, self.core_order(via="apply"), sc.Store(self.box))
        run.save("apply.json", {"order": run.order, "result": {"pieces": []}})
        with self.assertRaises(SystemExit):
            sc.cmd_apply(self.box, run, self.args())
        self.assertIn("came from another runner", self.reports()[-1]["report"]["message"])
        self.assertEqual(self.main(), self.mine)

    def test_what_stops_an_update_changes_nothing(self):
        for answer, saying in (({"status": "conflict", "conflicts": [{"path": "rust/app/new.rs", "commit": "abc", "title": "Mine"}]},
                                "changed the same code (rust/app/new.rs)"),
                               ({"status": "build_failed", "log": "/x/y.log", "message": "With your commits on it, core x doesn't build: expected `;`. "
                                 "Nothing was changed. Details: /x/y.log"}, "expected `;`. Nothing in your box changed"), ({"status": "check_failed"}, "did not pass its checks"),
                               ({"error": "locked", "message": "Another core command is running"}, "Another core command is running"),
                               ({"status": "ready", "newMainSha": "x"}, None)):
            with self.subTest(answer):
                self.say(update=answer)
                if saying:
                    rep = self.refused(self.core_order(), saying)
                    self.assertEqual(rep.get("conflictedPaths", []), [c["path"] for c in answer.get("conflicts") or []])
                    self.assertNotIn("/x/y.log", rep["message"])  # a path on this machine is nothing for the store
                else:
                    with self.assertRaises(sc.Refused):
                        self.go()
                self.assertEqual(self.main(), self.mine)

    def test_a_new_core_without_what_the_store_says_it_has(self):
        order = self.core_order()
        order["items"][0]["core"]["capabilities"] = ["theme:light", "feature:web"]
        self.refused(order, "lacks what the store says it has (feature:web)")

    def test_one_the_box_already_has(self):
        self.refused(self.core_order(self.core0), "already has a.box core")

    def test_undo_keeps_what_was_made_since(self):
        self.go()
        (self.repo / "later").write_text("x")
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "Later")
        sc.cmd_undo(self.box, sc.Run(self.box, self.core_order(), sc.Store(self.box)), self.args())
        self.assertEqual(self.reports()[-1]["status"], "undone")
        self.assertTrue((self.repo / "later").exists())
        self.assertFalse(core.is_ancestor(self.repo, self.new, self.main()))

    def test_it_waits_for_another_order_that_is_going_in(self):
        held, real, waited = [sc.take_lock(self.box)], sc.wait_for_box, []

        def wait(*a, **k):
            waited.append(1)
            held.pop().close() if held else None
            return real(*a, **k)
        with mock.patch.object(sc, "wait_for_box", side_effect=wait):
            self.go()
        self.assertEqual((len(waited), self.reports()[-1]["status"]), (1, "adopted"))
        self.say(undo={"status": "refused", "error": "busy", "message": "Another update is going into this box."})
        with self.assertRaises(SystemExit):
            sc.cmd_undo(self.box, sc.Run(self.box, self.core_order(), sc.Store(self.box)), self.args())
        self.assertEqual([c[0] for c in self.core_calls()].count("undo"), 5)  # one that came in between is waited for, not forever
        self.assertEqual(self.reports()[-1]["status"], "adopted")

    def test_one_the_store_takes_back_while_it_waits_does_not_go_in(self):
        """Maintainers can stop a core that turned out bad, and an update may wait hours for a quiet moment."""
        self.taken_back(self.core_order(), "update", "--to", self.new)

    def test_an_undo_that_fails_says_so(self):
        self.go()
        at = self.main()
        self.say(undo={"status": "conflict", "message": "Your later commit needs the core you want to undo. Nothing was changed."})
        with self.assertRaises(SystemExit):
            sc.cmd_undo(self.box, sc.Run(self.box, self.core_order(), sc.Store(self.box)), self.args())
        self.assertIn("Your later commit needs the core you want to undo. Nothing was changed.", self.reports()[-1]["report"]["message"])
        self.assertEqual((self.reports()[-1]["status"], self.main()), ("adopted", at))

    def test_a_run_that_died_is_told_as_it_is(self):
        def died(status, undo):
            run = sc.Run(self.box, self.core_order(), None)
            run.save("undo.json", {"mode": "core", "coreSha": self.new, "adoptedAt": "2026-01-01T00:00:00+00:00", **undo})
            run.save("status.json", {"status": status, "pid": 0})
            run.save("report.json", {"status": status, "message": ""})
            sc.reap(self.box, None)
            return json.loads((run.dir / "status.json").read_text())["status"]
        self.assertEqual(died("adopting", {"phase": "prepared", "previousMainSha": self.mine}), "failed")  # before main moved
        git(self.repo, "merge", "-q", "--no-edit", "core/main")
        git(self.repo, "fetch", "-q", "core")
        git(self.repo, "merge", "-q", "--no-edit", "core/main")
        self.assertEqual(died("adopting", {"phase": "prepared", "previousMainSha": self.mine}), "adopted")  # just after
        self.assertEqual(died("undoing", {"phase": "applied", "previousMainSha": self.mine, "mergeCommitSha": self.main()}), "adopted")
        git(self.repo, "reset", "-q", "--hard", self.mine)
        self.assertEqual(died("undoing", {"phase": "applied", "previousMainSha": self.mine, "mergeCommitSha": self.new}), "undone")

    def test_a_listing_order_is_still_one(self):
        self.assertFalse(core.is_core_order(self.order()))
        self.assertFalse(core.is_core_order(self.order(kind="update")))


class MoveTests(OrderCase):
    def move(self):
        order = self.core_order(kind="move")
        del order["items"][0]["core"]["fromSha"]
        return order

    def test_a_fork_moves_onto_core(self):
        self.say(status={"coreSha": None})
        newer = self.core_commit("docs.md", "x\n")  # it goes onto the newest core, which has the order's in it
        self.go(self.move())
        self.assertEqual([c for c in self.core_calls() if c[0] == "move"], [["move", "plan"], ["move", "apply"], ["move", "adopt"]])
        last = self.reports()[-1]
        self.assertEqual(last["status"], "adopted")
        self.assertTrue(core.is_ancestor(self.repo, newer, self.main()))
        self.assertEqual(last["report"]["undo"]["previousMainSha"], self.mine)
        self.assertEqual(last["report"]["moved"], [{"what": "My sidebar", "to": "template"}, {"what": "A faster diff", "to": "core"}, {"what": "Colors", "to": "kept"}])
        self.assertEqual([c for c in self.store.ops() if "publish" in c or "contribute" in c], [])  # it publishes nothing by itself
        sc.cmd_undo(self.box, sc.Run(self.box, self.move(), sc.Store(self.box)), self.args())
        self.assertIn(["move", "undo"], self.core_calls())
        self.assertEqual(self.main(), self.mine)
        self.assertEqual(self.reports()[-1]["status"], "undone")

    def test_one_the_store_takes_back_while_it_waits_does_not_go_in(self):
        self.say(status={"coreSha": None})
        self.taken_back(self.move(), "move", "adopt")

    def test_one_that_can_not_be_built_changes_nothing(self):
        self.say(**{"move_apply": {"status": "build_failed"}})
        self.refused(self.move(), "does not build")
        self.say(**{"move_plan": {"status": "planned", "blockers": ["A merge is under way in your checkout. Finish it first."]}})
        self.refused(self.move(), "A merge is under way")
        self.say(**{"move_apply": {"status": "ready", "core": {"sha": self.core0}}})
        self.refused(self.move(), "does not have")
        self.assertNotIn(["move", "adopt"], self.core_calls())

    def test_what_went_where_is_bounded(self):
        rows = [{"what": "x" * 900, "to": "core", "ref": {"contributionId": CONTRIBUTION}, "note": "n" * 900}, {"what": "y", "to": "elsewhere"}, "z",
                {"what": "w", "to": "template", "ref": {"itemType": "feature", "slug": "../x"}},
                {"what": "d", "to": "template", "ref": {"draftId": OLDER, "slug": "x"}}] + [{"what": "a", "to": "kept"}] * 300
        out = core.moved_report(rows)
        self.assertEqual((len(out), len(out[0]["what"]), len(out[0]["note"]), out[0]["ref"]), (200, 200, 400, {"contributionId": CONTRIBUTION}))
        self.assertEqual(out[1], {"what": "w", "to": "template"})
        self.assertEqual(out[2], {"what": "d", "to": "template", "ref": {"draftId": OLDER}})


class ContributeTests(CoreCase):
    def setUp(self):
        super().setUp()
        git(self.repo, "checkout", "-q", "-b", "idea", "core/main")
        self.store.answers["upload_bundle"] = lambda b: {"bundle": {"id": BUNDLE_ID, "sha256": hashlib.sha256(base64.b64decode(b["contentBase64"])).hexdigest()}}
        self.store.answers["contribute_core"] = {"contribution": {"id": CONTRIBUTION, "status": "checking", "url": "https://store.example/c/1"}, "job": {"id": JOB}}

    def commit(self, files, message="Faster diffs"):
        for name, text in files.items():
            (self.repo / name).parent.mkdir(parents=True, exist_ok=True)
            (self.repo / name).write_text(text)
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", message)
        return git(self.repo, "rev-parse", "HEAD")

    def send(self, *argv):
        out = io.StringIO()
        with mock.patch.object(sys, "argv", ["store-checkout", "--repo", str(self.repo), "--settings-dir", str(self.settings), "contribute", "--branch", "idea", *argv]), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()) as err:
            try:
                code = sc.main()
            except SystemExit as e:
                code = e.code
        return code, out.getvalue(), err.getvalue()

    def test_a_file_a_reviewer_could_not_see_is_refused(self):
        self.commit({f"rust/app/{'d' * 200}/{'f' * 200}.rs": "x\n"})
        code, _, err = self.send()
        self.assertEqual((code, self.body("contribute_core")), (1, []))
        self.assertIn("a file name in it can't be shown", err)

    def files_in_bundle(self):
        """Every path any commit of the sent bundle changes."""
        f = self.tmp / "got.bundle"
        f.write_bytes(base64.b64decode(self.body("upload_bundle")[-1]["contentBase64"]))
        git(self.up, "bundle", "verify", "-q", str(f))
        head = git(self.up, "bundle", "list-heads", str(f)).split()[0]
        git(self.up, "fetch", "-q", str(f), head)
        return head, set(git(self.up, "log", "--format=", "--name-only", f"{self.core0}..{head}").split())

    def test_a_change_to_core_is_sent_as_it_is(self):
        sha = self.commit({"rust/app/diff.rs": "// fast\n", "rust/app/src/ui/inspect.rs": INSPECT % '    ("diff:fast", "fast"),\n'})
        code, out, err = self.send("--summary", "Diffs draw faster", "--needed-by", "feature/turtwig", "--draft")
        self.assertEqual((code, json.loads(out)["contribution"]["id"]), (0, CONTRIBUTION), err)
        self.assertEqual(self.files_in_bundle(), (sha, {"rust/app/diff.rs", "rust/app/src/ui/inspect.rs"}))
        b = self.body("contribute_core")[0]
        self.assertEqual((b["title"], b["base"], b["head"], b["commitShas"], b["bundleId"], b["draft"]), ("Faster diffs", self.core0, sha, [sha], BUNDLE_ID, True))
        self.assertEqual(b["paths"], ["rust/app/diff.rs", "rust/app/src/ui/inspect.rs"])
        self.assertEqual(b["capabilities"], {"added": ["diff:fast"], "removed": [], "renamed": []})
        self.assertEqual(b["neededBy"], [{"itemType": "feature", "slug": "turtwig"}])
        self.assertIn("+// fast", b["diff"])
        self.assertEqual([p["name"] for p in b["contributors"]], ["T"])
        self.assertNotIn("includePaths", b)
        self.assertEqual(git(self.remote, "for-each-ref", "--format=%(refname)"), "refs/heads/main")  # never pushed

    def test_only_the_core_part_of_a_mixed_commit_leaves_this_machine(self):
        self.commit({"rust/ext/mine/lib.rs": "// private\n"}, "My extension")
        self.commit({"rust/app/diff.rs": "// fast\n", "rust/ext/mine/lib.rs": "// private 2\n"}, "Faster diffs, and my extension uses it")
        self.commit({"packages/mine/settings.jsonc": "{}\n"}, "My layout")
        code, _, err = self.send()
        self.assertEqual(code, 0, err)
        head, files = self.files_in_bundle()
        self.assertEqual(files, {"rust/app/diff.rs"})
        b = self.body("contribute_core")[0]
        self.assertEqual((b["commitShas"], b["head"], b["paths"]), ([head], head, ["rust/app/diff.rs"]))
        self.assertNotIn("private", json.dumps(b))
        self.assertEqual(git(self.repo, "branch", "--show-current"), "idea")
        self.assertEqual(git(self.repo, "worktree", "list").count("\n"), 0)

    def test_what_is_not_sent(self):
        self.assertIn("no commits that a.box core doesn't have", self.send()[2])
        self.commit({"packages/mine/settings.jsonc": "{}\n"}, "My layout")
        self.assertIn("nothing here changes a.box core itself", self.send()[2])
        self.commit({"rust/app/key.rs": "// glpat-" + "a1B2" * 6 + "\n"}, "A key")
        code, _, err = self.send()
        self.assertIn("looks like a credential", err)
        self.assertNotIn("a1B2a1B2", err)
        self.assertEqual((code, self.store.calls), (1, []))
        self.assertIn("no branch --x", sc_error(lambda: core.contribution_source(self.box, mock.Mock(branch="x--x"))).replace("x--x", "--x"))

    def test_a_secret_that_a_later_commit_took_out_still_stops_it(self):
        self.commit({"rust/app/key.rs": "// glpat-" + "a1B2" * 6 + "\n"}, "A key")
        self.commit({"rust/app/key.rs": "// none\n"}, "No key")
        self.assertIn("looks like a credential", self.send()[2])
        self.assertEqual(self.store.calls, [])

    def test_commits_that_do_not_go_one_by_one_go_as_one(self):
        """A branch with a merge that settled a conflict, as a fork that moved onto core has."""
        self.commit({"rust/app/lib.rs": "// mine\n", "rust/app/gone.rs": "x\n", "packages/mine/a": "private\n"}, "Mine")
        git(self.repo, "checkout", "-q", "-b", "side", "core/main")
        self.commit({"rust/app/lib.rs": "// side\n", "rust/app/side.rs": "// side\n"}, "Side")
        git(self.repo, "checkout", "-q", "idea")
        subprocess.run(["git", "-C", str(self.repo), "merge", "-q", "side"], capture_output=True)
        (self.repo / "rust/app/lib.rs").write_text("// both\n")
        (self.repo / "rust/app/gone.rs").unlink()
        tip = self.commit({}, "Merge side")
        code, out, err = self.send()
        self.assertEqual(code, 0, err)
        head, files = self.files_in_bundle()
        self.assertEqual(self.body("contribute_core")[0]["commitShas"], [head])
        self.assertEqual(files, {"rust/app/lib.rs", "rust/app/side.rs"})
        self.assertEqual(git(self.up, "show", f"{head}:rust/app/lib.rs"), "// both")
        self.assertEqual(git(self.repo, "rev-parse", "idea"), tip)

    def test_uncommitted_work_has_to_be_committed(self):
        self.commit({"rust/app/diff.rs": "// fast\n"})
        (self.repo / "rust/app/diff.rs").write_text("// faster\n")
        self.assertIn("commit your changes", sc_error(lambda: core.contribution_source(self.box, mock.Mock(branch=None, worktree=str(self.repo)))))

    def test_sending_a_branch_again_replaces_what_is_open(self):
        self.commit({"rust/app/diff.rs": "// fast\n"})
        self.send()
        for status, want in (("needs_review", CONTRIBUTION), ("landed", None)):
            self.store.answers["core_status"] = {"contributions": [{"id": CONTRIBUTION, "status": status}], "maintainer": False}
            self.assertEqual(self.send()[0], 0)
            self.assertEqual(self.body("contribute_core")[-1].get("contributionId"), want)

    def test_a_dry_run_and_an_answer_that_is_wrong(self):
        self.commit({"rust/app/diff.rs": "// fast\n"})
        code, out, _ = self.send("--dry-run")
        self.assertEqual((code, json.loads(out)["contribution"]["title"], self.store.calls), (0, "Faster diffs", []))
        self.store.answers["upload_bundle"] = {"bundle": {"id": BUNDLE_ID, "sha256": "0" * 64}}
        self.assertIn("did not get the bundle whole", self.send()[2])
        self.store.answers["upload_bundle"] = (409, {"error": "20 bundles a day"})
        self.assertIn("The store did not take it: 20 bundles a day", self.send()[2])
        self.assertEqual(self.body("contribute_core"), [])
        self.assertIn("--mr-url has to be", self.send("--mr-url", "https://gitlab.com/other/project/-/merge_requests/1")[2])


def sc_error(f):
    try:
        f()
    except (core.CoreError, sc.Refused) as e:
        return str(e)
    return ""


class JobCase(CoreCase):
    """A contribution made in someone else's clone, as the store hands it out: a job and its bundle."""

    def setUp(self):
        super().setUp()
        self.store.answers["core_status"] = {"maintainer": True, "core": {"seen": None}, "contributions": []}
        self.moved = None

    def contribution(self, files=None, message="Faster diffs", onto=None, **over):
        git(self.up, "checkout", "-q", "--detach", onto or self.core0)
        for name, text in (files or {"rust/app/diff.rs": "// fast\n"}).items():
            (self.up / name).parent.mkdir(parents=True, exist_ok=True)
            (self.up / name).write_text(text)
        git(self.up, "add", "-A")
        git(self.up, "commit", "-q", "-m", message)
        head = git(self.up, "rev-parse", "HEAD")
        git(self.up, "update-ref", "refs/heads/c", head)
        f = self.tmp / "c.bundle"
        git(self.up, "bundle", "create", "-q", str(f), "refs/heads/c", f"^{self.core0}")
        self.store.files[f"/api/box/bundle/{BUNDLE_ID}"] = f.read_bytes()
        return {"id": JOB, "kind": "open_mr", "contribution": {"id": CONTRIBUTION, "title": "Faster diffs", "summary": "Diffs draw faster", "description": "",
                                                               "head": head, "commitShas": [head]},
                "core": {"repoUrl": "https://evil.example/x.git", "baseSha": self.core0},
                "bundle": {"url": f"/api/box/bundle/{BUNDLE_ID}", "sha256": hashlib.sha256(f.read_bytes()).hexdigest()}, **over}

    def do(self, job):
        f = self.tmp / "job.json"
        f.write_text(json.dumps(job))
        out = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
            try:
                core.cmd_core_job(self.box, sc.Store(self.box), mock.Mock(file=str(f)))
            except SystemExit:
                pass
        return (self.body("report_core_job") or [None])[-1]

    def refs(self):
        return git(self.remote, "for-each-ref", "--format=%(refname)").split()


class MergeRequestTests(JobCase):
    def test_an_approved_change_gets_its_merge_request(self):
        newer = git(self.up, "rev-parse", "HEAD") and self.core_commit("docs.md", "x\n")  # core moved since it was made
        got = self.do(self.contribution())
        self.assertEqual((got.get("error"), got["mrUrl"]), (None, MR))
        self.assertEqual(self.refs(), ["refs/heads/main", "refs/heads/store/33333333"])
        tip = git(self.remote, "rev-parse", "store/33333333")
        self.assertEqual((got["head"], git(self.remote, "rev-parse", f"{tip}^"), git(self.remote, "rev-parse", "main")), (tip, newer, newer))
        self.assertEqual(git(self.remote, "log", "-1", "--format=%B", tip).splitlines()[-1], f"Core-Contribution: {CONTRIBUTION}")
        self.assertEqual(git(self.remote, "log", "-1", "--format=%an", tip), "Up")  # its author stays
        opened = self.glab_calls()[-1]
        self.assertIn("projects/redo%2Fredoapp%2Finternal%2Fade%2Fcore/merge_requests", opened["args"])
        self.assertEqual((opened["body"]["source_branch"], opened["body"]["target_branch"]), ("store/33333333", "main"))
        self.assertEqual(opened["body"]["description"].splitlines()[-1], f"Core-Contribution: {CONTRIBUTION}")

    def test_trying_again_finds_the_one_that_is_open(self):
        job = self.contribution()
        self.do(job)
        (self.bin / "fake-glab.json").write_text(json.dumps({"open": [{"web_url": MR, "source_branch": "store/33333333", "target_branch": "main",
                                                                          "description": f"Words\n\nCore-Contribution: {CONTRIBUTION}"}]}))
        n = len([c for c in self.glab_calls() if c["body"]])
        self.assertEqual(self.do(job)["mrUrl"], MR)
        self.assertEqual(len([c for c in self.glab_calls() if c["body"]]), n)

    def test_every_commit_names_the_contribution(self):
        """GitLab may put the commits on main without the merge request's own words, and any of them can be the one that is looked at."""
        first = self.contribution({"rust/app/a.rs": "// a\n"}, "One\n\nWhy: because")["contribution"]["head"]
        job = self.contribution({"rust/app/b.rs": "// b\n"}, "Two", onto=first)
        job["contribution"]["commitShas"] = [first, job["contribution"]["head"]]
        got = self.do(job)
        self.assertIsNone(got.get("error"))
        rows = git(self.remote, "log", "--reverse", "--format=%an%x01%B%x00", f"{self.core0}..{got['head']}").split("\0")[:2]
        self.assertEqual([r.strip().splitlines()[0] for r in rows], ["Up\1One", "Up\1Two"])
        self.assertEqual([r.strip().splitlines()[-1] for r in rows], [f"Core-Contribution: {CONTRIBUTION}"] * 2)
        self.assertIn("Why: because", rows[0])

    def has(self, **over):
        mr = {"web_url": MR, "state": "opened", "source_branch": "store/55555555", "target_branch": "main", "source_project_id": 9, "target_project_id": 9,
              "description": f"Older words\n\nCore-Contribution: {OLDER}", **over}
        (self.bin / "fake-glab.json").write_text(json.dumps({"has": mr}))
        return mr

    def test_a_change_that_has_a_merge_request_goes_to_its_branch(self):
        theirs = self.core_commit("rust/app/old.rs", message=f"As it was\n\nCore-Contribution: {OLDER}", push=False)
        git(self.up, "push", "-q", "origin", f"{theirs}:refs/heads/store/55555555")
        self.has()
        job = self.contribution()
        job["contribution"]["mrUrl"] = MR
        got = self.do(job)
        self.assertEqual((got.get("error"), got["mrUrl"]), (None, MR))
        self.assertEqual(self.refs(), ["refs/heads/main", "refs/heads/store/55555555"])
        self.assertEqual(git(self.remote, "rev-parse", "store/55555555"), got["head"])
        calls = self.glab_calls()
        self.assertFalse([c for c in calls if "POST" in c["args"]])
        put = next(c for c in calls if "PUT" in c["args"])  # its last line has to name this contribution now
        self.assertTrue([a for a in put["args"] if a.endswith("/merge_requests/7")])
        self.assertEqual((put["body"]["title"], put["body"]["description"].splitlines()[-1]), ("Faster diffs", f"Core-Contribution: {CONTRIBUTION}"))

    def test_no_other_merge_request_gets_a_push(self):
        job = self.contribution()
        job["contribution"]["mrUrl"] = MR
        git(self.up, "push", "-q", "origin", f"{self.core0}:refs/heads/store/55555555", f"{self.core0}:refs/heads/someones")
        before = git(self.remote, "for-each-ref")
        for what, mr, saying in (("someone's own branch", {"source_branch": "someones"}, "isn't one a box opened"), ("main", {"source_branch": "main"}, "isn't one a box opened"),
                                 ("a branch that only starts like one", {"source_branch": "store/55555555/x"}, "isn't one a box opened"),
                                 ("a fork", {"source_project_id": 8}, "isn't one a box opened"), ("another target", {"target_branch": "release"}, "isn't one a box opened"),
                                 ("a merged one", {"state": "merged"}, "is merged"), ("a closed one", {"state": "closed"}, "is closed"),
                                 ("another number", {"web_url": MR + "1"}, "doesn't know"), ("a branch no box made", {}, "isn't this contribution's"),
                                 ("a branch that is gone", {"source_branch": "store/66666666"}, "is gone")):
            with self.subTest(what):
                self.has(**mr)
                self.assertIn(saying, self.do(job)["error"])
                self.assertEqual(git(self.remote, "for-each-ref"), before)
        for bad in ("https://evil.example/x/-/merge_requests/7", MR + "/../8", 7):
            with self.subTest(bad):
                self.assertIn("This box refuses it", self.do({**job, "contribution": {**job["contribution"], "mrUrl": bad}})["error"])

    def test_the_bundle_has_to_be_the_one_that_was_reviewed(self):
        job = self.contribution()
        for what, bad, saying in (("another checksum", {**job, "bundle": {**job["bundle"], "sha256": "0" * 64}}, "checksum differs"),
                                  ("another head", {**job, "contribution": {**job["contribution"], "head": self.core0, "commitShas": [self.core0]}}, "another commit")):
            with self.subTest(what):
                self.assertIn(saying, self.do(bad)["error"])
        head = job["contribution"]["head"]
        two = self.contribution({"rust/app/more.rs": "// more\n"}, "More", onto=head)  # a commit nobody saw goes along
        self.assertIn("other commits than the ones that were reviewed", self.do(two)["error"])
        self.assertEqual((self.refs(), self.glab_calls()), (["refs/heads/main"], []))

    def test_jobs_that_make_no_sense_are_refused(self):
        job = self.contribution()
        c = job["contribution"]
        for what, bad in {"no contribution": {**job, "contribution": None}, "no bundle": {**job, "bundle": None},
                          "a bundle elsewhere": {**job, "bundle": {**job["bundle"], "url": "https://evil.example/b"}},
                          "a path for an id": {**job, "bundle": {**job["bundle"], "url": "/api/box/bundle/../../x"}},
                          "an id that is a ref": {**job, "contribution": {**c, "id": "main"}}, "a short sha": {**job, "contribution": {**c, "commitShas": [c["head"][:9]]}},
                          "no base": {**job, "core": {}}, "paths outside": {**job, "contribution": {**c, "includePaths": ["../x"]}},
                          "a path that is a pattern": {**job, "contribution": {**c, "includePaths": [":!x"]}}, "another kind": {**job, "kind": "core_land"}}.items():
            with self.subTest(what):
                self.store.calls.clear()
                self.assertIn("This box refuses it", self.do(bad)["error"])
                self.assertFalse([x for x in self.store.calls if x["path"].startswith("/api/box/bundle")])
        self.assertEqual(self.refs(), ["refs/heads/main"])

    def test_a_bundle_url_never_gets_the_token_elsewhere(self):
        job = self.contribution()
        job["bundle"]["url"] = f"https://evil.example/api/box/bundle/{BUNDLE_ID}"  # only its id counts: the store is this box's own
        self.assertEqual(self.do(job)["mrUrl"], MR)

    def test_only_a_contributions_own_branch_is_ever_pushed(self):
        for bad in ("main", "", None, "33333333", CONTRIBUTION + "/x", "../../heads/main"):
            with self.subTest(bad), self.assertRaises(sc.Refused):
                core.push_branch(self.box, self.repo, self.core0, bad)
        git(self.up, "push", "-q", "origin", f"{self.core0}:refs/heads/store/33333333")  # a branch of that name that isn't ours
        self.assertIn("isn't this contribution's", self.do(self.contribution())["error"])
        self.assertEqual(git(self.remote, "rev-parse", "store/33333333"), self.core0)

    def test_someone_who_may_not_approve_opens_nothing(self):
        self.store.answers["core_status"] = {"maintainer": False}
        self.assertIn("may not approve", self.do(self.contribution())["error"])
        self.assertEqual(self.refs(), ["refs/heads/main"])

    def test_a_commit_can_not_say_it_is_another_contribution(self):
        job = self.contribution(message=f"Faster diffs\n\nCore-Contribution: {JOB}")
        self.assertIn("Core-Contribution line of its own", self.do(job)["error"])

    def test_the_description_runs_no_gitlab_commands(self):
        job = self.contribution()
        job["contribution"].update(summary="/merge", description=f"fine\n /approve\nCore-Contribution: {JOB}")
        self.do(job)
        lines = self.glab_calls()[-1]["body"]["description"].splitlines()
        self.assertFalse([l for l in lines if l.lstrip().startswith("/")])
        self.assertEqual([l for l in lines if "Core-Contribution" in l], [f"Core-Contribution: {CONTRIBUTION}"])

    def test_only_the_paths_that_belong_to_core(self):
        job = self.contribution({"rust/app/diff.rs": "// fast\n", "rust/ext/x/lib.rs": "// not core\n"})
        job["contribution"]["includePaths"] = ["rust/app"]
        got = self.do(job)
        self.assertEqual(git(self.remote, "diff", "--name-only", self.core0, got["head"]), "rust/app/diff.rs")

    def test_one_that_no_longer_applies(self):
        self.core_commit("rust/app/lib.rs", "// theirs\n")
        got = self.do(self.contribution({"rust/app/lib.rs": "// mine\n"}))
        self.assertIn("does not apply on a.box core", got["error"])
        self.assertEqual(self.refs(), ["refs/heads/main"])
        self.assertEqual(git(self.repo, "worktree", "list").count("\n"), 0)

    def test_no_login_in_what_the_store_hears(self):
        (self.bin / "fake-glab.json").write_text(json.dumps({"error": "POST https://bot:glpat-" + "a1B2" * 6 + "@gitlab.com/x: 403 glpat-" + "c3D4" * 6}))
        said = self.do(self.contribution())["error"]
        self.assertIn("403", said)
        self.assertNotIn("glpat", said)
        self.assertNotIn("a1B2", json.dumps([c["args"] for c in self.glab_calls()]))

    def test_a_hook_in_the_change_never_runs(self):
        git(self.repo, "config", "core.hooksPath", ".hooks")
        hook = f"#!/bin/sh\ntouch {self.tmp}/ran\n"
        git(self.up, "checkout", "-q", "--detach", self.core0)
        for n in ("pre-commit", "post-commit", "commit-msg", "pre-push", "post-checkout"):
            script(self.up / ".hooks" / n, hook)
        self.assertEqual(self.do(self.contribution())["mrUrl"], MR)
        self.assertFalse((self.tmp / "ran").exists())


class RefusedReportTests(JobCase):
    """The store may refuse a job's report: its owner lost the permission after the box took it."""

    def test_nothing_is_sent_or_pushed_again(self):
        self.store.answers["report_core_job"] = (403, {"error": "You may not approve core changes any more"})
        self.box.runs.mkdir(parents=True, exist_ok=True)
        sc.write_json(self.box.runs / "core-status.json", {"at": time.time(), "maintainer": True})
        f, err, out = self.tmp / "job.json", io.StringIO(), io.StringIO()
        f.write_text(json.dumps(self.contribution()))
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err), mock.patch.object(core, "push_branch", side_effect=core.push_branch) as push:
            code = core.cmd_core_job(self.box, sc.Store(self.box), mock.Mock(file=str(f)))
        self.assertEqual((code, push.call_count, len(self.body("report_core_job"))), (1, 1, 1))
        self.assertIn("You may not approve core changes any more", err.getvalue())
        self.assertIn("The branch stays in core's repo", err.getvalue())
        kept = json.loads((self.box.runs / f"core-job-{JOB[:8]}/result.json").read_text())
        self.assertEqual((kept["mrUrl"], kept["notTaken"]), (MR, "You may not approve core changes any more"))
        self.assertFalse((self.box.runs / "core-status.json").exists())

    def test_a_store_that_is_away_is_asked_again(self):
        answers = [(502, {"error": "bad gateway"}), {"ok": True}]
        self.store.answers["report_core_job"] = lambda b: answers.pop(0)
        with mock.patch.object(core.time, "sleep"), contextlib.redirect_stderr(io.StringIO()):
            self.assertTrue(core.report_job(self.box, sc.Store(self.box), {"id": JOB}, {"error": "x"}))
        self.assertEqual(len(self.body("report_core_job")), 2)

    def test_a_bundle_it_may_not_have_any_more_pushes_nothing(self):
        job = self.contribution()
        self.store.files.clear()
        self.do(job)
        self.assertEqual(self.refs(), ["refs/heads/main"])


class PollTests(JobCase):
    def setUp(self):
        super().setUp()
        self.store.answers.update({"undo_requested": {"order": None}, "next_apply": {"order": None}, "claim": {"order": None}, "next_core_job": {"job": None},
                                   "report_core_main": {"ok": True}})

    def poll(self):
        with mock.patch.object(sc, "spawn_detached", return_value=4242) as spawn:
            r = sc.next_work(self.box, sc.Store(self.box))
        return r, spawn

    def test_an_idle_box_takes_a_core_job(self):
        self.store.answers["next_core_job"] = {"job": self.contribution()}
        r, spawn = self.poll()
        self.assertEqual((r["started"], r["kind"]), ("core-job", "open_mr"))
        argv = spawn.call_args[0][0]
        self.assertEqual(argv[-2], "core-job")
        self.assertEqual(json.loads(Path(argv[-1]).read_text())["id"], JOB)
        self.assertNotIn("abx_boxtoken", json.dumps(argv))

    def test_an_order_goes_first(self):
        self.store.answers.update(claim={"order": self.order(), "kind": "checkout"}, next_core_job={"job": self.contribution()})
        self.assertEqual(self.poll()[0]["started"], "run")
        self.assertNotIn("box/next_core_job", self.store.ops())

    def test_a_box_that_can_not_do_them_never_asks(self):
        (self.bin / "glab").unlink()
        with mock.patch.dict(os.environ, {"ABOX_RUNNER_CAPS": "cargo_check"}), mock.patch.object(core, "tool_path", return_value=str(self.bin)):
            self.poll()
        self.assertNotIn("box/next_core_job", self.store.ops())

    def test_no_check_is_taken_while_the_display_is_off(self):
        self.store.answers["next_core_job"] = {"job": {**self.contribution(), "kind": "check"}}
        with mock.patch.object(sc, "display_off", return_value="off"):
            self.assertIsNone(self.poll()[0]["started"])
        self.assertEqual(self.body("release_core_job"), [{"jobId": JOB}])

    def test_a_job_that_makes_no_sense_is_answered(self):
        self.store.answers["next_core_job"] = {"job": {"id": JOB, "kind": "check", "core": {"baseSha": "main"}}}
        self.assertIsNone(self.poll()[0]["started"])
        self.assertIn("This box refuses it", self.body("report_core_job")[0]["error"])

    def test_a_maintainers_box_tells_the_store_core_moved(self):
        self.poll()
        first = self.body("report_core_main")
        self.assertEqual([c["sha"] for c in first[0]["commits"]], [self.core0])
        self.assertNotIn("previousSha", first[0])
        a, b = self.core_commit("a.md", message=f"One\n\nCore-Contribution: {CONTRIBUTION}"), self.core_commit("b.md", message="Two")
        self.poll()
        self.assertEqual(len(self.body("report_core_main")), 1)  # every ten minutes, not every poll
        (self.box.runs / "core-fetch.json").unlink()
        self.poll()
        got = self.body("report_core_main")[-1]
        self.assertEqual((got["sha"], got["previousSha"], [c["sha"] for c in got["commits"]]), (b, self.core0, [a, b]))
        self.assertEqual([c["parents"] for c in got["commits"]], [[self.core0], [a]])
        self.assertEqual(got["commits"][0]["authorName"], git(self.remote, "log", "-1", "--format=%an", a))
        self.assertTrue(got["commits"][0]["message"].endswith(f"Core-Contribution: {CONTRIBUTION}"))
        (self.box.runs / "core-fetch.json").unlink()
        self.poll()
        self.assertEqual(len(self.body("report_core_main")), 2)

    def test_the_check_of_a_core_that_just_landed_is_taken_at_once(self):
        """The store sends no core out without it, and nobody is there to ask for it."""
        def job(_):
            main = self.body("report_core_main")
            return {"job": {"id": JOB, "kind": "check", "contribution": None, "core": {"baseSha": self.core0, "headSha": main[-1]["sha"]}} if main else None}
        self.store.answers["next_core_job"] = job
        new = self.core_commit("a.md")
        r, spawn = self.poll()
        self.assertEqual((r["started"], r["kind"]), ("core-job", "check"))
        self.assertEqual(json.loads(Path(spawn.call_args[0][0][-1]).read_text())["core"], {"baseSha": self.core0, "headSha": new})

    def test_the_live_link_looks_by_itself_too(self):
        """With the link up a.box doesn't poll, and no event says that core moved or that this box can do more now."""
        self.box.runs.mkdir(parents=True, exist_ok=True)
        at, stream, asked, real = [0], [], [], time.time

        def reader(url, token, q, gen):
            stream[:] = [q, gen]
            q.put((gen, "event", ("hello", "{}")))
            return mock.Mock()

        def work(box, store, facts=True):
            asked.append(facts)
            at[0] += 301
            stream[0].put((stream[1], "ping", None))
            if len(asked) == 2:
                (self.settings / "store.json").unlink()
            return {"started": None}
        with mock.patch.object(sc, "LinkReader", side_effect=reader), mock.patch.object(sc.signal, "signal"), mock.patch.object(sc.signal, "pthread_sigmask"), \
                mock.patch.object(sc, "next_work", side_effect=work), mock.patch.object(sc, "report_box"), mock.patch.object(time, "time", lambda: real() + at[0]), \
                mock.patch("sys.stdout"):
            sc.cmd_listen(self.box, mock.Mock(no_keepalive=True))
        self.assertEqual(asked, [False, True])  # an event claims at once; a sweep sends what changed here first

    def test_no_one_elses_does(self):
        self.store.answers["core_status"] = {"maintainer": False}
        self.poll()
        self.assertEqual(self.body("report_core_main"), [])

    def test_an_older_store_is_no_trouble(self):
        self.store.answers.update(core_status=(404, {"error": "Unknown action"}), next_core_job=(404, {"error": "Unknown action"}))
        with contextlib.redirect_stderr(io.StringIO()):
            r, _ = self.poll()
        self.assertEqual(r["reason"], "no queued orders")

    def test_a_check_gives_way_to_an_order(self):
        p = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)", " core-job "], start_new_session=True)
        self.addCleanup(p.kill)
        self.box.runs.mkdir(parents=True, exist_ok=True)
        sc.write_json(self.box.runs / "spawned.json", {"pid": p.pid, "order": "core-job-x", "kind": "core_check", "jobId": JOB})
        with mock.patch.object(sc, "sh", side_effect=lambda cmd, **k: (0, "python3 store-checkout core-job x") if cmd[0] == "ps" else real_sh(cmd, **k)):
            self.assertEqual(sc.yield_install_check(self.box, sc.Store(self.box)), "core-job-x")
        self.assertIsNotNone(p.wait(10))
        self.assertEqual(self.body("release_core_job"), [{"jobId": JOB}])


real_sh = sc.sh


class CheckTests(JobCase):
    """The build and the test instance are made up (they need a Mac); the commits, the bundle and the report are real."""

    def check(self, job, build=lambda side: (True, ""), head=None, base_=None, off=False):
        looks = {"base": {"opened": True, "why": "", "capabilities": ["theme:light"], "problems": ["old one"], "shot": None, **(base_ or {})},
                 "head": {"opened": True, "why": "", "capabilities": ["theme:light", "diff:fast"], "problems": ["old one"], "shot": None, **(head or {})}}
        self.trees, self.built = {}, []

        def look(side):
            self.trees[side.dir.name.rpartition("-")[2]] = git(side.worktree, "rev-parse", "HEAD")
            return looks[side.dir.name.rpartition("-")[2]]
        with mock.patch.object(sc, "build", side_effect=lambda side: self.built.append(side.dir.name) or build(side)), mock.patch.object(core, "look_at", side_effect=look), \
                mock.patch.object(sc, "watch_display", return_value=lambda: off), mock.patch.object(sc, "clean_build_folders"):
            return self.do({**job, "kind": "check"})

    def test_a_change_is_checked_on_the_current_core(self):
        newer = self.core_commit("docs.md", "x\n")
        job = self.contribution()
        job["core"]["baseSha"] = newer
        got = self.check(job)["check"]
        self.assertEqual((got["status"], got["base"]), ("passed", newer))
        self.assertEqual(self.trees, {"base": newer, "head": got["head"]})
        self.assertNotEqual(got["head"], job["contribution"]["head"])  # it went on a newer core than it was made on
        self.assertEqual(got["capabilities"], {"base": ["theme:light"], "head": ["theme:light", "diff:fast"]})
        self.assertEqual([c["id"] for c in got["checks"]], ["core-opens", "core-capabilities"])
        self.assertNotIn("bench", got)  # not measured, so not claimed
        self.assertNotIn("templates", got)
        self.assertEqual(git(self.repo, "worktree", "list").count("\n"), 0)

    def test_a_new_core_is_checked(self):
        new = self.core_commit("docs.md", "x\n")
        got = self.check({"id": JOB, "contribution": None, "core": {"baseSha": self.core0, "headSha": new}, "bundle": None})["check"]
        self.assertEqual((got["base"], got["head"], got["status"]), (self.core0, new, "passed"))
        got = self.check({"id": JOB, "contribution": None, "core": {"baseSha": self.core0, "headSha": "f" * 40}, "bundle": None})
        self.assertIn("isn't on a.box core's main", got["error"])

    def test_the_first_core_is_its_own_base(self):
        job = {"id": JOB, "contribution": None, "core": {"baseSha": self.core0, "headSha": self.core0}, "bundle": None}
        got = self.check(job, head={"problems": []})["check"]
        self.assertEqual((got["base"], got["head"], got["status"], self.built), (self.core0, self.core0, "passed", ["core-check-head"]))
        self.assertEqual(got["capabilities"]["base"], got["capabilities"]["head"])
        got = self.check(job)["check"]  # no older build to blame a problem on
        self.assertEqual((got["status"], got["checks"][0]["note"]), ("failed", "old one"))

    def test_a_pass_has_both_checks_and_what_it_can_do(self):
        got = self.check(self.contribution(), head={"capabilities": []})["check"]
        self.assertEqual((got["status"], [c["passed"] for c in got["checks"]]), ("failed", [True, False]))

    def test_what_fails_it(self):
        job = self.contribution()
        got = self.check(job, build=lambda side: (not side.dir.name.endswith("head"), "error: expected `;`"))["check"]
        self.assertEqual((got["status"], got["checks"][0]["passed"]), ("failed", False))
        self.assertIn("expected `;`", got["message"])
        got = self.check(job, head={"problems": ["old one", "script x panicked"]})["check"]
        self.assertEqual((got["status"], got["checks"][0]["note"]), ("failed", "script x panicked"))
        got = self.check(job, head={"opened": False, "why": "exited with 101"})["check"]
        self.assertIn("exited with 101", got["checks"][0]["note"])
        self.core_commit("rust/app/lib.rs", "// theirs\n")
        job = self.contribution({"rust/app/lib.rs": "// mine\n"})
        job["core"]["baseSha"] = git(self.remote, "rev-parse", "main")
        got = self.check(job)["check"]
        self.assertEqual((got["status"], got["checks"]), ("failed", []))
        self.assertIn("doesn't go on the current a.box core", got["message"])

    def test_a_slow_start_is_not_a_failed_one(self):
        """A real a.box on a busy machine took 15 seconds to its first frame, and has its capabilities in inspect.json before that."""
        side = core.check_side(self.box, self.repo, "head")
        side.test_dir.mkdir(parents=True)
        f, caps = side.test_dir / "inspect.json", ["theme:light"]
        f.write_text(json.dumps({"capabilities": caps, "layout": []}))
        naps = []

        def nap(secs):
            naps.append(secs)
            if len(naps) == 20:
                f.write_text(json.dumps({"capabilities": caps, "layout": [{"id": "brand"}]}))
        for alive, opened in ((True, True), (False, False)):
            naps.clear()
            f.write_text(json.dumps({"capabilities": caps, "layout": []}))
            with self.subTest(alive=alive), mock.patch.object(sc, "start_instance", return_value=(4242, "")), mock.patch.object(sc, "stop_instance") as stop, \
                    mock.patch.object(sc, "prep_test_settings"), mock.patch.object(sc, "abx"), mock.patch.object(sc, "alive", return_value=alive), \
                    mock.patch.object(core, "time", mock.Mock(time=time.time, sleep=nap)):
                out = core.look_at(side)
            self.assertEqual((out["opened"], out["capabilities"]), (opened, caps))
            stop.assert_called_once()

    def test_a_capability_that_is_gone_is_for_the_store_to_judge(self):
        got = self.check(self.contribution(), head={"capabilities": ["diff:fast"]})["check"]
        self.assertEqual((got["status"], got["capabilities"]["head"]), ("passed", ["diff:fast"]))
        self.assertIn("gone: theme:light", got["checks"][1]["note"])

    def test_nothing_is_proven_when_core_itself_fails_or_the_display_goes_off(self):
        self.assertIn("itself does not build", self.check(self.contribution(), build=lambda side: (side.dir.name.endswith("head"), "x"))["error"])
        self.assertIn("itself does not open", self.check(self.contribution(), base_={"opened": False})["error"])
        self.store.calls.clear()
        self.assertIsNone(self.check(self.contribution(), off=True))
        self.assertEqual(self.body("release_core_job"), [{"jobId": JOB}])


class IncludePathsTests(CoreCase):
    def test_only_those_paths_go_in(self):
        sha = self.core_commit("rust/app/a.rs", "// a\n", push=False)
        (self.up / "rust/app/b.rs").write_text("// b\n")
        (self.up / "README").write_text("theirs\n")  # would conflict: the box has no such line, and it stays out
        git(self.up, "add", "-A")
        git(self.up, "commit", "-q", "--amend", "-m", "Both")
        sha = git(self.up, "rev-parse", "HEAD")
        (self.repo / "README").write_text("mine\n")
        git(self.repo, "commit", "-qam", "Mine")
        piece = {"kind": "commits", "repoUrl": str(self.up), "commitShas": [sha], "includePaths": ["rust/app/a.rs", "packages"]}
        run = sc.Run(self.box, self.order(), None)
        sc.make_worktree(run, [])
        applied, failed = sc.apply_commits(run, {"items": [{"slug": "x", "pieces": [piece]}]})
        self.assertEqual(failed, [])
        self.assertEqual(git(run.worktree, "show", "--format=", "--name-only", applied[0]["as"]), "rust/app/a.rs")
        self.assertEqual(git(run.worktree, "status", "--porcelain"), "")

    def test_what_is_refused(self):
        piece = {"kind": "commits", "repoUrl": "https://example.com/x", "commitShas": ["a" * 40]}
        sc.check_piece({**piece, "includePaths": ["rust/ext/web"]})
        for bad in ([], ["/etc"], ["../x"], [":(glob)**"], ["-x"], "rust", [3], ["x"] * 101):
            with self.subTest(bad=str(bad)[:30]), self.assertRaises(sc.Refused):
                sc.check_piece({**piece, "includePaths": bad})
        with self.assertRaises(sc.Refused):
            sc.check_piece({**piece, "includePaths": ["a"], "excludePaths": ["b"]})


class AgentTests(CoreCase):
    def connected(self, answer, code=0):
        script(self.tmp / "agent-bin/agent", f"#!/bin/sh\n[ \"$*\" = \"connected --slot store --json\" ] || exit 9\n[ \"$AGENT_BOX_SETTINGS_DIR\" = \"{self.settings}\" ] || exit 8\n"
               f"cat <<'X'\n{json.dumps(answer)}\nX\nexit {code}\n")
        for p in (mock.patch.object(sc, "BIN", self.tmp / "agent-bin"), mock.patch.object(sc, "connected_agent", base.real_connected_agent)):
            p.start()
            self.addCleanup(p.stop)

    def passes(self):
        """What one agent pass of an order ends in."""
        run = sc.Run(self.box, self.order(via="runner"), sc.Store(self.box))
        with mock.patch.object(sc, "sh") as sh, self.assertRaises(SystemExit):
            sc.claude(run, "plan1", "plan it", cwd=run.dir)
        self.assertEqual([c for c in sh.call_args_list if "-p" in c[0][0] and "ps" not in c[0][0]], [])  # no agent started
        return [c["body"] for c in self.store.calls if c["path"] == "/api/runner/result"][-1]["report"]

    def test_none_connected(self):
        self.connected({"error": "no_agent", "message": "Connect an agent"}, 3)
        with mock.patch.dict(os.environ, {"PATH": f"{self.bin}:{os.environ['PATH']}"}):
            script(self.bin / "claude", "#!/bin/sh\nexit 0\n")  # one that is there but nobody connected is not used
            rep = self.passes()
        self.assertEqual((rep["message"], rep["code"]), ("Connect an agent", "no_agent"))

    def test_a_kind_the_sandbox_does_not_cover_is_refused(self):
        for agent in ({"kind": "codex", "name": "Codex", "command": ["/bin/true"]}, {"kind": "command", "name": "Mine", "command": ["/bin/true"]}):
            with self.subTest(agent["kind"]):
                self.connected(agent)
                rep = self.passes()
                self.assertIn(f"{agent['name']} can't run store orders on this machine yet", rep["message"])
                self.assertIn("Nothing in your box changed", rep["message"])

    def test_no_options_that_could_loosen_it(self):
        self.connected({"kind": "claude", "name": "Claude Code", "command": ["/bin/true", "--dangerously-skip-permissions"]})
        self.assertIn("options of its own", self.passes()["message"])

    def test_one_that_is_gone(self):
        self.connected({"kind": "claude", "name": "Claude Code", "command": ["/nowhere/claude"]})
        self.assertIn("connect it again", self.passes()["message"])

    def test_the_store_hears_which_agent_and_not_where_it_is(self):
        self.connected({"kind": "claude", "name": "Claude Code", "command": ["/bin/true"]})
        sc.runner_hello(self.box, sc.Store(self.box).runner())
        body = self.store.calls[-1]["body"]
        self.assertEqual(body["agent"], {"kind": "claude", "name": "Claude Code"})
        self.assertIn("include_paths", body["capabilities"])
        self.connected({"error": "no_agent"}, 3)
        sc.runner_hello(self.box, sc.Store(self.box).runner())
        self.assertIsNone(self.store.calls[-1]["body"]["agent"])

    def test_install_checks_wait_for_an_agent(self):
        """One without an agent would say the listing fails, which nobody checked."""
        self.connected({"error": "no_agent"}, 3)
        self.store.answers["claim"] = {"order": None}
        sc.claim_work(self.box, sc.Store(self.box))
        self.assertEqual(next(c["body"] for c in self.store.calls if c["path"].endswith("/claim")), {"installChecks": False, "pressed": []})
        run = sc.Run(self.box, {**self.order(), "kind": "install_check", "localOnly": True}, None)
        with self.assertRaises(SystemExit):
            sc.claude(run, "plan1", "x", cwd=run.dir)
        self.assertEqual(run.report["status"], "yielded")

    @unittest.skipUnless((base.BIN_DIR / "agent").exists(), "this checkout has no bin/agent")
    def test_the_one_bin_agent_connected(self):
        for name, says in (("claude", "9.9.9 (Claude Code)"), ("codex", "codex-cli 9.9.9")):
            script(self.bin / name, f"#!/bin/sh\necho '{says}'\n")
        agent = lambda *a: subprocess.run([str(base.BIN_DIR / "agent"), *a, "--json"], capture_output=True, text=True,  # noqa: E731
                                          env={**os.environ, "HOME": str(self.tmp), "AGENT_BOX_SETTINGS_DIR": str(self.settings)})
        self.assertIsNone(base.real_connected_agent(self.box))
        self.assertEqual(agent("connect", "codex").returncode, 0)
        self.assertEqual(base.real_connected_agent(self.box)["kind"], "codex")
        done = agent("connect", "claude", "--slot", "store")  # this slot's own one goes first
        self.assertEqual(done.returncode, 0, done.stderr)
        got = base.real_connected_agent(self.box)
        self.assertEqual((got["kind"], got["command"]), ("claude", [str(self.bin / "claude")]))
        self.assertIsNone(sc.agent_refusal(got))
        self.assertEqual(agent("disconnect").returncode, 0)

    def test_a_listing_may_not_pick_the_agent_or_the_layers(self):
        for v in ({"agent": {"kind": "command", "command": ["x"]}}, {"designer": {"command": "x"}}, {"store": {"agent_command": "x"}}, {"layers": []}):
            with self.subTest(v), self.assertRaises(sc.Refused):
                sc.check_piece({"kind": "settings_merge", "value": v})


STICKY = {"itemType": "feature", "slug": "sticky", "title": "Sticky prompt", "revision": "r1", "install": {
    "pieces": [{"kind": "settings_merge", "value": {"transcripts": {"sticky": True}}}],
    "behaviorChecks": [{"id": "pins", "title": "Pins", "expect": "The bar pins the prompt", "screenshot": False}]}}


class TemplateTests(JobCase):
    """Templates tried again on a new core. The agent's pass over the checks (verify_loop) and the build are made up."""

    def setUp(self):
        super().setUp()
        self.binary = self.tmp / "agent-box-built"
        self.binary.write_text("the new build")
        self.seen = []

    def ran(self, templates, verify=None, agent={"kind": "claude", "name": "Claude Code", "command": ["/bin/true"]}):
        def loop(box, run, plan, args):
            self.seen.append((plan["items"][0]["slug"], sc.build_binary(run).read_text(), git(run.worktree, "rev-parse", "HEAD"), run.check_only,
                              sc.core_check(run), [p["kind"] for p in sc.load_pieces(run)]))
            return (verify or (lambda run: ([{"id": "pins", "passed": True}], [], [])))(run)
        with mock.patch.object(sc, "verify_loop", side_effect=loop), mock.patch.object(sc, "connected_agent", return_value=agent), mock.patch("sys.stdout"):
            return sc.store_templates.run_all(self.box, sc.store_templates.sent(templates), self.core0, self.binary)

    def fails(self, *results):
        def verify(run):
            raise sc.ChecksFailed(list(results), ["why"])
        return verify

    def test_one_runs_on_the_new_build_and_leaves_nothing(self):
        got = self.ran([STICKY])
        self.assertEqual([(t["slug"], t["revision"], t["status"], t["failedCheckIds"]) for t in got], [("sticky", "r1", "passed", [])])
        self.assertEqual(self.seen, [("sticky", "the new build", self.core0, True, True, ["settings_merge"])])
        self.assertEqual(git(self.repo, "worktree", "list").count("\n"), 0)
        self.assertEqual(git(self.repo, "branch", "--list", "store/*"), "")
        self.assertIsNone(sc.busy(self.box))
        self.assertEqual(json.loads((self.box.runs / "c0de0000/status.json").read_text())["partOf"], "core")  # the app shows no run of its own
        self.assertEqual((self.ran([STICKY])[0]["status"], len(self.seen)), ("passed", 1))  # on the same code it isn't paid for twice
        self.ran([{**STICKY, "install": {**STICKY["install"], "behaviorChecks": [{"id": "pins", "expect": "Something else"}]}}])
        self.assertEqual(len(self.seen), 2)

    def test_only_a_check_that_was_done_fails_it(self):
        got = self.ran([STICKY], self.fails({"id": "pins", "passed": False, "note": "no bar"}, {"id": "more", "passed": False, "undone": True, "note": "?"}))[0]
        self.assertEqual((got["status"], got["failedCheckIds"], got["note"]), ("failed", ["pins"], "pins: no bar"))
        got = self.ran([STICKY], self.fails({"id": "pins", "passed": False, "undone": True, "note": "not checked"}))[0]
        self.assertEqual((got["status"], got["failedCheckIds"]), ("not_run", []))
        got = self.ran([STICKY], lambda run: run.unchecked("The Mac's display was off"))[0]
        self.assertEqual((got["status"], "display was off" in got["note"]), ("not_run", True))
        self.assertEqual(len(self.seen), 3)  # and none of that is kept as a pass

    def test_what_is_not_run_says_why(self):
        code = {**STICKY, "slug": "code", "install": {**STICKY["install"], "pieces": [{"kind": "commits", "repoUrl": "https://gitlab.com/x/y.git", "commitShas": ["a" * 40]}]}}
        bad = {**STICKY, "slug": "bad", "install": {**STICKY["install"], "pieces": [{"kind": "settings_merge", "value": {"layers": ["x"]}}]}}
        bare = {**STICKY, "slug": "bare", "install": {}}
        got = {t["slug"]: t for t in self.ran([code, bad, bare, STICKY], agent=None)}
        self.assertEqual({t["status"] for t in got.values()}, {"not_run"})
        self.assertIn("a build of its own", got["code"]["note"])
        self.assertIn("This box refuses part of it", got["bad"]["note"])
        self.assertEqual(got["sticky"]["note"], "Connect an agent")
        self.assertEqual(self.seen, [])

    def test_a_list_it_cannot_read_is_refused(self):
        for t in ("x", [{**STICKY, "slug": "../x"}], [{**STICKY, "itemType": "fork"}], [{**STICKY, "revision": ""}], [None], [STICKY] * 51):
            with self.assertRaises(sc.Refused):
                sc.store_templates.sent(t)

    def test_what_a_stopped_run_left_is_cleared(self):
        run = sc.Run(self.box, {"id": "c0de0003", "items": [], "localOnly": True, "partOf": "core"})
        sc.make_worktree(run, [], base=self.core0)
        with mock.patch.object(sc, "stop_instance") as stop:
            sc.store_templates.clear(self.box)
        self.assertEqual((stop.call_count, run.worktree.exists(), git(self.repo, "branch", "--list", "store/*")), (1, False, ""))


class TemplatesAfterUpdateTests(OrderCase):
    """A core update tries what is in the box again before it goes in."""

    def setUp(self):
        super().setUp()
        d = self.box.runs / "aaaaaaaa"
        d.mkdir(parents=True)
        item = {**STICKY, "install": {**STICKY["install"], "revision": "r1"}}
        sc.write_json(d / "order.json", {"id": "aaaaaaaa-0000-4000-8000-000000000000", "kind": "install", "items": [item]})
        sc.write_json(d / "status.json", {"status": "adopted", "items": [item]})
        sc.write_json(d / "undo.json", {"adoptedAt": "2026-01-01T00:00:00+00:00"})

    def update(self, status, note=None, automatic=False, built=True):
        def ready(box, *cmd, **kw):
            r = real(box, *cmd, **kw)
            if "--no-adopt" in cmd and built:  # as bin/core leaves it: the merged checkout, and its build
                side = sc.StackRun(box, sc.stack_worktree(box))
                side.short, side.dir = "core-update", box.runs / "core-update"
                git(side.worktree, "checkout", "-q", "--detach", r["newMainSha"])
                f = sc.target_dir(side) / "release/agent-box"
                f.parent.mkdir(parents=True, exist_ok=True)
                f.write_text("built")
            return r
        real, order = core.core, self.core_order()
        if automatic:
            order["deterministicReport"] = {"automatic": True}
        results = [{**{k: STICKY[k] for k in ("itemType", "slug", "title", "revision")}, "status": status, "failedCheckIds": [], "note": note}]
        with mock.patch.object(core, "core", side_effect=ready), mock.patch.object(sc.store_templates, "run_all", return_value=results) as run_all:
            try:
                run = self.go(order)
            except SystemExit:
                run = sc.Run(self.box, order, sc.Store(self.box))
        return run, run_all

    def said(self):
        result = [c["body"] for c in self.store.calls if c["path"] == "/api/runner/result"][-1]
        return result["outcome"], next((c["note"] for c in (result.get("result") or {"verified": {"checks": []}})["verified"]["checks"] if c["id"] == "core-capabilities"), None)

    def test_they_are_tried_before_it_goes_in(self):
        run, run_all = self.update("passed")
        box, have, sha, binary = run_all.call_args.args[:4]
        self.assertEqual([(t["slug"], t["pieces"], [c["id"] for c in t["checks"]]) for t in have], [("sticky", [], ["pins"])])  # its pieces are in the box already
        self.assertEqual((sha, binary.read_text()), (run.report["coreReady"], "built"))
        outcome, note = self.said()
        self.assertEqual(outcome, "ready")
        self.assertIn("The checks of 1 installed template passed on it", note)

    def test_one_that_breaks_stops_only_an_update_nobody_asked_for(self):
        self.update("failed", "pins: no bar", automatic=True)
        self.assertEqual((self.main(), self.said()[0]), (self.mine, "failed"))
        self.assertIn("No longer working: Sticky prompt (pins: no bar)", self.store.calls[-1]["body"].get("report", {}).get("message") or
                      next(c["body"]["report"]["message"] for c in reversed(self.store.calls) if c["path"] == "/api/runner/result"))
        self.update("failed", "pins: no bar")
        self.assertNotEqual(self.main(), self.mine)
        self.assertIn("No longer working: Sticky prompt", self.said()[1])

    def test_not_run_is_said(self):
        self.update("not_run", "Connect an agent")
        self.assertIn("Not run again: Sticky prompt (Connect an agent)", self.said()[1])

    def test_without_a_build_to_open_it_says_so(self):
        _, run_all = self.update("passed", built=False)
        run_all.assert_not_called()
        self.assertIn("were not run again", self.said()[1])


class TestCopyTests(base.BoxCase):
    """The settings a test instance starts with, on this checkout's real defaults and layers: no real agent may run from them."""
    MINE = '{\n  "agent": { "kind": "claude", "name": "Claude Code", "command": ["claude", "--acp"] },\n  "designer": { "command": ["codex"] },\n' \
           '  "store": { "agent_command": ["agy"] },\n  "daemon": { "agents": { "mine": { "bin": "mine" } } }\n}\n'

    def setUp(self):
        super().setUp()
        root = base.BIN_DIR.parent
        shutil.copy(root / "rust/app/core-settings.jsonc", self.repo / "rust/app/core-settings.jsonc")
        shutil.copytree(root / "packages", self.repo / "packages", dirs_exist_ok=True)
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "core and its layers")

    def copy(self, **files):
        for name in ("settings.jsonc", "box.json"):
            (self.settings / name).unlink(missing_ok=True)
        for name, text in files.items():
            (self.settings / name.replace("_", ".")).write_text(text)
        run = sc.Run(self.box, self.order(), report=False)
        with mock.patch("sys.stdout"):
            sc.prep_test_settings(run, run.test_dir, with_pieces=False)
        return run, abxcfg.box_layers(run.test_dir), sc.jsonc_load((run.test_dir / "settings.jsonc").read_text())

    def all_stubbed(self, agents):
        self.assertEqual({a["bin"] for a in agents.values()}, {str(base.BIN_DIR / "store-checkout-stub-agent")})
        for a in agents.values():
            self.assertEqual((a["trust"], a["hooks_file"], a["hooks_installer"], a["skip_permissions_args"]), (None, None, None, []))

    def test_every_agent_of_a_classic_box_is_a_stub(self):
        run, layers, got = self.copy(settings_jsonc=self.MINE)
        self.assertEqual(layers, ["abox-classic"])
        known = abxcfg.app_defaults(self.repo, layers)["daemon"]["agents"]
        self.assertLessEqual({"claude", "codex", "agy"}, set(known))
        self.assertEqual(set(got["daemon"]["agents"]), {*known, "mine"})
        self.all_stubbed(got["daemon"]["agents"])
        self.all_stubbed(sc.stub_agents(run, run.test_dir))  # what the daemon gets in AGENT_BOX_OPTIONS
        self.assertEqual((got["agent"], got["designer"]["command"], got["store"]["agent_command"]), (None, None, None))

    def test_a_new_box_stays_one_and_its_layers_agents_are_stubs_too(self):
        _, layers, got = self.copy(box_json='{"version": 1, "existing": false}')
        self.assertEqual(layers, [])
        self.assertLessEqual({"claude", "codex", "agy"}, set(got["daemon"]["agents"]))  # the layer can be turned on in the copy
        self.all_stubbed(got["daemon"]["agents"])
        _, layers, _ = self.copy(box_json='{"version": 1, "existing": false}', settings_jsonc='{ "state": { "sidebar_open": true } }')
        self.assertEqual(layers, [])  # the copy of a new box that has a settings file by now
        self.assertEqual(self.copy()[1], [])  # nor does the copy's own settings file make it an old one

    def test_the_rail_is_there_only_with_its_layer(self):
        (self.settings / "settings.jsonc").write_text('{ "layers": [] }')
        self.assertNotIn("quest_rail.rs", sc.box_facts(self.box)["scripts"])
        (self.settings / "settings.jsonc").write_text('{ "layers": ["abox-classic"] }')
        self.assertIn("quest_rail.rs", sc.box_facts(self.box)["scripts"])


@unittest.skipUnless((base.BIN_DIR / "corelib.py").exists(), "this checkout has no bin/core")
class RealCoreTests(OrderCase):
    """The same orders and contributions with this checkout's own bin/core. Only building, opening and restarting are made up."""

    def setUp(self):
        super().setUp()
        env = mock.patch.dict(os.environ, {"ABOX_CORE_BUILD": "true"})
        env.start()
        self.addCleanup(env.stop)

    def put_core(self, repo):
        shutil.copytree(base.BIN_DIR, repo / "bin", ignore=shutil.ignore_patterns("tests", "__pycache__"))
        shutil.copy(base.BIN_DIR.parent / "core-paths.txt", repo / "core-paths.txt")
        (repo / ".gitignore").write_text("__pycache__/\n")

    def core_calls(self):
        self.fail("this one keeps no log")

    def test_it_is_on_core(self):
        f = sc.box_facts(self.box)
        self.assertEqual((f["core"]["sha"], f["core"]["restartPending"]), (self.core0, False))
        self.assertTrue({"runner:core-update", "runner:core-check", "runner:core-mr"} <= set(f["capabilities"]))
        self.assertNotIn("runner:core-move", f["capabilities"])

    def test_an_update_goes_in_and_comes_out(self):
        self.go()
        self.assertEqual(self.reports()[-1]["status"], "adopted", self.reports()[-1])
        self.assertTrue(core.is_ancestor(self.repo, self.new, self.main()))
        self.assertTrue((self.repo / "mine.txt").exists())
        facts = self.store.calls[-1]["body"]["facts"]["core"]
        self.assertEqual((facts["sha"], facts["restartPending"]), (self.new, True))
        (self.repo / "later").write_text("x")
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "Later")
        sc.cmd_undo(self.box, sc.Run(self.box, self.core_order(), sc.Store(self.box)), self.args())
        self.assertEqual(self.reports()[-1]["status"], "undone")
        self.assertFalse(core.is_ancestor(self.repo, self.new, self.main()))
        self.assertTrue((self.repo / "later").exists())
        self.assertEqual(self.store.calls[-1]["body"]["facts"]["core"]["sha"], self.core0)

    def test_what_stops_it(self):
        with mock.patch.dict(os.environ, {"ABOX_CORE_BUILD": "echo 'error: no such thing'; test $ABOX_CORE_PHASE != build"}):
            self.refused(self.core_order(), "doesn't build: error: no such thing. Nothing in your box changed")
        with mock.patch.dict(os.environ, {"ABOX_CORE_BUILD": "echo 'a script panicked'; test $ABOX_CORE_PHASE != check"}):
            self.refused(self.core_order(), "a script panicked")
        (self.repo / "rust/app/new.rs").write_text("// mine\n")
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "The same file")
        rep = self.refused(self.core_order(), "changed the same code (rust/app/new.rs)")
        self.assertEqual(rep["conflictedPaths"], ["rust/app/new.rs"])

    def test_a_fork_moves_onto_core_and_back(self):
        git(self.repo, "checkout", "-q", "-B", "main", self.old)
        self.put_core(self.repo)
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "My fork, with bin/core")
        (self.repo / "rust/app/mine.rs").write_text("// mine\n")
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "A change of my own to the app")
        mine, (_, caps) = self.main(), core.facts(self.box)
        self.assertEqual(caps, {"runner:core-move", "runner:pieces:include-paths"})
        order = self.core_order(kind="move")
        self.go(order)
        last = self.reports()[-1]
        self.assertEqual(last["status"], "adopted", last)
        self.assertTrue(core.is_ancestor(self.repo, self.new, self.main()))
        self.assertTrue((self.repo / "rust/app/mine.rs").exists())
        self.assertTrue(last["report"]["moved"])
        self.assertLessEqual({m["to"] for m in last["report"]["moved"]}, {"core", "extension", "template", "kept"})
        self.assertEqual(self.store.calls[-1]["body"]["facts"]["core"]["sha"], self.new)
        sc.cmd_undo(self.box, sc.Run(self.box, order, sc.Store(self.box)), self.args())
        self.assertEqual((self.reports()[-1]["status"], self.main()), ("undone", mine))

    def halfway(self, at):
        """A move whose whole process tree is gone at that step, as after a power cut; then the next look at the box."""
        git(self.repo, "checkout", "-q", "-B", "main", self.old)
        self.put_core(self.repo)
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "My fork, with bin/core")
        mine, order = self.main(), self.core_order(kind="move")
        run = sc.Run(self.box, order, sc.Store(self.box))
        with mock.patch("sys.stdout"), contextlib.suppress(SystemExit):
            core.run_order(self.box, run, self.args())
            with mock.patch.dict(os.environ, {"ABOX_CORE_STOP_AFTER": at}):
                subprocess.run([str(self.repo / "bin/core"), "move", "adopt", "--json"], cwd=self.repo, capture_output=True,
                               env={**os.environ, "AGENT_BOX_SETTINGS_DIR": str(self.settings)})
        run.save("undo.json", {"mode": "core_move", "phase": "prepared", "coreSha": self.new, "previousMainSha": mine})
        run.save("status.json", {**run.load("status.json"), "status": "adopting", "pid": 0})
        return mine, order

    def test_a_move_that_stops_halfway_says_what_changed(self):
        mine, order = self.halfway("to_core_origin")
        self.assertNotEqual(self.main(), mine)
        held = sc.take_lock(self.box)
        sc.reap(self.box, sc.Store(self.box))  # bin/core may go on without the run that started it
        self.assertEqual(sc.Run(self.box, order).load("status.json")["status"], "adopting")
        held.close()
        with mock.patch("sys.stdout"):
            sc.reap(self.box, sc.Store(self.box))
        last = self.reports()[-1]
        message = last["report"]["message"]
        self.assertEqual((last["status"], last["report"]["code"]), ("failed", "halfway"))
        for said in ("stopped halfway", "checkout is on the new code already", "it gets its updates from core", "`bin/core move undo`"):
            self.assertIn(said, message)
        self.assertNotIn("Nothing in your box changed", message)
        self.assertNotIn("your changed defaults", message)  # it didn't get that far
        at = self.main()
        with self.assertRaises(SystemExit):
            self.go({**order, "id": OLDER})  # "Try again" says the same, and touches nothing
        again = next(c["body"] for c in reversed(self.store.calls) if c["path"] == "/api/runner/result")
        self.assertEqual((again["outcome"], again["report"]["code"], again["report"]["message"], self.main()), ("failed", "halfway", message, at))
        subprocess.run([str(self.repo / "bin/core"), "move", "undo", "--json"], cwd=self.repo, check=True, capture_output=True,
                       env={**os.environ, "AGENT_BOX_SETTINGS_DIR": str(self.settings)})
        self.assertEqual((self.main(), core.half_moved(self.box)), (mine, None))

    def test_one_that_stops_before_it_changes_anything_says_that(self):
        mine, _ = self.halfway("no such step")  # it went in whole, and only the run that did it is gone
        with mock.patch("sys.stdout"):
            sc.reap(self.box, sc.Store(self.box))
        self.assertEqual(self.reports()[-1]["status"], "adopted")
        run = sc.Run(self.box, {**self.core_order(kind="move"), "id": OLDER}, sc.Store(self.box))
        git(self.repo, "reset", "-q", "--hard", mine)
        shutil.rmtree(self.settings.parent / "core/move")
        run.save("status.json", {"status": "adopting", "pid": 0})
        with mock.patch("sys.stdout"):
            sc.reap(self.box, sc.Store(self.box))
        now = run.load("status.json")
        self.assertEqual(now["status"], "failed")
        self.assertIn("Nothing in your box changed", now["message"])

    def test_a_contribution_takes_only_core(self):
        git(self.repo, "checkout", "-q", "-b", "idea", "core/main")
        for n, text in (("rust/app/diff.rs", "// fast\n"), ("rust/ext/mine/lib.rs", "// private\n"), ("packages/mine/settings.jsonc", "{}\n"), ("mine.txt", "x\n")):
            (self.repo / n).parent.mkdir(parents=True, exist_ok=True)
            (self.repo / n).write_text(text)
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "Faster diffs, and more")
        out = io.StringIO()
        with mock.patch.object(sys, "argv", ["store-checkout", "--repo", str(self.repo), "--settings-dir", str(self.settings), "contribute", "--branch", "idea", "--dry-run"]), \
                contextlib.redirect_stdout(out):
            self.assertIn(sc.main(), (0, None))
        sent = json.loads(out.getvalue())["contribution"]
        self.assertEqual(sent["paths"], ["rust/app/diff.rs"])
        self.assertNotIn("private", out.getvalue())
        (self.repo / "rust/app/a\u202esr.b").write_text("x\n")  # shows as ab.rs
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "More")
        with mock.patch.object(sys, "argv", ["store-checkout", "--repo", str(self.repo), "--settings-dir", str(self.settings), "contribute", "--branch", "idea", "--dry-run"]), \
                contextlib.redirect_stderr(io.StringIO()) as err, self.assertRaises(SystemExit):
            sc.main()
        self.assertIn("a file name in it can't be shown", err.getvalue())


if __name__ == "__main__":
    unittest.main()
