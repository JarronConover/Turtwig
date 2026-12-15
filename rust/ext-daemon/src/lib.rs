/*! The seam between a.box's daemon and native extensions: the crate in `rust/ext/NAME/daemon`, compiled in with
the extension's app half (`bin/ext`). It answers requests of its own from the apps connected to this machine and
sends them events. No GUI here: this must build where there is no window (the app's half is `abox-ext`).

On the wire a request is `ext.NAME.METHOD` and an event `ext.NAME.EVENT`, in the same JSON lines as the daemon's
own (`agent_box_protocol::{ExtRequest, ExtEvent}`). What used to be core's keeps its old names too
(`DaemonExt::aliases`), so an app and a daemon of different versions still understand each other. */

use agent_box_protocol::{encode, ExtEvent};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/** What a command left. */
pub struct Output {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

/** The daemon, for its extensions. */
pub trait Host: Send + Sync {
    /** An option the app sends (settings `daemon.KEY`), when it's set. */
    fn option(&self, key: &str) -> Option<Value>;
    /** Runs a program on this machine, killing it after `timeout`. */
    fn run(&self, program: &str, args: &[&str], timeout: Duration) -> Output;
    /** `bin/NAME` in this machine's a.box. */
    fn tool(&self, name: &str) -> PathBuf;
    /** Something the apps show may just have changed: look at this machine again now, not at the next poll. */
    fn refresh(&self);
    /** Sends an event to every app following this machine. */
    fn publish(&self, event: &str, data: Value);
}

/** The app at the other end of one connection. */
#[derive(Clone)]
pub struct Conn(Arc<dyn Fn(String) -> bool + Send + Sync>);

impl Conn {
    /** `send` writes one line; false when the connection is gone. */
    pub fn new(send: impl Fn(String) -> bool + Send + Sync + 'static) -> Conn {
        Conn(Arc::new(send))
    }
    /** Sends this app an event; false when it's gone. */
    pub fn push(&self, event: &str, data: Value) -> bool {
        (self.0)(encode(&ExtEvent { event: event.into(), data }))
    }
}

/** An extension's `pub static EXT`. */
pub trait DaemonExt: Sync {
    /** Its folder in `rust/ext`. */
    fn name(&self) -> &'static str;
    /** Requests it answers besides `ext.NAME.*`, by their whole name: ones that were core's once. */
    fn aliases(&self) -> &'static [&'static str] {
        &[]
    }
    /** Whether this request waits for the ones before it on its connection (what's typed has an order). The others
    each run on a thread of their own, so a slow one holds up nothing. */
    fn in_order(&self, _method: &str) -> bool {
        false
    }
    /** An app's first request to this extension on a connection: what answers it, and the ones after. */
    fn connect(&self, conn: Conn, host: Arc<dyn Host>) -> Arc<dyn Session>;
}

/** One connection's share of an extension. Dropped once the connection has closed and its last request is done, so
what it holds (a running program) goes with it. */
pub trait Session: Send + Sync {
    /** `method` is the name after `ext.NAME.`, or the whole name for an alias. Called from many threads. */
    fn request(&self, method: &str, params: Value) -> Result<Value, String>;
    /** The connection closed. A request may still be under way. */
    fn closed(&self) {}
}
