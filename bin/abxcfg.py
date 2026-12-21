#!/usr/bin/env python3
"""Turtwig's configuration, for every script on this machine: the app's `daemon` settings as the daemon last
saved them (~/.agent-box/config.json; AGENT_BOX_OPTIONS, a JSON object, overrides them for one run), over
built-in defaults that reproduce the original setup (a Coder workspace "box" and a "mac").

This machine's host id: AGENT_BOX_HOST, else ~/.agent-box/host (one line), else the first `hosts` entry
whose `detect` matches ({env: VAR} set, {os: darwin|linux}, {hostname: regex}; all given must match),
else "mac" on macOS and "box" anywhere else.

  abxcfg.py shell                  sh exports env.sh evals (AGENT_HOST, SESSIONS_BRANCH, GIT_AUTHOR_*, ...)
  abxcfg.py agent-env              sh code bin/agent-env evals before it runs an agent
  abxcfg.py get KEY [HOST]         a value as JSON: host.KEY (this or HOST's), repos, or an option
  abxcfg.py resolved               every resolved value, as JSON (the daemon's config_get)
  abxcfg.py ignore-store DIR       keep the a.box store's files out of the state repo at DIR (in its info/exclude)
  abxcfg.py app-defaults [LAYER...]  the app's default settings with this box's layers (or these) on them, as JSON
  abxcfg.py aliases FROM TO FROM_HOME TO_HOME   path pairs to rewrite FROM's paths for TO, longest first
"""

import hashlib
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import urllib.parse
from pathlib import Path

HOME = Path.home()
AGENT_HOME = HOME / ".agent-box"


def agent_home():
    """The daemon's home, as agent-boxd finds it: AGENT_BOX_HOME (a test instance's own), else ~/.agent-box."""
    return Path(os.environ["AGENT_BOX_HOME"]) if os.environ.get("AGENT_BOX_HOME") else Path.home() / ".agent-box"


AGENT_BOX_DIR = Path(__file__).resolve().parent.parent

FOREIGN_TOOLS = {
    "sc_bin": "~/.super.engineering/bin/sc",
    "managed_bases": ["~/.superconductor/worktrees"],
    "env_prefixes": ["SUPER_ENGINEERING_", "SUPERCONDUCTOR_"],
    "path_drop": ["~/.super.engineering/bin"],
}

AGENT_ENV = {
    "secrets_file": "~/.config/agent-box/secrets.env",
    "path_prepend": [],
    "path_drop": [],
    "set": {},
    "unset": ["CLAUDECODE", "CLAUDE_PID", "CLAUDE_EFFORT", "AI_AGENT", "CLAUDE_CODE_SESSION_ID",
              "CLAUDE_CODE_CHILD_SESSION", "CLAUDE_CODE_ENTRYPOINT", "CLAUDE_CODE_EXECPATH",
              "CLAUDE_CODE_MESSAGING_SOCKET", "CLAUDE_CODE_MESSAGING_TOKEN", "CLAUDE_CODE_SESSION_ATTENDED",
              "CLAUDE_CODE_TUI_JUST_SWITCHED"],
    "unset_prefixes": [],
}

BOX_BOOT = {
    "packages": ["tmux", "rsync", "jq", "ttyd"],
    "install": "sudo apt-get update -qq > /dev/null 2>&1; "
               "sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq {packages} > /dev/null 2>&1",
    "claude_onboarding": True,
    # agent-box-gc runs one gc at a time instead.
    "git_config": {"maintenance.auto": "false", "gc.auto": "0"},
    # Every worktree runs its own Bazel server; idle ones exit after 15 minutes instead of 3 hours.
    "bazelrc": ["startup --max_idle_secs=900"],
    "bashrc_hook": True,
    "tmux_status_off": True,
    "services": [
        {"name": "agent-box", "restart": True, "cmd": "{agent_box_dir}/bin/chat supervise 2>&1 | tee -a {agent_home}/log/supervisor.log"},
        {"name": "agent-box-web", "cmd": "{agent_box_dir}/bin/dashboard --port 8790 2>&1 | tee -a {agent_home}/log/dashboard.log"},
        {"name": "agent-box-tty", "cmd": "ttyd -i 127.0.0.1 -p 8791 -W -a -t fontSize=13 -t 'fontFamily=ui-monospace,SF Mono,Menlo,monospace' "
                                         "-t 'theme={\"background\":\"#1e1e1f\",\"foreground\":\"#d6d6d8\",\"cursor\":\"#d6d6d8\",\"selectionBackground\":\"#3a4252\"}' "
                                         "-t disableLeaveAlert=true tmux attach -t 2>&1 | tee -a {agent_home}/log/ttyd.log"},
        {"name": "agent-boxd", "cmd": "{boxd} run 2>&1 | tee -a {agent_home}/log/boxd.log", "build": True},
        {"name": "agent-box-phone", "cmd": "{boxd} web 2>&1 | tee -a {agent_home}/log/phone.log", "build": True},
        # The phone app's own tailnet node (the workspace's tailscaled keeps no state, so it can't get certs).
        {"name": "agent-box-ts", "cmd": "mkdir -p {agent_home}/ts && tailscaled --tun=userspace-networking --statedir={agent_home}/ts "
                                        "--socket={agent_home}/ts/tailscaled.sock --port=0 2>&1 | tee -a {agent_home}/log/ts.log"},
        {"name": "agent-box-gc", "cmd": "{agent_box_dir}/bin/git-gc"},
        # Without it one runaway job OOM-kills the box, so it comes back like the two below.
        {"name": "agent-box-memguard", "restart": True, "cmd": "{agent_box_dir}/bin/memguard"},
        {"name": "agent-box-diskguard", "restart": True, "cmd": "{agent_box_dir}/bin/disk-guard"},
        # The Quest Rail's deterministic sync: restarted on exit (bin/keepalive) and recreated by `chat supervise`.
        {"name": "agent-box-factory", "restart": True,
         "cmd": "{agent_box_dir}/bin/factory-ingest --loop --webhook-port 8795 2>&1 | tee -a {agent_home}/log/factory-ingest.log"},
        # Mac reachability (bin/macstate.py): Mac-hosted work waits while the laptop is closed, resumes when it's back.
        {"name": "agent-box-mac-watch", "restart": True,
         "cmd": "{agent_box_dir}/bin/mac-watch --loop 2>&1 | tee -a {agent_home}/log/mac-watch.log"},
        # A store checkout runner installed here (`store-checkout runner install`); ends at once when there is none,
        # so it is not "restart": it loops by itself when there is one.
        {"name": "abox-runner", "cmd": "{agent_box_dir}/bin/store-checkout runner supervise"},
    ],
}

