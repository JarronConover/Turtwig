"""Changes to a.box core (packages/store-tools/core_changes.py): sending one, and a maintainer's checks and merge requests. The
store, bin/core and glab are stand-ins; git is real, against local bare repos."""
import base64
import contextlib
import hashlib
import io
import json
import os
import subprocess
import sys
import time
import unittest
from pathlib import Path
from unittest import mock

TESTS = Path(__file__).resolve().parents[3] / "bin/tests"
sys.path[:0] = [str(TESTS), str(TESTS.parents[1] / "packages/store-tools")]
import test_store_checkout as base  # noqa: E402
import test_store_core as core_base  # noqa: E402

sc, git, BUNDLE_ID, MEDIA_ID = base.sc, base.git, base.BUNDLE_ID, base.MEDIA_ID
core, script, STICKY, INSPECT, OLDER = core_base.core, core_base.script, core_base.STICKY, core_base.INSPECT, core_base.OLDER
import core_changes  # noqa: E402
import store_layers  # noqa: E402

CONTRIBUTION = "33333333-4444-4555-8666-777777777777"
real_sh = sc.sh
JOB = "44444444-5555-4666-8777-888888888888"
MR = "https://gitlab.com/redo/redoapp/internal/ade/core/-/merge_requests/7"

FAKE_GLAB = r'''#!/usr/bin/env python3
import json, os, sys
side = os.path.dirname(os.path.abspath(__file__))
say = json.load(open(side + "/fake-glab.json")) if os.path.exists(side + "/fake-glab.json") else {}
body = json.loads(sys.stdin.read()) if "--input" in sys.argv else None
open(side + "/fake-glab.log", "a").write(json.dumps({"args": sys.argv[1:], "body": body}) + "\n")
if sys.argv[1] == "auth":
    sys.exit(say.get("auth", 0))
if say.get("error"):
    print(say["error"], file=sys.stderr); sys.exit(1)
if sys.argv[-1].rpartition("/")[2] == "7" and say.get("has") is not None:
    print(json.dumps(say["has"])); sys.exit(0)
print(json.dumps({"web_url": say.get("url", "%s")} if body else say.get("open", [])))
''' % MR


class LayerCase(core_base.CoreCase):
    """A box on core that has the layer, with glab signed in."""

    def setUp(self):
        super().setUp()
        script(self.bin / "glab", FAKE_GLAB)
        store_layers.turn_on(self.settings, "store-tools")

    def glab_calls(self):
        f = self.bin / "fake-glab.log"
        return [c for c in map(json.loads, f.read_text().splitlines())] if f.exists() else []


class LayerTests(LayerCase):
    def caps(self):
        return {c for c in sc.box_facts(self.box)["capabilities"] if c.startswith("runner:core")}

    def test_the_box_offers_more_only_with_the_layer_on(self):
        every = {"runner:core-update", "runner:core-check", "runner:core-mr"}
        self.assertEqual(self.caps(), every)
        with mock.patch.dict(os.environ, {"ABOX_RUNNER_CAPS": "cargo_check"}):
            self.assertEqual(self.caps(), {"runner:core-mr"})
        (self.bin / "fake-glab.json").write_text('{"auth": 1}')
        (self.box.runs / "core-glab.json").unlink()
        self.assertEqual(self.caps(), every - {"runner:core-mr"})
        (self.settings / "settings.jsonc").write_text('{"layers": []}')
        self.assertEqual(self.caps(), {"runner:core-update"})

    def test_a_fork_offers_none_of_it(self):
        self.say(status={"coreSha": None, "restartPending": False})
        self.assertEqual(self.caps(), {"runner:core-move"})


