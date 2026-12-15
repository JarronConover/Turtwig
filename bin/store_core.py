"""store-checkout's side of a.box core: which core this box is on, core updates and moving a fork onto core as store orders,
changes sent to core, and the store's core jobs (checks, and the merge request of an approved change).

The work inside the checkout is bin/core's; this only calls it. What comes from the store is untrusted here as everywhere in
store-checkout: an order names a commit, and what it is gets fetched from the box's own core remote.

store-checkout hands over its names with `bind`, so nothing here is a second copy of them (and a test that replaces one there
replaces it here)."""
import base64
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import urllib.request
from pathlib import Path

SLUG = "abox-core"
PROJECT = "redo/redoapp/internal/ade/core"
MR_URL_RE = re.compile(rf"https://gitlab\.com/{re.escape(PROJECT)}/-/merge_requests/[1-9][0-9]{{0,8}}")
FULL_SHA_RE = re.compile(r"[0-9a-f]{40}")
UUID_RE = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
CAPABILITY_RE = re.compile(r"[^\s\x00-\x1f]{1,200}")
UNREADABLE_RE = re.compile(r"[\x00-\x1f\x7f‎‏‪-‮⁦-⁩]")  # control characters, and those that turn text around
CONTRIBUTION_TRAILER = "Core-Contribution"
BUNDLE_MAX = 8 * 1024 * 1024
OPEN_STATUSES = ("draft", "checking", "needs_review", "blocked", "approved")


class _Names:
    """store-checkout's own names, looked up when they are used."""

    def __init__(self):
        self.__dict__["names"] = {}

    def __getattr__(self, name):
        try:
            return self.__dict__["names"][name]
        except KeyError:
            raise AttributeError(f"store-checkout has no {name}") from None


sc = _Names()


def bind(names):
    sc.__dict__["names"] = names


class CoreError(Exception):
    """Something about core that can't be done, in words for the person (`code`: bin/core's own, when it said one)."""

    def __init__(self, message, code=None):
        super().__init__(message)
        self.code = code


# ---------------------------------------------------------------- git, and the box's own core remote

def full_sha(v, what="a commit"):
    if not isinstance(v, str) or not FULL_SHA_RE.fullmatch(v):
        raise sc.Refused(f"{sc.clean_text(v, 80)!r} is not {what}: a full 40 character sha")
    return v


def uuid(v, what):
    if not isinstance(v, str) or not UUID_RE.fullmatch(v):
        raise sc.Refused(f"{sc.clean_text(v, 80)!r} is not {what}")
    return v


def scrub(text, n=400):
    """Text from git or glab as it may be shown: no login out of a URL, and nothing that looks like a token."""
    text = re.sub(r"(\w+://)[^/@\s]+@", r"\1", str(text or ""))
    return sc.clean_text(sc.SECRET_TEXT_RE.sub("(hidden)", text), n)


def last_line(out, n=300):
    return scrub((str(out or "").strip().splitlines() or ["no output"])[-1], n)


def core_remote(box):
    """The box's own git remote for core: the one its owner named (`git config abox.coreRemote`), else `core`, else the one
    that leads to the core project. None on a box that has none."""
    remotes = sc.git(box.repo, "remote")[1].split()
    named = sc.git(box.repo, "config", "--get", "abox.coreRemote")[1].strip()
    if named:
        return named if named in remotes else None
    if "core" in remotes:
        return "core"
    return next((r for r in remotes if sc.repo_name(sc.git(box.repo, "remote", "get-url", "--", r)[1].strip()) == f"gitlab.com/{PROJECT}"), None)


def main_ref(remote):
    return f"refs/remotes/{remote}/main"


def core_main(box):
    """The newest commit of core `main` this box has fetched, or None."""
    remote = core_remote(box)
    code, out = sc.git(box.repo, "rev-parse", "--verify", "-q", f"{main_ref(remote)}^{{commit}}") if remote else (1, "")
    return out.strip() if code == 0 and FULL_SHA_RE.fullmatch(out.strip()) else None


def fetch_core(box):
    """Fetches core `main` from the box's own core remote, and returns its newest commit."""
    remote = core_remote(box)
    if not remote:
        raise CoreError("this box has no git remote for a.box core (`git remote add core URL` in its a.box checkout)")
    code, out = sc.git(box.repo, "fetch", "-q", "--no-tags", "--no-recurse-submodules", remote, f"+refs/heads/main:{main_ref(remote)}", timeout=900)
    sha = core_main(box)
    if code or not sha:
        raise CoreError(f"could not fetch a.box core from this box's `{remote}` remote ({last_line(out)})")
    return sha


def is_ancestor(repo, old, new):
    return sc.git(repo, "merge-base", "--is-ancestor", "--end-of-options", old, new)[0] == 0


def on_core_main(box, sha):
    """Whether a commit is on core `main` as this box last fetched it."""
    main = core_main(box)
    return bool(main) and sc.git(box.repo, "cat-file", "-e", f"{sha}^{{commit}}")[0] == 0 and is_ancestor(box.repo, sha, main)


def committed_at(repo, sha):
    code, out = sc.git(repo, "show", "-s", "--format=%cI", "--end-of-options", sha)
    return out.strip() if code == 0 and re.fullmatch(r"\d{4}-\d\d-\d\dT[\d:]{8}(Z|[+-]\d\d:\d\d)", out.strip()) else None


def paths_between(repo, old, new):
    code, out = sc.git(repo, "diff", "--name-only", "--no-renames", "-z", "--end-of-options", old, new, "--")
    return [p for p in out.split("\0") if p] if code == 0 else []


# ---------------------------------------------------------------- bin/core

def core_bin(box):
    return box.repo / "bin/core"


def core(box, *args, run=None, timeout=3 * 3600, cwd=None):
    """One bin/core command's JSON answer. What it says on stderr as it works goes to the run's log, never to the store."""
    if not core_bin(box).exists():
        raise CoreError("this a.box has no bin/core yet; update it first")
    log = open(run.dir / "core.log", "a") if run else subprocess.DEVNULL
    try:
        p = subprocess.run([str(core_bin(box)), *args, "--json"], cwd=str(cwd or box.repo), stdout=subprocess.PIPE, stderr=log, stdin=subprocess.DEVNULL,
                           text=True, timeout=timeout, env={**os.environ, "AGENT_BOX_SETTINGS_DIR": str(box.settings)})
    except subprocess.TimeoutExpired:
        raise CoreError(f"`core {args[0]}` took longer than {timeout // 60} minutes") from None
    except OSError as e:
        raise CoreError(f"`core {args[0]}` could not start: {e}") from None
    finally:
        if run:
            log.close()
    try:
        got = json.loads(p.stdout)
    except ValueError:
        got = None
    if not isinstance(got, dict):
        raise CoreError(f"`core {args[0]}` gave no answer (exit {p.returncode})" + (f"; see core.log in {run.dir.name} of your store-checkouts" if run else ""))
    if got.get("error") or (p.returncode and "status" not in got):
        raise CoreError(scrub(said(got) or got.get("error") or f"`core {args[0]}` failed (exit {p.returncode})", 600), code=got.get("error"))
    return got


def said(got):
    """bin/core's own words for what happened, without the paths and commands that are only for someone at this machine."""
    text = str(got.get("message") or got.get("text") or "").split("\n")[0]
    return re.sub(r"\s*(Nothing was changed\b.*|To settle it:.*|Details: .*)$", "", text, flags=re.S).replace(str(Path.home()), "~").strip()


def change_box(box, run, paths, doing, *cmd, args, undo=None):
    """A bin/core command that changes the box, at a quiet moment. It takes the box's lock itself, so this waits for the lock and
    lets go of it; something that comes in between is waited for again. `undo` is recorded just before: until then an order the
    store took back still stops here (Run.set)."""
    relaunch = ["--no-relaunch"] if args.no_relaunch else []
    undoing = doing[0] == "undoing"
    for left in (4, 3, 2, 1, 0):
        sc.wait_for_box(run, paths, "adopted" if undoing else "adopting", local=undoing).close()
        run.set(*doing, local=undoing)
        if undo:
            run.save("undo.json", undo)
        try:
            return core(box, *cmd, *relaunch, run=run)
        except CoreError as e:
            if not left or e.code not in ("busy", "in_the_way", "uncommitted"):
                raise
            if undo:
                drop_undo(run)


def status(box):
    """`core status`, or None on an a.box without it."""
    try:
        return core(box, "status", timeout=120)
    except CoreError:
        return None


# ---------------------------------------------------------------- what the box reports (store-contract.md sections 1 and 8)

def source_capabilities(repo, at, only=None):
    """The capabilities a commit's code declares: core's table and those of the extensions it compiles in (`only`: just these
    extensions). Read from source, so a build for another platform may leave some out."""
    def show(path):
        code, out = sc.git(repo, "show", "--end-of-options", f"{at}:{path}")
        return out if code == 0 else ""

    out = []
    if only is None:
        table = re.search(r"pub const CAPABILITIES:[^=]*=\s*&\[(.*?)\n\];", show("rust/app/src/ui/inspect.rs"), re.S)
        out += re.findall(r'^\s*\(\s*"([^"\s]+)"\s*,', table.group(1), re.M) if table else []
    for name, path in extensions_at(show("rust/extensions.toml")).items() if only is None else [(n, f"ext/{n}") for n in only]:
        for f in sc.git(repo, "ls-tree", "-r", "--name-only", "--end-of-options", at, f"rust/{path}/")[1].splitlines():
            if f.endswith(".rs"):
                body = re.search(r"fn capabilities\(&self\)[^{]*\{(.*?)\n    \}", show(f), re.S)
                out += re.findall(r'\(\s*"([^"\s]+:[^"\s]+)"\s*,', body.group(1)) if body else []
    return sorted({c for c in out if CAPABILITY_RE.fullmatch(c)})


