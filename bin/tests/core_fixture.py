"""A made-up a.box on real git repos: the old one a fork starts from, core after its defaults and terminal were taken apart,
a fork, a fresh core checkout to run from, and a settings folder. Nothing here builds Rust or reaches the real box."""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

BIN = Path(__file__).resolve().parent.parent

TERMINAL = """//! A terminal.

pub struct Screen {
    rows: usize,
    cols: usize,
}

impl Screen {
    /// Makes the screen this many rows and columns.
    pub fn resize(&mut self, rows: usize, cols: usize) {
        self.rows = rows.max(1);
        self.cols = cols.max(1);
        self.redraw_everything();
    }

    /// Lines kept above the screen.
    pub fn scrollback_limit(&self) -> usize {
        let wanted = 10_000;
        wanted.min(self.memory_limit())
    }
}

/// The text a key sends.
pub fn bytes_for_key(key: &str) -> Option<&'static [u8]> {
    match key {
        "enter" => Some(b"\\r"),
        "tab" => Some(b"\\t"),
        "escape" => Some(b"\\x1b"),
        _ => None,
    }
}

/// The color a program asked for, or the theme's.
pub fn color_of(index: u8, theme: &[u32]) -> u32 {
    let fallback = 0xffffff;
    theme.get(index as usize).copied().unwrap_or(fallback)
}
"""
CUT = TERMINAL.index("/// The text a key sends.")
WORKSPACE = "//! The window.\n\n" + "\n".join(
    f"pub fn part_{n}() -> u32 {{\n    let start = {n * 10};\n    let step = {n + 1};\n    start + step\n}}\n" for n in range(12))
DEFAULTS = {
    "theme": {"id": "theme", "accent": "#488efc", "text": "#f5f5f7", "window": "#212122"},
    "state": {"designer_open": False, "sidebar_open": True, "sidebar_width": 339},
    "views": {"main": {"type": "row", "id": "main", "children": [{"type": "Sidebar", "id": "sidebar-slot"}, {"type": "MainArea", "id": "main-slot"}]}},
    "components": {
        "Sidebar": {"type": "col", "id": "sidebar-box", "style": {"width": "{{ .state.sidebar_width }}"}, "children": [
            {"type": "text", "id": "brand", "text": "a.box"}, {"type": "text", "text": "Projects"}, {"type": "text", "text": "Sections"}]},
        "MainArea": {"type": "col", "children": [{"type": "text", "id": "hello", "text": "Nothing open"}]},
    },
    "events": {"app.focus": {"do": "refresh"}},
    "keys": [{"key": "cmd-k", "do": "palette.open"}, {"key": "cmd-b", "do": "sidebar.toggle"}],
    "commands": [{"label": "Open the designer", "do": "designer.open"}, {"label": "Toggle the sidebar", "do": "sidebar.toggle"}],
    "app": {"source_dir": "~/dev/agent-box", "auto_update": True},
}
IN_CORE = {"theme": DEFAULTS["theme"], "state": {"designer_open": False}, "keys": DEFAULTS["keys"][:1], "commands": DEFAULTS["commands"][:1],
           "app": DEFAULTS["app"], "views": {}, "components": {}, "events": {}}
IN_CLASSIC = {"state": {"sidebar_open": True, "sidebar_width": 339}, "views": DEFAULTS["views"], "components": DEFAULTS["components"],
              "events": DEFAULTS["events"], "keys": DEFAULTS["keys"][1:], "commands": DEFAULTS["commands"][1:]}
SETTINGS = """{
  // My own colors.
  "theme": { "text": "#eeeeee" },
  "patch": [
    // Brand in capitals.
    { "id": "brand", "set": { "text": "MY BOX" } }
  ]
}
"""


def jsonc(value, note="The built-in settings."):
    return f"// {note}\n" + json.dumps(value, indent=2) + "\n"


def git(repo, *args, **env):
    r = subprocess.run(["git", "-C", str(repo), *args], capture_output=True, text=True,
                       env={**{k: v for k, v in os.environ.items() if not k.startswith("GIT_")}, **env})  # not the name or repo of who runs the tests
    if r.returncode:
        raise AssertionError(f"git {' '.join(args)}: {r.stderr or r.stdout}")
    return r.stdout.strip()


