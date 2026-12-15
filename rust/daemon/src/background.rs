/*! The work a chat left running when its turn ended: subagents, background commands, workflows. The one answer
to "is it really idle?", for the daemon's models and (through `agent-boxd background`) for bin/chat.

Claude Code's Stop and SubagentStop hooks list what still runs. Work that ends by itself starts a turn, whose
Stop brings a new list. Work you stop by hand fires no hook, but the transcript gets a task-notification with its
status. A chat's process takes its work with it, so a SessionStart or SessionEnd drops the list. */

use agent_box_protocol::{Activity, HookEvent};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::{agents, config, util};

#[derive(Debug, Clone, PartialEq)]
struct Task {
    id: String,
    kind: String,
    /** When it was first seen running. */
    since: f64,
    /** When a hook last said it runs: only an end after that counts. */
    seen: f64,
}

/** What one session's hooks said about its background work. */
#[derive(Debug, Clone, Default)]
pub struct Work {
    tasks: Vec<Task>,
    /** Subagents by their last tool call, until their SubagentStop. */
    agents: HashMap<String, f64>,
    /** Background commands a subagent started: part of that agent's work while it runs. */
    owner: HashMap<String, String>,
}

/** Unix seconds each was first seen, split by whether it's work or only a watch on something. */
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Running {
    pub working: Vec<f64>,
    /** Monitors, and commands running past `background_command_max_secs` (a server, a tail). */
    pub watching: Vec<f64>,
}

static WORK: Mutex<Option<HashMap<String, Work>>> = Mutex::new(None);

impl Work {
    fn add(&mut self, id: &str, kind: &str, at: f64) {
        if !self.tasks.iter().any(|t| t.id == id) {
            self.tasks.push(Task { id: id.into(), kind: kind.into(), since: at, seen: at });
        }
    }

    pub fn apply(&mut self, e: &HookEvent) {
        let p = &e.payload;
        let agent = p["agent_id"].as_str();
        match (e.event.as_str(), agent) {
            ("SessionStart", None) if p["source"] != "compact" => *self = Work::default(),
            ("SessionEnd", None) => *self = Work::default(),
            ("Stop", None) | ("SubagentStop", _) => {
                if let Some(a) = agent {
                    self.agents.remove(a);
                }
                let Some(list) = p["background_tasks"].as_array() else { return };
                let before = std::mem::take(&mut self.tasks);
                for t in list.iter().filter(|t| t["status"] == "running") {
                    let id = t["id"].as_str().unwrap_or("");
                    let since = before.iter().find(|b| b.id == id).map_or(e.at, |b| b.since);
                    self.tasks.push(Task { id: id.into(), kind: t["type"].as_str().unwrap_or("").into(), since, seen: e.at });
                }
                let tasks = &self.tasks;
                self.owner.retain(|id, _| tasks.iter().any(|t| t.id == *id));
            }
            ("PreToolUse" | "PostToolUse", _) => {
                if let Some(a) = agent {
                    self.agents.insert(a.into(), e.at);
                    // One you stopped and then resumed runs again.
                    if let Some(t) = self.tasks.iter_mut().find(|t| t.id == a && e.event == "PreToolUse") {
                        t.seen = e.at;
                    }
                }
                // A launch shows here first; an interrupted turn has no Stop to list it.
                let r = &p["tool_response"];
                if let Some(id) = r["backgroundTaskId"].as_str() {
                    self.add(id, "shell", e.at);
                    if let Some(a) = agent {
                        self.owner.insert(id.into(), a.into());
                    }
                } else if let (Some(id), None, Some(true)) = (r["agentId"].as_str(), agent, r["isAsync"].as_bool()) {
                    self.add(id, "subagent", e.at);
                }
            }
            _ => {}
        }
    }

