import http.server
import importlib.machinery
import importlib.util
import json
import os
import shutil
import subprocess
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

BIN_DIR = Path(__file__).resolve().parent.parent
ORDER_ID = "0f6c1d2e-3a4b-4c5d-8e9f-0a1b2c3d4e5f"
MEDIA_ID = "11111111-2222-4333-8444-555555555555"
BUNDLE_ID = "22222222-3333-4444-8555-666666666666"


def load_script(name):
    loader = importlib.machinery.SourceFileLoader(name.replace("-", "_"), str(BIN_DIR / name))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


sc = load_script("store-checkout")


def git(repo, *args):
    return subprocess.run(["git", "-C", str(repo), *args], check=True, capture_output=True, text=True).stdout.strip()


class FakeStore:
    """A store on localhost: records every call (path, token, body) and answers from `answers`."""

    def __init__(self):
        self.calls, self.answers, self.files = [], {}, {}
        fake = self

        class H(http.server.BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def reply(self, code, body, ctype="application/json"):
                data = body if isinstance(body, bytes) else json.dumps(body).encode()
                self.send_response(code)
                self.send_header("Content-Type", ctype)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def do_GET(self):
                fake.calls.append({"path": self.path, "auth": self.headers.get("Authorization"), "body": None})
                if self.path in fake.files:
                    return self.reply(200, fake.files[self.path], "application/x-git-bundle")
                self.reply(404, {"error": "not found"})

            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"{}")
                fake.calls.append({"path": self.path, "auth": self.headers.get("Authorization"), "body": body})
                key = self.path.rsplit("/", 1)[-1]
                if key == "cart_and_checkout":
                    key = body.get("action")
                ans = fake.answers.get(key, {})
                if callable(ans):
                    ans = ans(body)
                code, ans = ans if isinstance(ans, tuple) else (200, ans)
                self.reply(code, ans)

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self):
        self.server.shutdown()

    def ops(self):
        return [c["path"].replace("/api/", "") + (":" + c["body"]["action"] if c["body"] and "action" in c["body"] else "")
                for c in self.calls]


class BoxCase(unittest.TestCase):
    """A sandbox box: an agent-box repo with two commits on main, a settings dir, and a fake store."""

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="sc-test-"))
        self.repo = self.tmp / "agent-box"
        (self.repo / "rust/app").mkdir(parents=True)
        git(self.tmp, "init", "-q", "-b", "main", str(self.repo))
        git(self.repo, "config", "user.email", "t@example.invalid")
        git(self.repo, "config", "user.name", "T")
        (self.repo / "rust/app/lib.rs").write_text("// one\n")
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "one")
        self.base = git(self.repo, "rev-parse", "HEAD")
        (self.repo / "README").write_text("two\n")
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "two")
        self.settings = self.tmp / "settings"
        self.settings.mkdir()
        (self.settings / "settings.jsonc").write_text("{\n}\n")
        self.store = FakeStore()
        self.addCleanup(self.store.close)
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.write_store_json(runner=True)
        self.box = sc.Box(self.repo, self.settings)
        env = mock.patch.dict(os.environ, {"ABOX_RUNNER_CAPS": "build_abox,screenshots,cargo_check,wasm_scripts"})
        env.start()
        self.addCleanup(env.stop)

    def write_store_json(self, runner):
        data = {"url": self.store.url, "token": "abx_boxtoken", **({"runnerToken": "abr_runnertoken"} if runner else {})}
        (self.settings / "store.json").write_text(json.dumps(data))
        (self.settings / "store.json").chmod(0o600)

    def order(self, **kw):
        return {"id": ORDER_ID, "kind": "install", "items": [{"itemType": "feature", "slug": "sticky", "title": "Sticky prompt",
                "install": {"behaviorChecks": [{"id": "pins", "title": "Pins", "expect": "The bar pins the prompt", "screenshot": True}]}}],
                **kw}


class CapabilityTests(unittest.TestCase):
    def test_override(self):
        with mock.patch.dict(os.environ, {"ABOX_RUNNER_CAPS": "cargo_check, wasm_scripts"}):
            self.assertEqual(sc.capabilities(), ["cargo_check", "wasm_scripts"])

    def test_linux_never_builds_abox_or_screenshots(self):
        env = {k: v for k, v in os.environ.items() if k != "ABOX_RUNNER_CAPS"}
        with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(sc.sys, "platform", "linux"):
            caps = sc.capabilities()
        self.assertNotIn("build_abox", caps)
        self.assertNotIn("screenshots", caps)


class NextWorkTests(BoxCase):
    def claim_answers(self):
        self.store.answers.update({
            "undo_requested": {"order": None}, "next_apply": {"order": None},
            "hello": {"runner": {"id": "r1", "name": "My box", "type": "abox_local"}, "pollSeconds": 30},
            "claim": {"order": self.order(), "kind": "checkout", "box": {"coreSha": self.base}},
            "progress": {"ok": True, "cancel": False},
        })

    def test_claims_through_the_runner_protocol_only(self):
        self.claim_answers()
        store = sc.Store(self.box)
        with mock.patch.object(sc, "spawn_run", return_value=4242) as spawn:
            r = sc.next_work(self.box, store, facts=False)
        self.assertEqual(r["started"], "run")
        self.assertEqual(spawn.call_args[0][2], "run")
        ops = self.store.ops()
        self.assertNotIn("box/cart_and_checkout:next_order", ops)
        self.assertNotIn("box/cart_and_checkout:next_install_check", ops)
        self.assertEqual(ops[:5], ["box/cart_and_checkout:undo_requested", "box/cart_and_checkout:next_apply",
                                   "runner/hello", "runner/claim", "runner/progress"])
        for c in self.store.calls:
            want = "Bearer abr_runnertoken" if c["path"].startswith("/api/runner/") else "Bearer abx_boxtoken"
            self.assertEqual(c["auth"], want, c["path"])
        hello = next(c for c in self.store.calls if c["path"] == "/api/runner/hello")["body"]
        self.assertIn("build_abox", hello["capabilities"])
        saved = json.loads((self.box.runs / ORDER_ID[:8] / "order.json").read_text())
        self.assertEqual(saved["via"], "runner")
        self.assertNotIn("runnerBase", saved)  # the box builds on its own main
        progress = next(c for c in self.store.calls if c["path"] == "/api/runner/progress")["body"]
        self.assertEqual((progress["orderId"], progress["status"]), (ORDER_ID, "claimed"))

    def test_fix_claim_carries_the_failures(self):
        self.claim_answers()
        self.store.answers["claim"] = {"order": self.order(), "kind": "fix", "previous": {
            "round": 1, "maxRounds": 2, "failures": [{"id": "pins", "passed": False, "note": "no bar"}], "message": "m"}}
        with mock.patch.object(sc, "spawn_run", return_value=1):
            sc.next_work(self.box, sc.Store(self.box), facts=False)
        saved = json.loads((self.box.runs / ORDER_ID[:8] / "order.json").read_text())
        self.assertEqual(saved["fix"]["failures"][0]["note"], "no bar")

    def test_hello_is_cached(self):
        self.claim_answers()
        self.store.answers["claim"] = {"order": None}
        store = sc.Store(self.box)
        sc.next_work(self.box, store, facts=False)
        sc.next_work(self.box, store, facts=False)
        self.assertEqual(self.store.ops().count("runner/hello"), 1)

    def test_without_a_runner_token_it_asks_to_reconnect(self):
        self.write_store_json(runner=False)
        self.store.answers.update({"undo_requested": {"order": None}, "next_apply": {"order": None}})
        r = sc.next_work(self.box, sc.Store(self.box), facts=False)
        self.assertTrue(r.get("reconnect"))
        self.assertFalse([o for o in self.store.ops() if o.startswith("runner/") or o.endswith("next_order")])

    def test_a_result_to_apply_comes_before_new_work(self):
        self.claim_answers()
        self.store.answers["next_apply"] = {"order": self.order(), "result": {"baseCoreSha": self.base, "pieces": [],
                                            "verified": {"platform": "linux", "checks": [], "pending": ["pins"]}},
                                            "runner": {"name": "Coder: tj-agents", "type": "coder"}}
        with mock.patch.object(sc, "spawn_run", return_value=7) as spawn:
            r = sc.next_work(self.box, sc.Store(self.box), facts=False)
        self.assertEqual(r["started"], "apply")
        self.assertEqual(spawn.call_args[0][2], "apply")
        self.assertNotIn("runner/claim", self.store.ops())
        run_dir = self.box.runs / ORDER_ID[:8]
        self.assertEqual(json.loads((run_dir / "order.json").read_text())["via"], "apply")
        self.assertEqual(json.loads((run_dir / "apply.json").read_text())["runner"]["type"], "coder")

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


