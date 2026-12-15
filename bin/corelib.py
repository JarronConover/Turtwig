"""What bin/core and core_move share: the box's checkout, which remote is core, what belongs to core, and building a checkout.

Adopting a build is store-checkout's: its lock, its worktree, its build and load check, its rebuild and its restart at a
quiet moment. So a core update, a store order and an Undo never run at once, and a.box restarts one way only.
"""
import contextlib
import importlib.machinery
import importlib.util
import json
import os
import re
import signal
import subprocess
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path

BIN = Path(__file__).resolve().parent
CORE_URL = "https://gitlab.com/redo/redoapp/internal/ade/core.git"
CORE_NAME_RE = re.compile(r"(^|[/:])ade/core(\.git)?/?$")  # how a remote is recognized as core
SHA_RE = re.compile(r"^[0-9a-f]{7,64}$")
DEFAULTS = "rust/app/core-settings.jsonc"
OLD_DEFAULTS = "rust/app/default-settings.jsonc"  # before layers: all of a.box's default settings in one file
GENERATED_RE = re.compile(r"^rust/(extensions\.toml$|exts[^/]*/|script-sdk/src/ext\.rs$)")  # what a box compiles in (bin/ext)
LOCKFILE = "rust/Cargo.lock"


def load_store_checkout():
    """bin/store-checkout as a module (it has no .py, and leaves no compiled copy in the checkout)."""
    if "store_checkout" in sys.modules:
        return sys.modules["store_checkout"]
    keep, sys.dont_write_bytecode = sys.dont_write_bytecode, True
    try:
        loader = importlib.machinery.SourceFileLoader("store_checkout", str(BIN / "store-checkout"))
        mod = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
        sys.modules["store_checkout"] = mod
        loader.exec_module(mod)
    finally:
        sys.dont_write_bytecode = keep
    return mod


sc = load_store_checkout()


class Refused(Exception):
    """Nothing was changed, and why."""

    def __init__(self, code, message, **more):
        super().__init__(message)
        self.code, self.more = code, more


def say(*words):
    print(*words, file=sys.stderr, flush=True)


def now():
    return datetime.now(timezone.utc).isoformat(timespec="seconds")


def plural(n, one, many=None):
    return f"{n} {one if n == 1 else many or one + 's'}"


class GitError(RuntimeError):
    pass


def git_env(**extra):
    env = {k: v for k, v in os.environ.items() if k not in sc.GIT_REPO_ENV}
    return {**env, **{k: str(v) for k, v in extra.items()}}


def git(repo, *args, input=None, ok=(0,), raw=False, **env):
    """git's output in `repo` (text without the last newline, or bytes when `raw`); raises when it fails."""
    r = subprocess.run(["git", "-C", str(repo), *map(str, args)], input=input.encode() if isinstance(input, str) else input,
                       capture_output=True, env=git_env(**env))
    if r.returncode not in ok:
        raise GitError(f"git {' '.join(map(str, args[:3]))}: {(r.stderr or r.stdout).decode(errors='replace').strip()[-600:]}")
    return r.stdout if raw else r.stdout.decode(errors="surrogateescape").rstrip("\n")


def git_ok(repo, *args, **env):
    return subprocess.run(["git", "-C", str(repo), *map(str, args)], capture_output=True, env=git_env(**env)).returncode == 0


def rev(repo, name):
    out = git(repo, "rev-parse", "--verify", "-q", "--end-of-options", f"{name}^{{commit}}", ok=(0, 1, 128))
    return out if SHA_RE.match(out) else None


def contains(repo, tip, sha):
    """Whether `sha` is in `tip`'s history."""
    return git_ok(repo, "merge-base", "--is-ancestor", sha, tip)


def merge_base(repo, a, b):
    out = git(repo, "merge-base", a, b, ok=(0, 1))
    return out if SHA_RE.match(out) else None


# ---------------------------------------------------------------- what belongs where

def classify(paths, manifest):
    """{path: (kind, name)} by `manifest`, the text of core-paths.txt. Kinds: core, extension and package (with their name),
    generated (bin/ext writes it), script (one of your own), settings, yours."""
    paths, out, rest = list(paths), {}, []
    for p in paths:
        m = re.match(r"^rust/ext/([^/]+)/", p) or re.match(r"^packages/([^/]+)/", p)
        if m:
            out[p] = ("extension" if p.startswith("rust/") else "package", m[1])
        elif GENERATED_RE.match(p):
            out[p] = ("generated", None)
        else:
            rest.append(p)
    core = ignored(rest, manifest)
    for p in rest:
        out[p] = ("core", None) if p in core else ("settings", None) if p in sc.SETTINGS_FILES else \
            ("script", Path(p).name) if re.match(r"^scripts/[^/]+\.rs$", p) else ("yours", None)
    return out


