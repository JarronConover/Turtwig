#!/usr/bin/env python3
"""Screens the connected store sends, checked and turned into what a.box's `StoreView` draws.

usage: store_screens.py SETTINGS_DIR RUNS_DIR
One JSON request a line on stdin, one JSON answer a line on stdout. The app's store_screen script keeps one running
while the view is open, so a click starts no process and the box's token stays in here: it is never printed, passed on
or logged. Pictures need the token too, so they are fetched here and the app gets files.

What a store sends is data other people wrote. Every type, prop and action is looked up in the tables below and
anything else is dropped; nothing is passed through as it came except text, which the app shows as text. Its answer:

  {seq, ok: true, screen, params, title, back, etag, key, rows, acts, fields, pics}   or   {seq, ok: false, why, text}

`rows` are drawn one at a time as they scroll into view: {n: node, g: space below} or {cells: [node], min, gap, g}.
A node is {t, id?, p?, s?, a?, c?}: which part of StoreNode draws it, its a.box props and style (made here), which of
`acts` a click on it is, and its children. `acts` stay in the script: a click only names one. `pics` are the pictures
that are here already, {name: file}; the rest follow as {pics} lines."""
import hashlib
import http.client
import json
import math
import os
import re
import select
import socket
import struct
import sys
import threading
import time
import urllib.request
import uuid
from collections import deque
from pathlib import Path
from urllib.parse import urlsplit

SECONDS = 15            # a whole call, connecting included
MAX_BYTES = 512 * 1024
MAX_NODES, MAX_DEPTH, MAX_TEXT, MAX_TEXTS, MAX_PICTURES = 3000, 24, 20_000, 100_000, 200
MAX_PICTURE, MAX_TALL = 5 * 1024 * 1024, 4096
PICTURE_WIDTHS = (320, 640, 1280)   # what the store makes
PICTURE_SCALE = 2 if sys.platform == "darwin" else 1
KEEP_PICTURES = 100 * 1024 * 1024   # on disk, oldest first
PRESS_DAYS, PRESSES = 7, 200
MAX_DATA = 8 * 1024     # what one action carries back to the store
KEEP_SECONDS = 4        # a connection idle for longer may be closing at the other end: servers often wait 5

TEXTS = {
    "not_connected": "This box isn't connected to a store.",
    "refused": "Disconnected from the store.",
    "unreachable": "Can't reach the store. Check your connection, then try again.",
    "slow": "The store took too long to answer. Try again in a moment.",
    "none": "This store can't show its pages in a.box yet. Open it in your browser.",
    "gone": "That page isn't in the store anymore.",
    "trouble": "The store had a problem. Try again in a moment.",
    "big": "The store sent a page that is too big to show.",
    "bad": "The store sent something a.box can't show.",
}


class Failed(Exception):
    def __init__(self, why, text=None):
        super().__init__(text or TEXTS[why])
        self.why = why


# ---------------------------------------------------------------- the call

def connection(settings):
    """(url, token) of the connected store, read each time: connecting again changes them."""
    try:
        cfg = json.loads((Path(settings) / "store.json").read_text())
        url, token = cfg.get("url"), cfg.get("token")
    except (OSError, ValueError, AttributeError):
        url = token = None
    if not (isinstance(url, str) and url and isinstance(token, str) and token):
        raise Failed("not_connected")
    return url.rstrip("/"), token


