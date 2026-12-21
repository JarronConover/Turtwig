# `runner`: a machine that runs orders for boxes elsewhere. One command installs it, and a loop keeps it going
#
# Runs in bin/store-checkout's own namespace (store_tools.py loads it there), where it was written: it uses
# and is used by that file's functions by their plain names.

RUNNER_SESSION = "abox-runner"
RUNNER_TOKEN_RE = re.compile(r"^abr_[A-Za-z0-9_-]{20,128}$")
CORE_REPO_URL = "git@gitlab.com:redo/redoapp/internal/ade/core.git"
RUNNER_DOCS = ("SETTINGS.md", "settings.schema.json")  # reference for agents; a.box writes them, a runner has no a.box


def runner_config():
    return read_json_file(RUNNER_HOME / "runner.json") or {}


def runner_log():
    return RUNNER_HOME / "log/runner.log"


def core_clone(dest, source=None):
    """The runner's own agent-box checkout that order worktrees come off, with only the published main in it: an agent can
    read all of its history. From an agent-box checkout on this machine when there is one (its origin's main, as last
    fetched, never its branches), else from the forge. One made before this rule is made again."""
    if (dest / ".git").exists():
        if git(dest, "config", "store.published")[1].strip() == "true":
            return "kept"
        shutil.rmtree(dest)
    dest.mkdir(parents=True, exist_ok=True)
    local = source and git(source, "rev-parse", "--verify", "-q", PUBLISHED_MAIN)[0] == 0
    origin = (git(source, "config", "remote.origin.url")[1].strip() if local else "") or CORE_REPO_URL
    origin = re.sub(r"^(https?://)[^/]*@", r"\1", origin)  # agents read this clone's config: no login in it
    git(dest, "init", "-q", "-b", "main")
    git(dest, "remote", "add", "origin", origin)
    code, out = git(dest, "fetch", "-q", "--no-tags", *([str(Path(source).resolve()), f"+{PUBLISHED_MAIN}:{PUBLISHED_MAIN}"] if local else
                                                        ["origin", f"+refs/heads/main:{PUBLISHED_MAIN}"]), timeout=1800)
    if code or git(dest, "update-ref", "refs/heads/main", PUBLISHED_MAIN)[0]:
        die(f"could not get agent-box's published main into {dest}: {out[-300:]}")
    git(dest, "config", "store.published", "true")
    return f"the published main, from {source if local else origin}"


def install_deb_binary(package, binary):
    """A distro binary unpacked into ~/.abox-runner/bin, no root needed (apt-get download + dpkg-deb)."""
    if not (shutil.which("apt-get") and shutil.which("dpkg-deb")):
        return f"no apt-get here; install {package} yourself"
    with tempfile.TemporaryDirectory() as t:
        code, out = sh(["apt-get", "download", package], cwd=t, timeout=300)
        debs = sorted(Path(t).glob(f"{package}_*.deb"))
        if code or not debs:
            return f"apt-get download {package} failed: {out.strip()[-200:]}"
        code, out = sh(["dpkg-deb", "-x", str(debs[0]), str(Path(t) / "x")], timeout=120)
        found = Path(t) / "x/usr/bin" / binary
        if code or not found.exists():
            return f"{package} has no {binary}: {out.strip()[-200:]}"
        RUNNER_BIN.mkdir(parents=True, exist_ok=True)
        shutil.copy2(found, RUNNER_BIN / binary)
    return None


def ensure_sandbox():
    """What a checkout runs needs bubblewrap on Linux: put it in ~/.abox-runner/bin when it's missing."""
    ok, why = sandbox_ready()
    if ok:
        return ok, why, []
    note = None if bwrap_bin() or not linux() else install_deb_binary("bubblewrap", "bwrap")
    _SANDBOX.clear()
    ok, why = sandbox_ready()
    return ok, why, [note] if note else []


def runner_loop_shell(cfg):
    """The supervised loop: `runner loop`, started again 10 s after it ever exits, logging to ~/.abox-runner/log."""
    script = cfg.get("bin") if cfg.get("bin") and Path(cfg["bin"]).exists() else str(Path(__file__).resolve())
    argv = [sys.executable, script, "--repo", cfg["repo"], "--settings-dir", cfg["settings"], "runner", "loop"]
    log = shlex.quote(str(runner_log()))
    return (f"while :; do {' '.join(shlex.quote(a) for a in argv)} >> {log} 2>&1; "
            f"echo \"$(date -u +%FT%TZ) runner loop exited ($?); starting it again in 10s\" >> {log}; sleep 10; done")


def service_alive():
    return bool(shutil.which("tmux")) and sh(["tmux", "has-session", "-t", f"={RUNNER_SESSION}"])[0] == 0


