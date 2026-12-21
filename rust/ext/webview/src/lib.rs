/*! The `webview` node: one web page per `props.key`, laid exactly over the node's bounds, whatever engine draws
it. This module is engine-agnostic: it keeps the page registry (which engine holds each key, where it sits, when
it was last drawn), settles every page once per frame, releases pages `webview.release_ms` after they were last
drawn, and carries engine news (navigation, new windows, keyboard focus, eval answers) to the app as `Msg`s.
Engines implement `WebBackend` in their own files; no engine type appears outside them.

Frames: every webview canvas notes its bounds when it paints, the app says (`region_placed`) which regions were placed
(and which of them drew afresh), and the window's last child (`reconciler`) settles every page after the rest
painted. A page inside a region reused from an earlier frame still counts as drawn. Pages are hidden in any
frame they aren't drawn, and while a palette, menu or dialog covers the window (GPUI can't draw over a native
page). */

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

#[cfg(all(target_os = "macos", feature = "chromium"))]
mod chromium;
#[cfg(target_os = "macos")]
mod webkit;

#[cfg(all(target_os = "macos", feature = "chromium"))]
pub use chromium::run_helper_if_asked;

use abox_ext::{wake, AppExt, Caller, Host, Node};
use gpui_kit::*;
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/** Where an eval's answer goes: a script's `ab.call` reply, or an action's `then`. */
#[derive(Clone)]
pub enum Reply {
    Script(u64),
    Then(Option<Value>),
}

/** What a page tells the app (handled by `messages`). */
pub enum Msg {
    /** Navigation state may have changed (url, title, loading, history, progress). */
    Nav(String),
    /** A link or script asked for a new window. */
    Open { key: String, url: String },
    /** The page took the keyboard: GPUI lets go of its focus so its fields don't eat the page's keys. */
    Focus(String),
    Eval { reply: Reply, result: Value, error: Option<String> },
}

/** A page's navigation state, as `webview.nav` reports it. */
#[derive(Clone, PartialEq, Default)]
pub struct NavState {
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub can_back: bool,
    pub can_forward: bool,
    /** 0 to 1. */
    pub progress: f64,
    /** Why the last load failed, in the person's language; None once another starts (webkit only). */
    pub error: Option<String>,
}

/** Where a page goes, in the window's own points from its top left (GPUI's coordinates). */
#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

pub enum Go<'a> {
    Load(&'a str),
    Back,
    Forward,
    Reload,
    Stop,
}

/** One web engine. Pages are named by key; every call is on the main thread. An engine keeps cookies and site
data in a persistent store (they survive relaunches), places pages under GPUI's overlays only by being hidden
while one is open (the registry asks), and reports the memory of all its processes. */
pub(crate) trait WebBackend {
    fn name(&self) -> &'static str;
    /** A hidden page for `key` opening `url` (none when empty). */
    fn create(&mut self, key: &str, url: &str, radius: f64, window: &Window) -> Result<(), String>;
    fn place(&mut self, key: &str, rect: Rect, window: &Window);
    fn set_radius(&mut self, key: &str, radius: f64);
    /** Shows or hides the page; true when hiding it took the keyboard away from it. */
    fn set_visible(&mut self, key: &str, visible: bool, window: &Window) -> bool;
    /** The page and its engine process(es), if no other page shares them, end. */
    fn release(&mut self, key: &str);
    fn go(&mut self, key: &str, go: Go) -> Result<(), String>;
    /** Runs `js` in the page; its JSON-able result goes back as `Msg::Eval` with `reply`. */
    fn eval(&mut self, key: &str, js: &str, reply: Reply) -> Result<(), String>;
    fn nav(&self, key: &str) -> Option<NavState>;
    /** Whether one of this engine's pages holds the window's keyboard. */
    fn keyboard_in_page(&self, window: &Window) -> bool;
    /** Gives the keyboard back to GPUI's view. */
    fn reclaim_keyboard(&mut self, window: &Window);
    /** The engine's processes and their memory: `{processes: [{pid, name, footprint_bytes}], total_bytes}`. */
    fn memory(&self) -> Value;
}

static CHANNEL: OnceLock<(flume::Sender<Msg>, flume::Receiver<Msg>)> = OnceLock::new();
/** Set the moment a page takes the keyboard, cleared once GPUI has let go of its focus (`focus_handled`). */
static FOCUS_PENDING: AtomicBool = AtomicBool::new(false);

