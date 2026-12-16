"""bin/abxcfg.py: host identity, hosts and repos resolution, path aliases, the agent environment.
Run: python3 -m unittest discover -s bin/tests"""

import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

BIN = Path(__file__).resolve().parents[1]
if "abxcfg" not in sys.modules:
    os.environ["HOME"] = tempfile.mkdtemp(prefix="abx-cfg-test-")
sys.path.insert(0, str(BIN))
import abxcfg  # noqa: E402

WT = {"bin": "wt-tool", "create": ["{bin}", "{branch}", "--no-start"], "remove": ["{bin}", "remove", "{path}", ["{force}"]],
      "env": {"WT_BASE": "{worktrees_base}"}}
REPOS = {
    "app": {"primary": "~/dev/app", "worktrees": "~/dev/app-worktrees/{branch_slug}", "hue": 210, "worktree_tool": WT},
    "tools": {"primary": "~/dev/company-tools", "worktrees": "~/dev/company-tools-worktrees/{name}", "names": ["company-tools"]},
}

ENV_KEYS = ("AGENT_BOX_OPTIONS", "AGENT_BOX_HOST", "CODER_AGENT_URL", "CODER", "AGENT_BOX_SSH", "AGENT_BOX_REPO_URL")


class Config(unittest.TestCase):
    def setUp(self):
        self.saved = {k: os.environ.pop(k, None) for k in ENV_KEYS}
        abxcfg.agent_home().mkdir(parents=True, exist_ok=True)
        (abxcfg.agent_home() / "host").unlink(missing_ok=True)

    def tearDown(self):
        for k, v in self.saved.items():
            os.environ.pop(k, None)
            if v is not None:
                os.environ[k] = v
        (abxcfg.agent_home() / "host").unlink(missing_ok=True)

    def opts(self, **o):
        os.environ["AGENT_BOX_OPTIONS"] = json.dumps(o)


class ClaudeSettings(Config):
    """What bin/claude-hooks lays over ~/.claude/settings.json on this machine."""

    def of(self, hid="box"):
        return abxcfg.host(hid)["claude_settings"]

    def test_a_new_machine_changes_nothing(self):
        self.assertEqual(self.of(), {})
        # What `bin/testbox` and a setup by hand write before any app has sent its settings.
        self.opts(hosts={"box": {"supervise": False}})
        self.assertEqual(self.of(), {})

    def test_a_box_an_older_app_set_up_keeps_what_it_had_until_a_newer_one_says(self):
        older = {"label": "box", "detect": {"env": "CODER_AGENT_URL"}, "agent_box_dir": "~/agent-box", "relay_app_actions": True}
        self.opts(hosts={"box": older})
        self.assertEqual(self.of()["permissions"], {"defaultMode": "bypassPermissions"})
        self.assertEqual(self.of("mac"), {})
        self.opts(hosts={"box": {**older, "claude_settings": {}}})
        self.assertEqual(self.of(), {})
        self.opts(hosts={"box": {**older, "claude_settings": {"model": "x"}}})
        self.assertEqual(self.of(), {"model": "x"})

    def test_the_apps_defaults_say_it_and_its_first_start_writes_the_same_old_value(self):
        for layers in ([], ["abox-classic"]):
            self.assertEqual(abxcfg.app_defaults(layers=layers)["daemon"]["hosts"]["box"]["claude_settings"], {})
        rust = (BIN.parent / "rust/app/src/first_start.rs").read_text()
        old = re.search(r"let old = json!\((\{.*\})\);", rust)
        self.assertEqual(json.loads(old.group(1)), abxcfg.OLD_CLAUDE_SETTINGS)