def start_service(cfg, restart=True):
    """Runs the loop in its own tmux session (`abox-runner`), the way a.box keeps its other services (factory-ingest)."""
    runner_log().parent.mkdir(parents=True, exist_ok=True)
    if not shutil.which("tmux"):
        pid = subprocess.Popen(["bash", "-c", runner_loop_shell(cfg)], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                               stderr=subprocess.DEVNULL, start_new_session=True).pid
        (RUNNER_HOME / "service.pid").write_text(f"{pid}\n")
        return f"background process {pid} (no tmux here)"
    if service_alive():
        if not restart:
            return f"tmux session {RUNNER_SESSION} (already running)"
        sh(["tmux", "kill-session", "-t", f"={RUNNER_SESSION}"])
    code, out = sh(["tmux", "new-session", "-d", "-s", RUNNER_SESSION, "bash", "-c", runner_loop_shell(cfg)])
    if code:
        die(f"could not start the runner's tmux session: {out[-300:]}")
    return f"tmux session {RUNNER_SESSION}"


def stop_service():
    stopped = []
    if service_alive():
        sh(["tmux", "kill-session", "-t", f"={RUNNER_SESSION}"])
        stopped.append(f"tmux session {RUNNER_SESSION}")
    pidf = RUNNER_HOME / "service.pid"
    if pidf.exists():
        try:
            os.killpg(int(pidf.read_text().strip()), signal.SIGTERM)
            stopped.append("background loop")
        except (ValueError, OSError):
            pass
        pidf.unlink(missing_ok=True)
    return stopped


INSTALL_HINT = 'printf %s "$TOKEN" | store-checkout runner install --store URL --token -'


def read_token(v):
    """The runner token from stdin (`--token -`) or $ABOX_RUNNER_TOKEN. One given inline works, with a warning: by then
    it is in `ps` and the shell history."""
    if v and v != "-":
        print(f"store-checkout: that token is now in your shell history and was visible in `ps`; next time: {INSTALL_HINT}", file=sys.stderr)
    if v == "-":
        v = sys.stdin.readline()
    v = (v or os.environ.get("ABOX_RUNNER_TOKEN") or "").strip()
    if not RUNNER_TOKEN_RE.match(v):
        die(f"give the runner token from the store's Connect an agent on stdin ({INSTALL_HINT}) or in $ABOX_RUNNER_TOKEN")
    return v


def connect_runner_agent(box, kind):
    """Connects the agent `--agent` names for this runner, and says which one it has or how to connect one."""
    env = {**os.environ, "AGENT_BOX_SETTINGS_DIR": str(box.settings)}
    if kind:
        code, out = sh([str(BIN / "agent"), "connect", kind, "--slot", "store"], env=env, timeout=60)
        if code:
            print(f"store-checkout: {clean_text(out, 300)}", file=sys.stderr)
    agent = connected_agent(box)
    return agent["name"] if agent else f"none; orders that need one fail until you connect it: AGENT_BOX_SETTINGS_DIR={box.settings} {BIN / 'agent'} connect claude --slot store"


def cmd_runner_install(args):
    """One command makes this machine a checkout runner: checks the token with the store (`hello`), clones core,
    makes sure agents run sandboxed, writes ~/.abox-runner/settings/store.json (mode 600) and starts the loop."""
    try:
        url = store_origin(args.store or "")
    except Refused as e:
        die(f"--store: {e}")
    token = read_token(args.token)
    caps_now = capabilities()
    try:
        hi = Runner(url, token).hello(caps_now, host=box_names()[1])
    except Exception as e:  # noqa: BLE001
        die(f"the store did not take that runner token: {e}")
    me = hi.get("runner") or {}
    if args.type and me.get("type") and me["type"] != args.type:
        print(f"store-checkout: the store has this runner as type {me['type']}, not {args.type}", file=sys.stderr)
    repo, settings = RUNNER_HOME / "agent-box", RUNNER_HOME / "settings"
    cloned = core_clone(repo, args.source or (DEFAULT_REPO if (DEFAULT_REPO / ".git").exists() else None))
    settings.mkdir(parents=True, exist_ok=True)
    for name in RUNNER_DOCS:
        if (DEFAULT_SETTINGS / name).exists() and not (settings / name).exists():
            shutil.copy2(DEFAULT_SETTINGS / name, settings / name)
    f = settings / "store.json"
    f.touch(mode=0o600)
    f.chmod(0o600)
    f.write_text(json.dumps({"url": url, "runnerToken": token}) + "\n")
    ok, why, notes = ensure_sandbox()
    if linux() and shutil.which("rustup"):  # check-mac.sh and the scripts need them, and a jail can't add them
        sh(["rustup", "target", "add", "aarch64-apple-darwin", "wasm32-unknown-unknown"], cwd=HOME, timeout=600)
    cfg = {"url": url, "runner": {k: me.get(k) for k in ("id", "name", "type")}, "repo": str(repo), "settings": str(settings),
           "bin": str(Path(__file__).resolve()), "installedAt": now(), "sandbox": "ok" if ok else why, "service": bool(ok and not args.no_start)}
    write_json(RUNNER_HOME / "runner.json", cfg)
    box = Box(repo, settings)
    ensure_identity(repo)
    agent = connect_runner_agent(box, args.agent)
    hello = runner_hello(box, Runner(url, token), force=True)
    out = {"runner": cfg["runner"], "store": url, "capabilities": hello.get("capabilities"), "core": cloned,
           "agent": agent, "sandbox": cfg["sandbox"], **({"sandboxNotes": notes} if notes else {}), "log": str(runner_log())}
    if not ok:
        out["service"] = "not started: there is no sandbox here for what a checkout runs"
        print(json.dumps(out, indent=2))
        return 1
    out["service"] = "not started (--no-start)" if args.no_start else start_service(cfg)
    print(json.dumps(out, indent=2))
    return 0


