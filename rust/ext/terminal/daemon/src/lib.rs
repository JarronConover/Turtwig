/*! The terminal extension's daemon half: PTYs on this machine's tmux sessions, one per view an app has open.

Requests (`ext.terminal.NAME`, or `term_NAME` as they were called when terminals were core's: the app sends those, so
either end may be older than the other), with what each takes:
- `open {session?, cwd?, cols, rows, name?, command?}`: attach to a tmux session, or to the shell of `cwd`; `name`
  picks one of the folder's shells (none: the first), and `command` runs in a new one instead of a login shell.
  Answers `{term_id, session}`.
- `input {term_id, data}`, `resize {term_id, cols, rows, claim?}` (`claim`: this view is the one being looked at, so it
  sizes the tmux window, see `Term::claim`), `close {term_id}`
- `scroll {session, lines}`: the session's history; 0 leaves it
- `list {cwd?}`: `{terms}`, the shells here; `kill {session}`: ends one

Events: `term_output {term_id, data}` (base64) and `term_exit {term_id}`. */

mod term;
mod tmux;

use abox_ext_daemon::{Conn, DaemonExt, Host, Session};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use term::Term;
use tmux::Tmux;

pub struct Terminal;

pub static EXT: Terminal = Terminal;

/** A request's name without what says whose it is. */
fn short(method: &str) -> &str {
    method.strip_prefix("term_").unwrap_or(method)
}

impl DaemonExt for Terminal {
    fn name(&self) -> &'static str {
        "terminal"
    }
    fn aliases(&self) -> &'static [&'static str] {
        &["term_open", "term_input", "term_scroll", "term_resize", "term_close", "term_list", "term_kill"]
    }
    /** What a terminal is sent: keys, the scroll that must end before them, its size and its end. */
    fn in_order(&self, method: &str) -> bool {
        matches!(short(method), "input" | "scroll" | "resize" | "close")
    }
    fn connect(&self, conn: Conn, host: Arc<dyn Host>) -> Arc<dyn Session> {
        Arc::new(Terms { conn, tmux: Tmux { host }, open: Mutex::default() })
    }
}

/** The terminals one app has open. */
struct Terms {
    conn: Conn,
    tmux: Tmux,
    open: Mutex<HashMap<u64, Term>>,
}

