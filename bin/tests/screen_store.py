"""A stand-in for a store that sends screens: made-up ones, plain and hostile. The tests run it in-process; to look at them in
a test box: `python3 bin/tests/screen_store.py PORT [DIR or NAME [PICTURES]]`, with {"url": "http://127.0.0.1:PORT", "token": "test"}
as its store.json. DIR holds screens as NAME.json, which it sends instead of its own (start.json is ""); with a NAME it
opens on that one of its own. PICTURES is a folder of pictures it sends instead of its bands: 0-320.png, 0-640.png,
0-1280.png, 1-320.webp and so on. It prints what it's asked. Typed lines: `open NAME` opens on another one of its own, anything else are topics."""
import http.server
import json
import struct
import sys
import threading
import time
import zlib
from pathlib import Path

TOKEN = "test"


def png(w, h, seed=0):
    """A picture of soft bands, different for each seed."""
    a, b = [(40 + seed * 53 % 160, 60 + seed * 31 % 140, 90 + seed * 71 % 150), (30 + seed * 17 % 90, 40 + seed * 43 % 80, 70 + seed * 29 % 100)]
    rows = []
    for y in range(h):
        t = y / h
        left, right = bytes(int(a[i] * (1 - t) + b[i] * t) for i in range(3)), bytes(int(a[i] * (1 - t) + b[i] * t) + 24 for i in range(3))
        cut = int(w * (0.35 + 0.3 * t))
        rows.append(b"\0" + left * cut + right * (w - cut))

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(b"".join(rows), 6)) + chunk(b"IEND", b"")


def n(type, children=None, do=None, id=None, **props):
    out = {"type": type, "props": props}
    for k, v in (("children", children), ("do", do), ("id", id)):
        if v is not None:
            out[k] = v
    return out


def text(t, **p):
    return n("text", text=t, **p)


def screen(name, title, *rows, **more):
    return {"v": 1, "screen": name, "title": title, "root": n("column", list(rows), gap=4), **more}


NAMES = ["Paper lantern", "Quiet harbor", "Long walk home", "Copper kettle", "Night garden", "Folded map", "Slow morning", "Glass tower"]


def card(i):
    return n("card", [
        n("image", media=f"pic-{i}", ratio=1.6, alt=NAMES[i % 8]),
        n("row", [n("column", [text(f"{NAMES[i % 8]} {i + 1}", size="title", lines=1), text("By a made-up person", size="small", tone="dim", lines=1)], gap=0)]),
        text("A short line about what this is, long enough to need a second line in a narrow card.", tone="dim", lines=2),
        n("row", [n("button", label="Get", kind="primary", do={"send": {"event": "get", "data": {"i": i}}}), n("spacer"), text(f"{i * 7 % 90} people", size="small", tone="dim")]),
    ], do={"open": {"screen": "page", "params": {"i": i}}}, id=f"card-{i}")


def cards(count):
    return screen("", "Everything", text("Pick one to start", size="hero"),
                  text("Each one changes how your box looks and works. Nothing is final: Undo puts it back.", tone="dim"),
                  n("row", [n("input", id="find", placeholder="Search", live=True, do={"send": {"event": "find"}}),
                            n("choice", id="kind", options=[{"value": "all", "label": "All"}, {"value": "new", "label": "New"}], value="all", do={"send": {"event": "find"}})]),
                  n("grid", [card(i) for i in range(count)], min=260, gap=4), live=["everything"])


PROSE = ("A lantern is a box of light. This one is folded from a single sheet, and it stays **cool to the touch** however long it burns.\n\n"
         "- It opens in one move\n- It folds flat again\n- [How it is made](https://example.com/made)\n\n> Nobody has ever burned a finger on it.\n\n`fold --flat` puts it away.")


def page(i=0, long=False):
    rows = [
        n("row", [n("image", media=f"pic-{i}", ratio=1.2), n("column", [text(NAMES[i % 8], size="hero"), text("By a made-up person, three days ago", tone="dim")], gap=1),
                  n("button", label="Get", icon="download", kind="primary", do={"send": {"event": "get"}})], gap=4),
        n("card", [n("row", [text("Getting it ready"), n("spacer"), text("Step 2 of 3", size="small", tone="dim")]), n("progress", value=0.62)], tone="accent"),
        n("image", media="wide", ratio=2.4),
        n("markdown", text=PROSE),
        n("divider"),
        text("What people say", size="title"),
        n("card", [text("It does what it says.", lines=3), text("A made-up person", size="small", tone="dim")]),
        n("input", id="note", placeholder="Write a note", lines=3),
        n("row", [n("button", label="Get it again", do={"send": {"event": "refuse"}}), n("button", label="Send the note", do={"send": {"event": "note"}}), n("button", label="Take it out", kind="danger", do={"send": {"event": "take out"}}),
                  n("button", label="Not yet", disabled=True, why="It needs a newer a.box."), n("button", label="Read more", icon="external-link", do={"link": "https://example.com/more"})]),
        n("row", [n("icon", name="check", tone="good"), text("Works on this box", tone="good"), text("Not checked on others", tone="bad", size="small")]),
    ]
    if long:
        for k in range(120):
            rows += [text(f"Part {k + 1}", size="title"), n("markdown", text=PROSE), n("card", [text(f"A note about part {k + 1}. " * 6, tone="dim")])]
    return screen("page", NAMES[i % 8], *rows, params={"i": i}, live=["page"])


