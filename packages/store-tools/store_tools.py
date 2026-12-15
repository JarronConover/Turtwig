"""What the layer store-tools adds to store-checkout (bin/store_layers.py calls these)."""
import argparse

import core_changes
from store_core import sc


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


def run(box, store, args):
    return {"contribute": core_changes.cmd_contribute, "core-job": core_changes.cmd_core_job}[args.cmd](box, store, args)


def capabilities(box, core):
    if not core:
        return set()
    return ({"runner:core-check"} if {"build_abox", "screenshots"} <= set(sc.capabilities(box.repo)) else set()) \
        | ({"runner:core-mr"} if core_changes.can_open_merge_requests(box) else set())


def idle(box, store):
    return core_changes.idle_work(box, store)


def gave_way(box, store, job):
    if job.get("kind") == "core_check":
        core_changes.yield_check(box, store, job)