class HostIdentity(Config):
    def test_macos_is_the_mac_and_any_linux_the_box(self):
        for platform, host in (("darwin", "mac"), ("linux", "box")):
            with mock.patch.object(sys, "platform", platform):
                self.assertEqual(abxcfg.host_id(), host)

    def test_env_then_host_file_then_detect_rules(self):
        # The Mac's own rule (os: darwin) would match first on a Mac.
        self.opts(hosts={"lab": {"detect": {"env": "ABX_TEST_LAB"}}, "mac": {"detect": {"env": "ABX_TEST_NEVER"}}})
        os.environ["ABX_TEST_LAB"] = "1"
        try:
            self.assertEqual(abxcfg.host_id(), "lab")
            (abxcfg.agent_home() / "host").write_text("desk\n")
            self.assertEqual(abxcfg.host_id(), "desk")
            os.environ["AGENT_BOX_HOST"] = "box"
            self.assertEqual(abxcfg.host_id(), "box")
        finally:
            del os.environ["ABX_TEST_LAB"]

    def test_the_defaults_are_the_original_two_machines(self):
        self.opts()
        box, mac = abxcfg.host("box"), abxcfg.host("mac")
        self.assertEqual((box["ssh"], box["sc_store"], box["sessions_branch"]), (None, "sc.json", "sessions/box"))
        self.opts(ssh_host="coder.me")
        self.assertEqual(abxcfg.host("box")["ssh"], "coder.me")
        self.opts()
        self.assertEqual((mac["ssh"], mac["sc_store"], mac["sessions_branch"]), (None, "sc-mac.json", "sessions/mac"))
        self.assertEqual((box["sync_transcripts"], mac["sync_transcripts"]), ("all", "registry"))
        self.assertTrue(box["supervise"] and not mac["supervise"])

    def test_box_ssh_takes_the_apps_ssh_host_then_the_env(self):
        os.environ["AGENT_BOX_SSH"] = "from-env"
        self.assertEqual(abxcfg.host("box")["ssh"], "from-env")
        self.opts(ssh_host="from-app")
        self.assertEqual(abxcfg.host("box")["ssh"], "from-app")
        self.opts(ssh_host="from-app", hosts={"box": {"ssh": "explicit"}})
        self.assertEqual(abxcfg.host("box")["ssh"], "explicit")

    def test_a_new_host_gets_its_own_branch_and_store(self):
        self.opts(hosts={"lab": {"ssh": "lab.local"}}, sessions_branch="backups/{host}", ssh_host="coder.me")
        lab = abxcfg.host("lab")
        self.assertEqual((lab["ssh"], lab["sc_store"], lab["sessions_branch"], lab["label"]),
                         ("lab.local", "sc-lab.json", "backups/lab", "lab"))
        os.environ["AGENT_BOX_HOST"] = "mac"
        self.assertEqual(abxcfg.remote_host(), "box")

    def test_a_null_host_entry_removes_it(self):
        self.opts(hosts={"mac": None})
        self.assertNotIn("mac", abxcfg.hosts())