fn channel() -> &'static (flume::Sender<Msg>, flume::Receiver<Msg>) {
    CHANNEL.get_or_init(flume::unbounded)
}

/** For engines: news for the app. */
pub(crate) fn send(m: Msg) {
    let _ = channel().0.send(m);
    wake(NAME);
}

/** For engines: a page took the keyboard. */
pub(crate) fn page_took_keyboard(key: &str) {
    FOCUS_PENDING.store(true, Ordering::SeqCst);
    send(Msg::Focus(key.to_string()));
}

fn focus_handled() {
    FOCUS_PENDING.store(false, Ordering::SeqCst);
}

/** Whether this build has any web engine (the `node:webview` capability). */
const AVAILABLE: bool = cfg!(target_os = "macos");

/** `webview.engine` when the settings don't say. */
const DEFAULT_ENGINE: &str = "webkit";

/** The engines this build knows, best first. */
#[cfg(feature = "chromium")]
const ENGINES: &[&str] = &["chromium", "webkit"];
#[cfg(not(feature = "chromium"))]
const ENGINES: &[&str] = &["webkit"];

fn make_backend(name: &str) -> Result<Box<dyn WebBackend>, String> {
    match name {
        #[cfg(target_os = "macos")]
        "webkit" => Ok(Box::new(webkit::WebKit::new())),
        #[cfg(all(target_os = "macos", feature = "chromium"))]
        "chromium" => chromium::Chromium::new().map(|c| Box::new(c) as Box<dyn WebBackend>),
        other => Err(format!("{other} isn't built into this a.box")),
    }
}

struct Page {
    engine: &'static str,
    shown: bool,
    rect: Rect,
    radius: f64,
    /** The regions it was drawn inside, outermost first. */
    owners: Vec<String>,
    last_drawn: Instant,
    /** The last `webview.nav` sent, so only changes go out. */
    last_nav: Option<NavState>,
    /** When it was last shown or hidden, to stop a page flapping (see `reconcile`). */
    flips: Vec<Instant>,
}

/** What the node said when it was last built (in a fresh frame). */
struct Seen {
    url: String,
    radius: f64,
    owners: Vec<String>,
}

#[derive(Default)]
struct State {
    backends: BTreeMap<&'static str, Box<dyn WebBackend>>,
    /** Engines that failed to start, and why (the page went to the next one). */
    failed: BTreeMap<String, String>,
    pages: HashMap<String, Page>,
    seen: HashMap<String, Seen>,
    painted: HashMap<String, Bounds<Pixels>>,
    /** Regions placed this frame: true when drawn afresh, false when reused. */
    regions: HashMap<String, bool>,
    /** Each region's enclosing region, as last placed ("" at the top). */
    parents: HashMap<String, String>,
    /** The pages each region held when it last drew afresh (what a reused copy of it still shows). */
    contents: HashMap<String, HashSet<String>>,
    /** URLs asked for (`webview.load`) before the page existed. */
    wanted: HashMap<String, String>,
    /** A key that alone stays up while the others count as covered (`only`). */
    only: Option<String>,
    release_armed: bool,
    /** Pages drawn but not made yet: url, radius, where they were drawn, covered then, and their regions. */
    to_create: HashMap<String, (String, f64, Rect, bool, Vec<String>)>,
    create_armed: bool,
    /** For inspect: show/hide changes (the last few with their reason), keyboard handbacks, settled frames. */
    toggles: u64,
    recent: VecDeque<String>,
    reclaims: u64,
    frames: u64,
    flap_guarded: bool,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State::default());
}

/** The node: a box that notes where it painted; `reconciler` puts the page there. */
pub fn element(key: &str, url: &str, radius: f64, owners: Vec<String>) -> AnyElement {
    ST.with(|s| s.borrow_mut().seen.insert(key.to_string(), Seen { url: url.to_string(), radius, owners }));
    let key = key.to_string();
    canvas(|_, _, _| {}, move |bounds, _, _, _| {
        ST.with(|s| s.borrow_mut().painted.insert(key.clone(), bounds));
    })
    .size_full()
    .into_any_element()
}

