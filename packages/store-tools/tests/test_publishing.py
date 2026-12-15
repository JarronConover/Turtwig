"""What the layer store-tools adds to bin/store-checkout: publishing, checks of listings, and a remote runner. The boxes and
stores are those of bin/tests/test_store_checkout.py, with the layer on."""
import contextlib
import copy
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(ROOT / "bin/tests"), str(ROOT / "packages/store-tools")]
import test_store_checkout as base  # noqa: E402
import test_store_core as core_base  # noqa: E402
import store_layers  # noqa: E402

sc, git, FakeStore, BIN_DIR, MEDIA_ID, SCRIPT = base.sc, base.git, base.FakeStore, base.BIN_DIR, base.MEDIA_ID, base.SCRIPT
with mock.patch.object(store_layers.abxcfg, "box_layers", return_value=["store-tools"]):
    store_layers.tools(ROOT)


def own(cls):
    """Runs only the tests written here, not the ones of the class whose box they use."""
    for name in [n for n in dir(cls) if n.startswith("test") and n not in vars(cls)]:
        setattr(cls, name, None)
    return cls


class Layered:
    """A box that has the layer."""

    def setUp(self):
        super().setUp()
        p = mock.patch.object(store_layers.abxcfg, "box_layers", return_value=["store-tools"])
        p.start()
        self.addCleanup(p.stop)


@own
class NextWorkTests(Layered, base.NextWorkTests):
    def test_install_check_claim_starts_install_check(self):
        self.claim_answers()
        self.store.answers["claim"] = {"order": None, "kind": "install_check",
                                       "check": {"id": MEDIA_ID, "listing": {"itemType": "feature", "slug": "sticky-prompt"}, "revision": "abc1234"},
                                       "packages": [{"itemType": "feature", "slug": "sticky-prompt", "install": {"pieces": []}}]}
        with mock.patch.object(sc, "spawn_detached", return_value=9) as spawn:
            r = sc.next_work(self.box, sc.Store(self.box), facts=False)
        self.assertEqual(r["started"], "install-check")
        argv = spawn.call_args[0][0]
        self.assertIn("--claim-file", argv)
        self.assertEqual(argv[argv.index("--check-id") + 1], MEDIA_ID)


@own
class PublishCoversTests(Layered, base.PublishCoversTests):
    def test_the_draft_keeps_covers_only_when_all_of_it_names_pieces(self):
        good = ["script:sticky_prompt.rs", "setting:theme", "commit:1927daf"]
        cases = {"good": good, "typo": ["script:sticky_prompt.rs", "patch:typo"], "short": ["commit:192"], "none": None, "odd": "script:x.rs",
                 "deeper": ["setting:theme.card.deep"], "many": [f"setting:{i}" for i in range(51)]}
        draft = sc.clean_draft({"title": "T", "summary": "S", "behaviorChecks": [{"id": k, "expect": "x", "covers": v} for k, v in cases.items()]},
                               self.PIECES, [], mock.Mock(title=None))
        self.assertEqual({c["id"]: c.get("covers") for c in draft["behaviorChecks"]}, {**dict.fromkeys(cases), "good": good})

    def test_a_piece_the_core_check_renamed_takes_its_covers_away(self):
        check = {"id": "pins", "expect": "x", "covers": ["script:sticky_prompt.rs"]}
        self.assertEqual(sc.known_covers(check, self.PIECES), check)
        self.assertNotIn("covers", sc.known_covers(check, [{**self.PIECES[0], "name": "pinned.rs"}]))


@own
class RemoteRunnerTests(Layered, base.RemoteRunnerTests):
    def test_loop_once_polls_as_a_runner(self):
        self.store.answers["claim"] = {"order": None}
        args = mock.Mock(once=True)
        self.assertEqual(sc.cmd_runner_loop(self.box, sc.Store(self.box), args), 0)
        self.assertEqual(self.store.ops(), ["runner/hello", "runner/claim"])
        self.assertEqual(json.loads((self.box.runs / "loop.json").read_text())["nextIn"], 15)


