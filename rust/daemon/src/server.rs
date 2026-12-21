use agent_box_protocol::{encode, Call, Event, ExtRequest, Model, Request, Response, ServerMessage, PROTOCOL_VERSION};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::{agents, bridge, config, db, ext, factory, hosts, model, sdk, util};

struct Watch {
    path: PathBuf,
    offset: u64,
    next_line: usize,
    parse: agents::Parser,
    /** A registry chat whose transcript isn't known yet (a new Codex chat): looked up again until it is. */
    resolve: Option<String>,
}

impl Watch {
    fn new(path: PathBuf, parse: agents::Parser) -> Self {
        Watch { path, offset: 0, next_line: 0, parse, resolve: None }
    }
}

struct Conn {
    tx: Sender<String>,
    subscribed: AtomicBool,
    can_host_exec: AtomicBool,
    host_exec_acks: AtomicBool,
    host_exec_ok_at: AtomicU64,
    host_exec_struck_at: AtomicU64,
    cursor: AtomicI64,
    watches: Mutex<HashMap<String, Watch>>,
    /** Request IDs of completed mutations for this connection, newest last (capped at 64). */
    applied_req_ids: Mutex<VecDeque<u64>>,
    /** True when new `applied_req_ids` were added since the last `Event::Model` sent to this connection. */
    dirty_acks: AtomicBool,
}

/** Poison-safe lock acquisition so an unrelated thread panic can never poison or deadlock the daemon.
Strict lock hierarchy (deadlock freedom):
  1. Never hold any lock across blocking I/O, SQLite, subprocesses, or channel sends.
  2. When cloning subscriber acks, `conns` may acquire `Conn::applied_req_ids` (never reversed).
  3. `model`, `states`, and `wake` are independent leaf locks (never nested). */
fn lock_or_recover<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Conn {
    fn event(&self, e: Event) {
        let _ = self.tx.send(encode(&ServerMessage::Event(e)));
    }

    fn mark_applied(&self, id: u64) {
        if id == 0 {
            return;
        }
        let mut q = lock_or_recover(&self.applied_req_ids);
        if q.len() >= 64 {
            q.pop_front();
        }
        q.push_back(id);
        self.dirty_acks.store(true, Ordering::SeqCst);
    }

    fn snapshot_acks(&self) -> (Vec<u64>, bool) {
        let ids: Vec<u64> = lock_or_recover(&self.applied_req_ids).iter().copied().collect();
        let dirty = self.dirty_acks.swap(false, Ordering::SeqCst);
        (ids, dirty)
    }
}

pub(crate) struct Shared {
    /** The native extensions here (`abox_exts_daemon::EXTS`; a test's own in tests). */
    exts: ext::Exts,
    conns: Mutex<Vec<Arc<Conn>>>,
    model: Mutex<Option<Model>>,
    states: Mutex<model::ChatStates>,
    last_seq: AtomicI64,
    model_rev: AtomicU64,
    wake: (Mutex<(bool, bool)>, Condvar),
    caches: Arc<model::Caches>,
    host_exec_waiters: Mutex<HashMap<String, Sender<bridge::Msg>>>,
    next_host_exec: AtomicU64,
    bridge: bridge::Health,
    sdk: Arc<sdk::Sdk>,
}

impl Shared {
    fn poke(&self) {
        let (m, c) = &self.wake;
        lock_or_recover(m).0 = true;
        c.notify_all();
    }

    /** Wake `model_loop` right away, skipping `model_debounce_ms` (e.g. interactive menu open/close). */
    pub(crate) fn poke_now(&self) {
        let (m, c) = &self.wake;
        let mut w = lock_or_recover(m);
        *w = (true, true);
        c.notify_all();
    }

    /** Sends one encoded message to every app following this machine. */
    pub(crate) fn publish(&self, line: String) {
        for c in lock_or_recover(&self.conns).iter().filter(|c| c.subscribed.load(Ordering::SeqCst)) {
            let _ = c.tx.send(line.clone());
        }
    }

    fn apply_event(&self, e: &agent_box_protocol::HookEvent) {
        model::apply_hook(&mut lock_or_recover(&self.states), e);
        crate::background::apply(e);
    }
}

pub fn run() -> anyhow::Result<()> {
    config::load();
    hosts::reload();
    let sock = util::socket_path();
    std::fs::create_dir_all(util::agent_home())?;
    if UnixStream::connect(&sock).is_ok() {
        eprintln!("agent-boxd is already running");
        return Ok(());
    }
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock)?;

    let conn = db::open()?;
    let (sdk, notices) = sdk::Sdk::new();
    let shared = Arc::new(Shared {
        exts: abox_exts_daemon::EXTS,
        conns: Mutex::new(vec![]),
        model: Mutex::new(None),
        states: Mutex::new(HashMap::new()),
        last_seq: AtomicI64::new(db::max_seq(&conn)),
        model_rev: AtomicU64::new(0),
        wake: (Mutex::new((true, false)), Condvar::new()),
        caches: Arc::new(model::Caches::default()),
        host_exec_waiters: Mutex::new(HashMap::new()),
        next_host_exec: AtomicU64::new(1),
        bridge: bridge::Health::default(),
        sdk,
    });
    for e in db::latest_per_session(&conn) {
        model::apply_hook(&mut lock_or_recover(&shared.states), &e);
    }
    // A chat whose subagents' hooks came last: its own last event says what it's doing, and what it left running.
    for session in model::live_sessions() {
        crate::background::restore(&conn, &session);
        // A subagent's unanswered question still waits on you.
        let mut states = lock_or_recover(&shared.states);
        if states.get(&session).is_none_or(|(st, _)| st != "waiting") {
            if let Some(e) = db::latest_own(&conn, &session) {
                model::apply_hook(&mut states, &e);
            }
        }
    }
    drop(conn);

    std::thread::spawn(warm_line_starts);
    spawn_loop("events", shared.clone(), event_loop);
    spawn_loop("model", shared.clone(), model_loop);
    spawn_loop("transcripts", shared.clone(), transcript_loop);
    {
        let shared = shared.clone();
        std::thread::Builder::new().name("sdk".into()).spawn(move || sdk_loop(&shared, notices)).expect("spawn sdk loop");
    }
    {
        let shared = shared.clone();
        std::thread::spawn(move || sdk_relaunch(&shared));
    }
    // Only where no app runs (`relay_app_actions`): there, run.json is the app's own to read.
    if hosts::flag("relay_app_actions", hosts::here() != "mac") {
        spawn_loop("app-actions", shared.clone(), app_action_loop);
    }
    ensure_supervisor();
    eprintln!("agent-boxd listening on {}", sock.display());
    for stream in listener.incoming().flatten() {
        let shared = shared.clone();
        std::thread::spawn(move || serve(shared, stream));
    }
    Ok(())
}

fn spawn_loop(name: &str, shared: Arc<Shared>, f: fn(&Arc<Shared>)) {
    std::thread::Builder::new().name(name.into()).spawn(move || loop { f(&shared) }).expect("spawn loop");
}

/** What the Mac app may send here (`app_files`) so agents on this machine can see it as they would on the Mac. */
fn app_files() -> Vec<String> {
    config::get("app_files")
        .and_then(|v| v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()))
        .unwrap_or_else(|| ["inspect.json", "activity.log", "problems.txt", "snapshot.png"].map(String::from).to_vec())
}

/** With `hosts.HOST.supervise`, the tmux session `supervise_session` runs `bin/chat supervise` (boot starts the
same one on the box), so this host's running chats come back after a crash or restart. */
fn ensure_supervisor() {
    if !hosts::flag("supervise", false) {
        return;
    }
    let name = config::text("supervise_session", "agent-box");
    if util::run("tmux", &["has-session", "-t", &format!("={name}")], &[], None, util::tmux_wait()).ok {
        return;
    }
    let log = util::agent_home().join("log");
    let _ = std::fs::create_dir_all(&log);
    let cmd = format!("{} supervise 2>&1 | tee -a {}", util::agent_box_dir().join("bin").join("chat").display(),
                      log.join("supervisor.log").display());
    util::run("tmux", &["new-session", "-d", "-s", &name, &cmd], &[], None, util::tmux_wait());
}

fn app_dir() -> std::path::PathBuf {
    util::agent_home().join("state").join("settings")
}

/** `abx do` here writes run.json in the settings folder; it goes to the connected app, which runs it. */
fn app_action_loop(shared: &Arc<Shared>) {
    std::thread::sleep(config::ms("app_action_poll_ms", 300));
    let path = app_dir().join("run.json");
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    let subscribed: Vec<Arc<Conn>> = shared.conns.lock().unwrap().iter().filter(|c| c.subscribed.load(Ordering::SeqCst)).cloned().collect();
    if subscribed.is_empty() {
        return;
    }
    let _ = std::fs::remove_file(&path);
    let action = serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text.trim().to_string()));
    for c in subscribed {
        c.event(Event::AppAction { action: action.clone() });
    }
}

/** New hook rows: update chat states, fan out to subscribers, and wake the model loop. */
fn event_loop(shared: &Arc<Shared>) {
    let Ok(conn) = db::open() else {
        std::thread::sleep(Duration::from_secs(2));
        return;
    };
    let mut last_factory_rev = factory::current_rev(&conn);
    loop {
        std::thread::sleep(config::ms("events_poll_ms", 250));
        let cur_frev = factory::current_rev(&conn);
        if cur_frev != last_factory_rev {
            last_factory_rev = cur_frev;
            shared.poke_now();
        }
        let seq = shared.last_seq.load(Ordering::SeqCst);
        let rows = db::since(&conn, seq, config::count("events_batch", 500).max(1) as i64);
        if rows.is_empty() {
            continue;
        }
        for e in &rows {
            shared.apply_event(e);
        }
        let last = rows.last().map(|e| e.seq).unwrap_or(seq);
        shared.last_seq.store(last, Ordering::SeqCst);
        let conns: Vec<Arc<Conn>> = lock_or_recover(&shared.conns).clone();
        for c in conns {
            if !c.subscribed.load(Ordering::SeqCst) {
                continue;
            }
            let cursor = c.cursor.load(Ordering::SeqCst);
            for e in rows.iter().filter(|e| e.seq > cursor) {
                c.event(Event::Hook(e.clone()));
            }
            c.cursor.store(last, Ordering::SeqCst);
        }
        shared.poke();
    }
}