fn region_placed(id: &str, parent: &str, fresh: bool) {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        // Kept from the start: a page's region is placed before the page is first built.
        if s.parents.get(id).map(String::as_str) != Some(parent) {
            s.parents.insert(id.to_string(), parent.to_string());
        }
        s.regions.insert(id.to_string(), fresh);
    });
}

/** For other extensions, each frame: the one page that stays up while the rest are hidden (a sign-in sheet's). */
pub fn only(key: Option<String>) {
    ST.with(|s| s.borrow_mut().only = key);
}

/** A click on GPUI's own part of the window (or `ui.focus`) gives the keyboard back to it. */
fn reclaim_keyboard(window: &Window) {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        for b in s.backends.values_mut() {
            if b.keyboard_in_page(window) {
                FOCUS_PENDING.store(false, Ordering::SeqCst);
                b.reclaim_keyboard(window);
            }
        }
    });
}

/** Whether a page not painted this frame is still on screen: inside a region reused from an earlier frame.
Regions inside a reused one aren't placed at all, so this walks out from the page's region to the first one
placed this frame: reused means the page is still there, drawn afresh (or none placed) means it's gone. */
fn still_drawn(key: &str, owners: &[String], s: &Frame) -> bool {
    let (regions, parents) = (s.regions, s.parents);
    let inner = owners.last().cloned().unwrap_or_default();
    if !s.contents.get(&inner).is_some_and(|c| c.contains(key)) {
        return false;
    }
    let mut at = inner;
    for _ in 0..64 {
        if at.is_empty() {
            return false;
        }
        match regions.get(&at) {
            Some(fresh) => return !fresh,
            None => at = parents.get(&at).cloned().unwrap_or_default(),
        }
    }
    false
}

/** What a frame placed, for `still_drawn`. */
struct Frame<'a> {
    regions: &'a HashMap<String, bool>,
    parents: &'a HashMap<String, String>,
    contents: &'a HashMap<String, HashSet<String>>,
}

/** The engine for a new page: `webview.engine` when it starts, else the next that does. */
fn engine_for(s: &mut State, wanted: &str) -> Option<&'static str> {
    let order: Vec<&'static str> = ENGINES.iter().copied().filter(|e| *e == wanted).chain(ENGINES.iter().copied()).collect();
    for e in order {
        if s.backends.contains_key(e) {
            return Some(e);
        }
        if s.failed.contains_key(e) {
            continue;
        }
        match make_backend(e) {
            Ok(b) => {
                s.backends.insert(e, b);
                return Some(e);
            }
            Err(why) => {
                s.failed.insert(e.to_string(), why);
            }
        }
    }
    if !ENGINES.contains(&wanted) && !wanted.is_empty() {
        s.failed.entry(wanted.to_string()).or_insert_with(|| format!("{wanted} isn't built into this a.box"));
    }
    None
}

fn note(s: &mut State, line: String) {
    s.recent.push_back(line);
    while s.recent.len() > 12 {
        s.recent.pop_front();
    }
}

/** The window's last child: after everything else painted, creates, places, shows, hides and releases pages. */
fn reconciler(covered: bool, release_ms: u64, engine: String) -> AnyElement {
    let only = ST.with(|s| s.borrow().only.clone());
    canvas(|_, _, _| {}, move |_, _, window, cx| reconcile(covered, only.as_deref(), release_ms, &engine, window, cx)).absolute().size_0().into_any_element()
}