@own
class RunnerInstallTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="sc-install-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.src = self.tmp / "agent-box"
        git(self.tmp, "init", "-q", "-b", "main", str(self.src))
        commit = ("-c", "user.email=t@example.invalid", "-c", "user.name=T", "commit", "-q", "--allow-empty", "-m")
        git(self.src, *commit, "one")
        git(self.src, "remote", "add", "origin", sc.CORE_REPO_URL)
        git(self.src, "update-ref", "refs/remotes/origin/main", "HEAD")
        self.published = git(self.src, "rev-parse", "HEAD")
        git(self.src, *commit, "two, on main but not pushed")
        self.unpushed = [git(self.src, "rev-parse", "HEAD")]
        git(self.src, "checkout", "-q", "-b", "me/secret-plan")
        git(self.src, *commit, "three")
        self.unpushed.append(git(self.src, "rev-parse", "HEAD"))
        self.store = FakeStore()
        self.addCleanup(self.store.close)
        self.store.answers["hello"] = {"runner": {"id": "r2", "name": "Coder: my-box", "type": "coder"}, "pollSeconds": 15}
        home = self.tmp / "runner"
        for name, value in (("RUNNER_HOME", home), ("RUNNER_BIN", home / "bin"), ("DEFAULT_SETTINGS", self.tmp / "none")):
            p = mock.patch.object(sc, name, value)
            p.start()
            self.addCleanup(p.stop)
        env = mock.patch.dict(os.environ, {"ABOX_RUNNER_CAPS": "cargo_check,wasm_scripts"})
        env.start()
        self.addCleanup(env.stop)
        self.sandbox = mock.patch.object(sc, "sandbox_ready", return_value=(True, ""))
        self.sandbox.start()
        self.addCleanup(mock.patch.stopall)
        self.home = home

    def install(self, token="abr_" + "x" * 30, **kw):
        args = mock.Mock(store=self.store.url, token=token, type="coder", source=str(self.src), no_start=True, **{"agent": None, **kw})
        with mock.patch("sys.stdout"):
            return sc.cmd_runner_install(args)

    def test_one_command_writes_the_runner_and_says_hello(self):
        self.assertEqual(self.install(), 0)
        store_json = self.home / "settings/store.json"
        self.assertEqual(json.loads(store_json.read_text()), {"url": self.store.url, "runnerToken": "abr_" + "x" * 30})
        self.assertEqual(store_json.stat().st_mode & 0o777, 0o600)
        cfg = json.loads((self.home / "runner.json").read_text())
        self.assertEqual(cfg["runner"]["name"], "Coder: my-box")
        self.assertNotIn("abr_", json.dumps(cfg))
        self.assertEqual(git(self.home / "agent-box", "config", "remote.origin.url"), sc.CORE_REPO_URL)
        hellos = [c for c in self.store.calls if c["path"] == "/api/runner/hello"]
        self.assertEqual(hellos[-1]["body"]["capabilities"], ["cargo_check", "include_paths", "wasm_scripts"])
        self.assertTrue(all(c["path"].startswith("/api/runner/") for c in self.store.calls))

    def test_the_runners_agent_box_has_only_the_published_main(self):
        for old in (False, True):  # the second time over a clone from before this rule
            with self.subTest(old=old):
                if old:
                    shutil.rmtree(self.home / "agent-box")
                    git(self.tmp, "clone", "-q", "--local", str(self.src), str(self.home / "agent-box"))
                self.assertEqual(self.install(), 0)
                repo = self.home / "agent-box"
                self.assertEqual(git(repo, "rev-parse", "main"), self.published)
                self.assertEqual(set(git(repo, "for-each-ref", "--format=%(refname)").split()), {"refs/heads/main", sc.PUBLISHED_MAIN})
                for sha in self.unpushed:
                    self.assertNotEqual(subprocess.run(["git", "-C", str(repo), "cat-file", "-e", sha], capture_output=True).returncode, 0)

    def test_a_login_in_the_owners_origin_url_stays_out_of_the_runners_agent_box(self):
        git(self.src, "remote", "set-url", "origin", "https://oauth2:s3cret@gitlab.example.invalid/a/core.git")
        self.assertEqual(self.install(), 0)
        self.assertEqual(git(self.home / "agent-box", "config", "remote.origin.url"), "https://gitlab.example.invalid/a/core.git")
        self.assertNotIn("s3cret", (self.home / "agent-box/.git/config").read_text())

    def test_boot_starts_the_service_only_after_the_owner_did(self):
        def boot():
            with mock.patch.object(sc.os, "execvp") as ran, mock.patch("sys.stdout"), mock.patch.object(sc, "start_service", return_value="x"), \
                    mock.patch.object(sc, "stop_service", return_value=[]):
                for action in (*asked, "supervise"):
                    self.assertEqual(sc.cmd_runner_service(mock.Mock(action=action)), 0)
            return ran.called
        asked = ()
        self.assertFalse(boot())  # nothing installed
        self.install()  # with --no-start
        self.assertFalse(boot())
        cfg = json.loads((self.home / "runner.json").read_text())
        sc.write_json(self.home / "runner.json", {k: v for k, v in cfg.items() if k != "service"})
        self.assertFalse(boot())  # left by a version that didn't record it
        for asked, starts in ((("start",), True), ((), True), (("stop",), False), ((), False)):
            self.assertEqual(boot(), starts, asked)

    def test_a_token_the_store_refuses_writes_nothing(self):
        self.store.answers["hello"] = (401, {"error": "RUNNER_TOKEN_REQUIRED"})
        with self.assertRaises(SystemExit), mock.patch("sys.stderr"):
            self.install()
        self.assertFalse((self.home / "settings/store.json").exists())

    def test_the_token_comes_on_stdin_and_is_never_suggested_inline(self):
        tok = "abr_" + "y" * 30
        with mock.patch.object(sc.sys, "stdin", mock.Mock(readline=lambda: tok + "\n")), mock.patch("sys.stderr") as err:
            self.assertEqual(sc.read_token("-"), tok)
            self.assertFalse(err.write.called)
            self.assertEqual(sc.read_token(tok), tok)  # inline still works, with a warning that doesn't repeat it
        said = "".join(str(c[0][0]) for c in err.write.call_args_list)
        self.assertIn("shell history", said)
        self.assertNotIn(tok, said)
        source = (BIN_DIR / "store-checkout").read_text()
        self.assertNotRegex(source, r"--token (abr_|TOKEN|<)")

    def test_no_sandbox_means_no_loop(self):
        with mock.patch.object(sc, "sandbox_ready", return_value=(False, "no bubblewrap")), mock.patch.object(sc, "bwrap_bin", return_value="/x"), \
                mock.patch.object(sc, "start_service") as start:
            self.assertEqual(self.install(), 1)
        start.assert_not_called()

    def test_not_a_runner_token(self):
        with self.assertRaises(SystemExit), mock.patch("sys.stderr"):
            self.install(token="abx_" + "x" * 30)
        self.assertEqual(self.store.calls, [])

    def test_the_service_starts_the_loop_again_when_it_exits(self):
        cmd = sc.runner_loop_shell({"repo": "/r", "settings": "/s", "bin": "/nowhere"})
        self.assertTrue(cmd.startswith("while :; do "))
        self.assertIn("runner loop", cmd)
        self.assertIn("sleep 10; done", cmd)


