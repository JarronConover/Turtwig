"""Edits someone made to a.box's default settings, as settings of their own.

A fork that edited `default-settings.jsonc` (core-settings.jsonc and a layer by now) has a copy of every default, and each
a.box update is a merge. The same edits as entries in their settings.jsonc leave the defaults alone, so updates keep coming. `port` works that out from three
versions of the defaults (the one the fork started from, the fork's, today's) and proves it: today's defaults with the
new entries must give exactly today's defaults with the edits in them. What can't be said as settings is listed, never
dropped quietly. `bin/core move` uses this; it reads and writes no files itself.
"""
import copy
import difflib
import json

from abxcfg import _same_entry, merge_settings, patch_settings
from jsonc import indent_json, insert_member, jsonc_load, line_pad, merge_leaves, value_span

GONE = object()  # a key or list entry a version doesn't have
LISTS = ("keys", "commands")  # lists the app merges entry by entry
EVERYWHERE = ["terminal", "composer", "input", ""]  # a key that is left alone in all of these does nothing (workspace.rs focus_area)


def sig(v):
    """A value as text to compare by. A null says the same as no key at all: that is how settings remove a default."""
    return json.dumps(_plain(v), sort_keys=True, ensure_ascii=False)


def _plain(v):
    if isinstance(v, dict):
        return {k: _plain(x) for k, x in v.items() if x is not None}
    return [_plain(x) for x in v] if isinstance(v, list) else v


def same(a, b):
    a, b = (None if x is GONE else x for x in (a, b))
    return a is b or sig(a) == sig(b)


def words(path):
    """A path as people read it: components.Sidebar.children[3].style."""
    out = ""
    for p in path:
        out += f"[{p}]" if isinstance(p, int) else (f".{p}" if out else str(p))
    return out


def node_id(v):
    i = v.get("id") if isinstance(v, dict) else None
    return i if isinstance(i, str) and i and "{{" not in i else None


def count_ids(v, out=None):
    out = {} if out is None else out
    if node_id(v):
        out[v["id"]] = out.get(v["id"], 0) + 1
    for x in (v.values() if isinstance(v, dict) else v if isinstance(v, list) else ()):
        if isinstance(x, (dict, list)):
            count_ids(x, out)
    return out


# ---------------------------------------------------------------- three versions into one

def pairs(a, b, name=""):
    """Which entry of list `a` is which entry of list `b`: {index in a: index in b}, by id (keys and commands by what the app
    goes by), then by being equal, then by place among changed neighbors."""
    def named(side):
        keys = []
        for e in side:
            if node_id(e):
                keys.append("id:" + e["id"])
            elif name == "keys" and isinstance(e, dict) and "key" in e:
                keys.append("key:" + sig([e["key"], e.get("if")]))
            elif name == "commands" and isinstance(e, dict) and "label" in e:
                keys.append("label:" + sig(e["label"]))
            else:
                keys.append(None)
        return [k if k is not None and keys.count(k) == 1 else None for k in keys]
    ka, kb = named(a), named(b)
    both = {k for k in ka if k is not None} & {k for k in kb if k is not None}
    sa = [k if k in both else "=" + sig(e) for k, e in zip(ka, a)]
    sb = [k if k in both else "=" + sig(e) for k, e in zip(kb, b)]
    out = {}
    for tag, i1, i2, j1, j2 in difflib.SequenceMatcher(None, sa, sb, autojunk=False).get_opcodes():
        if tag == "equal":
            out.update(zip(range(i1, i2), range(j1, j2)))
        elif tag == "replace":  # changed entries without an id: each goes with the most alike that is left, in order
            at = j1
            for i in range(i1, i2):
                if sa[i] in both or not isinstance(a[i], (dict, list)):
                    continue
                alike = [(difflib.SequenceMatcher(None, sa[i], sb[j], autojunk=False).quick_ratio(), -j) for j in range(at, j2)
                         if sb[j] not in both and type(a[i]) is type(b[j]) and not (node_id(a[i]) and node_id(b[j]))]
                if alike and max(alike)[0] >= 0.5:
                    out[i] = -max(alike)[1]
                    at = out[i] + 1
    for i, k in enumerate(ka):  # moved ones
        if k in both and i not in out:
            out[i] = kb.index(k)
    return out


