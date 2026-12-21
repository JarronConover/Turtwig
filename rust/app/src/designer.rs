/*! The designer: an agent in the settings folder that redesigns the app live, each saved edit reloading the window. It is
the agent the person connected (agent.rs); none is started by itself. Claude Code runs as one long stream-json process
and keeps its own conversations. Codex (codex.rs) runs once per message. Any other command speaks Claude Code's
stream-json on stdio. The last two have their conversations kept here, so the panel and its history read them all alike. */

use crate::agent::Agent;
use crate::{codex, settings};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Stdio};

pub const CHAT_ID: &str = "designer";

const PROMPT: &str = "You are the live designer for the Turtwig app. The user is watching the app while you work: every save of settings.jsonc (in the current folder) reloads the window and animates the change. Before your first change, read SETTINGS.md here; it documents every setting and holds the full defaults. Edit only settings.jsonc and keep the user's existing overrides. Prefer small `patch` ops on default nodes by id (move, set, insert, replace, remove) over copying whole components or views: copies stop picking up improvements to the defaults. Give nodes you add or move a stable `id` and keep it when moving them, so they glide to their new place. After each save, read problems.txt and fix whatever it lists. To see the app as the user does, read inspect.json (live state and layout) and activity.log (what they just did), or write {\"do\": \"app.snapshot\"} to run.json and then read snapshot.png. When a change needs behavior the settings can't express (new data, new actions, timers, calls to the box or the web), write a Rust script in scripts/<name>.rs (see Scripts in SETTINGS.md; it compiles in a few seconds, and problems.txt shows compile errors) instead of saying it can't be done. Turtwig also connects to the ADE Store (https://abox.redo.builders), which opens natively inside Turtwig (`store.open`, the Store button, or command palette \"Open the store\"). When the user asks for a whole new layout, theme, paradigm, or feature that may already exist, mention they can browse or install existing templates, paradigms, or features from the ADE Store (or via Unified MCP `abox_*` tools if available) with one-click Undo — or offer to build or customize it directly here. When the user wants to share or publish their changes to teammates, point them to the ADE Store section of SETTINGS.md (`bin/store-checkout publish`). Reply in one or two plain sentences.";

/** What `settings.agent` asks of its one run; the request follows. */
const ONCE: &str = "You are customizing the a.box app for its user. Read SETTINGS.md in this folder first: it documents every setting and holds the full defaults. Then edit settings.jsonc (only that file) to do what the user asks, keeping their existing overrides. The app reloads on save; problems show up in its settings panel, so keep the file valid JSON with comments. When done, reply with one short sentence saying what you changed. The user's request: ";

/** How much of an earlier conversation a command that can't resume one gets back, in characters. */
const RECAP: usize = 12_000;

pub enum Out {
    Entry(Value),
    /** The agent's own id for the conversation, which resumes it. */
    Session(String),
    Done { error: Option<String> },
    /** The process ended, with the last thing it said on stderr. */
    Exited { said: String },
}

/** Something a run said, with that run's number: a run that was stopped may still have been talking. */
pub type Said = (u64, Out);

/** Settings `designer` and the app's PATH, as of the last load (`configure`). */
static CONFIG: std::sync::RwLock<Option<(Value, String)>> = std::sync::RwLock::new(None);

pub fn configure(designer: &Value, path: &str) {
    *CONFIG.write().unwrap() = Some((designer.clone(), path.to_string()));
}

/** Where the designer works and keeps things, and what it may do. */
#[derive(Clone)]
pub struct Setup {
    pub dir: PathBuf,
    /** The conversations of agents other than Claude Code, by kind. */
    pub logs: PathBuf,
    pub cfg: Value,
    pub path: String,
}

pub fn setup() -> Setup {
    let (cfg, path) = CONFIG.read().unwrap().clone().unwrap_or_else(|| (Value::Null, "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin".into()));
    Setup { dir: settings::dir(), logs: settings::cache_dir().join("designer"), cfg, path }
}

/** A conversation: Claude Code's go by its bare session id, as they always have; the others are `<kind>:<id>`. */
#[derive(Clone, Debug, PartialEq)]
struct Talk {
    kind: String,
    id: String,
}

impl Talk {
    fn parse(s: &str) -> Option<Talk> {
        let (kind, id) = s.trim().split_once(':').unwrap_or(("claude", s.trim()));
        // It becomes a file name.
        let ok = |t: &str| !t.is_empty() && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        (ok(kind) && ok(id)).then(|| Talk { kind: kind.into(), id: id.into() })
    }