def ignored(paths, manifest):
    """The paths a .gitignore with this text would match, asked of git itself."""
    if not paths:
        return set()
    with tempfile.TemporaryDirectory() as d:
        subprocess.run(["git", "init", "-q", d], check=True, capture_output=True, env=git_env())
        (Path(d) / "core-paths").write_text(manifest)
        out = git(d, "-c", f"core.excludesFile={d}/core-paths", "check-ignore", "--no-index", "-z", "--stdin",
                  input="\0".join(paths).encode(errors="surrogateescape"), ok=(0, 1), raw=True)
    return {p.decode(errors="surrogateescape") for p in out.split(b"\0") if p}


def manifest_text():
    return (BIN.parent / "core-paths.txt").read_text()


# ---------------------------------------------------------------- the box

class Box(sc.Box):
    """The box's checkout and settings folder, and where bin/core keeps its own files: beside the settings' repo, never in it
    (a.box commits and pushes that one whole)."""

    def __init__(self, repo, settings):
        super().__init__(repo, settings)
        self.state = self.settings.parent.parent / "core" if sc.real_box(self) else self.settings.parent / "core"

    def main(self):
        return rev(self.repo, self.main_branch())

    def core_remote(self):
        """(name, url) of the remote that is core: `git config abox.coreremote`, one called core, or an origin that is core."""
        names = git(self.repo, "remote").split()
        said = git(self.repo, "config", "--get", "abox.coreremote", ok=(0, 1))
        for n in [said, "core", "origin"]:
            if n in names:
                url = git(self.repo, "config", "--get", f"remote.{n}.url", ok=(0, 1))
                if n != "origin" or said == n or CORE_NAME_RE.search(url):
                    return n, url
        raise Refused("no_core_remote", f"{self.repo} has no core remote. Add it: git -C {self.repo} remote add core {CORE_URL}")

    def core_main(self, fetch=False):
        """core main as last fetched, or newly fetched."""
        name, url = self.core_remote()
        if fetch:
            say(f"Fetching core from {shown_url(url)}")
            try:
                git(self.repo, "fetch", "-q", "--no-tags", name, f"+refs/heads/main:refs/remotes/{name}/main")
            except GitError as e:
                raise Refused("fetch_failed", f"Could not fetch core: {e}") from e
        return rev(self.repo, f"refs/remotes/{name}/main")

    @contextlib.contextmanager
    def lock(self):
        """One change to the checkout at a time, store orders included."""
        held = sc.take_lock(self)
        if not held:
            raise Refused("busy", "Another update, store order or Undo is going into this box. Try again when it's done.")
        try:
            yield
        finally:
            held.close()

    def ready_for_change(self):
        """Raises when your checkout is in the middle of something."""
        why = sc.box_blockers(self, [])
        if why:
            raise Refused("in_the_way", f"Nothing was changed: {'; '.join(why)}.")

    def uncommitted(self, paths):
        """Your uncommitted files among `paths`."""
        out = git(self.repo, "status", "--porcelain", "-z", "--untracked-files=all", "--no-renames", raw=True)
        mine = {x[3:].decode(errors="surrogateescape") for x in out.split(b"\0") if x}
        return sorted(mine & set(paths))

    def layers(self):
        import abxcfg
        return abxcfg.box_layers(self.settings)

    def extensions(self):
        return extensions_in((self.repo / "rust/extensions.toml").read_text()) if (self.repo / "rust/extensions.toml").is_file() else {}

    def layer_extensions(self):
        """What the box's layers need compiled in as well (packages/NAME/package.json; bin/ext cargo adds them to a build)."""
        import abxcfg
        out = set()
        for name in self.layers():
            try:
                out.update(abxcfg.jsonc((self.repo / "packages" / name / "package.json").read_text()).get("extensions") or [])
            except (OSError, ValueError):
                pass
        return out


def shown_url(url):
    """A URL without a login in it."""
    return re.sub(r"^(\w+://)[^/@]*@", r"\1", url or "")


def extensions_in(text):
    """{name: path} of an extensions.toml."""
    return dict(re.findall(r'(?m)^\s*([a-z][a-z0-9_-]*)\s*=\s*"([^"]+)"', text or ""))


