"""disk-guard removes idle build folders only: never one in use, tracked, not ignored, or of a main checkout."""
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


def load():
    loader = importlib.machinery.SourceFileLoader("disk_guard_under_test", str(BIN / "disk-guard"))
    mod = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
    loader.exec_module(mod)
    return mod


class DiskGuardTests(unittest.TestCase):
    def setUp(self):
        self.dg = load()
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(os.path.realpath(tmp.name))
        self.main = self.dir / "main"
        self.git("init", "-q", str(self.main))
        (self.main / ".gitignore").write_text("/rust/target*\n")
        self.git("-C", str(self.main), "add", "-A")
        self.git("-C", str(self.main), "commit", "-qm", "x")
        patches = [mock.patch.object(self.dg, "BAZEL", self.dir / "bazel"), mock.patch.object(self.dg, "log"),
                   mock.patch.object(self.dg.abxcfg, "repos", return_value={"r": {}}),
                   mock.patch.object(self.dg.abxcfg, "primary", return_value=self.main)]
        for p in patches:
            p.start()
            self.addCleanup(p.stop)

    def git(self, *args):
        subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.com", *args], check=True, capture_output=True)

    def worktree(self, name):
        self.git("-C", str(self.main), "worktree", "add", "-q", "-b", name, str(self.dir / name))
        return self.dir / name

    def build(self, checkout, folder="rust/target", idle_hours=9):
        d = checkout / folder
        (d / "debug").mkdir(parents=True)
        for f in (d / "CACHEDIR.TAG", d / "debug" / "app"):
            f.write_text("x")
        for f in (d / "CACHEDIR.TAG", d / "debug" / "app", d / "debug", d):
            os.utime(f, (self.dg.time.time() - idle_hours * 3600,) * 2)
        return d

    def clear(self, *free):
        left = list(free)
        mine = str(self.dir)
        real = self.dg.worktrees
        with mock.patch.object(self.dg, "worktrees", lambda: [w for w in real() if str(w).startswith(mine)]):
            return self.dg.clear(40, 50, 3 * 3600, free=lambda: left.pop(0) if len(left) > 1 else left[0])

    def test_only_idle_build_output_of_a_worktree_goes(self):
        idle = self.build(self.worktree("idle"))
        kept = [self.build(self.main), self.build(self.worktree("fresh"), idle_hours=1),
                self.build(self.worktree("unignored"), folder="target")]
        tracked = self.build(self.worktree("tracked"))
        self.git("-C", str(self.dir / "tracked"), "add", "-f", "rust/target/debug/app")
        busy = self.build(self.worktree("busy"))
        p = subprocess.Popen([sys.executable, "-c", "input()"], cwd=busy / "debug", stdin=subprocess.PIPE)
        self.addCleanup(lambda: p.communicate(b"\n"))
        self.assertEqual(self.clear(10), [idle])
        self.assertTrue(all(d.is_dir() for d in (*kept, tracked, busy, self.dir / "idle")))

    def test_it_stops_once_enough_is_free(self):
        old, newer = self.build(self.worktree("old"), idle_hours=20), self.build(self.worktree("newer"), idle_hours=9)
        self.assertEqual(self.clear(45), [])
        self.assertEqual(self.clear(10, 10, 10, 60), [old])
        self.assertTrue(newer.is_dir())

    def test_bazel_output_goes_only_with_its_worktree(self):
        for name, worktree in (("gone", self.dir / "deleted"), ("live", self.main)):
            base = self.dir / "bazel" / name
            (base / "out").mkdir(parents=True)
            (base / "DO_NOT_BUILD_HERE").write_text(str(worktree))
            for f in (base / "DO_NOT_BUILD_HERE", base / "out", base):
                os.utime(f, (self.dg.time.time() - 9 * 3600,) * 2)
            os.chmod(base / "out", 0o555)
        self.assertEqual(self.clear(10), [self.dir / "bazel" / "gone"])


if __name__ == "__main__":
    unittest.main()
