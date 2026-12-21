import importlib.machinery
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

BIN_DIR = Path(__file__).resolve().parent.parent
REPO_DIR = BIN_DIR.parent


def load_script(name):
    path = BIN_DIR / name
    loader = importlib.machinery.SourceFileLoader(name.replace("-", "_"), str(path))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class FactoryIngestTests(unittest.TestCase):
    def setUp(self):
        self.mod = load_script("factory-ingest")

    def test_discover_v2_features_only_opts_in_v2_or_tracked(self):
        with tempfile.TemporaryDirectory() as td:
            ledger = Path(td)
            (ledger / "OLD-1.feature.json").write_text(json.dumps({"name": "Legacy", "slug": "old"}))
            (ledger / "NEW-1.feature.json").write_text(json.dumps({"name": "New V2", "slug": "new", "engine": "v2"}))
            (ledger / "OPT-1.feature.json").write_text(json.dumps({"name": "Adopted", "slug": "opt"}))
            snap = {"features": [{"id": "OPT-1", "name": "Adopted"}]}
            with mock.patch.object(self.mod, "LEDGER_DIR", ledger):
                found = self.mod.discover_v2_features(snap)
            self.assertNotIn("OLD-1", found)
            self.assertIn("NEW-1", found)
            self.assertIn("OPT-1", found)

    def test_sync_feature_includes_queued_legs_and_preserves_live_worker_claim(self):
        with tempfile.TemporaryDirectory() as td:
            ledger = Path(td)
            (ledger / "F-9.feature.json").write_text(json.dumps({
                "name": "Past Answers", "slug": "past", "engine": "v2",
                "short": {"L-1": "index", "L-2": "search", "L-3": "compare"},
            }))
            (ledger / "F-9.snapshot.json").write_text(json.dumps({
                "parent": "F-9",
                "issues": [
                    {"id": "L-1", "title": "Index", "status": "Done"},
                    {"id": "L-2", "title": "Search", "status": "Todo"},
                    {"id": "L-3", "title": "Compare", "status": "Todo"},
                    {"id": "F-9", "title": "Parent", "status": "Todo"},
                ],
            }))
            status_rows = {
                "L-1": {"leg": "L-1", "stage": "merged: deploying & testing", "status": "Done"},
                "L-2": {"leg": "L-2", "stage": "parked: fix cap (3 sends)", "status": "Todo"},
                "L-3": {"leg": "L-3", "stage": "todo (stacks on L-2)", "status": "Todo"},
                "F-9": {"leg": "F-9", "stage": "todo", "status": "Todo"},
            }
            labels_out = json.dumps([{
                "plan": [
                    {"leg": "L-1", "label": "🚀 index", "stage": "merged: deploying & testing"},
                    {"leg": "L-2", "label": "🛠️ search", "stage": "parked: fix cap (3 sends)"},
                ],
                "watch": {
                    "L-1": {"stage": "merged: deploying & testing"},
                    "L-2": {"stage": "parked: fix cap (3 sends)"},
                },
            }])
            existing_legs = {
                "L-2": {"id": "L-2", "phase": "verifying", "detail": "worker running", "claim_owner": "pid:4242@box", "claim_kind": "fix", "claim_at": time.time()},
            }
            calls = []
            with mock.patch.object(self.mod, "LEDGER_DIR", ledger), \
                 mock.patch.object(self.mod, "SHIP_PY", ledger / "F-9.feature.json"), \
                 mock.patch.object(self.mod, "load_status_rows", return_value=(status_rows, "https://linear.app/redo/issue/F-9")), \
                 mock.patch.dict(os.environ, {"AGENT_HOST": "box"}), \
                 mock.patch.object(self.mod, "pid_alive", return_value=True), \
                 mock.patch.object(self.mod, "find_leg_worktree", return_value=None), \
                 mock.patch.object(self.mod.subprocess, "run", return_value=mock.Mock(returncode=0, stdout=labels_out, stderr="")), \
                 mock.patch.object(self.mod, "factory_cmd", side_effect=lambda *a: calls.append(a)):
                legs = self.mod.sync_feature("F-9", {}, existing_legs=existing_legs, open_needs=[])
            self.assertEqual([lid for lid, _ in legs], ["L-1", "L-2", "L-3"])
            by_leg = dict(legs)
            self.assertEqual(by_leg["L-2"], "verifying", "live worker claim must not be stomped to needs_you")
            self.assertEqual(by_leg["L-3"], "queued", "queued snapshot legs beyond plan must be synced")
            self.assertFalse(any(c[0] == "need-post" for c in calls), "active worker leg must not auto-post a need")

    def test_sync_feature_downgrades_ready_to_merge_when_ci_not_green_or_draft(self):
        with tempfile.TemporaryDirectory() as td:
            ledger = Path(td)
            (ledger / "F-8.feature.json").write_text(json.dumps({"name": "Backfill", "engine": "v2"}))
            (ledger / "F-8.snapshot.json").write_text(json.dumps({"parent": "F-8", "issues": [
                {"id": "L-RED", "title": "Red CI", "status": "Reviewing"},
                {"id": "L-DRAFT", "title": "Draft MR", "status": "Reviewing"},
                {"id": "L-GREEN", "title": "Green MR", "status": "Reviewing"},
            ]}))
            status_rows = {
                "L-RED": {"leg": "L-RED", "stage": "ready: approved", "ci": "failed", "draft": False},
                "L-DRAFT": {"leg": "L-DRAFT", "stage": "ready: approved", "ci": "success", "draft": True},
                "L-GREEN": {"leg": "L-GREEN", "stage": "ready: approved", "ci": "success", "draft": False},
            }
            labels_out = json.dumps([{"plan": [], "watch": {}}])
            calls = []
            with mock.patch.object(self.mod, "LEDGER_DIR", ledger), \
                 mock.patch.object(self.mod, "SHIP_PY", ledger / "F-8.feature.json"), \
                 mock.patch.object(self.mod, "load_status_rows", return_value=(status_rows, None)), \
                 mock.patch.object(self.mod, "find_leg_worktree", return_value=None), \
                 mock.patch.object(self.mod.subprocess, "run", return_value=mock.Mock(returncode=0, stdout=labels_out, stderr="")), \
                 mock.patch.object(self.mod, "factory_cmd", side_effect=lambda *a: calls.append(a)):
                legs = dict(self.mod.sync_feature("F-8", {}, existing_legs={}, open_needs=[]))
            self.assertEqual(legs["L-RED"], "ci", "failed CI must not be marked ready_to_merge")
            self.assertEqual(legs["L-DRAFT"], "ci", "draft MR must not be marked ready_to_merge")
            self.assertEqual(legs["L-GREEN"], "ready_to_merge", "non-draft green approved MR stays ready_to_merge")

    def test_sync_feature_mac_offline_waits_instead_of_parking(self):
        with tempfile.TemporaryDirectory() as td:
            ledger = Path(td)
            (ledger / "F-7.feature.json").write_text(json.dumps({"name": "Mac", "engine": "v2"}))
            (ledger / "F-7.snapshot.json").write_text(json.dumps({"parent": "F-7", "issues": [
                {"id": "L-MAC", "title": "Mac leg", "status": "Todo"},
                {"id": "L-BOX", "title": "Box leg", "status": "Todo"},
            ]}))
            status_rows = {
                "L-MAC": {"leg": "L-MAC", "stage": "blocked (verify): host_exec to 'mac' timed out", "status": "Todo"},
                "L-BOX": {"leg": "L-BOX", "stage": "parked: fix cap (3 sends)", "status": "Todo"},
            }
            labels_out = json.dumps([{"plan": [], "watch": {}}])
            existing_legs = {
                "L-MAC": {"id": "L-MAC", "phase": "verifying", "detail": "Mac snapshot run",
                          "claim_owner": "pid:77@my-mac", "claim_kind": "verify", "claim_at": time.time() - 5 * 3600},
                "L-BOX": {"id": "L-BOX", "phase": "verifying", "detail": "cursor verifying"},
            }
            calls = []
            with mock.patch.object(self.mod, "LEDGER_DIR", ledger), \
                 mock.patch.object(self.mod, "SHIP_PY", ledger / "F-7.feature.json"), \
                 mock.patch.object(self.mod, "load_status_rows", return_value=(status_rows, None)), \
                 mock.patch.dict(os.environ, {"AGENT_HOST": "box"}), \
                 mock.patch.object(self.mod.macstate, "local_host_tags", return_value={"box"}), \
                 mock.patch.object(self.mod.macstate, "offline", return_value=True), \
                 mock.patch.object(self.mod, "find_leg_worktree", return_value=None), \
                 mock.patch.object(self.mod.subprocess, "run", return_value=mock.Mock(returncode=0, stdout=labels_out, stderr="")), \
                 mock.patch.object(self.mod, "factory_cmd", side_effect=lambda *a: calls.append(a)):
                self.assertTrue(self.mod.leg_claim_alive(existing_legs["L-MAC"]), "an old Mac claim is paused, not dead")
                legs = dict(self.mod.sync_feature("F-7", {}, existing_legs=existing_legs, open_needs=[]))
            self.assertEqual(legs["L-MAC"], "verifying", "the Mac leg keeps its phase while the Mac is away")
            mac_up = next(c for c in calls if c[0] == "upsert-leg" and c[1] == "L-MAC")
            self.assertEqual(mac_up[mac_up.index("--detail") + 1], "Waiting for the Mac")
            self.assertEqual(legs["L-BOX"], "needs_you", "box legs still park as before")
            self.assertEqual([c[2] for c in calls if c[0] == "need-post"], ["L-BOX"], "no need is raised for the Mac leg")

    def test_labels_timeout_keeps_last_state_and_heals_once_when_it_persists(self):
        with tempfile.TemporaryDirectory() as td:
            ledger = Path(td)
            feats = {"F-1": {}, "F-2": {}}
            for fid in feats:
                (ledger / f"{fid}.snapshot.json").write_text(json.dumps({"parent": fid, "issues": []}))
            snap = {"features": [], "needs": [],
                    "legs": [{"id": "L-1", "feature_id": "F-1", "title": "One", "phase": "verifying"}]}
            calls, spawned = [], []

            def run(cmd, **kw):
                if "labels" in cmd:
                    raise subprocess.TimeoutExpired(cmd, kw["timeout"])
                return mock.Mock(returncode=0, stdout="/usr/bin/claude\n", stderr="")

            with mock.patch.object(self.mod, "LEDGER_DIR", ledger), \
                 mock.patch.object(self.mod, "SHIP_PY", ledger / "F-1.snapshot.json"), \
                 mock.patch.object(self.mod, "STATE_FILE", ledger / "state.json"), \
                 mock.patch.object(self.mod, "factory_snapshot", return_value=snap), \
                 mock.patch.object(self.mod, "discover_v2_features", return_value=feats), \
                 mock.patch.object(self.mod, "load_status_rows", return_value=({}, None)), \
                 mock.patch.object(self.mod.subprocess, "run", side_effect=run), \
                 mock.patch.object(self.mod.subprocess, "Popen", side_effect=lambda *a, **k: spawned.append(a)), \
                 mock.patch.object(self.mod, "factory_cmd", side_effect=lambda *a: calls.append(a)):
                for _ in range(self.mod.LABELS_TIMEOUTS_TO_HEAL - 1):
                    active, _ = self.mod.run_pass()
                    self.assertTrue(active, "a feature with a live leg keeps the fast cadence")
                self.assertEqual(spawned, [], "a slow read is load, not a bug")
                self.mod.run_pass()
                self.assertEqual(len(spawned), 1, "one healer for the cause, not one per feature")
            self.assertFalse(any(c[0] in ("upsert-leg", "need-post") for c in calls), "legs keep their last state")

    def test_a_worker_from_before_a_restart_counts_as_gone(self):
        """Its claim may carry the hostname or AGENT_HOST, and its number may now belong to another process."""
        with mock.patch.dict(os.environ, {"AGENT_HOST": "box"}), \
             mock.patch("socket.gethostname", return_value="coder-abc.local"):
            for host in ("box", "coder-abc"):
                self.assertFalse(self.mod.leg_claim_alive({"claim_owner": f"pid:{os.getpid()}@{host}", "claim_at": 0}))
            self.assertFalse(self.mod.owner_is_local("pid:1@tj-MacBook-Pro"))

    def test_heal_dead_claims_releases_and_marks_drift(self):
        snap = {
            "legs": [
                {
                    "id": "L-1",
                    "feature_id": "F-1",
                    "title": "Leg 1",
                    "claim_owner": "pid:999999@box",
                },
                {
                    "id": "L-REMOTE",
                    "feature_id": "F-1",
                    "title": "Remote Leg",
                    "claim_owner": "pid:12345@my-mac",
                },
            ]
        }
        calls = []
        with mock.patch.dict(os.environ, {"AGENT_HOST": "box"}), \
             mock.patch.object(self.mod, "pid_alive", return_value=False), \
             mock.patch.object(self.mod, "factory_cmd", side_effect=lambda *a: calls.append(a)), \
             mock.patch.object(self.mod.subprocess, "Popen"):
            self.mod.heal_dead_claims(snap)
        self.assertEqual(len(calls), 2, "remote host claim must not be probed locally")
        self.assertEqual(calls[0], ("release", "L-1", "--owner", "pid:999999@box"))
        self.assertEqual(calls[1][:5], ("upsert-leg", "L-1", "F-1", "Leg 1", "--phase"))
        self.assertEqual(calls[1][5], "drift")

    def test_dead_claims_are_released_before_the_slow_part_of_a_pass(self):
        snap = {"features": [], "needs": [],
                "legs": [{"id": "L-1", "feature_id": "F-1", "title": "One", "claim_owner": "pid:999999@box"}]}
        order = []
        with tempfile.TemporaryDirectory() as td, \
             mock.patch.object(self.mod, "STATE_FILE", Path(td) / "state.json"), \
             mock.patch.object(self.mod, "factory_snapshot", return_value=snap), \
             mock.patch.object(self.mod, "discover_v2_features", return_value={"F-1": {}}), \
             mock.patch.object(self.mod, "sync_feature", side_effect=lambda *a, **k: order.append("sync") or []), \
             mock.patch.object(self.mod, "refresh_quest_cards"), \
             mock.patch.dict(os.environ, {"AGENT_HOST": "box"}), \
             mock.patch.object(self.mod, "pid_alive", return_value=False), \
             mock.patch.object(self.mod.subprocess, "Popen"), \
             mock.patch.object(self.mod, "factory_cmd", side_effect=lambda *a: order.append(a[0])):
            self.mod.run_pass()
        self.assertLess(order.index("release"), order.index("sync"))

    def test_self_heal_has_no_retry_cap_and_respects_cooldown(self):
        with tempfile.TemporaryDirectory() as td:
            sf = Path(td) / "state.json"
            state = {}
            spawned = []
            with mock.patch.object(self.mod, "STATE_FILE", sf), \
                 mock.patch.object(self.mod.subprocess, "run", return_value=mock.Mock(stdout="/usr/bin/claude\n")), \
                 mock.patch.object(self.mod.subprocess, "Popen", side_effect=lambda *a, **k: spawned.append(a)):
                # Attempt 1 fires immediately
                self.mod.self_heal_exception("Traceback: boom", state)
                self.assertEqual(len(spawned), 1)
                # Immediate retry within cooldown is suppressed
                self.mod.self_heal_exception("Traceback: boom", state)
                self.assertEqual(len(spawned), 1)
                # Simulate many prior attempts (past any hypothetical cap of 3 or 5) once cooldown passes -> still fires!
                sig = next(iter(state["heals"]))
                state["heals"][sig]["attempts"] = 12
                state["heals"][sig]["last_at"] = time.time() - 700
                self.mod.self_heal_exception("Traceback: boom", state)
                self.assertEqual(len(spawned), 2)
                self.assertEqual(state["heals"][sig]["attempts"], 13)

    def test_map_ship_stage(self):
        self.assertEqual(self.mod.map_ship_stage("parked: decide"), "needs_you")
        self.assertEqual(self.mod.map_ship_stage("approved"), "ready_to_merge")
        self.assertEqual(self.mod.map_ship_stage("verifying (cursor)"), "verifying")
        self.assertEqual(self.mod.map_ship_stage("CI failed"), "fixing")
        self.assertEqual(self.mod.map_ship_stage("CI running"), "ci")
        self.assertEqual(self.mod.map_ship_stage("in review"), "in_review")
        self.assertEqual(self.mod.map_ship_stage("done"), "done")

    def test_cleanup_shipped_features_archives_single_scope_and_protects_meta(self):
        with tempfile.TemporaryDirectory() as td:
            ledger = Path(td)
            (ledger / "F-DONE.feature.json").write_text(json.dumps({"name": "Done Feat", "engine": "v2"}))
            snap = {
                "features": [{"id": "F-DONE", "name": "Done Feat", "status": "Shipped", "total_count": 0}],
                "legs": [],
                "needs": [],
            }
            chats = [
                {"id": "c-meta", "name": "Meta Main", "scope": "*", "alive": True, "state": "idle", "status": "running"},
                {"id": "c-multi", "name": "Multi", "scope": "feature:F-DONE,feature:F-OTHER", "alive": True, "state": "idle", "status": "running"},
                {"id": "c-feat", "name": "Main · Done Feat", "scope": "feature:F-DONE", "alive": True, "state": "idle", "status": "running"},
            ]
            archived = []
            deleted = []

            def fake_sub(argv, **kw):
                if len(argv) >= 3 and argv[1] == "archive":
                    archived.append(argv[2])
                return mock.Mock(returncode=0, stdout="", stderr="")

            with mock.patch.object(self.mod, "LEDGER_DIR", ledger), \
                 mock.patch.object(self.mod, "run_json", return_value=chats), \
                 mock.patch.object(self.mod.subprocess, "run", side_effect=fake_sub), \
                 mock.patch.object(self.mod, "factory_cmd", side_effect=lambda *a: deleted.append(a)):
                self.mod.cleanup_shipped_features(snap)

            self.assertEqual(archived, ["c-feat"])
            self.assertEqual(deleted, [("delete-feature", "F-DONE")])
            self.assertTrue(json.loads((ledger / "F-DONE.feature.json").read_text())["archived"])