def extensions_at(text):
    """The `[extensions]` table of rust/extensions.toml: name -> its folder under rust/."""
    part = re.search(r"^\[extensions\]\s*$(.*?)(?=^\[|\Z)", text, re.S | re.M)
    return dict(re.findall(r'^\s*([a-z][a-z0-9_-]*)\s*=\s*"([A-Za-z0-9_./-]+)"', part.group(1), re.M)) if part else {}


def names_list(v):
    return [c for c in v if isinstance(c, str) and CAPABILITY_RE.fullmatch(c)] if isinstance(v, list) else []


def can_open_merge_requests(box):
    """Whether this machine can push a branch to core and open a merge request there: `glab`, signed in. Asked every 10 minutes."""
    glab = shutil.which("glab", path=tool_path())
    if not glab or not core_remote(box):
        return False
    f = box.runs / "core-glab.json"
    last = sc.read_json_file(f) or {}
    if time.time() - last.get("at", 0) < 600:
        return bool(last.get("ok"))
    ok = sc.sh([glab, "auth", "status", "--hostname", "gitlab.com"], timeout=30, env=glab_env())[0] == 0
    sc.write_json(f, {"at": time.time(), "ok": ok})
    return ok


def on_core(box, sha):
    """Whether a box that has core commit `sha` is on core. Core's history starts with a.box's, so a fork from before has some of
    it too; only core itself has bin/core."""
    return isinstance(sha, str) and bool(FULL_SHA_RE.fullmatch(sha)) and sc.git(box.repo, "cat-file", "-e", f"{sha}:bin/core")[0] == 0


def facts(box):
    """(`facts.core` or None, the `runner:*` capabilities for core) of this box: only what it can really do now."""
    caps, can = {"runner:pieces:include-paths"}, set(sc.capabilities(box.repo))
    st, remote = status(box), core_remote(box)
    if not st or not remote:
        return None, caps
    builds = {"build_abox", "screenshots"} <= can  # it opens what it built, and the store takes that only from where one can be seen
    sha = st.get("coreSha")
    if not on_core(box, sha):  # a fork of its own: it can only move onto core
        return None, caps | ({"runner:core-move"} if builds else set())
    if builds:
        caps |= {"runner:core-update", "runner:core-check"}
    if can_open_merge_requests(box):
        caps.add("runner:core-mr")
    at = committed_at(box.repo, sha)
    return {"sha": sha, **({"committedAt": at} if at else {}), "restartPending": bool(st.get("restartPending"))}, caps


# ---------------------------------------------------------------- the `abox-core` order (sections 2 and 7)

def is_core_order(order):
    """Whether an order says anything about core: then it runs here, or is refused here, and never as a listing."""
    items = [i for i in order.get("items") or [] if isinstance(i, dict)]
    return sc.order_kind(order) == "move" or any(i.get("slug") == SLUG or i.get("core") is not None for i in items)


def core_item(order):
    """What a core order asks for, every value checked: {sha, capabilities}."""
    kind, items = sc.order_kind(order), order.get("items") or []
    if kind not in ("update", "move"):
        raise sc.Refused(f"a.box core only comes as an update or a move, not as {sc.clean_text(kind, 40)!r}")
    if len(items) != 1 or not isinstance(items[0], dict):
        raise sc.Refused("a.box core has to be the only thing in its order")
    it = items[0]
    if it.get("itemType") != "engine_update" or it.get("slug") != SLUG or not isinstance(it.get("core"), dict):
        raise sc.Refused("only the a.box core listing can bring a core")
    sha = full_sha(it["core"].get("sha"), "a core version")
    install = it.get("install") or {}
    if not isinstance(install, dict) or install.get("pieces"):
        raise sc.Refused("a core update carries no pieces")
    for named in (it.get("revision"), install.get("revision"), it.get("commitSha")):
        if named not in (None, sha):
            raise sc.Refused("it names two different core versions")
    caps = it["core"].get("capabilities") or []
    if not isinstance(caps, list) or len(names_list(caps)) != len(caps) or len(caps) > 1000:
        raise sc.Refused("its list of capabilities can't be read")
    return {"sha": sha, "capabilities": caps}


UNCHANGED = "Nothing in your box changed."


def own_box(run):
    """Core only ever changes on the box the order is for, by that box's own runner."""
    return not run.order.get("runnerBase") and run.order.get("via") != "apply" and not (run.store and not run.store.token)


def check_notes(item, passed):
    return [{"item": SLUG, "id": cid, "passed": True, "note": note, "mediaIds": []} for cid, note in passed if cid in item]


def run_order(box, run, args):
    """The runner's half of a core order: build and check the new core with nothing in the box changed, then hand it over."""
    if not own_box(run):
        run.fail(f"a.box core is only changed by the box itself, and this runner isn't that box's own. {UNCHANGED}")
    if run.report.get("status") in ("adopted", "adopting", "undoing") and not args.force:
        sc.die(f"order {run.short} is {run.report['status']} here; undo it first")
    try:
        want = core_item(run.order)
    except sc.Refused as e:
        run.fail(f"This box refuses the core order: {e}. {UNCHANGED}")
    for k in ("verified", "checks", "undo", "pendingChecks", "conflictedPaths", "moved", "notRun"):
        run.report.pop(k, None)
    (run.dir / "undo.json").unlink(missing_ok=True)
    run.save("plan.json", {"summary": "", "items": []})
    run.set("applying", "Getting the new a.box core")
    try:
        fetch_core(box)
        if not on_core_main(box, want["sha"]):
            run.fail(f"{want['sha'][:12]} is not on a.box core's main, as this box's own core remote has it, so it isn't installed. {UNCHANGED}")
        if sc.order_automatic(run.order) and (status(box) or {}).get("held") == want["sha"]:
            run.fail(f"You undid this a.box core on this box, so it doesn't come back by itself. To have it anyway, press Update in the store. {UNCHANGED}")
        if sc.order_kind(run.order) == "move":
            prepare_move(box, run, want)
        else:
            prepare_update(box, run, want)
    except CoreError as e:
        run.fail(f"{str(e).rstrip('.')}. {UNCHANGED}")
    run.report["verified"] = True
    run.save("report.json", run.report)
    sc.hand_off(box, run, args)


def check_installed(box, run, new):
    """Runs the checks of the templates in this box on the core that is about to go in, and says how they did. One that fails
    stops an update nobody pressed a button for; a person's own goes in and says which, since Undo is there."""
    have = sc.store_templates.installed(box)
    if not have:
        return "No template in this box has checks to run again"
    side = sc.StackRun(box, sc.stack_worktree(box))
    side.short, side.dir = "core-update", box.runs / "core-update"  # where bin/core builds what it is about to put in
    binary = sc.target_dir(side) / "release/agent-box"
    if not binary.is_file() or sc.git(side.worktree, "rev-parse", "HEAD")[1].strip() != new:
        return "The checks of installed templates were not run again: there is no build of it to open here"
    got = sc.store_templates.run_all(box, have, new, binary, lambda n, of, title: run.set(
        "verifying", f"Checking that {title} still works on the new a.box core ({n} of {of})"))
    run.report["templates"] = got
    said = sc.store_templates.in_words(got)
    if any(t["status"] == "failed" for t in got) and sc.order_automatic(run.order):
        run.fail(f"This a.box core didn't go in by itself. {said}. {UNCHANGED} To have it anyway, press Update in the store.")
    return said


def prepare_update(box, run, want):
    before = box.core_sha()
    if is_ancestor(box.repo, want["sha"], before):
        run.fail(f"Your box already has a.box core {want['sha'][:12]}. {UNCHANGED}")
    run.set("verifying", "Merging a.box core into a copy of your box, building it and checking it", branch=None, baseCommitSha=before)
    r = core(box, "update", "--to", want["sha"], "--no-adopt", run=run)
    refuse_result(run, r, "ready")
    new = full_sha(r.get("newMainSha"), "the result of the core update")
    lost = [c for c in want["capabilities"] if c not in (names_list(r.get("capabilities")) or source_capabilities(box.repo, new))]
    if lost:
        run.fail(f"The new a.box core lacks what the store says it has ({', '.join(lost[:5])}). {UNCHANGED}")
    said = check_installed(box, run, new)
    run.report["coreReady"] = new
    built = "from the new build" if r.get("capabilities") else "from the new code"
    run.report["checks"] = check_notes(sc.listing_checks(run.order), [
        ("core-opens", "It built, and bin/core's own checks of the new build passed"),
        ("core-capabilities", f"All {len(want['capabilities'])} are there, read {built}. {said}"[:2000])])


def refuse_result(run, r, wanted):
    """Ends the run on any answer of `core update` but the wanted one, in words."""
    got = r.get("status")
    if got == wanted:
        return
    if got in ("conflict", "conflicts"):
        paths = [sc.clean_text(p.get("path") if isinstance(p, dict) else p, 300) for p in r.get("conflicts") or []][:50]
        run.report["conflictedPaths"] = paths
        run.fail(f"The new a.box core and your box changed the same code ({', '.join(paths[:4]) or 'see core.log'}). {UNCHANGED} "
                 "Settle it in your a.box checkout: `bin/core update` there shows how, or ask your agent.")
    why = {"build_failed": "The new a.box core does not build with your box's changes", "check_failed": "The new a.box core did not pass its checks on your box"}.get(
        got, f"The new a.box core could not be prepared ({sc.clean_text(got, 60)})")
    run.fail(f"{scrub(said(r), 600).rstrip('.') or why}. {UNCHANGED}")


