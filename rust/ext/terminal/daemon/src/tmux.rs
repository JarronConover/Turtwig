/*! The tmux sessions terminals attach to: a folder's shells (`sh-*`), and what is asked of any session. */

use abox_ext_daemon::{Host, Output};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone)]
pub struct Tmux {
    pub host: Arc<dyn Host>,
}

impl Tmux {
    /** How long a tmux call may take (option `tmux_timeout_secs`). */
    fn wait(&self) -> Duration {
        Duration::from_secs(self.host.option("tmux_timeout_secs").and_then(|v| v.as_f64()).unwrap_or(5.).max(1.) as u64)
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.host.run("tmux", args, self.wait())
    }

    pub fn count(&self, key: &str, default: usize) -> usize {
        self.host.option(key).and_then(|v| v.as_f64()).unwrap_or(default as f64).max(0.) as usize
    }
}

fn realpath(path: &str) -> String {
    std::fs::canonicalize(path).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| path.to_string())
}

fn shell_base(path: &str) -> String {
    format!("sh-{}", &sha1_smol::Sha1::from(realpath(path).as_bytes()).digest().to_string()[..10])
}

/** Terminal shells: `[{session, name (the extra shell's, null for the first), cwd, attached, created, command}]`,
of one folder with `cwd`. */
pub fn shell_sessions(tmux: &Tmux, cwd: Option<&str>) -> Vec<Value> {
    let fmt = "#{session_name}\t#{session_attached}\t#{session_created}\t#{pane_current_path}\t#{pane_current_command}";
    let base = cwd.map(shell_base);
    tmux.run(&["ls", "-F", fmt])
        .stdout
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            let session = *f.first()?;
            if !session.starts_with("sh-") {
                return None;
            }
            let name = match &base {
                Some(b) if session == b => None,
                Some(b) => Some(session.strip_prefix(&format!("{b}-"))?.to_string()),
                None => session.get(14..).map(str::to_string).filter(|s| !s.is_empty()),
            };
            Some(json!({
                "session": session, "name": name, "attached": f.get(1).is_some_and(|a| *a != "0"),
                "created": f.get(2).and_then(|c| c.parse::<f64>().ok()), "cwd": f.get(3), "command": f.get(4),
            }))
        })
        .collect()
}

/** A folder's terminal session (`sh-<sha1(realpath)[:10]>`, created on first use): its first shell, or another one `extra` names; `command` runs instead of a
login shell (and the pane stays open after it ends). */
pub fn shell_session(tmux: &Tmux, path: &str, extra: Option<&str>, command: Option<&str>) -> String {
    let real = realpath(path);
    let base = shell_base(path);
    let name = match extra.filter(|e| !e.is_empty()) {
        Some(e) => format!("{base}-{}", e.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect::<String>()),
        None => base,
    };
    if !tmux.run(&["has-session", "-t", &format!("={name}")]).ok {
        let env = tmux.host.tool("agent-env");
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "bash".into());
        let env = env.to_string_lossy();
        let mut args = vec!["new-session", "-d", "-s", &name, "-c", &real, &env];
        match command {
            Some(c) => args.extend(["sh", "-c", c]),
            None => args.extend([shell.as_str(), "-l"]),
        }
        tmux.host.run("tmux", &args, tmux.wait() * 2);
        tmux.run(&["set", "-t", &name, "status", "off"]);
        if command.is_some() {
            tmux.run(&["set", "-t", &name, "remain-on-exit", "on"]);
        }
        shell_options(tmux, &name);
    }
    name
}

/** A terminal session's tmux options from the daemon options: `terminal_mouse` (wheel scrolls tmux's
history, drag selects; the app sends mouse events when it's on) and `terminal_history_limit` (lines). */
pub fn shell_options(tmux: &Tmux, session: &str) {
    let mouse = if tmux.host.option("terminal_mouse").and_then(|v| v.as_bool()).unwrap_or(false) { "on" } else { "off" };
    tmux.run(&["set", "-t", session, "mouse", mouse]);
    if let Some(n) = tmux.host.option("terminal_history_limit").and_then(|v| v.as_u64()) {
        tmux.run(&["set", "-t", session, "history-limit", &n.to_string()]);
    }
}

/** Scrolls a session's history without tmux's mouse mode: positive lines go back (entering copy mode), negative
come forward; 0 leaves copy mode. */
pub fn scroll(tmux: &Tmux, session: &str, lines: i32) {
    let target = format!("={session}:");
    if lines == 0 {
        tmux.run(&["send-keys", "-t", &target, "-X", "cancel"]);
        return;
    }
    let n = lines.unsigned_abs().to_string();
    if lines > 0 {
        tmux.run(&["copy-mode", "-e", "-t", &target]);
        tmux.run(&["send-keys", "-t", &target, "-X", "-N", &n, "scroll-up"]);
    } else if tmux.run(&["display-message", "-p", "-t", &target, "#{pane_in_mode}"]).stdout.trim() == "1" {
        tmux.run(&["send-keys", "-t", &target, "-X", "-N", &n, "scroll-down"]);
    }
}