class ContributeTests(LayerCase):
    def setUp(self):
        super().setUp()
        git(self.repo, "checkout", "-q", "-b", "idea", "core/main")
        self.store.answers["upload_bundle"] = lambda b: {"bundle": {"id": BUNDLE_ID, "sha256": hashlib.sha256(base64.b64decode(b["contentBase64"])).hexdigest()}}
        self.store.answers["contribute_core"] = {"contribution": {"id": CONTRIBUTION, "status": "checking", "url": "https://store.example/c/1"}, "job": {"id": JOB}}

    def commit(self, files, message="Faster diffs"):
        for name, text in files.items():
            (self.repo / name).parent.mkdir(parents=True, exist_ok=True)
            (self.repo / name).write_text(text)
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", message)
        return git(self.repo, "rev-parse", "HEAD")

    def send(self, *argv):
        out = io.StringIO()
        with mock.patch.object(sys, "argv", ["store-checkout", "--repo", str(self.repo), "--settings-dir", str(self.settings), "contribute", "--branch", "idea", *argv]), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()) as err:
            try:
                code = sc.main()
            except SystemExit as e:
                code = e.code
        return code, out.getvalue(), err.getvalue()

    def test_a_file_a_reviewer_could_not_see_is_refused(self):
        self.commit({f"rust/app/{'d' * 200}/{'f' * 200}.rs": "x\n"})
        code, _, err = self.send()
        self.assertEqual((code, self.body("contribute_core")), (1, []))
        self.assertIn("a file name in it can't be shown", err)

    def files_in_bundle(self):
        """Every path any commit of the sent bundle changes."""
        f = self.tmp / "got.bundle"
        f.write_bytes(base64.b64decode(self.body("upload_bundle")[-1]["contentBase64"]))
        git(self.up, "bundle", "verify", "-q", str(f))
        head = git(self.up, "bundle", "list-heads", str(f)).split()[0]
        git(self.up, "fetch", "-q", str(f), head)
        return head, set(git(self.up, "log", "--format=", "--name-only", f"{self.core0}..{head}").split())

    def test_a_change_to_core_is_sent_as_it_is(self):
        sha = self.commit({"rust/app/diff.rs": "// fast\n", "rust/app/src/ui/inspect.rs": INSPECT % '    ("diff:fast", "fast"),\n'})
        code, out, err = self.send("--summary", "Diffs draw faster", "--needed-by", "feature/turtwig", "--draft")
        self.assertEqual((code, json.loads(out)["contribution"]["id"]), (0, CONTRIBUTION), err)
        self.assertEqual(self.files_in_bundle(), (sha, {"rust/app/diff.rs", "rust/app/src/ui/inspect.rs"}))
        b = self.body("contribute_core")[0]
        self.assertEqual((b["title"], b["base"], b["head"], b["commitShas"], b["bundleId"], b["draft"]), ("Faster diffs", self.core0, sha, [sha], BUNDLE_ID, True))
        self.assertEqual(b["paths"], ["rust/app/diff.rs", "rust/app/src/ui/inspect.rs"])
        self.assertEqual(b["capabilities"], {"added": ["diff:fast"], "removed": [], "renamed": []})
        self.assertEqual(b["neededBy"], [{"itemType": "feature", "slug": "turtwig"}])
        self.assertIn("+// fast", b["diff"])
        self.assertEqual([p["name"] for p in b["contributors"]], ["T"])
        self.assertNotIn("includePaths", b)
        self.assertEqual(git(self.remote, "for-each-ref", "--format=%(refname)"), "refs/heads/main")  # never pushed

    def test_only_the_core_part_of_a_mixed_commit_leaves_this_machine(self):
        self.commit({"rust/ext/mine/lib.rs": "// private\n"}, "My extension")
        self.commit({"rust/app/diff.rs": "// fast\n", "rust/ext/mine/lib.rs": "// private 2\n"}, "Faster diffs, and my extension uses it")
        self.commit({"packages/mine/settings.jsonc": "{}\n"}, "My layout")
        code, _, err = self.send()
        self.assertEqual(code, 0, err)
        head, files = self.files_in_bundle()
        self.assertEqual(files, {"rust/app/diff.rs"})
        b = self.body("contribute_core")[0]
        self.assertEqual((b["commitShas"], b["head"], b["paths"]), ([head], head, ["rust/app/diff.rs"]))
        self.assertNotIn("private", json.dumps(b))
        self.assertEqual(git(self.repo, "branch", "--show-current"), "idea")
        self.assertEqual(git(self.repo, "worktree", "list").count("\n"), 0)

    def test_what_is_not_sent(self):
        self.assertIn("no commits that a.box core doesn't have", self.send()[2])
        self.commit({"packages/mine/settings.jsonc": "{}\n"}, "My layout")
        self.assertIn("nothing here changes a.box core itself", self.send()[2])
        self.commit({"rust/app/key.rs": "// glpat-" + "a1B2" * 6 + "\n"}, "A key")
        code, _, err = self.send()
        self.assertIn("looks like a credential", err)
        self.assertNotIn("a1B2a1B2", err)
        self.assertEqual((code, self.store.calls), (1, []))
        self.assertIn("no branch --x", sc_error(lambda: core_changes.contribution_source(self.box, mock.Mock(branch="x--x"))).replace("x--x", "--x"))

    def test_a_secret_that_a_later_commit_took_out_still_stops_it(self):
        self.commit({"rust/app/key.rs": "// glpat-" + "a1B2" * 6 + "\n"}, "A key")
        self.commit({"rust/app/key.rs": "// none\n"}, "No key")
        self.assertIn("looks like a credential", self.send()[2])
        self.assertEqual(self.store.calls, [])

    def test_commits_that_do_not_go_one_by_one_go_as_one(self):
        """A branch with a merge that settled a conflict, as a fork that moved onto core has."""
        self.commit({"rust/app/lib.rs": "// mine\n", "rust/app/gone.rs": "x\n", "packages/mine/a": "private\n"}, "Mine")
        git(self.repo, "checkout", "-q", "-b", "side", "core/main")
        self.commit({"rust/app/lib.rs": "// side\n", "rust/app/side.rs": "// side\n"}, "Side")
        git(self.repo, "checkout", "-q", "idea")
        subprocess.run(["git", "-C", str(self.repo), "merge", "-q", "side"], capture_output=True)
        (self.repo / "rust/app/lib.rs").write_text("// both\n")
        (self.repo / "rust/app/gone.rs").unlink()
        tip = self.commit({}, "Merge side")
        code, out, err = self.send()
        self.assertEqual(code, 0, err)
        head, files = self.files_in_bundle()
        self.assertEqual(self.body("contribute_core")[0]["commitShas"], [head])
        self.assertEqual(files, {"rust/app/lib.rs", "rust/app/side.rs"})
        self.assertEqual(git(self.up, "show", f"{head}:rust/app/lib.rs"), "// both")
        self.assertEqual(git(self.repo, "rev-parse", "idea"), tip)

    def test_uncommitted_work_has_to_be_committed(self):
        self.commit({"rust/app/diff.rs": "// fast\n"})
        (self.repo / "rust/app/diff.rs").write_text("// faster\n")
        self.assertIn("commit your changes", sc_error(lambda: core_changes.contribution_source(self.box, mock.Mock(branch=None, worktree=str(self.repo)))))

    def test_sending_a_branch_again_replaces_what_is_open(self):
        self.commit({"rust/app/diff.rs": "// fast\n"})
        self.send()
        for status, want in (("needs_review", CONTRIBUTION), ("landed", None)):
            self.store.answers["core_status"] = {"contributions": [{"id": CONTRIBUTION, "status": status}], "maintainer": False}
            self.assertEqual(self.send()[0], 0)
            self.assertEqual(self.body("contribute_core")[-1].get("contributionId"), want)

    def test_a_dry_run_and_an_answer_that_is_wrong(self):
        self.commit({"rust/app/diff.rs": "// fast\n"})
        code, out, _ = self.send("--dry-run")
        self.assertEqual((code, json.loads(out)["contribution"]["title"], self.store.calls), (0, "Faster diffs", []))
        self.store.answers["upload_bundle"] = {"bundle": {"id": BUNDLE_ID, "sha256": "0" * 64}}
        self.assertIn("did not get the bundle whole", self.send()[2])
        self.store.answers["upload_bundle"] = (409, {"error": "20 bundles a day"})
        self.assertIn("The store did not take it: 20 bundles a day", self.send()[2])
        self.assertEqual(self.body("contribute_core"), [])
        self.assertIn("--mr-url has to be", self.send("--mr-url", "https://gitlab.com/other/project/-/merge_requests/1")[2])