class Repos(Config):
    def test_there_are_no_repos_until_the_person_adds_one(self):
        self.assertEqual((abxcfg.repos(), abxcfg.default_repo()), ({}, None))
        self.opts(repos=REPOS)
        self.assertEqual((list(abxcfg.repos()), abxcfg.default_repo()), (["app", "tools"], "app"))
        self.opts(repos=REPOS, default_repo="tools")
        self.assertEqual(abxcfg.default_repo(), "tools")
        self.assertEqual(abxcfg.primary("tools"), Path.home() / "dev" / "company-tools")

    def test_folders_map_to_repo_keys_and_unknown_ones_keep_their_name(self):
        self.opts(repos=REPOS)
        self.assertEqual(abxcfg.repo_for_folder("company-tools"), "tools")
        self.assertEqual(abxcfg.repo_for_folder("app"), "app")
        self.assertEqual(abxcfg.repo_for_folder("side-project"), "side-project")
        self.assertEqual(abxcfg.hue("app"), 210.0)
        self.assertEqual(abxcfg.hue("side-project"), abxcfg.hue("side-project"))
        self.assertNotEqual(abxcfg.hue("side-project"), abxcfg.hue("other-project"))

    def test_a_worktree_starts_from_what_the_repo_has(self):
        """origin's branch, else the local one, else the current commit: a repo with no remote still gets worktrees."""
        repo = Path(tempfile.mkdtemp(dir=Path.home()))
        git = lambda *a: subprocess.run(["git", "-C", str(repo), *a], capture_output=True, check=True)  # noqa: E731
        git("init", "-q", "-b", "trunk")
        git("-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "x")
        self.assertEqual((abxcfg.start_point(repo, "trunk"), abxcfg.start_point(repo, "main")), ("trunk", "HEAD"))
        git("update-ref", "refs/remotes/origin/trunk", "HEAD")
        self.assertEqual(abxcfg.start_point(repo, "trunk"), "origin/trunk")
        shutil.rmtree(repo)

    def test_repo_of_a_primary_checkout(self):
        folder = Path.home() / "src" / "thing"
        folder.mkdir(parents=True, exist_ok=True)
        self.opts(repos={"thing": {"primary": "~/src/thing"}})
        self.assertEqual(abxcfg.repo_of(folder), "thing")
        self.assertIsNone(abxcfg.repo_of(Path.home()))

    def test_worktree_paths_follow_the_template(self):
        self.opts(repos={**REPOS, "plain": {"primary": "~/src/plain"}})
        dev = Path.home() / "dev"
        self.assertEqual(abxcfg.worktree_path("app", "me/x-1"), dev / "app-worktrees" / "me-x-1")
        self.assertEqual(abxcfg.worktree_path("tools", "me/x", "sc-abc123"), dev / "company-tools-worktrees" / "sc-abc123")
        self.assertEqual(abxcfg.worktree_path("tools", "me/x"), dev / "company-tools-worktrees" / "me-x")
        self.assertEqual(abxcfg.worktrees_base("app"), dev / "app-worktrees")
        self.assertEqual(abxcfg.worktree_path("plain", "feat/y"), Path.home() / "src" / "plain-worktrees" / "feat-y")

    def test_worktree_tool_templates(self):
        self.opts(repos=REPOS)
        os.environ["AGENT_BOX_HOST"] = "mac"
        tool = abxcfg.worktree_tool("app")
        self.assertEqual(abxcfg.tool_argv("app", tool, "create", branch="b", path="/p"), ["wt-tool", "b", "--no-start"])
        self.assertEqual(abxcfg.tool_argv("app", tool, "remove", path="/p", force=""), ["wt-tool", "remove", "/p"])
        self.assertEqual(abxcfg.tool_argv("app", tool, "remove", path="/p", force="--force"), ["wt-tool", "remove", "/p", "--force"])
        self.assertEqual(abxcfg.tool_env("app", tool)["WT_BASE"], str(Path.home() / "dev" / "app-worktrees"))
        self.assertIsNone(abxcfg.worktree_tool("tools"))

    def test_a_hosts_own_repo_options_win_there(self):
        self.opts(repos=REPOS, hosts={"box": {"repos": {"app": {"worktree_tool": None}}}})
        os.environ["AGENT_BOX_HOST"] = "box"
        self.assertIsNone(abxcfg.worktree_tool("app"))
        self.assertEqual(abxcfg.primary("app"), Path.home() / "dev" / "app")
        os.environ["AGENT_BOX_HOST"] = "mac"
        self.assertEqual(abxcfg.worktree_tool("app")["create"], ["{bin}", "{branch}", "--no-start"])

    def test_default_base_reads_origin_head(self):
        repo = Path(tempfile.mkdtemp(dir=Path.home()))
        run = lambda *a: subprocess.run(["git", "-C", str(repo), *a], capture_output=True, check=True)  # noqa: E731
        run("init", "-q", "-b", "trunk")
        run("-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "x")
        self.assertEqual(abxcfg.default_base(repo), "main")
        run("update-ref", "refs/remotes/origin/trunk", "HEAD")
        run("symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/trunk")
        self.assertEqual(abxcfg.default_base(repo), "trunk")
        self.opts(default_base="develop")
        self.assertEqual(abxcfg.default_base(None), "develop")
        shutil.rmtree(repo)


class Paths(Config):
    def test_aliases_map_the_same_checkout_and_then_the_home(self):
        self.opts(path_aliases=[{"mac": "~/dev/app", "box": "~/project"}])
        pairs = abxcfg.alias_pairs("mac", "box", "/Users/me", "/home/coder")
        self.assertEqual(pairs, [("/Users/me/dev/app", "/home/coder/project"), ("/Users/me", "/home/coder")])
        t = lambda p, a="mac", b="box", ha="/Users/me", hb="/home/coder": abxcfg.translate(p, a, b, ha, hb)  # noqa: E731
        self.assertEqual(t("/Users/me/dev/app/apps/x"), "/home/coder/project/apps/x")
        self.assertEqual(t("/Users/me/dev/app-worktrees/b"), "/home/coder/dev/app-worktrees/b")
        self.assertEqual(t("/home/coder/project", "box", "mac", "/home/coder", "/Users/me"), "/Users/me/dev/app")
        self.assertEqual(t("/opt/x"), "/opt/x")

    def test_pair_lists_and_unknown_hosts(self):
        self.opts(path_aliases=[["~/code", "~/work"]])
        self.assertEqual(abxcfg.alias_pairs("mac", "box", "/m", "/b")[0], ("/m/code", "/b/work"))
        self.assertEqual(abxcfg.alias_pairs("mac", "lab", "/m", "/l"), [("/m", "/l")])


class Environment(Config):
    def test_a_hosts_agent_env_is_the_persons_to_set(self):
        self.assertEqual(abxcfg.agent_env(abxcfg.host("box"))["set"], {})
        self.opts(hosts={"box": {"env": {"LOGIN": "1"}, "agent_env": {"path_prepend": ["~/wt/bin"], "set": {"WT_BASE": "~/wt"}}}})
        e = abxcfg.agent_env(abxcfg.host("box"))
        self.assertEqual((e["set"]["WT_BASE"], e["set"]["LOGIN"]), ("~/wt", "1"))
        self.assertEqual(e["path_prepend"], ["~/wt/bin"])
        self.assertIn("SUPER_ENGINEERING_", e["unset_prefixes"])
        self.assertIn("CLAUDECODE", e["unset"])
        self.assertEqual(abxcfg.agent_env(abxcfg.host("mac"))["set"], {})

    def test_agent_env_sh_runs(self):
        os.environ["AGENT_BOX_HOST"] = "box"
        self.opts(hosts={"box": {"agent_env": {"set": {"WT_BASE": "~/wt"}}}})
        script = abxcfg.agent_env_sh() + '\necho "$WT_BASE|${CLAUDECODE:-gone}|${SUPER_ENGINEERING_X:-gone}"'
        env = dict(os.environ, CLAUDECODE="1", SUPER_ENGINEERING_X="1", PATH="/usr/bin:/bin")
        out = subprocess.run(["bash", "-c", script], capture_output=True, text=True, env=env).stdout.strip()
        self.assertEqual(out, f"{Path.home()}/wt|gone|gone")

    def test_no_foreign_tools(self):
        self.opts(foreign_tools=None)
        self.assertIsNone(abxcfg.foreign_tools())
        self.assertNotIn("SUPER_ENGINEERING_", abxcfg.agent_env(abxcfg.host("box"))["unset_prefixes"])

    def test_shell_exports(self):
        os.environ["AGENT_BOX_HOST"] = "box"
        self.opts(git_author={"name": "bot ({host})", "email": "bot@example.com"}, state_branch="st",
                  state_repo_url="https://example.com/s.git")
        out = subprocess.run(["bash", "-c", abxcfg.shell() + '\necho "$AGENT_HOST $SESSIONS_BRANCH $STATE_BRANCH '
                              '$GIT_AUTHOR_NAME $GIT_AUTHOR_EMAIL $AGENT_BOX_REPO_URL $AGENT_SYNC_TRANSCRIPTS"'],
                             capture_output=True, text=True).stdout.strip()
        self.assertEqual(out, "box sessions/box st bot (box) bot@example.com https://example.com/s.git all")


    def test_no_state_repo_means_no_backup_not_the_code_repo(self):
        self.opts()
        self.assertEqual(abxcfg.state_repo_url(), "")
        with tempfile.TemporaryDirectory() as d:
            clone = Path(d) / "sessions"
            subprocess.run(["git", "init", "-q", str(clone)], check=True)
            subprocess.run(["git", "-C", str(clone), "remote", "add", "origin", "git@example.com:code.git"], check=True)
            env_sh = Path(abxcfg.__file__).with_name("env.sh")
            script = f'. {env_sh}; AGENT_BOX_REPO_URL=; ensure_branch_clone {clone} sessions/mac; ' \
                     f'ensure_branch_clone {Path(d) / "state"} state; git -C {clone} remote; git -C {Path(d) / "state"} remote'
            out = subprocess.run(["bash", "-c", script], capture_output=True, text=True, env=dict(os.environ))
            self.assertEqual(out.stdout.strip(), "")
            self.assertTrue((Path(d) / "state" / ".git").is_dir())

    def test_only_a_coder_workspace_boots_its_own_steps(self):
        self.assertNotIn("kill_patterns", abxcfg.boot(abxcfg.host("box")))
        os.environ["CODER_AGENT_URL"] = "https://coder"
        self.assertEqual(abxcfg.boot(abxcfg.host("box"))["kill_patterns"], ["^agentapi server"])
        self.assertEqual(abxcfg.boot(abxcfg.host("mac")), {})

    def test_factory_links_open_the_page_itself_until_a_place_is_set(self):
        page = "https://gitlab.com/a/b/-/merge_requests/1"
        self.assertEqual((abxcfg.link_url(page), abxcfg.user()), (page, "the user"))
        self.opts(factory={"link_url": "https://review.example.com/?u={url}"}, user_name="Ada")
        self.assertEqual(abxcfg.link_url(page), "https://review.example.com/?u=https%3A%2F%2Fgitlab.com%2Fa%2Fb%2F-%2Fmerge_requests%2F1")
        self.assertEqual((abxcfg.user(), abxcfg.factory_dir()), ("Ada", Path.home() / ".local/state/a.box"))

    def test_the_box_services_that_must_come_back_do_and_the_store_runner_may_end(self):
        """The factory sync, the Mac watch and the memory guard run under keepalive. The store runner must not: with none installed it ends at
        once, and keepalive would start it again forever."""
        names = [s["name"] for s in abxcfg.BOX_BOOT["services"]]
        self.assertEqual(len(names), len(set(names)))
        services = {s["name"]: s for s in abxcfg.BOX_BOOT["services"]}
        for name, script in (("agent-box-factory", "factory-ingest"), ("agent-box-mac-watch", "mac-watch")):
            self.assertTrue(services[name].get("restart"), name)
            self.assertIn(f"/bin/{script} --loop", services[name]["cmd"])
        self.assertTrue(services["agent-box-memguard"].get("restart"))
        self.assertNotIn("restart", services["abox-runner"])
        cmd = services["abox-runner"]["cmd"].replace("{agent_box_dir}", str(Path(abxcfg.__file__).resolve().parents[1]))
        with tempfile.TemporaryDirectory() as d:
            r = subprocess.run(["bash", "-c", cmd], capture_output=True, text=True, timeout=60, env=dict(os.environ, HOME=d))
            self.assertEqual((r.returncode, r.stdout), (0, ""), r.stderr)
            self.assertEqual(list(Path(d).iterdir()), [])

    def test_boot_keeps_the_stores_files_out_of_the_state_repo(self):
        """On a fresh box and on one whose state repo is already there, before store.json is ever written."""
        bin_dir = Path(abxcfg.__file__).parent
        step = [l for l in (bin_dir / "boot").read_text().splitlines() if "AGENT_STATE_DIR" in l and l.startswith(("ensure_branch_clone", "python3"))]
        for there in (False, True):
            with self.subTest(there=there), tempfile.TemporaryDirectory() as d:
                state = Path(d) / "state"
                if there:
                    subprocess.run(["git", "init", "-q", str(state)], check=True)
                    (state / ".gitignore").write_text("target/")  # no newline at the end
                script = "\n".join([f". {bin_dir / 'env.sh'}", "AGENT_BOX_REPO_URL=", f"AGENT_STATE_DIR={state}", "log test", *step, *step])
                subprocess.run(["bash", "-c", script], check=True, capture_output=True, env=dict(os.environ))
                for f in ("settings/store.json", "settings/.store.json.12", "store-cache/m.git/HEAD", "store-checkouts/a/b", "store-backups/x"):
                    (state / f).parent.mkdir(parents=True, exist_ok=True)
                    (state / f).write_text("x")
                (state / "settings/settings.jsonc").write_text("{}")
                git = lambda *a: subprocess.run(["git", "-C", str(state), *a], capture_output=True, text=True).stdout  # noqa: E731
                git("add", "-A")
                self.assertEqual(git("ls-files").split(), [*([".gitignore"] if there else []), "settings/settings.jsonc"])
                self.assertEqual((state / ".git/info/exclude").read_text().count("store-cache/"), 1)

    def test_a_store_json_the_state_repo_already_tracks_comes_out_of_it(self):
        """review 4 R8: ignore rules do nothing for a tracked file. Two machines share the repo; neither loses its own."""
        with tempfile.TemporaryDirectory() as d, mock.patch.dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull), mock.patch.object(sys, "stderr", io.StringIO()) as err:
            def git(at, *a):
                r = subprocess.run(["git", "-C", str(Path(d) / at), "-c", "user.name=T", "-c", "user.email=t@example.invalid", *a], capture_output=True, text=True)
                self.assertEqual(r.returncode, 0, r.stderr)
                return r.stdout
            git(".", "init", "-q", "--bare", "up")
            git(".", "init", "-q", "a")
            (Path(d) / "a/settings").mkdir()
            for f in ("store.json", "settings.jsonc"):
                (Path(d) / "a/settings" / f).write_text("old")
            git("a", "add", "-A")
            git("a", "commit", "-q", "-m", "an older branch connected the box")
            git("a", "push", "-q", "../up", "HEAD:state")
            git("up", "symbolic-ref", "HEAD", "refs/heads/state")
            git(".", "clone", "-q", "up", "b")
            for at in "ab":
                state = Path(d) / at
                (state / "settings/store.json").write_text(f"token of {at}")
                (state / "note").write_text(at)
                git(at, "add", "note")
                abxcfg.ignore_store_files(state)
                self.assertEqual(git(at, "ls-tree", "-r", "--name-only", "HEAD").split(), ["settings/settings.jsonc"])
                self.assertEqual(git(at, "status", "--porcelain").split(), ["A", "note"])  # what was staged still is, uncommitted
                n = git(at, "rev-list", "--count", "HEAD")
                abxcfg.ignore_store_files(state)
                self.assertEqual(git(at, "rev-list", "--count", "HEAD"), n)
                git(at, "rm", "-q", "--cached", "note")
                git(at, "pull", "-q", "--rebase", "--autostash", "../up", "state")
                git(at, "push", "-q", "../up", "HEAD:state")
                self.assertEqual((state / "settings/store.json").read_text(), f"token of {at}")
            self.assertIn("connect to the store again", err.getvalue())

    def test_a_tracked_store_json_stays_while_a_merge_or_rebase_is_open(self):
        """review 5 S6: the commit that takes it out would end the merge with only this machine's files."""
        with tempfile.TemporaryDirectory() as d, mock.patch.dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull), mock.patch.object(sys, "stderr", io.StringIO()):
            def git(*a, code=0):
                r = subprocess.run(["git", "-C", d, "-c", "user.name=T", "-c", "user.email=t@example.invalid", *a], capture_output=True, text=True)
                self.assertEqual(r.returncode, code, r.stderr)
                return r.stdout.strip()

            def commit(**files):
                for name, text in files.items():
                    (Path(d) / name).write_text(text)
                git("add", "-A")
                git("commit", "-q", "-m", "x")
            git("init", "-q", "-b", "state")
            (Path(d) / "settings").mkdir()
            (Path(d) / "settings/store.json").write_text("tokens")
            commit(note="base")
            git("checkout", "-q", "-b", "theirs")
            commit(note="theirs", other="from the other machine")
            git("checkout", "-q", "state")
            commit(note="mine")
            for begin, end in ((("merge", "theirs"), ("merge", "--abort")), (("rebase", "theirs"), ("rebase", "--abort"))):
                with self.subTest(begin[0]):
                    git(*begin, code=1)
                    before = git("rev-parse", "HEAD"), git("status", "--porcelain")
                    abxcfg.ignore_store_files(d)
                    self.assertEqual((git("rev-parse", "HEAD"), git("status", "--porcelain")), before)
                    git(*end)
            abxcfg.ignore_store_files(d)
            self.assertNotIn("store.json", git("ls-tree", "-r", "--name-only", "HEAD"))


