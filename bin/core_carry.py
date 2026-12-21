"""Carrying a fork's changes onto core, file by file, in a scratch repo that only borrows the fork's objects.

A change is what a file became between the commit the fork started from and the fork. It goes on core's version of that file;
where core moved the file it follows it, and where core took the code apart (a file split into an extension, say) each
edit goes to the one place that still has the lines around it. What has no such place is a conflict, never a guess.
"""
import os
import re
import shutil
import subprocess
from pathlib import Path

from corelib import DEFAULTS, OLD_DEFAULTS, GENERATED_RE, LOCKFILE, GitError, classify, extensions_in, git, git_env

BIG = 5_000_000  # bytes: an uncommitted file over this stays in your folder and isn't carried


class Scratch:
    """A bare repo of its own whose reads fall through to the fork and the core checkout. Nothing is ever written to those."""

    def __init__(self, path, *repos):
        self.path = Path(path)
        if not (self.path / "HEAD").exists():
            self.path.parent.mkdir(parents=True, exist_ok=True)
            subprocess.run(["git", "init", "-q", "--bare", str(self.path)], check=True, capture_output=True, env=git_env())
        stores = []
        for r in repos:
            d = Path(git(r, "rev-parse", "--git-common-dir"))
            stores.append(str(((Path(r) / d) if not d.is_absolute() else d).resolve() / "objects"))
        (self.path / "objects/info/alternates").write_text("".join(f"{s}\n" for s in dict.fromkeys(stores)))

    def git(self, *args, **kw):
        return git(self.path, *args, **kw)

    def ls(self, tree):
        out = {}
        for row in self.git("ls-tree", "-r", "-z", "--full-tree", tree, raw=True).split(b"\0"):
            if row:
                head, path = row.split(b"\t", 1)
                mode, _, sha = head.decode().split()
                out[path.decode(errors="surrogateescape")] = (mode, sha)
        return out

    def diff(self, a, b):
        """{path: (before, after)} where a side is (mode, sha) or None."""
        rows = self.git("diff-tree", "-r", "-z", "--no-renames", "--no-abbrev", "--raw", a, b, raw=True).split(b"\0")
        out = {}
        for head, path in zip(rows[::2], rows[1::2]):
            m1, m2, s1, s2, _ = head.decode().lstrip(":").split()
            out[path.decode(errors="surrogateescape")] = (None if m1 == "000000" else (m1, s1), None if m2 == "000000" else (m2, s2))
        return out

    def renames(self, a, b):
        rows = self.git("diff-tree", "-r", "-z", "-M40%", "-l0", "--diff-filter=R", "--name-status", a, b, "--", ".", ":!rust/vendor", raw=True).split(b"\0")
        rows = [r.decode(errors="surrogateescape") for r in rows if r]
        return dict(zip(rows[1::3], rows[2::3]))

    def blob(self, sha):
        return self.git("cat-file", "blob", sha, raw=True)

    def put(self, data):
        return self.git("hash-object", "-w", "--stdin", input=data)

    def tree(self, onto, changes):
        """`onto` with {path: (mode, sha) or None} on it, as a tree."""
        index = self.path / f"index-{os.getpid()}"
        index.unlink(missing_ok=True)
        try:
            self.git("read-tree", onto, GIT_INDEX_FILE=index)
            rows = b""
            for p, e in changes.items():
                rows += (f"{e[0]} {e[1]}\t{p}" if e else f"0 {'0' * 40}\t{p}").encode(errors="surrogateescape") + b"\0"
            if rows:
                self.git("update-index", "-z", "--index-info", input=rows, GIT_INDEX_FILE=index)
            return self.git("write-tree", GIT_INDEX_FILE=index)
        finally:
            index.unlink(missing_ok=True)

    def commit(self, tree, parent, message, author=None, committer=None):
        env = {}
        for who, p in (("AUTHOR", author), ("COMMITTER", committer)):
            if p:
                env.update({f"GIT_{who}_NAME": p["name"], f"GIT_{who}_EMAIL": p["email"], **({f"GIT_{who}_DATE": p["date"]} if p.get("date") else {})})
        return self.git("commit-tree", tree, *(["-p", parent] if parent else []), input=message, **env)

    def snapshot(self, checkout):
        """(tree, files too big to carry) of a checkout as it is on disk, uncommitted and new files included; ignored ones
        not. The checkout's own index and objects stay untouched."""
        checkout = Path(checkout)
        gitdir = Path(git(checkout, "rev-parse", "--absolute-git-dir"))
        common = Path(git(checkout, "rev-parse", "--git-common-dir"))
        common = common if common.is_absolute() else checkout / common
        index = self.path / f"snapshot-{os.getpid()}"
        index.unlink(missing_ok=True)
        if (gitdir / "index").exists():
            shutil.copy2(gitdir / "index", index)  # with its time: git goes by it to tell a file that was just edited
        exclude = (common / "info/exclude").read_text() if (common / "info/exclude").exists() else ""
        new = git(checkout, "ls-files", "-o", "--exclude-standard", "-z", raw=True, GIT_OPTIONAL_LOCKS="0").decode(errors="surrogateescape").split("\0")
        big = [p for p in new if p and not (checkout / p).is_symlink() and (checkout / p).is_file() and (checkout / p).stat().st_size > BIG]
        big += [p for p in new if p.endswith("/")]  # another git repo inside this one
        exclude += "".join("\n/" + re.sub(r"([\\*?\[\] !#])", r"\\\1", p) for p in big) + "\n"
        (self.path / "info").mkdir(exist_ok=True)
        (self.path / "info/exclude").write_text(exclude, errors="surrogateescape")
        env = {"GIT_DIR": self.path, "GIT_WORK_TREE": checkout, "GIT_INDEX_FILE": index}
        try:
            git(checkout, "-c", "core.safecrlf=false", "-c", "advice.addEmbeddedRepo=false", "add", "-A", "--", ".", **env)
            return git(checkout, "write-tree", **env), big
        finally:
            index.unlink(missing_ok=True)