    fn name(&self) -> String {
        if self.kind == "claude" { self.id.clone() } else { format!("{}:{}", self.kind, self.id) }
    }
}

impl Setup {
    fn session_file(&self) -> PathBuf {
        self.dir.join("designer-session")
    }

    fn history_dir(&self) -> PathBuf {
        self.dir.join("history")
    }

    /** Where a kind's conversations are: our own folder, but Claude Code's in `designer.sessions_dir` (`{slug}` is the
    settings folder as Claude Code names its project folders), else in Claude Code's folder for the settings folder. */
    fn sessions_dir(&self, kind: &str) -> PathBuf {
        if kind != "claude" {
            return self.logs.join(kind);
        }
        let slug: String = self.dir.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
        match self.cfg.get("sessions_dir").and_then(Value::as_str).filter(|d| !d.is_empty()) {
            Some(d) => PathBuf::from(crate::script::expand(&d.replace("{slug}", &slug))),
            None => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".claude/projects").join(slug),
        }
    }

    fn file(&self, t: &Talk) -> PathBuf {
        self.sessions_dir(&t.kind).join(format!("{}.jsonl", t.id))
    }

    fn talk(&self) -> Option<Talk> {
        Talk::parse(&std::fs::read_to_string(self.session_file()).ok()?)
    }

    fn set_talk(&self, t: &Talk) {
        let _ = std::fs::write(self.session_file(), t.name());
    }

    /** The current conversation's id, as `sessions` lists it. */
    pub fn current(&self) -> Option<String> {
        self.talk().map(|t| t.name())
    }

    /** The kind of agent the current conversation was held with. */
    pub fn current_kind(&self) -> Option<String> {
        self.talk().map(|t| t.kind)
    }

    /** The current conversation's earlier messages, so the panel shows it after a restart. */
    pub fn past_entries(&self) -> Vec<Value> {
        self.talk().map(|t| self.entries(&t)).unwrap_or_default()
    }

    fn entries(&self, t: &Talk) -> Vec<Value> {
        std::fs::read_to_string(self.file(t)).map(|t| t.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()).unwrap_or_default()
    }

    /** Adds a line to a conversation kept here. */
    fn keep(&self, t: &Talk, e: &Value) {
        let f = self.file(t);
        let _ = f.parent().map(std::fs::create_dir_all);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(f) {
            let _ = writeln!(f, "{e}");
        }
    }

    fn list(&self, k: &str, d: &[&str]) -> Vec<String> {
        self.cfg.get(k).and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_else(|| d.iter().map(|x| x.to_string()).collect())
    }

    /** The folders it may read besides the settings folder. */
    fn read_dirs(&self) -> Vec<String> {
        self.list("add_dirs", &["~/.agent-box/uploads"]).iter().map(|d| crate::script::expand(d)).collect()
    }

    fn prompt(&self) -> &str {
        self.cfg.get("prompt").and_then(|v| v.as_str()).unwrap_or(PROMPT)
    }

    /** Every conversation with a kind of agent, newest first: `{id, title, first, messages, last, current}` (title: the
    latest thing you asked, which is how you'd recognize it; first: what it started with; last: seconds since the
    epoch). One-shot `settings.agent` runs share Claude Code's folder and are left out. */
    pub fn sessions(&self, kind: &str) -> Vec<Value> {
        let current = self.current();
        let one_line = |t: &str| -> String { t.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(160).collect() };
        let mut out: Vec<(f64, Value)> = std::fs::read_dir(self.sessions_dir(kind))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                let id = Talk { kind: kind.into(), id: p.file_name()?.to_str()?.strip_suffix(".jsonl")?.to_string() }.name();
                let last = e.metadata().ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs_f64();
                let text = std::fs::read_to_string(&p).ok()?;
                // What you typed: not a compaction summary or an attached image's caption.
                let asked: Vec<String> = text
                    .lines()
                    .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                    .filter_map(|e| user_text(&e))
                    .filter(|t| !t.starts_with("This session is being continued") && !t.starts_with("[Image"))
                    .collect();
                let first = asked.first()?;
                if first.starts_with("You are customizing the ") {
                    return None;
                }
                let is_current = current.as_deref() == Some(id.as_str());
                Some((last, json!({
                    "id": id, "title": one_line(asked.last()?), "first": one_line(first), "messages": asked.len(),
                    "last": last, "current": is_current,
                })))
            })
            .collect();
        out.sort_by(|a, b| b.0.total_cmp(&a.0));
        out.into_iter().map(|(_, v)| v).collect()
    }

    /** Claude Code's arguments for the panel. It runs headless, so it can't stop to ask for a permission; anything not
    allowed here is refused outright. */
    fn claude_args(&self) -> Vec<String> {
        let mode = self.cfg.get("permission_mode").and_then(|v| v.as_str()).unwrap_or("acceptEdits");
        let mut out: Vec<String> = ["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--permission-mode", mode, "--tools"].map(String::from).to_vec();
        out.extend(self.list("tools", &["Read", "Edit", "Write", "Glob", "Grep"]));
        for dir in self.read_dirs() {
            out.extend(["--add-dir".into(), dir]);
        }
        out.extend(["--append-system-prompt".into(), self.prompt().into()]);
        // The app plays its own sounds (settings `sounds`); unless `designer.hooks`, Claude Code hooks (such
        // as a Stop sound) would fire on every designer reply too.
        if self.cfg.get("hooks").and_then(|v| v.as_bool()) != Some(true) {
            out.extend(["--settings".into(), r#"{"disableAllHooks": true}"#.into()]);
        }
        out.extend(self.list("extra_args", &[]));
        if let Some(t) = self.talk().filter(|t| t.kind == "claude") {
            out.extend(["--resume".into(), t.id]);
        }
        out
    }

    fn codex_args(&self, instructions: Option<&str>, resume: Option<&str>, keep: bool) -> Vec<String> {
        let read: Vec<PathBuf> = self.read_dirs().into_iter().map(PathBuf::from).collect();
        codex::args(&self.dir, &read, instructions, resume, keep)
    }
}

/** The text of a transcript entry's message, when it's the user's. */
fn user_text(e: &Value) -> Option<String> {
    if e.get("type").and_then(Value::as_str) != Some("user") {
        return None;
    }
    let c = &e["message"]["content"];
    c.as_str().map(str::to_string).or_else(|| c.as_array()?.iter().find_map(|b| (b["type"] == "text").then(|| b["text"].as_str().map(str::to_string)).flatten()))
}

/** A conversation so far, for an agent that can't resume it. */
fn recap(entries: &[Value]) -> String {
    let said = |e: &Value| -> Option<String> {
        let who = if e["type"] == "assistant" { "You" } else { "Them" };
        let text = user_text(e).or_else(|| e["message"]["content"].as_array()?.iter().find_map(|b| (b["type"] == "text").then(|| b["text"].as_str().map(str::to_string)).flatten()))?;
        Some(format!("{who}: {text}"))
    };
    let all = entries.iter().filter_map(said).collect::<Vec<_>>().join("\n");
    let from = all.char_indices().rev().nth(RECAP).map_or(0, |(i, _)| i);
    if all.is_empty() { String::new() } else { format!("The conversation so far:\n{}\n\n", &all[from..]) }
}

/** Saves a copy of the settings file so `settings.undo` can put it back. */
pub fn snapshot() {
    let dir = setup().history_dir();
    let _ = std::fs::create_dir_all(&dir);
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let _ = std::fs::copy(settings::path(), dir.join(format!("{stamp}.jsonc")));
}

/** Restores the newest snapshot (and drops it); false when there is none. Which agent is connected isn't a design
change, so that stays as it is now. */
pub fn undo() -> bool {
    let mut files: Vec<PathBuf> = std::fs::read_dir(setup().history_dir()).into_iter().flatten().flatten().map(|e| e.path()).collect();
    files.sort();
    let Some(last) = files.pop() else { return false };
    let now = std::fs::read_to_string(settings::path()).unwrap_or_default();
    if std::fs::copy(&last, settings::path()).is_err() {
        return false;
    }
    let back = std::fs::read_to_string(settings::path()).unwrap_or_default();
    let kept = keep_agents(&back, &now);
    (kept == back || std::fs::write(settings::path(), kept).is_ok()) && std::fs::remove_file(last).is_ok()
}

/** `text` with the agent choices of `now`. */
fn keep_agents(text: &str, now: &str) -> String {
    let read = |t: &str| serde_json_lenient::from_str::<Value>(t).unwrap_or(Value::Null);
    let (was, is) = (read(text), read(now));
    let mut out = text.to_string();
    for key in ["/agent", "/designer/command", "/designer/claude", "/store/agent_command"] {
        let value = is.pointer(key).cloned().unwrap_or(Value::Null);
        if was.pointer(key).cloned().unwrap_or(Value::Null) != value {
            let path: Vec<String> = key[1..].split('/').map(str::to_string).collect();
            out = crate::jsonc_edit::set(&out, &path, &value).unwrap_or(out);
        }
    }
    out
}

#[derive(Default)]
pub struct Designer {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    agent: Option<Agent>,
    tx: Option<flume::Sender<Said>>,
    /** The newest process, or the stop after it: what others still say is dropped. */
    run: u64,
    /** Messages sent while Codex works on one. */
    waiting: VecDeque<String>,
    pub working: bool,
}

impl Designer {
    /** Ends the process, and whatever it started. */
    fn stop(&mut self) {
        self.run += 1;
        self.stdin = None;
        self.waiting.clear();
        self.working = false;
        if let Some(mut c) = self.child.take() {
            // SAFETY: a plain system call on the process group `start` made for it.
            unsafe { libc::killpg(c.id() as i32, libc::SIGKILL) };
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /** Another agent (or none) is connected: the one that runs stops. A conversation goes on with an agent of the kind it
    was held with; with another kind a new one starts, and this says so. The old one stays in that kind's history. */
    pub fn set_agent(&mut self, s: &Setup, agent: Option<&Agent>) -> bool {
        if self.agent.as_ref().is_some_and(|a| Some(a) != agent) {
            self.stop();
            self.agent = None;
        }
        let other = agent.is_some_and(|a| s.current_kind().is_some_and(|k| k != a.kind));
        if other {
            self.reset(s);
        }
        other
    }

    /** Continue an earlier conversation: the next message resumes it. */
    pub fn switch_to(&mut self, s: &Setup, id: &str) {
        self.reset(s);
        if let Some(t) = Talk::parse(id) {
            s.set_talk(&t);
        }
    }

    pub fn reset(&mut self, s: &Setup) {
        self.stop();
        let _ = std::fs::remove_file(s.session_file());
    }

    /** Sends a message, starting (or resuming) the session first; what the agent says arrives on `tx`. */
    pub fn send(&mut self, s: &Setup, agent: &Agent, text: &str, tx: flume::Sender<Said>) -> Result<(), String> {
        self.set_agent(s, Some(agent));
        self.agent = Some(agent.clone());
        self.tx = Some(tx);
        if agent.kind == "claude" {
            if self.stdin.is_none() {
                let args = s.claude_args();
                self.start(s, &args)?;
            }
            return self.write(text);
        }
        let talk = s.talk().unwrap_or_else(|| {
            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
            let t = Talk { kind: agent.kind.clone(), id: stamp.to_string() };
            s.set_talk(&t);
            t
        });
        let before = s.entries(&talk);
        s.keep(&talk, &json!({"type": "user", "message": {"role": "user", "content": text}}));
        if agent.kind == "codex" {
            self.waiting.push_back(text.to_string());
            return if self.child.is_none() { self.next(s) } else { Ok(()) };
        }
        if self.stdin.is_some() {
            return self.write(text);
        }
        // It has no flag for its instructions and no way to resume, so its first message carries both.
        self.start(s, &[])?;
        self.write(&format!("{}\n\n{}The user's request: {text}", s.prompt(), recap(&before)))
    }

    /** Codex's next message: one process each, on the thread the conversation has. */
    fn next(&mut self, s: &Setup) -> Result<(), String> {
        let Some(text) = self.waiting.pop_front() else { return Ok(()) };
        let thread = s.talk().and_then(|t| s.entries(&t).iter().rev().find_map(|e| (e["type"] == "thread").then(|| e["id"].as_str().map(str::to_string)).flatten()));
        let args = s.codex_args(Some(s.prompt()), thread.as_deref(), true);
        self.start(s, &args)?;
        let mut stdin = self.stdin.take().ok_or("Codex didn't start")?;
        self.working = true;
        // Closing it is what starts the run; a long message may not fit in the pipe until Codex reads.
        std::thread::spawn(move || stdin.write_all(text.as_bytes()));
        Ok(())
    }

    fn write(&mut self, text: &str) -> Result<(), String> {
        let line = json!({"type": "user", "message": {"role": "user", "content": text}}).to_string();
        let stdin = self.stdin.as_mut().ok_or("the designer didn't start")?;
        self.working = true;
        // Written to a program that has just ended: what it said on the way out is the error worth showing.
        let _ = writeln!(stdin, "{line}").and_then(|_| stdin.flush());
        Ok(())
    }

    fn start(&mut self, s: &Setup, args: &[String]) -> Result<(), String> {
        let (agent, tx) = self.agent.clone().zip(self.tx.clone()).ok_or(crate::agent::NO_AGENT)?;
        let mut child = agent
            .start(&s.path)
            .args(args)
            .current_dir(&s.dir)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Couldn't start {} ({}): {e}", agent.name, agent.command[0]))?;
        let (stdout, stderr) = (child.stdout.take().ok_or("no stdout")?, child.stderr.take().ok_or("no stderr")?);
        self.stdin = child.stdin.take();
        self.child = Some(child);
        self.run += 1;
        let run = self.run;
        let said = std::thread::spawn(move || last_lines(stderr));
        std::thread::spawn(move || {
            let send = |o: Out| {
                let _ = tx.send((run, o));
            };
            let lines = BufReader::new(stdout).lines().map_while(Result::ok);
            if agent.kind == "codex" {
                let mut reader = codex::Reader::new(format!("{run}-{}", std::process::id()));
                for v in lines.filter_map(|l| serde_json::from_str::<Value>(&l).ok()) {
                    reader.event(&v).into_iter().for_each(&send);
                }
                let said = said.join().unwrap_or_default();
                send(Out::Done { error: reader.end(&said) });
                return send(Out::Exited { said });
            }
            let mut plain = String::new();
            for line in lines {
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    plain = line;
                    continue;
                };
                match v.get("type").and_then(Value::as_str) {
                    Some("system") if v.get("subtype").and_then(Value::as_str) == Some("init") => {
                        if let Some(id) = v.get("session_id").and_then(Value::as_str) {
                            send(Out::Session(id.to_string()));
                        }
                    }
                    Some("assistant") | Some("user") => send(Out::Entry(v)),
                    Some("result") => {
                        let error = (v.get("is_error").and_then(Value::as_bool) == Some(true))
                            .then(|| v.get("result").and_then(Value::as_str).unwrap_or("The designer hit an error").to_string());
                        send(Out::Done { error });
                    }
                    _ => {}
                }
            }
            let said = said.join().unwrap_or_default();
            send(Out::Exited { said: if said.is_empty() { plain } else { said } });
        });
        Ok(())
    }

    /** What to show of something a run said: None for news of a run that was stopped. */
    pub fn receive(&mut self, s: &Setup, (run, out): Said) -> Option<Out> {
        if run != self.run {
            return None;
        }
        let claude = self.agent.as_ref().is_some_and(|a| a.kind == "claude");
        let talk = s.talk().filter(|_| !claude);
        match out {
            Out::Session(id) if claude => {
                if let Some(t) = Talk::parse(&id) {
                    s.set_talk(&t);
                }
                None
            }
            Out::Session(id) => {
                if let Some(t) = talk {
                    s.keep(&t, &json!({"type": "thread", "id": id}));
                }
                None
            }
            Out::Entry(e) => {
                if let Some(t) = talk {
                    s.keep(&t, &e);
                }
                Some(Out::Entry(e))
            }
            Out::Done { error } => {
                self.working = !self.waiting.is_empty();
                Some(Out::Done { error })
            }
            Out::Exited { said } => {
                let cut_off = self.working && self.waiting.is_empty();
                let waiting = std::mem::take(&mut self.waiting);
                self.stop();
                self.waiting = waiting;
                if let Err(e) = self.next(s) {
                    self.waiting.clear();
                    return Some(Out::Done { error: Some(e) });
                }
                let name = self.agent.as_ref().map_or("The designer", |a| a.name.as_str());
                cut_off.then(|| Out::Done { error: Some(if said.is_empty() { format!("{name} stopped before it answered") } else { format!("{name} stopped: {said}") }) })
            }
        }
    }
}

impl Drop for Designer {
    fn drop(&mut self) {
        self.stop();
    }
}

/** The end of what a program says on stderr, which is where it says why it can't go on. */
fn last_lines(from: impl Read) -> String {
    let mut last: VecDeque<String> = VecDeque::new();
    for line in BufReader::new(from).split(b'\n').map_while(Result::ok) {
        let line = String::from_utf8_lossy(&line).trim().to_string();
        if !line.is_empty() {
            last.push_back(line);
        }
        if last.len() > 5 {
            last.pop_front();
        }
    }
    last.into_iter().collect::<Vec<_>>().join("\n")
}

/** `settings.agent`: one run that edits the settings as asked, and its answer. Blocks until it is done. */
pub fn once(s: &Setup, agent: &Agent, request: &str) -> Result<String, String> {
    let ask = format!("{ONCE}{request}");
    let (args, stdin): (Vec<String>, String) = match agent.kind.as_str() {
        "claude" => {
            let args = ["-p", &ask, "--permission-mode", "acceptEdits", "--allowedTools", "Read", "Edit", "Write", "Glob", "Grep", "--settings", r#"{"disableAllHooks": true}"#];
            (args.map(String::from).to_vec(), String::new())
        }
        "codex" => (s.codex_args(None, None, false), ask),
        _ => (vec![], format!("{}\n", json!({"type": "user", "message": {"role": "user", "content": ask}}))),
    };
    let failed = |e: std::io::Error| format!("Couldn't start {} ({}): {e}", agent.name, agent.command[0]);
    let mut child = agent.start(&s.path).args(args).current_dir(&s.dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(failed)?;
    if let Some(mut pipe) = child.stdin.take() {
        std::thread::spawn(move || pipe.write_all(stdin.as_bytes()));
    }
    let out = child.wait_with_output().map_err(failed)?;
    let (said, stderr) = (String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned());
    let last = |t: &str| t.lines().map(str::trim).filter(|l| !l.is_empty()).last().map(str::to_string);
    // A command's stream-json ends in its result; one that just prints its answer is fine here too.
    let result = said.lines().rev().find_map(|l| serde_json::from_str::<Value>(l).ok().filter(|v| v["type"] == "result"));
    match result {
        Some(v) if v["is_error"] == true => Err(v["result"].as_str().unwrap_or("failed").to_string()),
        Some(v) => Ok(v["result"].as_str().and_then(last).unwrap_or_default()),
        None if out.status.success() => Ok(last(&said).unwrap_or_default()),
        None => Err(last(&stderr).or_else(|| last(&said)).unwrap_or_else(|| format!("{} failed", agent.name))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::time::Duration;

    /** A box's folders, and stand-ins for the agents: nothing real is started. */
    struct Box_ {
        root: PathBuf,
        s: Setup,
        tx: flume::Sender<Said>,
        rx: flume::Receiver<Said>,
    }

    impl Box_ {
        fn new(name: &str) -> Box_ {
            let root = std::env::temp_dir().join(format!("abx-designer-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let dir = root.join("settings");
            std::fs::create_dir_all(&dir).unwrap();
            let cfg = json!({"sessions_dir": root.join("claude").to_string_lossy(), "add_dirs": [], "prompt": "BE THE DESIGNER"});
            let (tx, rx) = flume::unbounded();
            Box_ { s: Setup { dir, logs: root.join("logs"), cfg, path: "/usr/bin:/bin".into() }, root, tx, rx }
        }

        /** A program that notes its arguments in `args` and then does `body`. */
        fn agent(&self, kind: &str, body: &str) -> Agent {
            let p = self.root.join(format!("{kind}-agent"));
            let log = self.root.join("args");
            std::fs::write(&p, format!("#!/bin/sh\necho \"$*\" | tr '\\n' ' ' >> '{0}'\necho >> '{0}'\n{body}\n", log.display())).unwrap();
            // Through sh: another test's fork can hold a just-written file open, and such a file can't be executed.
            Agent { kind: kind.into(), name: "Stand-in".into(), command: vec!["/bin/sh".into(), p.to_string_lossy().into()], slot_override: false }
        }

        /** The app quit and was opened again. */
        fn restart(&mut self, was: Designer) -> Designer {
            drop(was);
            (self.tx, self.rx) = flume::unbounded();
            Designer::default()
        }

        fn runs(&self) -> Vec<String> {
            std::fs::read_to_string(self.root.join("args")).unwrap_or_default().lines().map(str::to_string).collect()
        }

        /** Takes in what the agents say until `n` answers are done and the processes of those that end have ended. */
        fn until(&self, d: &mut Designer, n: usize) -> (Vec<String>, Vec<Option<String>>) {
            let (mut texts, mut done) = (vec![], vec![]);
            while done.len() < n {
                let said = self.rx.recv_timeout(Duration::from_secs(20)).expect("the agent went quiet");
                match d.receive(&self.s, said) {
                    Some(Out::Entry(e)) => texts.extend(e["message"]["content"][0]["text"].as_str().map(str::to_string)),
                    Some(Out::Done { error }) => done.push(error),
                    _ => {}
                }
            }
            (texts, done)
        }
    }

    impl Drop for Box_ {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /** Claude Code's stream-json, answering every line with the line it got. */
    const STREAM: &str = r#"echo '{"type":"system","subtype":"init","session_id":"5b0f-1"}'
while read -r line; do
  said=$(printf %s "$line" | sed 's/.*"content":"\([^"]*\)".*/\1/')
  printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"got %s"}]}}\n' "$said"
  echo '{"type":"result","is_error":false,"result":"ok"}'
  case $said in *bye*) echo "out of tokens" >&2; exit 1;; esac
done"#;

    #[test]
    fn claude_code_keeps_one_process_and_resumes_its_session() {
        let mut b = Box_::new("claude");
        let a = b.agent("claude", STREAM);
        let mut d = Designer::default();
        d.send(&b.s, &a, "one", b.tx.clone()).unwrap();
        d.send(&b.s, &a, "two", b.tx.clone()).unwrap();
        assert_eq!(b.until(&mut d, 2), (vec!["got one".into(), "got two".into()], vec![None, None]));
        assert_eq!(std::fs::read_to_string(b.s.dir.join("designer-session")).unwrap(), "5b0f-1", "as older versions wrote it");
        assert_eq!(b.runs().len(), 1);
        assert!(b.runs()[0].contains("--permission-mode acceptEdits --tools Read Edit Write Glob Grep --append-system-prompt BE THE DESIGNER"), "{:?}", b.runs());
        assert!(!b.runs()[0].contains("--resume"));
        let mut d = b.restart(d);
        d.send(&b.s, &a, "three", b.tx.clone()).unwrap();
        b.until(&mut d, 1);
        assert!(b.runs()[1].ends_with("--resume 5b0f-1 "), "{:?}", b.runs());
    }

    #[test]
    fn codex_runs_once_per_message_on_one_thread() {
        let b = Box_::new("codex");
        let a = b.agent("codex", &format!("cat >> '{}'\nsleep 0.2\ncat << 'END'\n{}\nEND", b.root.join("asked").display(), codex::tests::RUN));
        let mut d = Designer::default();
        d.send(&b.s, &a, "Make it green. ", b.tx.clone()).unwrap();
        d.send(&b.s, &a, "And round.", b.tx.clone()).unwrap();
        assert!(d.working);
        let (texts, done) = b.until(&mut d, 2);
        assert_eq!((texts.len(), done), (2, vec![None, None]));
        assert!(!d.working);
        assert_eq!(std::fs::read_to_string(b.root.join("asked")).unwrap(), "Make it green. And round.", "one after the other");
        let runs = b.runs();
        assert!(!runs[0].contains("resume") && runs[0].contains("BE THE DESIGNER"), "{runs:?}");
        assert!(runs[1].starts_with("exec resume ") && runs[1].ends_with("--json 0199-aa - "), "{runs:?}");
        // After a restart the panel shows the conversation, and its history lists it.
        let past = b.s.past_entries();
        assert_eq!(past.iter().filter(|e| user_text(e).is_some()).count(), 2);
        let sessions = b.s.sessions("codex");
        assert_eq!((sessions.len(), &sessions[0]["title"], &sessions[0]["current"]), (1, &json!("And round."), &json!(true)));
        assert!(b.s.sessions("claude").is_empty());
    }

    #[test]
    fn a_command_gets_its_instructions_and_the_conversation_so_far() {
        let mut b = Box_::new("command");
        let a = b.agent("command", STREAM);
        let mut d = Designer::default();
        d.send(&b.s, &a, "hello", b.tx.clone()).unwrap();
        let (texts, _) = b.until(&mut d, 1);
        assert!(texts[0].starts_with("got BE THE DESIGNER") && texts[0].ends_with("The user's request: hello"), "{texts:?}");
        assert_eq!(b.runs(), [" "], "no flags of another agent's");
        let mut d = b.restart(d);
        d.send(&b.s, &a, "more", b.tx.clone()).unwrap();
        let (texts, _) = b.until(&mut d, 1);
        assert!(texts[0].contains("Them: hello") && texts[0].ends_with("The user's request: more"), "{texts:?}");
    }

    #[test]
    fn an_agent_that_stops_says_why() {
        let b = Box_::new("stops");
        let a = b.agent("claude", "echo 'No conversation found with that session' >&2; exit 1");
        let mut d = Designer::default();
        d.send(&b.s, &a, "one", b.tx.clone()).unwrap();
        assert_eq!(b.until(&mut d, 1).1, [Some("Stand-in stopped: No conversation found with that session".into())]);
        assert!(!d.working);
        let gone = Agent { command: vec!["/no/such/agent".into()], ..a };
        let error = d.send(&b.s, &gone, "one", b.tx.clone()).unwrap_err();
        assert!(error.contains("Stand-in (/no/such/agent)"), "{error}");
    }

    #[test]
    fn a_stopped_run_is_heard_no_more_and_another_kind_starts_afresh() {
        let b = Box_::new("change");
        let claude = b.agent("claude", STREAM);
        let mut d = Designer::default();
        d.send(&b.s, &claude, "one", b.tx.clone()).unwrap();
        b.until(&mut d, 1);
        assert!(!d.set_agent(&b.s, None), "disconnecting keeps the conversation for when it is back");
        assert!(d.child.is_none());
        assert!(!d.set_agent(&b.s, Some(&claude)));
        assert_eq!(b.s.current().as_deref(), Some("5b0f-1"));
        assert!(d.set_agent(&b.s, Some(&b.agent("codex", ""))));
        assert_eq!(b.s.current(), None);
        while let Ok(said) = b.rx.recv_timeout(Duration::from_millis(300)) {
            assert!(d.receive(&b.s, said).is_none());
        }
        assert_eq!(b.s.current(), None);
    }

    #[test]
    fn one_run_answers_in_every_kind() {
        let b = Box_::new("once");
        let claude = b.agent("claude", "echo working; echo 'Made it green.'");
        assert_eq!(once(&b.s, &claude, "green"), Ok("Made it green.".into()));
        assert!(b.runs()[0].contains("The user's request: green --permission-mode acceptEdits --allowedTools Read Edit Write Glob Grep --settings"));
        let codex = b.agent("codex", "cat | tail -c 5; echo");
        assert_eq!(once(&b.s, &codex, "green"), Ok("green".into()));
        assert!(b.runs()[1].contains("default_permissions=\"abox\""));
        assert_eq!(once(&b.s, &b.agent("command", STREAM), "green"), Ok("ok".into()));
        assert_eq!(once(&b.s, &b.agent("command", "echo no >&2; exit 3"), "green"), Err("no".into()));
    }

    #[test]
    fn undoing_a_change_keeps_the_agent_connected_since() {
        let before = "{\n  // calm\n  \"theme\": { \"accent\": \"#000\" },\n  \"agent\": { \"kind\": \"claude\", \"command\": [\"/a\"] }\n}\n";
        let now = "{\n  \"theme\": { \"accent\": \"#fff\" },\n  \"agent\": { \"kind\": \"codex\", \"command\": [\"/b\"] }\n}\n";
        let out = keep_agents(before, now);
        let v: Value = serde_json_lenient::from_str(&out).unwrap();
        assert_eq!((v["theme"]["accent"].as_str(), v["agent"]["kind"].as_str()), (Some("#000"), Some("codex")));
        assert!(out.contains("// calm"));
        assert_eq!(keep_agents(before, before), before);
    }

    #[test]
    fn with_no_agent_connected_there_is_none_even_when_claude_code_is_installed() {
        let b = Box_::new("none");
        let home = b.root.join("home/.local/bin");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::copy(&b.agent("claude", "").command[1], home.join("claude")).unwrap();
        std::fs::set_permissions(home.join("claude"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let tool = crate::agent::Tool {
            bin: Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bin"),
            path: format!("{}:/usr/bin:/bin", home.display()),
            settings: b.s.dir.clone(),
        };
        assert_eq!(tool.connected("designer"), Ok(None));
        assert_eq!(tool.connected("store"), Ok(None));
        assert!(b.runs().is_empty(), "and nothing was started to find out");
        std::fs::write(b.s.dir.join("settings.jsonc"), "{ \"designer\": { \"claude\": \"/opt/claude\" } }").unwrap();
        let old = tool.connected("designer").unwrap().unwrap();
        assert_eq!((old.kind.as_str(), old.command), ("claude", vec!["/opt/claude".to_string()]));
    }
}
