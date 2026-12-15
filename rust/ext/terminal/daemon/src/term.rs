/*! One app's view of a tmux session: a PTY running `tmux attach`. */

use crate::tmux::{shell_options, Tmux};
use abox_ext_daemon::Conn;
use base64::Engine;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use serde_json::json;
use std::io::{Read, Write};
use std::sync::Mutex;

pub struct Term {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
    session: String,
    term_id: u64,
    tty: Option<String>,
    tmux: Tmux,
}

/** A tmux client this daemon attached (any connection's): `sizes` is false while it has tmux's
`ignore-size` flag, so another app's view of the same session doesn't shrink the window under it. */
struct Client {
    term_id: u64,
    session: String,
    tty: String,
    sizes: bool,
}

static CLIENTS: Mutex<Vec<Client>> = Mutex::new(Vec::new());

/** Client flags (`attach -f`, `refresh-client -f`) need tmux 3.2. */
fn client_flags(tmux: &Tmux) -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| {
        let v = tmux.run(&["-V"]).stdout;
        let num: String = v.split_whitespace().nth(1).unwrap_or("").trim_start_matches("next-").chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
        let mut parts = num.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
        match (parts.next(), parts.next()) {
            (Some(major), minor) if major > 0 => (major, minor.unwrap_or(0)) >= (3, 2),
            _ => !v.is_empty(),
        }
    })
}

fn set_ignore_size(tmux: &Tmux, tty: &str, on: bool) -> bool {
    let flag = if on { "ignore-size" } else { "!ignore-size" };
    tmux.run(&["refresh-client", "-t", tty, "-f", flag]).ok
}

/** A pty running `tmux attach` to `session`; its output goes to the app as `term_output`. */
pub fn open(term_id: u64, session: &str, cols: u16, rows: u16, conn: Conn, tmux: Tmux) -> Result<Term, Box<dyn std::error::Error>> {
    // `attach` below doesn't go through the daemon's own `run`, which refuses this too: without its TMUX_TMPDIR folder tmux
    // falls back to the person's own server, and what is typed here would land in their real sessions.
    if let Some(dir) = std::env::var_os("TMUX_TMPDIR").filter(|d| !d.is_empty() && !std::path::Path::new(d).is_dir()) {
        return Err(format!("no tmux folder {}", dir.to_string_lossy()).into());
    }
    if session.starts_with("sh-") {
        shell_options(&tmux, session);
    }
    // tmux's default ("external") drops a program's own OSC 52 copy (Claude Code's "c to copy"): set once.
    static CLIPBOARD: std::sync::Once = std::sync::Once::new();
    CLIPBOARD.call_once(|| {
        tmux.run(&["set-option", "-s", "set-clipboard", "on"]);
    });
    let pair = native_pty_system().openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })?;
    let tty = pair.master.tty_name().map(|p| p.to_string_lossy().into_owned()).filter(|_| client_flags(&tmux));
    // Another app already shows this session (a second a.box, a test instance): this view joins without
    // resizing the window until its app claims it (`claim`).
    let joins = tty.is_some() && CLIENTS.lock().unwrap().iter().any(|c| c.session == session);
    let mut cmd = CommandBuilder::new("tmux");
    let target = format!("={session}");
    let mut attach = vec!["attach"];
    if joins {
        attach.extend(["-f", "ignore-size"]);
    }
    attach.extend(["-t", &target]);
    // A chat's own screen shows in the app without tmux's status line; chain it with attach to avoid an extra spawn.
    if session.starts_with("chat-") {
        cmd.args(["set-option", "-t", &format!("{target}:"), "status", "off", ";"]);
    }
    cmd.args(&attach);
    cmd.env("TERM", "xterm-256color");
    cmd.env_remove("TMUX");
    let child = pair.slave.spawn_command(cmd)?;
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader()?;
    let writer = pair.master.take_writer()?;
    std::thread::spawn(move || {
        let mut buf = [0u8; 16384];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let data = base64::engine::general_purpose::STANDARD.encode(&buf[..n]);
                    if !conn.push("term_output", json!({"term_id": term_id, "data": data})) {
                        break;
                    }
                }
            }
        }
        conn.push("term_exit", json!({"term_id": term_id}));
    });
    if let Some(tty) = &tty {
        CLIENTS.lock().unwrap().push(Client { term_id, session: session.to_string(), tty: tty.clone(), sizes: !joins });
    }
    Ok(Term { master: pair.master, writer, child, session: session.to_string(), term_id, tty, tmux })
}