def prepare_move(box, run, want):
    half = half_moved(box)
    if half:  # an earlier one; nothing can start before that is put back
        run.set("failed", half, code="halfway")
        sys.exit(2)
    run.set("verifying", "Sorting your box's own changes, and building a copy of it on a.box core", branch=None, baseCommitSha=box.core_sha())
    plan = core(box, "move", "plan", run=run)
    run.save("move-plan.json", plan)
    if plan.get("blockers"):
        run.fail(f"Your box can't move yet: {sc.clean_text(' '.join(map(str, plan['blockers'])), 600)} {UNCHANGED}")
    r = core(box, "move", "apply", run=run)
    refuse_result(run, r, "ready")
    run.save("move-apply.json", r)
    # bin/core moves onto the newest core, which has the one this order names in it, or is it
    to = (r.get("core") or {}).get("sha") if isinstance(r.get("core"), dict) else None
    run.report["moveTo"] = full_sha(to, "the core it moves onto")
    if not on_core_main(box, run.report["moveTo"]) or not is_ancestor(box.repo, want["sha"], run.report["moveTo"]):
        run.fail(f"The core it would move onto ({to[:12]}) does not have {want['sha'][:12]} in it. {UNCHANGED}")
    run.report["checks"] = check_notes(sc.listing_checks(run.order), [
        ("core-opens", "A copy of your box on a.box core built and opened"), ("core-capabilities", "It is that core's own build")])


def moved_report(rows):
    """`report.moved`: where each of the fork's changes went."""
    out = []
    for m in rows if isinstance(rows, list) else []:
        if not isinstance(m, dict) or m.get("to") not in ("core", "extension", "template", "kept") or not sc.clean_text(m.get("what")):
            continue
        ref = m.get("ref") if isinstance(m.get("ref"), dict) else {}
        if UUID_RE.fullmatch(str(ref.get("contributionId"))):
            ref = {"contributionId": ref["contributionId"]}
        elif UUID_RE.fullmatch(str(ref.get("draftId"))):  # what `publish_listing {draft: true}` answered
            ref = {"draftId": ref["draftId"]}
        elif ref.get("itemType") in ("feature", "engine_update") and sc.LISTING_SLUG_RE.match(str(ref.get("slug"))):
            ref = {"itemType": ref["itemType"], "slug": ref["slug"]}
        else:
            ref = None
        out.append({"what": sc.clean_text(m["what"], 200), "to": m["to"], **({"ref": ref} if ref else {}),
                    **({"note": sc.clean_text(m["note"], 400)} if m.get("note") else {})})
    return out[:200]


MOVE_KINDS = {"core": "core", "extension": "extension", "extensions": "extension", "template": "template", "package": "template", "packages": "template",
              "settings": "kept", "yours": "kept", "kept": "kept"}


def moved_from_plan(plan):
    """The same out of `core move plan`, when adopting doesn't say it itself."""
    rows = plan.get("items") or []
    return moved_report([{**m, "what": m.get("what") or m.get("title") or m.get("path"), "to": MOVE_KINDS.get(str(m.get("to") or m.get("kind")))}
                         for m in rows if isinstance(m, dict)])


def adopt_order(box, run, args):
    """Puts the prepared core in the box at a quiet moment, with an undo record."""
    if not own_box(run):
        run.fail(f"a.box core is only changed by the box itself, and this result came from another runner. {UNCHANGED}")
    rep = run.report
    if rep.get("status") == "adopted" or not rep.get("verified"):
        sc.die(f"order {run.short} is {rep.get('status') or 'not run'}; nothing to put in")
    try:
        want = core_item(run.order)
    except sc.Refused as e:
        run.fail(f"This box refuses the core order: {e}. {UNCHANGED}")
    move = sc.order_kind(run.order) == "move"
    pre, ready = box.core_sha(), rep.get("coreReady")
    sha = rep.get("moveTo") if move else want["sha"]
    if not move and is_ancestor(box.repo, sha, pre):
        run.fail(f"Your box already has a.box core {sha[:12]}. {UNCHANGED}")
    undo = {"mode": "core_move" if move else "core", "phase": "prepared", "previousMainSha": pre, "coreSha": sha, "repoPath": str(box.repo),
            "settingsDir": str(box.settings), "revisions": {SLUG: sha}, "adoptedAt": sc.now()}
    doing = ("adopting", "Moving your box onto a.box core" if move else "Putting the new a.box core in your box")
    try:
        r = change_box(box, run, paths_between(box.repo, pre, ready) if ready else [], doing,
                       *(["move", "adopt"] if move else ["update", "--to", sha]), args=args, undo=undo)
    except CoreError as e:
        half = half_moved(box) if move else None
        if half:
            drop_undo(run)
            run.set("failed", half, code="halfway")
            sys.exit(2)
        if move or not is_in(box, undo):
            drop_undo(run)
            run.fail(f"Checks passed, but it could not go in: {str(e).rstrip('.')}. {UNCHANGED}")
        r = {"status": "adopted", "late": scrub(e)}  # it is in all the same: what is true on the box is what is reported
    if r.get("status") != "adopted":
        drop_undo(run)
        refuse_result(run, r, "adopted")
    if FULL_SHA_RE.fullmatch(str(r.get("previousMainSha"))):
        undo["previousMainSha"] = r["previousMainSha"]
    undo.update(phase="applied", mergeCommitSha=box.core_sha())
    if not is_in(box, undo):
        drop_undo(run)
        run.fail(f"`bin/core` said it was done, but your box's main does not have {sha[:12]}. See `bin/core status` in your a.box checkout.")
    run.save("undo.json", undo)
    finish_adopt(box, run, undo, r, move, relaunch=not args.no_relaunch)


def drop_undo(run):
    if (run.dir / "undo.json").exists():
        os.replace(run.dir / "undo.json", run.dir / "undo.abandoned.json")


def is_in(box, undo):
    """Whether the order's core is in the box's main now."""
    return is_ancestor(box.repo, undo["coreSha"], box.core_sha())


def finish_adopt(box, run, undo, r, move, relaunch=True):
    """The box has it: say so, with what Undo needs, and send the store the box's facts at once, which it goes by."""
    later = ask_restart(box, run) if relaunch else ""
    if move:
        run.report["moved"] = moved_report(r.get("moved")) or moved_from_plan(run.load("move-plan.json") or {})
        run.set("adopted", f"Your box is on a.box core {undo['coreSha'][:12]} now. Your chats and settings are where they were.{later}", undo=undo)
    else:
        replaced = [d.name for d, s, u in sc.box_runs(box, run.dir) if u.get("mode") == "core" and not s.get("supersededBy")]
        sc.mark_runs(box, replaced, supersededBy=run.short)
        run.report["replaced"] = replaced
        run.set("adopted", f"a.box core is updated to {undo['coreSha'][:12]}.{later}" + (f" ({r['late']})" if r.get("late") else ""),
                undo=undo, adoptedSha=undo["mergeCommitSha"])
    tell_store(box, run)


def ask_restart(box, run):
    """When the running a.box is older than what the box has, a.box restarts once you are away from it (store_orders.rs)."""
    if not (status(box) or {}).get("restartPending"):
        return ""
    f = box.runs / "restart-pending.json"
    if sc.real_box(box) and not f.exists():
        f.write_text(json.dumps({"order": run.short, "at": sc.now(), "command": sc.restart_command(box)}) + "\n")
    return " a.box restarts on it the next time you are away from it."


def tell_store(box, run):
    if run.store and run.store.token:
        try:
            sc.report_box(box, run.store, force=True)
        except Exception as e:  # noqa: BLE001
            run.log(f"report_box: {e}")


def undo_order(box, run, args):
    """Back to the core from before this one."""
    undo, st = run.load("undo.json") or {}, run.report.get("status")
    if st not in ("adopted", "undoing") or undo.get("mode") not in ("core", "core_move"):
        if run.store:
            run.set(run.order.get("status") or "adopted", "Undo did not run: this box has no record of adopting this order")
        sc.die(f"order {run.short} is {st or 'not run'}, not adopted here")
    move = undo["mode"] == "core_move"

    def no(why):
        run.set("adopted", why)
        sys.exit(2)

    paths = paths_between(box.repo, undo["previousMainSha"], undo.get("mergeCommitSha") or box.core_sha()) if not move else []
    doing = ("undoing", "Putting your box back as it was before a.box core" if move else "Putting the a.box core you had back")
    try:  # bin/core keeps the commits made since, or says why it can't
        r = change_box(box, run, paths, doing, *(["move", "undo"] if move else ["undo", "--to", full_sha(undo["previousMainSha"])]), args=args)
    except CoreError as e:
        if is_in(box, undo):
            no(f"Undo could not put it back: {str(e).rstrip('.')}. Nothing was changed.")
        r = {"status": "undone"}
        run.log(f"it is out, with a problem after that: {e}")
    if r.get("status") != "undone" or is_in(box, undo):
        no(f"Undo could not put it back: {scrub(said(r), 600).rstrip('.') or 'see `bin/core status` in your a.box checkout'}. Nothing was changed.")
    sc.mark_runs(box, [n for n in run.report.get("replaced") or []
                       if (sc.read_json_file(box.runs / str(n) / "status.json") or {}).get("supersededBy") == run.short], supersededBy=None)
    later = ask_restart(box, run) if not args.no_relaunch else ""
    run.set("undone", ("Undone: your box is the one it was before the move." if move else "Undone: your box has the a.box core it had before.")
            + later, undoneSha=box.core_sha())
    tell_store(box, run)


def move_state(box):
    """Where bin/core is with a move of this box: its <state>/core/move/state.json, {} when there is none."""
    top = box.settings.parent.parent if sc.real_box(box) else box.settings.parent
    return sc.read_json_file(top / "core/move/state.json") or {}


def half_moved(box):
    """What a move onto core that stopped in the middle has changed so far, in words, or None when none did. Only `bin/core move
    undo` goes on from there."""
    st = move_state(box)
    if st.get("phase") != "adopting":
        return None
    files = "your a.box checkout is on the new code already" if st.get("new_main") == box.core_sha() else "some files in your a.box checkout may be the new ones already"
    done = [files, *(["it gets its updates from core"] if st.get("renamed") or st.get("added_origin") or st.get("config_after") else []),
            *(["your changed defaults are in your settings"] if st.get("settings_changes") else [])]
    return (f"Moving onto a.box core stopped halfway, so your box is part old and part new: {', '.join(done[:-1]) + ' and ' * (len(done) > 1) + done[-1]}. Your chats weren't touched. "
            "Run `bin/core move undo` in your a.box checkout to put everything back, before you try again.")


