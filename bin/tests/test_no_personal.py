"""Nothing personal in what ships: a person's name, account, email, repos, tickets or a company's addresses belong in
their own settings, never in the code or its defaults. Tests and docs are not shipped, so they are not read."""

import re
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SKIP = re.compile(r"(^|/)(tests?|docs|vendor|testdata)/|\.(md|lock|png|jpe?g|gif|icns|ico|ttf|otf|woff2?|wasm|gz|zip|mp3|wav)$")
PERSONAL = re.compile("|".join([
    r"\bTJ\b", r"\btj[-/_.]", r"\btj\d", r"\btjm", r"[/.@]tj\b",
    r"redo\.(builders|com|run)\b", r"getredo", r"redotech", r"redo/redoapp", r"\bredo-data\b", r"\binternal-tools\b",
    r"redo-monorepo", r"\b(dev|state|\.config)/redo\b", r"[\"'](project|repo|primary|default_repo)[\"']: *[\"']redo[\"']", r"/ \"redo\"", r"\bREDO_",
    r"\bLGTM\b", r"\blgtm\.", r"\bAIOPSUP\b", r"linear\.app/(?!oauth)\w", r"\b[A-Z]{3,}-\d{3,}\b",
    r"\b(?!git@|you@|me@)[\w.+-]+@(?!example\.)[\w-]+\.(com|org|net|io|dev)\b",
]))

# What may stay, as file: texts (None: the whole file). A copy of one anywhere else still fails, and so does an entry nothing needs any more.
ALLOWED = {
    # The store this build uses, in the one setting that says so.
    "rust/app/core-settings.jsonc": ['"url": "https://abox.redo.builders"'],
    # What a box in use before had as defaults; a new one never gets them.
    "rust/app/old-defaults.json": None,
    "rust/app/src/first_start.rs": ["`tj/…`", 'json!("tj/")'],
    # Where core comes from, and the repo forks came from before it had its own.
    "bin/store-checkout": ['STORE_PROD = "https://abox.redo.builders"', "git@gitlab.com:redo/redoapp/internal/ade/core.git"],
    "bin/corelib.py": ["https://gitlab.com/redo/redoapp/internal/ade/core.git"],
    "bin/store_core.py": ['PROJECT = "redo/redoapp/internal/ade/core"'],
    "bin/core_move.py": ["tj15/a"],
    # macOS keeps an app's permissions and its links under this id, so a new id would ask for them all again.
    "rust/app/bundle.sh": ["com.tj.agent-box"],
}


def shipped():
    files = subprocess.run(["git", "-C", str(ROOT), "ls-files", "-co", "--exclude-standard"], capture_output=True, text=True, check=True).stdout
    for name in files.splitlines():
        if SKIP.search(name) or not (ROOT / name).is_file():
            continue
        try:
            text = (ROOT / name).read_text()
        except UnicodeDecodeError:
            continue
        yield name, text.split("#[cfg(test)]")[0] if name.endswith(".rs") else text


class NoPersonal(unittest.TestCase):
    def test_nothing_personal_ships(self):
        found, unused = [], {(f, t) for f, texts in ALLOWED.items() for t in texts or []}
        for name, text in shipped():
            if ALLOWED.get(name, []) is None:
                continue
            for allowed in ALLOWED.get(name, []):
                if allowed in text:
                    unused.discard((name, allowed))
                    text = text.replace(allowed, "")
            found += [f"{name}:{n}: {line.strip()[:140]}" for n, line in enumerate(text.splitlines(), 1) if PERSONAL.search(line)]
        self.assertEqual(found, [], "these belong in the person's settings:\n" + "\n".join(found))
        self.assertEqual(unused, set(), "nothing needs these entries of ALLOWED any more")


if __name__ == "__main__":
    unittest.main()