@own
class JailTests(Layered, base.JailTests):
    test_every_agent_reads_the_package_files_and_none_writes_them = base.JailTests.test_every_agent_reads_the_package_files_and_none_writes_them


@own
class DisplayTests(Layered, base.DisplayTests):
    def test_an_install_check_goes_back_to_the_queue_unreported(self):
        self.stays_off()
        claim = self.tmp / "claim.json"
        claim.write_text(json.dumps({"packages": [self.packaged()["items"][0]]}))
        with mock.patch.object(sc, "cmd_run", side_effect=lambda box, run, args: sc.wait_for_display(run, "verifying")):
            code = sc.cmd_install_check(self.box, sc.Store(self.box), self.args(target="sticky", claim_file=str(claim), check_id=self.CHECK))
        self.assertEqual((code, self.sent("/runner/result"), self.recorded_in_store()), (2, [], []))
        self.assertEqual([b["checkId"] for b in self.sent("/cart_and_checkout") if b["action"] == "release_install_check"], [self.CHECK])
        self.assertEqual(len(self.naps), 1)
        self.assertEqual(sc.read_json_file(self.box.runs / sc.short_id("install-check-sticky") / "status.json")["status"], "yielded")

    def test_an_install_check_waits_no_longer_than_it_can_spare(self):
        """review 5 S6: the store keeps its claim for two hours, and the check needs most of that."""
        run = self.ready()
        self.stays_off()
        start = clock = sc.time.time()

        def nap():
            nonlocal clock
            clock += 300
        self.on_nap = nap
        with mock.patch.object(sc.time, "time", side_effect=lambda: clock):
            run.display_by = start + sc.INSTALL_CHECK_WAIT
            with self.assertRaises(SystemExit):
                sc.wait_for_display(run, "verifying")
        self.assertGreaterEqual(2 * 3600 - (clock - start), 80 * 60)

    def test_no_install_check_is_claimed_while_it_is_off(self):
        self.off = "locked"
        self.store.answers.update({"hello": {"runner": {"id": "r1"}}, "claim": {
            "order": None, "kind": "install_check", "check": {"id": self.CHECK, "listing": {"slug": "sticky"}}}})
        with mock.patch.object(sc, "spawn_detached") as spawn:
            self.assertIsNone(sc.next_work(self.box, sc.Store(self.box), facts=False)["started"])
        spawn.assert_not_called()
        self.assertEqual(self.sent("/runner/claim"), [{"installChecks": False}])
        self.assertIn("release_install_check", [b["action"] for b in self.sent("/cart_and_checkout")])

    def test_a_publish_is_not_told_a_check_failed(self):
        src = {"repo": self.repo, "dir": None, "branch": "pill", "tip": self.core}
        rep = {"status": "failed", "checks": [], "runDir": "x", "notRun": "The Mac's display was off or locked for 25 hours, so its checks could not run. No check failed."}
        draft = {"title": "Pill", "kind": "rust_script", "aisle": "other", "behaviorChecks": [], "summary": "s"}
        pkg = {"pieces": [{"kind": "script", "name": "a.rs", "source": "x"}], "dropped": [], "engineFiles": [], "sidePaths": [], "commits": [],
               "remote": None, "diffStat": "", "diff": "", "unpushed": []}
        args = self.args(settings=None, fork_of=None, dry_run=False, engine_update=False, feature=False)
        with mock.patch.multiple(sc, publish_source=mock.Mock(return_value=src), publish_base=mock.Mock(return_value=self.core),
                                 package_changes=mock.Mock(return_value=pkg), derived_requires=mock.Mock(return_value=({}, [])),
                                 fork_point=mock.Mock(return_value=(None, None)), contributors=mock.Mock(return_value=[]), claude=mock.Mock(),
                                 draft_prompt=mock.Mock(return_value=""), clean_draft=mock.Mock(return_value=draft), wait_turn=mock.Mock(),
                                 listing_slug=mock.Mock(return_value="pill"), publish_check=mock.Mock(return_value=rep)), self.assertRaises(SystemExit):
            sc.cmd_publish(self.box, sc.Store(self.box), args)
        said = sc.read_json_file(self.box.runs / "publish-pill/status.json")["message"]
        self.assertIn("No check failed. Nothing was published.", said)
        self.assertNotIn("did not pass", said)

    def test_a_publish_in_line_behind_a_waiting_run_keeps_its_place(self):
        """Its three hours don't run out on a run that waits for the display, as it would itself."""
        pub, clock, naps = mock.Mock(fail=mock.Mock(side_effect=SystemExit)), [0.0], []

        def nap(secs):
            naps.append(secs)
            clock[0] += secs
            self.off = "off" if len(naps) < 5 else None
        self.off = "off"
        with mock.patch.object(sc, "busy", side_effect=lambda *a, **k: None if len(naps) == 8 else {"title": "Sticky prompt"}), \
                mock.patch.object(sc, "time", mock.Mock(time=lambda: clock[0], sleep=nap)):
            sc.wait_turn(self.box, pub, limit=120)
        pub.fail.assert_not_called()