def read_json(path, default=None):
    try:
        return json.loads(Path(path).read_text())
    except (OSError, ValueError):
        return default


def write_json(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    tmp = path.with_name(f".{path.name}.tmp")
    tmp.write_text(json.dumps(value, indent=1, ensure_ascii=False) + "\n")
    os.replace(tmp, path)


# ---------------------------------------------------------------- building a checkout

class CheckRun(sc.StackRun):
    """What store-checkout's build() and smoke() need to check a checkout that is no store order."""

    def __init__(self, box, wt, name):
        self.box, self.worktree, self.order, self.refused, self.report, self.short = box, Path(wt), {"items": []}, [], {}, name
        self.dir = box.runs / name
        self.dir.mkdir(parents=True, exist_ok=True)
        self.test_dir, self.before_dir, self.shots = self.dir / "test-settings", self.dir / "before-settings", self.dir / "screenshots"

    def log(self, msg):
        super().log(msg)
        say(f"  {msg}")


def injected(phase, cwd, log):
    """`ABOX_CORE_BUILD`: a shell command that stands in for building, loading and restarting a.box (the tests', or another
    build). It runs in the checkout with ABOX_CORE_PHASE set to build, check or rebuild. None when it isn't set."""
    cmd = os.environ.get("ABOX_CORE_BUILD")
    if not cmd:
        return None
    r = subprocess.run(["/bin/sh", "-c", cmd], cwd=str(cwd), capture_output=True, text=True, env=git_env(ABOX_CORE_PHASE=phase))
    log.parent.mkdir(parents=True, exist_ok=True)
    with open(log, "a") as f:
        f.write(f"== {phase}\n{r.stdout}{r.stderr}")
    return r.returncode == 0, (r.stdout + r.stderr).strip()


def last_line(text, default="see the log"):
    lines = [x for x in (text or "").strip().splitlines() if x.strip()]
    return lines[-1].strip()[:300] if lines else default


def build_and_check(box, wt, log, name="core-update"):
    """Builds a checkout and loads it in a test copy of the box: (None, "") or ("build_failed" | "check_failed", why)."""
    log.parent.mkdir(parents=True, exist_ok=True)
    log.write_text("")
    with layers_in(box, wt):
        return try_build(box, wt, log, name)


def try_build(box, wt, log, name):
    stand_in = injected("build", wt, log)
    if stand_in:
        if not stand_in[0]:
            return "build_failed", last_line(stand_in[1])
        ok, out = injected("check", wt, log)
        return (None, "") if ok else ("check_failed", last_line(out))
    if sys.platform != "darwin":  # a machine that only runs the daemon
        say("Building the daemon")
        ok, out = build_daemon(box, wt, box.state / "target")
        log.write_text(out)
        return (None, "") if ok else ("build_failed", last_line(out))
    say("Building it (a few minutes when Rust code changed)")
    run = CheckRun(box, wt, name)
    sc.clean_build_folders(run)
    ok, err = sc.build(run)
    log.write_text(err)
    if not ok:
        return "build_failed", last_line(err)
    say("Opening it in a test copy of your box, off screen")
    problems = sc.smoke(run)
    log.write_text("\n".join(problems))
    return ("check_failed", "; ".join(problems)[:600]) if problems else (None, "")


def build_daemon(box, wt, target=None):
    """The daemon of a checkout, with the extensions the box's layers need (`bin/ext cargo`) where it has that."""
    env = {**os.environ, "PATH": f"{Path.home()}/.cargo/bin:{os.environ.get('PATH', '')}", "AGENT_BOX_SETTINGS_DIR": str(box.settings),
           **({"CARGO_TARGET_DIR": str(target)} if target else {})}
    ext, cmd = Path(wt) / "bin/ext", sc.cargo("build", "--release", "-p", "agent-boxd")
    if ext.is_file() and "ext cargo" in ext.read_text():
        cmd = [sys.executable, "-B", str(ext), "cargo", "build", "--release", "-p", "agent-boxd"]
    code, out = sc.sh(cmd, cwd=Path(wt) / "rust", env=env, timeout=3600)
    return code == 0, out


@contextlib.contextmanager
def layers_in(box, wt):
    """A checkout with the extensions the box's layers need compiled in while it is built and tried, as the box's own build has
    them (`bin/ext cargo`). Its files are as they were afterwards."""
    ext = Path(wt) / "bin/ext"

    def run(*args):
        r = subprocess.run([sys.executable, "-B", str(ext), *args], capture_output=True, text=True, env={**os.environ, "AGENT_BOX_SETTINGS_DIR": str(box.settings)})
        return r.returncode == 0, r.stdout
    ok, listed = run("list", "--layers") if ext.is_file() else (False, "")
    has = extensions_in((Path(wt) / "rust/extensions.toml").read_text()) if ok else {}
    extra = [x.split(" ", 1) for x in listed.splitlines() if x and x.split(" ", 1)[0] not in has] if ok else []
    if not extra:
        yield
        return
    made = [p for p in git(wt, "ls-files", "-co", "--exclude-standard", "-z").split("\0") if GENERATED_RE.match(p)] + [LOCKFILE]
    was = {p: (Path(wt) / p).read_bytes() for p in made if (Path(wt) / p).is_file()}
    try:
        for name, path in extra:
            if not run("add", name, path)[0]:
                raise GitError(f"bin/ext add {name} failed in {wt}")
        yield
    finally:
        for p, data in was.items():
            (Path(wt) / p).write_bytes(data)
        # Cargo.lock without them again, but with what the checkout's own code added.
        if not os.environ.get("ABOX_CORE_BUILD"):
            sc.sh(sc.cargo("metadata", "--format-version", "1", "--offline"), cwd=Path(wt) / "rust", timeout=300)


def source_of(settings):
    """The checkout a.box is built from: `app.source_dir` in the person's settings, else ~/dev/agent-box (settings.rs `source_dir`)."""
    try:
        app = sc.jsonc_load((Path(settings) / "settings.jsonc").read_text()).get("app")
        said = app.get("source_dir") if isinstance(app, dict) else None
    except (OSError, ValueError, AttributeError):
        said = None
    return Path(said if isinstance(said, str) and said else "~/dev/agent-box").expanduser().resolve()


def need_own_app(box):
    """Building a checkout on a Mac replaces the one installed app. Refuses when that is another checkout's: core cloned next to
    a fork to move it, say."""
    theirs = source_of(box.settings)
    if sys.platform == "darwin" and theirs != Path(box.repo).resolve() and git_ok(theirs, "rev-parse", "--git-dir") and sc.is_abox(theirs, "HEAD"):
        raise Refused("not_your_box", f"Your a.box is built from {theirs}, not from {box.repo}, and this would replace its app. Nothing was changed. "
                      f"Use {theirs}/bin/core. If {box.repo} is the one you want, set app.source_dir to it in {box.settings}/settings.jsonc first.")


def stop_daemon(repo):
    """Ends the daemon built in this checkout, by what it runs, so no other daemon on the machine is touched (Linux)."""
    built = str(Path(repo).resolve() / "rust/target/release/agent-boxd")
    for p in Path("/proc").glob("[0-9]*"):
        try:
            if os.readlink(p / "exe").removesuffix(" (deleted)") == built and (p / "cmdline").read_bytes().split(b"\0")[1:2] == [b"run"]:
                os.kill(int(p.name), signal.SIGTERM)
        except OSError:
            pass  # gone by now, or someone else's


def rebuild(box, old, new, log, relaunch=True):
    """Rebuilds the box's own checkout after its main went from `old` to `new`, and leaves a.box to restart on it at a quiet
    moment: (ok, why, what was rebuilt)."""
    log.parent.mkdir(parents=True, exist_ok=True)
    stand_in = injected("rebuild", box.repo, log)
    if stand_in:
        box.runs.mkdir(parents=True, exist_ok=True)
        (box.runs / "restart-pending.json").write_text(json.dumps({"order": "core", "at": now(), "command": "true"}) + "\n")
        return stand_in[0], last_line(stand_in[1]), ["app"]
    if sys.platform != "darwin":
        if not any(c.startswith(sc.DAEMON_PATHS) for c in git(box.repo, "diff", "--name-only", old, new).splitlines()):
            return True, "", []
        ok, out = build_daemon(box, box.repo)
        log.write_text(out)
        if ok and relaunch and sc.real_box(box):
            stop_daemon(box.repo)  # its supervisor starts the new one
        return ok, last_line(out), ["daemon"]
    ok, err, what = sc.rebuild(CheckRun(box, box.repo, "core-update"), old, new, relaunch)
    if err:
        log.write_text(err)
    return ok, last_line(err), what


def restart_pending(box):
    return (box.runs / "restart-pending.json").exists()