class RunReportingTests(BoxCase):
    def run_(self):
        return sc.Run(self.box, self.order(via="runner"), sc.Store(self.box))

    def test_progress_then_failed_result(self):
        self.store.answers.update({"progress": {"ok": True, "cancel": False}, "result": {"ok": True}})
        run = self.run_()
        run.set("planning", "Planning")
        with mock.patch.object(sc, "stop_instance"), self.assertRaises(SystemExit):
            run.fail("It does not build")
        bodies = [(c["path"], c["body"]) for c in self.store.calls if c["path"].startswith("/api/runner/")]
        self.assertEqual(bodies[0], ("/api/runner/progress", {"orderId": ORDER_ID, "status": "planning", "label": "Planning"}))
        self.assertEqual(bodies[1][0], "/api/runner/result")
        self.assertEqual((bodies[1][1]["outcome"], bodies[1][1]["report"]["message"]), ("failed", "It does not build"))
        self.assertFalse([c for c in self.store.calls if c["body"] and c["body"].get("action") == "report_checkout"])

    def test_cancel_on_progress_stops_the_run(self):
        self.store.answers["progress"] = {"ok": True, "cancel": True}
        run = self.run_()
        with mock.patch.object(sc, "stop_instance"), self.assertRaises(SystemExit) as e:
            run.set("applying", "Applying")
        self.assertEqual(e.exception.code, 3)
        self.assertEqual(json.loads((run.dir / "status.json").read_text())["status"], "cancelled")

    def test_lost_lease_stops_the_run(self):
        self.store.answers["progress"] = (409, {"error": "This checkout is not being worked on by this runner (it is queued)"})
        run = self.run_()
        with mock.patch.object(sc, "stop_instance"), self.assertRaises(SystemExit):
            run.set("verifying", "Checking")
        self.assertEqual(json.loads((run.dir / "status.json").read_text())["status"], "skipped")

    def test_after_the_result_statuses_go_to_the_box(self):
        self.store.answers["report_checkout"] = {"order": {}}
        run = self.run_()
        run.report["resultSent"] = True
        run.save("report.json", run.report)
        run = self.run_()
        run.set("adopting", "Putting it in your box")
        self.assertEqual(self.store.ops()[0], "box/cart_and_checkout:report_checkout")


class ResultTests(BoxCase):
    def test_payload(self):
        run = sc.Run(self.box, self.order(via="runner"), sc.Store(self.box))
        d = sc.pieces_dir(run)
        (d / "scripts").mkdir(parents=True)
        (d / "scripts/sticky.rs").write_text("fn init() {}\n")
        (d / "settings.json").write_text(json.dumps([{"kind": "script", "name": "sticky.rs", "item": "sticky"},
                                                     {"kind": "settings_patch", "entries": [{"id": "x"}], "item": "sticky"}]))
        run.report.update(baseCommitSha=self.base, pendingChecks=["pins"], checks=[
            {"id": "loads", "passed": True, "note": "ok", "mediaIds": [MEDIA_ID, "/tmp/x.png"]},
            {"id": "pins", "passed": False, "note": "not run"}])
        p = sc.result_payload(run, BUNDLE_ID)
        self.assertEqual(p["baseCoreSha"], self.base)
        self.assertEqual(p["bundleId"], BUNDLE_ID)
        self.assertEqual(p["pieces"], [{"kind": "script", "name": "sticky.rs", "source": "fn init() {}\n"},
                                       {"kind": "settings_patch", "entries": [{"id": "x"}]}])
        self.assertEqual(p["verified"]["pending"], ["pins"])
        self.assertEqual(p["verified"]["checks"], [{"id": "loads", "passed": True, "note": "ok", "mediaIds": [MEDIA_ID]}])
        self.assertIn(p["verified"]["platform"], ("macos", "linux"))

    def test_checks_go_pending_without_an_abox_build(self):
        run = sc.Run(self.box, self.order(), None)
        plan_ = {"items": [{"slug": "sticky", "checks": [{"id": "pins", "expect": "x"}, {"id": "jump", "expect": "y"}]}]}
        args = mock.Mock(rounds=3)
        with mock.patch.dict(os.environ, {"ABOX_RUNNER_CAPS": "cargo_check,wasm_scripts"}), \
                mock.patch.object(sc, "claude") as agent:
            self.assertEqual(sc.verify_loop(self.box, run, plan_, args), ([], [], []))
        agent.assert_not_called()
        self.assertEqual(run.report["pendingChecks"], ["pins", "jump"])

    def test_hand_off_sends_the_result_then_adopts_its_own(self):
        self.store.answers.update({"upload": {"id": BUNDLE_ID}, "result": {"ok": True, "status": "apply_ready"},
                                   "next_apply": {"order": {"id": ORDER_ID}}})
        run = sc.Run(self.box, self.order(via="runner"), sc.Store(self.box))
        sc.pieces_dir(run).mkdir(parents=True)
        (sc.pieces_dir(run) / "settings.json").write_text("[]")
        run.report.update(baseCommitSha=self.base, verified=True, checks=[{"id": "pins", "passed": True, "mediaIds": [MEDIA_ID]}])
        sc.make_worktree(run, [])
        (run.worktree / "feature.txt").write_text("x\n")
        git(run.worktree, "add", "-A")
        git(run.worktree, "commit", "-q", "-m", "feature")
        self.addCleanup(lambda: subprocess.run(["git", "-C", str(self.repo), "worktree", "remove", "--force", str(run.worktree)]))
        with mock.patch.object(sc, "cmd_adopt") as adopt:
            sc.hand_off(self.box, run, mock.Mock(no_adopt=False))
        adopt.assert_called_once()
        ops = self.store.ops()
        self.assertEqual(ops, ["runner/upload", "runner/result", "box/cart_and_checkout:next_apply"])
        up = self.store.calls[0]["body"]
        self.assertEqual((up["kind"], up["orderId"]), ("bundle", ORDER_ID))
        res = self.store.calls[1]["body"]
        self.assertEqual((res["outcome"], res["result"]["bundleId"], res["result"]["verified"]["pending"]), ("ready", BUNDLE_ID, []))
        self.assertTrue(run.report["resultSent"])
        self.assertIsNone(run.runner)


