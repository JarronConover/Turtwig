#!/usr/bin/env python3
"""The real app in a test box: a sent message is gone from its box, also when the app dies right after. Needs a build:
AGENT_BOX_TEST_BIN=<agent-box> python3 -m unittest bin.tests.test_app_send"""
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

BIN = Path(__file__).resolve().parent.parent
# Speaks Claude Code's stream-json and never answers: what is sent stays the newest thing in the conversation.
AGENT = """#!/bin/sh
[ "$1" = --version ] && echo '2.1.0 (Claude Code)' && exit
cat >> "$HOME/got"
"""


@unittest.skipUnless(os.environ.get("AGENT_BOX_TEST_BIN") and shutil.which("Xvfb"), "needs AGENT_BOX_TEST_BIN and Xvfb")
class SendTest(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory(prefix="as-", dir="/tmp")
        self.addCleanup(t.cleanup)
        self.env = {**os.environ, "ABOX_TEST_ROOT": t.name}
        made = Path(t.name) / "made"
        made.mkdir()
        agent = Path(t.name) / "claude"
        agent.write_text(AGENT)
        agent.chmod(0o755)
        (made / "settings.jsonc").write_text(json.dumps({"agent": {"kind": "claude", "name": "Stand-in", "command": [str(agent)]}, "state": {"designer_open": True}}))
        (made / "box.json").write_text('{"version": 1, "existing": false}')
        self.box = Path(t.name).resolve() / "a"
        self.addCleanup(self.run_box, "stop", "a", "--delete")
        self.run_box("start", "a", "--no-daemon", "--settings", str(made), check=True)

    def run_box(self, *a, check=False):
        r = subprocess.run([sys.executable, str(BIN / "testbox"), *a], env=self.env, capture_output=True, text=True, timeout=180)
        if check:
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        return r.stdout

    def do(self, action):
        # On a busy machine `abx do` can give up before the app takes the action, which it still does: wait for what it changes.
        self.run_box("abx", "a", "do", json.dumps(action))

    def until(self, done, what):
        end = time.time() + 60
        while not done():
            self.assertLess(time.time(), end, what)
            time.sleep(0.02)

    def test_an_app_that_dies_after_sending_does_not_bring_the_message_back(self):
        drafts, got = self.box / "settings/drafts.json", self.box / "home/got"
        self.do({"do": "composer.set", "chat": "designer", "text": "Make it calm"})
        self.until(lambda: drafts.exists() and "Make it calm" in drafts.read_text(), "the draft was never saved")
        self.do({"do": "composer.send", "chat": "designer"})
        self.until(lambda: got.exists() and "Make it calm" in got.read_text(), "the agent never got it")
        time.sleep(0.1)  # less than the second after which drafts are saved anyway
        os.killpg(int((self.box / "app.pid").read_text().split()[0]), signal.SIGKILL)
        self.assertNotIn("Make it calm", drafts.read_text())


if __name__ == "__main__":
    unittest.main()