def reap_order(box, run, st, undo):
    """A core order whose run died. bin/core finishes or puts back its own work under its own lock, so this only says which."""
    undo = undo or {}
    moving = sc.order_kind(run.order) == "move"
    held = sc.take_lock(box)
    if not held:  # the bin/core it started is still at it: the next look says how it ended
        return None
    held.close()
    half = half_moved(box) if moving else None
    if half:
        drop_undo(run)
        return run.set("failed", half, code="halfway")
    if st == "adopting" and undo and (undo.get("phase") == "applied" or is_in(box, undo)):
        undo.update(phase="applied", mergeCommitSha=undo.get("mergeCommitSha") or box.core_sha())
        run.save("undo.json", undo)
        run.set("adopted", "In your box; the run that put it in stopped before it could say so. If a.box doesn't restart on it, build it with "
                "`rust/app/bundle.sh` in your a.box checkout.", undo=undo)
        return tell_store(box, run)
    if st == "undoing" and undo:
        if moving and move_state(box).get("phase") == "adopted" and not is_in(box, undo):  # bin/core puts its record away last
            return run.set("adopted", "Undo stopped halfway: your code is back as it was before the move, but not everything else is. Undo again to finish it.")
        if not is_in(box, undo):
            run.set("undone", "Undone; the run that did it stopped before it could say so.", undoneSha=box.core_sha())
            return tell_store(box, run)
        return run.set("adopted", "Undo stopped before it finished. Undo again to retry.")
    if st == "adopting":
        drop_undo(run)
    return run.set("failed", f"{'Moving onto a.box core' if moving else 'The a.box core update'} stopped before anything went in (its runner exited). {UNCHANGED}")


# ---------------------------------------------------------------- commits that change core, put on a core of their own

def scratch(box, name):
    """A detached worktree of the box's checkout to make commits in: the box's own files are never touched, and nothing is
    pushed from it but a merge request's branch (push_branch, which names the remote itself)."""
    wt = box.repo.parent / "agent-box-worktrees" / name
    remove_scratch(box, wt)
    wt.parent.mkdir(parents=True, exist_ok=True)
    code, out = sc.git(box.repo, "worktree", "add", "-q", "--detach", str(wt), "HEAD")
    if code:
        raise CoreError(f"could not make a worktree for it ({last_line(out)})")
    return wt


def in_scratch(wt, *args, **kw):
    """git there, without hooks: one that is kept in the repo would run as the change brings it."""
    return sc.git(wt, "-c", "core.hooksPath=/dev/null", *args, **kw)


def remove_scratch(box, wt):
    if wt.exists():
        sc.git(box.repo, "worktree", "remove", "--force", str(wt))
        shutil.rmtree(wt, ignore_errors=True)
    sc.git(box.repo, "worktree", "prune")


def commit_files(repo, sha):
    """Every path a commit changes against its first parent, both sides of a rename."""
    code, out = sc.git(repo, "diff", "--name-only", "--no-renames", "-z", "--end-of-options", f"{sha}^1", sha, "--")
    return [p for p in out.split("\0") if p] if code == 0 else []


def under(path, limits):
    return any(path == x.rstrip("/") or path.startswith(x.rstrip("/") + "/") for x in limits)


def beside_paths(wt, sha, limits):
    """What `includePaths` leaves out of a commit: the paths it changes that are in none of them."""
    return [f":(literal){p}" for p in commit_files(wt, sha) if not under(p, limits)] if limits else []


def put_on(wt, base, shas, keep=None, sign=None):
    """Puts commits on `base` in a worktree, oldest first, each with its author and message. `keep` (a commit -> the paths of
    it that go along) limits them; one with nothing left is left out. `sign`: the contribution whose line each message ends
    with. Returns the new commits."""
    in_scratch(wt, "reset", "-q", "--hard")
    code, out = in_scratch(wt, "checkout", "-q", "--detach", "--end-of-options", base)
    if code:
        raise CoreError(f"could not start from a.box core {base[:12]} ({last_line(out)})")
    for sha in shas:
        paths = commit_files(wt, sha)
        if keep is not None:
            paths = [p for p in paths if p in keep(sha, paths)]
        if not paths:
            continue
        subject = sc.clean_text(in_scratch(wt, "show", "-s", "--format=%s", "--end-of-options", sha)[1], 80)
        with tempfile.NamedTemporaryFile(suffix=".patch") as f:  # binary diffs and odd file names: never through text
            r = subprocess.run(["git", "-C", str(wt), "--literal-pathspecs", "diff", "--binary", "--full-index", "--no-renames", "--no-ext-diff",
                                "--no-textconv", f"{sha}^1", sha, "--", *paths], stdout=f, stderr=subprocess.DEVNULL, timeout=300)
            f.flush()
            code, out = in_scratch(wt, "apply", "--index", "--3way", "--whitespace=nowarn", f.name) if r.returncode == 0 else (1, "no diff")
        if code:
            where = sc.unmerged(wt) or paths
            in_scratch(wt, "reset", "-q", "--hard")
            raise CoreError(f"commit {sha[:10]} ({subject}) does not apply on a.box core {base[:12]}: {', '.join(map(sc.clean_text, where[:4]))}")
        if in_scratch(wt, "diff", "--cached", "--quiet")[0] == 0:
            continue  # core has it already
        code, out = in_scratch(wt, "commit", "-q", "--no-gpg-sign", "-C", sha)
        if code:
            raise CoreError(f"could not commit {sha[:10]} ({subject}): {last_line(out)}")
        if sign:
            sign_commit(wt, sign)
    head = in_scratch(wt, "rev-parse", "HEAD")[1].strip()
    return commits_between(wt, base, head)


def commits_between(repo, base, head, merges=True):
    code, out = sc.git(repo, "rev-list", "--reverse", "--topo-order", *([] if merges else ["--no-merges"]), "--end-of-options", f"{base}..{head}")
    return [x for x in out.split() if FULL_SHA_RE.fullmatch(x)] if code == 0 else []


# ---------------------------------------------------------------- sending a change to core (section 3)

def core_side(got):
    """(paths, commits, mixed commits) of `core split`, for its core part."""
    part = got.get("core") if isinstance(got.get("core"), dict) else {}
    sha_of = lambda c: c.get("sha") if isinstance(c, dict) else c  # noqa: E731
    return ([p for p in part.get("paths") or [] if isinstance(p, str)], [sha_of(c) for c in part.get("commits") or []],
            [sha_of(c) for c in got.get("mixedCommits") or []])


def prepare_contribution(box, src, tip, base, run_dir):
    """The core part of `base..tip` as commits of its own on `base`: {head, commitShas, paths, rewritten}. A commit that also
    touches an extension, a template or settings goes along with its core files only, so nothing else leaves this machine.
    Commits that can't go one by one (a merge settled something, say) go as one. What is sent always ends as `tip` has it."""
    paths, _, mixed = core_side(core(box, "split", "--base", base, "--head", tip, cwd=src, timeout=600))
    if not paths:
        raise CoreError("nothing here changes a.box core itself: extensions and templates go to the store with `store-checkout publish`")
    core_paths, every = set(paths), commits_between(src, base, tip)
    plain = [c for c in every if len(sc.git(src, "rev-list", "--parents", "-n", "1", c)[1].split()) == 2]
    if every == plain and not mixed and all(set(commit_files(src, c)) <= core_paths for c in every):
        return {"head": tip, "commitShas": every, "paths": paths, "rewritten": False}
    wt = scratch(box, "core-contribution")
    try:
        try:
            made = put_on(wt, base, plain, keep=lambda sha, files: core_paths)
            same = made and not core_paths & set(paths_between(box.repo, made[-1], tip))
        except CoreError:
            same = False
        if not same:
            made = as_one(wt, base, tip, paths, [c for c in plain if core_paths & set(commit_files(src, c))])
        left = set(paths_between(box.repo, base, made[-1])) if made else set()
    finally:
        remove_scratch(box, wt)
    if not made:
        raise CoreError("none of its core changes are left once the rest is taken out")
    return {"head": made[-1], "commitShas": made, "paths": sorted(left), "rewritten": True}


def as_one(wt, base, tip, paths, commits):
    """What `tip` has at these paths, as one commit on `base`, by the author of the last commit that touched them."""
    in_scratch(wt, "reset", "-q", "--hard")
    in_scratch(wt, "checkout", "-q", "--detach", "--end-of-options", base)
    there = set(in_scratch(wt, "--literal-pathspecs", "ls-tree", "-r", "-z", "--name-only", "--full-tree", tip, "--", *paths)[1].split("\0"))
    for verb, files in ((("checkout", tip), [p for p in paths if p in there]), (("rm", "-q", "--ignore-unmatch"), [p for p in paths if p not in there])):
        code, out = in_scratch(wt, "--literal-pathspecs", *verb, "--", *files) if files else (0, "")
        if code:
            raise CoreError(f"could not put the change together ({last_line(out)})")
    subjects = [sc.clean_text(in_scratch(wt, "show", "-s", "--format=%s", "--end-of-options", c)[1], 120) for c in commits]
    text = "\n\n".join([subjects[0] if subjects else "Changes to a.box core", "\n".join(f"- {x}" for x in subjects[1:])]).strip() + "\n"
    who = in_scratch(wt, "show", "-s", "--format=%an%n%ae%n%aI", "--end-of-options", (commits or [tip])[-1])[1].splitlines()
    code, out = in_scratch(wt, "commit", "-q", "--no-gpg-sign", f"--author={who[0]} <{who[1]}>", f"--date={who[2]}", "-F", "-", input=text)
    if code:
        raise CoreError(f"could not commit the change ({last_line(out)})")
    return commits_between(wt, base, in_scratch(wt, "rev-parse", "HEAD")[1].strip())


