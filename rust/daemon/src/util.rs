use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/** $HOME, else the user's home from the password database. */
pub fn home() -> PathBuf {
    if let Some(h) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        return PathBuf::from(h);
    }
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if !pw.is_null() && !(*pw).pw_dir.is_null() {
            return PathBuf::from(std::ffi::CStr::from_ptr((*pw).pw_dir).to_string_lossy().into_owned());
        }
    }
    PathBuf::from("/")
}

pub fn agent_home() -> PathBuf {
    if let Some(h) = std::env::var_os("AGENT_BOX_HOME").filter(|h| !h.is_empty()) {
        return PathBuf::from(h);
    }
    home().join(".agent-box")
}

pub fn socket_path() -> PathBuf {
    agent_home().join("boxd.sock")
}

pub fn db_path() -> PathBuf {
    agent_home().join("boxd.db")
}

/** The agent-box checkout this binary was built in (rust/target/release/agent-boxd), else the option
`agent_box_dir`, else ~/agent-box. */
pub fn agent_box_dir() -> PathBuf {
    let built_in = std::env::current_exe()
        .ok()
        .and_then(|e| std::fs::canonicalize(e).ok())
        .and_then(|e| e.ancestors().nth(4).map(|p| p.to_path_buf()))
        .filter(|p| p.join("bin").join("agent-env").exists());
    built_in.unwrap_or_else(|| {
        let set = crate::config::text("agent_box_dir", "~/agent-box");
        match set.strip_prefix("~/") {
            Some(rest) => home().join(rest),
            None => PathBuf::from(set),
        }
    })
}

/** How long a tmux or ps call may take (`tmux_timeout_secs`). */
pub fn tmux_secs() -> u64 {
    crate::config::num("tmux_timeout_secs", 5.).max(1.) as u64
}

pub fn tmux_wait() -> Duration {
    Duration::from_secs(tmux_secs())
}

pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

pub fn mtime(path: &Path) -> Option<f64> {
    let m = std::fs::metadata(path).ok()?.modified().ok()?;
    m.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs_f64())
}

pub fn realpath(path: &str) -> String {
    std::fs::canonicalize(path).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| path.to_string())
}

/** Claude Code's project folder name for a directory: every non-alphanumeric char becomes '-'. */
pub fn slug(path: &str) -> String {
    path.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/** A chat's session file. Claude Code keys it by the resolved folder (the checkout may be a link). */
pub fn transcript_path(dir: &str, chat_id: &str) -> PathBuf {
    let at = |d: &str| home().join(".claude").join("projects").join(slug(d)).join(format!("{chat_id}.jsonl"));
    let resolved = at(&realpath(dir));
    if resolved.exists() { resolved } else if at(dir).exists() { at(dir) } else { resolved }
}

pub struct Output {
    pub ok: bool,
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn message(&self) -> String {
        let s = format!("{}\n{}", self.stderr.trim(), self.stdout.trim());
        s.trim().to_string()
    }
}

/** Run a command, killing it after `timeout`. */
pub fn run(cmd: &str, args: &[&str], envs: &[(&str, &str)], cwd: Option<&str>, timeout: Duration) -> Output {
    run_with(cmd, args, envs, &[], cwd, None, timeout)
}

/** `run`, also dropping env vars that start with any of `unset`, and feeding `input` on stdin. */
pub fn run_with(cmd: &str, args: &[&str], envs: &[(&str, &str)], unset: &[&str], cwd: Option<&str>,
                input: Option<&str>, timeout: Duration) -> Output {
    // Without its TMUX_TMPDIR folder tmux falls back to the person's own server: a test daemon that outlived its folder
    // would list, type into and end their real sessions.
    if cmd == "tmux" {
        if let Some(dir) = std::env::var_os("TMUX_TMPDIR").filter(|d| !d.is_empty() && !std::path::Path::new(d).is_dir()) {
            return Output { ok: false, code: -1, stdout: String::new(), stderr: format!("no tmux folder {}", dir.to_string_lossy()) };
        }
    }
    let mut c = Command::new(cmd);
    let stdin = if input.is_some() { Stdio::piped() } else { Stdio::null() };
    c.args(args).stdin(stdin).stdout(Stdio::piped()).stderr(Stdio::piped());
    for (k, _) in std::env::vars() {
        if unset.iter().any(|p| k.starts_with(p)) {
            c.env_remove(k);
        }
    }
    for (k, v) in envs {
        c.env(k, v);
    }
    if let Some(d) = cwd {
        c.current_dir(d);
    }
    // Its own process group, so running out of time ends what it started too (a grep under a shell).
    std::os::unix::process::CommandExt::process_group(&mut c, 0);
    let mut child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => return Output { ok: false, code: 127, stdout: String::new(), stderr: format!("{cmd}: {e}") },
    };
    if let (Some(text), Some(mut w)) = (input, child.stdin.take()) {
        use std::io::Write;
        let text = text.to_string();
        std::thread::spawn(move || {
            let _ = w.write_all(text.as_bytes());
        });
    }
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let t_out = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(o) = out.as_mut() {
            let _ = o.read_to_string(&mut s);
        }
        s
    });
    let t_err = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = err.as_mut() {
            let _ = e.read_to_string(&mut s);
        }
        s
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                // SAFETY: a signal to the group made above; its leader hasn't been waited for, so the id is still its.
                unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
                let _ = child.wait();
                break None;
            }
        }
    };
    let stdout = t_out.join().unwrap_or_default();
    let mut stderr = t_err.join().unwrap_or_default();
    if status.is_none() {
        stderr.push_str(&format!("\n{cmd} timed out"));
    }
    let code = status.and_then(|s| s.code()).unwrap_or(if status.is_none() { 124 } else { 1 });
    Output { ok: status.map(|s| s.success()).unwrap_or(false), code, stdout, stderr }
}

pub fn tmux_sessions() -> std::collections::HashSet<String> {
    let o = run("tmux", &["ls", "-F", "#S"], &[], None, tmux_wait());
    o.stdout.lines().map(|l| l.to_string()).collect()
}

/** A chat's tmux session: `tmux_prefix` and the id's first `tmux_id_chars` (bin/chat names them the same). */
pub fn chat_session(chat_id: &str) -> String {
    let n = crate::config::count("tmux_id_chars", 8);
    let mut end = chat_id.len().min(n);
    while !chat_id.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{}", crate::config::text("tmux_prefix", "chat-"), &chat_id[..end])
}

/** The last `lines` lines of a file (reading at most its last 8MB). */
pub fn tail(path: &Path, lines: usize) -> String {
    use std::io::{Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else { return String::new() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let _ = f.seek(SeekFrom::Start(len.saturating_sub(8 << 20)));
    let mut buf = Vec::new();
    let _ = f.read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf);
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

/** Start a program in its own session, detached from this process; it outlives the daemon. */
pub fn spawn_detached(program: &Path, args: &[&str]) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn().map(|_| ())
}