class CoreCase(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="core-test-")).resolve()
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.home = self.tmp / "home"
        self.home.mkdir()
        (self.home / ".gitconfig").write_text("[user]\n\tname = Sam Example\n\temail = sam@example.invalid\n[init]\n\tdefaultBranch = main\n"
                                              "[protocol \"file\"]\n\tallow = always\n[commit]\n\tgpgsign = false\n")
        keep = {k: v for k, v in os.environ.items() if not k.startswith(("GIT_", "ABOX_", "AGENT_BOX", "STORE_CHECKOUT"))}
        self.built = self.tmp / "built.txt"
        # The stand-in for a build: notes the phase and where, and fails when the checkout (or a file beside it) says so.
        self.env = {**keep, "HOME": str(self.home), "GIT_CONFIG_GLOBAL": str(self.home / ".gitconfig"), "GIT_CONFIG_NOSYSTEM": "1", "PYTHONDONTWRITEBYTECODE": "1",
                    "GIT_OPTIONAL_LOCKS": "0",  # looking at a checkout to compare it doesn't change its index
                    "ABOX_CORE_BUILD": f'echo "$ABOX_CORE_PHASE $(pwd)" >> {self.built}; if [ "$ABOX_CORE_PHASE" = "$(cat {self.tmp}/fail 2>/dev/null)" ]; '
                                       f'then echo "error: made to fail"; exit 1; fi; ! grep -rq BROKEN rust || {{ echo "error: BROKEN"; exit 1; }}'}
        self.settings = self.tmp / "state/settings"
        (self.settings / "scripts").mkdir(parents=True)
        (self.settings / "settings.jsonc").write_text(SETTINGS)
        (self.settings / "scripts/mine.rs").write_text("fn init() {}\n")
        (self.settings / "ui-state.json").write_text('{"sidebar_open": false}')
        (self.settings / "store.json").write_text('{"url": "https://store.example.invalid", "token": "made-up"}')
        self.src = self.tmp / "src"
        self.git(self.tmp, "init", "-q", "-b", "main", str(self.src))
        self.old_abox()
        self.old_url, self.core_url = self.tmp / "tj15/a.box.git", self.tmp / "ade/core.git"
        self.git(self.tmp, "clone", "-q", "--bare", str(self.src), str(self.old_url))
        self.start = self.git(self.src, "rev-parse", "HEAD")
        self.new_core()
        self.git(self.tmp, "clone", "-q", "--bare", str(self.src), str(self.core_url))
        self.core = self.git(self.src, "rev-parse", "HEAD")

    def git(self, repo, *args):
        return git(repo, *args, **{k: self.env[k] for k in ("HOME", "GIT_CONFIG_GLOBAL", "GIT_CONFIG_NOSYSTEM", "GIT_OPTIONAL_LOCKS")})

    def write(self, repo, files):
        for path, text in files.items():
            f = Path(repo) / path
            if text is None:
                f.unlink()
                continue
            f.parent.mkdir(parents=True, exist_ok=True)
            f.write_bytes(text) if isinstance(text, bytes) else f.write_text(text)

    def commit(self, repo, title, files, author=None):
        self.write(repo, files)
        self.git(repo, "add", "-A")
        self.git(repo, "commit", "-q", "-m", title, *([f"--author={author}"] if author else []))
        return self.git(repo, "rev-parse", "HEAD")

    def old_abox(self):
        self.commit(self.src, "a.box", {
            "README.md": "# a.box\n\nA box.\n", ".gitignore": "target/\n__pycache__/\nlocal.txt\n", "rust/app/default-settings.jsonc": jsonc(DEFAULTS),
            "rust/app/src/terminal.rs": TERMINAL, "rust/app/src/workspace.rs": WORKSPACE, "rust/daemon/src/main.rs": "fn main() {\n    serve();\n}\n",
            "rust/Cargo.lock": "# lock\n", "scripts/quest_rail.rs": "fn init() {\n    draw_the_quest_rail();\n}\n", "bin/abx": "#!/bin/sh\necho abx\n"})

    def new_core(self):
        """Core: the defaults split into core and abox-classic, the terminal into an extension of two files."""
        empty = json.loads(json.dumps(IN_CORE))
        ext = {p: (BIN / p[4:]).read_text() if p.startswith("bin/") else None for p in ("bin/ext",)}
        self.commit(self.src, "Take a.box apart", {
            **ext, "core-paths.txt": (BIN.parent / "core-paths.txt").read_text(),
            "rust/app/default-settings.jsonc": None, "rust/app/core-settings.jsonc": jsonc(empty, "What every box has."),
            "packages/abox-classic/settings.jsonc": jsonc(IN_CLASSIC, "a.box as it was."),
            "packages/abox-classic/package.json": json.dumps({"name": "abox-classic", "settings": "settings.jsonc", "scripts": ["scripts/quest_rail.rs"]}),
            "packages/store-tools/settings.jsonc": "{}\n", "packages/store-tools/package.json": json.dumps({"name": "store-tools", "settings": "settings.jsonc"}),
            "scripts/quest_rail.rs": None, "packages/abox-classic/scripts/quest_rail.rs": "fn init() {\n    draw_the_quest_rail();\n}\n",
            "rust/app/src/terminal.rs": None, "rust/ext/terminal/Cargo.toml": '[package]\nname = "abox-ext-terminal"\n',
            "rust/ext/terminal/src/lib.rs": "//! The terminal, as an extension.\n\npub mod screen;\n\n" + TERMINAL[CUT:],
            "rust/ext/terminal/src/screen.rs": TERMINAL[:CUT],
            "rust/extensions.toml": '[extensions]\nterminal = "ext/terminal"\n', "rust/script-sdk/src/lib.rs": "pub mod ext;\n"})
        subprocess.run([sys.executable, "-B", str(self.src / "bin/ext"), "sync"], check=True, capture_output=True)
        self.commit(self.src, "Number the parts", {"rust/app/src/workspace.rs": WORKSPACE.replace("//! The window.", "//! The window, part by part.")})

    def next_core(self, title, files):
        sha = self.commit(self.src, title, files)
        self.git(self.src, "push", "-q", str(self.core_url), "main")
        return sha

    def clone(self, url, name, at=None):
        d = self.tmp / name
        self.git(self.tmp, "clone", "-q", str(url), str(d))
        if at:
            self.git(d, "reset", "-q", "--hard", at)
        return d

    def run_core(self, repo, *args, ok=0, **env):
        r = subprocess.run([sys.executable, str(BIN / "core"), *map(str, args), "--repo", str(repo), "--settings-dir", str(self.settings), "--json"],
                           capture_output=True, text=True, env={**self.env, **env}, cwd=str(self.tmp))
        if ok is not None:
            self.assertEqual(r.returncode, ok, f"core {args}\n{r.stdout}\n{r.stderr}")
        try:
            return json.loads(r.stdout)
        except ValueError:
            if ok is None:
                return None
            raise AssertionError(f"core {args}: no JSON\n{r.stdout}\n{r.stderr}") from None

    def phases(self):
        return [line.split()[0] for line in self.built.read_text().splitlines()] if self.built.exists() else []

    def seen(self, repo):
        """Everything of a checkout and the settings that a person could notice change, to the byte."""
        out = {}
        for root in (Path(repo), self.settings):
            for f in sorted(root.rglob("*")):
                rel = f.relative_to(root)
                if rel.parts[0] == ".git" or f.is_dir() and not f.is_symlink():
                    continue
                out[f"{root.name}/{rel}"] = (os.readlink(f) if f.is_symlink() else f.read_bytes(), f.lstat().st_mode)
        for name in ("HEAD", "config", "index"):
            out[f".git/{name}"] = (Path(repo) / ".git" / name).read_bytes()
        out["refs"] = self.git(repo, "for-each-ref", "--format=%(refname) %(objectname) %(symref)")
        out["status"] = self.git(repo, "status", "--porcelain=v1", "--untracked-files=all", "--branch")
        out["stash"] = self.git(repo, "stash", "list")
        return out

    def assertSame(self, before, after):
        self.assertEqual(sorted(before), sorted(after))
        for k in before:
            self.assertEqual(before[k], after[k], k)