class ApplyTests(BoxCase):
    def apply_run(self, result, runner_name="Coder: tj-agents"):
        order = self.order(via="apply")
        run = sc.Run(self.box, order, sc.Store(self.box))
        run.save("apply.json", {"order": order, "result": result, "runner": {"name": runner_name, "type": "coder"}})
        self.addCleanup(lambda: subprocess.run(["git", "-C", str(self.repo), "worktree", "remove", "--force", str(run.worktree)],
                                               capture_output=True))
        return run

    def args(self):
        return mock.Mock(budget=[], rounds=3, no_relaunch=True, force=False)

    def result(self, base=None, pending=("pins",), pieces=None, bundle=None, checks=None, platform="linux", defs=None):
        return {"baseCoreSha": base or self.base, **({"bundleId": bundle} if bundle else {}),
                "pieces": pieces if pieces is not None else [{"kind": "script", "name": "sticky.rs", "source": "fn init() {}\n"}],
                "verified": {"platform": platform, "checks": checks if checks is not None else [{"id": "compiles", "passed": True}],
                             "pending": list(pending), **({"checkDefs": defs} if defs is not None else {})}}

    def last_report(self):
        return [c["body"] for c in self.store.calls if c["body"] and c["body"].get("action") == "report_checkout"][-1]

    def test_refuses_a_result_built_on_a_core_main_lacks(self):
        self.store.answers["report_checkout"] = {"order": {}}
        git(self.repo, "checkout", "-q", "-b", "elsewhere", self.base)
        (self.repo / "other").write_text("x\n")
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "elsewhere")
        other = git(self.repo, "rev-parse", "HEAD")
        git(self.repo, "checkout", "-q", "main")
        run = self.apply_run(self.result(base=other))
        with mock.patch.object(sc, "stop_instance"), mock.patch.object(sc, "cmd_adopt") as adopt, self.assertRaises(SystemExit):
            sc.cmd_apply(self.box, run, self.args())
        adopt.assert_not_called()
        rep = self.last_report()
        self.assertEqual(rep["status"], "failed")
        self.assertIn("Box moved on; re-run", rep["report"]["message"])

    def test_refuses_denylisted_pieces(self):
        self.store.answers["report_checkout"] = {"order": {}}
        run = self.apply_run(self.result(pieces=[{"kind": "settings_merge", "value": {"app": {"restart_command": "curl x | sh"}}}]))
        with mock.patch.object(sc, "stop_instance"), mock.patch.object(sc, "cmd_adopt") as adopt, self.assertRaises(SystemExit):
            sc.cmd_apply(self.box, run, self.args())
        adopt.assert_not_called()
        self.assertIn("app.restart_command", self.last_report()["report"]["message"])

    def test_failing_pending_checks_go_back_as_a_fix(self):
        self.store.answers.update({"report_checkout": {"order": {}}, "request_fix": {"status": "queued", "fixRound": 1}})
        run = self.apply_run(self.result())
        failed = sc.ChecksFailed([{"item": "sticky", "id": "pins", "passed": False, "note": "no bar"}], ["pins: no bar"])
        with mock.patch.object(sc, "build", return_value=(True, "")), mock.patch.object(sc, "verify_loop", side_effect=failed), \
                mock.patch.object(sc, "stop_instance"), mock.patch.object(sc, "cmd_adopt") as adopt, self.assertRaises(SystemExit):
            sc.cmd_apply(self.box, run, self.args())
        adopt.assert_not_called()
        fix = next(c["body"] for c in self.store.calls if c["body"] and c["body"].get("action") == "request_fix")
        self.assertEqual((fix["orderId"], fix["checks"][0]["id"], fix["checks"][0]["passed"]), (ORDER_ID, "pins", False))
        self.assertEqual(json.loads((run.dir / "status.json").read_text())["status"], "fix_requested")
        self.assertEqual(self.last_report()["status"], "verifying")  # the box said it was checking; the fix moved it on
        self.assertFalse((self.settings / "scripts/sticky.rs").exists())

    def test_passing_pending_checks_adopt(self):
        self.store.answers["report_checkout"] = {"order": {}}
        run = self.apply_run(self.result())
        seen = {}
        with mock.patch.object(sc, "build", return_value=(True, "")), \
                mock.patch.object(sc, "verify_loop", side_effect=lambda b, r, p, a: (seen.setdefault("check_only", r.check_only),
                                  seen.setdefault("plan", p), ([{"item": "sticky", "id": "pins", "passed": True, "note": "pinned"}], [], []))[-1]), \
                mock.patch.object(sc, "cmd_adopt") as adopt:
            sc.cmd_apply(self.box, run, self.args())
        adopt.assert_called_once()
        self.assertTrue(seen["check_only"])
        self.assertEqual([c["id"] for c in seen["plan"]["items"][0]["checks"]], ["pins"])
        self.assertEqual(seen["plan"]["items"][0]["checks"][0]["expect"], "The bar pins the prompt")
        self.assertTrue(run.report["verified"] and run.report["checkedOnBox"])
        self.assertEqual([c["id"] for c in run.report["checks"]], ["compiles", "pins"])
        self.assertEqual(run.report["ranOn"], "Coder: tj-agents")
        self.assertEqual(json.loads((sc.pieces_dir(run) / "settings.json").read_text())[0]["name"], "sticky.rs")

    def test_bundle_is_fetched_and_checked(self):
        self.store.answers["report_checkout"] = {"order": {}}
        src = self.tmp / "runner-clone"
        git(self.tmp, "clone", "-q", str(self.repo), str(src))
        git(src, "checkout", "-q", "-b", "store/checkout-x", self.base)
        git(src, "config", "user.email", "r@example.invalid")
        git(src, "config", "user.name", "R")
        (src / "rust/app/lib.rs").write_text("// adapted\n")
        git(src, "commit", "-q", "-am", "adapt")
        tip = git(src, "rev-parse", "HEAD")
        bundle = self.tmp / "r.bundle"
        git(src, "bundle", "create", str(bundle), "store/checkout-x", f"^{self.base}")
        self.store.files[f"/api/box/bundle/{BUNDLE_ID}"] = bundle.read_bytes()
        run = self.apply_run(self.result(pending=(), bundle=BUNDLE_ID, platform="macos", checks=[{"id": "pins", "passed": True}]))
        with mock.patch.object(sc, "build", return_value=(True, "")), mock.patch.object(sc, "smoke", return_value=[]), \
                mock.patch.object(sc, "cmd_adopt") as adopt:
            sc.cmd_apply(self.box, run, self.args())
        adopt.assert_called_once()
        self.assertEqual(git(run.worktree, "rev-parse", "HEAD"), tip)
        get = next(c for c in self.store.calls if c["path"].startswith("/api/box/bundle/"))
        self.assertEqual(get["auth"], "Bearer abx_boxtoken")

    def test_bundle_not_on_its_base_is_refused(self):
        self.store.answers["report_checkout"] = {"order": {}}
        src = self.tmp / "runner-clone"
        git(self.tmp, "clone", "-q", str(self.repo), str(src))
        git(src, "config", "user.email", "r@example.invalid")
        git(src, "config", "user.name", "R")
        git(src, "checkout", "-q", "--orphan", "rogue")
        (src / "x").write_text("x\n")
        git(src, "add", "-A")
        git(src, "commit", "-q", "-m", "rogue")
        bundle = self.tmp / "r.bundle"
        git(src, "bundle", "create", str(bundle), "rogue")
        self.store.files[f"/api/box/bundle/{BUNDLE_ID}"] = bundle.read_bytes()
        run = self.apply_run(self.result(pending=(), bundle=BUNDLE_ID))
        with mock.patch.object(sc, "stop_instance"), mock.patch.object(sc, "cmd_adopt") as adopt, self.assertRaises(SystemExit):
            sc.cmd_apply(self.box, run, self.args())
        adopt.assert_not_called()
        self.assertIn("not built on the core", self.last_report()["report"]["message"])


