use agent_box_protocol::{encode, Event, ServerMessage};
use base64::Engine;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use std::io::{Read, Write};
use std::sync::mpsc::Sender;

pub struct Term {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
    session: String,
}

/** A pty running `tmux attach` to `session`; output streams to `tx` as `TermOutput`. */
pub fn open(term_id: u64, session: &str, cols: u16, rows: u16, tx: Sender<String>) -> anyhow::Result<Term> {
    if session.starts_with("sh-") {
        crate::util::shell_options(session);
    }
    // tmux's default ("external") drops a program's own OSC 52 copy (Claude Code's "c to copy"): set once.
    static CLIPBOARD: std::sync::Once = std::sync::Once::new();
    CLIPBOARD.call_once(|| {
        crate::util::run("tmux", &["set-option", "-s", "set-clipboard", "on"], &[], None, crate::util::tmux_wait());
    });
    let pair = native_pty_system().openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })?;
    let mut cmd = CommandBuilder::new("tmux");
    let target = format!("={session}");
    // A chat's own screen shows in the app without tmux's status line; chain it with attach to avoid an extra spawn.
    if session.starts_with("chat-") {
        cmd.args(["set-option", "-t", &format!("{target}:"), "status", "off", ";", "attach", "-t", &target]);
    } else {
        cmd.args(["attach", "-t", &target]);
    }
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
                    if tx.send(encode(&ServerMessage::Event(Event::TermOutput { term_id, data }))).is_err() {
                        break;
                    }
                }
            }
        }
        let _ = tx.send(encode(&ServerMessage::Event(Event::TermExit { term_id })));
    });
    Ok(Term { master: pair.master, writer, child, session: session.to_string() })
}

impl Term {
    /** A terminal whose input is only written down. */
    #[cfg(test)]
    pub fn recording(typed: std::sync::Arc<std::sync::Mutex<Vec<u8>>>) -> Term {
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
        Term { master: pair.master, writer: Box::new(Pen(typed)), child, session: "sh-test".into() }
    }

    pub fn is_chat(&self) -> bool {
        self.session.starts_with("chat-")
    }

    pub fn input(&mut self, data: &str) -> std::io::Result<()> {
        self.writer.write_all(data.as_bytes())?;
        self.writer.flush()
    }

    pub fn resize(&self, cols: u16, rows: u16) -> anyhow::Result<()> {
        self.master.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
    }

    pub fn close(self) {}
}

impl Drop for Term {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Attaching sized a chat's window to the app's view; give it back the size its agent started at
        // (resize-window pins the size, so unpin it for the next attach).
        if self.session.starts_with("chat-") {
            let target = format!("={}:", self.session);
            let (cols, rows) = (crate::config::count("chat_tmux_cols", 220).to_string(), crate::config::count("chat_tmux_rows", 60).to_string());
            crate::util::run("tmux", &["resize-window", "-t", &target, "-x", &cols, "-y", &rows], &[], None, crate::util::tmux_wait());
            crate::util::run("tmux", &["set-option", "-wu", "-t", &target, "window-size"], &[], None, crate::util::tmux_wait());
        }
    }
}