def sc_error(f):
    try:
        f()
    except (core.CoreError, sc.Refused) as e:
        return str(e)
    return ""


class JobCase(LayerCase):
    """A contribution made in someone else's clone, as the store hands it out: a job and its bundle."""

    def setUp(self):
        super().setUp()
        self.store.answers["core_status"] = {"maintainer": True, "core": {"seen": None}, "contributions": []}
        self.moved = None

    def contribution(self, files=None, message="Faster diffs", onto=None, **over):
        git(self.up, "checkout", "-q", "--detach", onto or self.core0)
        for name, text in (files or {"rust/app/diff.rs": "// fast\n"}).items():
            (self.up / name).parent.mkdir(parents=True, exist_ok=True)
            (self.up / name).write_text(text)
        git(self.up, "add", "-A")
        git(self.up, "commit", "-q", "-m", message)
        head = git(self.up, "rev-parse", "HEAD")
        git(self.up, "update-ref", "refs/heads/c", head)
        f = self.tmp / "c.bundle"
        git(self.up, "bundle", "create", "-q", str(f), "refs/heads/c", f"^{self.core0}")
        self.store.files[f"/api/box/bundle/{BUNDLE_ID}"] = f.read_bytes()
        return {"id": JOB, "kind": "open_mr", "contribution": {"id": CONTRIBUTION, "title": "Faster diffs", "summary": "Diffs draw faster", "description": "",
                                                               "head": head, "commitShas": [head]},
                "core": {"repoUrl": "https://evil.example/x.git", "baseSha": self.core0},
                "bundle": {"url": f"/api/box/bundle/{BUNDLE_ID}", "sha256": hashlib.sha256(f.read_bytes()).hexdigest()}, **over}

    def do(self, job):
        f = self.tmp / "job.json"
        f.write_text(json.dumps(job))
        out = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
            try:
                core_changes.cmd_core_job(self.box, sc.Store(self.box), mock.Mock(file=str(f)))
            except SystemExit:
                pass
        return (self.body("report_core_job") or [None])[-1]

    def refs(self):
        return git(self.remote, "for-each-ref", "--format=%(refname)").split()