class Carry:
    """The changes from `base` to `mine` put on `onto`. `now`: {path: (mode, sha) or None}, what differs from `onto`;
    `moves`: {path: [where it went]}; `landed`: paths core already has that way; `conflicts`; `defaults`: whether the
    default settings were edited, which settings_port carries instead; `added`, `dropped`: extensions compiled in."""

    def __init__(self, scratch, base, mine, onto, leave_out=()):
        self.s, self.base, self.onto = scratch, base, onto
        self.files, self.now, self.moves, self.landed, self.conflicts, self.defaults = scratch.ls(onto), {}, {}, [], [], []
        self.left_out, self.notes, self._renames, self._texts = [], [], None, {}
        changes = scratch.diff(base, mine)
        lists = [extensions_in(self.text_at(t, "rust/extensions.toml")) if "rust/extensions.toml" in changes else {} for t in (base, mine)]
        self.added = {n: p for n, p in lists[1].items() if lists[0].get(n) != p}
        self.dropped = [n for n in lists[0] if n not in lists[1]]
        shipped = {p for p in changes if re.match(r"^packages/[^/]+/settings\.jsonc$", p) and changes[p][0]}
        for path, (old, new) in sorted(changes.items()):
            if path in (DEFAULTS, OLD_DEFAULTS) or path in shipped:
                self.defaults.append(path)
            elif GENERATED_RE.match(path):
                continue  # bin/ext writes these again
            elif path in leave_out:
                self.left_out.append({"path": path, "patch": self.patch(old, new)})
            else:
                self.one(path, old, new)

    def text_at(self, tree, path):
        try:
            return self.s.git("show", f"{tree}:{path}")
        except GitError:
            return ""

    def at(self, path):
        return self.now[path] if path in self.now else self.files.get(path)

    def set(self, path, entry):
        if entry == self.files.get(path):
            self.now.pop(path, None)
        else:
            self.now[path] = entry

    def patch(self, old, new):
        empty = self.s.put(b"")
        return self.s.git("diff", "--no-color", old[1] if old else empty, new[1] if new else empty, ok=(0, 1))

    def conflict(self, path, why, old, new, **more):
        self.conflicts.append({"path": path, "why": why, "patch": self.patch(old, new), **more})

    def renamed(self, path):
        if self._renames is None:
            self._renames = self.s.renames(self.base, self.onto)
        return self._renames.get(path)

    def one(self, path, old, new):
        here = self.at(path)
        to = path if here or not old else self.renamed(path) or path
        here = self.at(to)
        if new == here or (new and here and new[1] == here[1]):
            self.landed.append(path)
        elif new is None:
            if here[1] == old[1] and to == path:
                self.set(path, None)
            else:
                self.conflict(path, f"you deleted it, and core {'moved it to ' + to if to != path else 'changed it since'}", old, new, to=to)
        elif not old and not here:
            self.set(path, new)
        elif old and here and here[1] == old[1]:
            self.set(to, new)
            self.went(path, to)
        else:
            self.merge(path, to, old, new, here)

    def went(self, path, to):
        if to != path:
            self.moves.setdefault(path, [])
            if to not in self.moves[path]:
                self.moves[path].append(to)

    def merge(self, path, to, old, new, here):
        mine, was = self.s.blob(new[1]), self.s.blob(old[1]) if old else b""
        core = self.s.blob(here[1]) if here else None
        if any(b"\0" in x[:8000] for x in (mine, was, core or b"")):
            return self.conflict(path, "both you and core changed this file, and it isn't text" if here else "core no longer has this file", old, new, to=to)
        marked = None
        if core is not None:
            clean, text = self.three_way(core, was, mine)
            if clean:
                self.set(to, (new[0] if old and new[0] != old[0] else here[0], self.s.put(text)))
                return self.went(path, to)
            marked = text
            if path == LOCKFILE:
                return self.notes.append("rust/Cargo.lock comes from core; the build adds what your changes need to it.")
        lost = self.by_edit(path, to if core is not None else None, old, new) if old else None
        if lost == []:
            return None
        why = "core changed the same lines" if core is not None else "core took this file apart, and these lines aren't in any one place now"
        if lost:  # the edits that went in stay in; only the rest is left to settle
            why += f" (around your line{'s' if len(lost) > 1 else ''} {', '.join(str(h['at']) for h in lost[:6])})"
            new = (new[0], self.s.put(with_edits(was, lost)))
            here_now = [h for h in lost if core is not None and self.is_in(h, to)]
            marked = self.three_way(self.s.blob(self.at(to)[1]), was, with_edits(was, here_now))[1] if here_now else None
        self.conflict(path, why, old, new, to=to, marked=self.s.put(marked) if marked is not None else None)
        return None

    def is_in(self, hunk, path):
        """Whether the lines an edit is about are in this file at all, so markers there make sense."""
        want = [t.strip() for k, t in hunk["rows"] if k != "+" and len(t.strip()) > 3]
        return not want or sum(t in self.lines(path)[1] for t in want) * 2 >= len(want)

    def three_way(self, core, was, mine):
        files = []
        for name, data in (("core", core), ("was", was), ("mine", mine)):
            f = self.s.path / f"merge-{name}-{os.getpid()}"
            f.write_bytes(data)
            files.append(str(f))
        try:
            r = subprocess.run(["git", "merge-file", "-p", "--diff3", "-L", "core", "-L", "where your fork started", "-L", "your fork", *files],
                               capture_output=True, env=git_env())
        finally:
            for f in files:
                os.unlink(f)
        if r.returncode < 0 or r.returncode > 127:
            raise GitError(f"git merge-file: {r.stderr.decode(errors='replace')[-300:]}")
        return r.returncode == 0, r.stdout

    # ---- edit by edit, for files core split or whose lines it moved

    def by_edit(self, path, here, old, new):
        """Puts each edit where its lines are now. Returns the edits that have no one place."""
        lost, was = [], self.s.blob(old[1])
        for h in hunks(self.s.git("diff", "--no-color", "-U3", old[1], new[1], ok=(0, 1))):
            if here:  # this edit alone, where the file still is
                clean, text = self.three_way(self.s.blob(self.at(here)[1]), was, with_edits(was, [h]))
                if clean:
                    self.set(here, (self.at(here)[0], self.s.put(text)))
                    self.went(path, here)
                    continue
            to = self.place(h, path, here)
            if to:
                self.went(path, to)
            else:
                lost.append(h)
        return lost

    def candidates(self, path):
        """Text files core changed or added since the fork started, of the same kind."""
        end = Path(path).suffix
        return [p for p, (_, e) in self.s.diff(self.base, self.onto).items()
                if e and Path(p).suffix == end and not p.startswith("rust/vendor/") and e[0] != "120000"]

    def lines(self, path):
        sha = (self.at(path) or ("", ""))[1]
        if sha and self._texts.get(path, ("",))[0] != sha:
            text = self.s.blob(sha).decode(errors="surrogateescape")
            rows = text.split("\n")
            index = {}
            for i, r in enumerate(rows):
                index.setdefault(r.strip(), []).append(i)
            self._texts[path] = (sha, rows, index)
        return self._texts[path][1:] if sha else ([], {})

    def spots(self, path, want):
        rows, index = self.lines(path)
        pivot = min((k for k in range(len(want)) if want[k]), key=lambda k: len(index.get(want[k], ())), default=None)
        if pivot is None:
            return []
        return [i - pivot for i in index.get(want[pivot], ()) if i >= pivot and [r.strip() for r in rows[i - pivot:i - pivot + len(want)]] == want]

    def place(self, hunk, path, here):
        others = None
        for trim in range(4):  # fewer lines around it each time
            rows = trimmed(hunk["rows"], trim)
            want = [t.strip() for k, t in rows if k != "+"]
            if sum(len(x) for x in want) < 24 or sum(1 for x in want if x) < 2:
                return None
            if here and len(self.spots(here, want)) == 1:
                return self.edit(here, self.spots(here, want)[0], rows)
            if others is None:
                others = [p for p in self.candidates(path) if p != here]
            found = [(p, i) for p in others for i in self.spots(p, want)]
            if len(found) == 1:
                return self.edit(*found[0], rows)
            if len(found) > 1:
                return None
        return None

    def edit(self, path, start, rows):
        have = list(self.lines(path)[0])
        shift = next(((lead(t), lead(have[start + n])) for n, (_, t) in enumerate(r for r in rows if r[0] != "+") if t.strip()), ("", ""))
        out, i = [], start
        for kind, text in rows:
            if kind == "+":
                out.append(shift[1] + text[len(shift[0]):] if text.startswith(shift[0]) and text.strip() else text)
                continue
            if kind == " ":
                out.append(have[i])
            i += 1
        mode = self.at(path)[0]
        self.set(path, (mode, self.s.put("\n".join(have[:start] + out + have[i:]).encode(errors="surrogateescape"))))
        return path

    def tree(self):
        return self.s.tree(self.onto, self.now)

    def kinds(self, manifest):
        return classify(self.now, manifest)