class Log:
    """What merging the three versions met: `both` (changed on both sides, the person's stands) and `gone` (they changed
    something today's defaults don't have)."""

    def __init__(self):
        self.both, self.gone = [], []


def merge3(base, mine, new, path, log):
    """Today's value with the person's change (base to mine) in it. Theirs stands where both sides changed the same thing."""
    if same(base, mine):
        return new
    if same(base, new) or same(mine, new):
        return mine
    if isinstance(mine, dict) and isinstance(new, dict) and (isinstance(base, dict) or base is GONE):
        was, out = {} if base is GONE else base, {}
        for k in [*new, *(k for k in mine if k not in new)]:
            v = merge3(was.get(k, GONE), mine.get(k, GONE), new.get(k, GONE), (*path, k), log)
            if v is not GONE:
                out[k] = v
        return out
    if all(isinstance(x, list) for x in (base, mine, new)) and all(isinstance(e, dict) for x in (base, mine, new) for e in x):
        out = merge_lists(base, mine, new, path, log)
        if out is not None:
            return out
    if new is GONE:
        log.gone.append({"path": words(path), "value": mine})
        return GONE
    log.both.append(words(path))
    return mine


def merge_lists(base, mine, new, path, log):
    """The lists of nodes merged entry by entry, or None when both sides rearranged them."""
    pm, pn = pairs(base, mine, path[-1]), pairs(base, new, path[-1])
    back_m, back_n = {j: i for i, j in pm.items()}, {j: i for i, j in pn.items()}

    def entry(i, j):
        e = base[i]
        return merge3(e, mine[j], new[pn[i]], (*path, node_id(e) or i), log)
    if [pm[i] for i in sorted(pm)] != sorted(pm.values()):  # the person moved entries: their order, with what core added in it
        if [pn[i] for i in sorted(pn)] != sorted(pn.values()):
            return None
        theirs, at = {}, -1
        for j, e in enumerate(new):
            at = back_n[j] if back_n.get(j) in pm else at
            if j not in back_n:
                theirs.setdefault(at, []).append(e)
        out = list(theirs.get(-1, []))
        for j, e in enumerate(mine):
            i = back_m.get(j)
            if i is None:
                out.append(e)
            elif i in pn:
                out += [entry(i, j), *theirs.get(i, [])]
            else:
                out += theirs.get(i, [])
                if not same(base[i], e):
                    log.gone.append({"path": words((*path, node_id(e) or i)), "value": e})
        return out
    added, at = {}, -1  # the person's new entries, by the entry of `base` they follow that is still there
    for j, e in enumerate(mine):
        if j in back_m:
            at = back_m[j] if back_m[j] in pn else at
        else:
            added.setdefault(at, []).append(e)
    out = list(added.get(-1, []))
    for j, e in enumerate(new):
        i = back_n.get(j)
        if i is None:
            out.append(e)
            continue
        if i in pm:
            out.append(entry(i, pm[i]))
        elif not same(base[i], e):
            log.both.append(words((*path, node_id(e) or j)))  # they took it out, and it changed since: it stays out
        out += added.get(i, [])
    for i, e in enumerate(base):
        if i not in pn and i in pm and not same(e, mine[pm[i]]):
            log.gone.append({"path": words((*path, node_id(e) or i)), "value": mine[pm[i]]})
    return out


# ---------------------------------------------------------------- the difference as settings

class Frozen(Exception):
    """A change inside a list whose entries have no id: only the whole list can say it."""


class Ported:
    """Settings that make `new` into `want`: `merge` (keys to set, null removes), `patch` (ops by id) and `frozen` (the
    lists they hold whole, which a.box's own changes no longer reach)."""

    def __init__(self):
        self.merge, self.remove, self.place, self.sets, self.frozen = {}, [], [], {}, []

    @property
    def patch(self):
        return self.remove + self.place + [{"id": i, "set": v} for i, v in self.sets.items()]

    def add(self, other):
        merge_settings_plain(self.merge, other.merge)
        self.remove += other.remove
        self.place += other.place
        for i, v in other.sets.items():
            merge_settings_plain(self.sets.setdefault(i, {}), v)
        self.frozen += other.frozen


def merge_settings_plain(into, more):
    for k, v in more.items():
        if isinstance(v, dict) and isinstance(into.get(k), dict):
            merge_settings_plain(into[k], v)
        else:
            into[k] = v


