"""Moves an a.box fork onto core, and back.

  core move plan [--from DIR]    look only: what's yours in that fork, where each change goes, and what can't be placed
  core move apply [--from DIR]   make a new checkout on core with your changes on it and a copy of your settings, build it and
                                 open it in a test copy. Your a.box and its folder stay as they are.
       --leave-out PATH          go without your change to a file that has no place (it's kept as a patch). May be repeated
       --resolved                go on after you settled the conflicts, or fixed the build, in that checkout
  core move try [--stop]         open the test copy in a window and look around (on a Mac)
  core move adopt                switch your a.box over: its folder, its settings, then a rebuild
  core move undo                 before adopt: throw the new checkout away. After it: everything back as it was

--from is the fork's checkout (default: this one). A fork without bin/core is moved from a fresh core checkout:
`~/dev/abox-core/bin/core move plan --from ~/dev/agent-box`. Chats, transcripts and the daemon's database are never touched.
"""
import contextlib
import fcntl
import os
import re
import shutil
import subprocess
import sys
import tempfile
from collections import Counter
from pathlib import Path

import abxcfg
import corelib
import settings_port
from core_carry import Carry, Scratch
from corelib import (CORE_NAME_RE, LOCKFILE, Box, GitError, Refused, build_and_check, contains, extensions_in, git, git_ok,
                     manifest_text, merge_base, now, plural, read_json, rebuild, rev, say, sc, shown_url, write_json)
from jsonc import jsonc_load, top_insert, value_span, write_settings

CLASSIC = "abox-classic"  # the layer that is a.box as it was before core
ABOX_NAME_RE = re.compile(r"(^|[/:])tj15/a\.box(\.git)?/?$")  # the repo forks came from before core had its own
FIRST_START_KEYS = ("layers", "agent")  # what a.box itself writes into settings.jsonc the first time it starts on core
NOTE = "From your fork: your edits to a.box's default settings"
SKIP_COPY = {"inspect.json", "snapshot.png", "run.json", "run.d", "results", "activity.log", "cache", "problems.txt"}
MANY = 200  # commits: past this they go over as one per kind


def options(p, common):
    sub = p.add_subparsers(dest="step", required=True, metavar="STEP")
    for name in ("plan", "apply", "try", "adopt", "undo"):
        s = sub.add_parser(name, parents=[common])
        if name in ("plan", "apply"):
            s.add_argument("--from", dest="fork", metavar="DIR", help="the fork's checkout (default: this one, or the one your a.box is built from when this is core with nothing of yours in it)")
            s.add_argument("--base", metavar="SHA", help="the commit the fork started from, when it can't be worked out")
            s.add_argument("--leave-out", action="append", default=[], metavar="PATH")
        if name == "apply":
            s.add_argument("--resolved", action="store_true")
        if name == "try":
            s.add_argument("--stop", action="store_true")
        if name in ("adopt", "undo"):
            s.add_argument("--no-relaunch", action="store_true", help="rebuild, but leave the running a.box and its daemon alone")


def run(args, repo, settings):
    os.environ["GIT_OPTIONAL_LOCKS"] = "0"  # looking at a checkout never writes its index
    repo = Path(repo).expanduser().resolve()
    if args.step == "plan":  # only looks
        return plan(args, repo, settings)
    with one_step(Box(repo, settings).state):
        return {"apply": apply, "try": try_out, "adopt": adopt, "undo": undo}[args.step](args, repo, settings)


