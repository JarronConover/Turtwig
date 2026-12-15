"""Runs the checks of templates again on an a.box core that was just built: the ones the store sends with a core check, and the
ones this box has when it gets a core update (store-contract.md sections 2 and 5).

Each runs by itself, in a test copy, as the box checks any result another runner made (store-checkout's verify_loop, which fixes
nothing then). What says nothing about the core (no agent, a page of the web it can't reach, the Mac's display) is `not_run`,
never a failure."""
import argparse
import shutil
import time

import store_core as core

sc = core.sc
MOST = 20
HOURS = 2  # for all of them: a person's own order waits for an update, and a maintainer for a check
USD = 5  # for each, inside what the box spends in a day (`store.budget`)
SLUG_LEN = 120
NOT_RUN_LEN = 1000


def short(n):
    return f"c0de{n:04x}"  # like the first block of an order's id, which is what store-checkout-instance takes


def row(kind, slug, title, revision, pieces, checks, why=None):
    return {"itemType": kind, "slug": slug, "title": sc.clean_text(title, 160) or slug, "revision": revision, "pieces": pieces, "checks": checks, "why": why}


def sent(raw):
    """The templates a core check came with, every value checked. One this box can't run keeps its place and says why."""
    if raw is None:
        return []
    if not isinstance(raw, list) or len(raw) > 50:
        raise sc.Refused("the templates to check are not a list this box can read")
    out = []
    for t in raw[:MOST]:
        kind, slug, rev = (t.get("itemType"), t.get("slug"), t.get("revision")) if isinstance(t, dict) else (None, None, None)
        if kind not in ("feature", "engine_update") or not isinstance(slug, str) or len(slug) > SLUG_LEN or not sc.LISTING_SLUG_RE.match(slug) \
                or not isinstance(rev, str) or not 1 <= len(rev) <= 64 or sc.clean_text(rev, 64) != rev:
            raise sc.Refused("a template to check has no name this box can read")
        inst = t.get("install") if isinstance(t.get("install"), dict) else {}
        refused = []
        pieces = sc.checked_pieces(inst.get("pieces") if isinstance(inst.get("pieces"), list) else [], refused)
        why = (f"This box refuses part of it: {refused[0]}" if refused else
               "It brings code for a.box itself, which needs a build of its own" if any(p.get("kind") == "commits" for p in pieces) else
               "It has nothing to put in a box" if not pieces else None)
        out.append(row(kind, slug, t.get("title"), rev, pieces, sc.plan_checks(inst.get("behaviorChecks")), why))
    return out


def installed(box):
    """The templates in this box now, newest first, with the checks they went in with. Their pieces are in the box's settings and
    code already, so none is put in again."""
    out, seen = [], set()
    for d, s, _ in reversed(sc.box_runs(box)):
        order, gone = sc.read_json_file(d / "order.json") or {}, sc.taken_out(box, d, s)
        if core.is_core_order(order) or sc.order_kind(order) not in ("install", "update"):
            continue
        plan = sc.read_json_file(d / "plan.json") or {}
        for it in order.get("items") or []:
            key = sc.listing_key(it)
            if key in seen:
                continue
            seen.add(key)
            checks = sc.plan_checks(sc.planned_item(plan, it).get("checks") or (it.get("install") or {}).get("behaviorChecks"))
            if key not in gone and checks:
                out.append(row(it.get("itemType") or "feature", str(it.get("slug")), it.get("title"), str(sc.item_revision(it) or ""), [], checks))
    return out


def clear(box):
    """Ends what a run of these left: its test instance, its worktree and its branch."""
    for d in box.runs.glob("c0de00??"):
        run = sc.read_json_file(d / "order.json") or {}
        if run.get("partOf") != "core":
            continue
        r = sc.Run(box, run)
        sc.stop_instance(r)
        drop(box, r)


def drop(box, run):
    if run.worktree.exists():
        sc.git(box.repo, "worktree", "remove", "--force", str(run.worktree))
        shutil.rmtree(run.worktree, ignore_errors=True)
    sc.git(box.repo, "worktree", "prune")
    sc.git(box.repo, "branch", "-D", run.branch)
    shutil.rmtree(sc.order_builds(run), ignore_errors=True)


def passes(box):
    return box.runs / "core-templates.json"


def key_of(box, t, sha):
    """What a pass is a pass of: the template, its checks, the code of that core and (for one that is in the box) its settings."""
    tree = sc.git(box.repo, "rev-parse", "--verify", "--end-of-options", f"{sha}^{{tree}}")[1].strip()
    return sc.sha256_text("\n".join([t["itemType"], t["slug"], tree, sc.package_key(t["pieces"], t["checks"]), "" if t["pieces"] else str(sc.settings_hash(box))]))


