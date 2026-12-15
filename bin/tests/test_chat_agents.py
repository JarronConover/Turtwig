"""bin/chat's agent templates and Codex session discovery, against a temporary HOME.
Run: python3 -m unittest discover -s bin/tests"""

import argparse
import contextlib
import importlib.machinery
import importlib.util
import io
import json
import os
import shutil
import sqlite3
import subprocess
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

HOME = tempfile.mkdtemp(prefix="abx-chat-test-")
os.environ["HOME"] = HOME
os.environ.pop("CODER_AGENT_URL", None)
_loader = importlib.machinery.SourceFileLoader("chat", str(Path(__file__).resolve().parents[1] / "chat"))
_spec = importlib.util.spec_from_loader("chat", _loader)
chat = importlib.util.module_from_spec(_spec)
_loader.exec_module(chat)
chat.background = lambda *args: None


def tearDownModule():
    shutil.rmtree(HOME, ignore_errors=True)


def rollout(day, session, cwd, at, **meta):
    folder = Path(HOME, ".codex", "sessions", *day.split("-"))
    folder.mkdir(parents=True, exist_ok=True)
    path = folder / f"rollout-{day}T00-00-00-{session}.jsonl"
    stamp = time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime(at))
    payload = {"id": session, "cwd": cwd, "timestamp": stamp, "source": "cli", "thread_source": "user", **meta}
    path.write_text(json.dumps({"type": "session_meta", "payload": payload}) + "\n")
    os.utime(path, (at, at))
    return path


class StateCommitTests(unittest.TestCase):
    def test_a_commit_of_the_state_leaves_the_stores_files_out_and_says_so_to_other_machines(self):
        state = chat.STATE_DIR
        shutil.rmtree(state, ignore_errors=True)
        self.addCleanup(shutil.rmtree, state, True)
        run = lambda *a: subprocess.run(["git", "-C", str(state), *a], capture_output=True, text=True, check=True).stdout  # noqa: E731
        (state / "settings").mkdir(parents=True)
        run("init", "-q")
        run("config", "user.email", "t@example.invalid")
        run("config", "user.name", "T")
        (state / ".gitignore").write_text("target/\n")
        (state / "settings/store.json").write_text('{"token": "abx_x"}')
        for f in ("store-cache/a", "store-checkouts/a", "store-backups/a"):
            (state / f).parent.mkdir(parents=True)
            (state / f).write_text("x")
        (state / "note").write_text("x")
        chat.commit_state("one")
        self.assertEqual(run("ls-files").split(), [".gitignore", "note"])
        self.assertIn("settings/store.json", (state / ".gitignore").read_text().splitlines())
        chat.commit_state("again")
        self.assertEqual(run("rev-list", "--count", "HEAD").strip(), "1")

    def test_a_pull_never_swaps_the_apps_settings_for_the_other_machines_copy(self):
        """A pull was a rebase: it put the other machine's settings on disk for a moment, and the app showed them."""
        base = Path(tempfile.mkdtemp(dir=HOME))
        state, other, origin = chat.STATE_DIR, base / "other", base / "origin.git"
        shutil.rmtree(state, ignore_errors=True)
        self.addCleanup(shutil.rmtree, state, True)
        git = lambda d, *a: subprocess.run(["git", "-C", str(d), *a], capture_output=True, text=True, check=True).stdout.strip()  # noqa: E731

        def write(root, **files):
            for name, text in files.items():
                path = root / name.replace("__", "/")
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(text)

        subprocess.run(["git", "init", "-q", "--bare", "-b", "state", str(origin)], check=True)
        subprocess.run(["git", "clone", "-q", str(origin), str(state)], check=True, capture_output=True)
        for k, v in (("user.email", "t@example.invalid"), ("user.name", "T")):
            git(state, "config", k, v)
        write(state, settings__settings="old", settings__docs="old", registry__a="1", registry__b="1", registry__gone="1", cache__x="1")
        (state / ".gitignore").write_text("cache/\n")
        git(state, "add", "-A")
        git(state, "add", "-f", "cache/x")
        git(state, "commit", "-q", "-m", "base")
        git(state, "push", "-q", "origin", "HEAD:state")
        subprocess.run(["git", "clone", "-q", "-b", "state", str(origin), str(other)], check=True)
        for k, v in (("user.email", "o@example.invalid"), ("user.name", "O")):
            git(other, "config", k, v)
        write(other, settings__docs="theirs", registry__b="theirs", registry__new="theirs")
        (other / "registry/gone").unlink()
        git(other, "rm", "-q", "--cached", "cache/x")
        git(other, "add", "-A")
        git(other, "commit", "-q", "-m", "theirs")
        git(other, "push", "-q", "origin", "HEAD:state")

        # Both sides changed `docs` and `b`; `settings` has a change that isn't committed yet, and so does `b`.
        write(state, settings__settings="new", settings__docs="ours", registry__a="ours", registry__b="ours", registry__gone="ours")
        git(state, "add", "-A")
        git(state, "commit", "-q", "-m", "ours")
        write(state, settings__settings="newer", registry__b="ours, later")
        seen = {f: (state / "settings" / f).stat() for f in ("settings", "docs")}
        with mock.patch.object(chat, "app_runs_here", lambda: True), mock.patch.object(chat.abxcfg, "state_repo_url", lambda: str(origin)):
            chat.pull_state(force=True)
            read = lambda f: (state / f).read_text() if (state / f).exists() else None  # noqa: E731
            self.assertEqual([read(f) for f in ("settings/settings", "settings/docs")], ["newer", "ours"])
            for f, was in seen.items():
                now = (state / "settings" / f).stat()
                self.assertEqual((now.st_ino, now.st_mtime_ns), (was.st_ino, was.st_mtime_ns), f"{f} was written")
            self.assertEqual([read(f"registry/{f}") for f in ("a", "b", "new", "gone")], ["ours", "theirs", "theirs", None])
            self.assertEqual((read("cache/x"), git(state, "ls-files", "cache")), ("1", ""))  # ignored now: kept on disk
            chat.commit_state("after")
        self.assertEqual(git(state, "status", "--porcelain"), "")
        self.assertEqual(git(origin, "rev-parse", "state"), git(state, "rev-parse", "HEAD"))

        # The machine the app doesn't run on takes the settings, and has nothing of its own left to send.
        shutil.rmtree(state)
        shutil.copytree(other, state)
        with mock.patch.object(chat, "app_runs_here", lambda: False), mock.patch.object(chat.abxcfg, "state_repo_url", lambda: str(origin)):
            chat.pull_state(force=True)
        self.assertEqual((state / "settings/settings").read_text(), "newer")
        self.assertEqual(git(state, "rev-parse", "HEAD"), git(origin, "rev-parse", "state"))