class ChatIdempotentScopeTests(unittest.TestCase):
    def test_find_existing_scoped_chat_reuses_non_orchestrator_and_prefers_alive(self):
        chat_mod = load_script("chat")
        chats = [
            {"id": "orch-1", "kind": "orchestrator", "host": chat_mod.HOST, "scope": "feature:F-1", "status": "running", "created_at": "2026-12-13T01:00:00Z"},
            {"id": "main-old", "kind": "primary", "host": chat_mod.HOST, "scope": "feature:F-1", "status": "archived", "created_at": "2026-12-13T01:00:00Z"},
            {"id": "main-live", "kind": "primary", "host": chat_mod.HOST, "scope": "feature:F-1", "status": "running", "created_at": "2026-12-13T02:00:00Z"},
        ]
        with mock.patch.object(chat_mod, "all_chats", return_value=chats), \
             mock.patch.object(chat_mod, "tmux_alive", side_effect=lambda name: "main-liv" in name or name.endswith("main-live")):
            found = chat_mod.find_existing_scoped_chat("feature:F-1")
            self.assertIsNotNone(found)
            self.assertEqual(found["id"], "main-live")
            self.assertIsNone(chat_mod.find_existing_scoped_chat("feature:F-NONE"))


class FactoryWorkerAndOrchEndToEndTests(unittest.TestCase):
    def _boxd_path(self):
        for p in (
            REPO_DIR / "rust/target/debug/agent-boxd",
            REPO_DIR / "rust/target/release/agent-boxd",
        ):
            if p.exists():
                return str(p)
        return None

    def test_worker_claim_run_release_and_orch_adopt(self):
        boxd = self._boxd_path()
        if not boxd:
            self.skipTest("agent-boxd binary not built yet")
        with tempfile.TemporaryDirectory() as td:
            env = os.environ.copy()
            env["AGENT_BOX_HOME"] = td
            env["AGENT_BOX_FACTORY_LOCAL"] = "1"
            env["AGENT_BOXD"] = boxd
            env["HOME"] = td  # isolate ~/.local/state/redo writes

            # Adopt feature onto v2 engine
            r = subprocess.run(
                [str(BIN_DIR / "factory-orch"), "adopt", "F-TEST", "--name", "Test Feature", "--slug", "test-feat"],
                env=env, capture_output=True, text=True, timeout=30,
            )
            self.assertEqual(r.returncode, 0, r.stderr)
            rec_file = Path(td) / ".local/state/redo/ship-feature/F-TEST.feature.json"
            self.assertTrue(rec_file.exists())
            self.assertEqual(json.loads(rec_file.read_text())["engine"], "v2")

            # Steer dry-run produces deterministic orch_chat_id + prompt with steering text
            r = subprocess.run(
                [str(BIN_DIR / "factory-orch"), "steer", "F-TEST", "Use SQLite instead of JSON", "--dry-run"],
                env=env, capture_output=True, text=True, timeout=30,
            )
            self.assertEqual(r.returncode, 0, r.stderr)
            out = json.loads(r.stdout)
            self.assertIn("Use SQLite instead of JSON", out["prompt"])
            self.assertTrue(out["orch_chat_id"])

            # Launch a detached worker with an explicit shell command
            marker = Path(td) / "worker-ran.txt"
            r = subprocess.run(
                [
                    str(BIN_DIR / "factory-worker"), "launch",
                    "--feature", "F-TEST", "--leg", "L-1", "--title", "Leg One",
                    "--kind", "implement", "--phase", "building", "--no-wake",
                    "--cmd", sys.executable, "-c",
                    f"from pathlib import Path; Path({str(marker)!r}).write_text('done')",
                ],
                env=env, capture_output=True, text=True, timeout=30,
            )
            self.assertEqual(r.returncode, 0, r.stderr)
            # Wait briefly for detached worker to finish and release its claim
            for _ in range(40):
                if marker.exists():
                    break
                time.sleep(0.1)
            self.assertTrue(marker.exists())
            time.sleep(0.3)
            snap_r = subprocess.run([str(BIN_DIR / "factory"), "snapshot"], env=env, capture_output=True, text=True, timeout=15)
            self.assertEqual(snap_r.returncode, 0)
            snap = json.loads(snap_r.stdout)
            self.assertEqual(len(snap["legs"]), 1)
            self.assertIsNone(snap["legs"][0]["claim_owner"], "claim should be released on exit")