def cmd_runner_loop(box, store, args):
    """The runner's poll: `claim` every pollSeconds (15) when nothing runs, start the run detached, reap dead ones."""
    box.runs.mkdir(parents=True, exist_ok=True)
    lock = open(box.runs / "loop.lock", "a")
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        die("another runner loop is already running for this settings dir")
    if not store.runner():
        die(f"no runnerToken in {box.settings / 'store.json'}; run `store-checkout runner install`")
    print(f"{now()} runner loop for {store.url} (pid {os.getpid()}, sandbox: {sandbox_ready()[1] or 'ok'})", flush=True)
    last = None
    while True:
        try:
            r = next_work(box, store, facts=False)
        except Exception as e:  # noqa: BLE001
            r = {"started": None, "reason": f"poll failed: {e}"[:300], "error": True}
        line = json.dumps(r, sort_keys=True)
        if line != last or r.get("started"):
            print(f"{now()} {line}", flush=True)
            last = line
        reason = str(r.get("reason") or "")
        hello = read_json_file(box.runs / "runner.json") or {}
        delay = 300 if "HTTP 401" in reason else 60 if "HTTP 429" in reason else int(hello.get("pollSeconds") or 15)
        write_json(box.runs / "loop.json", {"pid": os.getpid(), "at": now(), "last": r, "nextIn": delay})
        if getattr(args, "once", False):
            return 1 if r.get("error") else 0
        time.sleep(max(5, min(delay, 600)))


def cmd_runner_status(args):
    cfg = runner_config()
    if not cfg:
        print(json.dumps({"installed": False}))
        return 1
    runs = Path(cfg["settings"]).parent / "store-checkouts"
    recent = sorted((read_json_file(f) or {} for f in runs.glob("*/status.json")), key=lambda s: str(s.get("at")))[-5:]
    print(json.dumps({"installed": True, "runner": cfg.get("runner"), "store": cfg.get("url"), "service": service_alive(),
                      "loop": read_json_file(runs / "loop.json"), "hello": {k: (read_json_file(runs / "runner.json") or {}).get(k)
                                                                             for k in ("capabilities", "runner", "pollSeconds")},
                      "sandbox": sandbox_ready()[1] or "ok", "recent": [{k: s.get(k) for k in ("order", "status", "message", "at")}
                                                                      for s in recent], "log": str(runner_log())}, indent=2))
    return 0


def cmd_runner_service(args):
    """`runner start|stop|status|supervise` from ~/.abox-runner/runner.json; `supervise` is what a.box's boot runs."""
    if args.action == "status":
        return cmd_runner_status(args)
    cfg = runner_config()
    if args.action == "stop":
        if cfg:
            write_json(RUNNER_HOME / "runner.json", {**cfg, "service": False})  # a.box's next boot leaves it stopped too
        print(json.dumps({"stopped": stop_service()}))
        return 0
    if not cfg:
        if args.action == "supervise":
            return 0  # nothing installed: the boot service just ends
        die(f"no runner here; install one first: {INSTALL_HINT}")
    if args.action == "supervise":
        if cfg.get("service") is not True:
            return 0  # installed with --no-start, stopped, or left by a version that didn't ask
        os.execvp("bash", ["bash", "-c", runner_loop_shell(cfg)])
    write_json(RUNNER_HOME / "runner.json", {**cfg, "service": True})
    print(json.dumps({"service": start_service(cfg, restart=args.action == "restart")}))
    return 0