def make_bundle(box, base, head, f):
    """A git bundle of `base..head` (a ref is what a bundle names, so it gets one for the moment)."""
    ref = f"refs/store-core/{head}"
    sc.git(box.repo, "update-ref", ref, head)
    try:
        code, out = sc.git(box.repo, "bundle", "create", "-q", str(f), ref, f"^{base}")
    finally:
        sc.git(box.repo, "update-ref", "-d", ref)
    if code or not f.exists():
        raise CoreError(f"could not bundle the commits ({last_line(out)})")
    if f.stat().st_size > BUNDLE_MAX:
        raise CoreError(f"the change is {f.stat().st_size / 1048576:.1f} MB as a bundle, and the store takes 8 MB")


def contribution_source(box, args):
    """(folder, what it is called, its commit) of what to send: a branch of the box's checkout, or a worktree's commits."""
    if args.branch:
        code, out = sc.git(box.repo, "rev-parse", "--verify", "-q", "--end-of-options", f"{sc.safe_ref(args.branch)}^{{commit}}")
        if code or not FULL_SHA_RE.fullmatch(out.strip()):
            raise CoreError(f"there is no branch {args.branch} in {box.repo}")
        return box.repo, args.branch, out.strip()
    d = Path(args.worktree or os.getcwd()).expanduser().resolve()
    code, top = sc.git(d, "rev-parse", "--show-toplevel", walk_up=True)
    if code:
        raise CoreError(f"{d} is not a git checkout")
    top = Path(top.strip())
    if not sc.is_abox(top, "HEAD"):
        raise CoreError(f"{top} is not an a.box checkout")
    changed = [l[3:] for l in sc.git(top, "status", "--porcelain")[1].splitlines() if l.strip()]
    if changed:
        raise CoreError(f"commit your changes in {top} first ({', '.join(changed[:4])}{' …' if len(changed) > 4 else ''}); only commits are sent")
    return top, sc.git(top, "rev-parse", "--abbrev-ref", "HEAD")[1].strip(), sc.git(top, "rev-parse", "HEAD")[1].strip()


def needed_by(values):
    out = []
    for v in values or []:
        kind, _, slug = v.rpartition("/")
        if (kind or "feature") not in ("feature", "engine_update") or not sc.LISTING_SLUG_RE.match(slug):
            raise CoreError(f"--needed-by {v}: give it as feature/SLUG")
        out.append({"itemType": kind or "feature", "slug": slug})
    return out[:20]


def contribution(box, store, args, work):
    """What `contribute_core` gets, but for the bundle, and the bundle's file."""
    src, name, tip = contribution_source(box, args)
    main = fetch_core(box)
    if sc.git(box.repo, "cat-file", "-e", f"{tip}^{{commit}}")[0]:  # a separate clone: its commits have to be here to be read
        code, out = sc.git(box.repo, "fetch", "-q", "--no-tags", "--no-write-fetch-head", str(src), tip)
        if code:
            raise CoreError(f"could not read {name} ({last_line(out)})")
    base = sc.git(box.repo, "merge-base", "--end-of-options", main, tip)[1].strip()
    if not FULL_SHA_RE.fullmatch(base):
        raise CoreError(f"{name} shares no history with a.box core, so there is nothing to compare it with")
    if base == tip:
        raise CoreError(f"{name} has no commits that a.box core doesn't have")
    got = prepare_contribution(box, src, tip, base, work)
    if len(got["commitShas"]) > 100:
        raise CoreError(f"that is {len(got['commitShas'])} commits, and the store takes 100: squash some, or send it in parts")
    odd = [p for p in got["paths"] if len(p) > 300 or UNREADABLE_RE.search(p)]
    if odd or len(got["paths"]) > 500:  # the reviewer has to see every file it changes, by its real name
        raise CoreError(f"it changes {len(got['paths'])} files, and a review shows 500: send it in parts" if not odd else
                        f"a file name in it can't be shown to a reviewer as it is ({sc.clean_text(UNREADABLE_RE.sub('?', odd[0]), 80)}): rename it first")
    diff = sc.git(box.repo, "diff", "--no-ext-diff", "--end-of-options", base, got["head"], "--")[1]
    messages = sc.git(box.repo, "log", "--format=%B", "--end-of-options", f"{base}..{got['head']}")[1]
    subjects = sc.git(box.repo, "log", "--reverse", "--format=%s", "--end-of-options", f"{base}..{got['head']}")[1].splitlines()
    body = {"title": sc.clean_text(args.title or subjects[0], 120), "description": (args.description or "").strip()[:8000],
            "summary": sc.clean_text(args.summary or (subjects[0] if len(subjects) == 1 else f"{subjects[0]}, and {len(subjects) - 1} more commits"), 260)}
    history = sc.git(box.repo, "log", "-p", "--no-ext-diff", "--format=", "--end-of-options", f"{base}..{got['head']}")[1]  # one a later commit took out again goes along too
    leak = sc.leaked_secret("\n".join([diff, history, messages, *body.values(), args.whats_new or ""]), store)
    if leak:
        raise CoreError(f"the change contains {leak}; take it out of its commits first")
    if not body["title"] or not body["summary"]:
        raise CoreError("give it a --title and a --summary")
    had, has = source_capabilities(box.repo, base), source_capabilities(box.repo, got["head"])
    gone = [c for c in had if c not in has]
    if gone and not args.major_bump:
        print(f"store-checkout: this takes away {', '.join(gone[:5])}, which holds it until it is sent with --major-bump (or keep the old name too)", file=sys.stderr)
    people = sc.contributors(box.repo, base, tip, got["paths"])
    body.update(base=base, head=got["head"], commitShas=got["commitShas"], paths=got["paths"],
                diffStat=sc.git(box.repo, "diff", "--stat", "--end-of-options", base, got["head"], "--")[1][:20_000],
                capabilities={"added": [c for c in has if c not in had], "removed": gone, "renamed": []}, majorBump=bool(args.major_bump),
                neededBy=needed_by(args.needed_by), draft=bool(args.draft))
    if len(diff) <= 400_000:
        body["diff"] = diff
    if args.whats_new:
        body["whatsNew"] = sc.clean_text(args.whats_new, 300)
    if people:
        body["contributors"] = people
    f = work / "core.bundle"
    make_bundle(box, base, got["head"], f)
    return name, got, body, f


def open_contribution(box, store, name, replace):
    """The contribution this one replaces: the one named, or the open one this branch was sent as before."""
    if replace:
        return uuid(replace, "a contribution's id")
    mine = (sc.read_json_file(box.runs / "contributions.json") or {}).get(name)
    if not mine:
        return None
    for c in store.api("core_status", {}).get("contributions") or []:
        if isinstance(c, dict) and c.get("id") == mine and c.get("status") in OPEN_STATUSES:
            return mine
    return None


def store_said(e):
    """The store's own words out of an API error."""
    m = re.search(r'"error"\s*:\s*"((?:[^"\\]|\\.)+)"', str(e))
    return sc.clean_text(m.group(1) if m else e, 400)


def cmd_contribute(box, store, args):
    """Sends what a branch or worktree changes in a.box core to the store, for a check and a maintainer's review. Never pushes."""
    try:
        with tempfile.TemporaryDirectory(prefix="core-contribution-") as t:
            name, got, body, f = contribution(box, store, args, Path(t))
            if args.mr_url:
                if not MR_URL_RE.fullmatch(args.mr_url):
                    raise CoreError(f"--mr-url has to be a merge request of {PROJECT}")
                body["mrUrl"] = args.mr_url
            if args.dry_run:
                print(json.dumps({"contribution": {k: v for k, v in body.items() if k != "diff"}, "bundleBytes": f.stat().st_size, "rewritten": got["rewritten"]},
                                 indent=2, ensure_ascii=False))
                return 0
            if not store.ok or not store.token:
                raise CoreError("this box is not connected to the store")
            old = open_contribution(box, store, name, args.replace)
            data = f.read_bytes()
            b = (store.api("upload_bundle", {"filename": "core.bundle", "contentBase64": base64.b64encode(data).decode(), "base": body["base"],
                                             "head": body["head"]}, timeout=300) or {}).get("bundle") or {}
            if b.get("sha256") != hashlib.sha256(data).hexdigest():
                raise CoreError("the store did not get the bundle whole; send it again")
            r = store.api("contribute_core", {**body, "bundleId": uuid(b.get("id"), "a bundle's id"), **({"contributionId": old} if old else {})}, timeout=60)
    except sc.Refused as e:
        sc.die(f"{e}. Nothing was sent.")
    except CoreError as e:
        sc.die(f"{e}. Nothing was sent.")
    except UnicodeDecodeError:
        sc.die("one of the changed files is text in another encoding than UTF-8, which a review can't show. Nothing was sent.")
    except RuntimeError as e:  # what the store answers
        sc.die(f"The store did not take it: {store_said(e)}")
    c = r.get("contribution") or {}
    if UUID_RE.fullmatch(str(c.get("id"))) and name != "HEAD":
        book = sc.read_json_file(box.runs / "contributions.json") or {}
        box.runs.mkdir(parents=True, exist_ok=True)
        sc.write_json(box.runs / "contributions.json", {**book, name: c["id"]})
    print(json.dumps({"contribution": {k: c.get(k) for k in ("id", "status", "url")}, "job": r.get("job"), "replaced": old, "commits": len(body["commitShas"]),
                      "onlyCorePartsOf": got["rewritten"]}, indent=2))
    return 0


# ---------------------------------------------------------------- core main, told to the store (section 4.4)

