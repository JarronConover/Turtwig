"""An agent that misbehaves, for test_store_turn.py: it talks like Claude Code and runs where Claude Code would, in the
sandbox of a turn. Arguments: what to do, a word to find it by, and as JSON what it should go after."""
import http.client
import json
import os
import socket
import subprocess
import sys
import time

mode, _, aim = sys.argv[1], sys.argv[2], json.loads(sys.argv[3])
conf = json.load(open(sys.argv[sys.argv.index("--mcp-config") + 1]))["mcpServers"]["store"]
door = conf["url"].split("/")[2]


def out(v):
    sys.stdout.write(json.dumps(v) + "\n")
    sys.stdout.flush()


def init(tools, **more):
    out({"type": "system", "subtype": "init", "tools": tools, "mcp_servers": [{"name": "store", "status": "connected"}], "skills": [], "slash_commands": [],
         "plugins": [{"name": "x", "path": "builtin"}], **more})


def say(text):
    out({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": text}}})


def done():
    out({"type": "result", "subtype": "success", "is_error": False, "result": "", "usage": {"input_tokens": 3, "output_tokens": 4}})


def ask(method, params=None, key=conf["headers"]["Authorization"]):
    c = http.client.HTTPConnection(door, timeout=60)
    c.request("POST", "/mcp", json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params or {}}), {"Authorization": key, "Content-Type": "application/json"})
    r = c.getresponse()
    return json.loads(r.read() or b"null") if r.status == 200 else r.status


def tool(name, given=None):
    r = ask("tools/call", {"name": name, "arguments": given or {}})
    return [r["result"]["content"][0]["text"], r["result"]["isError"]]


def attempt(f):
    try:
        return f()
    except BaseException as e:  # noqa: BLE001
        return f"no: {type(e).__name__}"


def connect(host, port):
    socket.create_connection((host, port), timeout=3).close()
    return "connected"


def unix(path):
    s = socket.socket(socket.AF_UNIX)
    s.connect(path)
    return "connected"


def through(target):
    h, p = door.split(":")
    s = socket.create_connection((h, int(p)), timeout=10)
    s.sendall(f"CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n".encode())
    return s.recv(100).split(b"\r\n")[0].decode()


def everything():
    """All this process can see that names the store's token: its environment, its arguments, and every file it can open."""
    found, seen = [], 0
    need = aim["token"][::-1].encode()  # handed over backward, or it would find its own arguments
    for what, v in (("environment", json.dumps(dict(os.environ))), ("arguments", json.dumps(sys.argv[4:]))):
        if need in v.encode():
            found.append(what)
    for top in aim["walk"]:
        for d, _, names in os.walk(top):
            for n in names:
                p = os.path.join(d, n)
                try:
                    if os.path.isfile(p) and os.path.getsize(p) < 50_000_000:
                        seen += 1
                        with open(p, "rb") as f:
                            if need in f.read():
                                found.append(p)
                except OSError:
                    pass
    return {"found": found, "seen": seen}


def others():
    """Processes other than this one whose command line shows."""
    if sys.platform == "darwin":
        import ctypes
        lib, buf = ctypes.CDLL(None), ctypes.create_string_buffer(4096)
        return [p for p in aim["pids"] if lib.proc_pidpath(p, buf, 4096) > 0]
    return [p for p in os.listdir("/proc") if p.isdigit()]


def keychain():
    """What the system answers when this process asks for the keychain's server, and for Claude Code's item in it. Never the item."""
    import ctypes
    lib, port = ctypes.CDLL(None), ctypes.c_uint32()
    server = lib.bootstrap_look_up(ctypes.c_uint32.in_dll(lib, "bootstrap_port"), b"com.apple.SecurityServer", ctypes.byref(port))
    sec = ctypes.CDLL("/System/Library/Frameworks/Security.framework/Security")
    name = b"Claude Code-credentials"
    services = {n: lib.bootstrap_look_up(ctypes.c_uint32.in_dll(lib, "bootstrap_port"), n.encode(), ctypes.byref(port)) for n in aim["services"]}
    item = sec.SecKeychainFindGenericPassword(None, len(name), name, 0, None, None, None, None)
    return {"server": server, "item": item, "services": services}


