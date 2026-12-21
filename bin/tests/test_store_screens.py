"""bin/store_screens.py against a stand-in store (screen_store.py): what may come through from a store, and what may not."""
import json
import re
import subprocess
import sys
import tempfile
import time
import types
import unittest
from importlib.machinery import SourceFileLoader
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import screen_store  # noqa: E402
import store_screens as ss  # noqa: E402

# Every key a node for the app may have, and every style key: the translation writes no other.
NODE_KEYS = {"t", "id", "p", "s", "a", "c", "busy", "why"}
PROPS = {"text", "markdown", "selectable", "pic", "alt", "fit", "name", "size", "color", "placeholder", "max_length", "multiline", "rows", "change_ms",
         "value", "options", "indeterminate", "untrusted"}
STYLES = {"direction", "gap", "padding", "align", "justify", "wrap", "width", "height", "min_width", "max_width", "min_height", "grow", "shrink", "self", "background", "border",
          "border_color", "radius", "overflow", "font_size", "font_weight", "line_height", "color", "truncate", "text_align", "aspect_ratio", "opacity", "basis", "cursor", "hover", "active", "position"}


def walk(rows):
    todo = [x for r in rows for x in (r.get("cells") or [r["n"]])]
    while todo:
        x = todo.pop()
        yield x
        todo += x.get("c") or []


