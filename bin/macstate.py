"""macstate: whether TJ's Mac is reachable from the box, kept in boxd.db's factory_meta.

bin/mac-watch probes the Mac every minute and writes the state here; factory-ingest, factory-worker
and watchdogs read it so Mac-hosted work waits ("Waiting for the Mac") instead of being marked dead,
failed or retried while the laptop is closed.

Keys in factory_meta: mac_online ("1"/"0"), mac_offline_since, mac_online_since, mac_probe_at,
mac_probe_fails, mac_probe_error. A missing mac_online means "never probed": treated as online.
"""
import os
import re
import socket
import sqlite3
import subprocess
import time
from pathlib import Path

BIN_DIR = Path(__file__).resolve().parent
WAITING = "Waiting for the Mac"
# Simulate an outage (or a return) without touching the bridge: write "offline" or "online" here.
OVERRIDE_FILE = Path.home() / ".local/state/agent-box/mac-probe-override"
TERMINAL_PHASES = ("done", "deployed", "shipped")
BRIDGE_DOWN_RE = re.compile(r"timed out waiting for a\.box bridge|host_exec to 'mac'", re.I)
MAC_TEXT_RE = re.compile(r"\b(mac|macos|macbook|mac-slot|mac build|abx mac)\b", re.I)


def agent_home():
    return Path(os.environ.get("AGENT_BOX_HOME") or Path.home() / ".agent-box")


def db_path():
    return agent_home() / "boxd.db"


def on_mac():
    import platform
    return platform.system() == "Darwin"


def _connect(readonly=True):
    p = db_path()
    if readonly:
        return sqlite3.connect(f"file:{p}?mode=ro", uri=True, timeout=5)
    conn = sqlite3.connect(str(p), timeout=10)
    conn.execute("CREATE TABLE IF NOT EXISTS factory_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)")
    return conn


def read():
    """{online: True|False|None, offline_since, online_since, probe_at, fails, error}."""
    out = {"online": None, "offline_since": None, "online_since": None, "probe_at": None, "fails": 0, "error": None}
    if on_mac():
        out["online"] = True
        return out
    try:
        conn = _connect()
        try:
            rows = dict(conn.execute("SELECT key, value FROM factory_meta WHERE key LIKE 'mac_%'").fetchall())
        finally:
            conn.close()
    except sqlite3.Error:
        return out
    if rows.get("mac_online") in ("0", "1"):
        out["online"] = rows["mac_online"] == "1"
    for k, key in (("offline_since", "mac_offline_since"), ("online_since", "mac_online_since"), ("probe_at", "mac_probe_at")):
        try:
            out[k] = float(rows.get(key) or "") or None
        except ValueError:
            pass
    try:
        out["fails"] = int(rows.get("mac_probe_fails") or 0)
    except ValueError:
        pass
    out["error"] = rows.get("mac_probe_error") or None
    return out


def write(**kv):
    """Set mac_<key> values (None clears to "")."""
    conn = _connect(readonly=False)
    try:
        with conn:
            for k, v in kv.items():
                if isinstance(v, bool):
                    v = "1" if v else "0"
                conn.execute(
                    "INSERT INTO factory_meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    (f"mac_{k}", "" if v is None else str(v)),
                )
    finally:
        conn.close()


def offline():
    """True only once mac-watch has debounced the Mac to offline."""
    return read()["online"] is False


def override():
    v = (os.environ.get("MAC_PROBE_FORCE") or "").strip().lower()
    if not v:
        try:
            v = OVERRIDE_FILE.read_text().strip().lower()
        except OSError:
            v = ""
    return v if v in ("online", "offline") else None


def probe(timeout_secs=8):
    """(reachable, error): one cheap `true` on the Mac through the a.box bridge."""
    forced = override()
    if forced:
        src = "MAC_PROBE_FORCE" if os.environ.get("MAC_PROBE_FORCE") else str(OVERRIDE_FILE)
        return forced == "online", None if forced == "online" else f"simulated offline ({src})"
    try:
        r = subprocess.run([str(BIN_DIR / "host-exec"), "run", "--host", "mac", "--timeout", str(timeout_secs), "true"],
                           capture_output=True, text=True, timeout=timeout_secs + 12)
    except subprocess.TimeoutExpired:
        return False, f"probe timed out after {timeout_secs + 12}s"
    except OSError as e:
        return False, str(e)
    if r.returncode == 0:
        return True, None
    return False, ((r.stderr or r.stdout or "").strip().splitlines() or [f"rc={r.returncode}"])[-1][:200]


def local_host_tags():
    """Every name a claim made on this machine can carry: workers tag claims with $AGENT_HOST when set
    (box services set it to "box") and the hostname otherwise."""
    tags = {socket.gethostname().split(".")[0]}
    if os.environ.get("AGENT_HOST"):
        tags.add(os.environ["AGENT_HOST"])
    tags.add("mac" if on_mac() else "box")
    return tags


def claim_is_remote(owner):
    """A `pid:N@host` claim from another host (the Mac): the box can't judge whether it's alive."""
    owner = (owner or "").strip()
    rest = owner.split(":", 1)[1] if ":" in owner else owner
    if "@" not in rest:
        return False
    return rest.split("@", 1)[1].split(".")[0] not in local_host_tags()


def leg_needs_mac(leg):
    """True when a leg's next step runs on, or waits for, the Mac: a Mac-hosted claim or worktree, or its
    detail/worker naming the Mac. Done legs never do."""
    if not isinstance(leg, dict) or (leg.get("phase") or "") in TERMINAL_PHASES:
        return False
    detail = leg.get("detail") or ""
    if detail.startswith(WAITING):
        return True
    if claim_is_remote(leg.get("claim_owner")):
        return True
    wt = leg.get("worktree_path") or ""
    if wt.startswith(("/Users/", "/private/")):
        return True
    return bool(MAC_TEXT_RE.search(detail) or MAC_TEXT_RE.search(leg.get("worker") or ""))


def failure_is_mac(*texts):
    """True when the Mac is offline and the failure text points at it (bridge timeouts, Mac steps)."""
    if not offline():
        return False
    return any(t and (BRIDGE_DOWN_RE.search(t) or MAC_TEXT_RE.search(t)) for t in texts)


def describe(st=None):
    st = st or read()
    if st["online"] is None:
        return "Mac: not probed yet"
    if st["online"]:
        return "Mac: online" + (f" since {time.strftime('%H:%M', time.localtime(st['online_since']))}" if st["online_since"] else "")
    since = st["offline_since"]
    return "Mac: offline" + (f" since {time.strftime('%H:%M', time.localtime(since))}" if since else "") + \
        (f" ({st['error']})" if st["error"] else "")