fn reconcile(covered_all: bool, only: Option<&str>, release_ms: u64, engine: &str, window: &mut Window, cx: &mut App) {
    let idle = ST.with(|s| {
        let mut s = s.borrow_mut();
        let idle = s.pages.is_empty() && s.painted.is_empty();
        if idle {
            let s = &mut *s;
            for (r, fresh) in s.regions.iter() {
                if *fresh {
                    s.contents.remove(r);
                }
            }
            s.regions.clear();
            s.seen.clear();
        }
        idle
    });
    if idle {
        return;
    }
    let now = Instant::now();
    let mut create_later = false;
    let mut hid_focus = false;
    let mut any_hidden = false;
    ST.with(|s| {
        let mut s = s.borrow_mut();
        let s = &mut *s;
        s.frames += 1;
        for (key, bounds) in s.painted.iter() {
            if !s.pages.contains_key(key) {
                let (url, radius, owners) = s.seen.get(key).map(|x| (x.url.clone(), x.radius, x.owners.clone())).unwrap_or_default();
                s.to_create.insert(key.clone(), (url, radius, rect_of(bounds), covered_all || only.is_some_and(|o| o != key), owners));
            }
        }
        if !s.to_create.is_empty() && !s.create_armed {
            s.create_armed = true;
            create_later = true;
        }
        // A region drawn afresh this frame holds exactly the pages built inside it now.
        for (r, fresh) in s.regions.iter() {
            if *fresh {
                let now_in: HashSet<String> = s.seen.iter().filter(|(_, x)| x.owners.last() == Some(r)).map(|(k, _)| k.clone()).collect();
                s.contents.insert(r.clone(), now_in);
            }
        }
        let State { pages, seen, painted, regions, parents, contents, backends, toggles, recent, flap_guarded, .. } = s;
        let frame = Frame { regions: &*regions, parents: &*parents, contents: &*contents };
        let guarded = flap_guarded;
        for (key, p) in pages.iter_mut() {
            let Some(b) = backends.get_mut(p.engine) else { continue };
            let covered = covered_all || only.is_some_and(|o| o != key);
            if let Some(x) = seen.get(key) {
                p.owners = x.owners.clone();
                if x.radius != p.radius {
                    p.radius = x.radius;
                    b.set_radius(key, p.radius);
                }
            }
            let at = painted.get(key).copied();
            let drawn = at.is_some() || still_drawn(key, &p.owners, &frame);
            if drawn {
                p.last_drawn = now;
            } else {
                any_hidden = true;
            }
            if let Some(bounds) = at {
                let r = rect_of(&bounds);
                if r != p.rect {
                    p.rect = r;
                    b.place(key, r, window);
                }
            }
            let mut show = drawn && !covered && p.rect.w >= 1. && p.rect.h >= 1.;
            p.flips.retain(|t| now.duration_since(*t) < Duration::from_secs(5));
            // A page shown and hidden on alternate frames flashes; once it flips that often it stays up.
            if !show && p.shown && !covered && p.flips.len() >= 4 {
                if !*guarded {
                    recent.push_back(format!("{key} flap guard: kept shown"));
                }
                *guarded = true;
                show = true;
            }
            if show != p.shown {
                p.flips.push(now);
                hid_focus |= b.set_visible(key, show, window);
                p.shown = show;
                *toggles += 1;
                let why = if show {
                    "shown".to_string()
                } else if covered {
                    "covered".to_string()
                } else if !drawn {
                    let mut chain = vec![];
                    let mut at = p.owners.last().cloned().unwrap_or_default();
                    while !at.is_empty() && chain.len() < 8 {
                        chain.push(format!("{at}={}", regions.get(&at).map_or("-", |f| if *f { "fresh" } else { "reused" })));
                        at = parents.get(&at).cloned().unwrap_or_default();
                    }
                    format!("not drawn [{}]", chain.join(" < "))
                } else {
                    "empty".to_string()
                };
                recent.push_back(format!("{key} {why}"));
                while recent.len() > 12 {
                    recent.pop_front();
                }
            }
        }
        s.painted.clear();
        s.regions.clear();
        s.seen.clear();
    });
    // A page leaving the screen, or GPUI focusing one of its own fields, takes the keyboard back.
    let gpui_focused = window.focused(cx).is_some();
    let grab = !FOCUS_PENDING.load(Ordering::SeqCst) && gpui_focused;
    ST.with(|s| {
        let mut s = s.borrow_mut();
        let s = &mut *s;
        let mut n = 0;
        for b in s.backends.values_mut() {
            if (hid_focus || grab) && b.keyboard_in_page(window) {
                b.reclaim_keyboard(window);
                n += 1;
            }
        }
        if n > 0 {
            FOCUS_PENDING.store(false, Ordering::SeqCst);
            s.reclaims += n;
            note(s, format!("keyboard back to GPUI ({})", if hid_focus { "page hidden" } else { "GPUI focused a field" }));
        }
    });
    // Making a page (WebKit loads and starts its processes) takes 20+ ms: it runs after this frame is shown.
    if create_later {
        let engine = engine.to_string();
        window
            .spawn(cx, async move |cx| {
                let _ = cx.update(|window, _| {
                    create_pending(&engine, window);
                    window.refresh();
                });
            })
            .detach();
    }
    if any_hidden && !ST.with(|s| std::mem::replace(&mut s.borrow_mut().release_armed, true)) {
        window
            .spawn(cx, async move |cx| loop {
                cx.background_executor().timer(Duration::from_millis(release_ms.max(100) / 2)).await;
                if !release_stale(release_ms) {
                    break;
                }
            })
            .detach();
    }
}