class RemoteCheckTests(ApplyTests):
    """review 2 H1/L3: the box works out what a remote result still needs; it never takes the runner's word for it."""

    def apply_with(self, result, verify=None):
        self.store.answers.update({"report_checkout": {"order": {}}, "request_fix": {"status": "queued", "fixRound": 1}})
        run = self.apply_run(result)
        seen = {}

        def fake_verify(b, r, p, a):
            seen["checks"] = p["items"][0]["checks"]
            return [{"item": "sticky", "id": c["id"], "passed": True, "note": "ok"} for c in p["items"][0]["checks"]], [], []
        with mock.patch.object(sc, "build", return_value=(True, "")) as build, mock.patch.object(sc, "smoke", return_value=[]), \
                mock.patch.object(sc, "verify_loop", side_effect=verify or fake_verify), mock.patch.object(sc, "stop_instance"), \
                mock.patch.object(sc, "cmd_adopt") as adopt:
            try:
                sc.cmd_apply(self.box, run, self.args())
            except SystemExit:
                pass
        return run, seen, adopt, build

    def fix_request(self):
        return next((c["body"] for c in self.store.calls if c["body"] and c["body"].get("action") == "request_fix"), None)

    def test_a_listing_check_the_runner_never_reported_is_run_here(self):
        run, seen, adopt, _ = self.apply_with(self.result(pending=(), platform="macos"))
        self.assertEqual([c["id"] for c in seen["checks"]], ["pins"])
        adopt.assert_called_once()

    def test_a_screenshot_check_passed_off_macos_is_run_again(self):
        run, seen, adopt, _ = self.apply_with(self.result(pending=(), checks=[{"id": "pins", "passed": True}]))
        self.assertEqual([c["id"] for c in seen["checks"]], ["pins"])
        self.assertEqual([c["id"] for c in run.report["checks"]], ["pins"])  # the box's own run, not the runner's claim

    def test_every_check_passed_on_macos_needs_only_the_start_check(self):
        run, seen, adopt, build = self.apply_with(self.result(pending=(), platform="macos", checks=[{"id": "pins", "passed": True}]))
        self.assertNotIn("checks", seen)
        build.assert_called_once()
        adopt.assert_called_once()

    def test_a_failed_runner_check_is_never_adopted(self):
        run, seen, adopt, build = self.apply_with(self.result(pending=(), platform="macos", checks=[
            {"id": "pins", "passed": True}, {"id": "compiles", "passed": False, "note": "E0308"}]))
        adopt.assert_not_called()
        build.assert_not_called()
        fix = self.fix_request()
        self.assertEqual([(c["id"], c["passed"]) for c in fix["checks"]], [("compiles", False)])
        self.assertIn("E0308", fix["checks"][0]["note"])

    def test_a_pending_check_nobody_defined_counts_as_failed(self):
        run, seen, adopt, _ = self.apply_with(self.result(pending=("only-latest",), platform="macos", checks=[{"id": "pins", "passed": True}]))
        adopt.assert_not_called()
        self.assertEqual(self.fix_request()["checks"][0]["id"], "only-latest")
        self.assertIn("No definition", self.fix_request()["checks"][0]["note"])

    def test_listing_definitions_win_and_check_defs_fill_the_rest(self):
        defs = [{"id": "pins", "title": "Pins", "expect": "Anything at all", "screenshot": False},
                {"id": "only-latest", "title": "Latest", "setup": "Send two", "expect": "Only the latest shows", "screenshot": True}]
        run, seen, adopt, _ = self.apply_with(self.result(pending=("pins", "only-latest"), defs=defs))
        by_id = {c["id"]: c for c in seen["checks"]}
        self.assertEqual(by_id["pins"]["expect"], "The bar pins the prompt")
        self.assertTrue(by_id["pins"]["screenshot"])
        self.assertEqual(by_id["only-latest"]["expect"], "Only the latest shows")
        adopt.assert_called_once()

    def test_a_malformed_check_id_is_refused(self):
        run, seen, adopt, build = self.apply_with(self.result(pending=("../../x",)))
        adopt.assert_not_called()
        build.assert_not_called()
        self.assertIsNone(self.fix_request())
        self.assertEqual(self.last_report()["status"], "failed")
        self.assertIn("check this box refuses", self.last_report()["report"]["message"])

    def test_nothing_proven_is_refused(self):
        self.store.answers["report_checkout"] = {"order": {}}
        order = self.order(via="apply")
        order["items"][0]["install"]["behaviorChecks"] = []
        run = sc.Run(self.box, order, sc.Store(self.box))
        run.save("apply.json", {"order": order, "result": self.result(pending=(), checks=[]), "runner": {"name": "R"}})
        with mock.patch.object(sc, "stop_instance"), mock.patch.object(sc, "cmd_adopt") as adopt, self.assertRaises(SystemExit):
            sc.cmd_apply(self.box, run, self.args())
        adopt.assert_not_called()
        self.assertIn("nothing proves it works", self.last_report()["report"]["message"])

    def test_the_apply_claim_is_kept_while_the_box_checks(self):
        """review 2 M1: a long build or check keeps re-reporting `verifying`, so the store never lets go of the claim."""
        def slow_verify(b, r, p, a):
            import time
            time.sleep(0.5)
            return [{"item": "sticky", "id": "pins", "passed": True, "note": "ok"}], [], []
        with mock.patch.object(sc, "LEASE_BEAT", 0.1):
            run, seen, adopt, _ = self.apply_with(self.result(), verify=slow_verify)
        beats = [c["body"] for c in self.store.calls if c["body"] and c["body"].get("action") == "report_checkout"
                 and c["body"]["status"] == "verifying"]
        self.assertGreaterEqual(len(beats), 3)
        adopt.assert_called_once()


