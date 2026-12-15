"""What the layer store-tools adds to store-checkout (bin/store_layers.py calls these)."""
import argparse
import json
import sys
import types
from pathlib import Path

import core_changes
import store_layers
from store_core import sc

for name in ("publishing", "listing_checks", "remote_runner"):  # written in bin/store-checkout, and still run as part of it
    f = Path(__file__).with_name(f"{name}.py")
    exec(compile(f.read_text(), str(f), "exec"), sc.names)


def add_commands(sub):
    p = sub.add_parser("contribute", help="send what a worktree or branch changes in a.box core to the store, for review; never pushes")
    p.add_argument("--worktree", help="the checkout to send (default: the current directory); only its commits go")
    p.add_argument("--branch", help="a branch of --repo to send instead of a worktree")
    p.add_argument("--title", help="default: its first commit's subject")
    p.add_argument("--summary", help="one sentence")
    p.add_argument("--description")
    p.add_argument("--whats-new", help="the one line people see when they get it")
    p.add_argument("--draft", action="store_true", help="keep it to yourself until you press Send in the store")
    p.add_argument("--replace", metavar="ID", help="a contribution of yours this one replaces (default: the open one this branch was sent as)")
    p.add_argument("--mr-url", help="the merge request you already opened for it")
    p.add_argument("--major-bump", action="store_true", help="it takes away a capability on purpose")
    p.add_argument("--needed-by", action="append", default=[], metavar="TYPE/SLUG", help="a listing that needs it")
    p.add_argument("--dry-run", action="store_true", help="show what would be sent")
    sub.add_parser("core-job").add_argument("file", help=argparse.SUPPRESS)
    p = sub.add_parser("publish", help="package what a worktree or branch changes vs core main, check it on core, send it to the store as a draft")
    p.add_argument("--worktree", help="the checkout to publish (default: the current directory)")
    p.add_argument("--branch", help="a branch of --repo to publish instead of a worktree")
    p.add_argument("--settings", nargs="?", const="", metavar="DIR",
                   help="publish what you tried in a.box's settings dir (default: --settings-dir) since --since")
    p.add_argument("--since", help="with --settings: the history snapshot (file or its ms stamp) to compare with "
                   "(default: the start of your latest design session)")
    p.add_argument("--fork-of", metavar="TYPE/SLUG[@REV] | REPO_URL[#BRANCH]",
                   help="credit it as a fork of this listing or repo (default: the store checkout it was branched from)")
    p.add_argument("--title")
    p.add_argument("--slug", help="the listing's slug (default: the one this branch was published as, else from the title)")
    g = p.add_mutually_exclusive_group()
    g.add_argument("--engine-update", action="store_true", help="list it as an engine update")
    g.add_argument("--feature", action="store_true", help="list it as a feature, even when it is only engine commits")
    p.add_argument("--dry-run", action="store_true", help="package and draft only: no check, nothing sent")
    p.add_argument("--rounds", type=int, default=3)
    p.add_argument("--agent-timeout", type=int, default=3600)
    p.add_argument("--budget", action="append", default=[], metavar="KEY=VALUE")
    p.add_argument("--with-branch", action="append", default=[], help="merge this branch into the check's core first")
    p = sub.add_parser("install-check", help="run a listing's checks on core; what it needs changed is offered as a variant")
    sc.order_options(p)
    p.add_argument("--check-id", help=argparse.SUPPRESS)
    p.add_argument("--revision", help=argparse.SUPPRESS)
    p.add_argument("--claim-file", help=argparse.SUPPRESS)
    p = sub.add_parser("runner", help="hello: say hello as this box's runner; install: make this machine a remote runner")
    p.add_argument("action", nargs="?", default="hello", choices=["hello", "install", "loop", "start", "restart", "stop", "status", "supervise"])
    p.add_argument("--store", help="install: the store origin (https://..., or http://localhost for a dev store)")
    p.add_argument("--token", metavar="-", help="install: `-` reads the runner token from Connect an agent on stdin (or set $ABOX_RUNNER_TOKEN)")
    p.add_argument("--type", choices=["coder", "other", "abox_local"], help="install: the runner type you picked in the store")
    p.add_argument("--source", help="install: a local agent-box checkout to clone core from (default ~/dev/agent-box)")
    p.add_argument("--agent", choices=["claude"], help="install: connect this agent of yours for the store's orders (else connect one with `bin/agent`)")
    p.add_argument("--no-start", action="store_true", help="install: write everything but start no loop")
    p.add_argument("--once", action="store_true", help="loop: poll once and exit")


def run(box, store, args):
    if args.cmd == "install-check":
        if not (args.target or args.manifest):
            sc.die("give a listing slug or --manifest LISTING.json")
        args.target = args.target or Path(args.manifest).stem
        return sc.cmd_install_check(box, store, args)
    if args.cmd == "runner" and args.action == "loop":
        store_layers.turn_on(box.settings, "store-tools")  # its own settings folder, not this machine's box
        return sc.cmd_runner_loop(box, store, args)
    if args.cmd == "runner":
        return say_hello(box, store)
    return {"contribute": core_changes.cmd_contribute, "core-job": core_changes.cmd_core_job, "publish": sc.cmd_publish}[args.cmd](box, store, args)


def run_alone(args):
    """`runner` sets up and starts a runner in ~/.abox-runner, whatever box this machine has."""
    if args.cmd != "runner":
        return None
    if args.action == "install":
        return sc.cmd_runner_install(args)
    if args.action in ("start", "restart", "stop", "status", "supervise"):
        return sc.cmd_runner_service(args)
    return None


def say_hello(box, store):
    runner = store.runner()
    if not runner:
        print(json.dumps({"capabilities": sc.capabilities(box.repo), "runner": None,
                          "reason": "no runnerToken in store.json; connect this box to the store again"}, indent=2))
        return 1
    print(json.dumps(sc.runner_hello(box, runner, force=True), indent=2))
    return 0


def capabilities(box, core):
    if not core:
        return {"runner:install-check"}
    return {"runner:install-check"} | ({"runner:core-check"} if {"build_abox", "screenshots"} <= set(sc.capabilities(box.repo)) else set()) \
        | ({"runner:core-mr"} if core_changes.can_open_merge_requests(box) else set())


def idle(box, store):
    return core_changes.idle_work(box, store)


def waiting(box):
    return "a publish on this box is waiting for its turn" if sc.publish_waiting(box) else None


def no_checks(box):
    off = sc.display_off()  # an install check would only wait for it, and hold the box meanwhile
    return f"the Mac's display is {off}; install checks wait" if off else None if sc.claude_bin(box) else "install checks wait for an agent: connect one"


def start_check(box, claim):
    return sc.start_install_check(box, claim)


def gave_way(box, store, job):
    """Its claim goes back to the store's queue at its old place, so it runs again once the box is free."""
    if job.get("kind") == "core_check":
        core_changes.yield_check(box, store, job)
    if job.get("kind") != "install_check":
        return
    d = box.runs / str(job.get("order") or "")
    if job.get("order") and d.is_dir():
        sc.stop_instance(types.SimpleNamespace(dir=d, box=box))
        st = sc.read_json_file(d / "status.json") or {}
        sc.write_json(d / "status.json", {**st, "status": "yielded", "message": "Gave way to your order; it runs again once the box is free",
                                          "at": sc.now()})
    if job.get("checkId"):
        try:
            store.action("release_install_check", checkId=job["checkId"])
        except Exception as e:  # noqa: BLE001
            print(f"store-checkout: release_install_check: {e}", file=sys.stderr)