fn rect_of(b: &Bounds<Pixels>) -> Rect {
    Rect { x: f32::from(b.origin.x) as f64, y: f32::from(b.origin.y) as f64, w: f32::from(b.size.width) as f64, h: f32::from(b.size.height) as f64 }
}

/** Makes the pages drawn since the last call; the next frame places and shows them. */
fn create_pending(engine: &str, window: &mut Window) {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        let s = &mut *s;
        s.create_armed = false;
        for (key, (url, radius, rect, covered, owners)) in std::mem::take(&mut s.to_create) {
            if s.pages.contains_key(&key) {
                continue;
            }
            let url = s.wanted.remove(&key).unwrap_or(url);
            // Private pages keep their cookies in a store of their own, which only the webkit engine has here.
            let Some(e) = engine_for(s, if reserved(&key) { "webkit" } else { engine }) else { continue };
            let Some(b) = s.backends.get_mut(e) else { continue };
            match b.create(&key, &url, radius, window) {
                Ok(()) => {
                    // Shown where it was drawn: the next frame may reuse the region and not draw it again.
                    b.place(&key, rect, window);
                    let shown = !covered && rect.w >= 1. && rect.h >= 1.;
                    if shown {
                        b.set_visible(&key, true, window);
                        s.toggles += 1;
                        s.recent.push_back(format!("{key} shown (made)"));
                    }
                    s.pages.insert(key, Page { engine: e, shown, rect, radius, owners, last_drawn: Instant::now(), last_nav: None, flips: vec![] });
                }
                Err(why) => {
                    s.failed.insert(e.to_string(), why);
                }
            }
        }
    });
}

/** Releases pages hidden longer than `release_ms`; true while hidden ones remain. */
fn release_stale(release_ms: u64) -> bool {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        let s = &mut *s;
        let stale: Vec<String> = s.pages.iter().filter(|(_, p)| !p.shown && p.last_drawn.elapsed() >= Duration::from_millis(release_ms)).map(|(k, _)| k.clone()).collect();
        for k in stale {
            if let Some(p) = s.pages.remove(&k) {
                if let Some(b) = s.backends.get_mut(p.engine) {
                    b.release(&k);
                }
                note(s, format!("{k} released"));
            }
        }
        let more = s.pages.values().any(|p| !p.shown);
        s.release_armed = more;
        more
    })
}

/** The `webview.nav` payload for `key`, when it differs from the last one sent. */
fn nav_payload(key: &str) -> Option<Value> {
    if reserved(key) {
        return None;
    }
    ST.with(|s| {
        let mut s = s.borrow_mut();
        let s = &mut *s;
        let p = s.pages.get_mut(key)?;
        let mut n = s.backends.get(p.engine)?.nav(key)?;
        n.progress = (n.progress * 10.).round() / 10.;
        if p.last_nav.as_ref() == Some(&n) {
            return None;
        }
        p.last_nav = Some(n.clone());
        Some(json!({"key": key, "url": n.url, "title": n.title, "loading": n.loading, "can_back": n.can_back, "can_forward": n.can_forward, "progress": n.progress, "error": n.error}))
    })
}

/** Keys that start so are for other extensions only (the sign-in sheet): no settings node, action, eval or event
reaches them, so no script can read or script the provider's sign-in page. */
pub const PRIVATE: &str = "oauth:";

pub fn reserved(key: &str) -> bool {
    key.starts_with(PRIVATE)
}

/** Where a private page is now, for the sheet that shows it alone (empty before it loads). */
pub fn private_url(key: &str) -> String {
    ST.with(|s| {
        let s = s.borrow();
        s.pages.get(key).and_then(|p| s.backends.get(p.engine)?.nav(key)).map(|n| n.url).unwrap_or_default()
    })
}

/** Lets go of a private page, and its cookies with it, once its sheet closes (one not made yet isn't made). */
pub fn release_private(key: &str) {
    ST.with(|s| s.borrow_mut().to_create.remove(key));
    let _ = act_any("release", key, None);
}