def put(into, keys, value):
    for k in keys[:-1]:
        into = into.setdefault(k, {})
    into[keys[-1]] = value


def steady(order):
    """The longest run of `order` (positions) that is already in order: these entries stay, the rest move."""
    best = []
    for i, v in enumerate(order):
        before = max((best[k] for k in range(i) if order[k] < v), key=len, default=[])
        best.append([*before, v])
    return set(max(best, key=len, default=[]))


class Encoder:
    """Writes the change from `new` to `want`. An anchor says how a node is reached: ("path", keys) through settings objects,
    ("node", id, keys) through an id, None not at all."""

    def __init__(self, new, want, ids, whole):
        self.out, self.ids, self.whole = Ported(), ids, whole
        self.want_ids = count_ids(want)

    def put(self, anchor, value):
        if anchor is None:
            raise Frozen
        if anchor[0] == "path":
            put(self.out.merge, anchor[1], value)
        elif anchor[2]:
            put(self.out.sets.setdefault(anchor[1], {}), anchor[2], value)
        else:
            raise Frozen

    def known(self, node):
        i = node_id(node)
        return i if i and self.ids.get(i) == 1 and self.want_ids.get(i, 0) <= 1 else None

    def walk(self, new, want, anchor, path, parent=None):
        if same(new, want):
            return
        if isinstance(new, dict) and isinstance(want, dict):
            i = self.known(new)
            if i and node_id(want) == i and not self.whole and (anchor is None or anchor[0] == "node" or len(anchor[1]) > 2):
                anchor = ("node", i, [])
            for k in [*new, *(k for k in want if k not in new)]:
                a, b = new.get(k, GONE), want.get(k, GONE)
                if same(a, b):
                    continue
                at = anchor and (*anchor[:-1], [*anchor[-1], k])
                if isinstance(a, (dict, list)) and (type(a) is type(b) or (path == ("events",) and isinstance(b, list))):
                    self.walk(a, b, at, (*path, k), i if k == "children" else None)
                else:
                    self.put(at, None if b is GONE else b)
        elif isinstance(new, list) and isinstance(want, list):
            self.lists(new, want, anchor, path, parent)
        elif isinstance(want, list) and path[0] == "events" and len(path) == 2:  # handlers added to a single one
            self.put(anchor, [e for e in want if not same(e, new)])
        else:
            self.put(anchor, want)

    def lists(self, new, want, anchor, path, parent):
        if anchor and anchor[0] == "path" and (path[-1] in LISTS or (path[0] == "events" and len(path) == 2)):
            return self.entries(new, want, anchor, path)
        if not self.whole and all(isinstance(e, dict) for e in new + want):
            kept = copy.deepcopy(self.out)
            try:
                return self.nodes(new, want, path, parent)
            except Frozen:
                self.out = kept
        self.put(anchor, want)
        if any(isinstance(e, dict) for e in new):
            self.out.frozen.append(words(path))

    def entries(self, new, want, anchor, path):
        """keys, commands and an event's handlers: the app adds them entry by entry, so only the changed ones are listed. One
        that was taken out gets an entry that does nothing in its place."""
        name = path[-1] if path[0] != "events" else ""
        out = [e for e in want if not any(same(e, x) for x in new)]
        for e in new:
            if any(_same_entry(name, e, x) for x in want):
                continue
            who = {k: e[k] for k in ("id", "key", "if", "label") if k in e}
            if name == "keys" and "key" in e:
                out.append({**who, "not_in": EVERYWHERE, "do": []})
            elif name == "commands" and ("id" in e or "if" not in e or "label" in e):
                out.append({**{k: v for k, v in who.items() if k in ("id", "label")}, "if": "false"})
            elif name == "" and "id" in e:
                out.append({"id": e["id"], "if": "false", "do": []})
        self.put(anchor, out)

    def nodes(self, new, want, path, parent):
        got = pairs(new, want, path[-1])
        back, stay = {j: i for i, j in got.items()}, steady([got[i] for i in sorted(got)])
        gone = [i for i in range(len(new)) if i not in got]
        for i in gone:
            if not self.known(new[i]):
                raise Frozen
            self.out.remove.append({"id": new[i]["id"], "remove": True})
        for j, e in enumerate(want):
            if j in stay:
                continue
            before, after = want[j - 1] if j else None, next((want[k] for k in range(j + 1, len(want)) if k in stay), None)
            if before is not None and node_id(before) and (self.known(before) or (j - 1 not in back and self.want_ids[before["id"]] == 1 and before["id"] not in self.ids)):
                dest = {"after": before["id"]}
            elif j + 1 in stay and self.known(want[j + 1]) and after is want[j + 1]:
                dest = {"before": after["id"]}
            elif parent:
                dest = {"into": parent, "at": j}
            else:
                raise Frozen
            if j in back:
                if not self.known(new[back[j]]):
                    raise Frozen
                self.out.place.append({"id": new[back[j]]["id"], "move": dest})
            else:
                self.out.place.append({"insert": e, **dest})
        for i, j in got.items():
            if not same(new[i], want[j]):
                known = self.known(new[i])
                if known and node_id(want[j]) != known:
                    raise Frozen
                self.walk(new[i], want[j], ("node", known, []) if known else None, (*path, known or i))