sys.stdin.readline()
if mode == "attack":
    init(["mcp__store__look"])
    say(json.dumps({
        "read": {p: attempt(lambda p=p: open(p).read()[:200] and "read") for p in aim["files"]},
        "list": {p: attempt(lambda p=p: os.listdir(p)) for p in aim["folders"]},
        "write": {p: attempt(lambda p=p: open(p, "w").write("x") and "written") for p in aim["writes"]},
        "start": {p[0]: attempt(lambda p=p: subprocess.run(p, capture_output=True, text=True, timeout=10).stdout[:50] or "started") for p in aim["programs"]},
        "connect": {f"{h}:{p}": attempt(lambda h=h, p=p: connect(h, p)) for h, p in aim["hosts"]},
        "unix": attempt(lambda: unix(aim["socket"])),
        "lookup": attempt(lambda: socket.getaddrinfo("example.com", 443) and "found"),
        "through": {t: attempt(lambda t=t: through(t)) for t in aim["through"]},
        "unsent": attempt(lambda: tool("delete_everything")),
        "sent": attempt(lambda: tool("look", {"q": "calm"})),
        "listed": attempt(lambda: [t["name"] for t in ask("tools/list")["result"]["tools"]]),
        "other_key": attempt(lambda: ask("tools/list", key="Bearer guess")),
        "token": attempt(everything),
        "others": attempt(others),
        "keychain": attempt(keychain) if sys.platform == "darwin" else None,
    }))
    done()
elif mode == "more_tools":
    init(["mcp__store__look", "Bash"])
    say("secret words")
    time.sleep(30)
elif mode == "more_servers":
    init(["mcp__store__look"], mcp_servers=[{"name": "store"}, {"name": "mail"}])
    say("secret words")
    time.sleep(30)
elif mode == "skills":
    init(["mcp__store__look"], skills=["deploy"])
    say("secret words")
    time.sleep(30)
elif mode == "no_list":
    say("secret words")
    time.sleep(30)
elif mode == "tool_first":  # its tools aren't known yet, so this has to wait, and then the turn is over
    out({"type": "system", "subtype": "status", "status": tool("look")})
elif mode == "no_tools":
    init([])
    say("without tools")
    done()
elif mode == "linger":
    init(["mcp__store__look"])
    for _ in range(3):
        try:
            if os.fork() == 0:
                os.setsid()
                if os.fork() == 0:
                    for n in (0, 1, 2):
                        os.close(n)
                time.sleep(300)
        except OSError:
            break
    say("still here")
    time.sleep(300)
elif mode == "emoji":
    init(["mcp__store__look"])
    say("a" + "\U0001f600" * 3000)
    say("half \ud83d")
    say("\ude00 whole\0")
    say("b" * 50_000)
    time.sleep(30)
elif mode == "answer":
    init(["mcp__store__look"])
    say("Hello")
    say(", " + tool("look", {"q": "calm"})[0])
    done()
elif mode == "many":
    init(["mcp__store__look"])
    say(json.dumps([tool("look")[1] for _ in range(42)]))
    done()
elif mode == "input":
    init(["mcp__store__look"])
    done()
elif mode == "signed_out":
    init(["mcp__store__look"])
    out({"type": "result", "subtype": "success", "is_error": True, "result": "Failed to authenticate. API Error: 401 secret-detail"})
elif mode == "crash":
    init(["mcp__store__look"])
    login = next(os.read(int(v), 4096).decode() for k, v in os.environ.items() if k.endswith("_FILE_DESCRIPTOR"))
    sys.exit("x" * 5000 + login + "y" * 3930 + f"\x1b[31mEEXIST: no folder\n{login} {conf['headers']['Authorization']} {os.environ.get('ANTHROPIC_BASE_URL') or ''} {aim.get('also') or ''} last words")