impl Terms {
    fn open(&self) -> MutexGuard<'_, HashMap<u64, Term>> {
        self.open.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Session for Terms {
    fn request(&self, method: &str, p: Value) -> Result<Value, String> {
        let text = |k: &str| p.get(k).and_then(Value::as_str);
        let need = |k: &str| text(k).ok_or_else(|| format!("{method} needs `{k}`"));
        let id = || p.get("term_id").and_then(Value::as_u64).ok_or_else(|| format!("{method} needs `term_id`"));
        let size = |k: &str, least: u16| p.get(k).and_then(Value::as_u64).map(|n| (n.min(u16::MAX as u64) as u16).max(least)).ok_or_else(|| format!("{method} needs `{k}`"));
        match short(method) {
            "list" => return Ok(json!({ "terms": tmux::shell_sessions(&self.tmux, text("cwd")) })),
            "scroll" => tmux::scroll(&self.tmux, need("session")?, p.get("lines").and_then(Value::as_i64).unwrap_or(0) as i32),
            "kill" => {
                let session = need("session")?;
                if session.starts_with("sh-") || session.starts_with("stack-") {
                    self.tmux.run(&["kill-session", "-t", &format!("={session}")]);
                }
            }
            "open" => {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                let (cols, rows) = (size("cols", 2)?, size("rows", 1)?);
                let session = match (text("session"), text("cwd")) {
                    (Some(s), _) => s.to_string(),
                    (None, Some(c)) => tmux::shell_session(&self.tmux, c, text("name"), text("command")),
                    (None, None) => return Err(format!("{method} needs a session or a cwd")),
                };
                let term_id = NEXT.fetch_add(1, Ordering::SeqCst);
                let t = term::open(term_id, &session, cols, rows, self.conn.clone(), self.tmux.clone()).map_err(|e| e.to_string())?;
                self.open().insert(term_id, t);
                return Ok(json!({ "term_id": term_id, "session": session }));
            }
            "input" => {
                let data = need("data")?;
                let is_chat = {
                    let mut terms = self.open();
                    let t = terms.get_mut(&id()?).ok_or("no such terminal")?;
                    t.input(data).map_err(|e| e.to_string())?;
                    t.is_chat()
                };
                // Esc / Enter / Ctrl-C in a chat's live screen can close the menu or finish a prompt: look again
                // right away so the app returns to the chat view without waiting on the 2s poll.
                if is_chat && (data == "\x1b" || data.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0x03))) {
                    let host = self.tmux.host.clone();
                    std::thread::spawn(move || {
                        for ms in [50, 150] {
                            std::thread::sleep(Duration::from_millis(ms));
                            host.refresh();
                        }
                    });
                }
            }
            "resize" => {
                let terms = self.open();
                let t = terms.get(&id()?).ok_or("no such terminal")?;
                t.resize(size("cols", 2)?, size("rows", 1)?)?;
                if p.get("claim").and_then(Value::as_bool) == Some(true) {
                    t.claim();
                }
            }
            "close" => {
                let gone = self.open().remove(&id()?);
                drop(gone);
            }
            _ => return Err(format!("the terminal extension has no request {method}")),
        }
        Ok(json!({}))
    }

    /** One still opening is let go of with the session itself, when that request is done. */
    fn closed(&self) {
        let gone = std::mem::take(&mut *self.open());
        drop(gone);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use abox_ext_daemon::Output;
    use std::path::PathBuf;

    /** A machine where every command works and says nothing. */
    #[derive(Default)]
    struct Machine {
        ran: Mutex<Vec<String>>,
        looked: AtomicU64,
    }

    impl Host for Machine {
        fn option(&self, _: &str) -> Option<Value> {
            None
        }
        fn run(&self, program: &str, args: &[&str], _: Duration) -> Output {
            self.ran.lock().unwrap().push(format!("{program} {}", args.join(" ")));
            Output { ok: true, stdout: String::new(), stderr: String::new() }
        }
        fn tool(&self, name: &str) -> PathBuf {
            name.into()
        }
        fn refresh(&self) {
            self.looked.fetch_add(1, Ordering::SeqCst);
        }
        fn publish(&self, _: &str, _: Value) {}
    }

    fn terms() -> (Arc<Machine>, Terms) {
        let host = Arc::new(Machine::default());
        (host.clone(), Terms { conn: Conn::new(|_| true), tmux: Tmux { host }, open: Mutex::default() })
    }

    /** What a daemon with `tmux_tmpdir` says when asked for a terminal, and what its tmux was called with. In a process of its
    own, because tmux goes by the environment, and with no real tmux on its PATH. */
    fn opened(name: &str, tmux_tmpdir: bool) -> (String, String) {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("abox-term-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tmux, log, folder) = (dir.join("tmux"), dir.join("log"), dir.join("folder"));
        std::fs::write(&tmux, format!("#!/bin/sh\necho \"$@\" >> '{}'\n", log.display())).unwrap();
        std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o755)).unwrap();
        if tmux_tmpdir {
            std::fs::create_dir_all(&folder).unwrap();
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::open_one", "--ignored", "--nocapture"])
            .env("PATH", &dir).env("TMUX_TMPDIR", &folder).output().unwrap();
        let ran = std::fs::read_to_string(&log).unwrap_or_default();
        std::fs::remove_dir_all(&dir).unwrap();
        (String::from_utf8_lossy(&out.stdout).into_owned(), ran)
    }

    #[test]
    #[ignore = "opened() runs it, in a process of its own"]
    fn open_one() {
        let (_, t) = terms();
        println!("said {:?}", t.request("open", json!({"session": "chat-x", "cols": 80, "rows": 24})).map(|_| ()));
        std::thread::sleep(Duration::from_millis(500));
    }

    #[test]
    fn without_its_tmux_folder_it_attaches_to_nothing() {
        let (said, ran) = opened("gone", false);
        assert!(said.contains("said Err(\"no tmux folder"), "{said}");
        assert_eq!(ran, "", "tmux would have used the person's own server");
        let (said, ran) = opened("there", true);
        assert!(said.contains("said Ok"), "{said}");
        assert!(ran.contains("attach -t =chat-x"), "{ran}");
    }

    #[test]
    fn old_and_new_names_reach_the_same_terminal() {
        let (host, t) = terms();
        let typed = Arc::new(Mutex::new(vec![]));
        t.open().insert(7, Term::recording(typed.clone(), t.tmux.clone()));
        t.request("term_input", json!({"term_id": 7, "data": "ls"})).unwrap();
        t.request("input", json!({"term_id": 7, "data": "\r"})).unwrap();
        assert_eq!(*typed.lock().unwrap(), b"ls\r");
        assert_eq!(t.request("input", json!({"term_id": 8, "data": "x"})), Err("no such terminal".into()));
        assert!(t.request("term_open", json!({"cols": 80, "rows": 24})).unwrap_err().contains("needs a session or a cwd"));
        assert!(t.request("term_jump", json!({})).is_err());
        t.request("term_scroll", json!({"session": "sh-1", "lines": 3})).unwrap();
        assert!(host.ran.lock().unwrap().iter().any(|c| c.ends_with("-X -N 3 scroll-up")));
    }

    #[test]
    fn only_what_is_typed_waits_its_turn() {
        for m in ["term_input", "input", "term_scroll", "resize", "close"] {
            assert!(EXT.in_order(m), "{m}");
        }
        // Opening can take seconds (tmux starting a shell): keys for another terminal don't wait for it.
        for m in ["term_open", "open", "term_list", "kill"] {
            assert!(!EXT.in_order(m), "{m}");
        }
    }

    /** Only a folder's shells are ended, never a chat's session. */
    #[test]
    fn kill_leaves_chats_alone() {
        let (host, t) = terms();
        t.request("term_kill", json!({"session": "chat-1234"})).unwrap();
        assert!(host.ran.lock().unwrap().is_empty());
        t.request("term_kill", json!({"session": "sh-1234"})).unwrap();
        assert_eq!(*host.ran.lock().unwrap(), ["tmux kill-session -t =sh-1234"]);
    }

    #[test]
    fn a_closed_connection_ends_its_programs() {
        let (_, t) = terms();
        let term = Term::recording(Arc::default(), t.tmux.clone());
        let pid = term.pid().unwrap();
        t.open().insert(1, term);
        assert!(std::path::Path::new("/proc").join(pid.to_string()).exists() || cfg!(not(target_os = "linux")));
        t.closed();
        assert!(t.open().is_empty());
        assert!(!std::path::Path::new("/proc").join(pid.to_string()).exists());
    }
}