class DeadClaimTakeoverTests(unittest.TestCase):
    def conflict(self, pid, host):
        return json.dumps({"error": f"leg L-1 claimed by pid:{pid}@{host} (fix)", "ok": False})

    def takeover(self, conflict):
        mod = load_script("factory-worker")
        calls = []

        def cmd(*a):
            calls.append(a)
            return mock.Mock(returncode=0)

        with mock.patch.object(mod, "factory_cmd", side_effect=cmd), mock.patch.object(mod, "host_tag", return_value="box"):
            return mod.release_dead_claim("L-1", conflict), calls

    def test_only_a_gone_worker_on_this_host_loses_its_claim(self):
        gone = subprocess.Popen([sys.executable, "-c", ""])
        gone.wait()
        self.assertEqual(self.takeover(self.conflict(gone.pid, "box")),
                         (True, [("release", "L-1", "--owner", f"pid:{gone.pid}@box")]))
        self.assertEqual(self.takeover(self.conflict(gone.pid, "other")), (False, []), "another host's worker can't be checked")
        self.assertEqual(self.takeover('{"ok":false}'), (False, []))
        live = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)", "factory-worker"])
        try:
            self.assertEqual(self.takeover(self.conflict(live.pid, "box")), (False, []), "a running worker keeps its leg")
        finally:
            live.kill()
            live.wait()