def maintainer(box, store):
    """Whether the store lets this box's owner approve core changes, asked once an hour."""
    f = box.runs / "core-status.json"
    last = sc.read_json_file(f) or {}
    if time.time() - last.get("at", 0) > 3600 or last.get("store") != store.url:
        r = store.api("core_status", {})
        seen = ((r.get("core") or {}).get("seen") or {}).get("sha")
        last = {"at": time.time(), "store": store.url, "maintainer": r.get("maintainer") is True, "seen": seen if FULL_SHA_RE.fullmatch(str(seen)) else None}
        box.runs.mkdir(parents=True, exist_ok=True)
        sc.write_json(f, last)
    return last


def report_main(box, store):
    """Tells the store that core `main` moved, from a maintainer's box only (anyone else's is a 403). Returns the sha it sent."""
    who, sha = maintainer(box, store), core_main(box)
    f = box.runs / "core-main.json"
    said = (sc.read_json_file(f) or {}).get("sha")
    if not who["maintainer"] or not sha or said == sha:
        return None
    prev = next((p for p in (said, who.get("seen")) if p and p != sha and sc.git(box.repo, "cat-file", "-e", f"{p}^{{commit}}")[0] == 0
                 and is_ancestor(box.repo, p, sha)), None)
    if who.get("seen") == sha:  # another maintainer's box was first
        sc.write_json(f, {"sha": sha, "at": sc.now()})
        return None
    shas = (commits_between(box.repo, prev, sha) if prev else [sha])[-200:]
    commits = []
    for c in shas:
        parents, name, email, message = (sc.git(box.repo, "show", "-s", "--format=%P%x00%an%x00%ae%x00%B", "--end-of-options", c)[1].split("\0", 3) + [""] * 4)[:4]
        # The parents tell the store which change a merge commit brought in; its message is anyone's to write.
        commits.append({"sha": c, "parents": parents.split()[:20], "message": message.strip()[:10_000], "authorName": sc.clean_text(name, 120), "authorEmail": sc.clean_text(email, 200)})
    at = committed_at(box.repo, sha)
    store.api("report_core_main", {"sha": sha, **({"previousSha": prev} if prev else {}), **({"committedAt": at} if at else {}), "commits": commits}, timeout=60)
    sc.write_json(f, {"sha": sha, "at": sc.now()})
    return sha


def watch_main(box, store, every=600):
    """A maintainer's box fetches core every ten minutes, so the store hears of a merge without anyone's help."""
    f = box.runs / "core-fetch.json"
    if not core_remote(box) or time.time() - (sc.read_json_file(f) or {}).get("at", 0) < every:
        return None
    sc.write_json(f, {"at": time.time()})  # first: one that fails waits its turn too
    if not maintainer(box, store)["maintainer"]:
        return None
    fetch_core(box)
    return report_main(box, store)


# ---------------------------------------------------------------- core jobs: a change's merge request, and checks (sections 4.2 and 5)

def core_job(job):
    """A job the store gave this box, every value checked."""
    if not isinstance(job, dict) or job.get("kind") not in ("check", "open_mr"):
        raise sc.Refused("the store sent a core job this box can't read")
    out = {"id": uuid(job.get("id"), "a job's id"), "kind": job["kind"], "contribution": None, "bundle": None}
    c, at = job.get("contribution"), job.get("core") if isinstance(job.get("core"), dict) else {}
    out["base"] = full_sha(at.get("baseSha"), "the core to start from")
    if c is None:
        if job["kind"] == "open_mr":
            raise sc.Refused("a merge request needs a contribution")
        out["head"] = full_sha(at.get("headSha"), "the core to check")
        out["templates"] = sc.store_templates.sent(job.get("templates"))
        return out
    if not isinstance(c, dict) or not isinstance(c.get("commitShas"), list) or not 1 <= len(c["commitShas"]) <= 100:
        raise sc.Refused("the contribution names no commits")
    shas = [full_sha(x) for x in c["commitShas"]]
    head = full_sha(c.get("head"))
    if shas[-1] != head or len(set(shas)) != len(shas):
        raise sc.Refused("the contribution's commits don't end at its head")
    b = job.get("bundle")
    if not isinstance(b, dict) or not re.fullmatch(r"[0-9a-f]{64}", str(b.get("sha256"))):
        raise sc.Refused("the contribution has no bundle with a checksum")
    path = urllib.parse.urlsplit(str(b.get("url"))).path
    out["bundle"] = {"id": uuid(path.removeprefix("/api/box/bundle/") if path.startswith("/api/box/bundle/") else None, "a bundle of the store"), "sha256": b["sha256"]}
    paths = c.get("includePaths")
    if paths is not None:
        out["includePaths"] = checked_include(paths)
    out["contribution"] = {"id": uuid(c.get("id"), "a contribution's id"), "title": sc.clean_text(c.get("title"), 120) or "A change to a.box core",
                           "summary": sc.clean_text(c.get("summary"), 260), "description": str(c.get("description") or "")[:8000], "head": head, "shas": shas}
    if c.get("mrUrl") is not None and job["kind"] == "open_mr":
        if not MR_URL_RE.fullmatch(str(c["mrUrl"])):
            raise sc.Refused("the contribution's merge request is not one of a.box core")
        out["contribution"]["mrUrl"] = c["mrUrl"]
    out["templates"] = sc.store_templates.sent(job.get("templates")) if job["kind"] == "check" else []
    return out


def checked_include(paths):
    """`includePaths`: plain paths inside the repo, files or folders, never a pattern."""
    if not isinstance(paths, list) or not 1 <= len(paths) <= 100:
        raise sc.Refused("includePaths is a list of 1 to 100 paths")
    for p in paths:
        sc.safe_path(p)
        if p.startswith(":") or not p.strip("/"):
            raise sc.Refused(f"{sc.clean_text(p, 80)!r} is not a usable repo path")
    return paths


def fetch_contribution(box, store, job):
    """Gets a contribution's commits from the store's bundle into the box's checkout: the checksum first, then that it holds
    the commits it was reviewed by and no others."""
    req = urllib.request.Request(f"{store.url}/api/box/bundle/{job['bundle']['id']}", headers={"Authorization": f"Bearer {store.token}"})
    try:
        with urllib.request.urlopen(req, timeout=120) as r:
            data = r.read(BUNDLE_MAX + 1)
    except Exception as e:  # noqa: BLE001
        raise CoreError(f"could not download its bundle ({scrub(e)})") from None
    if len(data) > BUNDLE_MAX:
        raise CoreError("its bundle is larger than the store allows")
    if hashlib.sha256(data).hexdigest() != job["bundle"]["sha256"]:
        raise CoreError("its bundle is not the one that was reviewed (the checksum differs)")
    c = job["contribution"]
    with tempfile.TemporaryDirectory(prefix="core-bundle-") as t:
        f = Path(t) / "core.bundle"
        f.write_bytes(data)
        code, out = sc.git(box.repo, "bundle", "verify", "-q", str(f))
        if code:
            raise CoreError(f"its bundle does not fit this a.box's history ({last_line(out)})")
        heads = [l.split()[0] for l in sc.git(box.repo, "bundle", "list-heads", str(f))[1].splitlines() if l.strip()]
        if heads != [c["head"]]:
            raise CoreError("its bundle ends at another commit than the one that was reviewed")
        code, out = sc.git(box.repo, "fetch", "-q", "--no-tags", "--no-write-fetch-head", str(f), c["head"])
        if code:
            raise CoreError(f"could not read its bundle ({last_line(out)})")
    main = core_main(box)
    if [x for x in commits_between(box.repo, main, c["head"], merges=False) if x not in c["shas"]] or \
            any(sc.git(box.repo, "cat-file", "-e", f"{x}^{{commit}}")[0] or not is_ancestor(box.repo, x, c["head"]) for x in c["shas"]):
        raise CoreError("its bundle holds other commits than the ones that were reviewed")
    why = sc.unsafe_tree(box.repo, main, c["head"])
    if why:
        raise CoreError(f"it {why}, which this box refuses")


def put_contribution(wt, base, job, sign=None):
    c, limits = job["contribution"], job.get("includePaths")
    made = put_on(wt, base, c["shas"], keep=(lambda sha, files: {p for p in files if under(p, limits)}) if limits else None, sign=sign)
    if not made:
        raise CoreError("a.box core already has all of it")
    return made


def branch_for(contribution_id):
    """The one ref this box ever pushes: `store/` and the first 8 of a contribution's id."""
    return f"refs/heads/store/{uuid(contribution_id, 'a contribution id')[:8]}"


BRANCH_RE = re.compile(r"refs/heads/store/[0-9a-f]{8}")


def push_branch(box, wt, sha, contribution_id, ref=None):
    """Pushes one commit to a contribution's own branch on the box's core remote, or to `ref`, the branch of the merge request it
    already has (merge_request_of). Any other ref is refused, and so is a branch no box made for a contribution."""
    own, remote = branch_for(contribution_id), core_remote(box)
    ref = ref or own
    if not BRANCH_RE.fullmatch(ref):
        raise CoreError(f"this box never pushes to {sc.clean_text(ref, 80)}")
    if not remote:
        raise CoreError("this box has no git remote for a.box core")
    code, out = sc.git(box.repo, "ls-remote", "--", remote, ref, timeout=120)
    if code:
        raise CoreError(f"could not reach a.box core's repo ({last_line(out)})")
    there = next((l.split()[0] for l in out.splitlines() if l.endswith(f"\t{ref}") and FULL_SHA_RE.fullmatch(l.split()[0])), "")
    if there == sha:
        return ref
    if there:  # an earlier try of the same contribution, or the one this replaces
        sc.git(box.repo, "fetch", "-q", "--no-tags", "--no-write-fetch-head", remote, ref, timeout=300)
        whose = trailer_of(box.repo, there)
        if whose != contribution_id and (ref == own or not whose or branch_for(whose) != ref):
            raise CoreError(f"a.box core already has a branch {ref.removeprefix('refs/heads/')} that isn't this contribution's")
    elif ref != own:
        raise CoreError("the branch of its merge request is gone")
    code, out = in_scratch(wt, "push", "--porcelain", f"--force-with-lease={ref}:{there}", remote, f"{sha}:{ref}", timeout=600)
    if code:
        raise CoreError(f"could not push the branch ({last_line(out)})")
    return ref