def register(entry):
    chat.REGISTRY.mkdir(parents=True, exist_ok=True)
    (chat.REGISTRY / f"{entry['id']}.json").write_text(json.dumps(entry))


class Templates(unittest.TestCase):
    def test_optional_groups_drop_when_empty(self):
        t = ["{bin}", "--session-id", "{id}", ["--model", "{model}"], ["{prompt}"]]
        self.assertEqual(chat.fill(t, {"bin": "claude", "id": "x", "model": None, "prompt": "hi"}),
                         ["claude", "--session-id", "x", "hi"])
        self.assertEqual(chat.fill(t, {"bin": "claude", "id": "x", "model": "opus", "prompt": ""}),
                         ["claude", "--session-id", "x", "--model", "opus"])

    def test_claude_argv_is_unchanged(self):
        v = {"bin": "claude", "id": "c1", "session": "c1", "from": "s0", "name": "n", "model": "opus", "prompt": "go"}
        self.assertEqual(chat.fill(chat.AGENTS["claude"]["new"], v),
                         ["claude", "--session-id", "c1", "--remote-control", "n", "--settings", chat.CLAUDE_SETTINGS, "--model", "opus", "go"])
        self.assertEqual(chat.fill(chat.AGENTS["claude"]["resume"], dict(v, model=None)),
                         ["claude", "--resume", "c1", "--remote-control", "n", "--settings", chat.CLAUDE_SETTINGS])
        self.assertEqual(chat.fill(chat.AGENTS["claude"]["fork"], v),
                         ["claude", "--resume", "s0", "--fork-session", "--session-id", "c1", "--remote-control", "n",
                          "--settings", chat.CLAUDE_SETTINGS, "--model", "opus"])

    def test_codex_trusts_the_folder_inline(self):
        argv = chat.fill(chat.AGENTS["codex"]["resume"], {"bin": "codex", "session": "s1", "realdir": "/w", "model": None})
        self.assertEqual(argv[:3], ["codex", "resume", "s1"])
        self.assertIn('projects={"/w"={trust_level="trusted"}}', argv)

    def test_a_chat_without_an_agent_is_claude(self):
        self.assertEqual(chat.session_of({"id": "c1"}), "c1")
        self.assertIsNone(chat.session_of({"id": "c2", "agent": "codex"}))

    def test_permission_args_and_provider_agnostic_defaults(self):
        agy = {"skip_permissions_args": ["--dangerously-skip-permissions"]}
        no_bypass = {"bin": "plain"}
        opt_out = {"skip_permissions_args": ["--yolo"], "skip_permissions_default": False}
        self.assertEqual(chat.permission_args(agy, {"skip_permissions": True}), ["--dangerously-skip-permissions"])
        self.assertEqual(chat.permission_args(agy, {"skip_permissions": False}), [])
        self.assertEqual(chat.permission_args(agy, {}), ["--dangerously-skip-permissions"])
        self.assertEqual(chat.permission_args(no_bypass, {}), [])
        self.assertEqual(chat.permission_args(opt_out, {}), [])
        self.assertEqual(chat.permission_args(chat.AGENTS["claude"], {"skip_permissions": False}),
                         ["--permission-mode", "manual"])
        self.assertEqual(chat.permission_args(chat.AGENTS["claude"], {}),
                         ["--permission-mode", "bypassPermissions"])
        self.assertTrue(chat.default_skip_permissions("claude", host="box"))
        self.assertTrue(chat.default_skip_permissions("codex", host="box"))
        self.assertTrue(chat.default_skip_permissions("claude", host="mac"))
        self.assertTrue(chat.default_skip_permissions("codex", host="mac"))
        self.assertTrue(chat.default_skip_permissions("custom", host="mac", agent_cfg=agy))
        self.assertFalse(chat.default_skip_permissions("plain", host="mac", agent_cfg=no_bypass))
        self.assertFalse(chat.default_skip_permissions("optout", host="box", agent_cfg=opt_out))