/** `webview.load/back/forward/reload/stop/release`. */
fn act(name: &str, key: &str, url: Option<&str>) -> Result<(), String> {
    if reserved(key) {
        return Err(format!("{key} is the sign-in sheet's"));
    }
    act_any(name, key, url)
}

fn act_any(name: &str, key: &str, url: Option<&str>) -> Result<(), String> {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        let s = &mut *s;
        if name == "release" {
            if let Some(p) = s.pages.remove(key) {
                if let Some(b) = s.backends.get_mut(p.engine) {
                    b.release(key);
                }
                note(s, format!("{key} released (asked)"));
            }
            return Ok(());
        }
        let go = match name {
            "load" => Go::Load(url.filter(|u| !u.is_empty()).ok_or("webview.load needs a url")?),
            "back" => Go::Back,
            "forward" => Go::Forward,
            "reload" => Go::Reload,
            "stop" => Go::Stop,
            other => return Err(format!("unknown webview action {other}")),
        };
        match s.pages.get(key) {
            Some(p) => s.backends.get_mut(p.engine).ok_or_else(|| format!("no engine for {key}"))?.go(key, go),
            None => match go {
                // A page not drawn yet opens there when it is.
                Go::Load(u) => {
                    s.wanted.insert(key.to_string(), u.to_string());
                    Ok(())
                }
                _ => Err(format!("no webview {key}")),
            },
        }
    })
}

/** Runs `js` in the page (global scope); the answer (JSON-able values) goes to `reply`. */
fn eval(key: &str, js: &str, reply: Reply) -> Result<(), String> {
    if reserved(key) {
        return Err(format!("{key} is the sign-in sheet's"));
    }
    ST.with(|s| {
        let mut s = s.borrow_mut();
        let s = &mut *s;
        let p = s.pages.get(key).ok_or_else(|| format!("no webview {key}"))?;
        s.backends.get_mut(p.engine).ok_or_else(|| format!("no engine for {key}"))?.eval(key, js, reply)
    })
}

/** The JS an engine runs for `webview.eval`: the value as JSON text (null for undefined). */
pub(crate) fn eval_wrapper(js: &str) -> String {
    format!("(()=>{{const r=(0,eval)({});return r===undefined?null:JSON.stringify(r)}})()", Value::String(js.to_string()))
}

/** For inspect.json: each live page, the engines and their memory, and the counters that catch a flicker. */
fn inspect() -> Value {
    ST.with(|s| {
        let s = s.borrow();
        let mut keys: Vec<&String> = s.pages.keys().collect();
        keys.sort();
        let views: Vec<Value> = keys
            .into_iter()
            .map(|k| {
                let p = &s.pages[k];
                let mut n = s.backends.get(p.engine).and_then(|b| b.nav(k)).unwrap_or_default();
                // The sign-in page's URL carries the code on its way back: only its host shows.
                if reserved(k) {
                    n.url = url::Url::parse(&n.url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
                }
                json!({"key": k, "engine": p.engine, "shown": p.shown, "frame": [p.rect.x, p.rect.y, p.rect.w, p.rect.h],
                       "idle_ms": p.last_drawn.elapsed().as_millis() as u64, "url": n.url, "title": n.title})
            })
            .collect();
        let engines: serde_json::Map<String, Value> = s.backends.values().map(|b| (b.name().to_string(), b.memory())).collect();
        json!({"views": views, "engines": engines, "failed": s.failed, "toggles": s.toggles, "reclaims": s.reclaims,
               "frames": s.frames, "flap_guarded": s.flap_guarded, "recent": s.recent})
    })
}

/** Physical footprint of a process (what Activity Monitor's Memory column shows), in bytes. */
#[cfg(target_os = "macos")]
pub(crate) fn footprint(pid: i32) -> Option<u64> {
    extern "C" {
        fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut u64) -> i32;
    }
    // rusage_info_v2: a 16-byte uuid, then u64s; ri_phys_footprint is the eighth.
    let mut buf = [0u64; 32];
    let ok = unsafe { proc_pid_rusage(pid, 2, buf.as_mut_ptr()) } == 0;
    ok.then_some(buf[9])
}