/** Rebuild the model when poked (debounced) or every 2 s, and push it when it changed. */
fn model_loop(shared: &Arc<Shared>) {
    let urgent = {
        let (m, c) = &shared.wake;
        let mut woke = lock_or_recover(m);
        if !woke.0 {
            woke = c.wait_timeout(woke, config::ms("model_poll_ms", 2000)).unwrap_or_else(|e| e.into_inner()).0;
        }
        let urgent = woke.1;
        *woke = (false, false);
        urgent
    };
    if !urgent {
        std::thread::sleep(config::ms("model_debounce_ms", 250));
    }
    // Where `build_unwatched` is off (the Mac, where every build polls super.engineering), build only while
    // someone is watching.
    if !hosts::flag("build_unwatched", !cfg!(target_os = "macos"))
        && !lock_or_recover(&shared.conns).iter().any(|c| c.subscribed.load(Ordering::SeqCst)) {
        *lock_or_recover(&shared.model) = None;
        return;
    }
    // Snapshot completed mutation IDs BEFORE `model::build()` so concurrent mutations aren't prematurely acked.
    let sub_acks: Vec<(Arc<Conn>, Vec<u64>, bool)> = lock_or_recover(&shared.conns)
        .iter()
        .filter(|c| c.subscribed.load(Ordering::SeqCst))
        .map(|c| {
            let (ids, dirty) = c.snapshot_acks();
            (c.clone(), ids, dirty)
        })
        .collect();
    let states = lock_or_recover(&shared.states).clone();
    let mut next = model::build(&shared.caches, &states, shared.last_seq.load(Ordering::SeqCst), &shared.sdk.snapshots());
    if let Ok(db) = db::open() {
        if config::get("inbox_post_waiting").and_then(|v| v.as_bool()).unwrap_or(true) {
            let before = lock_or_recover(&shared.model).as_ref().map(|m| m.chats.iter().map(|c| (c.id.clone(), c.state.clone())).collect::<HashMap<_, _>>());
            post_waiting(&db, before.as_ref(), &next.chats);
        }
        next.inbox = db::inbox_unread(&db);
        next.factory = Some(factory::snapshot(&db, util::now()));
    }
    let changed = {
        let prev = lock_or_recover(&shared.model);
        match prev.as_ref() {
            Some(old) => {
                let mut cmp = old.clone();
                cmp.model_rev = next.model_rev;
                cmp != next
            }
            None => true,
        }
    };
    if changed {
        next.model_rev = shared.model_rev.fetch_add(1, Ordering::SeqCst) + 1;
        *lock_or_recover(&shared.model) = Some(next.clone());
    } else {
        next.model_rev = shared.model_rev.load(Ordering::SeqCst);
    }
    for (c, acks, dirty) in sub_acks {
        if changed || dirty {
            let mut m = next.clone();
            m.applied_req_ids = acks;
            if dirty && !changed {
                m.model_rev = shared.model_rev.fetch_add(1, Ordering::SeqCst) + 1;
            }
            c.event(Event::Model(m));
        }
    }
}

/** A chat that started waiting on the user posts an inbox item (key `chat:<id>`, one per chat). With no earlier
model (the daemon just started, or no app was watching), a waiting chat posts only when its question is new. */
fn post_waiting(db: &rusqlite::Connection, before: Option<&HashMap<String, String>>, chats: &[agent_box_protocol::Chat]) {
    for c in chats.iter().filter(|c| c.state == "waiting") {
        let was = before.and_then(|b| b.get(&c.id));
        if was.is_some_and(|s| s == "waiting") {
            continue;
        }
        let w = c.waiting_on.as_ref();
        let text = w
            .and_then(|w| w.pointer("/tool_input/questions/0/question").or_else(|| w.get("message")))
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .or_else(|| w.and_then(|w| w.get("tool_name")).and_then(|v| v.as_str()).map(|t| format!("Asks to use {t}")))
            .unwrap_or_else(|| "It's waiting for an answer.".into());
        let title = format!("{} needs you", c.name);
        let key = format!("chat:{}", c.id);
        let post = db::Post { title: &title, text: &text, chat: Some(&c.id), source: Some("chat"), key: Some(&key),
                              force: was.is_some() };
        let _ = db::inbox_post(db, &post, util::now());
    }
}

/** Complete new lines of watched transcripts, parsed. */
fn read_lines(w: &mut Watch) -> Vec<Value> {
    let Ok(mut f) = std::fs::File::open(&w.path) else { return vec![] };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if len <= w.offset {
        return vec![];
    }
    let mut buf = Vec::new();
    if f.seek(SeekFrom::Start(w.offset)).is_err() || f.read_to_end(&mut buf).is_err() {
        return vec![];
    }
    let Some(end) = buf.iter().rposition(|b| *b == b'\n') else { return vec![] };
    w.offset += end as u64 + 1;
    let out: Vec<Value> = buf[..end].split(|b| *b == b'\n').map(|l| (w.parse)(l)).collect();
    w.next_line += out.len();
    out
}

/** Where each line of a transcript starts, per file, extended as the file grows: reading the newest lines
or an older page seeks straight to them instead of reading the whole file (some run past 100MB). */
static LINE_STARTS: Mutex<Option<HashMap<PathBuf, Vec<u64>>>> = Mutex::new(None);

/** The file's complete lines as byte offsets: entry i starts at `starts[i]`; the last entry is the end. */
fn line_starts(path: &PathBuf) -> Vec<u64> {
    let known = LINE_STARTS.lock().unwrap().as_ref().and_then(|m| m.get(path).cloned());
    let mut starts = known.unwrap_or_else(|| vec![0]);
    let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if len < *starts.last().unwrap_or(&0) {
        starts = vec![0];
    }
    let from = *starts.last().unwrap_or(&0);
    if len > from {
        if let Ok(mut f) = std::fs::File::open(path) {
            let mut buf = Vec::new();
            if f.seek(SeekFrom::Start(from)).is_ok() && f.read_to_end(&mut buf).is_ok() {
                starts.extend(buf.iter().enumerate().filter(|(_, b)| **b == b'\n').map(|(i, _)| from + i as u64 + 1));
            }
        }
        LINE_STARTS.lock().unwrap().get_or_insert_with(HashMap::new).insert(path.clone(), starts.clone());
    }
    starts
}

/** Indexes the newest chats' transcripts in the background, so opening one doesn't wait for a first scan. */
fn warm_line_starts() {
    let dir = util::agent_home().join("state").join("registry").join("chats");
    let mut chats: Vec<(std::time::SystemTime, Value)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let t = e.metadata().and_then(|m| m.modified()).ok()?;
            Some((t, serde_json::from_str(&std::fs::read_to_string(e.path()).ok()?).ok()?))
        })
        .collect();
    chats.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, c) in chats.into_iter().take(config::count("warm_index_chats", 60)) {
        if let Some(path) = agents::transcript_path(&c) {
            line_starts(&path);
        }
    }
}

/** A frozen ancestor segment stitched before a handed-off chat's own transcript. */
enum PrefixSeg {
    File { path: PathBuf, parse: agents::Parser, len: usize },
    Entry(Value),
}

fn handoff_notice(from: &Value, to: &Value) -> String {
    let from_agent = agents::of(from);
    let from_name = agents::text(&from_agent, "name", &from_agent);
    let to_agent = agents::of(to);
    let to_name = agents::text(&to_agent, "name", &to_agent);
    let model = to.get("model").and_then(Value::as_str).filter(|m| !m.is_empty());
    let shown = model.map(|m| {
        agents::get(&to_agent, "models")
            .and_then(|v| v.as_array().cloned())
            .and_then(|ms| ms.into_iter().find(|x| x.get("id").and_then(Value::as_str) == Some(m)))
            .and_then(|x| x.get("label").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_else(|| m.to_string())
    });
    match shown {
        Some(m) => format!("Switched from {from_name} to {to_name} · {m}"),
        None => format!("Switched from {from_name} to {to_name}"),
    }
}

/** Ancestor transcripts in a `handed_off_from` chain, oldest first, with a divider at each switch. */
fn handoff_prefix(chat: &Value) -> Vec<PrefixSeg> {
    let mut chain: Vec<(Value, Value)> = vec![];
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    if let Some(id) = chat.get("id").and_then(Value::as_str) {
        seen.insert(id.to_string());
    }
    let mut cur = chat.clone();
    while chain.len() < 20 {
        let Some(prev_id) = cur.get("handed_off_from").and_then(Value::as_str).filter(|s| !s.is_empty()) else { break };
        if !seen.insert(prev_id.to_string()) {
            break;
        }
        let Some(prev) = registry_chat(prev_id) else { break };
        chain.push((prev.clone(), cur));
        cur = prev;
    }
    chain.reverse();
    let mut segs = vec![];
    let mut had_entries = false;
    for (prev, next) in chain {
        if let Some(path) = agents::transcript_path(&prev).filter(|p| p.exists()) {
            let len = line_starts(&path).len().saturating_sub(1);
            if len > 0 {
                let parse = agents::parser(&agents::of(&prev));
                segs.push(PrefixSeg::File { path, parse, len });
                had_entries = true;
            }
        }
        if had_entries {
            segs.push(PrefixSeg::Entry(json!({
                "type": "system",
                "subtype": "handoff",
                "content": handoff_notice(&prev, &next),
            })));
        }
    }
    segs
}

fn prefix_len(segs: &[PrefixSeg]) -> usize {
    segs.iter().map(|s| match s { PrefixSeg::File { len, .. } => *len, PrefixSeg::Entry(_) => 1 }).sum()
}

fn read_prefix_range(segs: &[PrefixSeg], from: usize, to: usize) -> Vec<Value> {
    let mut out = vec![];
    let mut pos = 0usize;
    for s in segs {
        let n = match s { PrefixSeg::File { len, .. } => *len, PrefixSeg::Entry(_) => 1 };
        if from < pos + n && to > pos {
            let lo = from.saturating_sub(pos);
            let hi = (to - pos).min(n);
            match s {
                PrefixSeg::Entry(v) => out.push(v.clone()),
                PrefixSeg::File { path, parse, .. } => {
                    let starts = line_starts(path);
                    out.extend(read_range(path, &starts, lo, hi, parse));
                }
            }
        }
        pos += n;
    }
    out
}

/** Entries `from..to` (line numbers), parsed. */
fn read_range(path: &PathBuf, starts: &[u64], from: usize, to: usize, parse: &agents::Parser) -> Vec<Value> {
    let lines = starts.len().saturating_sub(1);
    let (from, to) = (from.min(lines), to.min(lines));
    if from >= to {
        return vec![];
    }
    let Ok(mut f) = std::fs::File::open(path) else { return vec![] };
    let mut buf = vec![0u8; (starts[to] - starts[from]) as usize];
    if f.seek(SeekFrom::Start(starts[from])).is_err() || f.read_exact(&mut buf).is_err() {
        return vec![];
    }
    buf.pop();
    buf.split(|b| *b == b'\n').map(|l| parse(l)).collect()
}

/** A transcript line as the app needs it: without what it never shows (request blobs, image bytes in
tool results, the `toolUseResult` copy), and long tool output cut to `tool_text_max`, so a chat full of
screenshots opens in a fraction of the bytes. */
pub(crate) fn parse_entry(line: &[u8]) -> Value {
    let Ok(mut v) = serde_json::from_slice::<Value>(line) else { return Value::Null };
    match v.get("type").and_then(Value::as_str) {
        Some("user" | "assistant" | "system") => {}
        // Background work finishing (its <task-notification>), whether or not the agent has read it yet.
        Some("queue-operation") => {
            let mut text = v.get("content").and_then(Value::as_str).unwrap_or("").to_string();
            cut(&mut text);
            return json!({ "type": "queue-operation", "operation": v.get("operation"), "content": text });
        }
        _ => return json!({ "type": v.get("type").cloned().unwrap_or(Value::Null) }),
    }
    if let Some(o) = v.as_object_mut().filter(|_| config::flag("drop_tool_use_result", true)) {
        o.remove("toolUseResult");
    }
    let cwd = v.get("cwd").and_then(Value::as_str).map(std::path::PathBuf::from);
    if let Some(blocks) = v.pointer_mut("/message/content").and_then(Value::as_array_mut) {
        for b in blocks.iter_mut().filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use")) {
            attach_sent_images(b, cwd.as_deref());
        }
    }
    let drop_images = config::flag("drop_tool_images", true);
    if let Some(blocks) = v.pointer_mut("/message/content").and_then(Value::as_array_mut) {
        for b in blocks.iter_mut().filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result")) {
            match b.get_mut("content") {
                Some(Value::Array(parts)) => {
                    parts.retain(|p| !drop_images || p.get("type").and_then(Value::as_str) != Some("image"));
                    for p in parts.iter_mut() {
                        if let Some(Value::String(t)) = p.get_mut("text") {
                            cut(t);
                        }
                    }
                }
                Some(Value::String(t)) => cut(t),
                _ => {}
            }
        }
    }
    v
}

