#!/usr/bin/env python3
"""bin/testbox never reaches the person's real box, and stops only what it started."""
import importlib.machinery
import importlib.util
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

BIN = Path(__file__).resolve().parent.parent
loader = importlib.machinery.SourceFileLoader("testbox", str(BIN / "testbox"))
testbox = importlib.util.module_from_spec(importlib.util.spec_from_loader("testbox", loader))
loader.exec_module(testbox)


@unittest.skipUnless(sys.platform.startswith("linux"), "testbox is for Linux")
class TestBox(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory(prefix="tb-", dir="/tmp")
        self.addCleanup(t.cleanup)
        self.root = Path(t.name)
        env = mock.patch.dict(os.environ, {"ABOX_TEST_ROOT": t.name, "SOME_TOKEN": "secret"})
        env.start()
        self.addCleanup(env.stop)

    def test_its_world_is_its_own(self):
        env = testbox.Box("a").env()
        for k in ("HOME", "AGENT_BOX_HOME", "AGENT_BOX_SETTINGS_DIR", "TMUX_TMPDIR"):
            self.assertTrue(env[k].startswith(f"{self.root.resolve()}/a/"), k)
        self.assertNotIn("SOME_TOKEN", env)

    def test_refuses_the_real_box(self):
        real = testbox.REAL_HOME
        for root in (real / ".agent-box", real / ".agent-box/x", real.parent):
            with mock.patch.dict(os.environ, {"ABOX_TEST_ROOT": str(root)}), self.assertRaises(SystemExit):
                testbox.Box(real.name if root == real.parent else "a")
        app = self.root / "app"
        app.write_text("")
        app.chmod(0o755)
        with mock.patch.object(testbox.shutil, "which", return_value="/bin/true"), \
                mock.patch.object(testbox.shutil, "copytree", side_effect=AssertionError("copied")), \
                self.assertRaisesRegex(SystemExit, "your own settings folder"):
            testbox.start(["a", "--no-daemon", "--bin", str(app), "--settings", str(real / ".agent-box/state/settings")])

    def test_leaves_a_folder_it_did_not_make_alone(self):
        (self.root / "mine").mkdir()
        (self.root / "mine/work.txt").write_text("keep")
        for call in (lambda: testbox.stop(["mine", "--delete"]), lambda: testbox.start(["mine"])):
            with self.assertRaisesRegex(SystemExit, "didn't make"):
                call()
        self.assertEqual((self.root / "mine/work.txt").read_text(), "keep")

    def test_stops_only_what_it_started(self):
        b = testbox.Box("a")
        b.dir.mkdir()
        b.mark.touch()
        stranger = subprocess.Popen(["sleep", "30"], start_new_session=True)
        self.addCleanup(stranger.wait)
        self.addCleanup(stranger.kill)
        # A pid file from a process that ended, whose number a stranger has now.
        (b.dir / "app.pid").write_text(f"{stranger.pid} 1")
        b.kill("app")
        self.assertIsNone(stranger.poll())
        mine = b.spawn("app", ["sleep", "30"])
        self.assertEqual(b.pid("app"), mine.pid)
        b.kill("app")
        self.assertIsNotNone(mine.wait(5))

    def test_stopping_a_box_that_is_not_there_runs_nothing(self):
        # It ran a plain `tmux kill-server` once. With the box's folder gone that ended every chat on the machine.
        with mock.patch.object(testbox.subprocess, "run", side_effect=AssertionError("ran something")), \
                mock.patch.object(testbox.subprocess, "Popen", side_effect=AssertionError("ran something")), \
                mock.patch.object(testbox.os, "kill", side_effect=AssertionError("killed something")):
            testbox.stop(["gone"])
            testbox.stop(["gone", "--delete"])

    def test_never_names_kill_server_in_a_command(self):
        for line in (BIN / "testbox").read_text().splitlines():
            self.assertFalse("kill-server" in line and not line.strip().startswith("#"), line)

    def test_stop_ends_what_its_app_left_behind(self):
        b = testbox.Box("a")
        b.dir.mkdir()
        b.mark.touch()
        left = subprocess.Popen(["sleep", "60"], env=b.env(), start_new_session=True)
        other = subprocess.Popen(["sleep", "60"], env={**b.env(), "AGENT_BOX_HOME": str(b.box) + "2"}, start_new_session=True)
        for p in (left, other):
            self.addCleanup(p.wait)
            self.addCleanup(p.kill)
        testbox.stop(["a", "--delete"])
        self.assertIsNotNone(left.wait(5))
        self.assertIsNone(other.poll())
        self.assertFalse(b.dir.exists())

    def test_keeps_the_folder_while_something_runs_in_it(self):
        b = testbox.Box("a")
        b.dir.mkdir()
        b.mark.touch()
        with mock.patch.object(testbox.Box, "end", return_value=False), self.assertRaisesRegex(SystemExit, "its folder stays"):
            testbox.stop(["a", "--delete"])
        self.assertTrue(b.dir.exists())

    def test_tmux_in_a_box_needs_the_boxs_own_folder(self):
        testbox.private_tmux()
        env = testbox.Box("a").env()
        self.assertEqual(testbox.shutil.which("tmux", path=env["PATH"]), str(testbox.root() / ".bin/tmux"))
        for tmp in (env["TMUX_TMPDIR"], ""):
            p = subprocess.run(["tmux", "ls"], env={**env, "TMUX_TMPDIR": tmp}, capture_output=True, text=True)
            self.assertEqual(p.returncode, 1)
            self.assertIn("won't run", p.stderr)

    def test_names_stay_inside_the_root(self):
        for name in ("..", "a/b", "", "A", "x" * 13):
            with self.assertRaises(SystemExit):
                testbox.Box(name)


if __name__ == "__main__":
    unittest.main()