class FactoryDetailAndBridgeTests(unittest.TestCase):
    def test_lgtm_linear_blocked_mapping_and_notes(self):
        ingest = load_script("factory-ingest")
        opts = json.dumps({"factory": {"link_url": "https://review.example.com/open?url={url}", "ticket_url": "https://linear.app/acme/issue/{ticket}"}})
        with mock.patch.dict(os.environ, {"AGENT_BOX_OPTIONS": opts}):
            self.assertEqual(
                ingest.lgtm_url("https://gitlab.com/acme/app/-/merge_requests/101"),
                "https://review.example.com/open?url=https%3A%2F%2Fgitlab.com%2Facme%2Fapp%2F-%2Fmerge_requests%2F101",
            )
            self.assertEqual(ingest.linear_ticket_url("ABC-3@tools"), "https://linear.app/acme/issue/ABC-3")
        self.assertEqual(ingest.map_ship_stage("blocked (fix, cached): findings: F3 not_fixed"), "needs_you")
        self.assertEqual(ingest.map_ship_stage("ready: for your review"), "for_your_review")
        self.assertEqual(ingest.map_ship_stage("ready: approval requested"), "awaiting_approval")
        self.assertEqual(ingest.map_ship_stage("ready: approved"), "ready_to_merge")
        self.assertEqual(ingest.map_ship_stage("merged: deployed"), "deployed")
        self.assertEqual(ingest.map_ship_stage("merged: deploying & testing"), "deploying")
        notes = ingest.build_leg_notes(
            "blocked (fix, cached): findings: F3 not_fixed",
            {"notes": ["Linear 'Reviewing' mismatch"], "fix_findings": {"F3": "not_fixed"}, "proxies_open": ["s1"],
             "after_merge": [{"check": "Check Datadog logs", "done": False}]},
            {},
        )
        self.assertIn("blocked (fix, cached): findings: F3 not_fixed", notes)
        self.assertIn("Linear 'Reviewing' mismatch", notes)
        self.assertIn("fix: 1 not fixed", notes)
        self.assertIn("proxies to accept: 1", notes)
        self.assertTrue(any("Check Datadog logs" in n for n in notes))

    def test_agent_bridge_resolution_env_and_mcp_protocol(self):
        bridge = load_script("agent-bridge")
        self.assertEqual(bridge.resolve_target("opus"), ("claude", "opus"))
        self.assertEqual(bridge.resolve_target("neon"), ("agy", "gemini-4-neon-high"))
        self.assertEqual(bridge.resolve_target("agy", "neon-xhigh"), ("agy", "gemini-4-neon-xhigh"))

        with mock.patch.dict(os.environ, {"CLAUDECODE": "1", "CLAUDE_CODE_SESSION_ID": "abc", "ANTIGRAVITY_FOO": "bar"}):
            env = bridge.clean_env(1)
            self.assertNotIn("CLAUDECODE", env)
            self.assertNotIn("CLAUDE_CODE_SESSION_ID", env)
            self.assertNotIn("ANTIGRAVITY_FOO", env)
            self.assertEqual(env["ABOX_BRIDGE_DEPTH"], "1")

        argv_claude = bridge.build_argv("claude", "/bin/claude", "hello", model="opus", session_id="s1", read_only=True, effort="high")
        self.assertIn("--permission-mode", argv_claude)
        self.assertIn("plan", argv_claude)
        self.assertIn("--resume", argv_claude)
        self.assertIn("opus", argv_claude)

        argv_agy = bridge.build_argv("agy", "/bin/agy", "hello", model="gemini-4-neon-high", session_id="c1", read_only=False)
        self.assertIn("--dangerously-skip-permissions", argv_agy)
        self.assertIn("--conversation", argv_agy)

        # Depth guard stops infinite Neon <-> Opus recursion
        with mock.patch.dict(os.environ, {"ABOX_BRIDGE_DEPTH": "2"}):
            res = bridge.run_sync("opus", "loop")
            self.assertFalse(res["ok"])
            self.assertIn("depth limit", res["error"])

        # MCP JSON-RPC initialize + tools/list + list_subscription_agents over stdio
        mcp = load_script("abox-bridge-mcp")
        init_resp = mcp.handle_request({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}})
        self.assertEqual(init_resp["result"]["serverInfo"]["name"], "a-box-bridge")
        list_resp = mcp.handle_request({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}})
        names = {t["name"] for t in list_resp["result"]["tools"]}
        self.assertTrue({"ask_opus", "ask_claude", "ask_neon", "delegate_start", "delegate_status", "delegate_wait", "list_subscription_agents"} <= names)
        with mock.patch.object(mcp.BRIDGE, "run_sync", return_value={"ok": True, "agent": "claude", "model": "opus", "session_id": "sess-9", "result": "Opus did it", "duration_ms": 42}):
            call_resp = mcp.handle_request({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {"name": "ask_opus", "arguments": {"prompt": "fix it"}},
            })
            self.assertFalse(call_resp["result"]["isError"])
            self.assertIn("Opus did it", call_resp["result"]["content"][0]["text"])
            self.assertIn("session_id=sess-9", call_resp["result"]["content"][0]["text"])

    def test_host_exec_and_cross_host_mcp_tools(self):
        hexec = load_script("host-exec")
        self.assertEqual(hexec.normalize_host("laptop"), "mac")
        self.assertEqual(hexec.normalize_host("cloud"), "box")
        self.assertEqual(hexec.normalize_host("mac"), "mac")
        self.assertEqual(hexec.normalize_host("box"), "box")

        mcp = load_script("abox-bridge-mcp")
        list_resp = mcp.handle_request({"jsonrpc": "2.0", "id": 10, "method": "tools/list", "params": {}})
        names = {t["name"] for t in list_resp["result"]["tools"]}
        self.assertTrue({
            "run_on_host", "run_on_host_start", "host_job_status",
            "host_job_wait", "read_host_file", "write_host_file", "list_hosts",
        } <= names)

        with mock.patch.object(
            mcp.HOST_EXEC, "exec_on_host",
            return_value={"ok": True, "host": "mac", "code": 0, "stdout": "Darwin\n", "stderr": "", "duration_ms": 12},
        ) as m_exec:
            resp = mcp.handle_request({
                "jsonrpc": "2.0", "id": 11, "method": "tools/call",
                "params": {"name": "run_on_host", "arguments": {"host": "mac", "command": "uname"}},
            })
            self.assertFalse(resp["result"]["isError"])
            self.assertIn("Darwin", resp["result"]["content"][0]["text"])
            m_exec.assert_called_once()

        # ask_opus with remote host routes through HOST_EXEC.exec_on_host
        remote_json = json.dumps({"ok": True, "agent": "claude", "model": "opus", "session_id": "s-mac", "result": "Built on Mac", "duration_ms": 99})
        with mock.patch.object(mcp.HOST_EXEC.abxcfg, "host_id", return_value="box"), \
             mock.patch.object(mcp.HOST_EXEC, "exec_on_host", return_value={"ok": True, "host": "mac", "code": 0, "stdout": remote_json, "stderr": ""}) as m_rem:
            resp = mcp.handle_request({
                "jsonrpc": "2.0", "id": 12, "method": "tools/call",
                "params": {"name": "ask_opus", "arguments": {"host": "mac", "prompt": "build app"}},
            })
            self.assertFalse(resp["result"]["isError"])
            self.assertIn("Built on Mac", resp["result"]["content"][0]["text"])
            self.assertEqual(m_rem.call_args[0][0], "mac")