/** A `sent_file_tools` call gets the images it sent as `input._images`, read on this machine, so the app
can draw them anywhere; files over `sent_image_max_bytes`, missing, or not images are skipped. */
fn attach_sent_images(b: &mut Value, cwd: Option<&std::path::Path>) {
    use base64::Engine as _;
    let name = b.get("name").and_then(Value::as_str).unwrap_or("");
    let tools = config::get("sent_file_tools").unwrap_or_else(|| json!(["SendUserFile"]));
    if !tools.as_array().is_some_and(|a| a.iter().any(|t| t.as_str() == Some(name))) {
        return;
    }
    let max = config::count("sent_image_max_bytes", 8_000_000) as u64;
    let Some(input) = b.get_mut("input").and_then(Value::as_object_mut) else { return };
    let files: Vec<String> = input.get("files").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
    let images: Vec<Value> = files
        .iter()
        .filter_map(|f| {
            let path = std::path::Path::new(f);
            let path = match cwd {
                Some(c) if path.is_relative() => c.join(path),
                _ => path.to_path_buf(),
            };
            let ext = path.extension()?.to_str()?.to_ascii_lowercase();
            let media_type = match ext.as_str() {
                "png" => "image/png",
                "jpg" | "jpeg" => "image/jpeg",
                "gif" => "image/gif",
                "webp" => "image/webp",
                _ => return None,
            };
            if std::fs::metadata(&path).ok()?.len() > max {
                return None;
            }
            let data = std::fs::read(&path).ok()?;
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            Some(json!({ "media_type": media_type, "name": name, "data": base64::engine::general_purpose::STANDARD.encode(data) }))
        })
        .collect();
    if !images.is_empty() {
        input.insert("_images".into(), Value::Array(images));
    }
}

/** Long tool output cut to `tool_text_max` characters (0: never), with `tool_text_cut_note` after. */
pub(crate) fn cut(t: &mut String) {
    let max = config::count("tool_text_max", 20_000);
    if max > 0 && t.len() > max {
        let mut at = max;
        while !t.is_char_boundary(at) {
            at -= 1;
        }
        t.truncate(at);
        t.push_str(&config::text("tool_text_cut_note", "\n… (cut here; the full output is in the transcript file)"));
    }
}

/** What SDK chats report: a changed state rebuilds the model; a reply being written goes to every subscriber. */
fn sdk_loop(shared: &Arc<Shared>, notices: std::sync::mpsc::Receiver<sdk::Notice>) {
    for n in notices {
        match n {
            sdk::Notice::Changed => shared.poke(),
            sdk::Notice::Live(chat_id, message) => {
                for c in shared.conns.lock().unwrap().iter().filter(|c| c.subscribed.load(Ordering::SeqCst)) {
                    c.event(Event::ChatLive { chat_id: chat_id.clone(), message: message.clone() });
                }
            }
        }
    }
}

/** At startup, every running SDK chat of this host gets its process back (a chat is open while it runs). */
fn sdk_relaunch(shared: &Arc<Shared>) {
    if !config::flag("sdk_relaunch", true) {
        return;
    }
    let here = hosts::here();
    for c in registry_chats() {
        let s = |k: &str| c.get(k).and_then(Value::as_str).unwrap_or("");
        if s("status") != "running" || agents::launched_transport(&c) != "sdk" || !(s("host") == here || s("host").is_empty()) {
            continue;
        }
        if util::tmux_sessions().contains(&util::chat_session(s("id"))) {
            continue;
        }
        if let Err(e) = sdk_start(shared, s("id")) {
            eprintln!("sdk: couldn't relaunch {}: {e}", s("id"));
        }
    }
}

fn registry_chats() -> Vec<Value> {
    let dir = util::agent_home().join("state").join("registry").join("chats");
    let mut out = vec![];
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.path().extension().and_then(|x| x.to_str()) == Some("json") {
            if let Some(v) = std::fs::read_to_string(e.path()).ok().and_then(|t| serde_json::from_str(&t).ok()) {
                out.push(v);
            }
        }
    }
    out
}

/** Whether the chat runs in SDK mode: it was launched so, and no tmux session drives it. */
fn is_sdk(chat: &Value) -> bool {
    let id = chat.get("id").and_then(Value::as_str).unwrap_or("");
    agents::launched_transport(chat) == "sdk" && !util::tmux_sessions().contains(&util::chat_session(id))
}

/** Whether starting the chat now means SDK mode: it runs so already, or it's stopped and its agent's
transport is sdk (a TUI chat resumes in SDK mode by its session id). */
fn starts_sdk(chat: &Value) -> bool {
    let id = chat.get("id").and_then(Value::as_str).unwrap_or("");
    is_sdk(chat) || (agents::transport(chat) == "sdk" && !util::tmux_sessions().contains(&util::chat_session(id)))
}

/** Starts (or finds running) the chat's SDK process: bin/chat `_sdk_launch` readies the folder and says the
command; a first prompt it hands back is sent as the first message. */
fn sdk_start(shared: &Arc<Shared>, chat_id: &str) -> Result<Arc<sdk::SdkChat>, String> {
    if let Some(c) = shared.sdk.running(chat_id) {
        return Ok(c);
    }
    let o = chat_tool(&["_sdk_launch", chat_id], "chat_start_timeout_secs", 300)?;
    let plan: Value = serde_json::from_str(o["stdout"].as_str().unwrap_or("")).map_err(|e| format!("_sdk_launch: {e}"))?;
    let argv: Vec<String> = plan["argv"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
    let envs: Vec<(String, String)> = plan["env"].as_object().map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect()).unwrap_or_default();
    let text = |k: &str| plan[k].as_str().filter(|v| !v.is_empty()).map(str::to_string);
    let id = text("id").unwrap_or_else(|| chat_id.to_string());
    let chat = shared.sdk.start(&id, &argv, plan["cwd"].as_str(), &envs, text("model"), text("mode"), text("effort"))?;
    if let Some(prompt) = text("prompt") {
        chat.send(&prompt, vec![])?;
    }
    shared.poke();
    Ok(chat)
}

/** Records a chat's model, mode or effort in the registry so a resume starts from it. */
fn sdk_remember(chat_id: &str, fields: Value) {
    let _ = chat_tool(&["_set", chat_id, "--json", &fields.to_string()], "chat_timeout_secs", 120);
}

fn transcript_loop(shared: &Arc<Shared>) {
    std::thread::sleep(config::ms("transcripts_poll_ms", 300));
    for c in shared.conns.lock().unwrap().iter() {
        let mut watches = c.watches.lock().unwrap();
        for (chat_id, w) in watches.iter_mut() {
            if let Some(id) = w.resolve.clone() {
                match registry_chat(&id).as_ref().and_then(agents::transcript_path) {
                    Some(p) => (w.path, w.resolve) = (p, None),
                    None => continue,
                }
            }
            let from = w.next_line;
            let entries = read_lines(w);
            if !entries.is_empty() {
                c.event(Event::Transcript { chat_id: chat_id.clone(), from, entries });
            }
        }
    }
}

fn answer(shared: &Arc<Shared>, conn: &Arc<Conn>, req: Request) {
    let id = req.id;
    let (result, error) = match handle(shared, conn, id, req.call) {
        Ok(v) => (Some(v), None),
        Err(e) => (None, Some(e)),
    };
    let _ = conn.tx.send(encode(&ServerMessage::Response(Response { id, result, error })));
}

pub(crate) fn serve(shared: Arc<Shared>, stream: UnixStream) {
    let (tx, rx) = channel::<String>();
    let Ok(mut out) = stream.try_clone() else { return };
    std::thread::spawn(move || {
        for line in rx {
            if out.write_all(line.as_bytes()).is_err() {
                break;
            }
        }
    });
    let conn = Arc::new(Conn {
        tx,
        subscribed: AtomicBool::new(false),
        can_host_exec: AtomicBool::new(false),
        host_exec_acks: AtomicBool::new(false),
        host_exec_ok_at: AtomicU64::new(0),
        host_exec_struck_at: AtomicU64::new(0),
        cursor: AtomicI64::new(0),
        watches: Mutex::new(HashMap::new()),
        applied_req_ids: Mutex::new(VecDeque::new()),
        dirty_acks: AtomicBool::new(false),
    });
    shared.conns.lock().unwrap().push(conn.clone());
    let mut sessions = ext::Sessions::new(shared.exts, shared.clone(), conn.tx.clone());
    // Each request has a thread of its own, so a slow one holds up no other; an extension says which of its own go one
    // at a time, in the order they came (keys typed close together could reach a shell swapped).
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let req: Request = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(e) => {
                // Not one of core's: an extension's, maybe.
                if serde_json::from_str::<ExtRequest>(&line).is_ok_and(|r| sessions.take(r)) {
                    continue;
                }
                let id = serde_json::from_str::<Value>(&line).ok().and_then(|v| v.get("id")?.as_u64()).unwrap_or(0);
                let _ = conn.tx.send(encode(&ServerMessage::Response(Response {
                    id,
                    result: None,
                    error: Some(format!("bad request: {e}")),
                })));
                continue;
            }
        };
        let (shared, conn) = (shared.clone(), conn.clone());
        std::thread::spawn(move || answer(&shared, &conn, req));
    }
    shared.conns.lock().unwrap().retain(|c| !Arc::ptr_eq(c, &conn));
    drop(sessions);
}

/** bin/chat with `args`, waiting up to the option `timeout_key` (else `default` seconds). */
fn chat_tool(args: &[&str], timeout_key: &str, default: u64) -> Result<Value, String> {
    bin_tool("chat", args, timeout_key, default)
}

fn bin_tool(name: &str, args: &[&str], timeout_key: &str, default: u64) -> Result<Value, String> {
    let tool = util::agent_box_dir().join("bin").join(name);
    let o = util::run(&tool.to_string_lossy(), args, &[], None, config::secs(timeout_key, default));
    if o.ok { Ok(json!({ "stdout": o.stdout })) } else { Err(o.message()) }
}

fn sc_tool(args: &[&str], path: Option<&str>) -> Result<Value, String> {
    let shim = util::agent_box_dir().join("shim").join("sc");
    let mut all = vec![shim.to_string_lossy().into_owned()];
    all.extend(args.iter().map(|s| s.to_string()));
    all.push("--json".into());
    let refs: Vec<&str> = all.iter().map(|s| s.as_str()).collect();
    let home = util::home();
    let cwd = path.map(|p| p.to_string()).unwrap_or_else(|| home.to_string_lossy().into_owned());
    let envs: Vec<(&str, &str)> = path.map(|p| vec![("SUPER_ENGINEERING_WORKTREE_PATH", p)]).unwrap_or_default();
    let o = util::run("python3", &refs, &envs, Some(&cwd), config::secs("sc_timeout_secs", 600));
    if o.ok {
        Ok(serde_json::from_str(&o.stdout).unwrap_or(json!({ "stdout": o.stdout })))
    } else {
        Err(o.message())
    }
}

