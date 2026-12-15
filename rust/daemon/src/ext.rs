/*! The daemon's side of native extensions (`abox_ext_daemon::DaemonExt`): finds the one a request belongs to, keeps
what it holds for each connection, and runs its requests in the order they need. Which extensions exist is
`abox_exts_daemon::EXTS` (rust/extensions.toml); nothing here names one. */

use crate::server::Shared;
use crate::{config, util};
use abox_ext_daemon::{Conn, DaemonExt, Host, Output, Session};
use agent_box_protocol::{encode, ExtEvent, ExtRequest, Response};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Weak};
use std::time::Duration;

pub type Exts = &'static [&'static dyn DaemonExt];

/** The extension a method belongs to, and the name it knows it by: None when it is neither `ext.*` nor an old name. */
fn find(exts: Exts, method: &str) -> Option<Result<(&'static dyn DaemonExt, String), String>> {
    if let Some((name, short)) = method.strip_prefix("ext.").and_then(|m| m.split_once('.')) {
        let e = exts.iter().copied().find(|e| e.name() == name);
        return Some(e.map(|e| (e, short.to_string())).ok_or_else(|| format!("no {name} extension in this daemon (bin/ext add {name}, then rebuild)")));
    }
    exts.iter().copied().find(|e| e.aliases().contains(&method)).map(|e| Ok((e, method.to_string())))
}

/** The daemon, as its extensions see it. Weak: a session may outlive its connection by a moment, never the daemon. */
struct Daemon(Weak<Shared>);

impl Host for Daemon {
    fn option(&self, key: &str) -> Option<Value> {
        config::get(key)
    }
    fn run(&self, program: &str, args: &[&str], timeout: Duration) -> Output {
        let o = util::run(program, args, &[], None, timeout);
        Output { ok: o.ok, stdout: o.stdout, stderr: o.stderr }
    }
    fn tool(&self, name: &str) -> std::path::PathBuf {
        util::agent_box_dir().join("bin").join(name)
    }
    fn refresh(&self) {
        if let Some(s) = self.0.upgrade() {
            s.poke_now();
        }
    }
    fn publish(&self, event: &str, data: Value) {
        if let Some(s) = self.0.upgrade() {
            s.publish(encode(&ExtEvent { event: event.into(), data }));
        }
    }
}

type Job = (u64, String, Value);

struct Open {
    session: Arc<dyn Session>,
    /** Feeds the thread that answers what must keep its order, started with the first such request. */
    queue: Option<Sender<Job>>,
}

/** What one connection has going with each extension. */
pub struct Sessions {
    exts: Exts,
    shared: Arc<Shared>,
    tx: Sender<String>,
    open: HashMap<&'static str, Open>,
}

fn answer(session: &dyn Session, tx: &Sender<String>, (id, method, params): Job) {
    let (result, error) = match session.request(&method, params) {
        Ok(v) => (Some(v), None),
        Err(e) => (None, Some(e)),
    };
    let _ = tx.send(encode(&Response { id, result, error }));
}

impl Sessions {
    pub fn new(exts: Exts, shared: Arc<Shared>, tx: Sender<String>) -> Sessions {
        Sessions { exts, shared, tx, open: HashMap::new() }
    }

    /** Takes a request that isn't core's; false when it isn't an extension's either. */
    pub fn take(&mut self, req: ExtRequest) -> bool {
        let (e, method) = match find(self.exts, &req.method) {
            None => return false,
            Some(Ok(found)) => found,
            Some(Err(error)) => {
                let _ = self.tx.send(encode(&Response { id: req.id, result: None, error: Some(error) }));
                return true;
            }
        };
        let open = self.open.entry(e.name()).or_insert_with(|| {
            let tx = std::sync::Mutex::new(self.tx.clone());
            let conn = Conn::new(move |line| tx.lock().is_ok_and(|tx| tx.send(line).is_ok()));
            Open { session: e.connect(conn, Arc::new(Daemon(Arc::downgrade(&self.shared)))), queue: None }
        });
        let ordered = e.in_order(&method);
        let job = (req.id, method, req.params);
        let (session, tx) = (open.session.clone(), self.tx.clone());
        if !ordered {
            std::thread::spawn(move || answer(&*session, &tx, job));
            return true;
        }
        let queue = open.queue.get_or_insert_with(|| {
            let (to, jobs) = channel::<Job>();
            std::thread::spawn(move || jobs.into_iter().for_each(|job| answer(&*session, &tx, job)));
            to
        });
        let _ = queue.send(job);
        true
    }
}

/** The connection closed. */
impl Drop for Sessions {
    fn drop(&mut self) {
        for (_, o) in self.open.drain() {
            o.session.closed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{self, tests::shared_with};
    use agent_box_protocol::{Call, Request};
    use serde_json::json;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    /** Writes down what it's sent; `slow` takes its time, `say` sends it back as an event. */
    struct Notes;
    static NOTES: Notes = Notes;
    static WITH_NOTES: Exts = &[&NOTES];
    static CLOSED: AtomicUsize = AtomicUsize::new(0);
    static DROPPED: AtomicUsize = AtomicUsize::new(0);

    struct Page {
        conn: Conn,
        host: Arc<dyn Host>,
        text: Mutex<String>,
    }

    impl DaemonExt for Notes {
        fn name(&self) -> &'static str {
            "notes"
        }
        fn aliases(&self) -> &'static [&'static str] {
            &["old_write"]
        }
        fn in_order(&self, method: &str) -> bool {
            matches!(method, "write" | "old_write")
        }
        fn connect(&self, conn: Conn, host: Arc<dyn Host>) -> Arc<dyn Session> {
            Arc::new(Page { conn, host, text: Mutex::default() })
        }
    }