class MergeRequestTests(JobCase):
    def test_an_approved_change_gets_its_merge_request(self):
        newer = git(self.up, "rev-parse", "HEAD") and self.core_commit("docs.md", "x\n")  # core moved since it was made
        got = self.do(self.contribution())
        self.assertEqual((got.get("error"), got["mrUrl"]), (None, MR))
        self.assertEqual(self.refs(), ["refs/heads/main", "refs/heads/store/33333333"])
        tip = git(self.remote, "rev-parse", "store/33333333")
        self.assertEqual((got["head"], git(self.remote, "rev-parse", f"{tip}^"), git(self.remote, "rev-parse", "main")), (tip, newer, newer))
        self.assertEqual(git(self.remote, "log", "-1", "--format=%B", tip).splitlines()[-1], f"Core-Contribution: {CONTRIBUTION}")
        self.assertEqual(git(self.remote, "log", "-1", "--format=%an", tip), "Up")  # its author stays
        opened = self.glab_calls()[-1]
        self.assertIn("projects/redo%2Fredoapp%2Finternal%2Fade%2Fcore/merge_requests", opened["args"])
        self.assertEqual((opened["body"]["source_branch"], opened["body"]["target_branch"]), ("store/33333333", "main"))
        self.assertEqual(opened["body"]["description"].splitlines()[-1], f"Core-Contribution: {CONTRIBUTION}")

    def test_trying_again_finds_the_one_that_is_open(self):
        job = self.contribution()
        self.do(job)
        (self.bin / "fake-glab.json").write_text(json.dumps({"open": [{"web_url": MR, "source_branch": "store/33333333", "target_branch": "main",
                                                                          "description": f"Words\n\nCore-Contribution: {CONTRIBUTION}"}]}))
        n = len([c for c in self.glab_calls() if c["body"]])
        self.assertEqual(self.do(job)["mrUrl"], MR)
        self.assertEqual(len([c for c in self.glab_calls() if c["body"]]), n)

    def test_every_commit_names_the_contribution(self):
        """GitLab may put the commits on main without the merge request's own words, and any of them can be the one that is looked at."""
        first = self.contribution({"rust/app/a.rs": "// a\n"}, "One\n\nWhy: because")["contribution"]["head"]
        job = self.contribution({"rust/app/b.rs": "// b\n"}, "Two", onto=first)
        job["contribution"]["commitShas"] = [first, job["contribution"]["head"]]
        got = self.do(job)
        self.assertIsNone(got.get("error"))
        rows = git(self.remote, "log", "--reverse", "--format=%an%x01%B%x00", f"{self.core0}..{got['head']}").split("\0")[:2]
        self.assertEqual([r.strip().splitlines()[0] for r in rows], ["Up\1One", "Up\1Two"])
        self.assertEqual([r.strip().splitlines()[-1] for r in rows], [f"Core-Contribution: {CONTRIBUTION}"] * 2)
        self.assertIn("Why: because", rows[0])

    def has(self, **over):
        mr = {"web_url": MR, "state": "opened", "source_branch": "store/55555555", "target_branch": "main", "source_project_id": 9, "target_project_id": 9,
              "description": f"Older words\n\nCore-Contribution: {OLDER}", **over}
        (self.bin / "fake-glab.json").write_text(json.dumps({"has": mr}))
        return mr

    def test_a_change_that_has_a_merge_request_goes_to_its_branch(self):
        theirs = self.core_commit("rust/app/old.rs", message=f"As it was\n\nCore-Contribution: {OLDER}", push=False)
        git(self.up, "push", "-q", "origin", f"{theirs}:refs/heads/store/55555555")
        self.has()
        job = self.contribution()
        job["contribution"]["mrUrl"] = MR
        got = self.do(job)
        self.assertEqual((got.get("error"), got["mrUrl"]), (None, MR))
        self.assertEqual(self.refs(), ["refs/heads/main", "refs/heads/store/55555555"])
        self.assertEqual(git(self.remote, "rev-parse", "store/55555555"), got["head"])
        calls = self.glab_calls()
        self.assertFalse([c for c in calls if "POST" in c["args"]])
        put = next(c for c in calls if "PUT" in c["args"])  # its last line has to name this contribution now
        self.assertTrue([a for a in put["args"] if a.endswith("/merge_requests/7")])
        self.assertEqual((put["body"]["title"], put["body"]["description"].splitlines()[-1]), ("Faster diffs", f"Core-Contribution: {CONTRIBUTION}"))

    def test_no_other_merge_request_gets_a_push(self):
        job = self.contribution()
        job["contribution"]["mrUrl"] = MR
        git(self.up, "push", "-q", "origin", f"{self.core0}:refs/heads/store/55555555", f"{self.core0}:refs/heads/someones")
        before = git(self.remote, "for-each-ref")
        for what, mr, saying in (("someone's own branch", {"source_branch": "someones"}, "isn't one a box opened"), ("main", {"source_branch": "main"}, "isn't one a box opened"),
                                 ("a branch that only starts like one", {"source_branch": "store/55555555/x"}, "isn't one a box opened"),
                                 ("a fork", {"source_project_id": 8}, "isn't one a box opened"), ("another target", {"target_branch": "release"}, "isn't one a box opened"),
                                 ("a merged one", {"state": "merged"}, "is merged"), ("a closed one", {"state": "closed"}, "is closed"),
                                 ("another number", {"web_url": MR + "1"}, "doesn't know"), ("a branch no box made", {}, "isn't this contribution's"),
                                 ("a branch that is gone", {"source_branch": "store/66666666"}, "is gone")):
            with self.subTest(what):
                self.has(**mr)
                self.assertIn(saying, self.do(job)["error"])
                self.assertEqual(git(self.remote, "for-each-ref"), before)
        for bad in ("https://evil.example/x/-/merge_requests/7", MR + "/../8", 7):
            with self.subTest(bad):
                self.assertIn("This box refuses it", self.do({**job, "contribution": {**job["contribution"], "mrUrl": bad}})["error"])

    def test_the_bundle_has_to_be_the_one_that_was_reviewed(self):
        job = self.contribution()
        for what, bad, saying in (("another checksum", {**job, "bundle": {**job["bundle"], "sha256": "0" * 64}}, "checksum differs"),
                                  ("another head", {**job, "contribution": {**job["contribution"], "head": self.core0, "commitShas": [self.core0]}}, "another commit")):
            with self.subTest(what):
                self.assertIn(saying, self.do(bad)["error"])
        head = job["contribution"]["head"]
        two = self.contribution({"rust/app/more.rs": "// more\n"}, "More", onto=head)  # a commit nobody saw goes along
        self.assertIn("other commits than the ones that were reviewed", self.do(two)["error"])
        self.assertEqual((self.refs(), self.glab_calls()), (["refs/heads/main"], []))

    def test_jobs_that_make_no_sense_are_refused(self):
        job = self.contribution()
        c = job["contribution"]
        for what, bad in {"no contribution": {**job, "contribution": None}, "no bundle": {**job, "bundle": None},
                          "a bundle elsewhere": {**job, "bundle": {**job["bundle"], "url": "https://evil.example/b"}},
                          "a path for an id": {**job, "bundle": {**job["bundle"], "url": "/api/box/bundle/../../x"}},
                          "an id that is a ref": {**job, "contribution": {**c, "id": "main"}}, "a short sha": {**job, "contribution": {**c, "commitShas": [c["head"][:9]]}},
                          "no base": {**job, "core": {}}, "paths outside": {**job, "contribution": {**c, "includePaths": ["../x"]}},
                          "a path that is a pattern": {**job, "contribution": {**c, "includePaths": [":!x"]}}, "another kind": {**job, "kind": "core_land"}}.items():
            with self.subTest(what):
                self.store.calls.clear()
                self.assertIn("This box refuses it", self.do(bad)["error"])
                self.assertFalse([x for x in self.store.calls if x["path"].startswith("/api/box/bundle")])
        self.assertEqual(self.refs(), ["refs/heads/main"])

    def test_a_bundle_url_never_gets_the_token_elsewhere(self):
        job = self.contribution()
        job["bundle"]["url"] = f"https://evil.example/api/box/bundle/{BUNDLE_ID}"  # only its id counts: the store is this box's own
        self.assertEqual(self.do(job)["mrUrl"], MR)

    def test_only_a_contributions_own_branch_is_ever_pushed(self):
        for bad in ("main", "", None, "33333333", CONTRIBUTION + "/x", "../../heads/main"):
            with self.subTest(bad), self.assertRaises(sc.Refused):
                core_changes.push_branch(self.box, self.repo, self.core0, bad)
        git(self.up, "push", "-q", "origin", f"{self.core0}:refs/heads/store/33333333")  # a branch of that name that isn't ours
        self.assertIn("isn't this contribution's", self.do(self.contribution())["error"])
        self.assertEqual(git(self.remote, "rev-parse", "store/33333333"), self.core0)

    def test_someone_who_may_not_approve_opens_nothing(self):
        self.store.answers["core_status"] = {"maintainer": False}
        self.assertIn("may not approve", self.do(self.contribution())["error"])
        self.assertEqual(self.refs(), ["refs/heads/main"])

    def test_a_commit_can_not_say_it_is_another_contribution(self):
        job = self.contribution(message=f"Faster diffs\n\nCore-Contribution: {JOB}")
        self.assertIn("Core-Contribution line of its own", self.do(job)["error"])

    def test_the_description_runs_no_gitlab_commands(self):
        job = self.contribution()
        job["contribution"].update(summary="/merge", description=f"fine\n /approve\nCore-Contribution: {JOB}")
        self.do(job)
        lines = self.glab_calls()[-1]["body"]["description"].splitlines()
        self.assertFalse([l for l in lines if l.lstrip().startswith("/")])
        self.assertEqual([l for l in lines if "Core-Contribution" in l], [f"Core-Contribution: {CONTRIBUTION}"])

    def test_only_the_paths_that_belong_to_core(self):
        job = self.contribution({"rust/app/diff.rs": "// fast\n", "rust/ext/x/lib.rs": "// not core\n"})
        job["contribution"]["includePaths"] = ["rust/app"]
        got = self.do(job)
        self.assertEqual(git(self.remote, "diff", "--name-only", self.core0, got["head"]), "rust/app/diff.rs")

    def test_one_that_no_longer_applies(self):
        self.core_commit("rust/app/lib.rs", "// theirs\n")
        got = self.do(self.contribution({"rust/app/lib.rs": "// mine\n"}))
        self.assertIn("does not apply on a.box core", got["error"])
        self.assertEqual(self.refs(), ["refs/heads/main"])
        self.assertEqual(git(self.repo, "worktree", "list").count("\n"), 0)

    def test_no_login_in_what_the_store_hears(self):
        (self.bin / "fake-glab.json").write_text(json.dumps({"error": "POST https://bot:glpat-" + "a1B2" * 6 + "@gitlab.com/x: 403 glpat-" + "c3D4" * 6}))
        said = self.do(self.contribution())["error"]
        self.assertIn("403", said)
        self.assertNotIn("glpat", said)
        self.assertNotIn("a1B2", json.dumps([c["args"] for c in self.glab_calls()]))

    def test_a_hook_in_the_change_never_runs(self):
        git(self.repo, "config", "core.hooksPath", ".hooks")
        hook = f"#!/bin/sh\ntouch {self.tmp}/ran\n"
        git(self.up, "checkout", "-q", "--detach", self.core0)
        for n in ("pre-commit", "post-commit", "commit-msg", "pre-push", "post-checkout"):
            script(self.up / ".hooks" / n, hook)
        self.assertEqual(self.do(self.contribution())["mrUrl"], MR)
        self.assertFalse((self.tmp / "ran").exists())


