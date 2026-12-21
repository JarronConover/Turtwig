"""settings_port: edits to a.box's default settings as settings of your own, on made-up defaults and on the real ones."""
import copy
import json
import random
import sys
import tempfile
import unittest
from pathlib import Path

BIN = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(BIN))
import abxcfg  # noqa: E402
import corelib  # noqa: E402
import settings_port as port  # noqa: E402
from jsonc import jsonc_load  # noqa: E402

BASE = {
    "theme": {"accent": "#111111", "text": "#222222", "fonts": ["a", "b"]},
    "state": {"open": True, "width": 300},
    "views": {"main": {"type": "row", "id": "main", "children": [{"type": "Side", "id": "side"}, {"type": "Body", "id": "body"}, {"type": "Foot", "id": "foot"}]}},
    "components": {
        "Side": {"type": "col", "id": "side-box", "children": [{"type": "text", "id": "title", "text": "Title", "style": {"size": 12}}, {"type": "text", "text": "One"}, {"type": "text", "text": "Two"}]},
        "Plain": {"type": "col", "children": [{"type": "text", "text": "First"}, {"type": "text", "text": "Second"}]}},
    "events": {"done": {"do": "ring"}},
    "keys": [{"key": "cmd-k", "do": "palette"}, {"key": "cmd-b", "do": "side"}, {"key": "cmd-b", "if": ".x", "do": "other"}],
    "commands": [{"label": "Open", "do": "open"}, {"id": "c2", "label": "Close", "do": "close"}],
}


def kids(d, c):
    return d["components"][c]["children"]