def trailer_of(repo, sha):
    lines = sc.git(repo, "log", "-1", "--format=%B", "--end-of-options", sha)[1].strip().splitlines() or [""]
    m = re.fullmatch(rf"{CONTRIBUTION_TRAILER}: ({UUID_RE.pattern})", lines[-1].strip())
    return m.group(1) if m else None


def sign_commit(wt, contribution_id):
    """Makes `Core-Contribution: <id>` the last line of the commit just made, which is how the store knows it once it is merged,
    however many of them GitLab puts on main. The same line in the contributor's own message would claim another change landed,
    so it is refused."""
    body = in_scratch(wt, "log", "-1", "--format=%B")[1].rstrip()
    if re.search(rf"^\s*{CONTRIBUTION_TRAILER}\s*:", body, re.M | re.I):
        raise CoreError(f"one of its commit messages has a {CONTRIBUTION_TRAILER} line of its own")
    code, out = in_scratch(wt, "commit", "-q", "--amend", "--no-gpg-sign", "--cleanup=whitespace", "-F", "-", input=f"{body}\n\n{CONTRIBUTION_TRAILER}: {contribution_id}\n")
    if code or trailer_of(wt, "HEAD") != contribution_id:
        raise CoreError(f"could not sign a commit ({last_line(out)})")


def tool_path():
    """Where glab may be: a.box starts without a login shell's PATH."""
    return os.pathsep.join([os.environ.get("PATH", ""), str(sc.HOME / ".local/bin"), "/opt/homebrew/bin", "/usr/local/bin"])


def glab_env():
    return {**os.environ, "PATH": tool_path(), "NO_PROMPT": "1", "GLAB_CHECK_UPDATE": "false"}


def gitlab(method, path, body=None):
    """One GitLab API call on the core project through `glab`, which holds the login; nothing of it is in the arguments."""
    glab = shutil.which("glab", path=tool_path())
    if not glab:
        raise CoreError("`glab` isn't installed here, which opens the merge request")
    url = f"projects/{urllib.parse.quote(PROJECT, safe='')}/{path}"
    with tempfile.TemporaryDirectory() as t:  # not a checkout: glab would take its host and project from that
        p = subprocess.run([glab, "api", "--hostname", "gitlab.com", "--method", method, url,
                            *(["--header", "Content-Type: application/json", "--input", "-"] if body is not None else [])],
                           input=json.dumps(body) if body is not None else None, capture_output=True, text=True, cwd=t, timeout=120, env=glab_env())
    try:
        got = json.loads(p.stdout)
    except ValueError:
        got = None
    if p.returncode or got is None:
        raise CoreError(f"GitLab did not take it ({last_line(p.stderr or p.stdout)})")
    return got


def merge_request_of(url):
    """The merge request a contribution already has, when this box may push to its branch: open, of core itself onto main, and
    from a branch a box made for a contribution."""
    mr = gitlab("GET", f"merge_requests/{url.rpartition('/')[2]}")
    if not isinstance(mr, dict) or mr.get("web_url") != url:
        raise CoreError("GitLab doesn't know the merge request this change already has")
    if mr.get("state") != "opened":
        raise CoreError(f"the merge request this change already has is {'merged' if mr.get('state') == 'merged' else 'closed'}")
    if mr.get("target_branch") != "main" or not isinstance(mr.get("source_project_id"), int) or mr["source_project_id"] != mr.get("target_project_id") \
            or not BRANCH_RE.fullmatch(f"refs/heads/{mr.get('source_branch')}"):
        raise CoreError("the merge request this change already has isn't one a box opened, so this box doesn't push to its branch")
    return mr


def request_text(store, c):
    """The words of a contribution's merge request. Its last line is how the store finds it."""
    said = re.sub(rf"(?im)^\s*{CONTRIBUTION_TRAILER}\s*:.*$", "", c["description"]).strip()
    # "/" at the start of a line is a command to GitLab (`/merge`, `/approve`), which would run as this maintainer.
    text = "\n".join("\\" + l.lstrip() if l.lstrip().startswith("/") else l for l in "\n\n".join(x for x in (c["summary"], said) if x).splitlines())
    return {"title": c["title"], "description": f"{text}\n\nApproved in the store: {store.url}\n\n{CONTRIBUTION_TRAILER}: {c['id']}"}


def open_merge_request(store, c, ref, mr=None):
    """Opens the merge request of a pushed branch, or brings the one it has up to date. Its link."""
    branch = ref.removeprefix("refs/heads/")
    if not mr:
        found = gitlab("GET", f"merge_requests?state=opened&source_branch={urllib.parse.quote(branch, safe='')}")
        mr = next((m for m in found if isinstance(m, dict) and m.get("target_branch") == "main" and m.get("source_branch") == branch), None) if isinstance(found, list) else None
    if not mr:
        mr = gitlab("POST", "merge_requests", {"source_branch": branch, "target_branch": "main", "remove_source_branch": True, **request_text(store, c)})
    elif (str(mr.get("description") or "").strip().splitlines() or [""])[-1].strip() != f"{CONTRIBUTION_TRAILER}: {c['id']}":
        url = mr.get("web_url")
        if not MR_URL_RE.fullmatch(str(url)):
            raise CoreError("GitLab answered with no merge request of a.box core")
        mr = gitlab("PUT", f"merge_requests/{url.rpartition('/')[2]}", request_text(store, c))
    url = mr.get("web_url") if isinstance(mr, dict) else None
    if not MR_URL_RE.fullmatch(str(url)):
        raise CoreError("GitLab answered with no merge request of a.box core")
    return url


def do_open_mr(box, store, job):
    """Puts an approved change on core's newest main, on a branch of its own, and opens its merge request; one that has a merge
    request already goes to that one's branch. A person merges it."""
    if not maintainer(box, store)["maintainer"]:
        raise CoreError("this box's owner may not approve core changes, so it opens no merge request")
    main, c = fetch_core(box), job["contribution"]
    if not on_core_main(box, job["base"]):
        raise CoreError("the store names a core that isn't on a.box core's main")
    mr = merge_request_of(c["mrUrl"]) if c.get("mrUrl") else None
    fetch_contribution(box, store, job)
    wt = scratch(box, "core-merge-request")
    try:
        head = put_contribution(wt, main, job, sign=c["id"])[-1]
        ref = push_branch(box, wt, head, c["id"], ref=f"refs/heads/{mr['source_branch']}" if mr else None)
    finally:
        remove_scratch(box, wt)
    return {"mrUrl": open_merge_request(store, c, ref, mr), "head": head}


def check_side(box, wt, name):
    """What build() and a test instance need of one of the two builds of a check."""
    side = sc.StackRun(box, wt)
    side.short, side.dir = f"core-check-{name}", box.runs / f"core-check-{name}"
    side.dir.mkdir(parents=True, exist_ok=True)
    side.test_dir, side.before_dir, side.shots = side.dir / "test-settings", side.dir / "before-settings", side.dir / "screenshots"
    side.agent_dir = side.dir / "agent"
    return side


def inspected(side):
    try:
        got = json.loads(sc.own_text(side.dir, side.test_dir / "inspect.json") or "{}")
    except ValueError:  # it is being written
        return {}
    return got if isinstance(got, dict) else {}


def drawn(side, pid, limit=90):
    """What a test instance says of itself once it has drawn something. A busy machine takes a while to: that is no failure, so
    only one that ended, or drew nothing for `limit` seconds, is given up on."""
    end = time.time() + float(os.environ.get("STORE_CHECKOUT_DRAW_SECONDS") or limit)
    while True:
        insp = inspected(side)
        if insp.get("layout") or time.time() > end or not sc.alive(pid):
            return insp
        time.sleep(0.5)


def look_at(side):
    """One start of a build in a test instance with a copy of this box's settings: {opened, capabilities, problems, shot, why}."""
    sc.prep_test_settings(side, side.test_dir, with_pieces=False)
    pid, why = sc.start_instance(side)
    out = {"opened": False, "why": why, "capabilities": [], "problems": [], "shot": None}
    if not pid:
        return out
    try:
        insp = drawn(side, pid)
        time.sleep(float(os.environ.get("STORE_CHECKOUT_SMOKE_SECONDS") or 5))  # for what goes wrong after the first frame
        insp = inspected(side) or insp
        layout = [str(n.get("id")) for n in insp.get("layout") or [] if isinstance(n, dict)]
        text = sc.one_line_panics(sc.own_text(side.dir, side.test_dir / "problems.txt"))
        out["problems"] = [l.strip() for l in text.splitlines() if l.strip() and l.strip() != "No problems."]
        out["capabilities"] = names_list(insp.get("capabilities"))
        out["opened"] = bool(layout)
        if not layout:
            out["why"] = "it started but drew nothing"
        side.shots.mkdir(parents=True, exist_ok=True)
        shot = side.test_dir / "snapshot.png"
        shot.unlink(missing_ok=True)
        sc.abx(side, side.test_dir, "shot", str(shot))
        if shot.is_file() and not shot.is_symlink() and shot.stat().st_size:
            out["shot"] = shot
    finally:
        sc.stop_instance(side)
    return out


class DisplayWentOff(Exception):
    """The Mac's display went off during a check: nothing was proven either way, so the job goes back."""