class RefusedReportTests(JobCase):
    """The store may refuse a job's report: its owner lost the permission after the box took it."""

    def test_nothing_is_sent_or_pushed_again(self):
        self.store.answers["report_core_job"] = (403, {"error": "You may not approve core changes any more"})
        self.box.runs.mkdir(parents=True, exist_ok=True)
        sc.write_json(self.box.runs / "core-status.json", {"at": time.time(), "maintainer": True})
        f, err, out = self.tmp / "job.json", io.StringIO(), io.StringIO()
        f.write_text(json.dumps(self.contribution()))
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err), mock.patch.object(core_changes, "push_branch", side_effect=core_changes.push_branch) as push:
            code = core_changes.cmd_core_job(self.box, sc.Store(self.box), mock.Mock(file=str(f)))
        self.assertEqual((code, push.call_count, len(self.body("report_core_job"))), (1, 1, 1))
        self.assertIn("You may not approve core changes any more", err.getvalue())
        self.assertIn("The branch stays in core's repo", err.getvalue())
        kept = json.loads((self.box.runs / f"core-job-{JOB[:8]}/result.json").read_text())
        self.assertEqual((kept["mrUrl"], kept["notTaken"]), (MR, "You may not approve core changes any more"))
        self.assertFalse((self.box.runs / "core-status.json").exists())

    def test_a_store_that_is_away_is_asked_again(self):
        answers = [(502, {"error": "bad gateway"}), {"ok": True}]
        self.store.answers["report_core_job"] = lambda b: answers.pop(0)
        with mock.patch.object(core_changes.time, "sleep"), contextlib.redirect_stderr(io.StringIO()):
            self.assertTrue(core_changes.report_job(self.box, sc.Store(self.box), {"id": JOB}, {"error": "x"}))
        self.assertEqual(len(self.body("report_core_job")), 2)

    def test_a_bundle_it_may_not_have_any_more_pushes_nothing(self):
        job = self.contribution()
        self.store.files.clear()
        self.do(job)
        self.assertEqual(self.refs(), ["refs/heads/main"])