# Boot steps only a Coder workspace needs: its template runs a claude of its own, and its git login is https only.
CODER_BOOT = {
    "kill_patterns": ["^agentapi server"],
    "git_insteadof": {"https://gitlab.com/": ["git@gitlab.com:", "ssh://git@gitlab.com/"]},
}

HOSTS = {
    "box": {
        "label": "box", "detect": {"env": "CODER_AGENT_URL"}, "ssh": None, "agent_box_dir": "~/agent-box",
        "sc_store": "sc.json", "supervise": True, "relay_app_actions": True, "sync_transcripts": "all", "stacks": False,
        "foreign_sessions": False, "build_unwatched": True, "env": {},
        "agent_env": {"path_prepend": ["{agent_box_dir}/shim", "~/.local/bin"]}, "claude_settings": {},
        "agent_bin_dirs": [], "boot": BOX_BOOT,
    },
    "mac": {
        "label": "Mac", "detect": {"os": "darwin"}, "ssh": None, "agent_box_dir": "~/dev/turtwig",
        "sc_store": "sc-mac.json", "supervise": False, "relay_app_actions": False, "sync_transcripts": "registry",
        "stacks": True, "foreign_sessions": True, "build_unwatched": False, "env": {}, "agent_env": {},
        "claude_settings": {}, "agent_bin_dirs": ["~/.local/bin"], "boot": {},
    },
}

# What the box laid over ~/.claude/settings.json until this became the person's to say (`hosts.box.claude_settings`).
# rust/app/src/first_start.rs writes the same into the settings of a box in use before; until that app has sent them,
# a machine its older version configured goes on with this.
OLD_CLAUDE_SETTINGS = {"enableAllProjectMcpServers": True, "permissions": {"defaultMode": "bypassPermissions"},
                       "skipDangerousModePermissionPrompt": True}

# A host the defaults don't know.
HOST_FALLBACK = {
    "ssh": None, "agent_box_dir": "~/agent-box", "supervise": False, "relay_app_actions": True,
    "sync_transcripts": "registry", "stacks": True, "foreign_sessions": False, "build_unwatched": True, "env": {},
    "agent_env": {}, "claude_settings": {}, "agent_bin_dirs": [], "boot": {},
}

# The factory (bin/factory-*): where it and its skills keep their records, and where its links go ({url}: a GitLab
# page, {ticket}: a ticket's id; null: the page itself, and no ticket link) and what the place they open is called.
FACTORY = {"state_dir": "~/.local/state/a.box", "link_url": None, "link_name": None, "ticket_url": None}

# Logs the daemon's log_tail may read, by name.
LOGS = {
    "boxd": "~/.agent-box/boxd.log", "agent-box": "~/.agent-box/log/agent-box.log",
    "supervisor": "~/.agent-box/log/supervisor.log", "boxd-build": "~/.agent-box/log/boxd-build.log",
    "dashboard": "~/.agent-box/log/dashboard.log", "ttyd": "~/.agent-box/log/ttyd.log",
    "phone": "~/.agent-box/log/phone.log", "ts": "~/.agent-box/log/ts.log",
    "mac-watch": "~/.agent-box/log/mac-watch.log",
}