/** A process's short name. */
#[cfg(target_os = "macos")]
pub(crate) fn process_name(pid: i32) -> String {
    extern "C" {
        fn proc_name(pid: i32, buffer: *mut u8, size: u32) -> i32;
    }
    let mut buf = [0u8; 256];
    let n = unsafe { proc_name(pid, buf.as_mut_ptr(), buf.len() as u32) };
    String::from_utf8_lossy(&buf[..n.max(0) as usize]).into_owned()
}

/** `{processes: [{pid, name, footprint_bytes}], total_bytes}` for these pids (gone ones left out). */
#[cfg(target_os = "macos")]
pub(crate) fn memory_of(pids: &[i32]) -> Value {
    let mut seen = HashSet::new();
    let procs: Vec<Value> = pids
        .iter()
        .filter(|p| **p > 0 && seen.insert(**p))
        .filter_map(|p| footprint(*p).map(|f| json!({"pid": p, "name": process_name(*p), "footprint_bytes": f})))
        .collect();
    let total: u64 = procs.iter().filter_map(|p| p["footprint_bytes"].as_u64()).sum();
    json!({"processes": procs, "total_bytes": total})
}

const NAME: &str = "webview";

/** The extension (rust/extensions.toml). */
pub static EXT: Webview = Webview;

pub struct Webview;

fn text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        None | Some(Value::Null) => String::new(),
        Some(other) => other.to_string(),
    }
}

impl AppExt for Webview {
    fn name(&self) -> &'static str {
        NAME
    }
    fn capabilities(&self) -> Vec<(&'static str, &'static str)> {
        if !AVAILABLE {
            return vec![];
        }
        vec![("node:webview", "`webview` nodes: a native web page at the node's bounds (WebKit; Chromium with the `chromium` feature)")]
    }
    fn nodes(&self) -> &'static [(&'static str, &'static str)] {
        &[
            ("webview", "A web page laid over the node's box: `props.url`, `props.key` (one page per key, default the node's id; keep a key per tab so each keeps its own page), `props.radius` (corner rounding). `props.url` is where a new view opens (after a release too, so keep it the page's latest URL); navigate a live one with webview.load, so redirects and in-page links never loop back. The page stays above everything but a.box's palette, menus and dialogs, which hide it while open. A page not drawn is hidden at once and released (its process ends) `webview.release_ms` (30000) after it was last drawn. Actions: webview.load {key, url}, webview.back/forward/reload/stop/release {key}, webview.eval {key, js, then?} (`then` gets `.output`, `.error`; scripts: `ab::call(\"webview.eval\", ...)`). Events: `webview.nav` {key, url, title, loading, can_back, can_forward, progress, error} (`error`: why the load failed, else null), `webview.open` {key, url} (a link asked for a new window), `webview.focus` {key} (the page took the keyboard). Setting `webview.engine` (read when a page is created): `webkit` (WKWebView, the default) or `chromium` (CEF; only in an a.box built with the `chromium` feature and bundled by `bundle.sh --chromium`). An engine that can't start falls back to `webkit`, and inspect `extensions.webview.failed` says why. inspect.json `extensions.webview`: views (key, engine, shown, frame, url, title), engines (each engine's processes and memory), failed, and counters (toggles, reclaims, frames, recent). Capability `node:webview`."),
        ]
    }
    fn actions(&self) -> &'static [(&'static str, &'static str)] {
        &[
            ("webview.load / webview.back / webview.forward / webview.reload / webview.stop", "{key, url?}: drive the `webview` node with that key (load takes url; one not drawn yet opens there when it is)"),
            ("webview.release", "{key}: let go of that webview now (its process ends); drawn again, it starts fresh"),
            ("webview.eval", "{key, js, then?}: run JavaScript in the page; `then` runs with `.output` (the value, as JSON) and `.error`"),
        ]
    }
    fn calls(&self) -> &'static [(&'static str, &'static str)] {
        &[("webview.eval", "{key, js}: run JavaScript in the page; the reply is the value")]
    }
    fn process_started(&self) {
        // A Chromium helper process (this same executable, bundled as a helper app) runs CEF and exits.
        #[cfg(all(target_os = "macos", feature = "chromium"))]
        run_helper_if_asked();
    }
    fn node(&self, n: Node, host: &mut dyn Host) -> Vec<AnyElement> {
        let key = Some(text(n.props.get("key"))).filter(|k| !k.is_empty()).unwrap_or_else(|| n.id.to_string());
        if reserved(&key) {
            host.note(format!("webview: the key {key} is reserved for sign-in"));
            return vec![];
        }
        let radius = n.props.get("radius").and_then(Value::as_f64).unwrap_or(0.);
        vec![element(&key, &text(n.props.get("url")), radius, n.regions)]
    }
    fn action(&self, name: &str, a: &Map<String, Value>, _: Caller, host: &mut dyn Host) {
        let key = text(a.get("key"));
        if name == "webview.eval" {
            let then = a.get("then").cloned();
            if let Err(e) = eval(&key, &text(a.get("js")), Reply::Then(then.clone())) {
                host.note(format!("webview.eval: {e}"));
                answer(Reply::Then(then), Value::Null, Some(e), host);
            }
            return;
        }
        if let Err(e) = act(name.trim_start_matches("webview."), &key, a.get("url").and_then(Value::as_str)) {
            host.note(format!("{name}: {e}"));
        }
    }
    fn call(&self, _: &str, args: &Value, id: u64, host: &mut dyn Host) {
        if let Err(e) = eval(&text(args.get("key")), &text(args.get("js")), Reply::Script(id)) {
            host.reply(id, Value::Null, Some(e));
        }
    }
    fn woken(&self, host: &mut dyn Host) {
        messages(channel().1.try_iter().collect(), host);
    }
    fn last(&self, covered: bool, host: &mut dyn Host) -> Option<AnyElement> {
        let release_ms = host.setting("webview.release_ms").and_then(|v| v.as_f64()).unwrap_or(30000.).max(0.) as u64;
        let engine = host.setting("webview.engine").and_then(|v| v.as_str().map(str::to_string)).unwrap_or_else(|| DEFAULT_ENGINE.into());
        Some(reconciler(covered, release_ms, engine))
    }
    fn region_placed(&self, id: &str, parent: &str, fresh: bool) {
        region_placed(id, parent, fresh);
    }
    fn keyboard_taken(&self, window: &mut Window) {
        reclaim_keyboard(window);
    }
    fn inspect(&self) -> Value {
        inspect()
    }
}