class PollTests(JobCase):
    def setUp(self):
        super().setUp()
        self.store.answers.update({"undo_requested": {"order": None}, "next_apply": {"order": None}, "claim": {"order": None}, "next_core_job": {"job": None},
                                   "report_core_main": {"ok": True}})

    def poll(self):
        with mock.patch.object(sc, "spawn_detached", return_value=4242) as spawn:
            r = sc.next_work(self.box, sc.Store(self.box))
        return r, spawn

    def test_an_idle_box_takes_a_core_job(self):
        self.store.answers["next_core_job"] = {"job": self.contribution()}
        r, spawn = self.poll()
        self.assertEqual((r["started"], r["kind"]), ("core-job", "open_mr"))
        argv = spawn.call_args[0][0]
        self.assertEqual(argv[-2], "core-job")
        self.assertEqual(json.loads(Path(argv[-1]).read_text())["id"], JOB)
        self.assertNotIn("abx_boxtoken", json.dumps(argv))

    def test_an_order_goes_first(self):
        self.store.answers.update(claim={"order": self.order(), "kind": "checkout"}, next_core_job={"job": self.contribution()})
        self.assertEqual(self.poll()[0]["started"], "run")
        self.assertNotIn("box/next_core_job", self.store.ops())

    def test_a_box_that_can_not_do_them_never_asks(self):
        (self.bin / "glab").unlink()
        with mock.patch.dict(os.environ, {"ABOX_RUNNER_CAPS": "cargo_check"}), mock.patch.object(core_changes, "tool_path", return_value=str(self.bin)):
            self.poll()
        self.assertNotIn("box/next_core_job", self.store.ops())

    def test_no_check_is_taken_while_the_display_is_off(self):
        self.store.answers["next_core_job"] = {"job": {**self.contribution(), "kind": "check"}}
        with mock.patch.object(sc, "display_off", return_value="off"):
            self.assertIsNone(self.poll()[0]["started"])
        self.assertEqual(self.body("release_core_job"), [{"jobId": JOB}])

    def test_a_job_that_makes_no_sense_is_answered(self):
        self.store.answers["next_core_job"] = {"job": {"id": JOB, "kind": "check", "core": {"baseSha": "main"}}}
        self.assertIsNone(self.poll()[0]["started"])
        self.assertIn("This box refuses it", self.body("report_core_job")[0]["error"])

    def test_a_maintainers_box_tells_the_store_core_moved(self):
        self.poll()
        first = self.body("report_core_main")
        self.assertEqual([c["sha"] for c in first[0]["commits"]], [self.core0])
        self.assertNotIn("previousSha", first[0])
        a, b = self.core_commit("a.md", message=f"One\n\nCore-Contribution: {CONTRIBUTION}"), self.core_commit("b.md", message="Two")
        self.poll()
        self.assertEqual(len(self.body("report_core_main")), 1)  # every ten minutes, not every poll
        (self.box.runs / "core-fetch.json").unlink()
        self.poll()
        got = self.body("report_core_main")[-1]
        self.assertEqual((got["sha"], got["previousSha"], [c["sha"] for c in got["commits"]]), (b, self.core0, [a, b]))
        self.assertEqual([c["parents"] for c in got["commits"]], [[self.core0], [a]])
        self.assertEqual(got["commits"][0]["authorName"], git(self.remote, "log", "-1", "--format=%an", a))
        self.assertTrue(got["commits"][0]["message"].endswith(f"Core-Contribution: {CONTRIBUTION}"))
        (self.box.runs / "core-fetch.json").unlink()
        self.poll()
        self.assertEqual(len(self.body("report_core_main")), 2)

    def test_the_check_of_a_core_that_just_landed_is_taken_at_once(self):
        """The store sends no core out without it, and nobody is there to ask for it."""
        def job(_):
            main = self.body("report_core_main")
            return {"job": {"id": JOB, "kind": "check", "contribution": None, "core": {"baseSha": self.core0, "headSha": main[-1]["sha"]}} if main else None}
        self.store.answers["next_core_job"] = job
        new = self.core_commit("a.md")
        r, spawn = self.poll()
        self.assertEqual((r["started"], r["kind"]), ("core-job", "check"))
        self.assertEqual(json.loads(Path(spawn.call_args[0][0][-1]).read_text())["core"], {"baseSha": self.core0, "headSha": new})

    def test_no_one_elses_does(self):
        self.store.answers["core_status"] = {"maintainer": False}
        self.poll()
        self.assertEqual(self.body("report_core_main"), [])

    def test_an_older_store_is_no_trouble(self):
        self.store.answers.update(core_status=(404, {"error": "Unknown action"}), next_core_job=(404, {"error": "Unknown action"}))
        with contextlib.redirect_stderr(io.StringIO()):
            r, _ = self.poll()
        self.assertEqual(r["reason"], "no queued orders")

    def test_a_check_gives_way_to_an_order(self):
        p = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)", " core-job "], start_new_session=True)
        self.addCleanup(p.kill)
        self.box.runs.mkdir(parents=True, exist_ok=True)
        sc.write_json(self.box.runs / "spawned.json", {"pid": p.pid, "order": "core-job-x", "kind": "core_check", "jobId": JOB, "gives_way": "core-job"})
        with mock.patch.object(sc, "sh", side_effect=lambda cmd, **k: (0, "python3 store-checkout core-job x") if cmd[0] == "ps" else real_sh(cmd, **k)):
            self.assertEqual(sc.give_way(self.box, sc.Store(self.box)), "core-job-x")
        self.assertIsNotNone(p.wait(10))
        self.assertEqual(self.body("release_core_job"), [{"jobId": JOB}])