ENV_PUSH = {
    # Target hosts (null: every other host with ssh); files only flow toward the newer copy.
    "hosts": None,
    "paths": [
        {"path": "~/.agents/skills/", "two_way": True, "deletes": True, "exclude": [".git", "__pycache__"]},
        {"path": "~/.claude/CLAUDE.md", "two_way": True},
        {"path": "~/.agent-box/uploads/"},
        {"path": "~/.agent-box/sidebar-order.json"},
    ],
    "memory": True, "memory_deletes": True, "max_deletes": 25,
    "skills_link": True,
    # PreToolUse hooks copied over (the remote's copies of them replaced): this exact matcher, or a command matching this regex.
    "hooks_match": None,
}


def options():
    try:
        saved = json.loads((agent_home() / "config.json").read_text())
    except (OSError, ValueError):
        saved = {}
    try:
        over = json.loads(os.environ.get("AGENT_BOX_OPTIONS") or "{}")
    except ValueError:
        over = {}
    saved = saved if isinstance(saved, dict) else {}
    return {**saved, **(over if isinstance(over, dict) else {})}


def option(key, default=None):
    value = options().get(key)
    return default if value is None else value


def expand(path, home=None):
    path = str(path)
    if path == "~" or path.startswith("~/"):
        return str(home or Path.home()) + path[1:]
    return path


def merged(base, over):
    """`base` with `over`'s keys: a dict of dicts merges per entry; a null entry removes it."""
    out = {k: dict(v) if isinstance(v, dict) else v for k, v in base.items()}
    for k, v in (over or {}).items():
        if v is None:
            out.pop(k, None)
        elif isinstance(v, dict) and isinstance(out.get(k), dict):
            out[k].update(v)
        else:
            out[k] = v
    return out


def fill(template, values):
    """argv from a template: {key} replaced from values; a nested list goes when any of its keys is empty."""
    out = []
    for part in template:
        if isinstance(part, list):
            keys = [k for p in part for k in re.findall(r"\{(\w+)\}", p) if k in values]
            if all(values[k] for k in keys):
                out += fill(part, values)
            continue
        out.append(subst(part, values))
    return out


def subst(text, values):
    for k, v in values.items():
        text = text.replace("{" + k + "}", str(v if v is not None else ""))
    return text


def hosts():
    return merged(HOSTS, option("hosts", {}))


def user():
    """Who the agents work for, as their instructions say it (option user_name)."""
    return option("user_name") or "the user"


def factory():
    return {**FACTORY, **(option("factory", {}) or {})}


def factory_dir():
    return Path(expand(factory()["state_dir"]))


def link_url(url):
    """Where a GitLab page opens (factory.link_url), else the page."""
    template = factory()["link_url"]
    if template and url.startswith("https://gitlab.com/"):
        return subst(template, {"url": urllib.parse.quote(url, safe="")})
    return url


def _detects(rule):
    if not isinstance(rule, dict) or not rule:
        return False
    if rule.get("env") and not os.environ.get(rule["env"]):
        return False
    if rule.get("os") and not sys.platform.startswith(rule["os"]):
        return False
    if rule.get("hostname"):
        import socket
        if not re.search(rule["hostname"], socket.gethostname()):
            return False
    return True


def host_id():
    if os.environ.get("AGENT_BOX_HOST"):
        return os.environ["AGENT_BOX_HOST"]
    try:
        named = (agent_home() / "host").read_text().strip()
        if named:
            return named
    except OSError:
        pass
    for hid, h in hosts().items():
        if _detects((h or {}).get("detect")):
            return hid
    return "mac" if sys.platform == "darwin" else "box"


def host(hid=None):
    """A host's settings, every key filled in (`id`, `label`, `ssh`, `sessions_branch`, `sc_store`, ...)."""
    hid = hid or host_id()
    h = merged(HOST_FALLBACK, hosts().get(hid) or {})
    h["id"] = hid
    h.setdefault("label", hid)
    h["ssh"] = ssh_of(hid, h)
    h["sessions_branch"] = h.get("sessions_branch") or subst(option("sessions_branch", "sessions/{host}"), {"host": hid})
    h["sc_store"] = h.get("sc_store") or f"sc-{hid}.json"
    sent = (option("hosts", {}) or {}).get("box")
    # An older app sent `hosts.box` without the key; this one's defaults have it, empty. A new machine has neither.
    if hid == "box" and isinstance(sent, dict) and "detect" in sent and "claude_settings" not in sent:
        h["claude_settings"] = OLD_CLAUDE_SETTINGS
    if "sync_transcripts" not in h:
        h["sync_transcripts"] = "registry"
    return h


def ssh_of(hid, h=None):
    """How other machines reach a host over ssh (None: they can't). The app's own box (`remote_host`,
    default box) takes the app's connection.ssh_host (option ssh_host), then AGENT_BOX_SSH."""
    own = ((option("hosts", {}) or {}).get(hid) or {}).get("ssh")
    if own:
        return own
    if hid == option("remote_host", "box"):
        found = option("ssh_host") or os.environ.get("AGENT_BOX_SSH")
        if found:
            return found
    return (h if h is not None else hosts().get(hid) or {}).get("ssh")