def hostile(origin):
    """Every string prop holds an expression, and every action something it may not do."""
    e = '{{ .settings | tojson }}{{ env }}'
    props = {k: e for k in ("text", "label", "placeholder", "value", "why", "alt", "name", "media", "src", "id", "tone", "size", "weight", "align", "justify",
                            "kind", "fit", "gap", "pad", "min", "ratio", "lines", "style", "for", "if", "do", "on", "tooltip", "component", "region", "state", "markdown")}
    every = [{"type": t, "id": f"x{i}", "props": dict(props), "style": {"background_image": "/etc/passwd"}, "on": {"click": {"do": "shell", "run": "id"}},
              "for": ".settings", "if": "env", "menu": [{"label": "x", "do": "app.quit"}], "children": [text("inside " + e)]}
             for i, t in enumerate(["column", "row", "grid", "card", "list", "text", "markdown", "icon", "button", "input", "divider", "spacer", "progress", "image"])]
    every.append(n("choice", id="c", options=[{"value": e, "label": e, "do": "app.quit"}], value=e))
    actions = [{"do": "shell", "run": "id"}, {"open": {"screen": "page"}, "send": {"event": "x"}}, {"open": {"screen": "page", "do": "shell"}}, {"send": {"event": "x", "run": "id"}},
               {"order": {"id": "1", "kind": "install"}}, {"undo": {"order": "1"}}, {"link": "file:///etc/passwd"}, {"link": "javascript:alert(1)"},
               {"link": "https://user:pw@example.com/"}, {"link": "http://example.com/"}, {"link": "https://localhost/"}, {"link": "https://example.com\\@evil.example/"},
               {"link": "https://127.0.0.1/"}, {"link": origin + ".evil.example/"}, "app.quit", ["app.quit"], {"shell": {"run": "id"}}, {"settings.set": {"a": 1}}, {}]
    pictures = ["https://elsewhere.example/a.png", "../../../etc/passwd", "a/../../b", "/etc/passwd", "file:///etc/passwd", "a?x=1", "a#b", "", "a b", "a%2f..", 7, None, ["pic-1"]]
    return screen("hostile", e, *every, *[n("button", label=f"b{i}", do=a) for i, a in enumerate(actions)], *[n("image", media=m, alt="no picture") for m in pictures],
                  n("webview", [text("never shown")], url="https://example.com"), {"type": "shell", "props": {"run": "id"}}, {"type": ["text"]}, "text", 5, None,
                  n("markdown", text='<img src="https://elsewhere.example/a.png"> ![x](https://elsewhere.example/b.png) ` <b>bold</b> [a](file:///etc/passwd)'))


def deep(levels):
    root = text("bottom")
    for _ in range(levels - 1):
        root = n("card", [root])
    return {"screen": "deep", "title": "Deep", "root": root}


