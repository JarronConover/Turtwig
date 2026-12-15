/*! A connection to an `agent-boxd`: `ssh <host> <daemon> connect` for the box, or `<daemon> connect`
run here when the host is empty (this Mac). JSON lines both ways, reconnecting forever. Responses resolve the matching call; everything else arrives as `Incoming`. */

use agent_box_protocol::{encode, Call, Event, ExtEvent, ExtRequest, Request, ServerMessage};
use anyhow::{anyhow, Result};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

pub enum Incoming {
    /** One of an extension's, for `crate::ext::daemon_event`. */
    Ext(ExtEvent),
    Connected,
    Disconnected(String),
    Event(Event),
}

/** Poison-safe lock helper so a panic on one thread never cascades into deadlock. */
fn lock_or_recover<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/** In-flight RPC waiter paired with its bounded liveness deadline. */
struct Inflight {
    tx: flume::Sender<Result<Value>>,
    deadline: Instant,
}

type Pending = Arc<Mutex<HashMap<u64, Inflight>>>;

fn sweep_expired(pending: &Pending) {
    let now = Instant::now();
    let expired: Vec<flume::Sender<Result<Value>>> = {
        let mut map = lock_or_recover(pending);
        let keys: Vec<u64> = map.iter().filter(|(_, v)| now >= v.deadline).map(|(&k, _)| k).collect();
        keys.into_iter().filter_map(|k| map.remove(&k).map(|v| v.tx)).collect()
    };
    for tx in expired {
        let _ = tx.send(Err(anyhow!("timed out awaiting daemon reply")));
    }
}

/** Closes the connection for good when dropped (the window that owned it closed). */
pub struct RemoteGuard(Arc<AtomicBool>);

impl Drop for RemoteGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

/** The last lines the connection's process (ssh, or the local daemon) wrote to stderr. */
type ErrLines = Arc<Mutex<std::collections::VecDeque<String>>>;

const ERR_LINES: usize = 20;

/** A mirrored file waits until no call does, and the next one waits this many times as long as the last
took to write: over a slow link (the box through a relay) mirrors use at most about a quarter of it. */
const MIRROR_PACE: u32 = 3;

/** Mirrored files not yet written, by name: a newer copy replaces the waiting one, so they never pile up
on the connection ahead of calls. `kick` wakes the writer. */
#[derive(Clone)]
struct Mirrors {
    waiting: Arc<Mutex<BTreeMap<String, String>>>,
    kick: flume::Sender<()>,
    kicked: flume::Receiver<()>,
}

#[derive(Clone)]
pub struct Remote {
    out: flume::Sender<String>,
    pending: Pending,
    next_id: Arc<AtomicU64>,
    errors: ErrLines,
    mirrors: Mirrors,
}

impl Mirrors {
    fn new() -> Mirrors {
        let (kick, kicked) = flume::bounded(1);
        Mirrors { waiting: Arc::default(), kick, kicked }
    }
}

impl Remote {
    /** Connects to `spec`'s daemon with `path` as the process's PATH, reconnecting forever. */
    pub fn start(spec: crate::behavior::HostSpec, path: String) -> (Remote, flume::Receiver<Incoming>, RemoteGuard) {
        let alive = Arc::new(AtomicBool::new(true));
        let (out_tx, out_rx) = flume::unbounded::<String>();
        let (in_tx, in_rx) = flume::unbounded::<Incoming>();
        let pending: Pending = Arc::default();
        let errors: ErrLines = Arc::default();
        let mirrors = Mirrors::new();
        let acks = out_tx.clone();
        let remote = Remote { out: out_tx, pending: pending.clone(), next_id: Arc::new(AtomicU64::new(1)), errors: errors.clone(), mirrors: mirrors.clone() };
        let flag = alive.clone();
        std::thread::spawn(move || loop {
            if !flag.load(Ordering::Relaxed) {
                break;
            }
            let err = session(&spec, &path, &out_rx, &acks, &mirrors, &in_tx, &pending, &flag, &errors);
            // Release lock BEFORE notifying waiters (deadlock-free I/O rule).
            let drained: Vec<_> = lock_or_recover(&pending).drain().collect();
            for (_, waiter) in drained {
                let _ = waiter.tx.send(Err(anyhow!("disconnected")));
            }
            // ssh's own reason (an unknown host, a refused key) says more than "connection closed".
            let last = lock_or_recover(&errors).back().cloned();
            let why = match last {
                Some(l) => format!("{err}: {l}"),
                None => err.to_string(),
            };
            let _ = in_tx.send(Incoming::Disconnected(why));
            std::thread::sleep(Duration::from_secs(spec.retry_secs));
        });
        (remote, in_rx, RemoteGuard(alive))
    }

