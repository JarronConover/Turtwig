"""What memguard may stop, and in which order: least valuable first, and never a chat or a service of ours."""
import importlib.machinery
import importlib.util
import unittest
from pathlib import Path

BIN = Path(__file__).resolve().parent.parent
G = 2**30


def load():
    loader = importlib.machinery.SourceFileLoader("memguard_under_test", str(BIN / "memguard"))
    mod = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
    loader.exec_module(mod)
    return mod


class GuardTests(unittest.TestCase):
    def setUp(self):
        self.mg = load()

    def procs(self, *rows):
        """(pid, ppid, GB, age, command[, process group and session leader])"""
        return {r[0]: self.mg.Proc(r[0], r[1], int(r[2] * G), r[3], r[4].split(" ")[0], r[4], *(r[5:] * 2 or (r[0], r[0])))
                for r in rows}

    def pick(self, *rows, left=(), main=(), **kw):
        found = self.mg.targets(self.procs(*rows), left, lambda pids: True, env=lambda pid: {},
                                where=lambda pid: "/work/app-worktrees/x" if pid in main else "/tmp",
                                main=("/work/app/", "/work/app-worktrees/"), **kw)
        return [(t.step, t.pids) for t in found]

    def test_the_least_valuable_goes_first(self):
        mg = self.mg
        self.assertEqual(self.pick(
            (2, 1, 0, 9000, "tmux new-session"), (3, 2, 1, 9000, "claude --resume x"),
            (10, 1, 4, 9000, "bazel(project) -Xmx8g"), (11, 1, 2, 9000, "bazel(other) -Xmx8g"),
            (12, 1, 0, 900, "bash serve.sh"), (13, 12, 2.5, 900, "node server.mjs"),
            (14, 1, 3.2, 900, "node .output/server/index.mjs"),
            (20, 3, 0, 500, "bash -c cargo build"), (21, 20, 0.1, 500, "cargo build"), (22, 21, 4, 400, "rustc a"),
            (23, 3, 0.1, 50, "cargo test"), (24, 23, 1, 40, "rustc b"),
            (30, 3, 3.7, 300, "/usr/lib/git-core/git pack-objects --stdout"),
            (40, 3, 2, 300, "node .output/server/index.mjs"),
            (50, 1, 6, 9000, "bash replay.sh"),
            before={10: -500, 11: 0}, left=(14,), main=(50,),
        ), [(mg.LEFTOVER, [14]), (mg.IDLE_BAZEL, [11]), (mg.BUILD, [23, 24]),
            (mg.BUILD, [21, 22]), (mg.PUSH, [30]), (mg.TEST, [12, 13]), (mg.TEST, [40]), (mg.BAZEL, [10]), (mg.MAIN, [50])])

    def test_chats_services_and_workers_are_never_stopped(self):
        home = str(Path.home())
        self.assertEqual(self.pick(
            (20, 1, 0, 9000, "tmux new-session -d -s agent-box"), (21, 20, 5, 9000, "claude --resume x run vitest"),
            (23, 1, 2, 9000, f"{home}/agent-box/rust/target/release/agent-boxd run"),
            (24, 1, 0, 9000, "bash wrapper"), (25, 24, 2, 9000, f"{home}/.local/bin/claude -p fix vite"),
            (26, 1, 1, 9000, f"python3 {home}/agent-box/bin/factory-worker _run x"), (27, 26, 2, 9000, "agy -p jest"),
        ), [])

    def forgotten(self, *rows, live=("chat",), env=None, unread=True):
        return list(self.mg.forgotten(self.procs(*rows), {s: "" for s in live}, env=lambda pid: env or {},
                                      unread=lambda pids: unread))

    def test_a_server_that_outlived_its_test_is_forgotten(self):
        left = (50, 1, 0.1, 30, "node .output/server/index.mjs", 49)
        self.assertEqual(self.forgotten(left), [50])
        self.assertEqual(self.forgotten(left, unread=False), [])  # started on purpose, with a log someone can read
        self.assertEqual(self.forgotten((49, 2, 0, 30, "timeout 110 node run.mjs"), left), [])  # its test still runs

    def test_a_server_whose_chat_is_gone_is_forgotten(self):
        server = (50, 1, 0.1, 30, "node .output/server/index.mjs")
        self.assertEqual(self.forgotten(server, env={"CLAUDE_CODE_SESSION_ID": "ended"}), [50])
        self.assertEqual(self.forgotten(server, env={"CLAUDE_CODE_SESSION_ID": "chat"}), [])
        self.assertEqual(self.forgotten(server, env={"CLAUDE_CODE_SESSION_ID": "ended"}, live=()), [])
        self.assertEqual(self.forgotten(server, env={"CLAUDE_CODE_SESSION_ID": "ended", "MEMGUARD_KEEP": "1"}), [])
        self.assertEqual(self.forgotten((51, 1, 1, 30, "/x/bin/postgres -D d"), env={"CLAUDE_CODE_SESSION_ID": "ended"}), [])


if __name__ == "__main__":
    unittest.main()
