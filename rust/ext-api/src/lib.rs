/*! The seam between a.box core and native extensions: crates in `rust/ext/NAME`, compiled in when
`rust/extensions.toml` lists them (`bin/ext`). An extension adds node types, actions, script calls, events and
things drawn over the window. Core never names one; with none listed every hook is an empty loop.

An extension is a `static` value (`AppExt: Sync`) that keeps its state in its own thread-locals or statics.
Everything here runs on the app's main thread except `sync_call`'s and `wake`'s callers. Work on other threads
reports back by queueing inside the extension and calling `wake(name)`: the app then runs its `woken`. */

use gpui_kit::*;
use serde_json::{Map, Value};
use std::sync::OnceLock;

/** Who ran an action. */
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Caller<'a> {
    /** A click, key, setting, agent (`abx`), or an action nested in another. */
    App,
    /** The script of this name ran it itself (`ab::run`). The app says so, never the script. */
    Script(&'a str),
}

/** A node of one of the extension's types, being drawn. */
pub struct Node<'a> {
    pub kind: &'a str,
    pub id: &'a str,
    /** Its `props`, resolved. */
    pub props: &'a Map<String, Value>,
    /** The cached regions it is drawn inside, outermost first (see `AppExt::region_placed`). */
    pub regions: Vec<String>,
}

/** The app, while one of the extension's hooks runs. */
pub trait Host {
    /** A setting by dotted path. */
    fn setting(&self, path: &str) -> Option<Value>;
    /** A problem, shown where settings problems are. */
    fn note(&self, text: String);
    /** A theme color (`@name` or a literal), else `default`. */
    fn color(&self, name: &str, default: &str) -> Hsla;
    /** Raises an event: settings `events.NAME` handlers see the payload's fields, scripts' `ab::on` the payload. */
    fn event(&mut self, name: &str, payload: Value);
    /** Runs an action whose templates are already resolved. */
    fn run(&mut self, action: Value);
    /** Resolves `then` with these fields in its context (`.output`, `.error`), then runs it. */
    fn then(&mut self, then: &Value, fields: &[(&str, Value)]);
    /** Answers a script's `ab::call` (the id `AppExt::call` was given). */
    fn reply(&mut self, id: u64, result: Value, error: Option<String>);
    /** Draws the window again. */
    fn refresh(&mut self);
    fn window(&mut self) -> (&mut Window, &mut App);
}

#[allow(unused_variables)]
pub trait AppExt: Sync {
    /** Its folder in `rust/ext`, and its key in inspect.json `extensions`. */
    fn name(&self) -> &'static str;
    /** Names for the store's `requires.coreCapabilities`, with what each means. Leave out what this build or
    platform can't do. */
    fn capabilities(&self) -> Vec<(&'static str, &'static str)> {
        vec![]
    }
    /** Node types, actions and script calls it adds, each with its documentation (SETTINGS.md). A name core
    has stays core's. One row may hold several actions: `a.x / a.y`. */
    fn nodes(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }
    /** An action's `then` arrives with its templates unresolved: run it with `Host::then`. */
    fn actions(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }
    fn calls(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }

    /** First thing in `main`, before the app exists (a helper process runs its work here and exits). */
    fn process_started(&self) {}

    fn node(&self, node: Node, host: &mut dyn Host) -> Vec<AnyElement> {
        vec![]
    }
    fn action(&self, name: &str, args: &Map<String, Value>, caller: Caller, host: &mut dyn Host) {}
    /** `ab::call(name, args)`: the answer goes to `host.reply(id, ..)`, now or later. */
    fn call(&self, name: &str, args: &Value, id: u64, host: &mut dyn Host) {}
    /** `ab::call_sync(name, args)` from `script`, while it runs; None when the name isn't this extension's. */
    fn sync_call(&self, script: &str, name: &str, args: &Value) -> Option<Result<Value, String>> {
        None
    }
    /** After `wake(name)`, once for any number of wakes since the last. */
    fn woken(&self, host: &mut dyn Host) {}

    /** A layer over the window's content, under core's palette, menus and dialogs. */
    fn layer(&self, host: &mut dyn Host) -> Option<AnyElement> {
        None
    }
    /** The window's last child, so it paints after everything else. `covered`: a palette, dialog or menu of
    core's is open over the content. */
    fn last(&self, covered: bool, host: &mut dyn Host) -> Option<AnyElement> {
        None
    }
    /** A cached region was placed in this frame: `fresh` when it draws again, false when last frame's drawing
    is reused (the nodes in it aren't built, but they're still on screen). */
    fn region_placed(&self, id: &str, parent: &str, fresh: bool) {}
    /** The app's own content is taking the keyboard: a press on it, or `ui.focus`. */
    fn keyboard_taken(&self, window: &mut Window) {}

    /** Its part of inspect.json. Never a secret. */
    fn inspect(&self) -> Value {
        Value::Null
    }
}

/** What reaches the app from elsewhere. */
pub enum Wake {
    Ext(&'static str),
    Run(Value),
}

/** The app's end of the wake channel, and the other one. */
pub fn wakes() -> &'static (flume::Sender<Wake>, flume::Receiver<Wake>) {
    static CHANNEL: OnceLock<(flume::Sender<Wake>, flume::Receiver<Wake>)> = OnceLock::new();
    CHANNEL.get_or_init(flume::unbounded)
}

/** Asks the app to run extension `name`'s `woken` soon, from any thread. */
pub fn wake(name: &'static str) {
    let _ = wakes().0.send(Wake::Ext(name));
}

/** Runs an action soon, from any thread or an element's own click handler. */
pub fn run_soon(action: Value) {
    let _ = wakes().0.send(Wake::Run(action));
}