    /** What still runs. `ended`: when the transcript says each task ended. */
    fn running(&self, ended: &HashMap<String, f64>, now: f64) -> Running {
        let mut out = Running::default();
        // The hook that lists a task is logged a moment after the list was made.
        let live: Vec<&Task> = self.tasks.iter().filter(|t| ended.get(&t.id).is_none_or(|at| *at < t.seen - 2.)).collect();
        let max = config::num("background_command_max_secs", 3600.);
        for t in &live {
            match t.kind.as_str() {
                "subagent" | "workflow" => out.working.push(t.since),
                "monitor" => out.watching.push(t.since),
                // A named teammate stays listed after it goes quiet; its own tool calls say whether it works.
                "teammate" => {}
                _ if self.owner.get(&t.id).is_some_and(|a| live.iter().any(|t| t.id == *a)) => {}
                _ if now - t.since >= max => out.watching.push(t.since),
                _ => out.working.push(t.since),
            }
        }
        if live.iter().any(|t| t.kind == "teammate") {
            let quiet = config::num("background_teammate_quiet_secs", 900.);
            out.working.extend(self.agents.iter().filter(|(id, at)| now - **at < quiet && !self.tasks.iter().any(|t| t.id == **id)).map(|(_, at)| *at));
        }
        out
    }
}

/** A new hook event, in order. */
pub fn apply(e: &HookEvent) {
    if let Some(sid) = &e.session_id {
        WORK.lock().unwrap().get_or_insert_with(HashMap::new).entry(sid.clone()).or_default().apply(e);
    }
}

/** A session's work as its logged hooks left it, for a daemon that just started. */
pub fn load(conn: &rusqlite::Connection, session: &str) -> Work {
    let mut work = Work::default();
    // The last Stop lists the commands still running, not who started them or when.
    let after = util::now() - config::num("background_command_max_secs", 3600.);
    for e in crate::db::command_launches(conn, session, after).iter().chain(&crate::db::since_last_stop(conn, session)) {
        work.apply(e);
    }
    work
}

pub fn restore(conn: &rusqlite::Connection, session: &str) {
    let work = load(conn, session);
    WORK.lock().unwrap().get_or_insert_with(HashMap::new).insert(session.to_string(), work);
}

fn running(work: &Work, transcript: Option<&Path>) -> Running {
    if work.tasks.is_empty() {
        return Running::default();
    }
    work.running(&transcript.map(ended).unwrap_or_default(), util::now())
}

/** What an idle chat still has running, as its status line ("Working in the background", "5 things running"). */
pub fn status_line(chat: &Value, transcript: Option<&Path>) -> Option<Activity> {
    let work = WORK.lock().unwrap().as_ref()?.get(&agents::session_key(chat)?)?.clone();
    let working = running(&work, transcript).working;
    let since = working.iter().copied().reduce(f64::min)?;
    Some(Activity {
        verb: config::text("background_label", "Working in the background"),
        since: Some(since),
        tokens: None,
        changed_at: since,
        notes: vec![if working.len() == 1 { "1 thing running".into() } else { format!("{} things running", working.len()) }],
    })
}

/** `agent-boxd background CHAT`: `{working, watching}`, how many of each the chat has running, from the hook log. */
pub fn cli(args: &[String]) -> i32 {
    config::load();
    let Some(chat) = args.first().and_then(|id| crate::server::registry_chat(id)) else {
        eprintln!("usage: agent-boxd background CHAT_ID");
        return 2;
    };
    let (Ok(conn), Some(session)) = (crate::db::open(), agents::session_key(&chat)) else { return 1 };
    let r = running(&load(&conn, &session), agents::transcript_path(&chat).as_deref());
    println!("{}", json!({ "working": r.working.len(), "watching": r.watching.len() }));
    0
}

type Ended = HashMap<PathBuf, (u64, HashMap<String, f64>)>;
static ENDED: Mutex<Option<Ended>> = Mutex::new(None);