    /** A connection to nothing: every call fails (for a host with no daemon configured). */
    pub fn detached() -> Remote {
        let (out, _) = flume::unbounded();
        Remote { out, pending: Arc::default(), next_id: Arc::new(AtomicU64::new(1)), errors: Arc::default(), mirrors: Mirrors::new() }
    }

    /** What the connection's process last wrote to stderr, oldest first. */
    pub fn stderr(&self) -> Vec<String> {
        lock_or_recover(&self.errors).iter().cloned().collect()
    }

    /** Number of currently in-flight RPCs awaiting a daemon reply (for liveness telemetry). */
    pub fn inflight_count(&self) -> usize {
        lock_or_recover(&self.pending).len()
    }

    pub async fn call(&self, call: Call) -> Result<Value> {
        self.call_with_timeout(call, Duration::from_secs(60)).await
    }

    /** Bounded-liveness RPC call: guaranteed to resolve within `timeout` via the writer watchdog. */
    pub async fn call_with_timeout(&self, call: Call, timeout: Duration) -> Result<Value> {
        let (_, rx) = self.start_call_with_timeout(call, timeout);
        rx.recv_async().await.map_err(|_| anyhow!("disconnected"))?
    }

    /** Sends `call` immediately with a default 60s liveness timeout and returns (req_id, rx). */
    pub fn start_call(&self, call: Call) -> (u64, flume::Receiver<Result<Value>>) {
        self.start_call_with_timeout(call, Duration::from_secs(60))
    }

    /** Sends `call` immediately with an explicit liveness deadline and returns (req_id, rx). */
    pub fn start_call_with_timeout(&self, call: Call, timeout: Duration) -> (u64, flume::Receiver<Result<Value>>) {
        self.start_line(timeout, |id| encode(&Request { id, call }))
    }

    /** A request core has no `Call` for: an extension's, or a newer daemon's. */
    pub fn start_ext_call(&self, method: &str, params: Value) -> flume::Receiver<Result<Value>> {
        self.start_line(Duration::from_secs(60), |id| encode(&ExtRequest { id, method: method.into(), params })).1
    }

    fn start_line(&self, timeout: Duration, line: impl FnOnce(u64) -> String) -> (u64, flume::Receiver<Result<Value>>) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = flume::bounded(1);
        let deadline = Instant::now() + timeout.max(Duration::from_secs(1));
        lock_or_recover(&self.pending).insert(id, Inflight { tx, deadline });
        if self.out.send(line(id)).is_err() {
            let removed = lock_or_recover(&self.pending).remove(&id);
            if let Some(inflight) = removed {
                let _ = inflight.tx.send(Err(anyhow!("connection closed")));
            }
        }
        (id, rx)
    }

    /** Fire and forget, for what doesn't need an answer. */
    pub fn send(&self, call: Call) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let _ = self.out.send(encode(&Request { id, call }));
    }

    pub fn send_ext(&self, method: &str, params: Value) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let _ = self.out.send(encode(&ExtRequest { id, method: method.into(), params }));
    }

    /** Like `send`, but only the newest waiting copy per `key` goes out, after any calls (a mirrored file). */
    pub fn send_latest(&self, key: &str, call: Call) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.mirrors.waiting.lock().unwrap().insert(key.to_string(), encode(&Request { id, call }));
        let _ = self.mirrors.kick.try_send(());
    }
}