def lead(text):
    return text[:len(text) - len(text.lstrip())]


def with_edits(was, some):
    """A file (bytes) with only these of its edits in it."""
    rows = was.split(b"\n")
    for hunk in sorted(some, key=lambda h: -h["from"]):
        new = [t.encode(errors="surrogateescape") for k, t in hunk["rows"] if k != "-"]
        n = sum(1 for k, _ in hunk["rows"] if k != "+")
        at = max(hunk["from"] - (1 if n else 0), 0)
        rows[at:at + n] = new
    return b"\n".join(rows)


def hunks(patch):
    """The edits of a unified diff: [{from, at: its line in the old and the new file, rows: [(" " | "+" | "-", text)]}]."""
    out = []
    for line in patch.split("\n"):
        m = re.match(r"^@@ -(\d+)(?:,\d+)? \+(\d+)", line)
        if m:
            out.append({"from": int(m[1]), "at": int(m[2]) + 3, "rows": []})
        elif out and line[:1] in (" ", "+", "-"):
            out[-1]["rows"].append((line[0], line[1:]))
    return out


def trimmed(rows, n):
    """A hunk with up to `n` of the unchanged lines taken off each end."""
    a, b = 0, len(rows)
    while a < min(n, b) and rows[a][0] == " ":
        a += 1
    while b > max(len(rows) - n, a) and rows[b - 1][0] == " ":
        b -= 1
    return rows[a:b]