class QuestBriefTests(unittest.TestCase):
    def test_card_says_paused_only_while_the_quest_is_listed(self):
        mod = load_script("quest-brief")
        with tempfile.TemporaryDirectory() as tmp:
            mod.DESIGNS = mod.LEDGER = Path(tmp)
            mod.PAUSE_FILE = Path(tmp) / "factory-paused"
            f = {"id": "ade-store", "name": "ADE Store", "slug": "ade-store"}
            before = mod.card(f)
            mod.PAUSE_FILE.write_text("ade-store\na-room\n")
            paused = mod.card(f)
            self.assertTrue(paused["paused"])
            self.assertNotIn("paused", mod.card({**f, "id": "ade"}))
            self.assertNotEqual(paused["sig"], before["sig"])
            mod.PAUSE_FILE.write_text("a-room\n")
            self.assertEqual(mod.card(f), before)

    def test_progress_never_slips_back_without_an_added_part(self):
        progress = load_script("quest-brief").progress
        leg = lambda i, phase, *past, detail="": {"id": i, "phase": phase, "detail": detail, "history": [{"phase": p} for p in past]}
        first = progress([leg("a", "done"), leg("b", "ci")], None, 1000)
        self.assertEqual((first["value"], first["added"]), (0.85, 0))
        back = progress([leg("a", "done"), leg("b", "fixing", "ci")], first, 1100)
        self.assertEqual(back["value"], 0.85)
        grown = progress([leg("a", "done"), leg("b", "ci"), leg("c", "queued")], back, 1200)
        self.assertEqual((grown["value"], grown["added"]), (0.567, 1))
        self.assertEqual(progress([leg("a", "done"), leg("b", "ci"), leg("c", "queued")], grown, 1200 + 3 * 86400)["added"], 0)
        live = progress([leg("a", "done"), leg("b", "deployed"), leg("x", "queued", detail="canceled")], first, 1300)
        self.assertEqual(live["value"], 1.0)
        self.assertLess(progress([leg("a", "done"), leg("b", "fixing")], live, 1400)["value"], 1.0)
        self.assertLess(progress([leg(str(i), "done") for i in range(99)] + [leg("z", "deploying")], None, 1)["value"], 0.98)
        self.assertEqual(progress([leg("a", "needs_you", "verifying", "drift")], None, 1)["value"], 0.5)
        self.assertIsNone(progress([leg("x", "queued", detail="canceled")], None, 1))