def asleep(name, e):
    """An entry `entries` left in place of one that was taken out."""
    return isinstance(e, dict) and (e.get("not_in") == EVERYWHERE if name == "keys" else e.get("if") == "false")


def tidy(settings):
    """Settings without the entries that do nothing, and with the entries of `keys` and `commands` in one order."""
    out = dict(settings)
    for name in LISTS:
        if isinstance(out.get(name), list):
            out[name] = sorted((e for e in out[name] if not asleep(name, e)), key=sig)
    if isinstance(out.get("events"), dict):
        out["events"] = {k: [e for e in v if not asleep("", e)] if isinstance(v, list) else v for k, v in out["events"].items()}
    return out


def laid(new, ported):
    """`new` with ported settings on it, as the app reads them."""
    out = merge_settings(copy.deepcopy(new), copy.deepcopy(ported.merge))
    problems = patch_settings(out, copy.deepcopy(ported.patch))
    return out, problems


def units(v):
    """The parts that are checked one by one: each component and view, every other section whole."""
    out = []
    for k, x in v.items():
        out += [(k, n) for n in x] if k in ("components", "views") and isinstance(x, dict) else [(k,)]
    return out


def at(v, path):
    for k in path:
        v = v.get(k, GONE) if isinstance(v, dict) else GONE
    return v


def one_each(name, entries, core):
    """A list of keys or commands with one entry for each: settings can't hold two for the same key and condition. The
    later one stays, unless core itself has both."""
    out = []
    for e in entries:
        i = next((i for i, x in enumerate(out) if _same_entry(name, x, e) and not (any(same(x, c) for c in core) and any(same(e, c) for c in core))), None)
        if i is None:
            out.append(e)
        else:
            out[i] = e
    return out


def port(base, mine, new, user=None):
    """The person's edits to the defaults (base to mine) as settings over today's defaults (`new`). `user`: what their
    settings.jsonc has now, which stands above. Returns {merge, patch, frozen, both, gone, unplaced, want}."""
    log = Log()
    want = merge3(base, mine, new, (), log)
    for name in LISTS:
        if isinstance(want.get(name), list) and isinstance(new.get(name), list):
            want[name] = one_each(name, want[name], new[name])
    seen = merge_settings(copy.deepcopy(new), {k: copy.deepcopy(v) for k, v in (user or {}).items() if k != "patch"})
    ids = {i: max(n, count_ids(new).get(i, 0)) for i, n in count_ids(seen).items()}
    total, unplaced = Ported(), []
    for unit in dict.fromkeys(units(new) + units(want)):
        a, b = at(new, unit), at(want, unit)
        if same(a, b):
            continue
        for whole in (False, True):
            enc = Encoder(new, want, ids, whole)
            enc.walk(nest(unit, a), nest(unit, b), ("path", []), ())
            got, problems = laid(new, enc.out)
            if not problems and same(at(tidy(got), unit), at(tidy(want), unit)):
                total.add(enc.out)
                break
        else:
            unplaced.append({"path": words(unit), "value": None if b is GONE else b})
    got, problems = laid(new, total)
    if problems:  # edits that only clash together: hold each part whole instead
        total = Ported()
        for unit in dict.fromkeys(units(new) + units(want)):
            enc = Encoder(new, want, ids, True)
            enc.walk(nest(unit, at(new, unit)), nest(unit, at(want, unit)), ("path", []), ())
            total.add(enc.out)
    return {"merge": total.merge, "patch": total.patch, "frozen": sorted(set(total.frozen)), "both": log.both, "gone": log.gone,
            "unplaced": unplaced, "want": want}