class CheckTests(JobCase):
    """The build and the test instance are made up (they need a Mac); the commits, the bundle and the report are real."""

    def check(self, job, build=lambda side: (True, ""), head=None, base_=None, off=False):
        looks = {"base": {"opened": True, "why": "", "capabilities": ["theme:light"], "problems": ["old one"], "shot": None, **(base_ or {})},
                 "head": {"opened": True, "why": "", "capabilities": ["theme:light", "diff:fast"], "problems": ["old one"], "shot": None, **(head or {})}}
        self.trees, self.built = {}, []

        def look(side):
            self.trees[side.dir.name.rpartition("-")[2]] = git(side.worktree, "rev-parse", "HEAD")
            return looks[side.dir.name.rpartition("-")[2]]
        with mock.patch.object(sc, "build", side_effect=lambda side: self.built.append(side.dir.name) or build(side)), mock.patch.object(core_changes, "look_at", side_effect=look), \
                mock.patch.object(sc, "watch_display", return_value=lambda: off), mock.patch.object(sc, "clean_build_folders"):
            return self.do({**job, "kind": "check"})

    def test_a_change_is_checked_on_the_current_core(self):
        newer = self.core_commit("docs.md", "x\n")
        job = self.contribution()
        job["core"]["baseSha"] = newer
        got = self.check(job)["check"]
        self.assertEqual((got["status"], got["base"]), ("passed", newer))
        self.assertEqual(self.trees, {"base": newer, "head": got["head"]})
        self.assertNotEqual(got["head"], job["contribution"]["head"])  # it went on a newer core than it was made on
        self.assertEqual(got["capabilities"], {"base": ["theme:light"], "head": ["theme:light", "diff:fast"]})
        self.assertEqual([c["id"] for c in got["checks"]], ["core-opens", "core-capabilities"])
        self.assertNotIn("bench", got)  # not measured, so not claimed
        self.assertNotIn("templates", got)
        self.assertEqual(git(self.repo, "worktree", "list").count("\n"), 0)

    def test_a_new_core_is_checked(self):
        new = self.core_commit("docs.md", "x\n")
        got = self.check({"id": JOB, "contribution": None, "core": {"baseSha": self.core0, "headSha": new}, "bundle": None})["check"]
        self.assertEqual((got["base"], got["head"], got["status"]), (self.core0, new, "passed"))
        got = self.check({"id": JOB, "contribution": None, "core": {"baseSha": self.core0, "headSha": "f" * 40}, "bundle": None})
        self.assertIn("isn't on a.box core's main", got["error"])

    def test_the_first_core_is_its_own_base(self):
        job = {"id": JOB, "contribution": None, "core": {"baseSha": self.core0, "headSha": self.core0}, "bundle": None}
        got = self.check(job, head={"problems": []})["check"]
        self.assertEqual((got["base"], got["head"], got["status"], self.built), (self.core0, self.core0, "passed", ["core-check-head"]))
        self.assertEqual(got["capabilities"]["base"], got["capabilities"]["head"])
        got = self.check(job)["check"]  # no older build to blame a problem on
        self.assertEqual((got["status"], got["checks"][0]["note"]), ("failed", "old one"))

    def test_a_pass_has_both_checks_and_what_it_can_do(self):
        got = self.check(self.contribution(), head={"capabilities": []})["check"]
        self.assertEqual((got["status"], [c["passed"] for c in got["checks"]]), ("failed", [True, False]))

    def test_what_fails_it(self):
        job = self.contribution()
        got = self.check(job, build=lambda side: (not side.dir.name.endswith("head"), "error: expected `;`"))["check"]
        self.assertEqual((got["status"], got["checks"][0]["passed"]), ("failed", False))
        self.assertIn("expected `;`", got["message"])
        got = self.check(job, head={"problems": ["old one", "script x panicked"]})["check"]
        self.assertEqual((got["status"], got["checks"][0]["note"]), ("failed", "script x panicked"))
        got = self.check(job, head={"opened": False, "why": "exited with 101"})["check"]
        self.assertIn("exited with 101", got["checks"][0]["note"])
        self.core_commit("rust/app/lib.rs", "// theirs\n")
        job = self.contribution({"rust/app/lib.rs": "// mine\n"})
        job["core"]["baseSha"] = git(self.remote, "rev-parse", "main")
        got = self.check(job)["check"]
        self.assertEqual((got["status"], got["checks"]), ("failed", []))
        self.assertIn("doesn't go on the current a.box core", got["message"])

    def test_a_slow_start_is_not_a_failed_one(self):
        """A real a.box on a busy machine took 15 seconds to its first frame, and has its capabilities in inspect.json before that."""
        side = core_changes.check_side(self.box, self.repo, "head")
        side.test_dir.mkdir(parents=True)
        f, caps = side.test_dir / "inspect.json", ["theme:light"]
        f.write_text(json.dumps({"capabilities": caps, "layout": []}))
        naps = []

        def nap(secs):
            naps.append(secs)
            if len(naps) == 20:
                f.write_text(json.dumps({"capabilities": caps, "layout": [{"id": "brand"}]}))
        for alive, opened in ((True, True), (False, False)):
            naps.clear()
            f.write_text(json.dumps({"capabilities": caps, "layout": []}))
            with self.subTest(alive=alive), mock.patch.object(sc, "start_instance", return_value=(4242, "")), mock.patch.object(sc, "stop_instance") as stop, \
                    mock.patch.object(sc, "prep_test_settings"), mock.patch.object(sc, "abx"), mock.patch.object(sc, "alive", return_value=alive), \
                    mock.patch.object(core_changes, "time", mock.Mock(time=time.time, sleep=nap)):
                out = core_changes.look_at(side)
            self.assertEqual((out["opened"], out["capabilities"]), (opened, caps))
            stop.assert_called_once()

    def test_a_capability_that_is_gone_is_for_the_store_to_judge(self):
        got = self.check(self.contribution(), head={"capabilities": ["diff:fast"]})["check"]
        self.assertEqual((got["status"], got["capabilities"]["head"]), ("passed", ["diff:fast"]))
        self.assertIn("gone: theme:light", got["checks"][1]["note"])

    def test_nothing_is_proven_when_core_itself_fails_or_the_display_goes_off(self):
        self.assertIn("itself does not build", self.check(self.contribution(), build=lambda side: (side.dir.name.endswith("head"), "x"))["error"])
        self.assertIn("itself does not open", self.check(self.contribution(), base_={"opened": False})["error"])
        self.store.calls.clear()
        self.assertIsNone(self.check(self.contribution(), off=True))
        self.assertEqual(self.body("release_core_job"), [{"jobId": JOB}])