/** What came in from each machine since launch, by kind (`response` or the event's name): messages and bytes. */
static TRAFFIC: std::sync::LazyLock<Mutex<std::collections::BTreeMap<String, (u64, u64)>>> = std::sync::LazyLock::new(Default::default);

fn count_traffic(host: &str, line: &str, bytes: usize) {
    let kind = line.split_once("\"event\":\"").and_then(|(_, r)| r.split_once('"')).map(|(k, _)| k).unwrap_or("response");
    let host = if host.is_empty() { "local" } else { host };
    let mut t = TRAFFIC.lock().unwrap();
    let e = t.entry(format!("{host} {kind}")).or_default();
    e.0 += 1;
    e.1 += bytes as u64;
}

pub fn traffic() -> Value {
    TRAFFIC.lock().unwrap().iter().map(|(k, (n, b))| (k.clone(), serde_json::json!({"messages": n, "kb": b / 1024}))).collect::<serde_json::Map<_, _>>().into()
}

fn session(
    spec: &crate::behavior::HostSpec,
    path: &str,
    out_rx: &flume::Receiver<String>,
    acks: &flume::Sender<String>,
    mirrors: &Mirrors,
    in_tx: &flume::Sender<Incoming>,
    pending: &Pending,
    alive: &Arc<AtomicBool>,
    errors: &ErrLines,
) -> anyhow::Error {
    let mut cmd = if spec.ssh_host.is_empty() {
        let mut c = Command::new(crate::script::expand(&spec.daemon));
        c.arg("connect");
        c
    } else {
        let mut c = Command::new("/usr/bin/ssh");
        let zlib = if spec.compress { " --zlib" } else { "" };
        c.arg("-T").args(&spec.ssh_options).args([&spec.ssh_host, &format!("{} connect{zlib}", spec.daemon)]);
        c
    };
    let child = cmd
        .env("PATH", path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return e.into(),
    };
    errors.lock().unwrap().clear();
    if let Some(stderr) = child.stderr.take() {
        let errors = errors.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let line = line.trim().to_string();
                if line.is_empty() {
                    continue;
                }
                let mut e = errors.lock().unwrap();
                e.push_back(line);
                while e.len() > ERR_LINES {
                    e.pop_front();
                }
            }
        });
    }
    let mut stdin = child.stdin.take().unwrap();
    let pid = child.id();
    let watch = alive.clone();
    let every = Duration::from_millis(spec.watch_ms.max(50));
    std::thread::spawn(move || {
        while watch.load(Ordering::Relaxed) {
            std::thread::sleep(every);
        }
        let _ = Command::new("/bin/kill").arg(pid.to_string()).status();
    });
    let stdout = child.stdout.take().unwrap();
    while out_rx.try_recv().is_ok() {}
    // Connected once the daemon answers, not once ssh starts: an ssh still trying to reach the box
    // isn't a connection. Id 0 matches no call, so the answer is dropped.
    let hello = encode(&Request { id: 0, call: Call::Hello { client: "agent-box-app".into() } });
    if let Err(e) = stdin.write_all(hello.as_bytes()).and_then(|_| stdin.flush()) {
        let _ = child.kill();
        let _ = child.wait();
        return e.into();
    }
    let mut answered = false;

    let writer_rx = out_rx.clone();
    let mirrors = mirrors.clone();
    let writer_pending = pending.clone();
    let (stop_tx, stop_rx) = flume::bounded::<()>(1);
    std::thread::spawn(move || {
        let mut write = |line: &str| stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush()).is_ok();
        let mut mirror_at = Instant::now();
        loop {
            sweep_expired(&writer_pending);
            if let Ok(line) = writer_rx.try_recv() {
                if !write(&line) {
                    break;
                }
                continue;
            }
            let mirror_waits = !lock_or_recover(&mirrors.waiting).is_empty();
            if mirror_waits && Instant::now() >= mirror_at {
                let next = lock_or_recover(&mirrors.waiting).pop_first();
                if let Some((_, line)) = next {
                    let started = Instant::now();
                    if !write(&line) {
                        break;
                    }
                    mirror_at = Instant::now() + started.elapsed() * MIRROR_PACE;
                }
                continue;
            }
            // None: stop; Some(None): look again; Some(Some(line)): a call to write.
            let selector = flume::Selector::new()
                .recv(&writer_rx, |line| line.ok().map(Some))
                .recv(&mirrors.kicked, |_| Some(None))
                .recv(&stop_rx, |_| None);
            let wait_for = if mirror_waits {
                mirror_at.saturating_duration_since(Instant::now()).min(Duration::from_millis(500))
            } else {
                Duration::from_millis(500)
            };
            let next = selector.wait_timeout(wait_for).unwrap_or(Some(None));
            match next {
                None => break,
                Some(Some(line)) if !write(&line) => break,
                _ => {}
            }
        }
    });

    // A daemon too old for --zlib answers in plain JSON lines, which start with `{`; zlib starts otherwise.
    let mut raw = BufReader::new(stdout);
    let plain = raw.fill_buf().map(|b| b.first() == Some(&b'{')).unwrap_or(true);
    let mut reader: Box<dyn BufRead> = if plain { Box::new(raw) } else { Box::new(BufReader::new(flate2::bufread::ZlibDecoder::new(raw))) };
    let mut line = String::new();
    let err = loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break anyhow!("connection closed"),
            Ok(n) => {
                count_traffic(&spec.ssh_host, &line, n);
                let msg = serde_json::from_str::<ServerMessage>(&line);
                if let Ok(ServerMessage::Event(Event::HostExecOffer { req_id })) = &msg {
                    // From this thread, not the UI's: the daemon asks another app when this one is slow to answer.
                    let _ = acks.send(encode(&Request { id: 0, call: Call::HostExecAck { req_id: req_id.clone() } }));
                }
                match msg {
                    Ok(m) if !answered => {
                        answered = true;
                        let _ = in_tx.send(Incoming::Connected);
                        match m {
                            ServerMessage::Event(e) => drop(in_tx.send(Incoming::Event(e))),
                            ServerMessage::Ext(e) => drop(in_tx.send(Incoming::Ext(e))),
                            ServerMessage::Response(_) => {}
                        }
                    }
                    Ok(ServerMessage::Response(r)) => {
                        let waiter = lock_or_recover(&pending).remove(&r.id);
                        if let Some(waiter) = waiter {
                            let _ = waiter.tx.send(match r.error {
                                Some(e) => Err(anyhow!(e)),
                                None => Ok(r.result.unwrap_or(Value::Null)),
                            });
                        }
                    }
                    Ok(ServerMessage::Event(e)) => {
                        let _ = in_tx.send(Incoming::Event(e));
                    }
                    Ok(ServerMessage::Ext(e)) => {
                        let _ = in_tx.send(Incoming::Ext(e));
                    }
                    Err(e) => {
                        use std::io::Write as _;
                        let log = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".agent-box/remote.log");
                        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
                            let _ = writeln!(f, "unreadable message from the box ({e}): {}", line.chars().take(300).collect::<String>());
                        }
                    }
                }
            }
            Err(e) => break e.into(),
        }
    };
    let _ = stop_tx.send(());
    let _ = child.kill();
    let _ = child.wait();
    err
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sweep_expired_completes_timed_out_rpcs_without_holding_lock() {
        let pending: Pending = Arc::default();
        let (tx, rx) = flume::bounded(1);
        lock_or_recover(&pending).insert(
            1,
            Inflight { tx, deadline: Instant::now() - Duration::from_secs(1) },
        );
        sweep_expired(&pending);
        assert!(lock_or_recover(&pending).is_empty());
        let res = rx.try_recv().expect("timed out waiter receives error");
        assert!(res.is_err());
    }
}