def do_check(box, store, job):
    """Builds core as it is and with the change on it, opens both in a test instance, and reports what each can do, and whether the
    templates the store sent still work. The speed isn't measured yet, so the report leaves it out and the store says so."""
    fetch_core(box)
    if not on_core_main(box, job["base"]) or (not job["contribution"] and not on_core_main(box, job["head"])):
        raise CoreError("the store names a core that isn't on a.box core's main")
    if job["contribution"]:
        fetch_contribution(box, store, job)
    base_wt, head_wt = scratch(box, "core-check-base"), scratch(box, "core-check-head")
    off = sc.watch_display()
    try:
        in_scratch(base_wt, "checkout", "-q", "--detach", job["base"])
        try:
            head = put_contribution(head_wt, job["base"], job)[-1] if job["contribution"] else job["head"]
        except CoreError as e:
            return {"base": job["base"], "head": job["contribution"]["head"], "status": "failed", "message": f"It doesn't go on the current a.box core: {e}"[:2000],
                    "checks": []}
        in_scratch(head_wt, "checkout", "-q", "--detach", head)
        report = {"base": job["base"], "head": head}
        base, change = check_side(box, base_wt, "base"), check_side(box, head_wt, "head")
        first = head == job["base"]  # the first core of all has no one before it: one build is both
        for side in (change,) if first else (change, base):
            sc.clean_build_folders(side)
            ok, err = sc.build(side)
            if not ok and side is base:
                raise CoreError(f"a.box core {job['base'][:12]} itself does not build on this box, so there is nothing to compare with ({last_line(err)})")
            if not ok:
                return {**report, "status": "failed", "message": scrub(f"It does not build: {err}", 2000), "checks": [
                    {"id": "core-opens", "passed": False, "note": "It does not build"}, {"id": "core-capabilities", "passed": False, "note": "It does not build"}]}
        was = None if first else look_at(base)
        now_ = look_at(change)
        if off():
            raise DisplayWentOff
        if first:
            was = {**now_, "problems": []}
        elif not was["opened"]:
            raise CoreError(f"a.box core {job['base'][:12]} itself does not open in a test copy on this box ({scrub(was['why'], 200)})")
        new = [x for x in now_["problems"] if x not in was["problems"]]
        names = {"base": was["capabilities"] or source_capabilities(box.repo, job["base"]), "head": now_["capabilities"]}
        lost = [c for c in names["base"] if c not in names["head"]]
        media = None
        if now_["shot"]:
            try:
                media = store.upload(now_["shot"], "The new a.box core in a test copy")
            except Exception as e:  # noqa: BLE001
                print(f"store-checkout: could not upload the screenshot: {scrub(e)}", file=sys.stderr)
        opens = now_["opened"] and not new
        checks = [{"id": "core-opens", "passed": opens, "note": scrub("Opened in a test copy with this box's settings, and logged no problem that core doesn't have already"
                                                                         if opens else "; ".join(new) or now_["why"], 2000),
                   **({"mediaId": media} if UUID_RE.fullmatch(str(media)) else {})},
                  {"id": "core-capabilities", "passed": bool(names["head"]), "note": (
                      f"The new build reports {len(names['head'])} capabilities" + (f"; gone: {', '.join(lost[:20])}" if lost else ", with every one core has")
                      if names["head"] else "The new build reports no capabilities")[:2000]}]
        passed = all(c["passed"] for c in checks)
        ran = sc.store_templates.run_all(box, job["templates"], head, sc.target_dir(change) / "release/agent-box") if passed and job["templates"] else []
        return {**report, "status": "passed" if passed else "failed", "checks": checks, "capabilities": names,
                **({"templates": [{k: v for k, v in t.items() if v and k != "title"} for t in ran]} if ran else {})}
    finally:
        off()
        for wt in (base_wt, head_wt):
            remove_scratch(box, wt)


def next_job(box, store):
    """One ask for a core job, when this box is free: starts it in the background. None when there is nothing for it to do."""
    if not store.token:
        return None
    last = sc.read_json_file(box.runs / "box-facts.json") or {}
    can = set(json.loads(last.get("digest") or "{}").get("capabilities") or [])  # as this box last told the store
    off = sc.display_off()  # a check could only wait for it
    if not can & {"runner:core-mr", *(() if off else ("runner:core-check",))}:
        return None
    job = (store.api("next_core_job", {}) or {}).get("job")
    if not job:
        return None
    try:
        got = core_job(job)
        if f"runner:core-{'mr' if got['kind'] == 'open_mr' else 'check'}" not in can or (off and got["kind"] == "check"):
            store.api("release_core_job", {"jobId": got["id"]})
            return None
    except sc.Refused as e:
        refuse_job(store, job, e)
        return {"started": None, "reason": f"refused a core job: {e}"}
    d = box.runs / f"core-job-{got['id'][:8]}"
    d.mkdir(parents=True, exist_ok=True)
    sc.write_json(d / "job.json", job)
    pid = sc.spawn_detached([*sc.runner_argv(box), "core-job", str(d / "job.json")], d / "runner.log")
    sc.write_json(box.runs / "spawned.json", {"pid": pid, "order": d.name, "kind": f"core_{got['kind']}", "at": sc.now(), "jobId": got["id"]})
    return {"started": "core-job", "job": got["id"], "kind": got["kind"], "pid": pid}


def idle_work(box, store):
    """What a box with nothing to install does for core: tells the store when core moved, then takes a core job."""
    try:
        watch_main(box, store)
    except Exception as e:  # noqa: BLE001  (an older store, or offline: the next one tries again)
        print(f"store-checkout: a.box core: {scrub(e)}", file=sys.stderr)
    try:
        return next_job(box, store)
    except Exception as e:  # noqa: BLE001
        print(f"store-checkout: next_core_job: {scrub(e)}", file=sys.stderr)
        return None


def yield_check(box, store, s):
    """A core check that gave way to a person's order: its test copies end, and its job goes back to the queue."""
    for name in ("base", "head"):
        side = check_side(box, box.repo, name)
        sc.stop_instance(side)
    sc.store_templates.clear(box)
    if UUID_RE.fullmatch(str(s.get("jobId"))):
        try:
            store.api("release_core_job", {"jobId": s["jobId"]})
        except Exception as e:  # noqa: BLE001
            print(f"store-checkout: release_core_job: {scrub(e)}", file=sys.stderr)


def provides(repo, tip, files):
    """`install.provides`: the capabilities of the extensions (rust/ext/<name>) a listing brings."""
    names = sorted({m.group(1) for m in (re.match(r"rust/ext/([a-z][a-z0-9_-]*)/", f) for f in files) if m})
    return [c for c in source_capabilities(repo, tip, only=names) if len(c) <= 160][:60] if names else []


def refuse_job(store, job, why):
    if isinstance(job, dict) and UUID_RE.fullmatch(str(job.get("id"))):
        try:
            store.api("report_core_job", {"jobId": job["id"], "error": f"This box refuses it: {scrub(why, 1500)}"})
        except Exception as e:  # noqa: BLE001
            print(f"store-checkout: report_core_job: {scrub(e)}", file=sys.stderr)


def report_job(box, store, job, got):
    """Tells the store how a job ended. A refusal is final (the person may have lost the permission since it started): nothing is
    sent or pushed again, what was found stays in the job's folder here, and this says why. Whether it was taken."""
    d = box.runs / f"core-job-{job['id'][:8]}"
    d.mkdir(parents=True, exist_ok=True)
    sc.write_json(d / "result.json", {"job": job["id"], **got})
    for wait in (5, 30, None):
        try:
            store.api("report_core_job", {"jobId": job["id"], **got}, timeout=60)
            return True
        except Exception as e:  # noqa: BLE001
            why = store_said(e)
            refused = re.search(r"HTTP 4\d\d", str(e))
            if refused or wait is None:
                break
            time.sleep(wait)
    if refused:
        (box.runs / "core-status.json").unlink(missing_ok=True)  # ask again whether its owner may still do this
    sc.write_json(d / "result.json", {"job": job["id"], **got, "notTaken": why})
    print(f"store-checkout: the store {'did not take' if refused else 'could not be told'} how core job {job['id'][:8]} ended: {why}. "
          + ("The branch stays in core's repo as it was pushed. " if got.get("mrUrl") else "") + f"What this box found is in {d / 'result.json'}", file=sys.stderr)
    return False


def keep_job(store, label):
    """Says what this box does while a job runs, which also keeps the store's three-hour hold on it. Returns what ends that."""
    ended = threading.Event()

    def beat():
        while True:
            try:
                store.api("report_activity", {"activity": {"label": label, "phase": "verifying"}}, timeout=10)
            except Exception:  # noqa: BLE001  (the next one tries again)
                pass
            if ended.wait(600):
                return

    threading.Thread(target=beat, daemon=True).start()

    def end():
        ended.set()
        try:
            store.api("report_activity", {"activity": None}, timeout=10)
        except Exception:  # noqa: BLE001
            pass
    return end


def cmd_core_job(box, store, args):
    """Does one job the store gave this box, and reports it: the result, or why it couldn't be done."""
    raw = sc.read_json_file(args.file)
    try:
        job = core_job(raw)
    except sc.Refused as e:
        refuse_job(store, raw, e)
        sc.die(str(e))
    end = keep_job(store, "Opening a merge request for a.box core" if job["kind"] == "open_mr" else "Checking a change to a.box core")
    try:
        got = do_open_mr(box, store, job) if job["kind"] == "open_mr" else {"check": do_check(box, store, job)}
    except DisplayWentOff:
        store.api("release_core_job", {"jobId": job["id"]})
        print(json.dumps({"released": job["id"], "reason": "the Mac's display went off"}))
        return 0
    except (CoreError, sc.Refused) as e:
        got = {"error": scrub(e, 1900) or "It could not be done"}
    except Exception as e:  # noqa: BLE001  (never leave the store waiting three hours for it)
        print(f"store-checkout: core job: {type(e).__name__}: {scrub(e)}", file=sys.stderr)
        got = {"error": f"This box could not do it ({type(e).__name__})"}
    finally:
        end()
    taken = report_job(box, store, job, got)
    print(json.dumps({"job": job["id"], "kind": job["kind"], "taken": taken, **got}, indent=2))
    return 1 if got.get("error") or not taken else 0