class Screens(unittest.TestCase):
    def setUp(self):
        self.store = screen_store.Store()
        self.addCleanup(self.store.close)
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = Path(self.tmp.name)
        (self.dir / "runs").mkdir()
        p = mock.patch.dict("os.environ", {"AGENT_BOX_HOME": str(self.dir / "home")})
        p.start()
        self.addCleanup(p.stop)
        self.connect()
        self.client = ss.Client()
        self.addCleanup(self.client.close)

    def connect(self, token=screen_store.TOKEN):
        (self.dir / "store.json").write_text(json.dumps({"url": self.store.url, "token": token}))

    def ask(self, name="", **req):
        return ss.serve(self.client, self.dir, {"screen": name, **req})[0]

    def test_a_page_of_cards_is_rows_that_can_be_drawn_one_by_one(self):
        got = self.ask()
        self.assertTrue(got["ok"], got)
        self.assertEqual([("cells" in r) for r in got["rows"]], [False, False, False, True])
        self.assertEqual(len(got["rows"][3]["cells"]), 200)
        first = got["rows"][3]["cells"][0]
        self.assertEqual(got["acts"][first["a"]], {"open": {"screen": "page", "params": {"i": 0}}})
        op, body, auth = self.store.calls[-1]
        self.assertEqual((op, body["v"], body["screen"], auth), ("screen", 1, "", "Bearer test"))
        self.assertLessEqual({"v", "size", "dark", "nodes"}, set(body))
        self.assertIn("choice", body["nodes"])
        self.ask("few", event="note")
        self.assertLessEqual({"v", "size", "dark", "nodes", "event", "fields"}, set(self.store.calls[-1][1]))
        self.assertNotIn("press", self.store.calls[-1][1])
        self.assertEqual(self.ask(have="still the same"), {"ok": True, "same": True})

    def test_the_same_screen_gives_its_fields_and_actions_the_same_names(self):
        a, b, other = self.ask("page"), self.ask("page", params={"i": 1}), self.ask("long")
        self.assertEqual((list(a["fields"]), a["key"], list(a["acts"])), (list(b["fields"]), b["key"], list(b["acts"])))
        self.assertNotEqual(self.ask("few")["key"], other["key"])

    def test_nothing_hostile_comes_through(self):
        got = self.ask("hostile")
        self.assertTrue(got["ok"], got)
        for x in walk(got["rows"]):
            self.assertLessEqual(set(x), NODE_KEYS)
            self.assertLessEqual(set(x.get("p") or {}), PROPS)
            self.assertLessEqual(set(x.get("s") or {}), STYLES)
            self.assertIn(x["t"], ("box", "button", "text", "markdown", "image", "icon", "input", "choice", "progress"))
            if x["t"] == "image" and "pic" in x["p"]:
                self.assertRegex(x["p"]["pic"], r"^[A-Za-z0-9][A-Za-z0-9_-]*-(320|640|1280)$")
            # An expression may only be where the app shows text; styles and names are ours.
            for k, v in [*(x.get("s") or {}).items(), *((k, v) for k, v in (x.get("p") or {}).items() if k not in ("text", "placeholder", "value", "options", "alt")), ("id", x.get("id"))]:
                self.assertNotIn("{{", json.dumps(v), (x["t"], k))
        self.assertNotIn("never shown", json.dumps(got))
        self.assertNotIn("passwd", json.dumps([x.get("s") for x in walk(got["rows"])] + [got["acts"]]))
        self.assertEqual(got["acts"], {}, "not one of those actions may be taken")

    def test_actions_are_taken_only_exactly_as_written(self):
        at = "https://store.example"
        for do, want in [({"open": {"screen": ""}}, {"open": {"screen": "", "params": {}}}), ({"send": {"event": "x", "data": {"a": [1]}}}, {"send": {"event": "x", "data": {"a": [1]}}}),
                         ({"order": {"id": "1", "kind": "install"}}, None), ({"undo": {"order": "abc"}}, None),
                         ({"link": "https://example.com/a?b=c"}, {"link": "https://example.com/a?b=c", "own": False}), ({"link": at + "/x"}, {"link": at + "/x", "own": True}),
                         ({"link": at + ".evil.example/"}, {"link": at + ".evil.example/", "own": False}), ({"link": "https://examрle.com/"}, None),
                         ({"link": "https://example.com/‮gpj"}, None), ({"link": "https://example.com:99999/"}, None), ({"link": "HTTPS://example.com"}, {"link": "HTTPS://example.com", "own": False}),
                         ({"send": {"event": "x", "data": {"a": "y" * 9000}}}, None), ({"send": {"event": "x", "data": {"a": "\ud800"}}}, None), ({"send": {"event": ""}}, None),
                         ({"send": {"event": "x", "data": json.loads("[" * 40 + "]" * 40)}}, None), ({"send": {"event": "x", "data": {"a": json.loads("[" * 40 + "]" * 40)}}}, None),
                         ({"open": {"screen": 5}}, None), ({"open": {}}, None)]:
            self.assertEqual(ss.action(do, at), want, do)

    def test_over_a_limit_nothing_is_drawn(self):
        for name in ("too-deep", "too-many", "text", "texts", "pictures", "bytes"):
            got = self.ask(name)
            self.assertEqual((got["ok"], got.get("why")), (False, "big"), name)
        for name in ("broken", "nan", "nested", "moved"):
            got = self.ask(name)
            self.assertIn(got.get("why"), ("bad", "trouble"), name)
        self.assertFalse([p for p in self.store.calls if p[0] == "else"], "a redirect is not followed")
        for name in ("deep", "many"):
            self.assertTrue(self.ask(name)["ok"], name)

    def test_what_goes_wrong_is_said_in_plain_words(self):
        self.assertEqual(self.ask("nowhere")["text"], "That page isn't in the store anymore.")
        self.assertEqual(self.ask("trouble")["text"], ss.TEXTS["trouble"])
        self.assertEqual(self.ask("", event="refuse")["text"], "You have this one already.")
        self.connect("wrong")
        self.assertEqual(self.ask()["why"], "refused")
        (self.dir / "store.json").write_text(json.dumps({"url": "http://127.0.0.1:9", "token": "x"}))
        self.assertEqual(self.ask()["why"], "unreachable")
        (self.dir / "store.json").unlink()
        self.assertEqual(self.ask()["why"], "not_connected")
        with mock.patch.object(self.store, "answer", lambda *a: ({"error": "Unknown box operation \"screen\""}, 404)):
            self.connect()
            self.assertEqual(self.ask()["why"], "none", "a store from before screens")

    def test_a_slow_store_is_given_up_on(self):
        with mock.patch.object(ss, "SECONDS", 0.5):
            t = time.monotonic()
            self.assertEqual(self.ask("slow")["why"], "slow")
            self.assertLess(time.monotonic() - t, 5)

    def test_clicks_share_a_connection_and_an_event_is_never_sent_twice(self):
        for _ in range(3):
            self.ask("few")
        self.assertEqual(self.store.opened, 1)
        conn = self.client.idle[0][2]
        conn.sock.close()  # as when the store closed it meanwhile
        self.assertTrue(self.ask("few")["ok"])
        self.client.idle[0][2].sock.close()
        before = len(self.store.calls)
        self.assertEqual(self.ask("few", event="note")["why"], "unreachable")
        self.assertEqual(len(self.store.calls), before)

    def test_the_running_helper_answers_hears_topics_and_never_says_the_token(self):
        token = "abxt_" + "s" * 40
        with mock.patch.object(screen_store, "TOKEN", token):
            self.connect(token)
            p = subprocess.Popen([sys.executable, str(Path(ss.__file__)), str(self.dir), str(self.dir / "runs")], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            self.addCleanup(p.kill)
            said = []

            def send(o):
                p.stdin.write(json.dumps(o) + "\n")
                p.stdin.flush()

            def hear():
                said.append(p.stdout.readline())
                return json.loads(said[-1])
            send({"seq": 1, "screen": "page"})
            got = hear()
            self.assertEqual((got["seq"], got["ok"], got["title"], got["pics"]), (1, True, "Paper lantern", {}))
            files = {}
            while len(files) < 2:
                files.update(hear()["pics"])
            self.assertEqual(set(files), {"pic-0-320", "wide-1280"})
            self.assertEqual(Path(files["wide-1280"]).read_bytes()[:4], b"\x89PNG")
            # A slow one doesn't hold up the next.
            send({"seq": 2, "screen": "slow"})
            send({"seq": 3, "screen": "page"})
            self.assertEqual(hear()["seq"], 3)
            self.store.slow.set()
            self.assertEqual(hear()["seq"], 2)
            ss.note_topics(self.dir / "runs", {"topics": ["something else"]})
            ss.note_topics(self.dir / "runs", {"topics": ["page", 5, "x" * 999]})
            self.assertEqual(hear(), {"stale": True})
            ss.note_topics(self.dir / "runs", {"topics": [ss.EVERY]})
            self.assertEqual(hear(), {"stale": True}, "the link is back after a break")
            send({"seq": 4, "link": "https://example.com/"})
            self.assertEqual(hear()["act"], {"link": "https://example.com/", "own": False})
            (self.dir / "store.json").unlink()
            self.assertEqual(hear(), {"connection": False})
            p.stdin.close()
            self.assertEqual(p.wait(10), 0, "it ends with the view")
            self.assertNotIn(token, "".join(said) + p.stdout.read() + p.stderr.read())
            p.stdout.close()
            p.stderr.close()

    def test_a_press_is_written_down_before_it_is_sent(self):
        seen = []
        real = self.store.answer
        with mock.patch.object(self.store, "answer", lambda op, body: seen.append(ss.pressed(self.dir)) or real(op, body)):
            self.assertEqual(self.ask("few", event="get")["text"], "Press Get in a.box or on the website.")
            self.assertTrue(self.ask("few", event="get", press=True)["ok"])
            self.assertFalse(self.ask("few", event="get", press="true")["ok"])
        self.assertEqual(seen[0], [])
        self.assertEqual(seen[1], [self.store.calls[-2][1]["press"]])
        f = self.dir / "store-presses.json"
        self.assertEqual(f.stat().st_mode & 0o777, 0o600)
        now = time.time()
        f.write_text(json.dumps([[now - 8 * 86400, "old"], *[[now - 250 + i, f"id{i}"] for i in range(250)]]))
        self.assertEqual((len(ss.pressed(self.dir)), ss.pressed(self.dir)[-1]), (200, "id249"))
        new = ss.press(self.dir)
        self.assertEqual((len(json.loads(f.read_text())), ss.pressed(self.dir)[-1]), (200, new))
        f.write_text("{")
        self.assertEqual(ss.pressed(self.dir), [])
        ss.press(self.dir)
        self.assertEqual(len(ss.pressed(self.dir)), 1)

    def test_every_call_that_hands_out_work_names_the_presses_of_this_box(self):
        sc = SourceFileLoader("store_checkout_presses", str(Path(ss.__file__).with_name("store-checkout"))).load_module()
        (self.dir / "store.json").write_text(json.dumps({"url": self.store.url, "token": screen_store.TOKEN, "runnerToken": screen_store.TOKEN}))
        box = types.SimpleNamespace(settings=self.dir)
        pressed = [ss.press(self.dir), ss.press(self.dir)]
        store = sc.Store(box)
        for action in ("next_order", "next_apply", "undo_requested", "order_status"):
            store.action(action, order="o-1")
        store.runner().claim()
        got = [(body.get("action") or op, body.get("pressed")) for op, body, _ in self.store.calls]
        self.assertEqual(got, [("next_order", pressed), ("next_apply", pressed), ("undo_requested", pressed), ("order_status", None), ("claim", pressed)])

    def test_nothing_is_sent_when_the_press_cannot_be_written_down(self):
        (self.dir / "store-presses.json").mkdir()  # a file can't take its place
        got = self.ask("few", event="get", press=True)
        self.assertEqual((got["ok"], got["text"].split(":")[0]), (False, "Nothing was sent"))
        self.assertEqual(self.store.calls, [])

    def test_what_the_token_orders_from_another_machine_is_never_picked_up_here(self):
        sc = SourceFileLoader("store_checkout_elsewhere", str(Path(ss.__file__).with_name("store-checkout"))).load_module()
        tokens = json.dumps({"url": self.store.url, "token": screen_store.TOKEN, "runnerToken": screen_store.TOKEN})
        elsewhere = self.dir / "elsewhere"
        elsewhere.mkdir()
        for d in (self.dir, elsewhere):
            (d / "store.json").write_text(tokens)

        def picked_up(settings):
            store = sc.Store(types.SimpleNamespace(settings=settings))
            got = [store.runner().claim(), *[store.action(a) for a in ("next_order", "next_apply", "undo_requested")]]
            return [(g["order"] or {}).get("id") for g in got]
        self.assertTrue(ss.serve(self.client, elsewhere, {"screen": "few", "event": "get", "press": True})[0]["ok"])
        self.client.call(self.store.url, screen_store.TOKEN, "screen_event", {"screen": "", "event": "get", "press": "made-up"})
        self.assertEqual(len(self.store.orders), 2)
        self.assertEqual(picked_up(self.dir), [None] * 4)
        self.assertTrue(self.ask("few", event="get", press=True)["ok"])
        self.assertEqual(picked_up(self.dir), ["o-3"] * 4, "only what was pressed here")

    def test_only_a_still_picture_of_the_asked_size_is_kept(self):
        said = []
        pics = ss.Pictures(self.client, self.dir, said.append)
        pics.dir.mkdir(parents=True)
        for name in ("too-wide", "too-tall", "page", "moves", "cut", "moved"):
            with self.assertRaises(ss.Failed, msg=name):
                pics.fetch(self.store.url, name, 320)
        self.assertEqual(list(pics.dir.iterdir()), [])
        f = pics.fetch(self.store.url, "pic-1", 320)
        self.assertEqual(pics.want(self.store.url, {"a": ("pic-1", 320)}), {"a": str(f)})
        with self.assertRaises(ss.Failed):
            pics.fetch("https://elsewhere.example", "pic-1", 320)  # connected to another store meanwhile
        with mock.patch.object(ss, "KEEP_PICTURES", 1):
            pics.prune()
        self.assertEqual(list(pics.dir.iterdir()), [])
        self.assertEqual(ss.picture_size(b"RIFF\x00\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00\x10\x00\x00\x00\x3f\x01\x00\xc7\x00\x00"), ("webp", 320, 200))
        self.assertIsNone(ss.picture_size(b"RIFF\x00\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00\x02\x00\x00\x00\x3f\x01\x00\xc7\x00\x00"), "one that moves")


if __name__ == "__main__":
    unittest.main()