@own
class PackageFilesTests(Layered, base.PackageFilesTests):
    test_on_a_mac_no_agent_may_write_the_files_and_all_may_read_them = base.PackageFilesTests.test_on_a_mac_no_agent_may_write_the_files_and_all_may_read_them

    def test_the_publish_prompt_names_every_piece(self):
        pub = sc.Publish(self.box, {"branch": "b", "repo": self.repo, "tip": self.base})
        pkg = {"pieces": [*self.pieces, {"kind": "script", "name": "last.rs", "source": SCRIPT}], "diffStat": "", "dropped": []}
        prompt = sc.draft_prompt(pub, pub.src, self.base, pkg, [], [], pub.dir / "draft.json", mock.Mock(title=None))
        self.assertLess(len(prompt), 30_000)
        for said in ('"script:last.rs"', '"setting:components.C59"', '"patch:pill"', str(sc.package_dir(pub) / "1/1.rs")):
            self.assertIn(said, prompt)
        self.assertEqual((sc.package_dir(pub) / "1/1.rs").read_bytes(), self.BIG.encode())

    def test_a_publish_gives_its_agent_the_whole_diff(self):
        src = {"branch": "b", "repo": self.repo, "tip": self.base}
        pkg = {"pieces": self.pieces, "diff": "+" * 500_000 + " the end", "diffStat": "", "dropped": [], "engineFiles": [], "sidePaths": [], "commits": [], "remote": None}
        args = self.args(settings=None, worktree=None, branch="b", dry_run=True, fork_of=None, title=None)
        with mock.patch.object(sc, "publish_source", return_value=src), mock.patch.object(sc, "publish_base", return_value=self.base), \
                mock.patch.object(sc, "package_changes", return_value=pkg), mock.patch.object(sc, "fork_point", return_value=(None, None)), \
                mock.patch.object(sc, "contributors", return_value=[]), mock.patch.object(sc, "claude", return_value=(0, "")) as agent, self.assertRaises(SystemExit):
            sc.cmd_publish(self.box, sc.Store(self.box), args)  # the agent wrote no listing
        self.assertEqual((agent.call_args.args[0].dir / "change.diff").read_text(), pkg["diff"])

    def test_a_publish_with_two_entries_of_one_id_is_refused(self):
        """review 6a P2: a box goes by the id when it updates or removes an entry, so it would lose one of them"""
        src = {"branch": "b", "repo": self.repo, "tip": self.base}
        args = self.args(settings=None, worktree=None, branch="b", dry_run=True, fork_of=None, title=None)
        for entries, refused in (([{"insert": {"id": "bar"}, "after": "x"}, {"id": "bar", "op": "hide"}], True), ([{"move": "a"}, {"move": "b"}, {"id": "bar"}], False)):
            pkg = {"pieces": [{"kind": "settings_patch", "entries": entries}], "diff": "", "diffStat": "", "dropped": [], "engineFiles": [], "sidePaths": [], "commits": [], "remote": None}
            with self.subTest(refused=refused), mock.patch.object(sc, "publish_source", return_value=src), mock.patch.object(sc, "publish_base", return_value=self.base), \
                    mock.patch.object(sc, "package_changes", return_value=pkg), mock.patch.object(sc, "fork_point", return_value=(None, None)), \
                    mock.patch.object(sc, "contributors", return_value=[]), mock.patch.object(sc, "claude", return_value=(0, "")) as agent:
                self.assertRaises(SystemExit, sc.cmd_publish, self.box, sc.Store(self.box), args)  # the agent writes no listing
                self.assertEqual(agent.called, not refused)
                said = sc.read_json_file(self.box.runs / "publish-b/status.json")["message"]
                self.assertEqual("More than one layout entry has the id bar." in said, refused)


