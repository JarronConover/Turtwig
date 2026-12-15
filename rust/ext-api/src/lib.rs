/*! The seam between a.box core and native extensions: crates in `rust/ext/NAME`, compiled in when
`rust/extensions.toml` lists them (`bin/ext`). An extension adds node types, actions, script calls, events and
things drawn over the window. Core never names one; with none listed every hook is an empty loop.

An extension is a `static` value (`AppExt: Sync`) that keeps its state in its own thread-locals or statics.
Everything here runs on the app's main thread except `sync_call`'s and `wake`'s callers. Work on other threads
reports back by queueing inside the extension and calling `wake(name)`: the app then runs its `woken`. */

use gpui_kit::*;
use serde_json::{Map, Value};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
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
    /** Counts the window's frames: a node drawn in the last one and this one was on screen all along. */
    pub frame: u64,
}

/** A folder the app has open, and the machine (a name in settings `hosts`) it is on. */
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Place {
    pub path: String,
    pub host: String,
}

/** A machine's a.box daemon. Requests go out in the order they're made. The daemon half of an extension answers
`ext.NAME.METHOD` (the `abox-ext-daemon` crate); it may be missing there, or of another version. */
pub trait Daemon {
    /** For input that needs no answer. */
    fn send(&self, method: &str, params: Value);
    /** Sent at once, whether or not the answer is waited for. An error is the daemon's, or the connection's. */
    fn call(&self, method: &str, params: Value) -> Pin<Box<dyn Future<Output = Result<Value, String>>>>;
}

/** What the app knows, for hooks that only read it. */
pub trait Facts {
    /** A setting by dotted path. */
    fn setting(&self, path: &str) -> Option<Value>;
    /** A theme token's value (without its `@`), for the window's appearance. */
    fn theme(&self, name: &str) -> Option<Value>;
    /** A theme color (`@name` or a literal), else `default`. */
    fn color(&self, name: &str, default: &str) -> Hsla;
    /** The person's wording for `strings.KEY`, else `default`, with `{name}`s filled in. */
    fn text(&self, key: &str, default: &str, vars: &[(&str, &str)]) -> String;
    /** UI state, `.state.KEY` in expressions. */
    fn state(&self, key: &str) -> Option<Value>;
    /** A problem, shown where settings problems are. */
    fn note(&self, text: String);
    /** The open folder at `path`, or the selected one. */
    fn place(&self, path: Option<&str>) -> Option<Place>;
    /** The folders selected since the app started, newest first. */
    fn recent_places(&self) -> Vec<String>;
    /** Whether a machine's daemon is connected (None: any machine's). */
    fn online(&self, host: Option<&str>) -> bool;
    fn daemon(&self, host: &str) -> Rc<dyn Daemon>;
}

/** The app, while one of the extension's hooks runs. */
pub trait Host: Facts {
    fn facts(&self) -> &dyn Facts;
    /** Sets UI state and remembers it, like `state.set`; null forgets it. */
    fn set_state(&mut self, key: &str, value: Value);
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
    /** The top-level settings sections it reads, with what each holds. */
    fn settings(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }

    /** First thing in `main`, before the app exists (a helper process runs its work here and exits). */
    fn process_started(&self) {}
    /** The app exists, its window doesn't yet: the place for `App::bind_keys`. */
    fn app_started(&self, cx: &mut App) {}
    /** The window opens, for the first time or after it was closed. Nothing kept from an earlier one works any
    more (its daemon connections ended with it). */
    fn window_opened(&self, cx: &mut App) {}
    /** Settings were read: when the window opens, and again on each change. */
    fn settings_changed(&self, app: &dyn Facts, cx: &mut App) {}
    /** This folder is the selected one. Runs on every change to it or around it, not only when another is picked. */
    fn place_selected(&self, place: &Place, host: &mut dyn Host) {}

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

    /** Daemon events it takes besides `ext.NAME.*`, by their whole name: ones that were core's once. */
    fn daemon_events(&self) -> &'static [&'static str] {
        &[]
    }
    /** An event from its daemon half on `machine`. The window draws only what the extension itself updates. */
    fn daemon_event(&self, machine: &str, event: &str, data: &Value, cx: &mut App) {}
    /** The connection to a machine's daemon ended: what it was asked for is gone there too. */
    fn daemon_lost(&self, machine: &str, cx: &mut App) {}

    /** Values it adds to what expressions read: `selected.NAME`, or a name of its own. Computed whenever the context
    is. */
    fn context(&self, app: &dyn Facts) -> Vec<(&'static str, Value)> {
        vec![]
    }
    /** A cached region holding one of its nodes draws again when this changes. Only for what the node's `props` (and
    the expressions in them) don't show; a view of its own (`Entity`) draws its own news. */
    fn news(&self, kind: &str, props: &Value, app: &dyn Facts) -> u64 {
        0
    }

    /** What `focus {area}` and a key's `not_in` call the places in it that take typing. */
    fn areas(&self) -> &'static [&'static str] {
        &[]
    }
    /** `focus {area, path?}` for one of them: the folder's, by default the selected one's. */
    fn focus(&self, area: &str, path: Option<&str>, host: &mut dyn Host) {}
    /** The area that has the typing now. */
    fn focused(&self, window: &Window, cx: &App) -> Option<&'static str> {
        None
    }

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
    /** What its views on screen show, for agents: a name in inspect.json's `views`, and the value. */
    fn views(&self, app: &dyn Facts, cx: &App) -> Option<(&'static str, Value)> {
        None
    }
}

/** `#rrggbb` or `#rrggbbaa`; magenta when it's neither. */
pub fn parse_color(hex: &str) -> Hsla {
    let h = hex.trim_start_matches('#');
    let v = u32::from_str_radix(h, 16).unwrap_or(0xff00ff);
    let (hue, a) = if h.len() == 8 { (v >> 8, (v & 0xff) as f32 / 255.0) } else { (v, 1.0) };
    let mut c: Hsla = rgb(hue).into();
    c.a = a;
    c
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

/** Whether a key as settings spell it is `pressed` (the app's spelling of a key press): modifiers count in any order, so
`cmd-alt-]` and `alt-cmd-]` are the same key. */
pub fn key_matches(spec: &str, pressed: &str) -> bool {
    const MODS: [&str; 5] = ["fn-", "ctrl-", "alt-", "cmd-", "shift-"];
    fn parts(mut s: &str) -> (u8, &str) {
        let mut held = 0;
        // What's left is the key itself, which can be `-`.
        while let Some((i, rest)) = MODS.iter().enumerate().find_map(|(i, m)| s.strip_prefix(m).filter(|r| !r.is_empty()).map(|r| (i, r))) {
            held |= 1 << i;
            s = rest;
        }
        (held, s)
    }
    spec == pressed || parts(spec) == parts(pressed)
}

#[cfg(test)]
mod key_tests {
    use super::key_matches;

    #[test]
    fn modifiers_count_in_any_order() {
        assert!(key_matches("cmd-alt-]", "alt-cmd-]"));
        assert!(key_matches("shift-cmd-p", "cmd-shift-p"));
        assert!(key_matches("cmd--", "cmd--"));
        assert!(key_matches("shift-cmd--", "cmd-shift--"));
        assert!(!key_matches("cmd-alt-]", "cmd-]"));
        assert!(!key_matches("cmd-]", "alt-cmd-]"));
        assert!(!key_matches("cmd-p", "cmd-shift-p"));
    }
}