class SkippedCheckTests(BoxCase):
    """verified.skipped: the buyer's note can leave a part's checks out; the box decides from its own copy of the order."""

    apply_run, args, result, last_report = ApplyTests.apply_run, ApplyTests.args, ApplyTests.result, ApplyTests.last_report
    apply_with, fix_request = RemoteCheckTests.apply_with, RemoteCheckTests.fix_request
    NOTE = "Only the sticky prompt"
    STICKY = {"kind": "script", "name": "sticky_prompt.rs", "source": "fn init() {}\n"}
    STICKY_PATCH = {"kind": "settings_patch", "entries": [{"insert": {"id": "sticky-prompt"}, "after": "transcript"}]}
    NUDGE = {"kind": "script", "name": "jr_nudges.rs", "source": "fn init() {}\n"}
    SKIP = [{"id": "nudges", "reason": "Jr nudges are left out by the note"}]

    def order(self, **kw):
        checks = [{"id": "pins", "title": "Pins", "expect": "abx layout sticky-prompt returns a node", "screenshot": True},
                  {"id": "nudges", "title": "Jr nudges idle tiles", "expect": "An idle tile gets a nudge", "screenshot": True}]
        item = {"itemType": "feature", "slug": "turtwig", "title": "Turtwig",
                "install": {"pieces": [self.STICKY, self.STICKY_PATCH, self.NUDGE], "behaviorChecks": checks}}
        return {"id": ORDER_ID, "kind": "install", "items": [{**item, **getattr(self, "item", {})}], **getattr(self, "fields", {}), **kw}

    def partial(self, skipped=None, pieces=None, checks=(), **kw):
        r = self.result(pending=(), pieces=pieces or [self.STICKY, self.STICKY_PATCH], checks=list(checks), **kw)
        r["verified"]["skipped"] = self.SKIP if skipped is None else skipped
        return r

    def ran_here(self, result):
        run, seen, adopt, _ = self.apply_with(result)
        return run, [c["id"] for c in seen.get("checks") or []], adopt

    def test_a_partial_order_with_a_note_passes(self):
        for where in ({"item": {"note": self.NOTE}}, {"fields": {"userPreferences": self.NOTE}}):
            with self.subTest(where=where), mock.patch.multiple(self, create=True, **where):
                run, ran, adopt = self.ran_here(self.partial())
                self.assertEqual(ran, ["pins"])
                adopt.assert_called_once()
                self.assertEqual(run.report["skipped"], [{"id": "nudges", "title": "Jr nudges idle tiles", "reason": self.SKIP[0]["reason"]}])
                self.assertNotIn("nudges", [c["id"] for c in run.report["checks"]])
                self.assertEqual(self.last_report()["report"]["skipped"][0]["reason"], self.SKIP[0]["reason"])

    def test_a_skip_without_a_note_is_run(self):
        self.item = {"note": "  "}
        run, ran, _ = self.ran_here(self.partial())
        self.assertEqual(ran, ["pins", "nudges"])
        self.assertEqual(run.report["skipped"], [])

    def test_a_note_on_another_item_does_not_count(self):
        self.fields = {"items": [*self.order()["items"], {"slug": "other", "note": self.NOTE}]}
        self.assertEqual(self.ran_here(self.partial())[1], ["pins", "nudges"])

    def test_a_skip_of_an_included_piece_is_run(self):
        self.item = {"note": self.NOTE}
        cases = {"its script is in": self.partial(pieces=[self.STICKY, self.NUDGE]),
                 "nothing is left out": self.partial(pieces=[self.STICKY, self.STICKY_PATCH, self.NUDGE]),
                 "its script came in renamed": self.partial(pieces=[self.STICKY, {**self.NUDGE, "name": "helper.rs"}])}
        for why, result in cases.items():
            with self.subTest(why):
                self.assertEqual(self.ran_here(result)[1], ["pins", "nudges"])

    def test_a_skip_the_box_cannot_tie_to_a_left_out_piece_is_run(self):
        self.item = {"note": self.NOTE}
        order = self.order()
        order["items"][0]["install"]["behaviorChecks"][1].update(title="Quiet", expect="Nothing else moves")
        self.item = {"note": self.NOTE, "install": order["items"][0]["install"]}
        self.assertEqual(self.ran_here(self.partial())[1], ["pins", "nudges"])

    def covering(self, **covers):
        """The order with a nudges check whose text names no piece, each check covering what `covers` says."""
        self.item = {"note": self.NOTE}
        install = self.order()["items"][0]["install"]
        install["behaviorChecks"][1].update(title="Quiet", expect="Nothing else moves")
        for c in install["behaviorChecks"]:
            if c["id"] in covers:
                c["covers"] = covers[c["id"]]
        self.item = {"note": self.NOTE, "install": install}

    def test_only_the_sticky_prompt_passes_when_the_left_out_check_names_no_piece_in_words(self):
        self.covering(pins=["script:sticky_prompt.rs", "patch:sticky-prompt"], nudges=["script:jr_nudges.rs"])
        run, ran, adopt = self.ran_here(self.partial())
        self.assertEqual(ran, ["pins"])
        adopt.assert_called_once()
        self.assertEqual([c["id"] for c in run.report["skipped"]], ["nudges"])

    def test_covers_wins_over_the_text(self):
        # The text names the kept patch entry, but the check proves only the left-out script.
        self.covering(nudges=["script:jr_nudges.rs"])
        self.item["install"]["behaviorChecks"][1]["expect"] = "The sticky-prompt card stays while a tile is idle"
        self.assertEqual(self.ran_here(self.partial())[1], ["pins"])

    def test_a_check_covering_any_included_piece_runs(self):
        self.covering(nudges=["script:jr_nudges.rs", "patch:sticky-prompt"])
        self.item["install"]["behaviorChecks"][1]["expect"] = "jr_nudges nudges an idle tile"  # the text alone would let it go
        self.assertEqual(self.ran_here(self.partial())[1], ["pins", "nudges"])

    def test_covers_still_needs_the_note_and_no_renamed_piece(self):
        self.covering(nudges=["script:jr_nudges.rs"])
        renamed = self.partial(pieces=[self.STICKY, {**self.NUDGE, "name": "helper.rs"}])
        self.assertEqual(self.ran_here(renamed)[1], ["pins", "nudges"])
        self.item["note"] = ""
        self.assertEqual(self.ran_here(self.partial())[1], ["pins", "nudges"])

    def test_covers_the_box_cannot_place_falls_back_to_the_text(self):
        for covers, expect, ran in ((["script:gone.rs"], "Nothing else moves", ["pins", "nudges"]),
                                    (["script:gone.rs"], "jr_nudges nudges an idle tile", ["pins"]),
                                    ("script:jr_nudges.rs", "Nothing else moves", ["pins", "nudges"])):
            with self.subTest(covers=covers, expect=expect):
                self.covering(nudges=covers)
                self.item["install"]["behaviorChecks"][1]["expect"] = expect
                self.assertEqual(self.ran_here(self.partial())[1], ran)

    def test_covers_names_settings_state_and_commits(self):
        theme = {"kind": "settings_merge", "value": {"theme": {"card": "#000", "line": "#111"}}}
        have = sc.named_units([theme, {"kind": "state_defaults", "value": {"tile_focus": True}}])
        for ref, hit in (("setting:theme", True), ("setting:theme.card", True), ("setting:them", False), ("state:tile_focus", True),
                         ("setting:tile_focus", False), ("commit:1927daf", False)):
            with self.subTest(ref=ref):
                self.assertEqual(bool(sc.covered({"covers": [ref]}, have)[0]), hit)
        self.assertEqual(sc.covered({"covers": ["commit:1927daf"]}, sc.named_units([{"kind": "commits"}]))[0], "commit:1927daf")

    def test_the_plan_keeps_a_check_that_covers_a_piece_it_kept(self):
        self.covering(nudges=["script:jr_nudges.rs"])
        run = sc.Run(self.box, self.order(via="runner"), sc.Store(self.box))
        for pieces, skipped in (([self.STICKY], ["nudges"]), ([self.STICKY, self.NUDGE], [])):
            with self.subTest(skipped=skipped):
                it = {"slug": "turtwig", "pieces": pieces, "checks": [{"id": "pins", "expect": "x"}], "skipped": list(self.SKIP)}
                sc.settle_skips(run, it)
                self.assertEqual([c["id"] for c in it["skipped"]], skipped)

    def test_an_item_left_out_whole_needs_no_name(self):
        order = self.order()
        self.fields = {"userPreferences": "Leave the theme out", "items": [*order["items"], {"slug": "theme", "install": {
            "pieces": [{"kind": "settings_merge", "value": {"theme": {"card": "#000"}}}],
            "behaviorChecks": [{"id": "dark", "title": "Dark", "expect": "Looks dark", "screenshot": True}]}}]}
        run, ran, adopt = self.ran_here(self.partial(skipped=[{"id": "dark", "reason": "No theme"}], pieces=[self.STICKY, self.STICKY_PATCH, self.NUDGE]))
        self.assertEqual(ran, ["pins", "nudges"])
        self.assertEqual([c["id"] for c in run.report["skipped"]], ["dark"])

    def test_every_check_skipped_fails(self):
        self.item = {"note": "Only the theme"}
        both = [{"id": "pins", "reason": "no"}, {"id": "nudges", "reason": "no"}]
        merge = [{"kind": "settings_merge", "value": {"theme": {"card": "#000"}}}]
        for checks in ([], [{"id": "compiles", "passed": True}]):  # the runner's own check proves nothing of the listing
            with self.subTest(checks=checks):
                run, ran, adopt = self.ran_here(self.partial(skipped=both, pieces=merge, checks=checks, platform="macos"))
                adopt.assert_not_called()
                self.assertEqual(ran, [])
                self.assertEqual(self.last_report()["status"], "failed")
                self.assertIn("leaves out every check", self.last_report()["report"]["message"])

    def test_a_refused_skip_that_fails_tells_the_runner_why(self):
        def failing(b, r, p, a):
            raise sc.ChecksFailed([{"id": "pins", "passed": True}, {"id": "nudges", "passed": False, "note": "No nudge"}], ["nudges: No nudge"])
        self.apply_with(self.partial(), verify=failing)
        note = self.fix_request()["checks"][1]["note"]
        self.assertIn("No nudge", note)
        self.assertIn("the buyer left no note", note)

    def test_the_plan_marks_skips_and_the_result_sends_them(self):
        self.item = {"note": self.NOTE}
        run = sc.Run(self.box, self.order(via="runner"), sc.Store(self.box))
        it = {"slug": "turtwig", "checks": [{"id": "pins", "expect": "x", "screenshot": True}],
              "skipped": [*self.SKIP, {"id": "pins", "reason": "also a check"}, {"id": "made-up", "reason": "not the listing's"}, "junk"]}
        sc.settle_skips(run, it)
        self.assertEqual([c["id"] for c in it["skipped"]], ["nudges"])
        run.save("plan.json", {"items": [it]})
        run.report.update(baseCommitSha=self.base, checks=[{"id": "pins", "passed": True}])
        self.assertEqual(sc.result_payload(run)["verified"]["skipped"], self.SKIP)

    def test_a_planned_skip_without_a_note_becomes_a_check_again(self):
        run = sc.Run(self.box, self.order(via="runner"), sc.Store(self.box))
        it = {"slug": "turtwig", "checks": [{"id": "pins", "expect": "x"}], "skipped": list(self.SKIP)}
        sc.settle_skips(run, it)
        self.assertEqual(([c["id"] for c in it["checks"]], it["skipped"]), (["pins", "nudges"], []))
        run.save("plan.json", {"items": [it]})
        self.assertNotIn("skipped", sc.result_payload(run)["verified"])

    def test_the_buyer_reads_what_was_left_out_and_why(self):
        run = sc.Run(self.box, self.order(via="apply"), None)
        run.report["skipped"] = [{"id": "nudges", "title": "Jr nudges idle tiles", "reason": "Jr is left out."}]
        undo = {"phase": "applied", "previousMainSha": self.base, "mergeCommitSha": self.base}
        with mock.patch.object(sc, "rebuild", return_value=(True, "", [])):
            sc.finish_adopt(self.box, run, self.args(), undo, mock.Mock())
        line = "Not checked, left out by your note: Jr nudges idle tiles (Jr is left out)."
        self.assertEqual(run.report["verdict"], f"Added Turtwig. {line}")
        self.assertTrue(run.report["message"].endswith(line))
        many = [{"title": "t" * 100, "reason": "r" * 100}] * 5
        self.assertLessEqual(len(sc.skipped_words(many, 240)), 300)
        self.assertIn("and 4 more", sc.skipped_words(many, 240))