@own
class InstallCheckReportTests(Layered, base.CombinedCase):
    CHECK = "33333333-4444-4555-8666-777777777777"

    def check(self, **kw):
        inst = self.packaged()["items"][0]["install"]
        claim = self.tmp / "claim.json"
        claim.write_text(json.dumps({"packages": [{"itemType": "feature", "slug": "sticky", "title": "Sticky prompt", "install": {**inst, **kw}}]}))
        return self.args(target="sticky", claim_file=str(claim), check_id=self.CHECK, revision=self.REV)

    def run_check(self, rep):
        def cmd_run(box, run, args):
            sc.write_pieces(run, run.load("plan.json"))
            run.report.update(baseCommitSha=self.core, status="verified", verified=True, **rep)
            run.save("report.json", run.report)
        with mock.patch.object(sc, "cmd_run", side_effect=cmd_run) as ran, mock.patch.object(sc, "stop_instance"):
            code = sc.cmd_install_check(self.box, sc.Store(self.box), self.check(verified=[self.theirs()]))
        return code, ran, [c["body"] for c in self.store.calls if c["path"] == "/api/runner/result"][-1]

    def test_an_adapted_run_is_not_a_pass_and_still_offers_its_pieces(self):
        pieces = [{"kind": "script", "name": "sticky.rs", "source": "// adapted\n"}]
        code, ran, sent = self.run_check({"asPublished": False, "adaptations": [{"item": "sticky", "note": "new field", "pieces": pieces}],
                                          "checks": [{"item": "sticky", "id": "pins", "passed": True}]})
        ran.assert_called_once()  # the store's `verified` entry did not stand in for it
        self.assertEqual((code, sent["outcome"], sent["checkId"]), (2, "failed", self.CHECK))
        self.assertEqual(sent["report"]["adaptations"][0]["pieces"], pieces)
        self.assertIn("not as published", sent["report"]["message"])

    def test_a_run_as_published_passes_and_is_not_run_twice(self):
        self.checkout(self.packaged(localOnly=True), store=False)
        self.assertEqual((len(self.passes()), self.recorded_in_store()), (1, []))
        code, ran, sent = self.run_check({})
        ran.assert_not_called()
        self.assertEqual((code, sent["outcome"], sent["result"]["baseCoreSha"]), (0, "ready", self.core))
        self.assertEqual([(c["id"], c["passed"]) for c in sent["result"]["verified"]["checks"]], [("pins", True), ("jumps", True)])
        self.assertEqual(sent["result"]["verified"]["pending"], [])
        self.assertEqual([p["kind"] for p in sent["result"]["pieces"]], ["script", "settings_patch"])