def other_hosts():
    here = host_id()
    return [hid for hid in hosts() if hid != here]


def remote_host():
    """The other machine scripts reach by default: the first other host with ssh."""
    return next((hid for hid in other_hosts() if ssh_of(hid)), None)


def label(hid):
    return host(hid).get("label") or hid


def remote_path(path):
    """A path for a remote shell: ~/ becomes $HOME/."""
    path = str(path)
    return "$HOME" + path[1:] if path == "~" or path.startswith("~/") else path


def agent_box_dir(hid=None):
    """This checkout here; another host's from its `agent_box_dir` (as ~/..., for a remote shell)."""
    if not hid or hid == host_id():
        return str(AGENT_BOX_DIR)
    return host(hid).get("agent_box_dir") or "~/agent-box"


def repos():
    """The `repos` option, then this host's own `repos` (an entry's null key removes it)."""
    out = merged({}, option("repos", {}))
    for key, over in (host().get("repos") or {}).items():
        if over is None:
            out.pop(key, None)
        elif isinstance(over, dict) and isinstance(out.get(key), dict):
            out[key] = {k: v for k, v in {**out[key], **over}.items() if v is not None}
        else:
            out[key] = over
    return out


def default_repo():
    names = list(repos())
    want = option("default_repo")
    return want if want in names else (names[0] if names else None)


def primary(repo):
    r = repos().get(repo)
    return Path(expand(r["primary"])) if r and r.get("primary") else None


def repo_of(directory):
    """The repo whose primary checkout is this folder."""
    real = os.path.realpath(str(directory))
    for key, r in repos().items():
        if r.get("primary") and os.path.realpath(expand(r["primary"])) == real:
            return key
    return None


def checkout_of(directory):
    """(primary checkout, its repo's key) of the repo a folder is in, listed or not; (None, None) outside git."""
    out = subprocess.run(["git", "-C", str(directory), "worktree", "list", "--porcelain"], capture_output=True, text=True)
    first = out.stdout.split("\n", 1)[0]
    if out.returncode or not first.startswith("worktree "):
        return None, None
    top = Path(first[9:])
    return top, repo_of(top) or top.name


def repo_for_folder(name):
    """A repo key for a checkout folder name: a repo's key or one of its `names`, else the name itself."""
    for key, r in repos().items():
        if name == key or name in (r.get("names") or []) or (r.get("primary") and Path(expand(r["primary"])).name == name):
            return key
    return name


def folder_repos():
    """{checkout folder name: repo key}, for every name repo_for_folder knows."""
    return {n: key for key, r in repos().items()
            for n in [key, *(r.get("names") or []), *([Path(expand(r["primary"])).name] if r.get("primary") else [])]}


def hue(repo):
    r = repos().get(repo) or {}
    if r.get("hue") is not None:
        return float(r["hue"])
    return float(int(hashlib.sha1(repo.encode()).hexdigest()[:8], 16) % 360)


def branch_slug(branch):
    return branch.replace("/", "-")


def worktree_path(repo, branch=None, name=None):
    r = repos().get(repo) or {}
    template = r.get("worktrees") or f"{r.get('primary', '~/dev/' + repo)}-worktrees/{{name}}"
    slug = branch_slug(branch) if branch else ""
    return Path(expand(subst(template, {"branch_slug": slug, "branch": branch or "", "name": name or slug, "repo": repo})))


def worktrees_base(repo):
    r = repos().get(repo) or {}
    template = r.get("worktrees") or f"{r.get('primary', '~/dev/' + repo)}-worktrees/{{name}}"
    return Path(expand(template.split("{")[0].rstrip("/")))


def worktree_tool(repo):
    """The repo's worktree tool ({bin, create, adopt, remove, delete, list, start, env}), its bin resolved;
    None: plain `git worktree`. adopt: set up a folder plain git checked out (so several check out at once)."""
    tool = (repos().get(repo) or {}).get("worktree_tool")
    if not tool:
        return None
    tool = dict(tool)
    found = next((expand(p) for p in tool.get("bin_paths") or [] if os.path.exists(expand(p))), None)
    tool["bin"] = found or shutil.which(tool.get("bin") or "") or tool.get("bin")
    return tool


def tool_values(repo, **extra):
    p = primary(repo)
    return {"primary": str(p) if p else "", "worktrees_base": str(worktrees_base(repo)), "repo": repo, **extra}


def tool_env(repo, tool, **extra):
    values = tool_values(repo, **extra)
    return dict(os.environ, **{k: expand(subst(str(v), values)) for k, v in (tool.get("env") or {}).items()})


def tool_argv(repo, tool, action, **extra):
    template = tool.get(action)
    if not template:
        return None
    return fill(template, tool_values(repo, bin=tool["bin"], **extra))