/** A subagent's transcript next to its parent's: `<session>/subagents/agent-<id>.jsonl`, found by agent id
or by the `toolUseId` in its `.meta.json`. */
fn subagent_path(parent: &std::path::Path, agent: &str) -> Option<PathBuf> {
    let dir = parent.with_extension("").join("subagents");
    let direct = dir.join(format!("agent-{agent}.jsonl"));
    if direct.exists() {
        return Some(direct);
    }
    for e in std::fs::read_dir(&dir).ok()?.flatten() {
        let p = e.path();
        if p.to_string_lossy().ends_with(".meta.json") {
            let meta: Value = serde_json::from_str(&std::fs::read_to_string(&p).ok()?).ok()?;
            if meta.get("toolUseId").and_then(Value::as_str) == Some(agent) {
                return Some(PathBuf::from(p.to_string_lossy().replace(".meta.json", ".jsonl")));
            }
        }
    }
    None
}

pub(crate) fn registry_chat(chat_id: &str) -> Option<Value> {
    let dir = util::agent_home().join("state").join("registry").join("chats");
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with(chat_id) && name.ends_with(".json") {
            return serde_json::from_str(&std::fs::read_to_string(e.path()).ok()?).ok();
        }
    }
    None
}

/** The model as last built, else built now. */
fn current_model(shared: &Arc<Shared>) -> Model {
    if let Some(m) = shared.model.lock().unwrap().clone() {
        return m;
    }
    let states = shared.states.lock().unwrap().clone();
    let m = model::build(&shared.caches, &states, shared.last_seq.load(Ordering::SeqCst), &shared.sdk.snapshots());
    *shared.model.lock().unwrap() = Some(m.clone());
    m
}