def run_all(box, templates, sha, binary, says=lambda n, of, title: None):
    """[{itemType, slug, title, revision, status, failedCheckIds, note}] for each, on the core `sha` that `binary` was built of."""
    clear(box)
    ends, out = time.time() + HOURS * 3600, []
    known = sc.read_json_file(passes(box)) or {}
    agent = sc.connected_agent(box)
    no_agent = sc.NO_AGENT if not agent else sc.agent_refusal(agent)
    for n, t in enumerate(templates):
        status, failed, key = "not_run", [], None
        note = (t["why"] or ("It has no checks" if not t["checks"] else None) or ("More templates than one check runs" if n >= MOST else None)
                or ("The time for checking templates ran out" if time.time() > ends else None))
        if not note:
            try:
                t = {**t, "pieces": sc.with_sources(t["pieces"])}
                key = key_of(box, t, sha)
            except (RuntimeError, sc.Refused, OSError) as e:
                note = f"What it brings could not be fetched: {core.scrub(e, 300)}"
        if key in known:
            status, note = "passed", None
        elif not note and no_agent:
            note = no_agent
        elif not note:
            says(n + 1, len(templates), t["title"])
            status, failed, note = one(box, t, n, sha, binary, ends)
            if status == "passed":
                known = {**known, key: sc.now()}
                sc.write_json(passes(box), dict(list(known.items())[-200:]))
        out.append({**{k: t[k] for k in ("itemType", "slug", "title", "revision")}, "status": status, "failedCheckIds": failed[:50],
                    "note": core.scrub(note, NOT_RUN_LEN) if note else None})
    return out


def one(box, t, n, sha, binary, ends):
    """(status, ids of the checks that fail, why) of one template on a built core."""
    name = short(n)
    item = {"itemType": t["itemType"], "slug": t["slug"], "title": t["title"], "install": {"pieces": t["pieces"], "behaviorChecks": t["checks"]}}
    # `partOf`: a run of another one, so the app shows none of its own.
    order = {"id": name, "items": [item], "userPreferences": "", "localOnly": True, "partOf": "core"}
    shutil.rmtree(box.runs / name, ignore_errors=True)
    run = sc.Run(box, order, store=None)
    run.check_only, run.display_by = True, min(ends, time.time() + 15 * 60)
    run.budget = sc.Budget.for_run(box, (f"verify.usd={USD}", f"total_usd={USD}"))
    plan = {"summary": f"Check {t['title']} on a.box core {sha[:12]}", "steps": [], "coreSha": sha,
            "items": [{"slug": t["slug"], "pieces": t["pieces"], "checks": t["checks"], "dropped": [], "risks": []}]}
    try:
        run.set("verifying", plan["summary"], local=True)
        run.save("plan.json", plan)
        shutil.rmtree(sc.order_builds(run), ignore_errors=True)
        sc.mark_builds(run)
        sc.make_worktree(run, [], base=sha)
        run.report["baseCommitSha"] = sha
        built = sc.target_dir(run) / "release/agent-box"
        built.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(binary, built)
        sc.hold_engine(run, False)  # none of these brings code, so the checkout stays what was built
        sc.hold_crates(run, t["pieces"])
        sc.write_pieces(run, plan)
        results, _, _ = sc.verify_loop(box, run, plan, argparse.Namespace(rounds=2, agent_timeout=max(60, min(3600, int(ends - time.time())))))
        if run.report.get("pendingChecks"):
            return "not_run", [], "This box can't run an a.box test copy"
        return ("passed", [], None) if results else ("not_run", [], "Nothing came back from its checks")
    except sc.ChecksFailed as e:
        bad = [c for c in e.results if not c.get("passed") and not c.get("undone")]
        if bad:
            return "failed", [str(c.get("id")) for c in bad], "; ".join(f"{c.get('id')}: {c.get('note')}" for c in bad)
        return "not_run", [], "Not every check could be done: " + "; ".join(f"{c.get('id')}: {c.get('note')}" for c in e.results if not c.get("passed"))
    except SystemExit:
        return "not_run", [], run.report.get("notRun") or run.report.get("message") or "It stopped"
    except (RuntimeError, sc.Refused, OSError, shutil.Error) as e:
        return "not_run", [], f"It could not be tried here: {e}"
    finally:
        sc.stop_instance(run)
        drop(box, run)
        last = run.report.get("status")
        run.report["status"] = last if last in ("failed", "yielded") else "verified"
        sc.write_json(run.dir / "status.json", {**(run.load("status.json") or {}), "status": run.report["status"], "at": sc.now(), "pid": None})


def in_words(results):
    """What a person reads of it: how many work, which don't, and which were not tried."""
    by = {s: [r for r in results if r["status"] == s] for s in ("passed", "failed", "not_run")}
    names = lambda rows: ", ".join(r["title"] for r in rows[:5]) + (f" and {len(rows) - 5} more" if len(rows) > 5 else "")
    out = []
    if by["passed"]:
        out.append(f"The checks of {len(by['passed'])} installed template{'s' if len(by['passed']) > 1 else ''} passed on it")
    if by["failed"]:
        out.append(f"No longer working: {names(by['failed'])} ({by['failed'][0]['note']})"[:700])
    if by["not_run"]:
        out.append(f"Not run again: {names(by['not_run'])} ({by['not_run'][0]['note']})"[:700])
    return ". ".join(out)