@contextlib.contextmanager
def one_step(state):
    """One step of a move at a time: two would write the same checkout and state.json."""
    state.mkdir(parents=True, exist_ok=True)
    with open(state / "move.lock", "a") as fh:
        try:
            fcntl.flock(fh, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            raise Refused("busy", "Another step of this move is still running. Try again when it's done.") from None
        yield


# ---------------------------------------------------------------- the fork

class Fork:
    """The checkout to move: its main, and what is uncommitted in it."""

    def __init__(self, path, settings):
        path = Path(path).expanduser()
        if not git_ok(path, "rev-parse", "--git-dir"):
            raise Refused("not_a_checkout", f"{path} isn't a git checkout.")
        self.path = Path(git(path, "rev-parse", "--show-toplevel")).resolve()
        self.box = Box(self.path, settings)
        self.branch = self.box.main_branch()
        self.main = self.box.main()
        if not self.main or not sc.is_abox(self.path, self.main):
            raise Refused("not_abox", f"{self.path} isn't an a.box checkout.")

    def author(self):
        name, email = (git(self.path, "config", f"user.{k}", ok=(0, 1)) for k in ("name", "email"))
        return {"name": name or "a.box", "email": email or "core-move@a.box.invalid"}


def whose(args, repo, settings):
    """The checkout to move: `--from`, else this one. Core as it was just cloned has nothing to move, so there it's the one a.box
    is built from."""
    if args.fork or getattr(args, "repo", None):
        return args.fork or repo
    here = Box(repo, settings)
    try:
        name, _ = here.core_remote()
        newest = rev(repo, f"refs/remotes/{name}/main")
        if not newest or not contains(repo, newest, here.main()):
            return repo
    except (Refused, GitError):
        return repo
    for d in (corelib.source_of(settings), Path("~/agent-box").expanduser()):
        if d.is_dir() and git_ok(d, "rev-parse", "--git-dir") and sc.is_abox(d, "HEAD"):
            return d
    return repo


def core_commit(tool, scratch, fetch=True):
    """core's newest main, fetched into the scratch repo: (sha, url)."""
    name, url = tool.core_remote()
    where = git(tool.repo, "config", "--get", f"remote.{name}.url")
    if fetch:
        say(f"Fetching core from {shown_url(url)}")
        src = where if re.match(r"^(\w+://|[\w.-]+@[\w.-]+:|/)", where) else str((tool.repo / where).resolve())
        try:
            scratch.git("fetch", "-q", "--no-tags", src, "+refs/heads/main:refs/move/core")
            return rev(scratch.path, "refs/move/core"), url
        except GitError as e:
            say(f"  couldn't: {e}")
    known = rev(tool.repo, f"refs/remotes/{name}/main")
    if not known:
        raise Refused("fetch_failed", f"Couldn't fetch core from {shown_url(url)}, and this checkout has no copy of it.")
    say("  going by the core this checkout fetched last")
    return known, url


def start_of(fork, scratch, core, said=None):
    """The commit the fork's own changes start from: where it last had core's main or a.box's own main in it, whichever is
    later. (sha, commits of a.box's main that core doesn't have)."""
    if said:
        base = rev(fork.path, said)
        if not base or not contains(fork.path, fork.main, base):
            raise Refused("bad_base", f"{said} isn't a commit your main contains.")
        return base, []
    found = [merge_base(scratch.path, core, fork.main)]
    for name in git(fork.path, "remote").split():
        url = git(fork.path, "config", "--get", f"remote.{name}.url", ok=(0, 1))
        if ABOX_NAME_RE.search(url) or CORE_NAME_RE.search(url):
            theirs = rev(fork.path, f"refs/remotes/{name}/main")
            found.append(theirs and merge_base(scratch.path, theirs, fork.main))
    found = [f for f in found if f]
    if not found:
        raise Refused("no_history", f"{fork.path} shares no history with a.box or core. If you know the a.box commit it started from, pass --base.")
    base = min(found, key=lambda f: int(git(scratch.path, "rev-list", "--count", f"{f}..{fork.main}")))
    ahead = [] if contains(scratch.path, core, base) else \
        [line[2:] for line in git(scratch.path, "cherry", "-v", core, base).splitlines() if line.startswith("+ ")]
    return base, ahead


# ---------------------------------------------------------------- what goes where

def analyse(fork, tool, scratch, args, settled=None):
    """Everything the move would do, worked out in the scratch repo: commits made there, nothing anywhere else."""
    settled = settled or {}
    core, url = core_commit(tool, scratch) if not settled.get("core") else (settled["core"], tool.core_remote()[1])
    base, ahead = start_of(fork, scratch, core, args.base)
    manifest = scratch.git("show", f"{core}:core-paths.txt") if git_ok(scratch.path, "cat-file", "-e", f"{core}:core-paths.txt") else manifest_text()
    disk, big = scratch.snapshot(fork.path)
    a = {"fork": fork, "core": core, "url": url, "base": base, "ahead": ahead, "disk": disk, "big": big, "conflicts": [], "left_out": [], "items": [],
         "cant": [], "notes": [], "blockers": [], "manifest": manifest}
    on = git(fork.path, "rev-parse", "--abbrev-ref", "HEAD")
    if on != fork.branch:
        a["blockers"].append(f"Your checkout is on the branch {on}. The move takes {fork.branch}: switch to it, or merge your branch into it, first.")
    if any((Path(git(fork.path, "rev-parse", "--absolute-git-dir")) / n).exists() for n in ("MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "rebase-merge", "rebase-apply")):
        a["blockers"].append("A merge or rebase is under way in your checkout. Finish it first.")
    if base == core and fork.main != core:
        a["notes"].append("Your fork already has the newest core in it.")
    main = Carry(scratch, base, fork.main, core, args.leave_out)
    a["commits"], a["grouped"] = [], False
    tip = core
    if settled.get("main"):
        main.conflicts, main.now = [], {p: e[1] for p, e in scratch.diff(core, settled["main"]).items()}
    if main.conflicts:
        a["conflicts"] += [{**c, "stage": "main"} for c in main.conflicts]
        a["marked"] = scratch.tree(core, {**main.now, **{c["to"]: ("100644", c["marked"]) for c in main.conflicts if c.get("marked")}})
    else:
        history = None if settled.get("main") else replay(fork, scratch, base, core, manifest, args.leave_out, main)
        a["grouped"] = history is None
        a["commits"] = history if history is not None else by_kind(fork, scratch, base, core, manifest, main)
        tip = a["commits"][-1]["sha"] if a["commits"] else core
    a["main"], a["tip"] = main, tip
    a["wip"] = None
    if disk != scratch.git("rev-parse", f"{fork.main}^{{tree}}"):
        onto = tip if not main.conflicts else main.tree()
        wip = Carry(scratch, f"{fork.main}^{{tree}}", disk, onto, args.leave_out)
        if settled.get("wip"):
            wip.conflicts, wip.now = [], {p: e[1] for p, e in scratch.diff(tip, settled["wip"]).items()}
        if wip.conflicts and not main.conflicts:
            a["marked"] = scratch.tree(tip, {**wip.now, **{c["to"]: ("100644", c["marked"]) for c in wip.conflicts if c.get("marked")}})
        a["conflicts"] += [{**c, "stage": "wip"} for c in wip.conflicts if not main.conflicts or c["path"] not in {x["path"] for x in main.conflicts}]
        a["wip"] = wip
    for c in (main, a["wip"]):
        a["left_out"] += c.left_out if c else []
        a["notes"] += [n for n in (c.notes if c else []) if n not in a["notes"]]
    port_defaults(a, scratch)
    sort_out(a, scratch)
    return a


def replay(fork, s, base, core, manifest, leave_out, whole):
    """The fork's commits one by one on core, each split by what it changes, with their authors and messages. None when one
    of them doesn't go on by itself, or they don't add up to the same files: then they go over as one commit per kind."""
    shas = s.git("rev-list", "--reverse", "--topo-order", "--no-merges", f"{base}..{fork.main}").split()
    shas = [c for c in shas if not contains(s.path, core, c)]
    if len(shas) > MANY:
        return None
    tip, out = core, []
    for sha in shas:
        parent = s.git("rev-list", "--parents", "-n", "1", sha).split()[1:]
        if not parent:
            return None
        one = Carry(s, parent[0], sha, tip, leave_out)
        if one.conflicts:
            return None
        an, ae, ad, message = s.git("log", "-1", "--format=%an%x00%ae%x00%aI%x00%B", sha).split("\0", 3)
        order = re.search(rf"^{sc.STACK_TRAILER}: ([\w-]+)\s*$", message, re.M)
        parts = {("core", None): one.now} if order else parted(one.now, one.kinds(manifest))
        for (kind, name), changes in parts.items():
            title, _, rest = message.partition("\n")
            if len(parts) > 1:
                message_here = f"{title} ({part_words(kind, name)})\n{rest}"
            else:
                message_here = message
            tip = s.commit(s.tree(tip, changes), tip, message_here, {"name": an, "email": ae, "date": ad}, fork.author())
            out.append({"sha": tip, "from": sha, "title": title, "kind": "order" if order else kind, "name": name, "paths": sorted(changes)})
    return out if s.git("rev-parse", f"{tip}^{{tree}}") == whole.tree() else None


def parted(changes, kinds):
    out = {}
    for p in sorted(changes, key=lambda p: (["core", "extension", "package", "script"].index(kinds[p][0]) if kinds[p][0] in ("core", "extension", "package", "script") else 9, p)):
        kind, name = kinds[p]
        out.setdefault((kind, name if kind != "script" else None), {})[p] = changes[p]
    return out


def part_words(kind, name):
    return {"core": "core part", "extension": f"extension {name}", "package": f"package {name}", "script": "scripts"}.get(kind, "your own files")


def by_kind(fork, s, base, core, manifest, whole):
    """The fork's changes as one commit per kind, crediting everyone who made them."""
    log = [r.split("\0") for r in s.git("log", "--no-merges", "--format=%h%x00%s%x00%an%x00%ae", f"{core}..{fork.main}", f"^{base}").splitlines()]
    people = Counter((n, e) for _, _, n, e in log).most_common()
    author = {"name": people[0][0][0], "email": people[0][0][1]} if people else fork.author()
    tip, out = core, []
    for (kind, name), changes in parted(whole.now, whole.kinds(manifest)).items():
        title = f"Changes from your fork: {part_words(kind, name)}"
        body = "\n".join(f"- {h} {t}" for h, t, _, _ in log[:60])
        credit = "\n".join(f"Co-authored-by: {n} <{e}>" for (n, e), _ in people[1:])
        tip = s.commit(s.tree(tip, changes), tip, f"{title}\n\n{body}\n" + (f"\n{credit}\n" if credit else ""), author, fork.author())
        out.append({"sha": tip, "title": title, "kind": kind, "name": name, "paths": sorted(changes)})
    return out


# ---------------------------------------------------------------- the default settings

def defaults_at(s, tree, layers):
    def read(path):
        try:
            return s.git("show", f"{tree}:{path}")
        except GitError as e:
            raise FileNotFoundError(path) from e
    return abxcfg.app_defaults(layers=layers, read=read)


def new_layers(s, tree, mine):
    """The layers the box has afterwards: its own, or a.box as it was when it never had any."""
    if isinstance(mine.get("layers"), list):
        return mine["layers"], False
    return ([CLASSIC], True) if git_ok(s.path, "cat-file", "-e", f"{tree}:packages/{CLASSIC}/package.json") else ([], False)


def port_defaults(a, s):
    """The fork's edits to the default settings as entries for the person's own settings.jsonc (settings_port)."""
    fork = a["fork"]
    file = fork.box.settings / "settings.jsonc"
    try:
        text = file.read_text() if file.exists() else "{\n}\n"
        mine = jsonc_load(text)
    except ValueError as e:
        a["blockers"].append(f"Your settings.jsonc doesn't parse ({e}). Fix it first.")
        a["port"], a["layers"], a["set_layers"] = None, [], False
        return
    a["layers"], a["set_layers"] = new_layers(s, a["tip"], mine)
    a["port"], a["settings"] = None, mine
    edited = a["edited"] = sorted({x for c in (a["main"], a["wip"]) if c for x in c.defaults})
    had = mine.get("layers") if isinstance(mine.get("layers"), list) else [CLASSIC]  # on a tree from before layers these are left out
    try:
        new = defaults_at(s, a["tip"], a["layers"])
        old = defaults_at(s, a["disk"], had)
        was = defaults_at(s, a["base"], had)
    except ValueError as e:
        a["blockers"].append(f"The default settings in your fork don't parse ({e}). Fix {' and '.join(edited) or 'them'} first.")
        return
    port = settings_port.port(was, old, new, mine) if edited else {"merge": {}, "patch": [], "frozen": [], "both": [], "gone": [], "unplaced": [], "want": new}
    if edited and not port["merge"] and not port["patch"] and not port["gone"] and not port["unplaced"]:
        a["notes"].append("Your edits to the default settings only touch comments, or are in core by now.")
    after, _, a["kept"] = settings_port.write_in(text, port, NOTE)
    a["port"] = port
    got, problems = settings_port.effective(new, jsonc_load(after))
    want, _ = settings_port.effective(port["want"], mine)
    a["port_off"] = settings_port.differs(settings_port.tidy(got), settings_port.tidy(want))
    before = Counter(re.sub(r"^patch\[\d+\]: ", "", p) for p in settings_port.effective(old, mine)[1])
    a["stale"] = [p for p in (re.sub(r"^patch\[\d+\]: ", "", p) for p in problems) if not before[p]]


# ---------------------------------------------------------------- the plan in words

def short(v, n=70):
    t = v if isinstance(v, str) else settings_port.sig(v)
    return t if len(t) <= n else t[:n - 1] + "…"


def sort_out(a, s):
    """items ({what, to, note, paths}), cant ({what, why, blocks}) and notes, from what the analysis found."""
    items, cant, notes = a["items"], a["cant"], a["notes"]
    goes = {"core": "core", "extension": "extension", "package": "template", "script": "template", "order": "kept"}
    note = {"core": "Stays as a commit on your main until it's in core. Worth sending to core.",
            "extension": "Stays as a commit on your main. Can be published as an extension.",
            "package": "Stays as a commit on your main until it's in core, where that package is kept.",
            "script": "a.box doesn't run scripts from its checkout: copy it into your settings' scripts folder to use it, or publish it as a template.",
            "order": "From a store order. Stays on top of your main with its own Undo.",
            "yours": "Stays as a commit on your main."}
    moves = {p: to for c in (a["main"], a["wip"]) if c for p, to in c.moves.items()}
    for c in a["commits"]:
        went = sorted({f"{p} → {t}" for p, ts in moves.items() for t in ts if t in c["paths"] and t != p})
        items.append({"what": c["title"], "to": goes.get(c["kind"], "kept"), **({"name": c["name"]} if c["name"] else {}), "paths": c["paths"], "commit": c["sha"],
                      "note": note.get(c["kind"], note["yours"]) + (f" Moved with core: {'; '.join(went[:4])}." if went else "")})
    if a["wip"] and a["wip"].now:
        for (kind, name), changes in parted(a["wip"].now, a["wip"].kinds(a["manifest"])).items():
            items.append({"what": f"Uncommitted: {', '.join(sorted(changes)[:4])}{' and more' if len(changes) > 4 else ''}", "to": goes.get(kind, "kept"),
                          **({"name": name} if name else {}), "paths": sorted(changes), "note": "Stays uncommitted."})
    for c in (a["main"], a["wip"]):
        for n, p in (c.added if c else {}).items():
            items.append({"what": f"The extension {n} compiled in", "to": "kept", "paths": [p], "note": "Added to core's list with bin/ext."})
        for n in c.dropped if c else []:
            items.append({"what": f"The extension {n} left out", "to": "kept", "paths": [], "note": "Taken off core's list with bin/ext."})
    port = a.get("port")
    if port:
        where = "Now in your settings.jsonc, so a.box's updates to the rest still reach you."
        for path, v in settings_port_leaves(port["merge"]):
            items.append({"what": f"Default setting {path}: {'taken out' if v is None else short(v)}", "to": "template", "paths": a["edited"], "note": where})
        for op in port["patch"]:
            what = next((k for k in ("insert", "remove", "move", "set") if k in op), "set")
            named = op.get("id") or (op["insert"].get("id") or op["insert"].get("type") or "a node" if what == "insert" else "")
            items.append({"what": f"Default layout: {dict(insert='added', remove='removed', move='moved', set='changed')[what]} {named}", "to": "template",
                          "paths": a["edited"], "note": where})
        for f in port["frozen"]:
            notes.append(f"Your settings now hold all of the list {f}, because what you changed in it has no id. a.box's later changes to that one list won't reach you.")
        for b in port["both"][:20]:
            notes.append(f"Core changed {b} too. Yours is used.")
        for k in a["kept"][:20]:
            notes.append(f"Your settings.jsonc already sets {k}, so that stays and the fork's default for it goes.")
        for g in port["gone"]:
            cant.append({"what": f"Default setting {g['path']}: {short(g['value'])}", "why": "core no longer has that setting or node", "blocks": False, "value": g["value"]})
        for u in port["unplaced"]:
            cant.append({"what": f"Default setting {u['path']}", "why": "it can't be said as settings of your own", "blocks": False, "value": u["value"]})
        if a["port_off"] and not port["unplaced"]:
            notes.append(f"Worth a look in the test copy: {', '.join(a['port_off'][:6])} may come out a little different, because your settings and the edits overlap.")
    mine = a.get("settings")
    if mine is not None:
        scripts = fork_scripts(a["fork"].box)
        own = [plural(len([k for k in mine if k not in ('patch', '$schema')]), "section")] + ([plural(len(mine["patch"]), "layout patch", "layout patches")] if mine.get("patch") else []) \
            + ([plural(len(scripts), "script")] if scripts else [])
        if mine or scripts:
            items.append({"what": f"Your settings folder: {', '.join(own)}", "to": "kept", "paths": [], "note": "Stays as it is. Any of it can be published as a template later."})
    for p in a.get("stale") or []:
        cant.append({"what": f"A layout patch in your settings ({p})", "why": "core no longer has that node", "blocks": False})
    for c in a["conflicts"]:
        cant.append({"what": c["path"] + (f" (now {c['to']})" if c.get("to") and c["to"] != c["path"] else ""), "why": c["why"], "blocks": True, "path": c["path"], "patch": c["patch"]})
    for x in a["left_out"]:
        cant.append({"what": x["path"], "why": "left out, as you asked; kept as a patch", "blocks": False, "path": x["path"], "patch": x["patch"]})
    for p in a["big"][:10]:
        notes.append(f"{p} isn't carried (too big, or a repo of its own). It stays where it is in your folder.")
    landed = [p for c in (a["main"], a["wip"]) if c for p in c.landed]
    if landed:
        notes.append(f"Already in core: {', '.join(landed[:6])}{' and more' if len(landed) > 6 else ''}.")
    if a["ahead"]:
        notes.append(f"Your fork has {plural(len(a['ahead']), 'commit')} of a.box's own that core doesn't have yet, so you'd be without "
                     f"{'it' if len(a['ahead']) == 1 else 'them'} until core does: " + "; ".join(x.split(' ', 1)[1] for x in a["ahead"][:5]) + (" and more." if len(a["ahead"]) > 5 else "."))
    if a["grouped"] and not a["conflicts"] and any("from" not in c for c in a["commits"]):
        notes.append("Your commits go over as one commit per kind, because they don't go onto core one by one. Each lists the commits it came from.")


def settings_port_leaves(merge, path=()):
    out = []
    for k, v in merge.items():
        if isinstance(v, dict) and v and len(path) < 2 and path not in (("views",), ("components",)):
            out += settings_port_leaves(v, (*path, k))
        elif isinstance(v, list) and path + (k,) in (("keys",), ("commands",)):
            out += [(f"{k}: {e.get('key') or e.get('label') or e.get('id')}", None if settings_port.asleep(k, e) else e.get("do")) for e in v]
        else:
            out.append((settings_port.words((*path, k)), v))
    return out


def fork_scripts(box):
    return sorted(p.name for p in (box.settings / "scripts").glob("*.rs")) if (box.settings / "scripts").is_dir() else []


KINDS = (("core", "To core (changes to a.box itself)"), ("extension", "Extensions"), ("template", "Templates and settings"), ("kept", "Yours, kept as it is"))


def words_of(a):
    fork, out = a["fork"], []
    own = int(git(a["scratch"], "rev-list", "--count", "--no-merges", f"{a['base']}..{fork.main}"))
    out.append(f"{fork.path}: {plural(own, 'commit')} of your own" + (", and uncommitted changes" if a["wip"] else "")
               + f", on a.box {a['base'][:10]} ({git(a['scratch'], 'log', '-1', '--format=%cs', a['base'])}). Core is at {a['core'][:10]}.")
    for kind, title in KINDS:
        rows = [i for i in a["items"] if i["to"] == kind]
        if rows:
            out += ["", f"{title}:"] + [f"  - {i['what']}" + (f" [{i['name']}]" if i.get("name") else "") for i in rows[:25]]
            if len(rows) > 25:
                out.append(f"  … and {len(rows) - 25} more (--json lists all)")
    if a["cant"]:
        out += ["", "No place found for:"] + [f"  - {c['what']}: {c['why']}" for c in a["cant"][:25]]
    if a["notes"]:
        out += ["", "Good to know:"] + [f"  - {n}" for n in a["notes"]]
    return out


def result(a, **more):
    return {"fork": {"path": str(a["fork"].path), "mainSha": a["fork"].main, "base": a["base"], "uncommitted": bool(a["wip"])},
            "core": {"sha": a["core"], "url": shown_url(a["url"])}, "layers": a["layers"], "items": a["items"], "cantPlace": a["cant"], "notes": a["notes"],
            "blockers": a["blockers"], **more}


def again(step, fork, tool):
    """The command for the next step, as it can be pasted."""
    return f"{tool}/bin/core move {step}" + (f" --from {fork}" if Path(fork) != Path(tool) and step.startswith(("plan", "apply")) else "")


def plan(args, repo, settings):
    tool = Box(repo, settings)
    fork = Fork(whose(args, repo, settings), settings)
    with tempfile.TemporaryDirectory(prefix="core-move-") as d:
        s = Scratch(Path(d) / "scratch.git", fork.path, tool.repo)
        a = analyse(fork, tool, s, args)
        a["scratch"] = s.path
        text = words_of(a)
        blocks = [c for c in a["cant"] if c["blocks"]]
        text.append("")
        if a["blockers"]:
            text += ["Before you can move:"] + [f"  - {b}" for b in a["blockers"]]
        else:
            if blocks:
                text.append(f"{plural(len(blocks), 'file')} need{'s' if len(blocks) == 1 else ''} a decision. `apply` sets up the checkout where you, or your agent, settle "
                            "that; or leave a change out with --leave-out PATH.")
            text.append(f"Nothing was changed. Next: {again('apply', fork.path, repo)}")
        return result(a, status="planned", text="\n".join(text))


# ---------------------------------------------------------------- apply: a new checkout and a copy of the settings

class Move:
    """The move under way on this box: its folder, and state.json in it."""

    def __init__(self, box):
        self.dir = box.state / "move"
        self.file, self.checkout, self.settings = self.dir / "state.json", self.dir / "checkout", self.dir / "settings"
        self.state = read_json(self.file)

    def save(self, **more):
        self.state = {**(self.state or {}), **more}
        write_json(self.file, self.state)

    def need(self, *phases):
        if not self.state:
            raise Refused("no_move", "No move is under way. Start with: bin/core move plan")
        if phases and self.state["phase"] not in phases:
            raise Refused("wrong_step", {"conflicts": "There are conflicts to settle first: bin/core move apply --resolved goes on after that.",
                                         "build_failed": "The new checkout doesn't work yet: bin/core move apply --resolved goes on once it's fixed.",
                                         "adopted": "Your box is moved already. bin/core move undo takes it back.",
                                         "adopting": "A switch-over stopped halfway. bin/core move undo puts everything back.",
                                         "ready": "The new checkout is ready. Next: bin/core move adopt"}.get(self.state["phase"], "Not at this point."))


def drop_tree(path):
    if Path(path).exists():
        shutil.rmtree(path)


def apply(args, repo, settings):
    tool = Box(repo, settings)
    move = Move(tool)
    if move.state and move.state["phase"] in ("adopted", "adopting"):
        move.need("none")
    if args.resolved:
        move.need("conflicts", "build_failed")
        fork = Fork(move.state["fork"], settings)
        args.leave_out = sorted({*move.state["leave_out"], *args.leave_out})
        args.base = move.state.get("said_base")
    else:
        fork = Fork(whose(args, repo, settings), settings)
        drop_tree(move.dir)
        move.dir.mkdir(parents=True, mode=0o700)
        move.state = None
    s = Scratch(move.dir / "scratch.git", fork.path, tool.repo)
    settled = {}
    if args.resolved:
        settled = {**(move.state.get("settled") or {}), "core": move.state["core"]}
        if fork.main != move.state["main"] or s.snapshot(fork.path)[0] != move.state["disk"]:
            raise Refused("changed", f"Your fork changed since. Start again: {again('apply', fork.path, repo)}")
        if move.state["phase"] == "build_failed":
            return build_it(move, fork, repo, fixed(move, fork, s))
        for f in move.state["files"]:  # going without your change to one: core's version of it again
            if f["path"] in args.leave_out:
                git(move.checkout, "checkout", "-q", "HEAD", "--", f["to"])
        left = marked_files(move)
        if left:
            raise Refused("unsettled", f"Still to settle in {move.checkout}: {', '.join(left[:6])}")
        settled[move.state["stage"]] = s.snapshot(move.checkout)[0]
    a = analyse(fork, tool, s, args, settled)
    a["scratch"] = s.path
    if a["blockers"]:
        drop_tree(move.dir)
        raise Refused("blocked", " ".join(a["blockers"]) + " Nothing was changed.")
    said = {"fork": str(fork.path), "main": fork.main, "branch": fork.branch, "disk": a["disk"], "base": a["base"], "said_base": args.base, "core": a["core"],
            "url": a["url"], "leave_out": args.leave_out, "settled": settled, "tool": str(repo), "layers": a["layers"] if a["set_layers"] else None,
            "port": {k: a["port"][k] for k in ("merge", "patch")}, "moved": moved(a), "summary": words_of(a),
            "orders_script": git_ok(fork.path, "cat-file", "-e", f"{fork.main}:scripts/store_orders.rs")}
    keep_left(move, a)
    checkout_at(move, s, a["tip"], a)
    if a["conflicts"]:
        stage = a["conflicts"][0]["stage"]
        now_there = [c for c in a["conflicts"] if c["stage"] == stage]
        fill(move.checkout, s, a["tip"], a["marked"])
        move.save(**said, phase="conflicts", stage=stage, files=[{"path": c["path"], "to": c["to"]} for c in now_there if c.get("marked")], at=now())
        text = [f"{plural(len(now_there), 'file')} of yours need{'s' if len(now_there) == 1 else ''} a decision. Nothing in your a.box changed.", ""]
        for c in now_there:
            text.append(f"  - {c['path']}: {c['why']}." + (f" Both versions are in {move.checkout / c['to']}, between <<<<<<< and >>>>>>>." if c.get("marked")
                                                           else f" Your change is in {patch_file(move, c['path'])}."))
        text += ["", f"Settle them in {move.checkout} (your agent can), then: {again('apply --resolved', repo, repo)}",
                 f"Or go without one: {again('apply --resolved', repo, repo)} --leave-out PATH (it stays saved as a patch)."]
        return result(a, status="conflicts", checkout=str(move.checkout), conflicts=[{k: c[k] for k in ("path", "to", "why") if c.get(k)} for c in now_there], text="\n".join(text))
    move.save(**said, phase="build_failed", at=now())
    new_main, wip = compile_in(move, s, a)
    copy_settings(move, fork)
    out = build_it(move, fork, repo, (new_main, wip))
    return {**result(a), **out}


def moved(a):
    """What went where, as the store's report takes it (store-contract.md §7)."""
    return [{"what": i["what"][:200], "to": i["to"], **({"note": i["note"][:300]} if i.get("note") else {})} for i in a["items"]][:200]


def patch_file(move, path):
    return move.dir / "left-out" / (path.replace("/", "__") + ".patch")


def keep_left(move, a):
    """What has no place is kept beside the move, so nothing is lost: patches, and settings as JSON."""
    for c in a["cant"]:
        if c.get("patch"):
            f = patch_file(move, c["path"])
            f.parent.mkdir(exist_ok=True)
            f.write_text(c["patch"] + "\n", errors="surrogateescape")
    rest = [{"what": c["what"], "why": c["why"], "value": c["value"]} for c in a["cant"] if "value" in c]
    if rest:
        (move.dir / "left-out").mkdir(exist_ok=True)
        write_json(move.dir / "left-out/settings.json", rest)


def checkout_at(move, s, tip, a):
    """The new checkout on `tip`, from the scratch repo, with core as its origin and no way to push."""
    if not (move.checkout / ".git").exists():
        subprocess.run(["git", "init", "-q", "-b", "main", str(move.checkout)], check=True, capture_output=True, env=corelib.git_env())
        git(move.checkout, "remote", "add", "origin", a["url"])
        git(move.checkout, "config", "remote.origin.pushurl", "no-push://a-move-never-pushes")
        for k, v in a["fork"].author().items():
            git(move.checkout, "config", f"user.{k}", v)
    s.git("update-ref", "refs/move/tip", tip)
    s.git("update-ref", "refs/move/core", a["core"])
    git(move.checkout, "fetch", "-q", "--no-tags", str(s.path), "+refs/move/*:refs/move/*")
    git(move.checkout, "update-ref", "refs/remotes/origin/main", a["core"])
    git(move.checkout, "checkout", "-q", "-f", "-B", "main", "refs/move/tip")
    git(move.checkout, "clean", "-fdq")


def fill(checkout, s, old, new):
    """Writes what differs between two trees into the checkout's files, uncommitted."""
    for p, (_, e) in s.diff(old, new).items():
        f = Path(checkout) / p
        if f.is_symlink() or f.exists():
            f.unlink()
        if not e:
            continue
        f.parent.mkdir(parents=True, exist_ok=True)
        if e[0] == "120000":
            f.symlink_to(os.fsdecode(s.blob(e[1])))
        else:
            f.write_bytes(s.blob(e[1]))
            f.chmod(0o755 if e[0] == "100755" else 0o644)


def marked_files(move):
    return [p for p in (f["to"] for f in move.state.get("files") or []) if (move.checkout / p).is_file()
            and re.search(rb"(?m)^(<{7}|>{7}|\|{7}) ", (move.checkout / p).read_bytes())]


def compile_in(move, s, a):
    """The extensions your fork compiled in, through bin/ext, then your uncommitted changes on top: (main, tree on disk)."""
    for c, title in ((a["main"], "Compile in your extensions"), (a["wip"], None)):
        if c is None:
            continue
        if c is a["wip"]:
            fill(move.checkout, s, a["tip"], s.tree(a["tip"], c.now))
        if c.added or c.dropped:
            f = move.checkout / "rust/extensions.toml"
            if not f.is_file():
                raise Refused("no_ext", "Your fork has extensions, and this core can't compile them in (no rust/extensions.toml).")
            have = extensions_in(f.read_text())
            set_extensions(move.checkout, {**{n: p for n, p in have.items() if n not in c.dropped}, **c.added})
            if title:
                git(move.checkout, "add", "-A", "--", "rust")
                if not git_ok(move.checkout, "diff", "--cached", "--quiet"):
                    git(move.checkout, "commit", "-q", "-m", title)
    return rev(move.checkout, "HEAD"), s.snapshot(move.checkout)[0]


def set_extensions(checkout, want):
    tool = Path(checkout) / "bin/ext"
    have = extensions_in((Path(checkout) / "rust/extensions.toml").read_text())
    for cmd in [["remove", n] for n in have if n not in want] + [["add", n, p] for n, p in want.items() if have.get(n) != p] + [["sync"]]:
        r = subprocess.run([sys.executable, "-B", str(tool), *cmd], capture_output=True, text=True)
        if r.returncode:
            raise GitError(f"bin/ext {' '.join(cmd)}: {corelib.last_line(r.stderr or r.stdout)}")


def copy_settings(move, fork):
    """A copy of the settings folder as it will be, for the test copy: never store.json's tokens, nor a.box's own scratch files."""
    src = fork.box.settings
    drop_tree(move.settings)
    move.settings.mkdir(mode=0o700)
    if src.is_dir():
        shutil.copytree(src, move.settings, dirs_exist_ok=True, symlinks=True,
                        ignore=lambda d, names: [n for n in names if Path(d) == src and n in (*sc.SETTINGS_COPY_SKIP, *SKIP_COPY)])
    f = move.settings / "settings.jsonc"
    text, _ = settings_after(f.read_text() if f.exists() else "", move.state)
    f.write_text(text)


def settings_after(text, state):
    """settings.jsonc's text with the fork's edits to the defaults and its layers in it, and the changes made."""
    text, changes, _ = settings_port.write_in(text, state["port"], NOTE)
    if state["layers"] and value_span(text, ["layers"]) is None:
        text = top_insert(text, "layers", state["layers"])
        changes.append({"kind": "leaf", "path": ["layers"], "had": False, "after": state["layers"]})
    return text, changes


def fixed(move, fork, s):
    """What was fixed by hand in the new checkout after a failed build, as a commit of its own: (main, tree on disk)."""
    disk = s.snapshot(move.checkout)[0]
    was = move.state.get("new_disk")
    if disk == was:
        return move.state["new_main"], disk
    c = Carry(s, was, disk, move.state["new_main"])
    if c.conflicts:
        raise Refused("unsettled", f"Your fixes touch the same lines as your uncommitted changes in {c.conflicts[0]['path']}. Commit them in {move.checkout} yourself, then run this again.")
    tree = s.git("rev-parse", f"{move.state['new_main']}^{{tree}}")
    new = c.tree()
    if c.added or c.dropped or new == tree:
        return move.state["new_main"], disk
    tip = s.commit(new, move.state["new_main"], "Fixes for the move onto core\n", fork.author(), fork.author())
    s.git("update-ref", "refs/move/tip", tip)
    git(move.checkout, "fetch", "-q", str(s.path), "+refs/move/tip:refs/move/tip")
    git(move.checkout, "reset", "-q", "--soft", tip)
    git(move.checkout, "reset", "-q")
    return tip, disk


def build_it(move, fork, repo, made):
    new_main, disk = made
    Scratch(move.dir / "scratch.git", fork.path, repo, move.checkout)  # the checkout's own commits, for a later --resolved
    move.save(phase="build_failed", new_main=new_main, new_disk=disk)
    log = move.dir / "build.log"
    test_box = Box(fork.path, move.settings)
    bad, why = build_and_check(test_box, move.checkout, log, "core-move")
    if bad:
        return {"status": bad, "checkout": str(move.checkout), "log": str(log), "text": f"Your changes are on core, but it {'does not build' if bad == 'build_failed' else 'opens with problems'}: "
                f"{why}\nDetails: {log}\n\nFix it in {move.checkout} (your agent can), then: {again('apply --resolved', repo, repo)}\nNothing in your a.box changed."}
    if git(move.checkout, "status", "--porcelain", "--", LOCKFILE) and LOCKFILE not in (Counter(p for p in changed_by_wip(move))):
        git(move.checkout, "commit", "-q", "-m", "Bring Cargo.lock up to date", "--", LOCKFILE)
        new_main = rev(move.checkout, "HEAD")
    disk = Scratch(move.dir / "scratch.git", fork.path, repo, move.checkout).snapshot(move.checkout)[0]
    move.save(phase="ready", new_main=new_main, new_disk=disk, built=now())
    text = ["", f"Your changes are on core in {move.checkout}. It builds, and a test copy of your box opens on it.", "Nothing in your a.box changed yet.", ""]
    if sys.platform == "darwin":
        text.append(f"Look around in it: {again('try', repo, repo)}")
    text += [f"Switch over: {again('adopt', repo, repo)}", f"Forget about it: {again('undo', repo, repo)}"]
    return {"status": "ready", "checkout": str(move.checkout), "settingsCopy": str(move.settings), "newMainSha": new_main, "text": "\n".join([*move.state["summary"], *text])}


def changed_by_wip(move):
    return [p for p in git(move.checkout, "diff", "--name-only", "-z", "HEAD").split("\0") if p and p != LOCKFILE]


def try_out(args, repo, settings):
    """The test copy in a window: its own daemon, home and settings, so it never reaches your chats (store-checkout's test instance)."""
    tool = Box(repo, settings)
    move = Move(tool)
    move.need("ready")
    run = corelib.CheckRun(Box(move.state["fork"], move.settings), move.checkout, "core-move")
    if args.stop:
        sc.stop_instance(run)
        return {"status": "stopped", "text": "The test copy is closed."}
    if sys.platform != "darwin":
        raise Refused("not_a_mac", "The test copy opens on a Mac.")
    if not sc.build_binary(run).exists():
        sc.build(run)
    sc.prep_test_settings(run, run.test_dir, with_pieces=False)
    write_json(run.test_dir / "window.json", {"x": 80, "y": 80, "width": 1400, "height": 900})
    pid, why = sc.start_instance(run)
    if not pid:
        return {"status": "failed", "text": f"The test copy didn't start: {why}"}
    return {"status": "open", "pid": pid, "text": "The test copy is open. Its chats are stand-ins and its own; yours aren't in it.\n"
            f"Close it: {again('try --stop', repo, repo)}\nSwitch over: {again('adopt', repo, repo)}"}


# ---------------------------------------------------------------- adopt

def stop_after(name):
    """A test stops here, as a crash or a closed laptop would."""
    if os.environ.get("ABOX_CORE_STOP_AFTER") == name:
        os._exit(9)


def put_files(repo, branch, old_tree, new_tree, old_main, new_main):
    """Takes a checkout from one state to another: files from `old_tree` (exactly what is on disk) to `new_tree`, main from one
    commit to the other. What `new_tree` has beyond its commit is left uncommitted. Git refuses when the disk isn't `old_tree`."""
    index = Path(git(repo, "rev-parse", "--absolute-git-dir")) / "index"
    was = index.read_bytes() if index.exists() else None
    try:
        git(repo, "read-tree", old_tree)
        git(repo, "update-index", "-q", "--refresh", ok=(0, 1))
        git(repo, "read-tree", "-m", "-u", old_tree, new_tree)
    except GitError:
        if was is not None:
            index.write_bytes(was)
        raise
    git(repo, "update-ref", "-m", "core move", f"refs/heads/{branch}", new_main, old_main)
    git(repo, "read-tree", new_main)
    git(repo, "update-index", "-q", "--refresh", ok=(0, 1))


def refs_of(repo):
    return git(repo, "for-each-ref", "--format=%(refname) %(objectname) %(symref)")


def adopt(args, repo, settings):
    tool = Box(repo, settings)
    move = Move(tool)
    move.need("ready")
    st = move.state
    fork = Fork(st["fork"], settings)
    box = fork.box
    abxcfg.ignore_store_files(box.settings.parent)  # an older a.box would back the run folders up with its settings
    corelib.need_own_app(box)
    with box.lock():
        box.ready_for_change()
        s = Scratch(move.dir / "scratch.git", fork.path, repo, move.checkout)
        if fork.main != st["main"] or s.snapshot(fork.path)[0] != st["disk"]:
            raise Refused("changed", f"Your fork changed since the new checkout was made. Nothing was changed. Run this again, it's quick when little changed: {again('apply', fork.path, repo)}")
        if s.snapshot(move.checkout)[0] != st["new_disk"] or rev(move.checkout, "HEAD") != st["new_main"]:
            raise Refused("changed", f"{move.checkout} changed since it was checked. Run {again('apply', fork.path, repo)} again.")
        say("Recording everything needed to go back")
        before = record(move, fork, s, st)
        move.save(phase="adopting", before=before, adoptedAt=now())
        stop_after("record")
        try:
            say("Switching your checkout")
            # Your files and main, then where updates come from, then the settings: each can be undone on its own.
            put_files(fork.path, fork.branch, st["disk"], st["new_disk"], st["main"], st["new_main"])
            stop_after("put_files")
            to_core_origin(fork.path, st, move, fork.branch)
            stop_after("to_core_origin")
            sc.refresh_stack_shas(box)
            say("Putting your edits to the defaults into your settings")
            switch_settings(box, st, move)
            stop_after("switch_settings")
            say("Rebuilding your a.box")
            ok, why, _ = rebuild(box, st["main"], st["new_main"], move.dir / "rebuild.log", relaunch=not args.no_relaunch)
        except (GitError, OSError, ValueError) as e:
            ok, why = False, str(e)
        if not ok:
            say(f"That didn't work ({why}). Putting everything back")
            go_back(move, fork, s, args)
            move.save(phase="ready")
            return {"status": "build_failed", "message": f"The switch didn't work, so everything is back as it was: {why}"}
        move.save(phase="adopted")
        drop_tree(move.checkout / "rust/target")
    text = [f"Your a.box is on core {st['core'][:10]}. Your chats and their history weren't touched."]
    if sys.platform == "darwin" or corelib.restart_pending(box):
        text.append("a.box restarts on the new build once you've been away from its window for a minute." if st["orders_script"] else
                    "Quit a.box and open it again to start the new build.")
    ours = [c for c in git(fork.path, "log", "--format=%h %s", f"{st['core']}..{fork.branch}").splitlines()]
    if ours:
        text += ["", f"On top of core, waiting to be sent to it or yours to keep ({plural(len(ours), 'commit')}):"] + [f"  {c}" for c in ours[:15]]
    if (move.dir / "left-out").is_dir():
        text += ["", f"What had no place is kept in {move.dir / 'left-out'}"]
    if st.get("renamed"):
        text += ["", f"Your old origin is now the remote called {st['renamed']}. Updates come from core."]
    text += ["", f"From now on: {fork.path}/bin/core status, and bin/core update.", f"Go back: {again('undo', repo, repo)}"]
    return {"status": "adopted", "previousMainSha": st["main"], "newMainSha": st["new_main"], "coreSha": st["core"], "moved": st["moved"],
            "restartPending": corelib.restart_pending(box), "text": "\n".join(text)}


def record(move, fork, s, st):
    """What undo goes by: the checkout's index, config and refs, a copy of the settings folder, and the files that are about to be
    in the way. The fork's commit and what was uncommitted are kept as refs in the fork itself."""
    keep = move.dir / "before"
    drop_tree(keep)
    keep.mkdir(mode=0o700)
    gitdir = Path(git(fork.path, "rev-parse", "--absolute-git-dir"))
    common = common_dir(fork.path)
    if (gitdir / "index").exists():
        shutil.copy2(gitdir / "index", keep / "index")
    shutil.copy2(common / "config", keep / "config")
    (keep / "refs").write_text(refs_of(fork.path) + "\n")
    src = fork.box.settings
    if src.is_dir():
        shutil.copytree(src, keep / "settings", symlinks=True, ignore=lambda d, names: [n for n in names if Path(d) == src and n in SKIP_COPY])
    s.git("update-ref", "refs/move/before", s.commit(st["disk"], st["main"], "What was uncommitted before the move\n", fork.author(), fork.author()))
    s.git("update-ref", "refs/move/after", s.commit(st["new_disk"], st["new_main"], "The move\n", fork.author(), fork.author()))
    git(fork.path, "fetch", "-q", "--no-tags", str(s.path), "+refs/move/before:refs/core-move/before", "+refs/move/after:refs/core-move/after")
    aside = []
    for p, (a, b) in s.diff(st["disk"], st["new_disk"]).items():
        f = fork.path / p
        if b and not a and (f.exists() or f.is_symlink()):  # an ignored file where core has one of its own
            (keep / "aside" / p).parent.mkdir(parents=True, exist_ok=True)
            os.replace(f, keep / "aside" / p)
            aside.append(p)
    return {"aside": aside, "had_settings": src.is_dir(), "had_box_json": (src / "box.json").exists()}


def common_dir(repo):
    d = Path(git(repo, "rev-parse", "--git-common-dir"))
    return d if d.is_absolute() else Path(repo) / d


def to_core_origin(repo, st, move, branch):
    """Updates come from the remote called origin (a.box's updater, the store): that is core from here on. An origin that was
    something else keeps its branches under another name."""
    names = git(repo, "remote").split()
    url = git(repo, "config", "--get", "remote.origin.url", ok=(0, 1))
    if "origin" in names and not CORE_NAME_RE.search(url) and url != st["url"]:
        to = next(n for n in ("fork", *(f"fork-{i}" for i in range(2, 99))) if n not in names)
        move.save(renamed=to)
        git(repo, "remote", "rename", "origin", to)
        names.remove("origin")
    if "origin" not in names:
        move.save(added_origin=True)
        git(repo, "remote", "add", "origin", st["url"])
    git(repo, "update-ref", "refs/remotes/origin/main", st["core"])
    git(repo, "config", "abox.coreremote", "origin")
    git(repo, "config", f"branch.{branch}.remote", "origin")
    git(repo, "config", f"branch.{branch}.merge", "refs/heads/main")
    move.save(config_after=(common_dir(repo) / "config").read_text())


def switch_settings(box, st, move):
    """The fork's edits to the defaults into today's settings.jsonc: an edit made since `apply` stays."""
    f = box.settings / "settings.jsonc"
    was = f.read_text() if f.exists() else ""
    text, changes = settings_after(was, st)
    if changes:
        move.save(settings_changes=changes, settings_after=text, had_file=f.exists())
        write_settings(f, text)


# ---------------------------------------------------------------- undo

def undo(args, repo, settings):
    tool = Box(repo, settings)
    move = Move(tool)
    move.need()
    st = move.state
    if st["phase"] not in ("adopted", "adopting"):
        fork = st.get("fork")
        drop_tree(move.dir)
        return {"status": "undone", "text": f"The new checkout and the settings copy are gone. {fork} and your a.box were never changed."}
    fork = Fork(st["fork"], settings)
    with fork.box.lock():
        fork.box.ready_for_change()
        s = Scratch(move.dir / "scratch.git", fork.path, repo)
        say("Putting everything back")
        kept, ok, why = go_back(move, fork, s, args)
        old = move.dir.with_name(f"move-undone-{now().replace(':', '').replace('+0000', '')}")
        move.save(phase="undone", undoneAt=now())
        for d in ("checkout", "scratch.git", "settings", "store-checkouts"):
            drop_tree(move.dir / d)
        os.replace(move.dir, old)
    text = ["Your a.box is back as it was before the move: its code, its uncommitted changes, where it updates from and its settings."]
    text += [f"  - {k}" for k in kept]
    if not ok:
        text.append(f"The rebuild of the old version failed, though: {why}. Try {fork.path}/rust/app/bundle.sh")
    elif sys.platform == "darwin":
        text.append("a.box restarts on it once you've been away from its window for a minute, or quit it and open it again.")
    text.append(f"The record of the move is in {old}.")
    return {"status": "undone", "newMainSha": st["main"], "kept": kept, "text": "\n".join(text)}


def go_back(move, fork, s, args):
    """Everything adopt changed, back, whatever it got to. Work done since is kept on a branch: (what was kept, rebuilt, why not)."""
    st, box, kept, keep = move.state, fork.box, [], move.dir / "before"
    main = box.main()
    disk = s.snapshot(fork.path)[0]
    if (main, disk) != (st["main"], st["disk"]):
        if (main, disk) != (st["new_main"], st["new_disk"]):
            name = "after-core-move-" + now()[:19].replace(":", "").replace("T", "-").replace("-", "")
            since = s.commit(disk, main, "What was uncommitted when the move was undone\n", fork.author(), fork.author()) \
                if disk != s.git("rev-parse", f"{main}^{{tree}}") else main
            s.git("update-ref", "refs/move/since", since)
            git(fork.path, "fetch", "-q", "--no-tags", str(s.path), f"+refs/move/since:refs/heads/{name}")
            kept.append(f"What you did since the move is on the branch {name}.")
        put_files(fork.path, fork.branch, disk, st["disk"], main, st["main"])
    for p in st["before"]["aside"]:
        f = fork.path / p
        if not f.exists() and (keep / "aside" / p).exists():
            f.parent.mkdir(parents=True, exist_ok=True)
            os.replace(keep / "aside" / p, f)
    if (keep / "index").exists():
        shutil.copy2(keep / "index", Path(git(fork.path, "rev-parse", "--absolute-git-dir")) / "index")
    back_to_origin(fork.path, move, st, keep)
    for ref in git(fork.path, "for-each-ref", "--format=%(refname)", "refs/core-move").splitlines():
        git(fork.path, "update-ref", "-d", ref)
    sc.refresh_stack_shas(box)
    kept += settings_back(box, move, st, keep)
    ok, why, _ = rebuild(box, main, st["main"], move.dir / "undo.log", relaunch=not args.no_relaunch) if main != st["main"] else (True, "", [])
    return kept, ok, why


def back_to_origin(repo, move, st, keep):
    config = common_dir(repo) / "config"
    same = config.read_text() == st.get("config_after")
    names = git(repo, "remote").split()
    if st.get("added_origin") and "origin" in names and st["url"] == git(repo, "config", "--get", "remote.origin.url", ok=(0, 1)):
        git(repo, "remote", "remove", "origin")
        names.remove("origin")
    if st.get("renamed") in names and "origin" not in names:
        git(repo, "remote", "rename", st["renamed"], "origin")
    was = dict(r.split(" ")[:2] for r in (keep / "refs").read_text().splitlines())
    here = "refs/remotes/origin/main"
    if not st.get("added_origin") and here in was:
        git(repo, "update-ref", here, was[here])
    if same or "config_after" not in st:
        config.write_bytes((keep / "config").read_bytes())
    else:  # you changed the config since: only the move's own keys go
        for k in ("abox.coreremote",):
            git(repo, "config", "--unset-all", k, ok=(0, 5))
    move.save(renamed=None, added_origin=None, config_after=None)
    move.state = {k: v for k, v in move.state.items() if k not in ("renamed", "added_origin", "config_after")}
    move.save()


def settings_back(box, move, st, keep):
    """settings.jsonc to the byte, unless you changed it since: then only what the move put in goes, and nothing of yours."""
    f, kept = box.settings / "settings.jsonc", []
    if not st["before"]["had_box_json"]:
        (box.settings / "box.json").unlink(missing_ok=True)  # so a later move starts a.box on core the same way again
    was = (keep / "settings/settings.jsonc").read_bytes() if (keep / "settings/settings.jsonc").exists() else None
    if f.exists() and (was is None or f.read_bytes() != was):
        text = f.read_text()

        def without(t):
            try:
                return {k: v for k, v in jsonc_load(t).items() if k not in FIRST_START_KEYS}
            except ValueError:
                return None
        after = st.get("settings_after") or (was or b"").decode()
        if text != after and (without(text) is None or without(text) != without(after)):
            shutil.copy2(f, move.dir / "settings-at-undo.jsonc")
            undone, left = sc.undo_settings_changes(f, st.get("settings_changes") or [], "core move")
            t = re.sub(rf"(?m)^[ \t]*// {re.escape(NOTE)}\n", "", f.read_text())
            jsonc_load(t)
            write_settings(f, t)
            kept.append("You changed your settings since the move. Those changes stay, and only what the move had put in is out again.")
            kept += [f"Left in your settings: {x}" for x in left]
            return kept
        if was is None:
            f.unlink()
        else:
            write_settings(f, was.decode())
    elif not f.exists() and was is not None:
        write_settings(f, was.decode())
    return kept