class Client:
    """Calls to one store, over a connection kept open between them."""

    def __init__(self):
        self.lock, self.idle = threading.Lock(), []  # (origin, when it went idle, connection)

    def close(self):
        while self.idle:
            self.idle.pop()[2].close()

    def connect(self, u):
        port = u.port or (443 if u.scheme == "https" else 80)
        via = urlsplit(urllib.request.getproxies().get(u.scheme) or "")
        if via.hostname and not urllib.request.proxy_bypass(u.hostname):
            conn = http.client.HTTPSConnection if u.scheme == "https" else http.client.HTTPConnection
            conn = conn(via.hostname, via.port or 8080, timeout=SECONDS)
            conn.set_tunnel(u.hostname, port)
            return conn
        kind = http.client.HTTPSConnection if u.scheme == "https" else http.client.HTTPConnection
        return kind(u.hostname, port, timeout=SECONDS)

    def send(self, url, token, method, path, body=None, limit=MAX_BYTES, again=True):
        """(status, data). Redirects aren't followed: they would carry the token somewhere else. `again`: asking twice is
        the same as asking once, so a kept connection the store has closed meanwhile isn't an error."""
        u = urlsplit(url)
        origin, now = (u.scheme, u.hostname, u.port), time.monotonic()
        with self.lock:
            fresh = [c for c in self.idle if c[0] == origin and now - c[1] < KEEP_SECONDS]
            old = [c for c in self.idle if c not in fresh]
            conn = fresh.pop()[2] if fresh else None
            self.idle = fresh
        for c in old:
            c[2].close()
        kept = conn is not None
        conn = conn or self.connect(u)
        late = threading.Event()

        def stop():
            late.set()
            try:
                conn.sock.shutdown(socket.SHUT_RDWR)
            except (OSError, AttributeError):
                pass

        timer = threading.Timer(SECONDS, stop)
        timer.daemon = True
        timer.start()
        try:
            conn.request(method, u.path + path, body if body is None else json.dumps(body).encode(),
                         {"Authorization": f"Bearer {token}", **({} if body is None else {"Content-Type": "application/json"})})
            r = conn.getresponse()
            data = r.read(limit + 1)
        except (OSError, http.client.HTTPException) as e:
            conn.close()
            if late.is_set() or isinstance(e, TimeoutError):
                raise Failed("slow") from None
            if kept and again:
                return self.send(url, token, method, path, body, limit)
            raise Failed("unreachable") from None
        finally:
            timer.cancel()
        if late.is_set():
            conn.close()
            raise Failed("slow")
        if len(data) > limit:
            conn.close()
            raise Failed("big")
        if r.will_close:
            conn.close()
        else:
            with self.lock:
                self.idle.append((origin, time.monotonic(), conn))
        return r.status, data

    def call(self, url, token, op, body):
        return answer(*self.send(url, token, "POST", f"/api/box/{op}", body, again=op == "screen"), op)


def answer(status, data, op):
    try:
        got = json.loads(data, parse_constant=lambda _: 1 / 0)
    except (ValueError, RecursionError, ArithmeticError):
        got = None
    if status == 401:
        raise Failed("refused")
    if 200 <= status < 300:
        if not isinstance(got, dict):
            raise Failed("bad")
        return got
    got = got if isinstance(got, dict) else {}
    if got.get("code") == "SCREEN_UNKNOWN":
        raise Failed("gone")
    if op == "screen" and status in (404, 405, 501):
        raise Failed("none")
    said = words(got.get("error"), 300).strip()
    raise Failed("said", said) if 400 <= status < 500 and said else Failed("trouble")


# ---------------------------------------------------------------- presses

PRESS_LOCK = threading.Lock()


def pressed(settings, now=None):
    """Ids of the buttons pressed in this machine's own view, newest last. The store hands out what came of one only to a
    call that names its id, so a stolen token orders nothing. An older id than PRESS_DAYS counts for nothing."""
    try:
        got = json.loads((Path(settings) / "store-presses.json").read_text())
        since = (now or time.time()) - PRESS_DAYS * 86400
        return [i for at, i in got if isinstance(i, str) and at > since][-PRESSES:]
    except (OSError, ValueError, TypeError):
        return []


