"""store-checkout's side of a.box core: which core this box is on, and core updates and moving a fork onto core as store orders.

The work inside the checkout is bin/core's; this only calls it. What comes from the store is untrusted here as everywhere in
store-checkout: an order names a commit, and what it is gets fetched from the box's own core remote.

store-checkout hands over its names with `bind`, so nothing here is a second copy of them (and a test that replaces one there
replaces it here)."""
import json
import os
import re
import subprocess
import sys
from pathlib import Path

SLUG = "abox-core"
PROJECT = "redo/redoapp/internal/ade/core"
FULL_SHA_RE = re.compile(r"[0-9a-f]{40}")
UUID_RE = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
CAPABILITY_RE = re.compile(r"[^\s\x00-\x1f]{1,200}")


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
        caps.add("runner:core-update")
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
        out.append({"what": sc.clean_text(m["what"], 200), "to": m["to"],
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


def commit_files(repo, sha):
    """Every path a commit changes against its first parent, both sides of a rename."""
    code, out = sc.git(repo, "diff", "--name-only", "--no-renames", "-z", "--end-of-options", f"{sha}^1", sha, "--")
    return [p for p in out.split("\0") if p] if code == 0 else []


def under(path, limits):
    return any(path == x.rstrip("/") or path.startswith(x.rstrip("/") + "/") for x in limits)


def beside_paths(wt, sha, limits):
    """What `includePaths` leaves out of a commit: the paths it changes that are in none of them."""
    return [f":(literal){p}" for p in commit_files(wt, sha) if not under(p, limits)] if limits else []


def checked_include(paths):
    """`includePaths`: plain paths inside the repo, files or folders, never a pattern."""
    if not isinstance(paths, list) or not 1 <= len(paths) <= 100:
        raise sc.Refused("includePaths is a list of 1 to 100 paths")
    for p in paths:
        sc.safe_path(p)
        if p.startswith(":") or not p.strip("/"):
            raise sc.Refused(f"{sc.clean_text(p, 80)!r} is not a usable repo path")
    return paths


def provides(repo, tip, files):
    """`install.provides`: the capabilities of the extensions (rust/ext/<name>) a listing brings."""
    names = sorted({m.group(1) for m in (re.match(r"rust/ext/([a-z][a-z0-9_-]*)/", f) for f in files) if m})
    return [c for c in source_capabilities(repo, tip, only=names) if len(c) <= 160][:60] if names else []
