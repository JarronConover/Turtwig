"""What a box's layers add to store-checkout. A layer that brings tools for the store says so in its package.json:

    "store": {"code": "store_tools.py", "commands": ["name", ...], "alone": ["name", ...]}

Its code runs only on a box that has the layer, or for a command in `alone`, which doesn't need this machine's box.
Core knows nothing of it but these functions, all of them optional:

    add_commands(sub)              its subcommands, on argparse's subparsers
    run(box, store, args)          runs one of them; the exit code
    run_alone(args)                the same for one in `alone`, before anything reads the box; None: go on to run()
    capabilities(box, core)        what more this box can do for its store (`core`: facts.core, None when it isn't on core)
    idle(box, store)               work for a box that has no order: {"started": ...}, or None
    waiting(box)                   why no order may start now (the layer's own run comes first), or None
    no_checks(box)                 why this box can check no listing now, or None: the store may hand it one
    start_check(box, claim)        starts the check of a listing the store handed out; the same answer as idle
    gave_way(box, store, job)      a job of its own was stopped for a person's order. Such a job has its command as
                                   `gives_way` in store-checkouts/spawned.json"""
import importlib.util
import re
import sys
from pathlib import Path

import abxcfg
import jsonc

PACKAGES = Path(__file__).resolve().parents[1] / "packages"
loaded = {}


def offered():
    """{layer: its `store`} of the packages in this checkout that bring tools."""
    out = {}
    for f in sorted(PACKAGES.glob("*/package.json")):
        try:
            tools = jsonc.jsonc_load(f.read_text()).get("store")
        except (OSError, ValueError, AttributeError):
            continue
        if isinstance(tools, dict) and re.fullmatch(r"[\w-]+\.py", str(tools.get("code"))):
            out[f.parent.name] = tools
    return out


def tools(settings, command=None):
    """The code of the layers this box has, in their order, and of the one `command` runs alone from. One that doesn't load never keeps an order from going in."""
    out, have, on = [], offered(), abxcfg.box_layers(settings)
    for name in [*on, *(n for n, t in have.items() if n not in on and command in (t.get("alone") or []))]:
        if name not in have:
            continue
        if name not in loaded:
            folder = PACKAGES / name
            sys.path.append(str(folder))  # for files beside it
            try:
                spec = importlib.util.spec_from_file_location(f"store_layer_{name}".replace("-", "_"), folder / have[name]["code"])
                loaded[name] = importlib.util.module_from_spec(spec)
                spec.loader.exec_module(loaded[name])
            except Exception as e:  # noqa: BLE001
                loaded[name] = None
                print(f"store-checkout: the layer {name} didn't load ({type(e).__name__}: {e})", file=sys.stderr)
        if loaded[name]:
            out.append(loaded[name])
    return out


def call(box, what, *args):
    """What each layer's function `what` answers, for those that have it."""
    for t in tools(box.settings):
        if hasattr(t, what):
            yield getattr(t, what)(*args)


def needed_for(settings, command):
    """The one sentence for a command of a layer this box doesn't have; None for any other."""
    have = abxcfg.box_layers(settings)
    for name, t in offered().items():
        if name not in have and command in (t.get("commands") or []) and command not in (t.get("alone") or []):
            return f"`{command}` is part of the layer {name}, which is off on this box; `bin/store-checkout turn-on {name}` turns it on."
    return None


def turn_on(settings, name):
    """Adds a layer that brings tools to `layers` in the person's settings, after those the box has."""
    if name not in offered():
        raise ValueError(f"there is no layer {name} with tools for the store; there is: {', '.join(offered()) or 'none'}")
    have, f = abxcfg.box_layers(settings), Path(settings) / "settings.jsonc"
    if name in have:
        return f"{name} is on already"
    text = jsonc.set_value(f.read_text() if f.exists() else "", ["layers"], [*have, name])
    if abxcfg.jsonc(text).get("layers") != [*have, name]:  # never write a file that doesn't parse
        raise ValueError(f"{f} has `layers` twice; fix it there first")
    jsonc.write_settings(f, text)
    return f"{name} is on"