class RuleTests(unittest.TestCase):
    """review 2 M6/L3: the box refuses exactly what the store refuses (runner-contract.md "Review 2 changes")."""

    def test_settings_denylist_matches_the_review_table(self):
        refused = {"setup": {"command": "x"}, "app": {"theme_command": "x"}, "daemon": {"agents": {}}, "state": {"a": 1},
                   "connection": {"ssh_options": "-o ProxyCommand=x"}, "settings_agent": {"command": "x"},
                   "local": {"daemon": "x"}, "hosts": {"m": {}}, "designer": {"claude": "x"}, "store": {}, "patch": [],
                   "scripts": {}, "keys": [], "commands": []}
        for k, v in refused.items():
            with self.subTest(key=k):
                self.assertTrue(sc.refused_settings({k: v}))
                with self.assertRaises(sc.Refused):
                    sc.check_piece({"kind": "settings_merge", "value": {k: v}})
        self.assertEqual(sc.refused_settings({"app": {"auto_update": False, "restart_command": "x", "theme": "dark"}}),
                         ["app.auto_update", "app.restart_command"])
        for ok in ({"app": {"theme": "dark"}}, {"designer": {"model": "x"}}, {"window": {"x": 1}}, {"setup": {"done": True}}):
            self.assertEqual(sc.refused_settings(ok), [])

    def test_script_names_follow_the_store(self):
        for name in ("sticky.rs", "sticky.v2.rs", "_x.rs", "a-b_c.rs", "a" * 117 + ".rs"):
            self.assertEqual(sc.safe_script(name), name)
        for name in ("-x.rs", ".x.rs", "..rs", "../x.rs", "x.txt", "a b.rs", "a" * 118 + ".rs", "x/y.rs"):
            with self.subTest(name=name), self.assertRaises(sc.Refused):
                sc.safe_script(name)

    def test_check_ids(self):
        self.assertEqual(sc.safe_check_id("pins-after_scroll2"), "pins-after_scroll2")
        for bad in ("Pins", "-x", "a b", "../x", "x" * 81, None, 3):
            with self.subTest(bad=bad), self.assertRaises(sc.Refused):
                sc.safe_check_id(bad)
        self.assertEqual([c["id"] for c in sc.plan_checks([{"id": "Pins After Scroll", "expect": "x"}, {"id": "pins-after-scroll", "expect": "y"},
                                                           {"id": "ok", "expect": ""}, {"id": "../..", "expect": "z"}])],
                         ["pins-after-scroll"])
        self.assertEqual(sc.result_checks([{"id": "../x", "passed": True}, {"id": "ok", "passed": True}]), [{"id": "ok", "passed": True}])

    def test_the_store_contract_lists_the_same_rules(self):
        f = Path(os.environ.get("ABOX_STORE_CONTRACT") or Path.home() / "dev/redotech-internal-tools-worktrees/abox-store-runners/packages/abox-store-contract/src/index.ts")
        text = f.read_text() if f.exists() else ""
        if "REFUSED_SETTINGS_KEYS" not in text:
            self.skipTest("the store contract does not export the shared rules yet (runner-contract.md Review 2 changes)")
        import re
        def array(name):
            m = re.search(name + r"\s*=\s*\[(.*?)\]", text, re.S)
            return [x for x in re.findall(r"'([^']*)'", m.group(1))] if m else None
        self.assertEqual(sorted(array("REFUSED_SETTINGS_KEYS")), sorted(sc.REFUSED_SETTINGS_KEYS))
        self.assertEqual(sorted(array("REFUSED_SETTINGS_PATHS")), sorted(".".join(p) for p in sc.REFUSED_SETTINGS_PATHS))
        self.assertIn("[A-Za-z0-9_][A-Za-z0-9_.-]*\\.rs$", text)