class Port(unittest.TestCase):
    def carry(self, mine=None, new=None, user=None, base=BASE):
        """Both edits made on `base`, the fork's carried over; checks that the box then looks as the three-way merge says, that the
        person's own settings win, and that Undo takes out exactly what went in. Returns what port said."""
        m, n = copy.deepcopy(base), copy.deepcopy(base)
        if mine:
            mine(m)
        if new:
            new(n)
        said = port.port(base, m, n, user or {})
        text = "{\n  // mine\n" + json.dumps({"window": {"width": 900}, **(user or {})}, indent=2)[2:] + "\n"
        after, changes, _ = port.write_in(text, said, "From the fork")
        got, problems = port.effective(n, jsonc_load(after))
        want, _ = port.effective(said["want"], jsonc_load(text))
        self.assertEqual(problems, [], after)
        self.assertEqual(port.differs(port.tidy(got), port.tidy(want)), [], after)
        with tempfile.TemporaryDirectory() as t:
            f = Path(t) / "settings.jsonc"
            f.write_text(after)
            undone, kept = corelib.sc.undo_settings_changes(f, changes, "core move")
            self.assertEqual(kept, [])
            self.assertEqual(jsonc_load(f.read_text()), jsonc_load(text))
            self.assertIn("// mine", f.read_text())
        self.got = got
        return said

    def test_values_keys_and_commands(self):
        def edit(m):
            m["theme"]["accent"] = "#ff0000"
            del m["state"]["width"]
            m["theme"]["fonts"] = ["c"]
            m["keys"][0]["do"] = "mine"
            del m["keys"][1]
            m["commands"] = [{"id": "c2", "label": "Shut", "do": "close"}, {"label": "New", "do": "new"}]
        said = self.carry(edit)
        self.assertEqual((said["merge"]["theme"], said["merge"]["state"]), ({"accent": "#ff0000", "fonts": ["c"]}, {"width": None}))
        self.assertEqual(said["patch"], [])

    def test_a_node_with_an_id_is_patched_so_core_can_change_the_rest(self):
        said = self.carry(lambda m: kids(m, "Side")[0].update(text="Mine"), lambda n: kids(n, "Side").append({"type": "text", "text": "Three"}))
        self.assertEqual(said["patch"], [{"id": "title", "set": {"text": "Mine"}}])
        self.assertEqual([k["text"] for k in self.got["components"]["Side"]["children"]], ["Mine", "One", "Two", "Three"])
        self.assertEqual(said["frozen"], [])

    def test_added_moved_and_removed_nodes(self):
        def edit(m):
            c = m["views"]["main"]["children"]
            c.insert(1, {"type": "Clock", "id": "clock"})
            c.append(c.pop(0))
            c.pop(1 if c[1].get("id") == "body" else 2)
        said = self.carry(edit, lambda n: n["views"]["main"]["children"].append({"type": "New", "id": "new"}))
        self.assertEqual(said["frozen"], [])
        ids = [k["id"] for k in self.got["views"]["main"]["children"]]
        self.assertNotIn("body", ids)
        self.assertIn("new", ids)
        self.assertEqual(ids.index("clock") < ids.index("foot") < ids.index("side"), True, ids)

    def test_a_node_without_an_id_freezes_its_list_and_says_so(self):
        said = self.carry(lambda m: kids(m, "Plain")[1].update(text="Mine"))
        self.assertEqual(len(said["frozen"]), 1)
        self.assertIn("Plain", said["frozen"][0])

    def test_both_changed_the_same_thing(self):
        said = self.carry(lambda m: m["theme"].update(accent="#ff0000"), lambda n: n["theme"].update(accent="#00ff00"))
        self.assertEqual((self.got["theme"]["accent"], len(said["both"])), ("#ff0000", 1))

    def test_both_made_the_same_change(self):
        said = self.carry(lambda m: m["theme"].update(accent="#ff0000"), lambda n: n["theme"].update(accent="#ff0000"))
        self.assertEqual((said["merge"], said["patch"], said["both"]), ({}, [], []))

    def test_core_took_it_out(self):
        said = self.carry(lambda m: m["state"].update(width=200), lambda n: n["state"].pop("width"))
        self.assertEqual([(g["path"], g["value"]) for g in said["gone"]], [("state.width", 200)])

    def test_your_own_settings_stand(self):
        self.carry(lambda m: (m["theme"].update(accent="#ff0000", text="#000000"), kids(m, "Side")[0].update(text="Fork")),
                   user={"theme": {"accent": "#123456"}, "patch": [{"id": "title", "set": {"text": "Own"}}]})
        self.assertEqual((self.got["theme"]["accent"], self.got["theme"]["text"], kids(self.got, "Side")[0]["text"]), ("#123456", "#000000", "Own"))

    def test_many_random_edits(self):
        """Whatever was edited, the box looks as it did, or port says which part it can't place."""
        for seed in range(150):
            r = random.Random(seed)
            with self.subTest(seed=seed):
                self.carry(lambda m: [scramble(m, r) for _ in range(r.randint(1, 4))], lambda n: [scramble(n, r) for _ in range(r.randint(0, 2))])

    def test_the_real_defaults(self):
        real = abxcfg.app_defaults(BIN.parent, ["abox-classic"])

        def edit(m):
            m["theme"]["accent"] = "#ff0000"
            m["components"]["Mine"] = {"type": "text", "text": "x"}
            m["views"]["main"]["children"].append({"type": "Mine", "id": "mine"})
        said = self.carry(edit, base=real)
        self.assertEqual((said["frozen"], said["unplaced"]), ([], []))


def scramble(d, r):
    """One made-up edit somewhere in a settings tree."""
    lists = [d["views"]["main"]["children"], kids(d, "Side"), kids(d, "Plain")]
    c = r.choice(lists)
    what = r.randrange(8)
    if what == 0:
        d["theme"][r.choice(["accent", "text", "extra"])] = f"#{r.randrange(16 ** 6):06x}"
    elif what == 1:
        d["state"].pop(r.choice(["open", "width"]), None)
    elif what == 2 and c:
        r.choice(c)["text"] = f"t{r.randrange(1000)}"
    elif what == 3:
        c.insert(r.randint(0, len(c)), {"type": "text", "text": f"n{r.randrange(1000)}", **({"id": f"id{r.randrange(10 ** 6)}"} if r.random() < .6 else {})})
    elif what == 4 and len(c) > 1:
        c.pop(r.randrange(len(c)))
    elif what == 5 and len(c) > 1:
        c.insert(r.randrange(len(c)), c.pop(r.randrange(len(c))))
    elif what == 6:
        d["keys"].append({"key": f"cmd-{r.choice('xyz')}", "do": f"a{r.randrange(100)}"})
    elif what == 7:
        d["components"][f"C{r.randrange(5)}"] = {"type": "text", "text": f"c{r.randrange(100)}"}


if __name__ == "__main__":
    unittest.main()