def nest(path, value):
    if value is GONE:
        return nest(path[:-1], {}) if len(path) > 1 else {}
    for k in reversed(path):
        value = {k: value}
    return value


def differs(a, b, path=(), most=20):
    """Paths where two settings differ, to name them in a message."""
    if same(a, b):
        return []
    if isinstance(a, dict) and isinstance(b, dict):
        return [p for k in dict.fromkeys([*a, *b]) for p in differs(a.get(k, GONE), b.get(k, GONE), (*path, k), most)][:most]
    return [words(path)]


def effective(defaults, user):
    """The settings the app ends up with: defaults, then the person's file, then its patch. Returns (settings, problems)."""
    user = copy.deepcopy(user)
    ops = user.pop("patch", None) or []
    out = merge_settings(copy.deepcopy(defaults), user)
    return out, patch_settings(out, ops)


# ---------------------------------------------------------------- into settings.jsonc

def put_first(text, path, entries, note=None):
    """Adds entries at the start of the list at `path`, keeping every comment; makes the list when there is none."""
    span = value_span(text, path)
    if span is None:
        if len(path) > 1 and value_span(text, path[:-1]) is None:
            text = insert_member(text, value_span(text, path[:-2]), path[-2], {})
        text = insert_member(text, value_span(text, path[:-1]), path[-1], [])
        span = value_span(text, path)
    s, e = span
    pad = line_pad(text, s) + "  "
    body = "".join(f"\n{pad}// {x}" for x in ([note] if note else [])) + ",".join(f"\n{pad}{indent_json(x, pad)}" for x in entries)
    rest = text[s + 1:e - 1]
    if not jsonc_load(text[s:e]):
        return text[:s + 1] + body + (rest.rstrip() if rest.strip() else "") + f"\n{line_pad(text, s)}]" + text[e:]
    return text[:s + 1] + body + "," + (rest if rest.startswith(("\n", "\r")) else f"\n{pad}" + rest.lstrip(" ")) + text[e - 1:]


def write_in(text, ported, note):
    """settings.jsonc's text with ported settings in it: (text, changes, kept). What the person's file already sets stays, and
    is named in `kept`. `changes` is what store-checkout's undo_settings_changes takes back."""
    text = text if text.strip() else "{\n}\n"
    was, changes, kept = jsonc_load(text), [], []
    merge = copy.deepcopy(ported["merge"])
    lists = [((k,), merge.pop(k)) for k in LISTS if isinstance(merge.get(k), list)]
    for k in [k for k, v in (merge.get("events") or {}).items() if isinstance(v, list) and isinstance(at(was, ("events", k)), list)]:
        lists.append((("events", k), merge["events"].pop(k)))
    if merge.get("events") == {}:
        merge.pop("events")

    def standing(value, path):
        for k, v in value.items():
            have = at(was, (*path, k))
            if isinstance(v, dict) and isinstance(have, dict):
                standing(v, (*path, k))
            elif have is not GONE and not same(have, v):
                kept.append(words((*path, k)))
    standing(merge, ())
    text = merge_leaves(text, [], merge, True, changes)
    for path, entries in lists:
        have = at(was, path)
        have = have if isinstance(have, list) else []
        new = [e for e in entries if not any(_same_entry(path[0] if path[0] in LISTS else "", x, e) for x in have)]
        kept += [f"{words(path)}: {e.get('key') or e.get('label') or e.get('id')}" for e in entries if e not in new and e not in have]
        if new:
            text = put_first(text, list(path), new, note)
            changes.append({"kind": "leaf", "path": list(path), "had": bool(have), **({"before": have} if have else {}), "after": new + have})
    if ported["patch"]:
        if at(was, ("patch",)) is GONE:
            changes.append({"kind": "created_key", "key": "patch"})
        text = put_first(text, ["patch"], ported["patch"], note)
        changes += [{"kind": "patch_entry", "id": e.get("id"), "entry": e} for e in ported["patch"]]
    jsonc_load(text)  # still valid
    return text, changes, kept