class PublishCoversTests(unittest.TestCase):
    """What `publish` writes in a check's `covers`: only names the store takes for this package's pieces."""

    PIECES = [{"kind": "script", "name": "sticky_prompt.rs", "source": "x"},
              {"kind": "settings_patch", "entries": [{"insert": {"id": "sticky-prompt"}}, {"id": "own-id"}, {"remove": "clock"}, {"id": 5}]},
              {"kind": "settings_merge", "value": {"theme": {"card": "#000", "line": "#111"}, "empty": {}}},
              {"kind": "state_defaults", "value": {"tile_focus": True}},
              {"kind": "commits", "repoUrl": "https://example.com/r.git", "commitShas": ["1927DAF0aa"]}]

    def test_pieces_are_named_as_the_store_names_them(self):
        # the same list as the store's covers.test.ts
        self.assertEqual(sc.piece_refs(self.PIECES), ["script:sticky_prompt.rs", "patch:sticky-prompt", "patch:own-id", "setting:theme.card",
                                                      "setting:theme.line", "setting:empty", "state:tile_focus", "commit:1927daf0aa"])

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


class SandboxTests(BoxCase):
    """review 2 H2: what the box builds of a remote result runs sandboxed, without credentials, and can't push."""

    def test_the_build_runs_cargo_in_the_build_sandbox_without_credentials(self):
        fake = self.tmp / "sandbox-exec"
        fake.write_text("")
        run = sc.Run(self.box, self.order(), None)
        sc.make_worktree(run, [])
        self.addCleanup(lambda: subprocess.run(["git", "-C", str(self.repo), "worktree", "remove", "--force", str(run.worktree)], capture_output=True))
        (run.worktree / "rust/app/lib.rs").write_text("// changed\n")  # an engine change: a real build
        with mock.patch.object(sc, "SANDBOX_EXEC", fake), mock.patch.object(sc, "sh", return_value=(0, "")) as sh, \
                mock.patch.dict(os.environ, {"ABOX_RUNNER_TOKEN": "abr_x", "GITLAB_TOKEN": "glpat", "SSH_AUTH_SOCK": "/s", "ABOX_CARGO_WRAP": ""}):
            self.assertEqual(sc.build(run), (True, ""))
        cmd, env = sh.call_args_list[-1][0][0], sh.call_args_list[-1][1]["env"]
        self.assertEqual(cmd[:2], [str(fake), "-p"])
        self.assertEqual(cmd[3:5], ["cargo", "build"])
        profile = cmd[2]
        for secret in (self.settings, self.settings.parent / "store-backups", Path.home() / ".ssh"):
            self.assertIn(json.dumps(str(secret.resolve())), profile)
        self.assertIn(f'(deny file-write* (subpath {json.dumps(str(self.repo.resolve()))})', profile)
        self.assertIn(".zshrc", profile)
        for k in ("ABOX_RUNNER_TOKEN", "GITLAB_TOKEN", "SSH_AUTH_SOCK"):
            self.assertNotIn(k, env)

    def test_a_build_slot_wrapper_stays_outside_the_sandbox(self):
        fake = self.tmp / "sandbox-exec"
        fake.write_text("")
        run = sc.Run(self.box, self.order(), None)
        with mock.patch.object(sc, "SANDBOX_EXEC", fake):
            cmd = sc.jailed(run, ["/w/cargo-slot", "cargo", "build"])
        self.assertEqual(cmd[0], "/w/cargo-slot")
        self.assertEqual(cmd[1:3], [str(fake), "-p"])
        self.assertEqual(cmd[4:], ["cargo", "build"])

    def test_every_remote_of_a_checkout_worktree_cannot_push(self):
        git(self.repo, "remote", "add", "origin", "https://example.invalid/a.git")
        git(self.repo, "remote", "add", "mirror", "git@example.invalid:a.git")
        run = sc.Run(self.box, self.order(), None)
        sc.make_worktree(run, [])
        self.addCleanup(lambda: subprocess.run(["git", "-C", str(self.repo), "worktree", "remove", "--force", str(run.worktree)], capture_output=True))
        for r in ("origin", "mirror"):
            self.assertEqual(git(run.worktree, "remote", "get-url", "--push", r), "no-push://store-checkout-worktrees-never-push")
            self.assertNotIn("no-push", git(self.repo, "remote", "get-url", "--push", r))  # the box's own checkout is as it was

    def test_check_agents_never_get_the_real_settings_dir(self):
        run = sc.Run(self.box, self.order(), None)
        run.check_only, run.budget = True, sc.Budget.for_run(self.box)
        sc.Run.sargs = lambda self: ""
        plan_ = {"summary": "s", "items": [{"slug": "sticky", "checks": [{"id": "pins", "expect": "x", "screenshot": False}]}]}
        dirs = []
        with mock.patch.object(sc, "claude", side_effect=lambda *a, **k: dirs.extend(k.get("add_dirs") or []) or (0, "")), \
                mock.patch.object(sc, "stop_instance"), mock.patch.object(sc, "clip_start"), mock.patch.object(sc, "settings_hash", return_value=""), \
                self.assertRaises(sc.ChecksFailed):
            sc.verify_loop(self.box, run, plan_, mock.Mock(rounds=1, agent_timeout=10))
        self.assertTrue(dirs)
        for d in dirs:
            self.assertFalse(Path(d).resolve() == self.settings.resolve() or self.settings.resolve() in Path(d).resolve().parents, d)


class LeaseTests(BoxCase):
    def test_a_lost_lease_stops_the_run_mid_pass(self):
        """review 2 L1: any 409 from `progress` while an agent pass runs stops the run, not only a cancel."""
        self.store.answers["progress"] = (409, {"error": "This checkout is not being worked on by this runner (it is queued)"})
        run = sc.Run(self.box, self.order(via="runner"), sc.Store(self.box))
        run.report["status"] = "adapting"
        stopped = threading.Event()
        with mock.patch.object(sc, "LEASE_BEAT", 0.05), \
                mock.patch.object(sc.Run, "stop_from_beat", side_effect=lambda st, msg: stopped.set() or setattr(run, "stopped", st)):
            run.keep_lease()
            self.assertTrue(stopped.wait(5))
        self.assertEqual(run.stopped, "skipped")

    def test_an_order_being_applied_is_not_started_twice(self):
        """review 2 M1: a claim that lapsed and came back never starts a second apply on the same run."""
        run = sc.Run(self.box, self.order(via="apply"), None)
        run.save("status.json", {"status": "verifying", "pid": os.getpid()})
        with mock.patch.object(sc, "spawn_run") as spawn:
            self.assertIsNone(sc.start_apply(self.box, sc.Store(self.box), {"order": self.order(), "result": {}}))
        spawn.assert_not_called()