    impl Session for Page {
        fn request(&self, method: &str, params: Value) -> Result<Value, String> {
            match method {
                "write" | "old_write" => self.text.lock().unwrap().push_str(params["text"].as_str().unwrap_or("")),
                "read" => return Ok(json!(*self.text.lock().unwrap())),
                "slow" => std::thread::sleep(Duration::from_millis(400)),
                "say" => assert!(self.conn.push("ext.notes.said", params)),
                "tell" => self.host.publish("ext.notes.told", params),
                _ => return Err(format!("no {method}")),
            }
            Ok(json!({}))
        }
        fn closed(&self) {
            CLOSED.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl Drop for Page {
        fn drop(&mut self) {
            DROPPED.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct App {
        out: UnixStream,
        lines: std::io::Lines<BufReader<UnixStream>>,
        server: std::thread::JoinHandle<()>,
    }

    impl App {
        fn connect(shared: &Arc<Shared>) -> App {
            let (app, daemon) = UnixStream::pair().unwrap();
            app.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
            let shared = shared.clone();
            let server = std::thread::spawn(move || server::serve(shared, daemon));
            App { lines: BufReader::new(app.try_clone().unwrap()).lines(), out: app, server }
        }
        fn send(&mut self, id: u64, method: &str, params: Value) {
            self.out.write_all(encode(&ExtRequest { id, method: method.into(), params }).as_bytes()).unwrap();
        }
        fn next(&mut self) -> Value {
            serde_json::from_str(&self.lines.next().unwrap().unwrap()).unwrap()
        }
        fn close(self) {
            self.out.shutdown(std::net::Shutdown::Both).unwrap();
            self.server.join().unwrap();
        }
    }

    fn until(what: impl Fn() -> bool) -> bool {
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while std::time::Instant::now() < end {
            if what() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    /** Keys sent as fast as a person's burst (or a paste) reach what they're for in the order they were typed, under
    the new name and the old one. */
    #[test]
    fn ordered_requests_keep_their_order() {
        let shared = shared_with(WITH_NOTES);
        let mut app = App::connect(&shared);
        let text: String = (0..2000).map(|i| char::from(b'a' + (i * 7 % 26) as u8)).collect();
        for (i, c) in text.chars().enumerate() {
            app.send(i as u64, if i % 2 == 0 { "old_write" } else { "ext.notes.write" }, json!({"text": c}));
        }
        for i in 0..text.len() {
            assert_eq!(app.next()["id"], i);
        }
        app.send(9000, "ext.notes.read", Value::Null);
        assert_eq!(app.next()["result"], text.as_str(), "keys arrived out of order");
        app.close();
    }

    #[test]
    fn a_slow_request_holds_up_no_other() {
        let shared = shared_with(WITH_NOTES);
        let mut app = App::connect(&shared);
        app.send(1, "ext.notes.slow", json!({}));
        app.send(2, "ext.notes.write", json!({"text": "x"}));
        assert_eq!(app.next()["id"], 2);
        assert_eq!(app.next()["id"], 1);
        app.close();
    }

    #[test]
    fn events_reach_the_app_they_are_for() {
        let shared = shared_with(WITH_NOTES);
        let (mut app, mut other) = (App::connect(&shared), App::connect(&shared));
        app.send(1, "ext.notes.say", json!({"n": 1}));
        assert_eq!(app.next(), json!({"event": "ext.notes.said", "data": {"n": 1}}));
        assert_eq!(app.next()["id"], 1);
        // `publish` goes to the connections that subscribed, whoever asked.
        assert!(until(|| server::tests::subscribe_all(&shared) == 2));
        app.send(2, "ext.notes.tell", json!({"n": 2}));
        assert_eq!(other.next(), json!({"event": "ext.notes.told", "data": {"n": 2}}));
        app.close();
        other.close();
    }

    #[test]
    fn a_closed_connection_tells_the_extension_and_lets_go() {
        let shared = shared_with(WITH_NOTES);
        let mut app = App::connect(&shared);
        app.send(1, "ext.notes.read", Value::Null);
        app.next();
        let before = (CLOSED.load(Ordering::SeqCst), DROPPED.load(Ordering::SeqCst));
        app.close();
        assert!(until(|| CLOSED.load(Ordering::SeqCst) > before.0 && DROPPED.load(Ordering::SeqCst) > before.1));
    }

    /** With no extensions (core alone), or not the one asked for, the app hears why and the connection goes on. */
    #[test]
    fn an_unknown_extension_is_an_answer() {
        for exts in [&[] as Exts, WITH_NOTES] {
            let mut app = App::connect(&shared_with(exts));
            app.send(1, "ext.maps.open", json!({}));
            let error = app.next()["error"].as_str().unwrap().to_string();
            assert!(error.contains("no maps extension"), "{error}");
            app.send(2, "term_open", json!({"cwd": "/"}));
            let error = app.next()["error"].as_str().unwrap().to_string();
            assert!(error.starts_with("bad request: "), "apps tell a daemon without the method by this: {error}");
            let hello = encode(&Request { id: 3, call: Call::Hello { client: "test".into() } });
            app.out.write_all(hello.as_bytes()).unwrap();
            let names: Vec<&str> = exts.iter().map(|e| e.name()).collect();
            assert_eq!(app.next()["result"]["extensions"], json!(names));
            app.close();
        }
    }
}