class Layers(unittest.TestCase):
    """The app's defaults as the app merges them (rust/app/src/settings.rs and layers.rs have the same cases)."""

    def test_jsonc_keeps_strings_and_drops_comments_and_trailing_commas(self):
        text = '{ // a "quoted" comment\n "a": "// not, ]", /* , } */ "b": [1, 2, /* last */ ], "c": "\\"", }'
        self.assertEqual(abxcfg.jsonc(text), {"a": "// not, ]", "b": [1, 2], "c": '"'})

    def test_merge_rules(self):
        base = {"keys": [{"key": "cmd-k", "do": "a"}, {"key": "cmd-q", "do": "q"}], "theme": {"a": 1, "b": 2}, "list": [1, 2],
                "events": {"x": {"do": "one"}}}
        out = abxcfg.merge_settings(base, {
            "$schema": "s", "theme": {"a": None, "c": None}, "list": [3], "events": {"x": [{"id": "mine", "do": "two"}]},
            "keys": [{"before": "cmd-q"}, {"key": "cmd-n"}, {"key": "cmd-t"}, {"key": "cmd-k", "do": "b"}, {"before": None}, {"key": "cmd-z"}]})
        self.assertEqual([k["key"] for k in out["keys"]], ["cmd-k", "cmd-n", "cmd-t", "cmd-q", "cmd-z"])
        self.assertEqual(out["keys"][0]["do"], "b")
        self.assertEqual((out["theme"], out["list"]), ({"b": 2}, [3]))
        self.assertEqual(out["events"]["x"], [{"do": "one"}, {"id": "mine", "do": "two"}])
        self.assertEqual(abxcfg.merge_settings({"a": 1}, {"a": None, "b": None}, layer=True), {"b": None})

    def test_patches(self):
        root = {"views": {"main": {"children": [{"id": "a", "props": {"x": 1}}, {"id": "b"}, {"id": "c", "children": [{"id": "d"}]}]}}}
        problems = abxcfg.patch_settings(root, [
            {"id": "a", "set": {"id": None, "props": {"x": 2}}}, {"id": "d", "move": {"before": "b"}}, {"id": "b", "replace": {"type": "box"}},
            {"insert": {"id": "e"}, "into": "c", "at": 0}, {"id": "nobody", "remove": True}])
        self.assertEqual(root["views"]["main"]["children"], [{"props": {"x": 2}}, {"id": "d"}, {"id": "b", "type": "box"}, {"id": "c", "children": [{"id": "e"}]}])
        self.assertEqual(problems, ["patch[4]: no node with id `nobody`"])

    def test_core_and_classic_merge_as_the_app_merges_them(self):
        """The same hash the app's own test pins (settings.rs, core_and_classic_are_together_what_they_were)."""
        merged = abxcfg.app_defaults(layers=abxcfg.IN_USE)
        text = json.dumps(merged, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
        now = 0xcbf29ce484222325
        for b in text.encode():
            now = (now ^ b) * 0x100000001b3 % 2 ** 64
        pinned = re.search(r"PINNED: u64 = (\w+);", (BIN.parent / "rust/app/src/settings.rs").read_text())
        self.assertEqual(hex(now), pinned.group(1))

    def test_a_box_names_its_layers_and_one_from_before_layers_has_what_it_could_do(self):
        with tempfile.TemporaryDirectory() as d:
            self.assertEqual(abxcfg.box_layers(d), [])
            (Path(d) / "settings.jsonc").write_text('{ "theme": {} }')
            self.assertEqual(abxcfg.box_layers(d), ["abox-classic", "store-tools"])
            (Path(d) / "box.json").write_text('{"version": 1, "existing": false}')
            self.assertEqual(abxcfg.box_layers(d), [])
            (Path(d) / "box.json").write_text('{"version": 1, "existing": true}')
            self.assertEqual(abxcfg.box_layers(d), ["abox-classic", "store-tools"])
            (Path(d) / "settings.jsonc").write_text('{ "layers": [] }')
            self.assertEqual(abxcfg.box_layers(d), [])
            (Path(d) / "settings.jsonc").write_text('{ "layers": ["abox-classic"] }')
            self.assertEqual(abxcfg.box_layers(d), ["abox-classic"])
            (Path(d) / "settings.jsonc").write_text('{ "layers": ["one", 2, "two"] }')
            self.assertEqual(abxcfg.box_layers(d), ["one", "two"])
        bare = abxcfg.app_defaults(layers=["not-here", "../packages/abox-classic"])
        self.assertNotIn("sidebar", bare)
        for f, has in ("rust/app/src/layers.rs", 'IN_USE: &[&str] = &[CLASSIC, "store-tools"]'), ("bin/ext", 'IN_USE = [CLASSIC, "store-tools"]'):
            self.assertIn(has, (BIN.parent / f).read_text(), "the app, bin/ext and bin/abxcfg.py agree on abxcfg.IN_USE")
        self.assertIn("designer", bare)


if __name__ == "__main__":
    unittest.main()