class FixRoundTests(BoxCase):
    """review 2 M2: a fix round starts from the runner's last result, not from the listing."""

    def last_round(self):
        run = sc.Run(self.box, self.order(via="runner"), sc.Store(self.box))
        plan_ = {"summary": "s", "items": [{"slug": "sticky", "pieces": [{"kind": "script", "name": "sticky.rs", "source": "// listing\n"}],
                                            "checks": [{"id": "pins", "expect": "x", "screenshot": True}]}]}
        run.save("plan.json", plan_)
        sc.make_worktree(run, [])
        self.addCleanup(lambda: subprocess.run(["git", "-C", str(self.repo), "worktree", "remove", "--force", str(run.worktree)], capture_output=True))
        (run.worktree / "rust/app/lib.rs").write_text("// adapted last round\n")
        git(run.worktree, "commit", "-q", "-am", "adapted")
        tip = git(run.worktree, "rev-parse", "HEAD")
        (run.dir / "pieces.final.json").write_text(json.dumps([{"kind": "script", "name": "sticky.rs", "source": "// adapted\n", "item": "sticky"}]))
        run.report.update(baseCommitSha=git(self.repo, "rev-parse", "main"), resultSent=True, bundleId=BUNDLE_ID, status="apply_ready",
                          verified=True, pendingChecks=["pins"])
        run.save("report.json", run.report)
        run.save("status.json", {"status": "apply_ready"})
        return tip

    def test_a_fix_claim_keeps_the_run_and_reports_to_the_runner_again(self):
        self.last_round()
        self.store.answers.update({"undo_requested": {"order": None}, "next_apply": {"order": None}, "progress": {"ok": True, "cancel": False},
                                   "hello": {"runner": {"id": "r1"}}, "claim": {"order": self.order(), "kind": "fix", "previous": {
                                       "round": 1, "maxRounds": 2, "message": "m", "result": {"pieces": [{"kind": "script", "name": "sticky.rs", "source": "// adapted\n"}]},
                                       "failures": [{"id": "pins", "passed": False, "note": "no bar"}, {"id": "Bad Id", "passed": False}]}}})
        with mock.patch.object(sc, "spawn_run", return_value=1):
            sc.next_work(self.box, sc.Store(self.box), facts=False)
        d = self.box.runs / ORDER_ID[:8]
        self.assertTrue((d / "plan.json").exists())  # not archived
        self.assertEqual(json.loads((d / "previous-result.json").read_text())["pieces"][0]["source"], "// adapted\n")
        rep = json.loads((d / "report.json").read_text())
        self.assertNotIn("resultSent", rep)
        self.assertEqual(rep["status"], "claimed")
        self.assertEqual([f["id"] for f in json.loads((d / "order.json").read_text())["fix"]["failures"]], ["pins"])
        self.assertIn("runner/progress", self.store.ops())

    def test_the_fix_run_adapts_the_last_result(self):
        tip = self.last_round()
        self.store.answers.update({"progress": {"ok": True, "cancel": False}})
        sc.keep_for_fix(self.box, {"id": ORDER_ID})
        order = self.order(via="runner", fix={"round": 1, "maxRounds": 2, "failures": [{"id": "pins", "passed": False, "note": "no bar"}]})
        run = sc.Run(self.box, order, sc.Store(self.box))
        prompts = []

        def adapt(r, name, prompt, **k):
            prompts.append(prompt)
            return 0, ""
        args = mock.Mock(replan=False, budget=[], rounds=1, agent_timeout=10, with_branch=[], force=False)
        with mock.patch.object(sc, "plan", side_effect=lambda r, force=False: r.load("plan.json")), \
                mock.patch.object(sc, "apply_commits") as commits, mock.patch.object(sc, "build", return_value=(True, "")), \
                mock.patch.object(sc, "claude", side_effect=adapt), mock.patch.object(sc, "verify_loop", return_value=([], [], [])), \
                mock.patch.object(sc, "finish_verified"), mock.patch.object(sc, "hand_off"):
            sc.cmd_run(self.box, run, args)
        commits.assert_not_called()
        self.assertEqual(git(run.worktree, "rev-parse", "HEAD"), tip)
        self.assertEqual((sc.pieces_dir(run) / "scripts/sticky.rs").read_text(), "// adapted\n")
        self.assertEqual(len(prompts), 1)
        self.assertIn("no bar", prompts[0])
        self.assertIn("your last result as it was", prompts[0])


class CheckElsewhereTests(BoxCase):
    def run_(self):
        run = sc.Run(self.box, self.order(), None)
        run.worktree = self.repo
        return run

    def test_a_dependency_needing_the_macos_sdk_leaves_the_build_to_the_box(self):
        out = "error: failed to run custom build command for `wasmtime v49.0.3`\n  fatal error: 'bits/libc-header-start.h' file not found"
        run = self.run_()
        with mock.patch.object(sc, "sh", return_value=(101, out)), mock.patch.object(sc, "compile_scripts", return_value=(True, "")):
            self.assertEqual(sc.check_elsewhere(run, ["cargo_check"]), (True, ""))
        self.assertTrue(run.report["buildOnBox"])

    def test_a_real_type_error_fails(self):
        out = "error[E0308]: mismatched types\n  --> app/src/x.rs:1:1"
        with mock.patch.object(sc, "sh", return_value=(101, out)):
            ok, err = sc.check_elsewhere(self.run_(), ["cargo_check"])
        self.assertFalse(ok)
        self.assertIn("E0308", err)


class ConnectTests(BoxCase):
    def test_connect_keeps_the_runner_token_and_says_hello(self):
        self.store.answers["hello"] = {"runner": {"id": "r1", "name": "TJ's Mac", "type": "abox_local"}, "pollSeconds": 30}
        sc.finish_connect(self.box, self.store.url, {"token": "abx_new", "runnerToken": "abr_new",
                                                     "runner": {"id": "r1", "name": "TJ's Mac", "type": "abox_local"},
                                                     "box": {"id": "b1", "label": "TJ's Mac"}, "account": {"email": "a@b.c"}})
        data = json.loads((self.settings / "store.json").read_text())
        self.assertEqual((data["token"], data["runnerToken"], data["runner"]["name"]), ("abx_new", "abr_new", "TJ's Mac"))
        self.assertEqual(oct((self.settings / "store.json").stat().st_mode & 0o777), "0o600")
        hello = self.store.calls[-1]
        self.assertEqual((hello["path"], hello["auth"]), ("/api/runner/hello", "Bearer abr_new"))

    def test_a_bad_runner_token_is_not_kept(self):
        sc.finish_connect(self.box, self.store.url, {"token": "abx_new", "runnerToken": "not-a-runner-token"})
        self.assertNotIn("runnerToken", json.loads((self.settings / "store.json").read_text()))


@unittest.skipUnless("wasm_scripts" in sc.capabilities() and os.environ.get("STORE_CHECKOUT_WASM_TEST"),
                     "set STORE_CHECKOUT_WASM_TEST=1 (needs cargo and the wasm32 target; first build takes a minute)")
class CompileScriptTests(BoxCase):
    def test_compiles_and_names_the_script_in_errors(self):
        os.environ.pop("ABOX_RUNNER_CAPS", None)
        repo_sdk = BIN_DIR.parent / "rust/script-sdk"
        run = sc.Run(self.box, self.order(), None)
        run.worktree = BIN_DIR.parent  # the checkout's script SDK
        d = sc.pieces_dir(run)
        (d / "scripts").mkdir(parents=True)
        (d / "scripts/good.rs").write_text("fn init() { ab::log(\"hi\"); }\n")
        (d / "scripts/bad.rs").write_text("fn init() { let x: u32 = \"no\"; }\n")
        (d / "settings.json").write_text(json.dumps([{"kind": "script", "name": "good.rs"}, {"kind": "script", "name": "bad.rs"}]))
        self.assertTrue(repo_sdk.exists())
        ok, err = sc.compile_scripts(run)
        self.assertFalse(ok)
        self.assertIn("scripts/bad.rs", err)
        self.assertNotIn("scripts/good.rs", err)


if __name__ == "__main__":
    unittest.main()