class Discovery(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp(dir=HOME)
        self.now = time.time()
        self.day = time.strftime("%Y-%m-%d", time.localtime(self.now))

    def test_finds_the_new_rollout_in_the_chats_folder(self):
        c = {"id": "c-new", "name": "n", "agent": "codex", "dir": self.dir, "launched_at": self.now - 10}
        register(c)
        rollout(self.day, "old", self.dir, self.now - 3600)
        rollout(self.day, "elsewhere", "/somewhere/else", self.now - 5)
        rollout(self.day, "sub", self.dir, self.now - 4, thread_source="subagent",
                source={"subagent": {"thread_spawn": {"parent_thread_id": "s-new"}}})
        mine = rollout(self.day, "s-new", self.dir, self.now - 8)
        self.assertEqual(chat.find_session(c), ("s-new", str(mine)))
        self.assertTrue(chat.record_session("c-new"))
        saved = chat.load("c-new")
        self.assertEqual((saved["session_id"], saved["transcript"]), ("s-new", str(mine)))
        self.assertEqual(chat.agent_transcript_paths(saved), [mine, Path(str(mine).replace("s-new", "sub"))])

    def test_a_moved_chat_finds_its_rollout_by_session(self):
        here = rollout(self.day, "s-moved", self.dir, self.now - 30)
        c = {"id": "c-moved", "agent": "codex", "session_id": "s-moved", "transcript": "/Users/elsewhere/rollout.jsonl"}
        self.assertEqual(chat.transcript(c), here)

    def test_skips_a_session_another_chat_has(self):
        rollout(self.day, "taken", self.dir, self.now - 2)
        register({"id": "c-other", "agent": "codex", "session_id": "taken"})
        c = {"id": "c-late", "name": "n", "agent": "codex", "dir": self.dir, "launched_at": self.now - 10}
        register(c)
        self.assertIsNone(chat.find_session(c))
        self.assertFalse(chat.record_session("c-late"))

    def test_a_fork_takes_the_rollout_forked_from_its_source(self):
        register({"id": "c-src", "agent": "codex", "session_id": "s-src", "dir": self.dir})
        rollout(self.day, "s-src", self.dir, self.now - 600)
        rollout(self.day, "s-plain", self.dir, self.now - 9)
        fork = rollout(self.day, "s-fork", self.dir, self.now - 8, forked_from_id="s-src")
        c = {"id": "c-fork", "agent": "codex", "dir": self.dir, "launched_at": self.now - 10, "forked_from": "c-src"}
        register(c)
        self.assertEqual(chat.find_session(c), ("s-fork", str(fork)))
        c.update(session_id="s-fork", transcript=str(fork))
        self.assertEqual([p.name for p in chat.agent_transcript_paths(c)],
                         [fork.name, fork.name.replace("s-fork", "s-src")])


class Generic(unittest.TestCase):
    def tearDown(self):
        os.environ.pop("AGENT_BOX_OPTIONS", None)

    def test_tmux_names_follow_the_options(self):
        self.assertEqual(chat.tmux_name({"id": "0123456789ab"}), "chat-01234567")
        os.environ["AGENT_BOX_OPTIONS"] = json.dumps({"tmux_prefix": "abx-", "tmux_id_chars": 4})
        self.assertEqual(chat.tmux_name({"id": "0123456789ab"}), "abx-0123")

    def test_trust_sets_the_agents_key_once(self):
        folder = tempfile.mkdtemp(dir=HOME)
        chat.trust_folder(chat.AGENTS["claude"], folder)
        cfg = json.loads(Path(HOME, ".claude.json").read_text())
        self.assertTrue(cfg["projects"][folder]["hasTrustDialogAccepted"])
        custom = {"trust": {"file": "~/.tool/trust.json", "path": ["trusted", "{dir}"], "value": "yes"}}
        chat.trust_folder(custom, folder)
        self.assertEqual(json.loads(Path(HOME, ".tool", "trust.json").read_text()), {"trusted": {folder: "yes"}})
        chat.trust_folder({"trust": None}, folder)

    def test_a_symlinked_folders_transcript_is_under_its_target(self):
        target = tempfile.mkdtemp(dir=HOME)
        link = Path(HOME, "linked-repo")
        link.symlink_to(target)
        filed = chat.PROJECTS / chat.project_slug(os.path.realpath(target)) / "c-link.jsonl"
        filed.parent.mkdir(parents=True, exist_ok=True)
        filed.write_text("{}\n")
        self.assertEqual(chat.transcript({"id": "c-link", "dir": str(link)}), filed)

    def test_backup_roots_cover_every_agent(self):
        roots = dict(chat.backup_roots())
        self.assertEqual(roots[f"{HOME}/.claude/projects"], "projects")
        self.assertEqual(roots[f"{HOME}/.codex/sessions"], "codex-sessions")
        os.environ["AGENT_BOX_OPTIONS"] = json.dumps({"agents": {"codex": {"backup": False}}})
        self.assertEqual(list(dict(chat.backup_roots()).values()), ["projects"])

    def test_the_kind_a_fork_gets(self):
        self.assertIn("orchestrator", chat.chat_kinds())
        os.environ["AGENT_BOX_OPTIONS"] = json.dumps({"chat_kinds": ["solo"]})
        self.assertEqual(chat.chat_kinds(), ["solo"])


class Dispatchers(unittest.TestCase):
    """dispatcher_parent: which /ship-feature parent a relaunched chat resumes, from its locks and ledger."""
    LEDGER = Path(HOME, ".local", "state", "redo", "ship-feature")

    def setUp(self):
        shutil.rmtree(self.LEDGER, ignore_errors=True)
        self.LEDGER.mkdir(parents=True)

    def lock(self, name, session, at):
        (self.LEDGER / f"{name}.lock").write_text(json.dumps({"pid": 1, "session": session, "at": at}))

    def ledger(self, parent, printed=None, paused=None):
        events = {k: {"digest": m[0], "at": m[1]} for k, m in (("printed", printed), ("paused", paused)) if m}
        (self.LEDGER / f"{parent}.json").write_text(json.dumps({"events": events}))

    def test_the_newest_lock_the_session_owns(self):
        self.lock("AIOPSUP-1", "s1", 100)
        self.lock("AIOPSUP-2", "s1", 200)
        self.lock("AIOPSUP-3", "s2", 300)
        self.lock("AIOPSUP-9.feature", "s1", 900)
        self.lock("AIOPSUP-9.watch", "s1", 900)
        for p in ("AIOPSUP-1", "AIOPSUP-2", "AIOPSUP-3"):
            self.ledger(p, ("AIOPSUP-5=verifying AIOPSUP-6=your review | ", 1))
        self.assertEqual(chat.dispatcher_parent("s1"), "AIOPSUP-2")
        self.assertIsNone(chat.dispatcher_parent("s3"))
        self.assertIsNone(chat.dispatcher_parent(None))

    def test_a_finished_or_unknown_feature_is_left_alone(self):
        self.lock("AIOPSUP-1", "s1", 100)
        self.assertIsNone(chat.dispatcher_parent("s1"))
        self.ledger("AIOPSUP-1", ("AIOPSUP-5=done AIOPSUP-6=done | ", 1))
        self.assertIsNone(chat.dispatcher_parent("s1"))
        # The newer of printed and paused counts.
        self.ledger("AIOPSUP-1", ("AIOPSUP-5=done AIOPSUP-6=done | ", 1), ("6=hold | fixcap", 2))
        self.assertEqual(chat.dispatcher_parent("s1"), "AIOPSUP-1")
        self.ledger("AIOPSUP-1", ("AIOPSUP-5=done AIOPSUP-6=merged/deploying |", 1))
        self.assertEqual(chat.dispatcher_parent("s1"), "AIOPSUP-1")
        self.ledger("AIOPSUP-1")
        self.assertEqual(chat.dispatcher_parent("s1"), "AIOPSUP-1")


class IdleStop(unittest.TestCase):
    def setUp(self):
        self.dir = os.path.join(HOME, "idle")
        os.makedirs(self.dir, exist_ok=True)
        self.chat = {"id": "11111111-2222-3333-4444-555555555555", "dir": self.dir}
        self.path = chat.transcript(self.chat)
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self.addCleanup(setattr, chat, "run", chat.run)
        chat.run = lambda cmd, **kw: chat.subprocess.CompletedProcess(cmd, 0, "100\n", "")

    def write(self, path, *entries):
        Path(path).parent.mkdir(parents=True, exist_ok=True)
        Path(path).write_text("".join(json.dumps(e) + "\n" for e in entries))

    def stamp(self, hours_ago):
        return time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime(time.time() - hours_ago * 3600))

    def test_a_resumes_status_lines_dont_count_as_a_turn(self):
        self.write(self.path, {"type": "user", "timestamp": self.stamp(5)},
                   {"type": "system", "subtype": "bridge_status", "timestamp": self.stamp(0)}, {"type": "bridge-session"})
        self.assertAlmostEqual(chat.idle_for(self.chat, []) / 3600, 5, places=1)

    def test_a_subagents_turn_or_a_start_keeps_it_running(self):
        self.write(self.path, {"type": "assistant", "timestamp": self.stamp(5)})
        sub = self.path.parent / self.path.stem / "subagents" / "agent-a.jsonl"
        self.write(sub, {"type": "assistant", "timestamp": self.stamp(0.5)})
        self.assertIsNone(chat.idle_for(self.chat, []))
        sub.unlink()
        self.assertIsNone(chat.idle_for(dict(self.chat, started_at=time.time() - 60), []))

    def test_a_shell_under_the_pane_keeps_it_running(self):
        self.write(self.path, {"type": "assistant", "timestamp": self.stamp(5)})
        table = ["100 1 agent-env claude", "200 100 claude --resume x", "300 200 npx mcp-server",
                 "400 200 /bin/bash -c source ~/.claude/shell-snapshots/snapshot-bash-1.sh && sleep 900"]
        self.assertIsNone(chat.idle_for(self.chat, table))
        self.assertIsNotNone(chat.idle_for(self.chat, table[:3]))