@own
class YieldTests(Layered, base.CombinedCase):
    """An install check claimed through the runner protocol gives way to an order: stopped, its test instance too, and
    its claim handed back."""

    CHECK = "33333333-4444-4555-8666-777777777777"

    def sleeper(self, *argv):
        p = subprocess.Popen(argv, start_new_session=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.addCleanup(lambda: p.poll() is None and p.kill())
        return p

    def start_check(self):
        self.store.answers.update({"undo_requested": {"order": None}, "next_apply": {"order": None}, "hello": {"runner": {"id": "r1"}},
                                   "claim": {"order": None, "kind": "install_check", "packages": [],
                                             "check": {"id": self.CHECK, "listing": {"slug": "sticky"}, "revision": self.REV}}})
        started = []

        def spawn(argv, log):
            started.append(self.sleeper("bash", "-c", "sleep 60; :", *argv[1:]))
            return started[0].pid
        with mock.patch.object(sc, "spawn_detached", side_effect=spawn):
            self.assertEqual(sc.next_work(self.box, sc.Store(self.box), facts=False)["started"], "install-check")
        return started[0]

    def test_it_stops_with_its_instance_and_the_order_goes_ahead(self):
        check = self.start_check()
        d = self.box.runs / sc.short_id("install-check-sticky")
        app = self.tmp / "rust/target/release/agent-box"
        app.parent.mkdir(parents=True)
        app.write_text("#!/bin/bash\nsleep 60\n:\n")
        app.chmod(0o755)
        instance = self.sleeper(str(app))
        (d / "instance.pid").write_text(str(instance.pid))
        self.assertTrue(sc.busy(self.box))
        threading.Thread(target=instance.wait, daemon=True).start()  # reaped, as init does for a real one
        self.assertEqual(sc.give_way(self.box, sc.Store(self.box)), d.name)
        self.assertFalse(sc.alive(check.pid))
        instance.wait(10)
        self.assertFalse((d / "instance.pid").exists())
        released = [c for c in self.store.calls if c["body"] and c["body"].get("action") == "release_install_check"]
        self.assertEqual([(c["body"]["checkId"], c["auth"]) for c in released], [(self.CHECK, "Bearer abx_boxtoken")])
        self.assertEqual(json.loads((d / "status.json").read_text())["status"], "yielded")
        self.store.answers["claim"] = {"order": self.order(), "kind": "checkout"}
        with mock.patch.object(sc, "spawn_run", return_value=1):
            self.assertEqual(sc.next_work(self.box, sc.Store(self.box), facts=False)["started"], "run")

    def poll(self):
        with mock.patch.object(sc, "spawn_run", return_value=1), mock.patch.object(sc, "CHECK_ASK_SECS", getattr(self, "every", 0)):
            return sc.next_work(self.box, sc.Store(self.box), facts=False)

    def test_a_poll_yields_to_an_order_an_undo_and_a_result_to_apply(self):
        """review 3 N11: with the live link down, the box's poll is all that can start someone's order."""
        order = {"order": self.order()}
        for name, answers, started in (("order", {"claim": {**order, "kind": "checkout"}}, "run"), ("undo", {"undo_requested": order}, "undo"),
                                       ("apply", {"next_apply": {**order, "result": {}, "runner": {}}}, "apply")):
            with self.subTest(name):
                check = self.start_check()
                self.store.answers["claim"] = {"order": None}
                self.store.answers.update(answers)
                self.assertEqual(self.poll()["started"], started)
                self.assertFalse(sc.alive(check.pid))
                shutil.rmtree(self.box.runs)

    def test_a_poll_with_nothing_waiting_leaves_the_check_running(self):
        check = self.start_check()
        second = {"order": None, "kind": "install_check", "check": {"id": "44444444-4444-4555-8666-777777777777", "listing": {"slug": "other"}}}
        for answer in ({"order": None}, second):  # the second from a store that does not know the hint yet
            self.store.answers["claim"] = answer
            r = self.poll()
            self.assertEqual((r["started"], r["busy"]), (None, True))
            self.assertIsNone(check.poll())
        self.assertEqual([c["body"] for c in self.store.calls if c["path"].endswith("/claim")], [{}, {"installChecks": False}, {"installChecks": False}])
        released = [c["body"]["checkId"] for c in self.store.calls if c["body"] and c["body"].get("action") == "release_install_check"]
        self.assertEqual(released, [second["check"]["id"]])
        self.every, asked = 60, len(self.store.calls)  # the live link asks every second while it waits
        self.assertTrue(self.poll()["busy"])
        self.assertEqual(len(self.store.calls), asked)

    def test_a_finished_checks_pid_now_someone_elses_is_left_alone(self):
        other = self.sleeper("sleep", "60")
        self.box.runs.mkdir(exist_ok=True)
        sc.write_json(self.box.runs / "spawned.json", {"pid": other.pid, "order": "x", "kind": "install_check", "gives_way": "install-check", "checkId": self.CHECK})
        self.assertIsNone(sc.give_way(self.box, sc.Store(self.box)))
        self.assertIsNone(other.poll())
        self.assertNotIn("box/cart_and_checkout:release_install_check", self.store.ops())


@own
class NoParentRepoTests(Layered, base.NoParentRepoTests):
    def test_publishing_from_a_folder_inside_a_checkout_still_finds_it(self):
        (self.repo / "rust/app/core-settings.jsonc").write_text("{}\n")
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "settings")
        src = sc.publish_source(self.box, mock.Mock(branch=None, worktree=str(self.repo / "rust/app")))
        self.assertEqual(Path(src["repo"]), self.repo.resolve())