enum Attempt {
    Reply(Value),
    /** It never took the offer, so it never got the command: another app may. */
    Skipped(&'static str),
    /** It got the command and may have run it, so no other app may. */
    Unanswered(&'static str),
}

/** Relays a `host_exec` through one connected app. An app that can ack is offered the request first and gets
the command only once it acks; one that doesn't within `ack_wait` is passed over (and ranks last for `strike`).
The command itself is sent to one app at most, so it never runs twice. None when no app can relay. */
#[allow(clippy::too_many_arguments)]
fn relay_host_exec(
    shared: &Arc<Shared>,
    here: &str,
    target: &str,
    cmd: &str,
    cwd: Option<&str>,
    timeout_secs: Option<u64>,
    env: Option<&HashMap<String, String>>,
    ack_wait: Duration,
    strike: Duration,
) -> Option<Result<Value, String>> {
    use std::time::Instant;
    let apps: Vec<Arc<Conn>> = lock_or_recover(&shared.conns)
        .iter()
        .filter(|c| c.subscribed.load(Ordering::SeqCst) && c.can_host_exec.load(Ordering::SeqCst))
        .cloned()
        .collect();
    if apps.is_empty() {
        return None;
    }
    let cands: Vec<bridge::Candidate> = apps
        .iter()
        .map(|c| bridge::Candidate {
            acks: c.host_exec_acks.load(Ordering::SeqCst),
            ok_at: c.host_exec_ok_at.load(Ordering::SeqCst),
            struck_at: c.host_exec_struck_at.load(Ordering::SeqCst),
        })
        .collect();
    let order = bridge::order(&cands, util::now() as u64, strike.as_secs());
    // All offers together get 2.5 acks' time: callers stop waiting 30 s after the command's own timeout.
    let offers_end = Instant::now() + ack_wait * 5 / 2;
    let mut why = "no app answered";
    for (n, &i) in order.iter().enumerate() {
        let conn = &apps[i];
        let last = n + 1 == order.len();
        // Unique across daemon restarts: an app resends what it had queued when it reconnects.
        let seq = shared.next_host_exec.fetch_add(1, Ordering::SeqCst);
        let req_id = format!("hx-{here}-{}-{seq}", std::process::id());
        let (tx, rx) = channel::<bridge::Msg>();
        lock_or_recover(&shared.host_exec_waiters).insert(req_id.clone(), tx);
        let taken = if cands[i].acks {
            conn.event(Event::HostExecOffer { req_id: req_id.clone() });
            let until = if last { offers_end } else { offers_end.min(Instant::now() + ack_wait) };
            await_msg(shared, conn, &rx, until).map(|_| ())
        } else {
            Ok(())
        };
        let attempt = match taken {
            Err(Lost::Closed) => Attempt::Skipped("an app's connection closed"),
            Err(Lost::Late) => Attempt::Skipped("an app didn't acknowledge the request"),
            Ok(()) => {
                conn.event(Event::HostExecRequest {
                    req_id: req_id.clone(),
                    target_host: target.to_string(),
                    cmd: cmd.to_string(),
                    cwd: cwd.map(str::to_string),
                    timeout_secs,
                    env: env.cloned(),
                });
                // The app itself waits 15 s past the command's timeout.
                match await_msg(shared, conn, &rx, Instant::now() + Duration::from_secs(timeout_secs.unwrap_or(120).saturating_add(17))) {
                    Ok(bridge::Msg::Reply(v)) => Attempt::Reply(v),
                    Ok(bridge::Msg::Ack) | Err(Lost::Late) => Attempt::Unanswered("the app took the request and never answered"),
                    Err(Lost::Closed) => Attempt::Unanswered("the app's connection closed mid-request"),
                }
            }
        };
        lock_or_recover(&shared.host_exec_waiters).remove(&req_id);
        let now = util::now() as u64;
        match attempt {
            Attempt::Reply(v) => {
                conn.host_exec_ok_at.store(now, Ordering::SeqCst);
                conn.host_exec_struck_at.store(0, Ordering::SeqCst);
                shared.bridge.ok(target, now);
                return Some(Ok(v));
            }
            Attempt::Skipped(w) => {
                conn.host_exec_struck_at.store(now, Ordering::SeqCst);
                why = w;
            }
            Attempt::Unanswered(w) => {
                conn.host_exec_struck_at.store(now, Ordering::SeqCst);
                why = w;
                break;
            }
        }
    }
    let since = shared.bridge.failed(target, why, util::now() as u64);
    Some(Err(format!("host_exec to '{target}' timed out waiting for a.box bridge: {why}{since}")))
}

enum Lost {
    Closed,
    Late,
}

/** The next message about a relayed request from `conn`, until `until` or its connection closes. */
fn await_msg(shared: &Arc<Shared>, conn: &Arc<Conn>, rx: &std::sync::mpsc::Receiver<bridge::Msg>, until: std::time::Instant) -> Result<bridge::Msg, Lost> {
    loop {
        let left = until.saturating_duration_since(std::time::Instant::now());
        match rx.recv_timeout(left.min(Duration::from_millis(250))) {
            Ok(m) => return Ok(m),
            Err(_) if left.is_zero() => return Err(Lost::Late),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err(Lost::Closed),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if !lock_or_recover(&shared.conns).iter().any(|c| Arc::ptr_eq(c, conn)) {
                    return Err(Lost::Closed);
                }
            }
        }
    }
}

fn handle(shared: &Arc<Shared>, conn: &Arc<Conn>, req_id: u64, call: Call) -> Result<Value, String> {
    let result = match call {
        Call::Hello { .. } => {
            let here = hosts::here();
            return Ok(json!({
                "version": PROTOCOL_VERSION, "host": here, "host_id": here, "label": hosts::label(&here),
                "build": env!("CARGO_PKG_VERSION"), "commit": env!("AGENT_BOXD_COMMIT"),
                // rust/app/bundle.sh ends a daemon that lacks an extension the new build has.
                "extensions": shared.exts.iter().map(|e| e.name()).collect::<Vec<_>>(), "pid": std::process::id(),
            }));
        }
        Call::Subscribe { from_seq } => {
            conn.event(Event::Model(current_model(shared)));
            let last = shared.last_seq.load(Ordering::SeqCst);
            if let Some(from) = from_seq {
                if let Ok(db) = db::open() {
                    let max = config::count("subscribe_replay_max", 1000) as i64;
                    for e in db::since(&db, from, max).into_iter().filter(|e| e.seq <= last) {
                        conn.event(Event::Hook(e));
                    }
                }
            }
            conn.cursor.store(last, Ordering::SeqCst);
            conn.subscribed.store(true, Ordering::SeqCst);
            return Ok(json!({ "last_seq": last }));
        }
        Call::TranscriptRead { chat_id, from, tail, before } => {
            // `sub:PARENT:AGENT`: a subagent's transcript, beside its parent's (AGENT is its id or the
            // tool_use id that started it).
            let (lookup, agent) = match chat_id.strip_prefix("sub:").and_then(|r| r.split_once(':')) {
                Some((parent, agent)) => (parent.to_string(), Some(agent.to_string())),
                None => (chat_id.clone(), None),
            };
            let chat = registry_chat(&lookup).ok_or("no such chat")?;
            let reg_id = chat.get("id").and_then(|v| v.as_str()).unwrap_or(&lookup).to_string();
            let kind = agents::of(&chat);
            let codex = agents::format(&kind) == "codex";
            if !codex && chat.get("dir").and_then(Value::as_str).is_none() {
                return Err("chat has no folder".into());
            }
            let found = agents::transcript_path(&chat);
            let mut path = found.clone().unwrap_or_default();
            let id = match &agent {
                // A Codex subagent is a session of its own (AGENT: its thread id).
                Some(a) if codex => {
                    path = crate::codex::find_rollout(&agents::sessions_dir(&kind), a).ok_or("no transcript for that subagent yet")?;
                    chat_id.clone()
                }
                Some(a) => {
                    path = subagent_path(&path, a).ok_or("no transcript for that subagent yet")?;
                    chat_id.clone()
                }
                None => reg_id.clone(),
            };
            let mut w = Watch::new(path.clone(), agents::parser(&kind));
            if found.is_none() && agent.is_none() {
                w.resolve = Some(reg_id);
            }
            let prefix = if agent.is_none() { handoff_prefix(&chat) } else { vec![] };
            let plen = prefix_len(&prefix);
            // An older page: lines before `before`, leaving the watch alone.
            if let Some(b) = before {
                let n = tail.unwrap_or(config::count("transcript_page", 600));
                let start = b.saturating_sub(n);
                let mut entries = read_prefix_range(&prefix, start, b);
                if b > plen && !path.as_os_str().is_empty() {
                    let starts = line_starts(&path);
                    entries.extend(read_range(&path, &starts, start.saturating_sub(plen), b - plen, &w.parse));
                }
                return Ok(json!({ "entries": entries, "from": start }));
            }
            let starts = if path.as_os_str().is_empty() { vec![0] } else { line_starts(&path) };
            let cur_total = starts.len().saturating_sub(1);
            let total = plen + cur_total;
            let start = match tail.filter(|_| from == 0) {
                Some(n) => total.saturating_sub(n),
                None => from,
            };
            let mut entries = read_prefix_range(&prefix, start, total);
            if total > plen && !path.as_os_str().is_empty() {
                entries.extend(read_range(&path, &starts, start.saturating_sub(plen), cur_total, &w.parse));
            }
            w.offset = starts[cur_total];
            w.next_line = total;
            let next = w.next_line;
            conn.watches.lock().unwrap().insert(id, w);
            return Ok(json!({ "entries": entries, "from": start, "next": next, "path": path }));
        }
        Call::TranscriptUnwatch { chat_id } => {
            conn.watches.lock().unwrap().retain(|k, _| !k.starts_with(&chat_id));
            return Ok(json!({}));
        }
        Call::ChatNew { name, kind, branch, base, dir, repo, prompt, model, agent, auto_name, scope, idempotent_scope } => {
            let agent_name = agent.clone().filter(|a| !a.is_empty()).unwrap_or_else(|| config::text("default_agent", "claude"));
            let via_sdk = agents::get(&agent_name, "transport").and_then(|v| v.as_str().map(str::to_string)).as_deref() == Some("sdk");
            let mut args: Vec<String> = vec!["new".into(), name, "--kind".into(), kind];
            if auto_name {
                args.push("--auto-name".into());
            }
            if idempotent_scope {
                args.push("--idempotent-scope".into());
            }
            for (flag, v) in [("--branch", branch), ("--base", base), ("--dir", dir), ("--repo", repo),
                              ("--prompt", prompt), ("--model", model), ("--agent", agent), ("--scope", scope)] {
                if let Some(v) = v.filter(|v| !v.is_empty()) {
                    args.push(flag.into());
                    args.push(v);
                }
            }
            let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
            let out = chat_tool(&refs, "chat_new_timeout_secs", 900)?;
            // An SDK chat: bin/chat made its record and folder; its process (and first prompt) start here.
            if via_sdk {
                let id = out["stdout"].as_str().unwrap_or("").split_whitespace().next().unwrap_or("").to_string();
                if !id.is_empty() {
                    sdk_start(shared, &id)?;
                }
            }
            Ok(out)
        }
        Call::History { limit } => {
            let limit = limit.unwrap_or(config::count("history_limit", 200));
            return Ok(history(limit, None));
        }
        Call::HistoryQuery { limit, host } => {
            let limit = limit.unwrap_or(config::count("history_limit", 200));
            return Ok(history(limit, host.as_deref()));
        }
        Call::ChatFork { chat_id } => {
            let out = chat_tool(&["fork", &chat_id], "chat_timeout_secs", 120)?;
            let id = out["stdout"].as_str().unwrap_or("").split_whitespace().next().unwrap_or("").to_string();
            if registry_chat(&id).as_ref().is_some_and(is_sdk) {
                sdk_start(shared, &id)?;
            }
            Ok(out)
        }
        // A running SDK chat changes model by a control request, as a /model line does; others go through bin/chat.
        Call::ChatModel { chat_id, model } if shared.sdk.running(&chat_id).is_some() => {
            handle(shared, conn, req_id, Call::ChatControl { chat_id, request: json!({ "subtype": "set_model", "model": model }) })
        }
        Call::ChatModel { chat_id, model } => chat_tool(&["model", &chat_id, &model], "chat_start_timeout_secs", 300),
        Call::ChatPermissions { chat_id, skip } => {
            chat_tool(&["permissions", &chat_id, if skip { "skip" } else { "ask" }], "chat_start_timeout_secs", 300)
        }
        Call::ChatHandoff { chat_id, agent, model } => {
            let mut args = vec!["handoff", chat_id.as_str(), "--agent", agent.as_str()];
            if let Some(m) = model.as_deref().filter(|m| !m.is_empty()) {
                args.extend(["--model", m]);
            }
            chat_tool(&args, "chat_new_timeout_secs", 900)
        }
        Call::ChatStart { chat_id } => {
            if registry_chat(&chat_id).as_ref().is_some_and(starts_sdk) {
                if shared.sdk.running(&chat_id).is_none() {
                    chat_tool(&["start", &chat_id], "chat_start_timeout_secs", 300)?;
                    sdk_start(shared, &chat_id)?;
                }
                Ok(json!({}))
            } else {
                chat_tool(&["start", &chat_id], "chat_start_timeout_secs", 300)
            }
        }
        Call::ChatStop { chat_id } => {
            shared.sdk.stop(&chat_id);
            chat_tool(&["stop", &chat_id], "chat_timeout_secs", 120)
        }
        Call::ChatArchive { chat_id } => {
            shared.sdk.stop(&chat_id);
            chat_tool(&["archive", &chat_id], "chat_timeout_secs", 120)
        }
        Call::ChatControl { chat_id, request } => {
            let c = shared.sdk.running(&chat_id).ok_or("the chat isn't running")?;
            let r = c.request(request.clone())?;
            // What was set outlives the process: a resume starts from it.
            let mut remember = Map::new();
            match request.get("subtype").and_then(Value::as_str) {
                Some("set_model") => {
                    remember.insert("model".into(), r.get("model").or(request.get("model")).cloned().unwrap_or(Value::Null));
                }
                Some("set_permission_mode") => {
                    remember.insert("mode".into(), r.get("mode").or(request.get("mode")).cloned().unwrap_or(Value::Null));
                }
                Some("apply_flag_settings") => {
                    if let Some(e) = request.pointer("/settings/effortLevel") {
                        remember.insert("effort".into(), e.clone());
                    }
                }
                _ => {}
            }
            if !remember.is_empty() {
                sdk_remember(&chat_id, Value::Object(remember));
            }
            Ok(r)
        }
        Call::ChatAnswer { chat_id, request_id, response } => {
            let c = shared.sdk.running(&chat_id).ok_or("the chat isn't running")?;
            c.answer(request_id.as_deref(), response.clone())?;
            if let Some(mode) = response.get("updatedPermissions").and_then(Value::as_array).and_then(|a| {
                a.iter().find(|p| p.get("type").and_then(Value::as_str) == Some("setMode")).and_then(|p| p.get("mode")).cloned()
            }) {
                sdk_remember(&chat_id, json!({ "mode": mode }));
            }
            Ok(json!({}))
        }
        Call::ChatRename { chat_id, name } => chat_tool(&["rename", &chat_id, &name], "chat_timeout_secs", 120),
        Call::ChatMove { chat_id, to, scope, dry_run } => {
            let mut args = vec!["move", chat_id.as_str(), "--to", to.as_str()];
            if let Some(s) = scope.as_deref() {
                args.extend(["--scope", s]);
            }
            if dry_run {
                args.push("--dry-run");
            }
            chat_tool(&args, "chat_move_timeout_secs", 1800)
        }
        Call::TestLocal { chat_id, branch, repo, from } => {
            let mut args = vec!["test-local".to_string()];
            args.extend(chat_id);
            for (flag, v) in [("--branch", branch), ("--repo", repo), ("--from", from)] {
                if let Some(v) = v.filter(|v| !v.is_empty()) {
                    args.extend([flag.to_string(), v]);
                }
            }
            let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
            chat_tool(&refs, "chat_move_timeout_secs", 1800)
        }
        Call::StackStart { chat_id } => {
            let session = format!("stack-{}", &chat_id[..chat_id.len().min(8)]);
            let chat = util::agent_box_dir().join("bin").join("chat");
            let cmd = format!("{} stack-start {}", chat.display(), chat_id);
            let o = util::run("tmux", &["new-session", "-d", "-s", &session, &cmd], &[], None, util::tmux_wait());
            if o.ok { Ok(json!({ "session": session })) } else { Err(o.message()) }
        }
        Call::ChatSend { chat_id, text } => {
            // Pasted as one bracketed paste, then Enter: Claude Code sees exactly where the paste ends, so
            // the Enter submits it with no wait (typing it in took a half-second pause and a Python start).
            let target = format!("={}:", util::chat_session(&chat_id));
            let ok = |args: &[&str]| util::run("tmux", args, &[], None, util::tmux_wait() * 2).ok;
            let chat = registry_chat(&chat_id);
            let kind = chat.as_ref().map(agents::of).unwrap_or_else(|| "claude".into());
            if chat.as_ref().is_some_and(is_sdk) || (chat.as_ref().is_some_and(starts_sdk) && config::flag("send_resumes", true)) {
                // A slash command that picks a model (what a /model line meant in the TUI) is a control request.
                if let Some(model) = text.trim().strip_prefix("/model ").map(str::trim).filter(|m| !m.is_empty() && !m.contains(' ')) {
                    return handle(shared, conn, req_id, Call::ChatControl { chat_id, request: json!({ "subtype": "set_model", "model": model }) });
                }
                // A stopped chat resumes first (as `bin/chat send` does for a TUI one), in SDK mode.
                if shared.sdk.running(&chat_id).is_none() {
                    handle(shared, conn, req_id, Call::ChatStart { chat_id: chat_id.clone() })?;
                }
                let c = sdk_start(shared, &chat_id)?;
                c.send(text.trim(), vec![])?;
                return Ok(json!({}));
            }
            if !ok(&["has-session", "-t", &target]) {
                // Not running: bin/chat resumes it first (send_resumes), which can take a while for a long chat.
                return chat_tool(&["send", &chat_id, &text], "chat_send_timeout_secs", 150);
            }
            let prompt = agents::text(&kind, "prompt_char", "❯");
            // A chat just started (opened, or relaunched after a restart) loses or keeps unsent what lands before
            // it draws its input box: wait for the box. One up a while that shows a menu takes it as always.
            let capture = || util::run("tmux", &["capture-pane", "-p", "-e", "-t", &target], &[], None, util::tmux_wait()).stdout;
            let started = util::run("tmux", &["display-message", "-p", "-t", &target, "#{session_created}"], &[], None, util::tmux_wait()).stdout;
            let up_for = util::now() - started.trim().parse::<f64>().unwrap_or(0.);
            let ready_wait = config::secs("send_ready_wait_secs", 60).as_secs_f64();
            if up_for < ready_wait {
                let until = std::time::Instant::now() + std::time::Duration::from_secs_f64(ready_wait - up_for);
                while std::time::Instant::now() < until && !model::input_ready(&capture(), &kind, &prompt) {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            }
            let slash = text.trim_start().starts_with('/');
            if slash {
                model::expect_screen(&chat_id);
            }
            let buf = format!("abx-{}", &chat_id[..chat_id.len().min(8)]);
            if !(ok(&["set-buffer", "-b", &buf, "--", &text]) && ok(&["paste-buffer", "-p", "-d", "-b", &buf, "-t", &target])) {
                return Err("couldn't type into the chat".into());
            }
            // Claude Code can drop an Enter that lands while it's still taking the paste in: press it, then
            // again (a few times at most) while the prompt line still holds the text. Not for a slash command:
            // it can open a menu (/artifacts, /model, /mcp), where another Enter picks its first entry.
            let paste_wait = if slash && text.len() <= 32 { Duration::from_millis(40) } else { config::ms("send_paste_wait_ms", 150) };
            std::thread::sleep(paste_wait);
            let tries = if slash { 1 } else { config::count("send_enter_tries", 4).max(1) };
            let head: String = text.trim().lines().next().unwrap_or("").chars().take(20).collect();
            for attempt in 0..tries {
                if !ok(&["send-keys", "-t", &target, "C-m"]) {
                    return Err("couldn't submit the message".into());
                }
                if attempt + 1 == tries {
                    break;
                }
                std::thread::sleep(config::ms("send_enter_wait_ms", 350));
                if prompt.is_empty() {
                    break;
                }
                let pane = capture();
                // A menu's selected row starts with the prompt too: retry only while the input holds this text.
                if model::typed_input(&pane, &prompt).is_none_or(|t| t.is_empty() || !t.starts_with(&head)) {
                    break;
                }
            }
            // A slash command may open an interactive menu (/mcp, /model, /artifacts): wake `model_loop`
            // urgently so the live screen opens as soon as the agent draws it.
            if slash {
                let shared = shared.clone();
                std::thread::spawn(move || {
                    for ms in [50, 120, 250] {
                        std::thread::sleep(Duration::from_millis(ms));
                        shared.poke_now();
                    }
                });
            }
            // A new Codex or Antigravity chat's session starts with its first message: record it now.
            if chat.as_ref().is_some_and(|c| (agents::format(&kind) == "codex" || agents::text(&kind, "session", "") == "discovered") && c.get("session_id").is_none()) {
                let _ = chat_tool(&["_session", &chat_id, "--background"], "chat_session_timeout_secs", 10);
            }
            Ok(json!({}))
        }
        Call::ChatKeys { chat_id, keys } => {
            // An SDK chat has no keys: Escape stops the turn, anything else has no meaning there.
            if registry_chat(&chat_id).as_ref().is_some_and(is_sdk) {
                if keys.iter().any(|k| k == "Escape") {
                    if let Some(c) = shared.sdk.running(&chat_id) {
                        c.interrupt()?;
                    }
                }
                return Ok(json!({ "restored": null }));
            }
            let target = format!("={}:", util::chat_session(&chat_id));
            let kind = registry_chat(&chat_id).as_ref().map(agents::of).unwrap_or_else(|| "claude".into());
            let prompt = agents::text(&kind, "prompt_char", "❯");
            let typed = || model::typed_input(&util::run("tmux", &["capture-pane", "-p", "-e", "-t", &target], &[], None, util::tmux_wait()).stdout, &prompt).unwrap_or_default();
            let clear: Vec<String> = agents::get(&kind, "clear_input_keys").and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
            let watch = keys == ["Escape"] && !clear.is_empty() && !prompt.is_empty() && typed().is_empty();
            let mut args = vec!["send-keys", "-t", target.as_str()];
            args.extend(keys.iter().map(|k| k.as_str()));
            let o = util::run("tmux", &args, &[], None, util::tmux_wait() * 2);
            // Esc right after a message is sent takes it back: Claude Code drops it from the conversation and
            // puts it back in its input, where the next message would be appended to it. Clear it there and
            // say what it began with, for the app to put the message back in its own box.
            let mut restored = None;
            if o.ok && watch {
                let until = std::time::Instant::now() + config::ms("escape_restore_wait_ms", 1200);
                while std::time::Instant::now() < until {
                    std::thread::sleep(std::time::Duration::from_millis(150));
                    let t = typed();
                    if !t.is_empty() {
                        // Its first line goes last: press until that's gone.
                        for _ in 0..config::count("clear_input_rounds", 20) {
                            let mut args = vec!["send-keys", "-t", target.as_str()];
                            args.extend(std::iter::repeat_n(clear.iter().map(|k| k.as_str()), 10).flatten());
                            util::run("tmux", &args, &[], None, util::tmux_wait() * 2);
                            std::thread::sleep(std::time::Duration::from_millis(100));
                            if typed().is_empty() {
                                break;
                            }
                        }
                        restored = Some(t);
                        break;
                    }
                }
            }
            // Esc ends the turn, and no hook says so: the chat is idle from here.
            if o.ok && keys == ["Escape"] && config::flag("escape_marks_idle", true) {
                let sid = registry_chat(&chat_id).as_ref().and_then(agents::session_key).unwrap_or(chat_id.clone());
                shared.states.lock().unwrap().insert(sid, ("idle".into(), None));
            }
            if o.ok { Ok(json!({ "restored": restored })) } else { Err(o.message()) }
        }
        Call::SectionCreate { name } => sc_tool(&["section", "create", &name, "--manual"], None),
        Call::SectionCollapse { id, collapsed } => {
            sc_tool(&["section", "edit", &id, "--collapsed", if collapsed { "true" } else { "false" }], None)
        }
        Call::WorktreeSetTarget { path, branch } => sc_tool(&["worktree", "set-target-branch", &branch], Some(&path)),
        Call::WorktreeCreateWith { repo, branch, base, name } => {
            let mut args = vec!["worktree", "create", "--project", repo.as_str(), "--branch", branch.as_str()];
            if let Some(b) = base.as_deref().filter(|b| !b.is_empty()) {
                args.extend(["--base", b]);
            }
            if let Some(n) = name.as_deref().filter(|n| !n.is_empty()) {
                args.extend(["--worktree-name", n]);
            }
            sc_tool(&args, None)
        }
        Call::SectionRename { id, name } => sc_tool(&["section", "edit", &id, "--name", &name], None),
        Call::SectionDelete { id } => sc_tool(&["section", "delete", &id], None),
        Call::SectionAssign { path, section } => match section {
            Some(s) => sc_tool(&["section", "assign", &s], Some(&path)),
            None => sc_tool(&["section", "unassign"], Some(&path)),
        },
        Call::WorktreeDelete { path } => {
            let ws = sc_tool(&["workspace", "list"], None)?;
            let id = find_item_id(&ws, &path).ok_or("no such worktree")?;
            // The app confirms first, saying uncommitted changes go with the folder.
            sc_tool(&["worktree", "delete", &id, "--force"], None)
        }
        Call::WorktreeMove { path, section, before } => {
            let ws = sc_tool(&["workspace", "list"], None)?;
            let id = find_item_id(&ws, &path).ok_or("no such worktree")?;
            let section = section.unwrap_or_else(|| "none".into());
            let mut args = vec!["worktree", "move", id.as_str(), "--section", section.as_str()];
            if let Some(b) = before.as_deref() {
                args.extend(["--before", b]);
            }
            sc_tool(&args, None)
        }
        Call::WorktreeLabel { path, label } => {
            let ws = sc_tool(&["workspace", "list"], None)?;
            let id = find_item_id(&ws, &path).ok_or("no such worktree")?;
            sc_tool(&["worktree", "set-label", &id, &label], None)
        }
        Call::WorktreeRenameBranch { path, branch } => sc_tool(&["worktree", "rename-branch", &branch], Some(&path)),
        Call::WorktreeCreate { repo, branch } => sc_tool(&["worktree", "create", "--project", &repo, "--branch", &branch], None),
        Call::Exec { cmd, cwd, timeout_secs } => {
            return run_local_exec(&cmd, cwd.as_deref(), timeout_secs, None);
        }
        Call::HostExec { host, cmd, cwd, timeout_secs, env } => {
            let here = hosts::here();
            let target = if host.is_empty() || host == "local" { here.clone() } else { host };
            if target == here {
                return run_local_exec(&cmd, cwd.as_deref(), timeout_secs, env.as_ref());
            }
            let (ack_wait, strike) = (config::ms("host_exec_ack_ms", 5000), config::secs("host_exec_strike_secs", 300));
            if let Some(res) = relay_host_exec(shared, &here, &target, &cmd, cwd.as_deref(), timeout_secs, env.as_ref(), ack_wait, strike) {
                return res;
            }
            // Fallback when no app is subscribed (e.g. CLI on Mac calling box while a.box.app is closed):
            // use direct SSH if configured for `target`.
            let ssh_target = hosts::resolved()
                .get("hosts")
                .and_then(|h| h.get(&target))
                .and_then(|h| h.get("ssh"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if let Some(ssh_host) = ssh_target {
                let t0 = std::time::Instant::now();
                let mut exports = String::new();
                if let Some(map) = env.as_ref() {
                    for (k, v) in map {
                        if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                            exports.push_str(&format!("export {k}='{}'; ", v.replace('\'', "'\\''")));
                        }
                    }
                }
                let cd_prefix = match cwd.as_deref() {
                    Some(d) if !d.is_empty() => {
                        let expanded = if let Some(rest) = d.strip_prefix("~/") {
                            format!("$HOME/'{}'", rest.replace('\'', "'\\''"))
                        } else if d == "~" {
                            "$HOME".into()
                        } else {
                            format!("'{}'", d.replace('\'', "'\\''"))
                        };
                        format!("cd {expanded} && ")
                    }
                    _ => String::new(),
                };
                let remote_cmd = format!("{exports}{cd_prefix}{cmd}");
                let timeout = Duration::from_secs(timeout_secs.unwrap_or(120));
                let o = util::run(
                    "ssh",
                    &["-o", "BatchMode=yes", "-o", "ConnectTimeout=10", &ssh_host, "bash", "-lc", &remote_cmd],
                    &[],
                    None,
                    timeout,
                );
                let duration_ms = t0.elapsed().as_millis() as u64;
                return Ok(json!({
                    "ok": o.ok,
                    "host": target,
                    "code": o.code,
                    "stdout": o.stdout,
                    "stderr": o.stderr,
                    "duration_ms": duration_ms,
                }));
            }
            let since = shared.bridge.failed(&target, "no a.box app connected", util::now() as u64);
            return Err(format!("host '{target}' is not reachable (open a.box.app on your Mac to bridge box <-> mac){since}"));
        }
        Call::HostExecAck { req_id } => {
            if let Some(tx) = lock_or_recover(&shared.host_exec_waiters).get(&req_id).cloned() {
                let _ = tx.send(bridge::Msg::Ack);
            }
            return Ok(json!({ "ok": true }));
        }
        Call::HostExecReply { req_id, ok, code, stdout, stderr, duration_ms, error } => {
            if let Some(tx) = lock_or_recover(&shared.host_exec_waiters).remove(&req_id) {
                let mut payload = json!({
                    "ok": ok,
                    "code": code,
                    "stdout": stdout,
                    "stderr": stderr,
                    "duration_ms": duration_ms,
                });
                if let Some(err) = error {
                    payload["error"] = Value::String(err);
                }
                let _ = tx.send(bridge::Msg::Reply(payload));
            }
            return Ok(json!({ "ok": true }));
        }
        Call::HooksInstall { agent } => bin_tool("agent-hooks", &[&agent], "hooks_timeout_secs", 60),
        Call::EnvPush { host } => {
            let args: Vec<&str> = host.as_deref().into_iter().collect();
            bin_tool("env-push", &args, "env_push_timeout_secs", 300)
        }
        Call::SyncNow => {
            util::spawn_detached(&util::agent_box_dir().join("bin").join("sync-worker"), &[]).map_err(|e| e.to_string())?;
            return Ok(json!({}));
        }
        Call::WipList { path } => {
            let mut args = vec!["_wip_list"];
            if let Some(p) = path.as_deref() {
                args.extend(["--path", p]);
            }
            let out = chat_tool(&args, "wip_timeout_secs", 120)?;
            let text = out.get("stdout").and_then(Value::as_str).unwrap_or("[]");
            return Ok(json!({ "wips": serde_json::from_str::<Value>(text).unwrap_or(json!([])) }));
        }
        Call::WipRestore { path, from } => {
            let mut args = vec![path.as_str()];
            if let Some(f) = from.as_deref() {
                args.extend(["--from", f]);
            }
            bin_tool("wip-restore", &args, "wip_timeout_secs", 120)
        }
        Call::ConfigGet => {
            let agents: serde_json::Map<String, Value> = agents::names().into_iter().map(|a| {
                let v = agents::merged(&a);
                (a, v)
            }).collect();
            return Ok(json!({
                "options": config::all(), "agents": agents, "resolved": hosts::resolved(), "host_id": hosts::here(),
            }));
        }
        Call::HookEvents { session_id, from_seq, since, limit } => {
            let db = db::open().map_err(|e| e.to_string())?;
            let limit = limit.unwrap_or(config::count("hook_events_limit", 1000));
            let events = db::query(&db, session_id.as_deref(), from_seq, since, limit as i64);
            return Ok(json!({ "events": events, "last_seq": shared.last_seq.load(Ordering::SeqCst) }));
        }
        Call::InboxPost { title, text, chat, source, key, force } => {
            let db = db::open().map_err(|e| e.to_string())?;
            let post = db::Post { title: &title, text: &text, chat: chat.as_deref(), source: source.as_deref(),
                                  key: key.as_deref(), force };
            let (id, changed) = db::inbox_post(&db, &post, util::now()).map_err(|e| e.to_string())?;
            shared.poke();
            return Ok(json!({ "id": id, "changed": changed }));
        }
        Call::InboxRead { ids, chat, all } => {
            let db = db::open().map_err(|e| e.to_string())?;
            let read = db::inbox_read(&db, &ids, chat.as_deref(), None, all, util::now());
            shared.poke();
            return Ok(json!({ "read": read }));
        }
        Call::FactorySnapshot => {
            let db = db::open().map_err(|e| e.to_string())?;
            return Ok(serde_json::to_value(factory::snapshot(&db, util::now())).unwrap_or(Value::Null));
        }
        Call::FactoryUpsertFeature { id, name, slug, section_id, orch_chat_id, orch_state, orch_log_entry, meta } => {
            factory::validate_orch_chat_id(
                &util::agent_home().join("state").join("registry").join("chats"),
                orch_chat_id.as_deref(),
            )?;
            let db = db::open().map_err(|e| e.to_string())?;
            let rev = factory::upsert_feature(
                &db,
                &factory::FeatureUpsert {
                    id: &id,
                    name: &name,
                    slug: slug.as_deref(),
                    section_id: section_id.as_deref(),
                    orch_chat_id: orch_chat_id.as_deref(),
                    orch_state: orch_state.as_deref(),
                    orch_log_entry: orch_log_entry.as_deref(),
                    meta: meta.as_ref(),
                },
                util::now(),
            )
            .map_err(|e| e.to_string())?;
            shared.poke_now();
            return Ok(json!({ "ok": true, "rev": rev }));
        }
        Call::FactoryUpsertLeg {
            id, feature_id, title, worktree_path, branch, repo, phase, round,
            mr_number, mr_url, ci, worker, detail, scenarios_done, scenarios_total, note, meta,
        } => {
            let db = db::open().map_err(|e| e.to_string())?;
            let (changed, rev) = factory::upsert_leg(
                &db,
                &factory::LegUpsert {
                    id: &id,
                    feature_id: &feature_id,
                    title: &title,
                    worktree_path: worktree_path.as_deref(),
                    branch: branch.as_deref(),
                    repo: repo.as_deref(),
                    phase: &phase,
                    round,
                    mr_number,
                    mr_url: mr_url.as_deref(),
                    ci: ci.as_deref(),
                    worker: worker.as_deref(),
                    detail: detail.as_deref(),
                    scenarios_done,
                    scenarios_total,
                    note: note.as_deref(),
                    meta: meta.as_ref(),
                },
                util::now(),
            )
            .map_err(|e| e.to_string())?;
            shared.poke_now();
            return Ok(json!({ "ok": true, "phase_changed": changed, "rev": rev }));
        }
        Call::FactoryReorderFeatures { order } => {
            let db = db::open().map_err(|e| e.to_string())?;
            let rev = factory::reorder_features(&db, &order).map_err(|e| e.to_string())?;
            shared.poke_now();
            return Ok(json!({ "ok": true, "rev": rev }));
        }
        Call::FactoryDeleteLeg { id } => {
            let db = db::open().map_err(|e| e.to_string())?;
            let (deleted, rev) = factory::delete_leg(&db, &id).map_err(|e| e.to_string())?;
            shared.poke_now();
            return Ok(json!({ "ok": true, "deleted": deleted, "rev": rev }));
        }
        Call::FactoryDeleteFeature { id } => {
            let db = db::open().map_err(|e| e.to_string())?;
            let (deleted, rev) = factory::delete_feature(&db, &id).map_err(|e| e.to_string())?;
            shared.poke_now();
            return Ok(json!({ "ok": true, "deleted": deleted, "rev": rev }));
        }
        Call::FactoryNeedPost { id, leg_id, feature_id, title, problem, options, recommend } => {
            let db = db::open().map_err(|e| e.to_string())?;
            let rev = factory::need_post(
                &db, &id, &leg_id, &feature_id, &title, problem.as_deref(), &options, recommend.as_deref(), util::now(),
            )
            .map_err(|e| e.to_string())?;
            shared.poke_now();
            return Ok(json!({ "ok": true, "rev": rev }));
        }
        Call::FactoryNeedResolve { id, resolution, next_phase, note } => {
            let db = db::open().map_err(|e| e.to_string())?;
            let (resolved, rev) = factory::need_resolve(
                &db, &id, &resolution, next_phase.as_deref(), note.as_deref(), util::now(),
            )
            .map_err(|e| e.to_string())?;
            shared.poke_now();
            return Ok(json!({ "ok": true, "resolved": resolved, "rev": rev }));
        }
        Call::FactoryNeedMarkRaised { id, chat_id } => {
            let db = db::open().map_err(|e| e.to_string())?;
            let rev = factory::need_mark_raised(&db, &id, &chat_id).map_err(|e| e.to_string())?;
            shared.poke_now();
            return Ok(json!({ "ok": true, "rev": rev }));
        }
        Call::FactoryClaimLeg { leg_id, owner, kind, ttl_secs } => {
            let db = db::open().map_err(|e| e.to_string())?;
            match factory::claim_leg(&db, &leg_id, &owner, &kind, ttl_secs, util::now()).map_err(|e| e.to_string())? {
                Ok(rev) => {
                    shared.poke_now();
                    return Ok(json!({ "ok": true, "rev": rev }));
                }
                Err(why) => return Err(why),
            }
        }
        Call::FactoryReleaseLeg { leg_id, owner } => {
            let db = db::open().map_err(|e| e.to_string())?;
            let (released, rev) = factory::release_leg(&db, &leg_id, owner.as_deref()).map_err(|e| e.to_string())?;
            shared.poke_now();
            return Ok(json!({ "ok": true, "released": released, "rev": rev }));
        }
        Call::FactorySetReload { pending, note } => {
            let db = db::open().map_err(|e| e.to_string())?;
            let rev = factory::set_reload(&db, pending, note.as_deref()).map_err(|e| e.to_string())?;
            shared.poke_now();
            return Ok(json!({ "ok": true, "rev": rev }));
        }
        Call::FactoryRefresh { feature_id: _, clear_reload } => {
            let db = db::open().map_err(|e| e.to_string())?;
            let rev = factory::request_refresh(&db, clear_reload, util::now()).map_err(|e| e.to_string())?;
            shared.poke_now();
            return Ok(json!({ "ok": true, "rev": rev }));
        }
        Call::ChatSetScope { chat_id, scope } => {
            let scope_arg = scope.unwrap_or_default();
            let res = chat_tool(&["scope", &chat_id, &scope_arg], "chat_timeout_secs", 60);
            if res.is_ok() {
                shared.poke_now();
            }
            return res;
        }
        Call::LogTail { name, lines } => {
            let path = hosts::log_path(&name).ok_or_else(|| format!("no log named {name} (option logs)"))?;
            let path = agents::expand(&path);
            let text = util::tail(&path, lines.unwrap_or(config::count("log_tail_lines", 200)));
            return Ok(json!({ "name": name, "path": path, "text": text }));
        }
        Call::SectionMove { id, index } => sc_tool(&["section", "move", &id, "--index", &index.to_string()], None),
        Call::ProjectMove { repo, index } => sc_tool(&["project", "move", &repo, "--index", &index.to_string()], None),
        Call::WorktreeDiff { path, base } => crate::diff::worktree_diff(&path, base.as_deref()),
        Call::Configure { options, own, app, host_exec } => {
            if app.is_some() {
                conn.can_host_exec.store(true, Ordering::SeqCst);
                conn.host_exec_acks.store(host_exec >= agent_box_protocol::HOST_EXEC_ACKS, Ordering::SeqCst);
            }
            match (own, app) {
                (Some(own), Some(app)) => crate::config::configure(options, own, &app),
                _ => crate::config::set(options),
            }
            hosts::reload();
            ensure_supervisor();
            return Ok(json!({}));
        }
        Call::Usage => return Ok(crate::usage::scan()),
        Call::Model => {
            let states = shared.states.lock().unwrap().clone();
            let mut m = model::build(&shared.caches, &states, shared.last_seq.load(Ordering::SeqCst), &shared.sdk.snapshots());
            if let Ok(db) = db::open() {
                m.inbox = db::inbox_unread(&db);
            }
            return serde_json::to_value(m).map_err(|e| e.to_string());
        }
        Call::System { detail } => return Ok(crate::system::snapshot(detail)),
        Call::AppFile { name, data } => {
            if !app_files().contains(&name) {
                return Err(format!("not an app file: {name}"));
            }
            use base64::Engine as _;
            let bytes = base64::engine::general_purpose::STANDARD.decode(data).map_err(|e| e.to_string())?;
            let dir = app_dir();
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let tmp = dir.join(format!(".{name}"));
            std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, dir.join(&name))).map_err(|e| e.to_string())?;
            return Ok(json!({}));
        }
    };
    if result.is_ok() {
        conn.mark_applied(req_id);
        shared.poke_now();
    }
    result
}

fn run_local_exec(
    cmd: &str,
    cwd: Option<&str>,
    timeout_secs: Option<u64>,
    env_map: Option<&HashMap<String, String>>,
) -> Result<Value, String> {
    if !config::flag("exec_allowed", true) {
        return Err("exec is off on this host (option exec_allowed)".into());
    }
    let home = util::home();
    let dir = match cwd.filter(|s| !s.is_empty()) {
        Some("~") => home.to_string_lossy().into_owned(),
        Some(p) if p.starts_with("~/") => home.join(&p[2..]).to_string_lossy().into_owned(),
        Some(p) => p.to_string(),
        None => home.to_string_lossy().into_owned(),
    };
    if !std::path::Path::new(&dir).is_dir() {
        return Err(format!("working directory does not exist on {}: {}", hosts::here(), dir));
    }
    let env_bin = util::agent_box_dir().join("bin").join("agent-env");
    let timeout = timeout_secs.map(Duration::from_secs).unwrap_or_else(|| config::secs("exec_timeout_secs", 120));
    let pairs: Vec<(String, String)> = env_map
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    let refs: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let t0 = std::time::Instant::now();
    let o = util::run_with(&env_bin.to_string_lossy(), &["bash", "-lc", cmd], &refs, &[], Some(&dir), None, timeout);
    let duration_ms = t0.elapsed().as_millis() as u64;
    Ok(json!({
        "ok": o.ok,
        "host": hosts::here(),
        "code": o.code,
        "stdout": o.stdout,
        "stderr": o.stderr,
        "duration_ms": duration_ms,
    }))
}

/** Registry chats of `host` (None: this one; "*": every host), archived ones too, newest first. Another host's
last activity is its registry entry's last update. */
fn history(limit: usize, host: Option<&str>) -> Value {
    let dir = util::agent_home().join("state").join("registry").join("chats");
    let alive = util::tmux_sessions();
    let here = hosts::here();
    let want = host.unwrap_or(&here).to_string();
    let mut chats: Vec<Value> = vec![];
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Some(c) = std::fs::read_to_string(e.path()).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
            continue;
        };
        let s = |k: &str| c.get(k).and_then(|v| v.as_str()).map(|v| v.to_string());
        let (Some(id), dir) = (s("id"), s("dir")) else { continue };
        let host = s("host").unwrap_or_else(model::registry_default_host);
        if want != "*" && host != want {
            continue;
        }
        let local = host == here;
        let alive = local && alive.contains(&util::chat_session(&id));
        let last = if local { agents::transcript_path(&c).and_then(|p| util::mtime(&p)) } else { util::mtime(&e.path()) };
        chats.push(json!({
            "id": id, "name": s("name").unwrap_or_default(), "dir": dir, "host": host, "last_activity": last,
            "closed": s("status").as_deref() != Some("running") || (local && !alive),
            "agent": agents::of(&c), "kind": s("kind"), "branch": s("branch"), "status": s("status"),
        }));
    }
    let t = |v: &Value| v.get("last_activity").and_then(|x| x.as_f64()).unwrap_or(0.0);
    chats.sort_by(|a, b| t(b).total_cmp(&t(a)));
    chats.truncate(limit);
    json!({ "chats": chats })
}