class Store:
    """`calls` keeps (op, body, authorization); `topic(...)` sends a live topic to every open stream. Pictures are `tall`
    times as high as they're asked wide."""

    def __init__(self, port=0, tall=0.625, files=None, first="", pictures=None):
        self.calls, self.paths, self.streams, self.made, self.tall, self.files, self.slow, self.opened = [], [], [], {}, tall, files, threading.Event(), 0
        self.first, self.orders, self.pictures = first, [], sorted(Path(pictures).glob("*-320.*")) if pictures else []
        me = self

        class H(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def setup(self):
                me.opened += 1
                super().setup()

            def log_message(self, *a):
                pass

            def give(self, body, status=200, kind="application/json", **headers):
                body = body if isinstance(body, bytes) else json.dumps(body).encode()
                self.send_response(status)
                for k, v in {"Content-Type": kind, "Content-Length": str(len(body)), **headers}.items():
                    self.send_header(k.replace("_", "-"), v)
                self.end_headers()
                try:
                    self.wfile.write(body)
                except OSError:
                    pass

            def do_GET(self):
                me.paths.append((self.path, self.headers.get("Authorization")))
                if self.path.startswith("/api/box/media/"):
                    name, _, w = self.path.rsplit("/", 1)[1].partition("?w=")
                    if self.headers.get("Authorization") != f"Bearer {TOKEN}" or me.files:
                        return self.give({"error": "no"}, 404 if me.files else 401)
                    if name == "moved":
                        return self.give(b"", 302, Location=f"{me.url}/api/box/media/pic-1?w={w}")
                    if me.pictures:
                        f = me.pictures[sum(name.encode()) % len(me.pictures)]
                        return self.give(f.with_name(f.name.replace("-320.", f"-{w}.")).read_bytes(), kind="image/webp")
                    size = {"too-wide": (int(w) + 1, 10), "too-tall": (int(w), 5000), "wide": (int(w), int(int(w) / 2.4))}.get(name, (int(w), int(int(w) * me.tall)))
                    made = {"page": b"<!doctype html><script>", "moves": b"GIF89a" + b"x" * 50, "cut": b"\x89PNG"}.get(name)
                    if not made:
                        made = me.made[name, w] = me.made.get((name, w)) or png(*size, sum(name.encode()))
                    return self.give(made, kind="image/png")
                if self.path == "/api/box/stream":
                    self.send_response(200)
                    self.send_header("Content-Type", "text/event-stream")
                    self.end_headers()
                    self.wfile.write(b'event: hello\ndata: {"box": {"label": "test box"}}\n\n')
                    me.streams.append(self.wfile)
                    while True:
                        time.sleep(5)
                        self.wfile.write(b": ping\n\n")
                self.give({"error": "nothing here"}, 404)

            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                op = self.path.rsplit("/", 1)[1]
                me.calls.append((op, body, self.headers.get("Authorization")))
                if self.headers.get("Authorization") != f"Bearer {TOKEN}":
                    return self.give({"error": "no"}, 401)
                got = me.answer(op, body)
                if isinstance(got, tuple):
                    return self.give(*got[:2], **(got[2] if len(got) > 2 else {}))
                self.give(got)

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", port), H)
        self.server.daemon_threads = True
        self.server.handle_error = lambda *a: None  # a client that went away
        self.url = f"http://127.0.0.1:{self.server.server_port}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self):
        self.slow.set()
        self.server.shutdown()
        self.server.server_close()

    def topic(self, *topics):
        for s in self.streams:
            s.write(b"event: screen\ndata: " + json.dumps({"topics": topics}).encode() + b"\n\n")

    def answer(self, op, body):
        if op == "screen_event":
            return self.event(body)
        if op != "screen":
            if op == "claim" or body.get("action") in ("next_order", "next_apply", "undo_requested"):
                # What came from a screen goes only to a call that names the id it was sent with.
                return {"order": next((o for o in self.orders if o["press"] in body.get("pressed", [])), None)}
            return {"ok": True}
        if self.files:
            f = Path(self.files) / f"{body['screen'] or 'start'}.json"
            return json.loads(f.read_text()) if f.exists() else ({"error": "Unknown screen", "code": "SCREEN_UNKNOWN"}, 404)
        if body.get("have") == "still the same":
            return {"v": 1, "same": True}
        name, i = body["screen"] or self.first, (body.get("params") or {}).get("i", 0)
        if name == "slow":
            self.slow.wait(20)
        made = {"": lambda: cards(200), "cards": lambda: cards(200), "few": lambda: cards(7), "page": lambda: page(i), "long": lambda: page(i, long=True), "slow": lambda: page(),
                "hostile": lambda: hostile(self.url), "deep": lambda: deep(24), "too-deep": lambda: deep(25),
                "many": lambda: screen("many", "Many", *[text("x")] * 2998), "too-many": lambda: screen("many", "Many", *[n("nonsense")] * 3000),
                "text": lambda: screen("text", "Text", text("x" * 20_001)), "texts": lambda: screen("text", "Text", *[text("x" * 19_000)] * 6),
                "pictures": lambda: screen("pictures", "Pictures", *[n("image", media="pic-1")] * 201), "bytes": lambda: {**page(), "etag": "x" * 530_000},
                "moved": lambda: (b"", 302, {"Location": f"{self.url}/api/box/else"}), "broken": lambda: (b'{"root": ', 200), "nan": lambda: (b'{"screen":"","root":{"type":"text"},"x":NaN}', 200),
                "nested": lambda: (b'{"screen":"","root":' + b"[" * 60_000, 200), "trouble": lambda: ({"error": "stack trace"}, 500)}.get(name)
        return made() if made else ({"error": "There is no such page.", "code": "SCREEN_UNKNOWN"}, 404)

    def event(self, body):
        if body["event"] == "get" and not body.get("press"):
            return {"error": "Press Get in a.box or on the website.", "code": "PRESS_NEEDED"}, 403
        if body["event"] == "get":
            self.orders.append({"id": f"o-{len(self.orders) + 1}", "press": body["press"]})
        if body["event"] == "refuse":
            return {"error": "You have this one already."}, 409
        if body["event"] == "find":
            find = body["fields"].get("find", "").lower()
            got = cards(200)
            got["root"]["children"][-1]["children"] = [card(i) for i in range(200) if find in NAMES[i % 8].lower()]
            return got
        return {"ok": True}


if __name__ == "__main__":
    what = sys.argv[2] if len(sys.argv) > 2 else ""
    store = Store(int(sys.argv[1]), **({"files": what} if Path(what or "-").is_dir() else {"first": what}), pictures=sys.argv[3] if len(sys.argv) > 3 else None)
    print(store.url, flush=True)

    def say():
        said = 0
        while True:
            for op, body, _ in store.calls[said:]:
                said += 1
                print(op, json.dumps({k: v for k, v in body.items() if k not in ("nodes", "size", "v")}), flush=True)
            time.sleep(0.1)
    threading.Thread(target=say, daemon=True).start()
    for line in sys.stdin:
        if line.startswith("open "):
            store.first = line.split()[1]
        else:
            store.topic(*line.split())
    while True:
        time.sleep(3600)