/** When each task the transcript's tail reports as over ended. */
fn ended(path: &Path) -> HashMap<String, f64> {
    let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if let Some((at, e)) = ENDED.lock().unwrap().as_ref().and_then(|m| m.get(path)) {
        if *at == len {
            return e.clone();
        }
    }
    let mut buf = Vec::new();
    if let Ok(mut f) = std::fs::File::open(path) {
        let _ = f.seek(SeekFrom::Start(len.saturating_sub(config::count("idle_tail_bytes", 262_144) as u64)));
        let _ = f.read_to_end(&mut buf);
    }
    let e = ended_in(&buf);
    ENDED.lock().unwrap().get_or_insert_with(HashMap::new).insert(path.to_path_buf(), (len, e.clone()));
    e
}

fn ended_in(buf: &[u8]) -> HashMap<String, f64> {
    let mut out = HashMap::new();
    for line in buf.split(|b| *b == b'\n') {
        if !line.windows(19).any(|w| w == b"<task-notification>") {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else { continue };
        if v["type"] != "queue-operation" || v["operation"] != "enqueue" {
            continue;
        }
        let Some(at) = v["timestamp"].as_str().and_then(unix) else { continue };
        for note in v["content"].as_str().unwrap_or("").split("<task-notification>").skip(1) {
            // A monitor's events are notifications too, without a status.
            let tag = |t: &str| note.split_once(&format!("<{t}>")).and_then(|(_, r)| r.split_once(&format!("</{t}>"))).map(|(x, _)| x.trim());
            if let (Some(id), Some(_)) = (tag("task-id"), tag("status")) {
                out.insert(id.to_string(), at);
            }
        }
    }
    out
}

/** "2026-12-15T21:37:07.575Z" in unix seconds. */
fn unix(t: &str) -> Option<f64> {
    let (date, time) = t.strip_suffix('Z')?.split_once('T')?;
    let d: Vec<i64> = date.split('-').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    let h: Vec<f64> = time.split(':').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    let (&[y, m, d], &[hh, mm, ss]) = (d.as_slice(), h.as_slice()) else { return None };
    // Days since 1970 from a date, counting years from March.
    let (y, m) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let days = 365 * y + y / 4 - y / 100 + y / 400 + (153 * m + 2) / 5 + d - 1 - 719_468;
    Some(days as f64 * 86_400. + hh * 3600. + mm * 60. + ss)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(at: f64, event: &str, payload: Value) -> HookEvent {
        HookEvent { seq: 0, at, event: event.into(), session_id: Some("s".into()), payload }
    }

    fn task(id: &str, kind: &str) -> Value {
        json!({ "id": id, "type": kind, "status": "running" })
    }

    fn work(events: &[HookEvent]) -> Work {
        let mut w = Work::default();
        events.iter().for_each(|e| w.apply(e));
        w
    }

    fn counts(w: &Work, ended: &[(&str, f64)], now: f64) -> (usize, usize) {
        let r = w.running(&ended.iter().map(|(id, at)| (id.to_string(), *at)).collect(), now);
        (r.working.len(), r.watching.len())
    }

    #[test]
    fn work_runs_until_it_ends_is_stopped_or_dies_with_the_chat() {
        let stop = ev(100., "Stop", json!({"background_tasks": [task("a1", "subagent"), task("b1", "shell")]}));
        let w = work(std::slice::from_ref(&stop));
        assert_eq!(counts(&w, &[], 110.), (2, 0));
        // Stopped by hand: only the transcript says so. An end from before the list is an earlier run.
        assert_eq!(counts(&w, &[("a1", 105.)], 110.), (1, 0));
        assert_eq!(counts(&w, &[("a1", 50.)], 110.), (2, 0));
        assert_eq!(counts(&work(&[stop.clone(), ev(101., "Stop", json!({"background_tasks": []}))]), &[], 110.), (0, 0));
        assert_eq!(counts(&work(&[stop.clone(), ev(101., "SessionStart", json!({"source": "resume"}))]), &[], 110.), (0, 0));
        assert_eq!(counts(&work(&[stop, ev(101., "SessionStart", json!({"source": "compact"}))]), &[], 110.), (2, 0));
    }

    #[test]
    fn watches_and_servers_are_not_work() {
        let list = |at: f64| ev(at, "Stop", json!({"background_tasks": [task("m1", "monitor"), task("b1", "shell")]}));
        let w = work(&[list(100.), list(3000.)]);
        assert_eq!(counts(&w, &[], 3001.), (1, 1));
        assert_eq!(counts(&w, &[], 3701.), (0, 2));
    }

    #[test]
    fn a_subagents_command_is_part_of_its_work() {
        let w = work(&[
            ev(90., "PostToolUse", json!({"agent_id": "a1", "tool_response": {"backgroundTaskId": "b1"}})),
            ev(100., "Stop", json!({"background_tasks": [task("a1", "subagent"), task("b1", "shell")]})),
        ]);
        assert_eq!(counts(&w, &[], 110.), (1, 0));
        // Left running by an agent that's done, it counts by itself.
        assert_eq!(counts(&w, &[("a1", 105.)], 110.), (1, 0));
        assert_eq!(counts(&w, &[("a1", 105.), ("b1", 106.)], 110.), (0, 0));
    }

    #[test]
    fn a_restarted_daemon_still_knows_whose_command_it_is() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE events (seq INTEGER PRIMARY KEY, at REAL NOT NULL, event TEXT NOT NULL, session_id TEXT, payload TEXT NOT NULL)").unwrap();
        let now = util::now();
        for (ago, event, payload) in [
            (60., "PostToolUse", json!({"agent_id": "a1", "tool_response": {"backgroundTaskId": "b1"}})),
            (50., "Stop", json!({"background_tasks": []})),
            (40., "Stop", json!({"background_tasks": [task("a1", "subagent"), task("b1", "shell")]})),
        ] {
            conn.execute("INSERT INTO events (at, event, session_id, payload) VALUES (?1, ?2, 's', ?3)", rusqlite::params![now - ago, event, payload.to_string()]).unwrap();
        }
        assert_eq!(counts(&load(&conn, "s"), &[], now), (1, 0));
    }

    #[test]
    fn a_quiet_teammate_is_not_working() {
        let list = json!({"background_tasks": [task("t1", "teammate"), task("t2", "teammate")]});
        let mut w = work(&[ev(100., "Stop", list.clone()), ev(101., "PreToolUse", json!({"agent_id": "areview-1", "tool_name": "Bash"}))]);
        assert_eq!(counts(&w, &[], 110.), (1, 0));
        w.apply(&ev(120., "SubagentStop", json!({"agent_id": "areview-1", "background_tasks": list["background_tasks"]})));
        assert_eq!(counts(&w, &[], 125.), (0, 0));
    }

    #[test]
    fn a_launch_in_an_interrupted_turn_counts() {
        let w = work(&[ev(100., "PostToolUse", json!({"tool_response": {"agentId": "a1", "isAsync": true}}))]);
        assert_eq!(counts(&w, &[], 110.), (1, 0));
    }

    #[test]
    fn the_transcript_says_when_a_task_ended() {
        let line = |op: &str, content: &str| json!({"type": "queue-operation", "operation": op, "timestamp": "2026-12-15T21:37:07.575Z", "content": content}).to_string();
        let buf = [
            line("enqueue", "<task-notification>\n<task-id>a1</task-id>\n<status>killed</status>\n</task-notification>"),
            line("enqueue", "<task-notification>\n<task-id>m1</task-id>\n<event>a line</event>\n</task-notification>"),
        ].join("\n");
        assert_eq!(ended_in(buf.as_bytes()), HashMap::from([("a1".to_string(), 1_797_370_627.575)]));
    }
}