@own
class NoInternetTests(Layered, base.NoInternetTests):
    def test_a_publish_with_a_blocked_check_publishes_nothing(self):
        src = {"repo": self.repo, "dir": str(self.repo), "branch": "me/weather", "tip": self.core}
        pkg = {"pieces": [{"kind": "script", "name": "w.rs", "source": SCRIPT}], "dropped": [], "engineFiles": [], "sidePaths": [], "commits": [], "remote": None, "diffStat": "", "diff": "", "unpushed": []}
        draft = {"title": "Weather", "behaviorChecks": [{"id": "weather", "title": "Shows the weather", "expect": "x"}], "kind": "rust_script"}
        rep = {"status": "failed", "blocked": [{"id": "weather"}], "checks": [], "runDir": "/x",
               "message": f"Blocked: Shows the weather {sc.NO_INTERNET}. No check failed. Nothing in your box changed."}
        args = mock.Mock(settings=None, worktree=None, branch=None, dry_run=False, fork_of=None, budget=[], title=None, slug="weather", engine_update=False, feature=True)
        with mock.patch.object(sc, "publish_source", return_value=src), mock.patch.object(sc, "publish_base", return_value=self.core), mock.patch.object(sc, "package_changes", return_value=pkg), \
                mock.patch.object(sc, "derived_requires", return_value=({}, [])), mock.patch.object(sc, "fork_point", return_value=(None, None)), mock.patch.object(sc, "contributors", return_value=[]), \
                mock.patch.object(sc, "draft_prompt", return_value=""), mock.patch.object(sc, "claude"), mock.patch.object(sc, "clean_draft", return_value=draft), \
                mock.patch.object(sc, "publish_check", return_value=rep), mock.patch("sys.stdout"), self.assertRaises(SystemExit):
            sc.cmd_publish(self.box, sc.Store(self.box), args)
        said = sc.read_json_file(self.box.runs / "publish-me-weather/status.json")
        self.assertEqual(said["status"], "failed")
        self.assertEqual(said["message"], f"Blocked: Shows the weather {sc.NO_INTERNET}. No check failed. Nothing was published.")
        self.assertNotIn("box/cart_and_checkout:publish_listing", self.store.ops())

    def test_a_blocked_install_check_is_not_reported_failed_nor_paid_for_twice(self):
        claim = {"kind": "install_check", "check": {"id": MEDIA_ID, "revision": self.REV, "listing": {"itemType": "feature", "slug": "sticky"}},
                 "packages": [{**self.packaged()["items"][0]}], "listings": [{"slug": "sticky"}]}
        sc.write_json(self.tmp / "claim.json", claim)

        def blocked(box, run, args):
            run.report.update(blocked=[{"id": "pins"}], checks=[])
            run.fail("Blocked")
        with mock.patch.object(sc, "cmd_run", side_effect=blocked), mock.patch.object(sc, "stop_instance"), mock.patch("sys.stdout"):
            self.assertEqual(sc.cmd_install_check(self.box, sc.Store(self.box), self.args(target="sticky", claim_file=str(self.tmp / "claim.json"), check_id=MEDIA_ID, revision=self.REV)), 2)
        self.assertNotIn("runner/result", self.store.ops())
        self.assertEqual(self.recorded_in_store(), [])
        with mock.patch.object(sc, "spawn_detached", return_value=1) as spawn:
            r = sc.start_install_check(self.box, claim)
            self.assertIn(sc.NO_INTERNET, r["reason"])
            spawn.assert_not_called()
            sc.start_install_check(self.box, {**claim, "check": {**claim["check"], "revision": "123456abcdef"}})  # another revision is another check
            self.assertEqual(spawn.call_count, 1)
            self.settle(self.ONLINE)
            sc.start_install_check(self.box, claim)
            self.assertEqual(spawn.call_count, 2)

    def test_a_blocked_install_check_is_remembered_when_its_claim_names_no_revision(self):
        """review 6a D2: remembered by the listing's own revision, but looked up by the claim's"""
        def blocked(box, run, args):
            run.report.update(blocked=[{"id": "pins"}], checks=[])
            run.fail("Blocked")
        pkg = self.packaged()["items"][0]
        pkg["install"]["revision"] = self.REV
        for revision in (None, "r3"):  # the runner hands on only one that looks like a revision
            for packages in ([pkg], [{"slug": "sticky", "legacy": {"install": pkg["install"]}}]):
                claim = {"kind": "install_check", "check": {"id": MEDIA_ID, "revision": revision, "listing": {"slug": "sticky"}}, "packages": packages}
                (self.box.runs / "blocked.json").unlink(missing_ok=True)
                with self.subTest(revision=revision, legacy="legacy" in packages[0]), mock.patch.object(sc, "cmd_run", side_effect=blocked), mock.patch.object(sc, "stop_instance"), \
                        mock.patch("sys.stdout"), mock.patch.object(sc, "spawn_detached", return_value=1) as spawn:
                    self.assertEqual(sc.start_install_check(self.box, claim)["started"], "install-check")
                    argv = spawn.call_args.args[0]
                    self.assertNotIn("--revision", argv)
                    sc.cmd_install_check(self.box, sc.Store(self.box), self.args(target="sticky", claim_file=argv[argv.index("--claim-file") + 1], check_id=MEDIA_ID, revision=None))
                    self.assertIn(sc.NO_INTERNET, sc.start_install_check(self.box, claim)["reason"])
                    self.assertEqual(spawn.call_count, 1)
                    newer = copy.deepcopy(claim)
                    (newer["packages"][0].get("install") or newer["packages"][0]["legacy"]["install"])["revision"] = "123456abcdef"
                    self.assertEqual(sc.start_install_check(self.box, newer)["started"], "install-check")