def press(settings):
    """A new id, on disk before anyone hears of it. When it can't be written there is none, and nothing is sent."""
    f, new = Path(settings) / "store-presses.json", str(uuid.uuid4())
    with PRESS_LOCK:
        try:
            was = [x for x in json.loads(f.read_text()) if x[1] in pressed(settings)]
        except (OSError, ValueError, TypeError, IndexError):
            was = []
        tmp = f.with_name(f".store-presses.{os.getpid()}")
        try:
            with os.fdopen(os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w") as out:
                json.dump([*was, [int(time.time()), new]][-PRESSES:], out)
            tmp.replace(f)
        except OSError as e:
            raise Failed("said", f"Nothing was sent: a.box couldn't write to its settings folder ({e.strerror}).") from e
    return new


# ---------------------------------------------------------------- pictures

def picture_size(data):
    """(file ending, width, height) of a still PNG, JPEG or WebP, read from its first bytes; None for anything else."""
    if data[:8] == b"\x89PNG\r\n\x1a\n" and data[12:16] == b"IHDR" and len(data) > 24 and b"acTL" not in data[:200]:
        return ("png", *struct.unpack(">II", data[16:24]))
    if data[:4] == b"RIFF" and data[8:12] == b"WEBP" and len(data) >= 30:
        kind = data[12:16]
        if kind == b"VP8X" and not data[20] & 2:  # 2: it moves
            return "webp", int.from_bytes(data[24:27], "little") + 1, int.from_bytes(data[27:30], "little") + 1
        if kind == b"VP8L":
            bits = int.from_bytes(data[21:25], "little")
            return "webp", (bits & 0x3FFF) + 1, (bits >> 14 & 0x3FFF) + 1
        if kind == b"VP8 ":
            return "webp", int.from_bytes(data[26:28], "little") & 0x3FFF, int.from_bytes(data[28:30], "little") & 0x3FFF
    if data[:2] == b"\xff\xd8":
        at = 2
        while at + 9 < len(data) and data[at] == 0xFF:
            mark, size = data[at + 1], int.from_bytes(data[at + 2:at + 4], "big")
            if 0xC0 <= mark <= 0xCF and mark not in (0xC4, 0xC8, 0xCC):
                return "jpg", int.from_bytes(data[at + 7:at + 9], "big"), int.from_bytes(data[at + 5:at + 7], "big")
            at += 2 + size
    return None


class Pictures:
    """Fetches the open screen's pictures, first ones first, a few at a time, and says which files they are."""

    def __init__(self, client, settings, say):
        self.client, self.settings, self.say = client, settings, say
        self.dir = Path(os.environ.get("AGENT_BOX_HOME") or Path.home() / ".agent-box") / "store-cache/pictures"
        self.todo, self.ready, self.more = deque(), {}, threading.Condition()

    def file(self, origin, media, width):
        """Named by a hash: nothing the store wrote is in a path."""
        return next(self.dir.glob(digest(origin, media, width) + ".*"), None)

    def want(self, origin, pics):
        """The ones that are here already; the rest are fetched, instead of any still waiting for an earlier screen."""
        have = {name: f for name, (media, width) in pics.items() if (f := self.file(origin, media, width))}
        for f in have.values():
            try:
                os.utime(f)
            except OSError:
                pass
        with self.more:
            if self.todo.maxlen is None and not getattr(self, "started", False) and len(have) < len(pics):
                self.started = True
                self.prune()
                for _ in range(4):
                    threading.Thread(target=self.work, daemon=True).start()
            self.todo.clear()
            self.todo.extend((origin, n, *pics[n]) for n in pics if n not in have)
            self.more.notify_all()
        return {n: str(f) for n, f in have.items()}

    def prune(self):
        self.dir.mkdir(parents=True, exist_ok=True)
        files = sorted(((f.stat(), f) for f in self.dir.iterdir()), key=lambda x: -x[0].st_mtime)
        total = 0
        for st, f in files:
            total += st.st_size
            if total > KEEP_PICTURES:
                f.unlink(missing_ok=True)

    def work(self):
        while True:
            with self.more:
                while not self.todo:
                    self.more.wait()
                origin, name, media, width = self.todo.popleft()
            try:
                f = self.fetch(origin, media, width)
            except (Failed, OSError):
                continue
            with self.more:
                first = not self.ready
                self.ready[name] = str(f)
            if first:
                time.sleep(0.1)  # what else arrives meanwhile is drawn with it
                with self.more:
                    ready, self.ready = self.ready, {}
                self.say({"pics": ready})

    def fetch(self, origin, media, width):
        url, token = connection(self.settings)
        if origin_of(url) != origin:
            raise Failed("refused")
        status, data = self.client.send(url, token, "GET", f"/api/box/media/{media}?w={width}", limit=MAX_PICTURE)
        size = picture_size(data) if status == 200 else None
        if not size or not 0 < size[1] <= width or not 0 < size[2] <= MAX_TALL:
            raise Failed("bad")
        f = self.dir / f"{digest(origin, media, width)}.{size[0]}"
        tmp = f.with_suffix(f".{threading.get_ident()}")
        tmp.write_bytes(data)
        tmp.replace(f)
        return f


def origin_of(url):
    u = urlsplit(url)
    return f"{u.scheme}://{u.netloc}"


# ---------------------------------------------------------------- what may be in a screen

PAGE = 1160             # how wide a page gets, in points
READING = 760           # and its running text
GAP = (0, 4, 8, 12, 16, 24, 32)
PAD = (0, 6, 10, 14, 18, 24, 32)
ALIGN = {"start": "start", "center": "center", "end": "end", "stretch": "stretch", "baseline": "baseline"}
JUSTIFY = {"start": "start", "center": "center", "end": "end", "between": "between", "around": "around"}
TONE = {"normal": "@text", "dim": "@text_muted", "accent": "@accent", "good": "@success", "bad": "@danger"}
EDGE = {"accent": "@accent", "good": "@success", "bad": "@danger"}
SIZE = {
    "small": {"font_size": 12, "line_height": 1.5},
    "body": {"font_size": 13.5, "line_height": 1.5},
    "title": {"font_size": 16, "line_height": 1.35, "font_weight": "semibold"},
    "hero": {"font_size": 27, "line_height": 1.2, "font_weight": "bold"},
}
WEIGHT = {w: w for w in ("normal", "medium", "semibold", "bold")}
FIT = {"cover": "cover", "contain": "contain"}
KIND = {"primary": "primary", "plain": "plain", "danger": "danger"}
NAME_RE = re.compile(r"[a-z0-9][a-z0-9-]{0,39}")
MEDIA_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9_-]{0,79}")
HOST_RE = re.compile(r"(?=.{1,253}$)([a-z0-9]([a-z0-9-]*[a-z0-9])?\.)+[a-z]([a-z0-9-]*[a-z0-9])")
# Control characters (tabs and new lines stay), and the marks that turn the direction text reads in, which can make an
# address look like another one.
HIDDEN_RE = re.compile("[\x00-\x08\x0b-\x1f\x7f-\x9f‎‏‪-‮⁦-⁩\ud800-\udfff]")