fn find_item_id(v: &Value, path: &str) -> Option<String> {
    match v {
        Value::Object(m) => {
            if m.get("path").and_then(|p| p.as_str()) == Some(path) {
                if let Some(id) = m.get("id").and_then(|i| i.as_str()) {
                    return Some(id.to_string());
                }
            }
            m.values().find_map(|x| find_item_id(x, path))
        }
        Value::Array(a) => a.iter().find_map(|x| find_item_id(x, path)),
        _ => None,
    }
}

/** `agent-boxd connect`: relay stdio to the daemon, starting it first if needed. With `--zlib` what goes
out is one zlib stream, flushed after each read (over a slow link a model push shrinks about tenfold). */
pub fn connect(zlib: bool) -> anyhow::Result<()> {
    config::load();
    let sock = util::socket_path();
    let stream = match UnixStream::connect(&sock) {
        Ok(s) => s,
        Err(_) => {
            start_detached()?;
            let mut tries = 0;
            loop {
                std::thread::sleep(config::ms("connect_wait_ms", 200));
                if let Ok(s) = UnixStream::connect(&sock) {
                    break s;
                }
                tries += 1;
                if tries > config::count("connect_tries", 50) {
                    anyhow::bail!("agent-boxd didn't start (socket {})", sock.display());
                }
            }
        }
    };
    let mut to_daemon = stream.try_clone()?;
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut to_daemon);
        let _ = to_daemon.shutdown(std::net::Shutdown::Write);
    });
    let mut from_daemon = stream;
    let stdout = std::io::stdout().lock();
    let mut out: Box<dyn Write> = if zlib { Box::new(flate2::write::ZlibEncoder::new(stdout, flate2::Compression::fast())) } else { Box::new(stdout) };
    let mut buf = [0u8; 65536];
    loop {
        let n = from_daemon.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        out.flush()?;
    }
    Ok(())
}

