"""bin/agent: no agent until the person connects one, and what it writes in their settings. Every agent here is a stand-in."""
import json, os, shutil, subprocess, sys, tempfile, unittest
from pathlib import Path

BIN = Path(__file__).resolve().parent.parent
NONE = {"error": "no_agent", "message": "Connect an agent"}
MINE = '// mine\n{\n  // calm\n  "theme": { "accent": "#fff" }, // keep\n  "designer": { "tools": ["Read"] } // and this\n}\n'


class Agent(unittest.TestCase):
    def setUp(self):
        self.home = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.home)
        self.settings = self.home / ".agent-box/state/settings"
        self.settings.mkdir(parents=True)
        self.file = self.settings / "settings.jsonc"

    def program(self, path, says, code=0):
        f = self.home / path
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_text(f"#!/bin/sh\necho ran >> '{self.home}/ran'\necho '{says}'\nexit {code}\n")
        f.chmod(0o755)
        return str(f)

    def claude(self, path=".local/bin/claude"):
        return self.program(path, "2.1.0 (Claude Code)")

    def run_agent(self, *a, **env):
        # PATH as the app has it when it is opened from the Dock. This machine's own agents may be in /usr/bin, so an empty
        # folder stands in for it.
        (self.home / "bin0").mkdir(exist_ok=True)
        for tool in ("env", "sh", "python3"):
            if not (self.home / "bin0" / tool).exists():
                (self.home / "bin0" / tool).symlink_to(shutil.which(tool))
        code = f"import runpy, sys; sys.argv = ['agent', *sys.argv[1:]]; m = runpy.run_path({str(BIN / 'agent')!r}); " \
               "m['PLACES'][:] = [p for p in m['PLACES'] if p.startswith('~')]; sys.exit(m['main'](sys.argv[1:]))"
        r = subprocess.run([sys.executable, "-c", code, *a, "--json"], capture_output=True, text=True,
                           env={"HOME": str(self.home), "PATH": str(self.home / "bin0"), **env})
        self.assertNotIn("Traceback", r.stderr)
        return r.returncode, json.loads(r.stdout) if r.stdout else r.stderr

    def ok(self, *a, **env):
        code, out = self.run_agent(*a, **env)
        self.assertEqual(code, 0, out)
        return out

    def connected(self, slot="designer"):
        code, out = self.run_agent("connected", "--slot", slot)
        self.assertIn(code, (0, 3))
        self.assertEqual(code == 3, out == NONE, out)
        return None if code == 3 else out

    def test_an_installed_claude_is_not_a_connected_one(self):
        self.claude()
        for slot in ("designer", "store"):
            self.assertEqual(self.run_agent("connected", "--slot", slot), (3, NONE))
        self.assertFalse((self.home / "ran").exists(), "asking starts nothing")
        self.assertFalse(self.file.exists(), "nor writes anything")

    def test_find_looks_past_path_and_tells_versions_and_sign_ins(self):
        a, b = self.claude(), self.program(".nvm/versions/node/v22.1.0/bin/codex", "codex-cli 0.156.1")
        self.program(".bun/bin/codex", "broken", code=1)
        (self.home / ".claude.json").write_text('{"oauthAccount": {"emailAddress": "someone@example.com"}}')
        out = self.ok("find")
        self.assertEqual([(x["kind"], x["name"], x["command"], x["version"], x["signed_in"]) for x in out],
                         [("claude", "Claude Code", [a], "2.1.0", True), ("codex", "Codex", [b], "0.156.1", None)])
        self.assertNotIn("someone", json.dumps(out))
        self.assertIsNone(out[0]["limits"])
        self.assertIn("sandbox", out[1]["limits"])

    def test_no_login_found_is_never_called_signed_out(self):
        self.claude()
        self.program(".local/bin/codex", "codex-cli 0.156.1")
        says = lambda **env: [x["signed_in"] for x in self.ok("find", **env)]  # noqa: E731
        self.assertEqual(says(), [None, None])
        self.assertEqual(says(ANTHROPIC_API_KEY="k", CODEX_API_KEY="k"), [True, True])
        (self.home / ".claude").mkdir()
        (self.home / ".claude/.credentials.json").write_text('{"mcpOAuth": {}, "claudeAiOauth": {"accessToken": "t"}}')
        (self.home / ".codex").mkdir()
        (self.home / ".codex/auth.json").write_text('{"OPENAI_API_KEY": null, "tokens": {"access_token": "t"}}')
        self.assertEqual(says(), [True, True])

    def test_connect_writes_one_key_and_keeps_the_file(self):
        self.file.write_text(MINE)
        path = self.claude()
        self.assertEqual(self.ok("connect", "claude", "--check")["command"], [path])
        self.assertEqual(self.file.read_text(), MINE)
        self.ok("connect", "claude")
        text = self.file.read_text()
        for line in MINE.splitlines()[:4]:
            self.assertIn(line, text)
        self.assertIn('"designer": { "tools": ["Read"] }, // and this\n', text)
        self.assertEqual(self.connected("designer"), {"kind": "claude", "name": "Claude Code", "command": [path], "slot_override": False})
        self.assertEqual(self.connected("store"), self.connected("designer"))
        self.ok("disconnect")
        self.assertIsNone(self.connected("designer"))
        self.assertIn("// and this", self.file.read_text())

    def test_connect_starts_a_settings_file_through_a_link(self):
        real = self.home / "dotfiles/settings.jsonc"
        real.parent.mkdir()
        real.write_text("")
        self.file.symlink_to(real)
        self.claude()
        self.ok("connect", "claude")
        self.assertTrue(self.file.is_symlink())
        self.assertIn("Claude Code", real.read_text())

    def test_nothing_is_written_when_the_program_does_not_answer(self):
        self.file.write_text(MINE)
        bad = self.program("bin/mute", "what?", code=2)
        for args, error in ((["connect", "codex"], "not_found"), (["connect", "--command", bad], "no_answer"),
                            (["connect", "--command", "no-such-program-here"], "not_found"), (["connect", "--command", "'"], "bad_command"),
                            (["connect", "cursor"], "unknown_kind")):
            code, out = self.run_agent(*args)
            self.assertEqual((code, out["error"]), (1, error))
        self.assertEqual(self.file.read_text(), MINE)

    def test_a_file_it_cannot_read_is_left_alone(self):
        self.claude()
        self.file.write_text('{ "theme": ')
        for args in (["connect", "claude"], ["connected", "--slot", "store"], ["disconnect"], ["keep"]):
            code, out = self.run_agent(*args)
            self.assertEqual((code, out["error"]), (1, "bad_settings"), args)
        self.assertEqual(self.file.read_text(), '{ "theme": ')

    def test_another_command_is_known_by_what_it_answers(self):
        path = self.program("tools/helper", "helper 3")
        out = self.ok("connect", "--command", f"{path} --fast")
        self.assertEqual(out, {"kind": "command", "name": "helper", "command": [path, "--fast"]})
        self.assertEqual(self.ok("connect", "--command", self.claude("tools/claude-next"))["kind"], "claude")

    def test_a_slot_can_have_its_own_agent(self):
        self.claude()
        codex = self.program(".local/bin/codex", "codex-cli 0.156.1")
        self.ok("connect", "claude")
        self.ok("connect", "codex", "--slot", "store")
        self.assertEqual(self.connected("store"), {"kind": "codex", "name": "Codex", "command": [codex], "slot_override": True})
        self.assertEqual(self.connected("designer")["kind"], "claude")
        self.ok("disconnect", "--slot", "store")
        self.assertEqual(self.connected("store")["kind"], "claude")

    def test_an_old_designer_claude_is_the_designers_until_another_is_connected(self):
        self.file.write_text('{\n  "designer": { "claude": "~/tools/claude" }\n}\n')
        self.assertEqual(self.connected("designer"), {"kind": "claude", "name": "Claude Code", "command": [f"{self.home}/tools/claude"], "slot_override": True})
        self.assertIsNone(self.connected("store"))
        self.program(".local/bin/codex", "codex-cli 0.156.1")
        self.ok("connect", "codex")
        self.assertEqual(self.connected("designer")["kind"], "codex")
        self.ok("disconnect")
        self.assertIsNone(self.connected("designer"), "the old setting doesn't bring Claude Code back")

    def test_a_box_that_used_an_agent_keeps_it(self):
        path = self.claude()
        (self.settings / "designer-session").write_text("5b0f")
        self.file.write_text(MINE)
        self.assertEqual(self.ok("keep")["kept"]["command"], [path])
        before = self.file.read_text()
        self.assertIsNone(self.ok("keep")["kept"])
        self.assertEqual(self.file.read_text(), before)
        self.assertFalse((self.home / "ran").exists(), "the first start runs no agent")
        self.ok("disconnect")
        self.assertIsNone(self.ok("keep")["kept"], "nor is one brought back after it was disconnected")

    def test_chats_say_which_agent_was_used(self):
        self.claude()
        codex = self.program(".local/bin/codex", "codex-cli 0.156.1")
        chats = self.settings.parent / "registry/chats"
        chats.mkdir(parents=True)
        for i, agent in enumerate(("codex", "codex", None, "agy", "agy", "agy")):
            (chats / f"{i}.json").write_text(json.dumps({"id": str(i), **({"agent": agent} if agent else {})}))
        self.assertEqual(self.ok("keep")["kept"], {"kind": "codex", "name": "Codex", "command": [codex]})

    def test_a_box_with_no_sign_of_use_or_no_program_is_asked(self):
        path = self.claude()
        self.assertIsNone(self.ok("keep")["kept"])
        os.unlink(path)
        (self.settings / "designer-session").write_text("5b0f")
        self.assertIsNone(self.ok("keep")["kept"])
        self.assertFalse(self.file.exists())

    def test_only_claude_code_as_it_comes_can_answer_on_the_stores_website(self):
        path = {"PATH": os.environ["PATH"]}  # store-checkout starts git and the sandbox
        self.assertIsNone(self.ok("check", "--slot", "store", **path))
        self.claude()
        for args, kind in ((("claude",), "claude"), (("--command", f"{self.claude('own/claude')} --model haiku"), "command"),
                           (("--command", self.program("codex", "codex-cli 0.156.1")), "codex")):
            self.ok("connect", *args, "--slot", "store")
            out = self.ok("check", "--slot", "store", **path)
            self.assertEqual((out["kind"], out["turns"], out["works"]), (kind, False, None))  # this Claude Code is a script, no native build
            self.assertIn("Claude Code", out["why"])


if __name__ == "__main__":
    unittest.main()
