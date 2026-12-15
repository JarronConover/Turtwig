"""memguard's choice of what to stop: leftovers before builds, and never a chat or anything under one."""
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


class TargetTests(unittest.TestCase):
    def pick(self, *rows, listening=lambda pids: True):
        mg = load()
        procs = {pid: mg.Proc(pid, ppid, int(gb * G), age, cmd.split(" ")[0], cmd) for pid, ppid, gb, age, cmd in rows}
        return [t.pids for t in mg.targets(procs, 600, listening)]

    def test_old_leftovers_go_first_then_bazel_then_new_ones(self):
        self.assertEqual(self.pick(
            (10, 1, 4, 9000, "bazel(project) -Xmx8g"),
            (11, 1, 1.8, 900, "node .output/server/index.mjs"),
            (12, 1, 0, 900, "bash serve.sh"), (13, 12, 2.5, 900, "node server.mjs"),
            (14, 1, 3, 60, "node just-started.mjs"),
        ), [[12, 13], [11], [10], [14]])

    def test_chats_services_and_what_runs_under_them_are_never_stopped(self):
        home = str(Path.home())
        self.assertEqual(self.pick(
            (20, 1, 0, 9000, "tmux new-session -d -s agent-box"), (21, 20, 1, 9000, "claude --resume x"),
            (22, 21, 5, 9000, "node vite"),
            (23, 1, 2, 9000, f"{home}/agent-box/rust/target/release/agent-boxd run"),
            (24, 1, 0, 9000, "bash wrapper"), (25, 24, 2, 9000, f"{home}/.local/bin/claude -p"),
        ), [])

    def test_a_job_that_serves_nothing_is_left_alone(self):
        self.assertEqual(self.pick((30, 1, 6, 9000, "cargo build --release"), listening=lambda pids: False), [])


if __name__ == "__main__":
    unittest.main()