fn start_detached() -> anyhow::Result<()> {
    use std::os::unix::process::CommandExt;
    let exe = std::env::current_exe()?;
    let log = std::fs::OpenOptions::new().create(true).append(true).open(util::agent_home().join("boxd.log"))?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("run").stdin(std::process::Stdio::null()).stdout(log.try_clone()?).stderr(log);
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn()?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /** Makes every connection a subscribed one, without the model `subscribe` would build; how many there are. */
    pub fn subscribe_all(shared: &Shared) -> usize {
        let conns = shared.conns.lock().unwrap();
        conns.iter().for_each(|c| c.subscribed.store(true, Ordering::SeqCst));
        conns.len()
    }

    /** A fake app on `shared`, counting the commands it was sent. `kind`: "silent" drops everything, "legacy"
    knows no offers, "acks" takes them, "late" takes them after the daemon has moved on, "slow" takes them and
    needs longer than the ack wait for the command. */
    fn fake_app(shared: &std::sync::Arc<super::Shared>, kind: &'static str) -> (std::sync::Arc<super::Conn>, std::sync::Arc<std::sync::atomic::AtomicU64>) {
        use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let conn = std::sync::Arc::new(super::Conn {
            tx,
            subscribed: AtomicBool::new(true),
            can_host_exec: AtomicBool::new(true),
            host_exec_acks: AtomicBool::new(kind != "legacy"),
            host_exec_ok_at: AtomicU64::new(0),
            host_exec_struck_at: AtomicU64::new(0),
            cursor: AtomicI64::new(0),
            watches: Default::default(),
            applied_req_ids: Default::default(),
            dirty_acks: AtomicBool::new(false),
        });
        shared.conns.lock().unwrap().push(conn.clone());
        let ran = std::sync::Arc::new(AtomicU64::new(0));
        let (s, c, n) = (shared.clone(), conn.clone(), ran.clone());
        std::thread::spawn(move || {
            let pause = |ms| std::thread::sleep(std::time::Duration::from_millis(ms));
            for line in rx {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
                let Some(req_id) = v.pointer("/data/req_id").and_then(|r| r.as_str()).map(str::to_string) else { continue };
                if v["event"] == "host_exec_offer" {
                    if kind == "late" {
                        pause(400);
                    }
                    if kind != "silent" && kind != "legacy" {
                        let _ = super::handle(&s, &c, 0, agent_box_protocol::Call::HostExecAck { req_id });
                    }
                    continue;
                }
                n.fetch_add(1, Ordering::SeqCst);
                if kind == "silent" {
                    continue;
                }
                if kind == "slow" {
                    pause(700);
                }
                let reply = agent_box_protocol::Call::HostExecReply {
                    req_id, ok: true, code: 0, stdout: kind.into(), stderr: String::new(), duration_ms: 1, error: None,
                };
                let _ = super::handle(&s, &c, 0, reply);
            }
        });
        (conn, ran)
    }

    fn relay(shared: &std::sync::Arc<super::Shared>) -> Result<String, String> {
        let ms = std::time::Duration::from_millis;
        super::relay_host_exec(shared, "box", "mac", "true", None, Some(1), None, ms(200), ms(300_000))
            .expect("an app to relay through")
            .map(|v| v["stdout"].as_str().unwrap_or("").to_string())
    }

    fn shared() -> std::sync::Arc<super::Shared> {
        shared_with(&[])
    }

    /** A daemon's state with these extensions. */
    pub fn shared_with(exts: ext::Exts) -> std::sync::Arc<super::Shared> {
        std::sync::Arc::new(super::Shared {
            exts,
            conns: Default::default(),
            model: Default::default(),
            states: Default::default(),
            last_seq: Default::default(),
            model_rev: Default::default(),
            wake: Default::default(),
            caches: Default::default(),
            host_exec_waiters: Default::default(),
            next_host_exec: Default::default(),
            bridge: Default::default(),
            sdk: sdk::Sdk::new().0,
        })
    }

    #[test]
    fn host_exec_skips_an_app_that_never_answers() {
        // An app that answered, then a newer one that drops requests (a build from before the bridge).
        let s = shared();
        let (live, _) = fake_app(&s, "legacy");
        live.host_exec_ok_at.store(1, std::sync::atomic::Ordering::SeqCst);
        let (old, old_ran) = fake_app(&s, "silent");
        old.host_exec_acks.store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(relay(&s).as_deref(), Ok("legacy"));
        // An acking app goes first; when the newest of them doesn't ack, the next one runs it.
        fake_app(&s, "acks");
        let (_, silent_ran) = fake_app(&s, "silent");
        assert_eq!(relay(&s).as_deref(), Ok("acks"));
        // Struck, the silent app now goes after the one that answered.
        let t0 = std::time::Instant::now();
        assert_eq!(relay(&s).as_deref(), Ok("acks"));
        assert!(t0.elapsed() < std::time::Duration::from_millis(200));
        assert_eq!(old_ran.load(std::sync::atomic::Ordering::SeqCst) + silent_ran.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[test]
    fn host_exec_sends_a_command_to_one_app_only() {
        use std::sync::atomic::Ordering::SeqCst;
        // The newest app's link stalls past the ack wait, then recovers: it must not run the command as well.
        let s = shared();
        let (_, other) = fake_app(&s, "acks");
        let (_, late) = fake_app(&s, "late");
        assert_eq!(relay(&s).as_deref(), Ok("acks"));
        std::thread::sleep(std::time::Duration::from_millis(600));
        assert_eq!((other.load(SeqCst), late.load(SeqCst)), (1, 0));
        // A healthy command that takes longer than the ack wait stays with the app that took it.
        let s = shared();
        let (_, other) = fake_app(&s, "acks");
        let (_, slow) = fake_app(&s, "slow");
        assert_eq!(relay(&s).as_deref(), Ok("slow"));
        assert_eq!((other.load(SeqCst), slow.load(SeqCst)), (0, 1));
        // An app that quits after getting the command may have run it: that's an error, not a second try.
        let s = shared();
        let (_, other) = fake_app(&s, "acks");
        let (app, slow) = fake_app(&s, "slow");
        let s2 = s.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            s2.conns.lock().unwrap().retain(|c| !std::sync::Arc::ptr_eq(c, &app));
        });
        assert!(relay(&s).unwrap_err().contains("mid-request"));
        assert_eq!((other.load(SeqCst), slow.load(SeqCst)), (0, 1));
    }

    #[test]
    fn host_exec_says_since_when_the_bridge_is_down() {
        // The only app quits before it acks: the error comes as soon as its connection is gone.
        let s = shared();
        let quit = |s: &std::sync::Arc<super::Shared>| {
            let (app, _) = fake_app(s, "silent");
            let s = s.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(300));
                s.conns.lock().unwrap().retain(|c| !std::sync::Arc::ptr_eq(c, &app));
            });
        };
        quit(&s);
        let first = relay(&s).unwrap_err();
        assert!(first.contains("connection closed") && first.contains("down since") && first.contains("1 failed"), "{first}");
        quit(&s);
        assert!(relay(&s).unwrap_err().contains("2 failed"));
    }

    #[test]
    fn a_sent_image_rides_along_with_its_call() {
        let dir = std::env::temp_dir().join(format!("abx-sent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.png"), [1u8, 2, 3]).unwrap();
        let line = serde_json::json!({"type": "assistant", "cwd": dir, "message": {"content": [
            {"type": "tool_use", "id": "f1", "name": "SendUserFile", "input": {"files": ["a.png", "notes.md", "/nope/b.png"]}}
        ]}});
        let v = super::parse_entry(line.to_string().as_bytes());
        let images = v.pointer("/message/content/0/input/_images").and_then(|i| i.as_array()).unwrap();
        assert_eq!(images.len(), 1);
        assert_eq!(images[0]["data"], "AQID");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn prefix_range_reads_across_ancestor_files_and_handoff_dividers() {
        let dir = std::env::temp_dir().join(format!("abx-prefix-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("prev.jsonl");
        std::fs::write(&f, "{\"type\":\"user\",\"message\":{\"content\":\"one\"}}\n{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"two\"}]}}\n").unwrap();
        let segs = vec![
            super::PrefixSeg::File { path: f, parse: std::sync::Arc::new(super::parse_entry), len: 2 },
            super::PrefixSeg::Entry(serde_json::json!({"type": "system", "subtype": "handoff", "content": "Switched from Claude to Antigravity · Gemini 4 Neon"})),
        ];
        assert_eq!(super::prefix_len(&segs), 3);
        let slice = super::read_prefix_range(&segs, 1, 3);
        assert_eq!(slice.len(), 2);
        assert_eq!(slice[0]["type"], "assistant");
        assert_eq!(slice[1]["subtype"], "handoff");
        std::fs::remove_dir_all(dir).ok();
    }
}