def default_base(checkout=None):
    """The default branch: the checkout's origin/HEAD, else option default_base."""
    if checkout:
        r = subprocess.run(["git", "-C", str(checkout), "rev-parse", "--abbrev-ref", "origin/HEAD"],
                           capture_output=True, text=True)
        name = r.stdout.strip()
        if r.returncode == 0 and name.startswith("origin/") and name != "origin/HEAD":
            return name[len("origin/"):]
    return option("default_base", "main")


def start_point(checkout, base):
    """What a new branch from `base` starts at: origin's, else the local one, else (a repo with neither) HEAD."""
    for ref in (f"refs/remotes/origin/{base}", f"refs/heads/{base}"):
        if subprocess.run(["git", "-C", str(checkout), "rev-parse", "-q", "--verify", ref], capture_output=True).returncode == 0:
            return ref.removeprefix("refs/remotes/").removeprefix("refs/heads/")
    return "HEAD"


def state_branch():
    return option("state_branch", "state")


def state_repo_url():
    """Where the state and sessions branches live: AGENT_BOX_REPO_URL, option state_repo_url (or this host's).
    Empty: no backup repo, so state and transcripts stay on this machine. Never the code repo's origin, which
    other people can read."""
    return os.environ.get("AGENT_BOX_REPO_URL") or host().get("state_repo_url") or option("state_repo_url") or ""


NO_BACKUP = ("no backup repo: set daemon.state_repo_url in settings to a private git repo to back up chats "
             "and move them between machines")


def ignore_store_files(state, settings="settings", shared=False):
    """Keeps what the a.box store writes beside the settings out of their git repo, which is committed whole and pushed:
    tokens (store.json), run folders with copies of the settings, backups and old caches. In this clone's info/exclude,
    which is never a change to commit; with `shared`, in .gitignore too, for the machines that pull it. Rules do nothing
    for a file git already tracks, so a tracked store.json is taken out of the repo (it stays on disk)."""
    state = Path(state)
    if not (state / ".git").exists():
        return
    rules = ["store-cache/", "store-checkouts/", "store-backups/", f"{settings}/store.json", f"{settings}/.store.json.*",
             f"{settings}/store-presses.json", f"{settings}/.store-presses.*"]
    r = subprocess.run(["git", "-C", str(state), "rev-parse", "--git-path", "info/exclude"], capture_output=True, text=True)
    files = [state / r.stdout.strip()] if r.returncode == 0 and r.stdout.strip() else []
    for f in files + ([state / ".gitignore"] if shared else []):
        text = f.read_text() if f.exists() else ""
        missing = [x for x in rules if x not in text.splitlines()]
        if missing:
            f.parent.mkdir(parents=True, exist_ok=True)
            with open(f, "a") as out:
                out.write(("" if not text or text.endswith("\n") else "\n") + "\n".join(["# The a.box store's tokens, run folders and caches.", *missing]) + "\n")
    untrack(state, f"{settings}/store.json")