/** News from pages, as events. A page loading reports many changes at once: one `webview.nav` a page. */
fn messages(batch: Vec<Msg>, host: &mut dyn Host) {
    let mut navs: Vec<String> = vec![];
    for m in batch {
        match m {
            Msg::Nav(key) => {
                if !navs.contains(&key) {
                    navs.push(key);
                }
            }
            // The sign-in page's links (terms, help) go to the browser, and nothing about it to scripts.
            Msg::Open { key, url } if reserved(&key) => host.window().1.open_url(&url),
            Msg::Open { key, url } => host.event("webview.open", json!({"key": key, "url": url})),
            Msg::Focus(key) => {
                // GPUI's focused field would otherwise take the page's ⌘C, ⌘A and the like.
                let (window, cx) = host.window();
                window.blur(cx);
                focus_handled();
                if !reserved(&key) {
                    host.event("webview.focus", json!({"key": key}));
                }
            }
            Msg::Eval { reply, result, error } => answer(reply, result, error, host),
        }
    }
    for key in navs {
        if let Some(p) = nav_payload(&key) {
            host.event("webview.nav", p);
        }
    }
    host.refresh();
}

fn answer(reply: Reply, result: Value, error: Option<String>, host: &mut dyn Host) {
    match reply {
        Reply::Script(id) => host.reply(id, result, error),
        Reply::Then(Some(then)) => host.then(&then, &[("output", result), ("error", json!(error))]),
        Reply::Then(None) => {}
    }
    host.refresh();
}

#[cfg(test)]
mod tests {
    use super::*;
    // GPUI's glob brings a `test` of its own.
    use std::prelude::v1::test;

    /** No action, eval or event reaches a sign-in page, whatever its key is called from. */
    #[test]
    fn private_pages_are_out_of_reach() {
        let key = format!("{PRIVATE}google");
        for name in ["load", "back", "forward", "reload", "stop", "release"] {
            assert!(act(name, &key, Some("https://evil.test")).is_err(), "{name}");
        }
        assert!(eval(&key, "document.body.innerHTML", Reply::Then(None)).is_err());
        assert!(nav_payload(&key).is_none());
        assert!(ST.with(|s| !s.borrow().wanted.contains_key(&key)));
    }
}