impl Term {
    /** A terminal whose input is only written down. */
    #[cfg(test)]
    pub fn recording(typed: std::sync::Arc<std::sync::Mutex<Vec<u8>>>, tmux: Tmux) -> Term {
        struct Pen(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl Write for Pen {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let pair = native_pty_system().openpty(PtySize { rows: 2, cols: 2, pixel_width: 0, pixel_height: 0 }).unwrap();
        let child = pair.slave.spawn_command(CommandBuilder::new("cat")).unwrap();
        Term { master: pair.master, writer: Box::new(Pen(typed)), child, session: "sh-test".into(), term_id: 0, tty: None, tmux }
    }

    #[cfg(test)]
    pub fn pid(&self) -> Option<u32> {
        self.child.process_id()
    }

    pub fn is_chat(&self) -> bool {
        self.session.starts_with("chat-")
    }

    pub fn input(&mut self, data: &str) -> std::io::Result<()> {
        self.writer.write_all(data.as_bytes())?;
        self.writer.flush()
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        self.master.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }).map_err(|e| e.to_string())
    }

    /** The view the user is looking at sizes its session's window: this daemon's other clients of the
    session stop sizing it (tmux would otherwise follow whichever client attached or typed last). */
    pub fn claim(&self) {
        let Some(tty) = &self.tty else { return };
        let (others, mine) = {
            let clients = CLIENTS.lock().unwrap();
            let others: Vec<String> = clients.iter().filter(|c| c.session == self.session && c.term_id != self.term_id && c.sizes).map(|c| c.tty.clone()).collect();
            (others, clients.iter().any(|c| c.term_id == self.term_id && c.sizes))
        };
        let quieted: Vec<String> = others.into_iter().filter(|t| set_ignore_size(&self.tmux, t, true)).collect();
        // Right after the attach, tmux may not know the client yet.
        let sized = mine || (0..10).any(|i| {
            if i > 0 {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            set_ignore_size(&self.tmux, tty, false)
        });
        let mut clients = CLIENTS.lock().unwrap();
        for c in clients.iter_mut() {
            if quieted.contains(&c.tty) {
                c.sizes = false;
            } else if c.term_id == self.term_id {
                c.sizes = sized;
            }
        }
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // The view that sized the window went away: the session's other views size it again.
        let rest: Vec<String> = {
            let mut clients = CLIENTS.lock().unwrap();
            let sized = clients.iter().any(|c| c.term_id == self.term_id && c.sizes);
            clients.retain(|c| c.term_id != self.term_id);
            let rest = clients.iter_mut().filter(|c| sized && c.session == self.session && !c.sizes);
            rest.map(|c| {
                c.sizes = true;
                c.tty.clone()
            })
            .collect()
        };
        for tty in rest {
            set_ignore_size(&self.tmux, &tty, false);
        }
        // Attaching sized a chat's window to the app's view; give it back the size its agent started at
        // (resize-window pins the size, so unpin it for the next attach).
        if self.session.starts_with("chat-") {
            let target = format!("={}:", self.session);
            let (cols, rows) = (self.tmux.count("chat_tmux_cols", 220).to_string(), self.tmux.count("chat_tmux_rows", 60).to_string());
            self.tmux.run(&["resize-window", "-t", &target, "-x", &cols, "-y", &rows]);
            self.tmux.run(&["set-option", "-wu", "-t", &target, "window-size"]);
        }
    }
}