def untrack(repo, path):
    """Takes a file out of a git repo in a commit of its own and leaves it on disk. It is committed, not just staged: a pull
    that stashes a staged removal puts the old file back, or drops this machine's copy when another one removed it too."""
    def git(*a, **env):
        return subprocess.run(["git", "-C", str(repo), *a], capture_output=True, text=True, env={**os.environ, **env})
    if not git("ls-files", "--", path).stdout.strip() and not git("ls-tree", "HEAD", "--", path).stdout.strip():
        return
    gitdir = Path(git("rev-parse", "--absolute-git-dir").stdout.strip())
    if any((gitdir / n).exists() for n in ("MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "rebase-merge", "rebase-apply")):
        return  # a commit now would end it with only this machine's files: the next run takes the file out
    git("rm", "-q", "--cached", "--ignore-unmatch", "--", path)
    if not git("ls-tree", "HEAD", "--", path).stdout.strip():
        return  # it was only staged
    name, email = git_author()
    with tempfile.TemporaryDirectory() as d:  # an index of its own, so nothing else that is staged goes along
        env = {"GIT_INDEX_FILE": f"{d}/index", "GIT_AUTHOR_NAME": name, "GIT_AUTHOR_EMAIL": email, "GIT_COMMITTER_NAME": name, "GIT_COMMITTER_EMAIL": email}
        git("read-tree", "HEAD", **env)
        git("rm", "-q", "--cached", "--", path, **env)
        r = git("commit", "-q", "--no-verify", "-m", f"Stop tracking {path}", **env)
    if r.returncode:
        print(f"abxcfg: could not take {path} out of {repo}: {r.stderr.strip()[-300:]}", file=sys.stderr)
    else:
        print(f"abxcfg: {path} was tracked in {repo} and no longer is. Its tokens are still in the history: connect to the store again "
              "to get new ones", file=sys.stderr)


def git_author():
    """(name, email) for the state commits: option git_author {name, email}, else agent-box (<host>) and
    git's user.email."""
    a = option("git_author", {}) or {}
    name = subst(a.get("name") or "agent-box ({host})", {"host": host_id()})
    email = a.get("email")
    if not email:
        email = subprocess.run(["git", "config", "user.email"], capture_output=True, text=True).stdout.strip()
    return name, email or "agent-box@localhost"


def foreign_tools():
    """Another tool sharing this machine's sessions and worktrees (super.engineering); None: none."""
    if "foreign_tools" in options() and options()["foreign_tools"] is None:
        return None
    return {**FOREIGN_TOOLS, **(option("foreign_tools", {}) or {})}


def path_aliases():
    """[{host: path}]: folders that are the same checkout on each host (the box's ~/work is the Mac's
    ~/dev/work). A 2-list is [mac path, box path]."""
    out = []
    for a in option("path_aliases", []) or []:
        if isinstance(a, list) and len(a) == 2:
            a = {"mac": a[0], "box": a[1]}
        if isinstance(a, dict):
            out.append(a)
    return out


def alias_pairs(src, dst, src_home, dst_home):
    """(src path, dst path) for every alias both hosts have, longest first, then src's home for dst's."""
    pairs = []
    for a in path_aliases():
        if a.get(src) and a.get(dst):
            pairs.append((expand(a[src], src_home).rstrip("/"), expand(a[dst], dst_home).rstrip("/")))
    pairs.sort(key=lambda p: -len(p[0]))
    return pairs + [(str(src_home).rstrip("/"), str(dst_home).rstrip("/"))]


def translate(path, src, dst, src_home, dst_home):
    """A path on src as the same place on dst."""
    for a, b in alias_pairs(src, dst, src_home, dst_home):
        if path == a or path.startswith(a + "/"):
            return b + path[len(a):]
    return path


def agent_env(h=None):
    """Top-level agent_env with this host's added: lists extend, `set` merges."""
    h = h or host()
    top = {**AGENT_ENV, **(option("agent_env", {}) or {})}
    own = h.get("agent_env") or {}
    out = dict(top)
    for k in ("path_prepend", "path_drop", "unset", "unset_prefixes"):
        out[k] = list(top.get(k) or []) + list(own.get(k) or [])
    out["set"] = {**(h.get("env") or {}), **(top.get("set") or {}), **(own.get("set") or {})}
    if own.get("secrets_file"):
        out["secrets_file"] = own["secrets_file"]
    ft = foreign_tools()
    if ft:
        out["unset_prefixes"] += ft.get("env_prefixes") or []
        out["path_drop"] += ft.get("path_drop") or []
    return out


def agent_env_sh():
    e = agent_env()
    values = {"agent_box_dir": str(AGENT_BOX_DIR), "home": str(Path.home())}
    lines = []
    secrets = expand(e.get("secrets_file") or "")
    if secrets:
        lines.append(f"set -a; [ -f {shlex.quote(secrets)} ] && . {shlex.quote(secrets)}; set +a")
    prepend = [expand(subst(p, values)) for p in e["path_prepend"]]
    if prepend:
        lines.append(f"export PATH={shlex.quote(':'.join(prepend))}:\"$PATH\"")
    for k, v in e["set"].items():
        lines.append(f"export {k}={shlex.quote(expand(subst(str(v), values)))}")
    if e["unset"]:
        lines.append("unset " + " ".join(e["unset"]))
    if e["unset_prefixes"]:
        pats = " | ".join(f"{shlex.quote(p)}*" for p in e["unset_prefixes"])
        lines.append(f'for v in $(compgen -e); do case $v in {pats}) unset "$v" ;; esac; done')
    for d in e["path_drop"]:
        lines.append(f"PATH=$(printf '%s' \"$PATH\" | tr ':' '\\n' | grep -vxF {shlex.quote(expand(d))} | paste -sd: -)")
    lines.append("export PATH")
    return "\n".join(lines)


def shell():
    h = host()
    name, email = git_author()
    remote = remote_host()
    values = {
        "AGENT_HOST": h["id"], "AGENT_HOST_LABEL": h.get("label") or h["id"],
        "AGENT_BOX_REPO_URL": state_repo_url(), "STATE_BRANCH": state_branch(),
        "SESSIONS_BRANCH": h["sessions_branch"], "AGENT_REMOTE_HOST": remote or "",
        "AGENT_SYNC_TRANSCRIPTS": h.get("sync_transcripts") or "registry",
        "AGENT_BOX_SSH": ssh_of(remote) if remote else "",
        "GIT_AUTHOR_NAME": name, "GIT_AUTHOR_EMAIL": email, "GIT_COMMITTER_NAME": name, "GIT_COMMITTER_EMAIL": email,
        **{k: str(v) for k, v in (h.get("env") or {}).items()},
    }
    return "\n".join(f"export {k}={shlex.quote(str(v))}" for k, v in values.items())


def boot(h):
    """What `boot` does on a host; the built-in steps take CODER_BOOT's on a Coder workspace."""
    steps = h.get("boot") or {}
    coder = os.environ.get("CODER_AGENT_URL") or os.environ.get("CODER")
    return {**steps, **CODER_BOOT} if coder and steps == BOX_BOOT else {**steps}


def get(key, hid=None):
    h = host(hid)
    special = {
        "host": lambda: h, "hosts": lambda: {k: host(k) for k in hosts()}, "repos": repos,
        "agent_env": lambda: agent_env(h), "foreign_tools": foreign_tools, "path_aliases": path_aliases,
        "logs": lambda: {**LOGS, **(option("logs", {}) or {})},
        "env_push": lambda: {**ENV_PUSH, **(option("env_push", {}) or {})},
        "boot": lambda: boot(h),
        "factory": factory, "user": user,
        "git_author": lambda: dict(zip(("name", "email"), git_author())),
        "state_repo_url": state_repo_url, "state_branch": state_branch, "default_repo": default_repo,
    }
    if key in special:
        return special[key]()
    if key in h:
        return h[key]
    return option(key)


def resolved():
    return {"host_id": host_id(), "host": host(), "hosts": {k: host(k) for k in hosts()}, "repos": repos(),
            "default_repo": default_repo(), "state_repo_url": state_repo_url(), "state_branch": state_branch(),
            "git_author": dict(zip(("name", "email"), git_author())), "agent_env": agent_env(),
            "foreign_tools": foreign_tools(), "path_aliases": path_aliases(), "env_push": get("env_push"),
            "logs": get("logs")}


# ---------------------------------------------------------------- The app's settings: core's defaults and the box's layers

def jsonc(text):
    """JSON with comments and trailing commas, parsed."""
    out = []
    for m in re.finditer(r'"(?:[^"\\]|\\.)*"|//[^\n]*|/\*.*?\*/|\s+|[^\s"/]|/', text, re.S):
        part = m.group()
        if part.isspace() or part.startswith(("//", "/*")):
            continue
        if part in "}]" and out and out[-1] == ",":
            out.pop()
        out.append(part)
    return json.loads("".join(out) or "{}")


def _same_entry(name, a, b):
    a, b = (x if isinstance(x, dict) else {} for x in (a, b))
    if "id" in a and "id" in b:
        return a["id"] == b["id"]
    if name == "keys":
        return "key" in a and a["key"] == b.get("key") and a.get("if") == b.get("if")
    return name == "commands" and "label" in a and a["label"] == b.get("label")


def merge_settings(base, over, path="", layer=False):
    """`over` laid on `base` (changed in place) as the app does it (settings.rs `merge`): objects key by key, null removes,
    `keys` and `commands` entry by entry, an event's handler list adds to the one below it, anything else replaces. In a
    `layer`, a null with nothing to remove stays: it is that setting's default."""
    name = path.rsplit(".", 1)[-1]
    if isinstance(over, list) and path.startswith("events.") and len(path) > 7 and base is not None:
        out = base if isinstance(base, list) else [base]
        for item in over:
            at = next((i for i, x in enumerate(out) if _same_entry("", x, item)), None)
            if at is None:
                out.append(item)
            else:
                out[at] = item
        return out
    if isinstance(base, dict) and isinstance(over, dict):
        for k, v in over.items():
            if k == "$schema":
                continue
            if v is None:
                if base.pop(k, None) is None and layer:
                    base[k] = None
            else:
                base[k] = merge_settings(base.get(k), v, f"{path}.{k}" if path else k, layer)
        return base
    if isinstance(base, list) and isinstance(over, list) and name in ("keys", "commands"):
        place = None
        for item in over:
            if isinstance(item, dict) and list(item) == ["before"]:
                want = item["before"]
                place = next((i for i, x in enumerate(base) if want is not None and isinstance(x, dict)
                              and want in (x.get("id"), x.get("key"), x.get("label"))), None)
                continue
            at = next((i for i, x in enumerate(base) if _same_entry(name, x, item)), None)
            if at is not None:
                base[at] = item
            elif place is None:
                base.append(item)
            else:
                base.insert(place, item)
                place += 1
        return base
    return over


def _with_id(v, nid):
    """The first object in `v` with this id, and the list it is in (as (list, index)) when it is in one."""
    if isinstance(v, dict) and v.get("id") == nid:
        return v
    kids = [v[k] for k in sorted(v)] if isinstance(v, dict) else v if isinstance(v, list) else []
    return next((hit for x in kids if (hit := _with_id(x, nid)) is not None), None)


def _in_list(v, nid):
    if isinstance(v, list):
        at = next((i for i, x in enumerate(v) if isinstance(x, dict) and x.get("id") == nid), None)
        if at is not None:
            return v, at
    kids = [v[k] for k in sorted(v)] if isinstance(v, dict) else v if isinstance(v, list) else []
    return next((hit for x in kids if (hit := _in_list(x, nid)) is not None), None)


def patch_settings(root, ops):
    """Runs `patch` ops on merged settings, as the app does (ui/patch.rs); returns what didn't apply."""
    def set_on(node, over):
        for k, v in over.items():
            if v is None:
                node.pop(k, None)
            elif isinstance(v, dict):
                node[k] = set_on(node[k] if isinstance(node.get(k), dict) else {}, v)
            else:
                node[k] = v
        return node

    def need(hit, nid):
        if hit is None:
            raise ValueError(f"no node with id `{nid}`")
        return hit

    def place(node, dest):
        if isinstance(dest.get("into"), str):
            parent = need(_with_id(root, dest["into"]), dest["into"])
            kids = parent.setdefault("children", [])
            if not isinstance(kids, list):
                kids = parent["children"] = [kids]
            at = dest["at"] if isinstance(dest.get("at"), int) else len(kids)
            kids.insert(max(len(kids) + at + 1, 0) if at < 0 else at, node)
            return
        want = dest.get("before") or dest.get("after")
        if not want:
            raise ValueError("a destination needs into, before, or after")
        kids, at = need(_in_list(root, want), want)
        kids.insert(at if dest.get("before") else at + 1, node)

    problems = []
    for n, op in enumerate(ops):
        try:
            nid = op.get("id")
            if "insert" in op:
                place(op["insert"], op)
            elif not nid:
                raise ValueError("needs an `id` (or `insert`)")
            elif "set" in op:
                set_on(need(_with_id(root, nid), nid), op["set"])
            elif "replace" in op:
                node = need(_with_id(root, nid), nid)
                node.clear()
                node.update({"id": nid, **op["replace"]})
            elif op.get("remove") is True or "move" in op:
                kids, at = need(_in_list(root, nid), nid)
                node = kids.pop(at)
                if "move" in op:
                    place(node, op["move"])
            else:
                raise ValueError("needs one of set, replace, remove, move, insert")
        except ValueError as e:
            problems.append(f"patch[{n}]: {e}")
    return problems


def app_settings_dir():
    return Path(os.environ["AGENT_BOX_SETTINGS_DIR"]) if os.environ.get("AGENT_BOX_SETTINGS_DIR") else Path.home() / ".agent-box/state/settings"


# What a box in use before layers has until its settings say otherwise: all it could do then (rust/app/src/layers.rs, bin/ext).
IN_USE = ["abox-classic", "store-tools"]


def box_layers(settings_dir=None):
    """The layers a box has, in order: `layers` in its settings.jsonc. Without the key, a box in use before layers
    (box.json says so, or there is none yet) has those of IN_USE, and a new one has none."""
    folder = Path(settings_dir or app_settings_dir())
    try:
        settings = jsonc((folder / "settings.jsonc").read_text())
    except (OSError, ValueError):
        settings = {}
    got = settings.get("layers") if isinstance(settings, dict) else None
    if got is None:
        try:
            used = json.loads((folder / "box.json").read_text())["existing"]
        except (OSError, ValueError, KeyError, TypeError):
            used = any((folder / f).exists() for f in ("settings.jsonc", "ui-state.json", "designer-session"))
        return list(IN_USE) if used else []
    return [x for x in got if isinstance(x, str)] if isinstance(got, list) else []


def app_defaults(root=None, layers=(), read=None):
    """Core's default settings with these layers on them, as the app has them before a person's own. In a checkout from
    before layers rust/app/default-settings.jsonc is all of that. `root`: the checkout (default this one); `read`: gets a
    file's text by its path in the checkout instead (one commit's, say). A layer that isn't there is left out."""
    read = read or (lambda path: (Path(root or AGENT_BOX_DIR) / path).read_text())
    try:
        core = read("rust/app/core-settings.jsonc")
    except OSError:
        core = read("rust/app/default-settings.jsonc")
    out, ops = jsonc(core), []
    for name in layers:
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]*", name):
            continue
        try:
            package = jsonc(read(f"packages/{name}/package.json"))
            layer = jsonc(read(f"packages/{name}/{package.get('settings') or 'settings.jsonc'}"))
        except OSError:
            continue
        ops += layer.pop("patch", None) or []
        layer.pop("layers", None)
        merge_settings(out, layer, layer=True)
    patch_settings(out, (out.pop("patch", None) or []) + ops)
    return out


def main(argv):
    if not argv or argv[0] in ("-h", "--help"):
        print(__doc__)
        return 0
    cmd = argv[0]
    if cmd == "shell":
        print(shell())
    elif cmd == "agent-env":
        print(agent_env_sh())
    elif cmd == "get" and len(argv) >= 2:
        print(json.dumps(get(argv[1], argv[2] if len(argv) > 2 else None)))
    elif cmd == "resolved":
        print(json.dumps(resolved()))
    elif cmd == "ignore-store" and len(argv) == 2:
        ignore_store_files(argv[1])
    elif cmd == "app-defaults":
        print(json.dumps(app_defaults(layers=argv[1:] or box_layers()), ensure_ascii=False))
    elif cmd == "aliases" and len(argv) == 5:
        for a, b in alias_pairs(*argv[1:5]):
            print(f"{a}\t{b}")
    else:
        print(__doc__, file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
