"""Every way the a.box a person runs gets built: each must compile in what the box's layers need, or an update takes their
terminal away. Each runs for real in a small checkout, with a cargo that writes down which extensions the build had."""
import json
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

BIN = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(BIN))
import corelib  # noqa: E402
from corelib import sc  # noqa: E402

GIT = {"GIT_AUTHOR_NAME": "T", "GIT_AUTHOR_EMAIL": "t@example.invalid", "GIT_COMMITTER_NAME": "T", "GIT_COMMITTER_EMAIL": "t@example.invalid",
       "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1"}
# Writes down the packages it was to build and the extensions they get, and leaves the programs a build would.
CARGO = """#!/bin/bash
m=$PWD/Cargo.toml t=${CARGO_TARGET_DIR:-$PWD/target} p=
while [ $# -gt 0 ]; do case "$1" in --manifest-path) m=$2; shift ;; --target-dir) t=$2; shift ;; -p) p="$p $2"; shift ;; esac; shift; done
[ -n "$p" ] || exit 0
d=$(dirname "$m")
app=$(sed -n 's/.*&abox_ext_\\([a-z_]*\\)::EXT.*/\\1/p' "$d/exts/src/lib.rs") daemon=$(sed -n 's/.*&abox_ext_\\([a-z_]*\\)_daemon::EXT.*/\\1/p' "$d/exts-daemon/src/lib.rs")
mkdir -p "$t/release"
for x in agent-box agent-boxd; do printf '#!/bin/sh\\nexit 1\\n' > "$t/release/$x"; chmod +x "$t/release/$x"; done
echo "$p | $app | $daemon" >> "@DID@"
"""