class GitLabPollingAndCoreSyncTests(unittest.TestCase):
    def test_factory_ingest_poll_interval_defaults_at_least_300s_with_backoff(self):
        mod = load_script("factory-ingest")
        self.assertGreaterEqual(mod.POLL_INTERVAL_ACTIVE_S, 300.0)
        self.assertGreaterEqual(mod.POLL_INTERVAL_IDLE_S, 300.0)
        self.assertGreaterEqual(mod.poll_interval_secs(True, 0), 300.0)
        self.assertGreaterEqual(mod.poll_interval_secs(False, 0), 300.0)
        self.assertGreater(mod.poll_interval_secs(True, 1), mod.poll_interval_secs(True, 0))
        self.assertLessEqual(mod.poll_interval_secs(True, 10), mod.POLL_BACKOFF_MAX_S)

    def test_factory_ingest_gitlab_polling_paused_and_batch_fetch(self):
        mod = load_script("factory-ingest")
        with tempfile.TemporaryDirectory() as td:
            p = Path(td) / "paused"
            with mock.patch.dict(os.environ, {"GITLAB_POLL_PAUSE_FILE": str(p)}):
                self.assertFalse(mod.gitlab_polling_paused())
                p.write_text("paused\n")
                self.assertTrue(mod.gitlab_polling_paused())
        calls = []

        def fake_run(cmd, **_kw):
            calls.append(cmd[-1])
            return mock.Mock(returncode=0, stdout=json.dumps([
                {"iid": 10, "state": "opened"},
                {"iid": 20, "state": "merged"},
            ]), stderr="")

        urls = [
            "https://gitlab.com/org/repo/-/merge_requests/10",
            "https://gitlab.com/org/repo/-/merge_requests/20",
        ]
        with mock.patch.object(mod.subprocess, "run", side_effect=fake_run):
            got = mod._fetch_gitlab_mrs_batch(urls)
        self.assertEqual(set(got.keys()), set(urls))
        self.assertEqual(calls, ["projects/org%2Frepo/merge_requests?iids[]=10&iids[]=20&scope=all&state=all&per_page=100"])

    def test_glabc_ttls_at_least_300s_and_backoff_on_429(self):
        mod = load_script("glabc")
        self.assertGreaterEqual(mod.MIN, 300)
        self.assertGreaterEqual(mod.FAIL_TTL, 300)
        self.assertGreaterEqual(mod.BACKOFF_TTL, 600)
        for emoji, secs in mod.TIER.items():
            self.assertGreaterEqual(secs, 300, f"glabc tier {emoji} must be >= 300s")
        life, _ = mod.ttl(
            "projects/org%2Frepo/merge_requests?iids[]=1&iids[]=2&scope=all&state=all",
            {"out": json.dumps([{"iid": 1, "state": "opened"}, {"iid": 2, "state": "opened"}])},
            {},
        )
        self.assertEqual(life, 300)
        life_m, _ = mod.ttl(
            "projects/org%2Frepo/merge_requests?iids[]=1&scope=all&state=all",
            {"out": json.dumps([{"iid": 1, "state": "merged"}])},
            {},
        )
        self.assertEqual(life_m, 86400)

    def test_dashboard_mr_uses_list_and_pipelines_with_300s_cache(self):
        mod = load_script("dashboard")
        self.assertGreaterEqual(mod.MRS.ttl, 300)
        seen = []

        def fake_glab_json(path):
            seen.append(path)
            if "source_branch=" in path:
                return [{"iid": 55, "state": "opened", "draft": False, "web_url": "https://gitlab.com/org/repo/-/merge_requests/55"}]
            if path.endswith("/merge_requests/55/pipelines?per_page=1"):
                return [{"id": 77, "status": "success"}]
            raise AssertionError(f"Unexpected path: {path}")

        with (
            mock.patch.object(mod.abxcfg, "repos", return_value={"r": {"forge_project": "org/repo"}}),
            mock.patch.object(mod, "glab_json", side_effect=fake_glab_json),
        ):
            res = mod._mr(("r", "feat/x"))
        self.assertEqual(res, {
            "state": "opened",
            "number": 55,
            "url": "https://gitlab.com/org/repo/-/merge_requests/55",
            "checks": {"status": "passing"},
        })
        self.assertEqual(seen, [
            "projects/org%2Frepo/merge_requests?source_branch=feat%2Fx&order_by=updated_at&per_page=1&state=all",
            "projects/org%2Frepo/merge_requests/55/pipelines?per_page=1",
        ])

    def test_boot_skips_disabled_services(self):
        boot = (BIN_DIR / "boot").read_text()
        self.assertIn('disabled-services/$name', boot)

    def test_agent_bridge_keeps_skip_permissions_on_read_only_agy(self):
        mod = load_script("agent-bridge")
        argv = mod.build_argv("agy", "/usr/bin/agy", "inspect repo", model="gemini-4-neon-high", read_only=True)
        self.assertIn("--dangerously-skip-permissions", argv)
        self.assertIn("--mode", argv)
        self.assertIn("plan", argv)

    def test_chat_find_existing_scoped_chat_skips_factory_orch_ids(self):
        import sqlite3
        mod = load_script("chat")
        with tempfile.TemporaryDirectory() as td:
            home = Path(td)
            db = home / "boxd.db"
            conn = sqlite3.connect(str(db))
            conn.execute("CREATE TABLE factory_features (id TEXT PRIMARY KEY, orch_chat_id TEXT)")
            conn.execute("INSERT INTO factory_features VALUES ('f1', 'orch-1')")
            conn.commit()
            conn.close()
            chats = [
                {"id": "orch-1", "name": "Orchestrator · Frost alerts", "kind": "primary", "host": mod.HOST, "scope": "feature:f1", "status": "running", "created_at": "2"},
                {"id": "main-1", "name": "Main · Frost alerts", "kind": "feature", "host": mod.HOST, "scope": "feature:f1", "status": "running", "created_at": "1"},
            ]
            with (
                mock.patch.object(mod, "AGENT_HOME", home),
                mock.patch.object(mod, "all_chats", return_value=chats),
                mock.patch.object(mod, "tmux_alive", return_value=True),
            ):
                picked = mod.find_existing_scoped_chat("feature:f1")
            self.assertIsNotNone(picked)
            self.assertEqual(picked["id"], "main-1")


if __name__ == "__main__":
    unittest.main()