def clean(v):
    return HIDDEN_RE.sub("", v)


def words(v, limit=MAX_TEXT):
    """`v` as text: a string, or a number as it reads. Anything else is nothing."""
    if isinstance(v, bool) or not isinstance(v, (str, int, float)):
        return ""
    return clean(str(v))[:limit]


def fill(inside):
    """Beside others in a row: a share of what is left. Anywhere else: all of it."""
    return {"grow": 1, "shrink": 1, "width": 0, "min_width": 170} if inside in ("row", "loose") else {"width": "full"}


def pick(table, v, default=None):
    return table.get(v, default) if isinstance(v, str) else default


def number(v, low, high, default=None):
    ok = isinstance(v, (int, float)) and not isinstance(v, bool) and math.isfinite(v)
    return min(high, max(low, v)) if ok else default


def step(table, v, default):
    return table[int(number(v, 0, 6, default))]


def digest(*parts):
    return hashlib.sha256(json.dumps(parts, sort_keys=True).encode()).hexdigest()[:16]


def link(v, origin):
    """{link, own} for an address that may open in the browser: https to a plain host, or the store's own address."""
    if not isinstance(v, str) or not 0 < len(v) <= 2000 or re.search(r"[\s\\\"'<>`{}]", v) or HIDDEN_RE.search(v) or not v.isascii():
        return None
    try:
        u = urlsplit(v)
        port = u.port
    except ValueError:
        return None
    if u.username is not None or u.password is not None or "@" in u.netloc:
        return None
    at = f"{u.scheme}://{u.netloc}"
    if at == origin:
        return {"link": v, "own": True}
    if u.scheme != "https" or not HOST_RE.fullmatch(u.hostname or "") or port == 0:
        return None
    return {"link": v, "own": False}


def small(v):
    """Data an action carries back to the store: an object, not a big or a deep one, in text every JSON reader takes."""
    def deep(v, left=16):
        return left < 0 or isinstance(v, (dict, list)) and any(deep(k, left - 1) for k in (v.values() if isinstance(v, dict) else v))
    return isinstance(v, dict) and not deep(v) and len(json.dumps(v)) <= MAX_DATA and not re.search("[\ud800-\udfff]", json.dumps(v, ensure_ascii=False))


def name_of(v, limit=200):
    return v if isinstance(v, str) and len(v) <= limit and not HIDDEN_RE.search(v) else None


def action(do, origin):
    """One of the three things a screen may do, rebuilt from checked parts; None for anything else, or with anything more."""
    if not isinstance(do, dict) or len(do) != 1:
        return None
    (kind, v), = do.items()
    if kind == "link":
        return link(v, origin)
    if not isinstance(v, dict):
        return None
    keys = set(v)
    if kind == "open" and keys <= {"screen", "params"} and name_of(v.get("screen")) is not None and small(v.get("params", {})):
        return {"open": {"screen": v["screen"], "params": v.get("params", {})}}
    if kind == "send" and keys <= {"event", "data"} and name_of(v.get("event")) and small(v.get("data", {})):
        return {"send": {"event": v["event"], "data": v.get("data", {})}}
    return None