class PublishTests(Layered, core_base.CoreCase):
    """One command from a branch to a draft in the store. The agent that writes the listing and the check are stand-ins."""

    DRAFT = {"title": "Sticky prompt", "summary": "Keeps the prompt in view", "behaviorChecks": [{"id": "pins", "expect": "The bar pins the prompt"}]}

    def setUp(self):
        super().setUp()
        git(self.repo, "checkout", "-q", "-b", "sticky", "core/main")
        (self.repo / "rust/ext/web/src").mkdir(parents=True)
        (self.repo / "rust/ext/web/src/lib.rs").write_text('impl AppExt for Web {\n    fn capabilities(&self) -> Vec<(&\'static str, &\'static str)> {\n'
                                                                '        vec![("feature:web", "pages")]\n    }\n}\n')
        (self.repo / "rust/extensions.toml").write_text('[extensions]\nweb = "ext/web"\n')
        (self.repo / "settings/scripts").mkdir(parents=True)
        (self.repo / "settings/scripts/sticky.rs").write_text(SCRIPT)
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "Sticky prompt")
        git(self.repo, "push", "-q", "core", "sticky")
        git(self.repo, "checkout", "-q", "main")
        self.shot = self.tmp / "pins.png"
        self.shot.write_bytes(b"png")
        self.store.answers["upload_media"] = {"media": {"id": MEDIA_ID}, "id": MEDIA_ID}
        self.store.answers["publish_listing"] = {"action": "drafted", "confirmUrl": "https://store.example/drafts/1",
                                                 "listing": {"itemType": "feature", "slug": "sticky-prompt", "title": "Sticky prompt", "revision": "r1", "status": "draft"}}

    def publish(self, *argv, report=None):
        def agent(pub, name, *a, **kw):
            pub.save("draft.json", self.DRAFT)
            return 0, ""
        report = report or {"verified": True, "status": "verified", "baseCommitSha": self.core0, "runDir": "/x",
                            "checks": [{"id": "pins", "passed": True, "note": "pinned", "screenshots": [str(self.shot)]}]}
        with mock.patch.object(sys, "argv", ["store-checkout", "--repo", str(self.repo), "--settings-dir", str(self.settings), "publish", "--branch", "sticky", *argv]), \
                mock.patch.object(sc, "claude", side_effect=agent), mock.patch.object(sc, "publish_check", return_value=report) as check, \
                contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()) as err:
            try:
                code = sc.main()
            except SystemExit as e:
                code = e.code
        status = self.box.runs / "publish-sticky/status.json"
        return code, json.loads(status.read_text()) if status.exists() else None, check, err.getvalue()

    def sent(self):
        return [c["body"] for c in self.store.calls if c["body"] and c["body"].get("action") == "publish_listing"]

    def test_a_branch_becomes_a_draft_to_confirm(self):
        code, said, check, err = self.publish()
        self.assertEqual((code, said["status"], said["url"]), (0, "ready", "https://store.example/drafts/1"), (err, said))
        check.assert_called_once()
        body = self.sent()[0]
        self.assertIs(body["draft"], True)
        install = body["listing"]["install"]
        self.assertEqual({p["kind"] for p in install["pieces"]}, {"script", "commits"})
        self.assertEqual(install["provides"], ["feature:web"])
        self.assertEqual((body["installCheck"]["status"], body["listing"]["title"]), ("passed", "Sticky prompt"))

    def test_a_dry_run_sends_nothing(self):
        code, said, check, err = self.publish("--dry-run")
        self.assertEqual((code, said["status"], self.sent()), (0, "drafted", []), (err, said))
        check.assert_not_called()

    def test_nothing_lists_at_once(self):
        code, said, _, err = self.publish("--publish-now")
        self.assertEqual((code, said, self.sent()), (2, None, []))
        self.assertIn("--publish-now", err)

    def test_one_that_failed_its_check_is_not_sent(self):
        code, said, _, _ = self.publish(report={"verified": False, "status": "failed", "runDir": "/x", "checks": [{"id": "pins", "passed": False, "note": "no bar"}]})
        self.assertEqual((code, said["status"], self.sent()), (2, "failed", []))
        self.assertIn("pins: no bar", said["message"])

    def test_one_whose_process_ended_says_so(self):
        pub = sc.Publish(self.box, {"branch": "sticky", "repo": self.repo, "tip": self.core0})
        with contextlib.redirect_stdout(io.StringIO()):
            pub.set("drafting", "Writing the listing from the code")
        f = pub.dir / "status.json"
        f.write_text(json.dumps({**json.loads(f.read_text()), "pid": 0}))
        sc.reap(self.box, sc.Store(self.box))
        said = json.loads(f.read_text())
        self.assertEqual((said["status"], said["message"]), ("failed", "The publish stopped before it finished (its runner exited). Nothing was published."))


if __name__ == "__main__":
    unittest.main()