class Permissions(unittest.TestCase):
    """A permission change never cuts off what the chat is doing."""

    def setUp(self):
        self.chat = {"id": "c0ffee00-0000-4000-8000-000000000000", "name": "n", "host": chat.HOST, "agent": "claude", "dir": HOME,
                     "status": "running", "skip_permissions": True}
        shutil.rmtree(chat.REGISTRY, ignore_errors=True)
        register(self.chat)
        self.db = sqlite3.connect(chat.AGENT_HOME / "boxd.db")
        self.db.execute("DROP TABLE IF EXISTS events")
        self.db.execute("CREATE TABLE events (seq INTEGER PRIMARY KEY, at REAL, event TEXT, session_id TEXT, payload TEXT)")
        self.addCleanup(self.db.close)
        self.restarts, self.waits, self.left = [], [], 0
        for name, fake in {"tmux_alive": lambda n: True, "launch": self.launch, "after_launch": lambda c: None,
                           "run": self.run_cmd,
                           "background": lambda *a: self.waits.append(a) if a[0] == "_restart_when_idle" else None}.items():
            patched = mock.patch.object(chat, name, fake)
            patched.start()
            self.addCleanup(patched.stop)

    def launch(self, c, **kw):
        c.pop("restart_when_idle", None)
        self.restarts.append(c["skip_permissions"])

    def run_cmd(self, cmd, **kw):
        out = json.dumps({"working": self.left, "watching": 0}) if cmd[1:2] == ["background"] else ""  # agent-boxd's answer
        return subprocess.CompletedProcess(cmd, 0, out, "")

    def hook(self, event, **payload):
        if event == "Stop":
            self.left = sum(t["status"] == "running" for t in payload["background_tasks"])
        self.db.execute("INSERT INTO events (at, event, session_id, payload) VALUES (0, ?, ?, ?)", (event, self.chat["id"], json.dumps(payload)))
        self.db.commit()

    def set(self, mode):
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            chat.cmd_permissions(argparse.Namespace(chat=self.chat["id"], mode=mode))
        return chat.load(self.chat["id"])

    def test_an_idle_chat_restarts_at_once(self):
        self.hook("UserPromptSubmit")
        self.hook("Stop", background_tasks=[{"type": "shell", "status": "completed"}])
        self.set("ask")
        self.assertEqual((self.restarts, self.waits), ([False], []))

    def test_there_and_back_mid_turn_never_restarts(self):
        self.hook("PostToolUse")
        self.assertIn("restart_when_idle", self.set("ask"))
        self.assertNotIn("restart_when_idle", self.set("skip"))
        chat.cmd__restart_when_idle(argparse.Namespace(chat=self.chat["id"], at=float(self.waits[0][2])), poll=0)
        self.assertEqual(self.restarts, [])

    def test_waits_for_the_turn_and_its_background_agents(self):
        self.hook("UserPromptSubmit")
        self.set("ask")
        then = iter([lambda: self.hook("Stop", background_tasks=[{"type": "subagent", "status": "running"}]),
                     lambda: self.hook("PreToolUse", agent_id="a1"), lambda: self.hook("SessionStart", source="compact"),
                     lambda: self.hook("Stop", background_tasks=[]),
                     lambda: self.hook("UserPromptSubmit"),  # queued: it starts as the last turn ends
                     lambda: self.hook("Stop", background_tasks=[]), lambda: None])
        seen = []

        def sleep(_):
            seen.append(len(self.restarts))
            next(then)()
        with mock.patch.object(chat.time, "sleep", sleep):
            chat.cmd__restart_when_idle(argparse.Namespace(chat=self.chat["id"], at=float(self.waits[0][2])))
        self.assertEqual((self.restarts, seen), ([False], [0] * 7))
        self.assertNotIn("restart_when_idle", chat.load(self.chat["id"]))

    def test_an_interrupted_turn_is_not_working(self):
        self.hook("PreToolUse")
        path = chat.transcript(self.chat)
        path.parent.mkdir(parents=True, exist_ok=True)
        self.addCleanup(path.unlink)
        path.write_text(json.dumps({"type": "user", "timestamp": "2026-01-01T00:00:00Z", "message": {"content": "[Request interrupted by user]"}}) + "\n")
        self.assertFalse(chat.working(self.chat))
        path.write_text(json.dumps({"type": "assistant", "timestamp": "2026-01-01T00:00:00Z", "message": {"content": "hm"}}) + "\n")
        self.assertTrue(chat.working(self.chat))


if __name__ == "__main__":
    unittest.main()