class Screen:
    def __init__(self, got, origin, width=1000):
        self.origin, self.acts, self.fields, self.pics = origin, {}, {}, {}
        self.width = min(number(width, 200, 10_000, 1000) - 2 * 24, PAGE)
        self.nodes = self.chars = self.pictures = 0
        self.screen = name_of(got.get("screen"))
        self.params = got.get("params") if got.get("params") is not None else {}
        if self.screen is None or not small(self.params) or not isinstance(got.get("root"), dict):
            raise Failed("bad")
        self.measure(got["root"])
        self.key = digest(self.screen)  # other `params` are the same screen: scroll and typed text stay
        live = got.get("live")
        self.live = [t for t in live if name_of(t)][:50] if isinstance(live, list) else []
        self.out = {"screen": self.screen, "params": self.params, "title": words(got.get("title"), 200).strip(),
                    "back": got.get("back") is not False, "key": self.key, "etag": name_of(got.get("etag")), "rows": self.page(got["root"]),
                    "acts": self.acts, "fields": self.fields}

    def measure(self, root):
        """The limits, over all that was sent, known or not, before any of it is looked at."""
        todo = [(root, 1)]
        while todo:
            v, depth = todo.pop()
            if not isinstance(v, dict):
                continue
            self.nodes += 1
            self.pictures += v.get("type") == "image"
            kids = v.get("children")
            kids = kids if isinstance(kids, list) else []
            self.weigh(v.get("props"))
            if self.nodes > MAX_NODES or depth > MAX_DEPTH or self.pictures > MAX_PICTURES:
                raise Failed("big")
            todo += [(k, depth + 1) for k in kids]

    def weigh(self, v):
        todo = [v]
        while todo:
            v = todo.pop()
            if isinstance(v, str):
                self.chars += len(v)
                if len(v) > MAX_TEXT or self.chars > MAX_TEXTS:
                    raise Failed("big")
            elif isinstance(v, (dict, list)):
                todo += v.values() if isinstance(v, dict) else v

    # ---- the page: its rows, drawn one by one

    def page(self, root):
        rows = []
        self.flatten(root, 0, rows, top=True)
        return rows

    def flatten(self, node, below, rows, top=False):
        """Top-level columns and lists are taken apart, so a long page draws only what is on screen."""
        kind, p, kids = self.read(node)
        if kind in ("column", "list") and (top or not p.get("pad") and not p.get("align")):
            gap = step(GAP, p.get("gap"), 3 if kind == "column" else 2)
            kids = [k for k in kids if self.read(k)[0]]
            for i, k in enumerate(kids):
                self.flatten(k, gap if i + 1 < len(kids) else below, rows)
        elif kind == "grid":
            low, between = number(p.get("min"), 160, 480, 260), step(GAP, p.get("gap"), 4)
            cols = max(1, min(len(kids), int((self.width + between) // (low + between))))
            cells = [n for n in (self.node(k, "cell", self.width / cols) for k in kids) if n]
            if cells:
                rows.append({"cells": cells, "min": low, "gap": between, "g": below})
        else:
            n = self.node(node, "page", self.width)
            if n:
                rows.append({"n": n, "g": below})

    @staticmethod
    def read(node):
        """(type, props, children) of a node of a known type, else (None, {}, [])."""
        kind = node.get("type") if isinstance(node, dict) else None
        if not isinstance(kind, str) or kind not in NODES:
            return None, {}, []
        p, kids = node.get("props"), node.get("children")
        return kind, p if isinstance(p, dict) else {}, kids if isinstance(kids, list) else []

    def act(self, do):
        a = action(do, self.origin)
        if a is None:
            return None
        name = digest(a)  # the same action is the same name each time the screen is sent
        self.acts[name] = a
        return name

    def node(self, node, inside, width):
        """The node as StoreNode draws it. `inside`: what it sits in, as a row lays its children out differently.
        `width`: about how many points wide that is, for pictures."""
        kind, p, kids = self.read(node)
        if not kind:
            return None
        out = NODES[kind](self, p, kids, node, inside, width)
        if out is None:
            return None
        if "do" in node and kind in CLICKS and "a" not in out:
            a = self.act(node["do"])
            if a is not None:
                out["a"] = a
                out["s"] = {**out["s"], "cursor": "pointer", "hover": {"card": {"border_color": "@selection_border"}, "row": {"background": "@hover", "radius": 8}}.get(kind, {"opacity": 0.8})}
        return out

    def field(self, node, p):
        """An input or choice's own id here: the same as long as the store names it the same on this screen."""
        name = node.get("id") if isinstance(node.get("id"), str) else p.get("id")
        if not name_of(name):
            return None
        fid = "store-field-" + digest(self.key, name)
        self.fields[fid] = {"id": name}
        return fid

    # ---- one function for each type

    def box(self, p, kids, width, style, gap=3, pad=0, to="column"):
        style = {"gap": step(GAP, p.get("gap"), gap), "min_width": 0, **style}
        if step(PAD, p.get("pad"), pad):
            style["padding"] = step(PAD, p.get("pad"), pad)
        for k, table in (("align", ALIGN), ("justify", JUSTIFY)):
            if pick(table, p.get(k)):
                style[k] = table[p[k]]
        return {"t": "box", "s": style, "c": [n for n in (self.node(k, to, width) for k in kids) if n]}

    def column(self, p, kids, _node, inside, width):
        return self.box(p, kids, width, {"direction": "column", **fill(inside)})

    def row(self, p, kids, _node, inside, width):
        # Texts and columns share the width the rest leaves, and what doesn't fit goes onto a next line. A spacer takes that
        # width itself, so beside one a text is as wide as it reads. So it is in a row inside a row.
        loose = inside in ("row", "loose")
        to = "loose" if loose or any(self.read(k)[0] == "spacer" for k in kids) else "row"
        size = {"shrink": 1, "max_width": "100%"} if loose else fill(inside)
        if sum(self.read(k)[0] == "button" for k in kids) > 1 and p.get("gap") == 1:
            p = {**p, "gap": 2}  # buttons keep the same distance everywhere
        return self.box(p, kids, width * 0.6, {"direction": "row", "align": "center", "wrap": True, **size}, gap=2, to=to)

    def grid(self, p, kids, _node, inside, width):
        # Inside something else its own width isn't known when it's drawn: the cells wrap, and share each line.
        low, between = number(p.get("min"), 160, 480, 220), step(GAP, p.get("gap"), 4)
        cols = max(1, min(len(kids), int((width + between) // (low + between))))
        out = self.box({**p, "align": None}, kids, width / cols, {"direction": "row", "wrap": True, "align": "stretch", **fill(inside)}, gap=4, to="cell")
        basis = int((width - between * (cols - 1)) / cols * 0.8)  # a fifth of room, so a guess too wide doesn't break the line
        out["c"] = [{"t": "box", "s": {"direction": "column", "width": basis, "grow": 1, "min_width": min(low, 160)}, "c": [n]} for n in out["c"]]
        return out

    def card(self, p, kids, _node, inside, width):
        edge = pick(EDGE, p.get("tone"), "@line")
        size = {**fill(inside), "grow": 1, "basis": "auto"} if inside == "cell" else fill(inside)
        if [self.read(k)[0] for k in kids] == ["image"]:  # a picture to press is its own card
            p = {**p, "pad": 0}
        out = self.box(p, kids, width, {"direction": "column", **size, "background": "@card", "border": 1, "border_color": edge,
                                        "radius": 12}, gap=2, pad=3)
        if p.get("pad") == 0 and out["c"] and out["c"][0]["t"] == "image":
            out["c"][0]["s"]["radius"] = 11
        # Cards beside each other are as high as the highest: a closing row of buttons sits at the bottom of each.
        if inside == "cell" and len(out["c"]) > 2 and self.read(kids[-1])[0] == "row":
            out["c"][-1] = {"t": "box", "s": {"direction": "column", "grow": 1, "basis": "auto", "justify": "end", "min_width": 0}, "c": [out["c"][-1]]}
        return out

    def text(self, p, _kids, _node, inside, width):
        text = words(p.get("text"))
        if not text:
            return None
        style = {**pick(SIZE, p.get("size"), SIZE["body"]), "color": pick(TONE, p.get("tone"), TONE["normal"]), "min_width": 0}
        if pick(WEIGHT, p.get("weight")):
            style["font_weight"] = WEIGHT[p["weight"]]
        lines = number(p.get("lines"), 1, 6)
        if lines:
            style["truncate"] = True if int(lines) == 1 else int(lines)
        if inside == "page" and p.get("size") not in ("title", "hero"):
            style["max_width"] = READING
        if inside == "row":  # never narrower than it reads, up to a few words
            style.update(grow=1, width=0, min_width=min(170, int(len(text) * style["font_size"] * 0.56) + 2))
        return {"t": "text", "p": {"text": text}, "s": style}

    def markdown(self, p, _kids, _node, inside, width):
        text = words(p.get("text"))
        # `untrusted`: no HTML and no pictures. Its links come back as a `link` to check.
        return {"t": "markdown", "p": {"text": text, "markdown": {"untrusted": True}, "selectable": True},
                "s": {"width": "full", "max_width": READING, "min_width": 0, "font_size": 13.5, "line_height": 1.6}} if text else None

    def image(self, p, _kids, _node, inside, width):
        ratio, small = number(p.get("ratio"), 0.2, 8, 1.6), inside in ("row", "loose")
        size = {"height": 64, "width": round(64 * ratio), "shrink": 0} if small else {"width": "full", "aspect_ratio": ratio}
        out = {"t": "image", "p": {"alt": "" if small else words(p.get("alt"), 200), "fit": pick(FIT, p.get("fit"), "cover")},
               "s": {**size, "radius": 8, "overflow": "hidden", "background": "@pill", "align": "center", "justify": "center", "position": "relative"}}
        media = p.get("media")
        if isinstance(media, str) and MEDIA_RE.fullmatch(media):
            need = (64 * ratio if small else width) * PICTURE_SCALE
            width = next((w for w in PICTURE_WIDTHS if w >= need), PICTURE_WIDTHS[-1])
            out["p"]["pic"] = f"{media}-{width}"
            self.pics[out["p"]["pic"]] = (media, width)
        return out

    def icon(self, p, _kids, _node, inside, width):
        name = p.get("name")
        if not (isinstance(name, str) and NAME_RE.fullmatch(name)):
            return None
        return {"t": "icon", "p": {"name": name, "size": 16, "color": pick(TONE, p.get("tone"), "@text_muted")}, "s": {"shrink": 0}}

    def button(self, p, _kids, node, inside, width):
        label, icon = words(p.get("label"), 200), p.get("icon")
        icon = icon if isinstance(icon, str) and NAME_RE.fullmatch(icon) else None
        if not label and not icon:
            return None
        kind = pick(KIND, p.get("kind"), "plain")
        ink = {"primary": "@on_accent", "danger": "@danger"}.get(kind, "@text")
        style = {"direction": "row", "height": 30, "padding": [0, 14], "gap": 7, "align": "center", "justify": "center", "self": "start",
                 "shrink": 0, "max_width": "100%", "radius": 15, "font_size": 13, "color": ink, "background": "@accent" if kind == "primary" else "@pill"}
        if kind != "primary":
            style.update(border=1, border_color="@line")
        if inside in ("row", "loose"):
            style["self"] = "center"
        a = None if p.get("disabled") is True else self.act(node.get("do"))
        style.update({"opacity": 0.45} if a is None else {"cursor": "pointer", "hover": {"opacity": 0.9} if kind == "primary" else {"background": "@pill_hover"},
                                                        "active": {"opacity": 0.75}})
        c = [{"t": "icon", "p": {"name": icon, "size": 14, "color": ink}, "s": {"shrink": 0}}] if icon else []
        if label:
            c.append({"t": "text", "p": {"text": label}, "s": {"truncate": True, "min_width": 0}})
        out = {"t": "button", "s": style, "c": c, "a": a}
        if a is None:
            if words(p.get("why"), 300):
                out["why"] = words(p["why"], 300)
        return out

    def input(self, p, _kids, node, inside, width):
        fid = self.field(node, p)
        if not fid:
            return None
        lines = int(number(p.get("lines"), 1, 12, 1))
        self.fields[fid].update(value=words(p.get("value"), 10_000), act=self.act(node.get("do")), live=p.get("live") is True)
        return {"t": "input", "id": fid, "p": {"placeholder": words(p.get("placeholder"), 200), "max_length": 10_000, "multiline": lines > 1, "rows": lines,
                                               "change_ms": 250 if p.get("live") is True else 60, "value": self.fields[fid]["value"]},
                "s": {"grow": 1, "width": 0, "min_width": 120} if inside in ("row", "loose") else {"width": "full"}}

    def choice(self, p, _kids, node, inside, width):
        fid = self.field(node, p)
        options = p.get("options")
        options = [{"v": words(o.get("value"), 200), "l": words(o.get("label"), 80) or words(o.get("value"), 80)}
                   for o in options[:50] if isinstance(o, dict)] if isinstance(options, list) else []
        options = [o for o in options if o["v"]]
        if not fid or not options:
            return None
        value = words(p.get("value"), 200)
        self.fields[fid].update(value=value, act=self.act(node.get("do")), live=True, options=[o["v"] for o in options])
        return {"t": "choice", "id": fid, "p": {"value": value, "options": options}}

    def progress(self, p, _kids, _node, inside, width):
        value = number(p.get("value"), 0, 1)
        return {"t": "progress", "p": {"indeterminate": True} if value is None else {"value": value},
                "s": {"grow": 1, "width": 0, "min_width": 60} if inside in ("row", "loose") else {"width": "full"}}

    def divider(self, _p, _kids, _node, inside, width):
        return {"t": "box", "s": {"width": 1, "self": "stretch", "background": "@line"} if inside in ("row", "loose") else {"width": "full", "height": 1, "background": "@line"}, "c": []}

    def spacer(self, _p, _kids, _node, inside, width):
        return {"t": "box", "s": {"grow": 1, "min_height": 8, "min_width": 0}, "c": []}


NODES = {"column": Screen.column, "list": Screen.column, "row": Screen.row, "grid": Screen.grid, "card": Screen.card, "text": Screen.text,
         "markdown": Screen.markdown, "image": Screen.image, "icon": Screen.icon, "button": Screen.button, "input": Screen.input,
         "choice": Screen.choice, "progress": Screen.progress, "divider": Screen.divider, "spacer": Screen.spacer}
CLICKS = ("card", "row", "text")


# ---------------------------------------------------------------- one request

def ask(client, settings, req):
    """A request as the script or the command writes it, as the store's own answer and the origin it came from."""
    url, token = connection(settings)
    origin = origin_of(url)
    if "link" in req:
        return {"act": link(req["link"], origin)}, origin
    size = req.get("size") or {"w": 1000, "h": 800}
    body = {"v": 1, "screen": req.get("screen") or "", "params": req.get("params") or {}, "size": size, "dark": req.get("dark") is not False, "nodes": list(NODES)}
    if "event" in req:
        body.update(event=req["event"], data=req.get("data") or {}, fields=req.get("fields") or {})
        if req.get("press") is True:
            body["press"] = press(settings)
        return client.call(url, token, "screen_event", body), origin
    if req.get("have"):
        body["have"] = req["have"]
    return client.call(url, token, "screen", body), origin


def serve(client, settings, req, pictures=None):
    """The answer the script gets, and the topics of the screen in it (None: it holds none)."""
    try:
        got, origin = ask(client, settings, req)
        if "link" in req:
            return {"ok": True, **got}, None
        if "root" not in got and ("event" in req or got.get("same") is True):
            return {"ok": True, "done" if "event" in req else "same": True}, None
        s = Screen(got, origin, (req.get("size") or {}).get("w"))
        return {"ok": True, **s.out, "pics": pictures.want(origin, s.pics) if pictures else {}}, s.live
    except Failed as e:
        return {"ok": False, "why": e.why, "text": str(e)}, None
    except Exception as e:  # noqa: BLE001  (only its kind: the words could hold what was sent)
        print(f"store_screens: {type(e).__name__}", file=sys.stderr, flush=True)
        return {"ok": False, "why": "bad", "text": TEXTS["bad"]}, None


EVERY = "*"


def counts(runs):
    """How often the live link heard each topic change (`store-checkout listen` writes it)."""
    try:
        got = json.loads((Path(runs) / "screen-topics.json").read_text())
        return got if isinstance(got, dict) else {}
    except (OSError, ValueError):
        return {}


def note_topics(runs, payload, keep=100):
    """The live link's part: counts the topics a `screen` event names, and EVERY when the link is back after a break, as
    hints may have been missed. Only an open view looks at them."""
    topics = payload.get("topics") if isinstance(payload, dict) else None
    named = [t for t in topics if name_of(t)][:50] if isinstance(topics, list) else []
    if named:
        was = counts(runs)
        new = {**{k: v for k, v in was.items() if k not in named}, **{t: int(number(was.get(t), 0, 1 << 50, 0)) + 1 for t in named}}
        tmp = Path(runs) / f".screen-topics.{os.getpid()}"
        tmp.write_text(json.dumps(dict(list(new.items())[-keep:])))
        tmp.replace(Path(runs) / "screen-topics.json")


def main(settings, runs):
    client, lock = Client(), threading.Lock()
    shown = {"live": [], "at": counts(runs), "seq": 0}

    def say(o):
        with lock:
            sys.stdout.write(json.dumps(o, separators=(",", ":")) + "\n")
            sys.stdout.flush()

    pictures = Pictures(client, settings, say)

    def one(req):
        before = counts(runs)
        out, live = serve(client, settings, req, pictures)
        seq = req.get("seq") or 0
        with lock:
            if live is not None and seq >= shown["seq"]:
                shown.update(live=[*live, EVERY], at=before, seq=seq)
        say({"seq": seq, **out})

    def stamp():
        try:
            return (Path(settings) / "store.json").stat().st_mtime_ns
        except OSError:
            return None

    rest, conn, told = b"", stamp(), 0.0
    while True:
        # Looks around twice a second between requests: a topic of the open screen, or the box connected anew.
        if select.select([0], [], [], 0.5)[0]:
            more = os.read(0, 1 << 16)
            if not more:
                return 0
            *lines, rest = (rest + more).split(b"\n")
            for line in lines:
                try:
                    req = json.loads(line)
                except ValueError:
                    continue
                threading.Thread(target=one, args=(req,), daemon=True).start()
        if stamp() != conn:
            conn = stamp()
            say({"connection": conn is not None})
        now = counts(runs)
        with lock:
            stale = any(now.get(t) != shown["at"].get(t) for t in shown["live"])
        if stale and time.monotonic() - told >= 1:
            told = time.monotonic()
            with lock:
                shown["at"] = now
            say({"stale": True})


if __name__ == "__main__":
    sys.exit(main(sys.argv[1], sys.argv[2]))