class SentTemplatesTests(JobCase):
    def test_what_is_not_run_says_why(self):
        code = {**STICKY, "slug": "code", "install": {**STICKY["install"], "pieces": [{"kind": "commits", "repoUrl": "https://gitlab.com/x/y.git", "commitShas": ["a" * 40]}]}}
        bad = {**STICKY, "slug": "bad", "install": {**STICKY["install"], "pieces": [{"kind": "settings_merge", "value": {"layers": ["x"]}}]}}
        bare = {**STICKY, "slug": "bare", "install": {}}
        got = {t["slug"]: t for t in self.ran([code, bad, bare, STICKY])}
        self.assertEqual({t["status"] for t in got.values()}, {"not_run"})
        self.assertIn("a build of its own", got["code"]["note"])
        self.assertIn("This box refuses part of it", got["bad"]["note"])
        self.assertEqual(got["sticky"]["note"], "Connect an agent")

    def test_a_list_it_cannot_read_is_refused(self):
        for t in ("x", [{**STICKY, "slug": "../x"}], [{**STICKY, "itemType": "fork"}], [{**STICKY, "revision": ""}], [None], [STICKY] * 51):
            with self.assertRaises(sc.Refused):
                core_changes.sent(t)

    def ran(self, templates):
        with mock.patch.object(sc, "connected_agent", return_value=None):
            return sc.store_templates.run_all(self.box, core_changes.sent(templates), self.core0, self.tmp / "no-build")


class RealCoreTests(core_base.RealCoreTests):
    """A change sent with this checkout's own bin/core."""

    def setUp(self):
        super().setUp()
        store_layers.turn_on(self.settings, "store-tools")

    def test_a_contribution_takes_only_core(self):
        git(self.repo, "checkout", "-q", "-b", "idea", "core/main")
        for n, text in (("rust/app/diff.rs", "// fast\n"), ("rust/ext/mine/lib.rs", "// private\n"), ("packages/mine/settings.jsonc", "{}\n"), ("mine.txt", "x\n")):
            (self.repo / n).parent.mkdir(parents=True, exist_ok=True)
            (self.repo / n).write_text(text)
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "Faster diffs, and more")
        out = io.StringIO()
        with mock.patch.object(sys, "argv", ["store-checkout", "--repo", str(self.repo), "--settings-dir", str(self.settings), "contribute", "--branch", "idea", "--dry-run"]), \
                contextlib.redirect_stdout(out):
            self.assertIn(sc.main(), (0, None))
        sent = json.loads(out.getvalue())["contribution"]
        self.assertEqual(sent["paths"], ["rust/app/diff.rs"])
        self.assertNotIn("private", out.getvalue())
        (self.repo / "rust/app/a\u202esr.b").write_text("x\n")  # shows as ab.rs
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "More")
        with mock.patch.object(sys, "argv", ["store-checkout", "--repo", str(self.repo), "--settings-dir", str(self.settings), "contribute", "--branch", "idea", "--dry-run"]), \
                contextlib.redirect_stderr(io.StringIO()) as err, self.assertRaises(SystemExit):
            sc.main()
        self.assertIn("a file name in it can't be shown", err.getvalue())


for name in [n for n in dir(RealCoreTests) if n.startswith("test") and n not in vars(RealCoreTests)]:
    setattr(RealCoreTests, name, None)  # core's own tests run there


if __name__ == "__main__":
    unittest.main()