class BoxBuilds(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="box-builds-")).resolve()
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.home, self.repo, self.did_file = self.tmp / "home", self.tmp / "repo", self.tmp / "did"
        self.tools, self.settings = self.home / ".cargo/bin", self.home / ".agent-box/state/settings"
        self.tools.mkdir(parents=True)
        self.settings.mkdir(parents=True)
        (self.settings / "settings.jsonc").write_text("{\n}\n")  # a box from before layers
        self.tool("cargo", CARGO.replace("@DID@", str(self.did_file)))
        for name in ("codesign", "iconutil", "security", "open", "xcode-select", "cmake"):
            self.tool(name, f'#!/bin/sh\necho "{name} $*" >> "{self.tmp}/tools"\n')
        self.tool("uname", "#!/bin/sh\necho Darwin\n")
        (self.tmp / "rust/lib/rustlib/wasm32-unknown-unknown").mkdir(parents=True)
        self.tool("rustc", f"#!/bin/sh\necho {self.tmp}/rust\n")
        root = BIN.parent
        for f in ("bin/ext", "bin/install", "bin/abxcfg.py", "rust/app/bundle.sh", "rust/app/entitlements.plist", "packages/abox-classic/package.json"):
            (self.repo / f).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(root / f, self.repo / f)
        for f, text in {"rust/extensions.toml": "[extensions]\n", "rust/Cargo.toml": "[workspace]\n", "rust/Cargo.lock": "", "rust/daemon/src/main.rs": "",
                        "rust/protocol/src/lib.rs": "", "rust/script-sdk/src/lib.rs": "", "rust/ext-daemon/Cargo.toml": "", ".gitignore": "target/\n",
                        "rust/ext/terminal/Cargo.toml": '[package]\nname = "abox-ext-terminal"\n',
                        "rust/ext/terminal/daemon/Cargo.toml": '[package]\nname = "abox-ext-terminal-daemon"\n'}.items():
            (self.repo / f).parent.mkdir(parents=True, exist_ok=True)
            (self.repo / f).write_text(text)
        self.env = {**os.environ, **GIT, "HOME": str(self.home), "PATH": f"{self.tools}:{os.environ['PATH']}"}
        for k in ("ABOX_CARGO_WRAP", "ABOX_CORE_BUILD", "ABOX_LAYERS", "AGENT_BOX_HOME", "AGENT_BOX_SETTINGS_DIR", "CARGO_TARGET_DIR"):
            self.env.pop(k, None)
        self.sh(self.repo / "bin/ext", "sync")
        self.git("init", "-q", "-b", "main")
        self.commit("one")

    def no_pkill(self, script):
        """What ends the running daemon goes by its name, so it would end this machine's own: taken out of what runs here."""
        out = script.replace("pkill ", "true ")
        self.assertNotIn("pkill", out)
        return out

    def tool(self, name, text):
        (self.tools / name).write_text(text)
        (self.tools / name).chmod(0o755)

    def sh(self, *cmd, cwd=None, **env):
        r = subprocess.run([str(c) for c in cmd], cwd=cwd or self.repo, env={**self.env, **env}, capture_output=True, text=True, stdin=subprocess.DEVNULL)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        return r.stdout

    def git(self, *args, cwd=None):
        return self.sh("git", *args, cwd=cwd).strip()

    def commit(self, message):
        self.git("add", "-A")
        self.git("commit", "-q", "-m", message)
        return self.git("rev-parse", "HEAD")

    def assert_built(self, *packages):
        """Each build asked for, in order, had the terminal in both halves, and the checkout is as it was: the app's own update
        stops at one with changes in it."""
        got = [[x.strip() for x in line.split("|")] for line in self.did_file.read_text().splitlines()]
        self.assertEqual(got, [[p, "terminal", "terminal"] for p in packages])
        self.assertEqual(self.git("status", "--porcelain"), "")

    def box(self):
        box = corelib.Box(self.repo, self.settings)
        real = sc.sh

        def sh(cmd, *a, **k):
            return (0, "") if cmd[0] == "pkill" else real(cmd, *a, **k)  # as in no_pkill
        for p in (mock.patch.dict(os.environ, self.env, clear=True), mock.patch.object(sc, "HOME", self.home), mock.patch.object(sc, "sh", side_effect=sh)):
            p.start()
            self.addCleanup(p.stop)
        return box

    def test_the_bundle(self):
        self.sh(self.repo / "rust/app/bundle.sh")
        self.assert_built("agent-box-app agent-boxd")
        self.assertTrue((self.home / "Applications/a.box.app/Contents/MacOS/AgentBox").exists())

    def test_an_app_that_does_not_build_still_leaves_a_daemon_with_terminals(self):
        """a.box's updater from before extensions builds the daemon itself, without them, and then runs this."""
        self.tool("cargo", CARGO.replace("@DID@", str(self.did_file)) + 'case "$p" in *app*) exit 101 ;; esac\n')
        home, old = self.home / ".agent-box", subprocess.Popen(["sleep", "60"])
        self.addCleanup(old.wait)
        self.addCleanup(old.kill)
        with socket.socket(socket.AF_UNIX) as s:
            s.bind(str(home / "boxd.sock"))
            s.listen(1)

            def answer():
                conn, _ = s.accept()
                with conn:
                    conn.makefile().readline()
                    conn.sendall(json.dumps({"id": 1, "result": {"extensions": [], "pid": old.pid}}).encode() + b"\n")
            threading.Thread(target=answer, daemon=True).start()
            r = subprocess.run([str(self.repo / "rust/app/bundle.sh")], env=self.env, capture_output=True, text=True)
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assert_built("agent-box-app agent-boxd", "agent-boxd")
        self.assertEqual(old.wait(5), -signal.SIGTERM)
        self.assertFalse((self.home / "Applications").exists())

    def test_install(self):
        self.sh(self.repo / "bin/install", "--yes")
        self.assert_built("agent-box-app agent-boxd")

    def test_the_apps_own_update(self):
        source = (BIN.parent / "rust/app/src/workspace.rs").read_text()
        script = self.no_pkill(re.search(r'const UPDATE_SCRIPT: &str = r#"(.*?)"#;', source, re.S)[1])
        self.git("clone", "-q", "--bare", str(self.repo), str(self.tmp / "origin.git"))
        self.git("remote", "add", "origin", str(self.tmp / "origin.git"))
        other = self.tmp / "other"
        self.git("clone", "-q", str(self.tmp / "origin.git"), str(other))
        for f in ("rust/daemon/src/main.rs", "rust/app/src/main.rs"):
            (other / f).parent.mkdir(parents=True, exist_ok=True)
            (other / f).write_text("// new\n")
        self.git("add", "-A", cwd=other)
        self.git("commit", "-q", "-m", "two", cwd=other)
        self.git("push", "-q", "origin", "main", cwd=other)
        out = self.sh("bash", "-c", script, AGENT_BOX_SOURCE=str(self.repo))
        self.assertEqual(out.strip(), "updated daemon app")
        self.assert_built("agent-boxd", "agent-box-app agent-boxd")

    def test_the_daemon_at_boot(self):
        """bin/boot's own function, on a machine no settings describe: another one's app is about to use it."""
        shutil.rmtree(self.settings)
        build = re.search(r"^build_daemon\(\) \{\n.*?^\}\n", (BIN / "boot").read_text(), re.S | re.M)[0]
        script = f'AGENT_BOX_DIR={self.repo} AGENT_HOME={self.tmp}; boxd={self.repo}/rust/target/release/agent-boxd; log() {{ echo "$*"; }}\n{build}\nbuild_daemon'
        (self.tmp / "log").mkdir()
        self.sh("bash", "-c", script)
        self.assert_built("agent-boxd")
        again = subprocess.run(["bash", "-c", script], env=self.env)
        self.assertEqual((again.returncode, len(self.did_file.read_text().splitlines())), (1, 1), "nothing is newer")
        later = (self.repo / "rust/target/release/agent-boxd").stat().st_mtime + 5
        os.utime(self.repo / "packages/abox-classic/package.json", (later, later))  # a layer that needs another extension
        self.sh("bash", "-c", script)
        self.assert_built("agent-boxd", "agent-boxd")

    def test_a_core_update_on_a_machine_with_only_the_daemon(self):
        box, old = self.box(), self.git("rev-parse", "HEAD")
        (self.repo / "packages/abox-classic/package.json").write_text('{"extensions": ["terminal"], "n": 2}')
        new = self.commit("two")
        with mock.patch.object(sys, "platform", "linux"):
            self.assertEqual(corelib.rebuild(box, old, new, self.tmp / "log/rebuild", relaunch=False), (True, mock.ANY, ["daemon"]))
        self.assert_built("agent-boxd")

    def test_after_an_adoption_or_a_core_update(self):
        box, old = self.box(), self.git("rev-parse", "HEAD")
        (self.repo / "rust/Cargo.toml").write_text("[workspace]\n# new\n")
        new = self.commit("two")
        run = corelib.CheckRun(box, self.repo, "x")
        self.assertEqual(sc.rebuild(run, old, new, relaunch=False), (True, "", ["daemon", "app"]))
        self.assert_built("agent-boxd", "agent-box-app")
        self.did_file.unlink()
        with mock.patch.object(sc, "real_box", return_value=True):
            self.assertEqual(sc.rebuild(run, old, new, relaunch=True), (True, "", ["daemon", "app"]))
        self.assert_built("agent-boxd", "agent-box-app agent-boxd")

    def checked_out(self, box):
        """A checkout of the box with new engine code, as an order, a core update or a move has it."""
        wt = self.tmp / "wt"
        self.git("worktree", "add", "-q", "--detach", str(wt))
        (wt / "rust/app/src").mkdir(parents=True, exist_ok=True)
        (wt / "rust/app/src/main.rs").write_text("// theirs\n")
        return corelib.CheckRun(box, wt, "x")

    def test_what_an_order_is_checked_on(self):
        box = self.box()
        run = self.checked_out(box)
        seen = []

        def jailed(r, cmd, cwd="/", target=None):
            seen.append((cwd, target))
            return ["env", f"AGENT_BOX_SETTINGS_DIR={self.tmp}/nothing-to-read", *cmd]  # no sandbox lets a build see the settings
        with mock.patch.object(sc, "runs_here", return_value=True), mock.patch.object(sc, "jailed", side_effect=jailed), mock.patch.object(sc, "fetch_crates"):
            self.assertEqual(sc.build(run)[0], True, (run.dir / "build.log").read_text() if (run.dir / "build.log").exists() else "")
        self.assertEqual(seen, [(run.worktree / "rust", sc.target_dir(run))])
        self.assert_built("agent-box-app")
        self.assertEqual(len(list(sc.target_dir(run).glob("boxed*"))), 1, "the one folder a build may write to")

    def test_a_bare_box_gets_none(self):
        (self.settings / "settings.jsonc").write_text('{ "layers": [] }')
        self.sh(self.repo / "rust/app/bundle.sh")
        self.assertEqual(self.did_file.read_text().split("|")[1].strip(), "")


if __name__ == "__main__":
    unittest.main()
