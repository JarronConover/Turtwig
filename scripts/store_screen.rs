/* The store's pages inside a.box (built in): `store.open` opens a view over the window and draws what the connected
store sends. It knows no page by name except "", where a store starts.

bin/store_screens.py runs while the view is open: it holds the box's token, makes the calls, fetches the pictures and
turns what came into rows this app's `StoreView` component draws (core-settings.jsonc). This script keeps what's open,
the way back and what was typed, and does the three things a page may ask for: open another one, send something to the
store, open an https link. Closed, it is suspended: no process, no memory, nothing on `.data`.

`.data.store_view` {open, busy, back, title, at, text, why, note, again, list}, `.data.store_screen` (the rows), `.data.store_pics`
{name: file}, `.data.store_now` {fields: {id: text}, sending}. */

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Default, PartialEq)]
struct Place {
    screen: String,
    params: Value,
}

/** What an answer is for: a place to go to, the open one asked for again, or what a button sent. */
#[derive(Clone, Copy, PartialEq)]
enum Why {
    Go,
    Back,
    Again,
    Sent,
}

#[derive(Default)]
struct St {
    open: bool,
    helper: Option<ab::Process>,
    seq: u64,
    asked: HashMap<u64, (Why, Place)>, // not answered yet
    newest: u64,                       // what was asked last: an older answer that arrives after it is dropped
    here: Option<Place>,
    trail: Vec<Place>,
    etag: Value,
    acts: Value,
    fields: BTreeMap<String, Value>, // of the open screen: {id (the store's), value (what it last sent), act, live}
    typed: BTreeMap<String, String>, // and what's in them now, for every screen on the way back too
    pics: Value,
    sending: Option<(u64, String)>, // the button that's off until its answer is there
    view: Value,
    seen: HashSet<String>,
    narrow: bool,
    changed: bool, // something on the open screen changed while an answer was on its way
    lists: String, // a page keeps its scroll while the view is open: its list is named after this opening
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
}

/** Below this the store sends less: the one width that makes it worth asking again. */
const NARROW: f64 = 640.;
const ME: &str = "store_screen.rs";

fn st<R>(f: impl FnOnce(&mut St) -> R) -> R {
    ST.with(|s| f(&mut s.borrow_mut()))
}

fn env(name: &str) -> String {
    ab::call_sync("env", json!({ "name": name })).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
}

/** Changes what the view says, and publishes it. */
fn show(change: Value) {
    let view = st(|s| {
        if let (Some(v), Some(c)) = (s.view.as_object_mut(), change.as_object()) {
            v.extend(c.clone());
        }
        s.view["back"] = json!(!s.trail.is_empty());
        s.view["at"] = s.here.as_ref().map(|p| json!({ "screen": p.screen, "params": p.params })).unwrap_or(Value::Null);
        s.view.clone()
    });
    ab::data("store_view", view);
}

fn show_fields() {
    let now = st(|s| json!({ "fields": s.typed, "sending": s.sending.as_ref().map(|x| &x.1) }));
    ab::data("store_now", now);
}

fn window_size() -> (f64, f64) {
    let w = ab::ctx("app.window");
    (w["width"].as_f64().unwrap_or(1000.), w["height"].as_f64().unwrap_or(800.))
}

fn ask(why: Why, place: Place, more: Value) {
    let (w, h) = window_size();
    let dark = ab::ctx("app.appearance") != "light";
    let line = st(|s| {
        s.narrow = w < NARROW;
        s.seq += 1;
        s.newest = s.seq;
        s.asked.insert(s.seq, (why, place.clone()));
        let mut req = json!({ "seq": s.seq, "screen": place.screen, "params": place.params, "size": { "w": w, "h": h }, "dark": dark });
        if let (Some(r), Some(m)) = (req.as_object_mut(), more.as_object()) {
            r.extend(m.clone());
        }
        req.to_string()
    });
    show(json!({ "busy": why != Why::Again, "note": null }));
    helper(&line);
}

/** Asks for the open screen once more, quietly: something on it changed. */
fn again() {
    let (here, etag, quiet) = st(|s| (s.here.clone(), s.etag.clone(), s.asked.is_empty()));
    st(|s| s.changed = !quiet);
    if let (Some(here), true) = (here, quiet) {
        ask(Why::Again, here, if etag.is_string() { json!({ "have": etag }) } else { json!({}) });
    }
}

/** Sends the helper a line; starts it when it isn't running. */
fn helper(line: &str) {
    if st(|s| s.helper.is_none()) {
        let home = env("HOME");
        let or = |v: String, d: &str| if v.is_empty() { format!("{home}/{d}") } else { v };
        let settings = or(env("AGENT_BOX_SETTINGS_DIR"), ".agent-box/state/settings");
        let source = or(env("AGENT_BOX_SOURCE"), "dev/agent-box");
        let runs = format!("{}/store-checkouts", settings.trim_end_matches('/').rsplit_once('/').map(|(p, _)| p).unwrap_or(""));
        let p = ab::spawn(json!(["python3", "-B", format!("{source}/bin/store_screens.py"), settings, runs]), json!({}), |kind, line| match kind {
            ab::Proc::Stdout => {
                if let Ok(v) = ab::serde_json::from_str::<Value>(line.as_str().unwrap_or("")) {
                    heard(v);
                }
            }
            ab::Proc::Stderr => ab::log(format!("store: {}", line.as_str().unwrap_or(""))),
            _ => {
                let left = st(|s| {
                    s.helper = None;
                    s.sending = None;
                    !std::mem::take(&mut s.asked).is_empty()
                });
                if left {
                    trouble("trouble", "The store view stopped working. Try again.");
                    show_fields();
                }
            }
        });
        st(|s| s.helper = Some(p));
    }
    st(|s| s.helper.as_ref().map(|p| p.write(&format!("{line}\n"))));
}

/** Nothing came that can be drawn: what's open stays, with one line saying so; with nothing open, the line is all. */
fn trouble(why: &str, text: &str) {
    let shown = st(|s| s.here.is_some() && s.view["text"].is_null());
    let whole = !shown || matches!(why, "refused" | "not_connected");
    show(if whole { json!({ "busy": false, "note": null, "why": why, "text": text }) } else { json!({ "busy": false, "note": text, "again": why != "said" }) });
}

fn heard(v: Value) {
    if !st(|s| s.open) {
        return;
    }
    take(v);
    if st(|s| s.changed && s.asked.is_empty()) {
        again();
    }
}

fn take(v: Value) {
    if v["pics"].is_object() && v.get("seq").is_none() {
        let pics = st(|s| {
            if let (Some(a), Some(b)) = (s.pics.as_object_mut(), v["pics"].as_object()) {
                a.extend(b.clone());
            }
            s.pics.clone()
        });
        return ab::data("store_pics", pics);
    }
    if v["stale"] == true {
        return again();
    }
    if v["connection"].is_boolean() {
        // Connected while the view was open, or connected to another store: start over. Disconnected: say so.
        return if v["connection"] == true { start() } else { trouble("not_connected", "This box isn't connected to a store.") };
    }
    if v["act"].is_object() {
        return do_link(&v["act"]);
    }
    let seq = v["seq"].as_u64().unwrap_or(0);
    let Some((why, place, overtaken)) = st(|s| {
        if s.sending.as_ref().is_some_and(|x| x.0 == seq) {
            s.sending = None;
        }
        s.asked.remove(&seq).map(|(w, p)| (w, p, seq < s.newest))
    }) else { return };
    show_fields();
    // Something asked for since answers for the view; only a refusal is still worth a line.
    if overtaken {
        return;
    }
    if v["ok"] != true {
        let (code, text) = (v["why"].as_str().unwrap_or("bad"), v["text"].as_str().unwrap_or(""));
        if code == "gone" {
            // A page of its own, so Back works from it.
            arrive(why, place, json!({ "title": "", "rows": [], "acts": {}, "fields": {}, "key": "", "pics": {} }));
            return show(json!({ "busy": false, "why": code, "text": text }));
        }
        if why == Why::Again && code != "refused" && code != "not_connected" {
            return show(json!({ "busy": false, "note": format!("{text} This is what the store sent before."), "again": true }));
        }
        return trouble(code, text);
    }
    if v["same"] == true || v["done"] == true {
        return show(json!({ "busy": false, "note": null }));
    }
    let place = Place { screen: v["screen"].as_str().unwrap_or("").into(), params: v["params"].clone() };
    arrive(why, place, v);
}

/** Puts an answered screen in the view. The same name replaces what's open; another goes on top, with Back. */
fn arrive(why: Why, place: Place, mut v: Value) {
    let new = st(|s| {
        let new = s.here.as_ref().is_none_or(|h| h.screen != place.screen);
        if why == Why::Back {
            s.trail.pop();
        } else if let (true, Some(h)) = (new, s.here.clone()) {
            s.trail.push(h);
            // Round and round: the way back stays a short one.
            if s.trail.len() > 50 {
                s.trail.remove(0);
            }
        }
        s.here = Some(place);
        s.etag = v["etag"].take();
        s.acts = v["acts"].take();
        let was = std::mem::take(&mut s.fields);
        for (id, f) in v["fields"].as_object().cloned().unwrap_or_default() {
            // What was typed stays, unless the store now says something else about this field than it did.
            let said = f["value"].as_str().unwrap_or("").to_string();
            let same = was.get(&id).is_none_or(|w| w["value"] == f["value"]);
            if (new && why != Why::Back) || !same || !s.typed.contains_key(&id) {
                s.typed.insert(id.clone(), said);
            }
            s.fields.insert(id, f);
        }
        s.pics = v["pics"].take();
        new && why != Why::Back
    });
    let key = v["key"].as_str().unwrap_or("").to_string();
    ab::data("store_pics", st(|s| s.pics.clone()));
    ab::data("store_screen", v["rows"].take());
    show_fields();
    show(json!({ "busy": false, "note": null, "text": null, "why": null, "title": v["title"], "list": st(|s| format!("store-page-{}-{key}", s.lists)) }));
    // Drawn before and opened anew: from the top. Back keeps it where it was.
    if new && st(|s| !s.seen.insert(key.clone())) {
        ab::run(json!({ "do": "ui.scroll", "id": format!("store-page-{}-{key}", st(|s| s.lists.clone())), "to": "top" }));
    }
}

fn start() {
    let now = ab::ctx("now").as_f64().unwrap_or(0.);
    st(|s| {
        s.lists = format!("{}", (now * 1000.) as u64);
        s.seen.clear();
        s.trail.clear();
        s.here = None;
        s.typed.clear();
        s.asked.clear();
        s.sending = None;
    });
    ab::data("store_screen", Value::Null);
    show(json!({ "why": null, "text": null, "title": "" }));
    ask(Why::Go, Place::default(), json!({}));
}

fn close() {
    st(|s| s.open = false);
    for name in ["store_screen", "store_pics", "store_now", "store_view"] {
        ab::data(name, Value::Null);
    }
    ab::run(json!({ "do": "script.suspend", "name": ME }));
}

fn do_link(a: &Value) {
    let Some(url) = a["link"].as_str() else { return };
    let open = json!({ "do": "open", "url": url });
    ab::run(if a["own"] == true { open } else { json!({ "do": "confirm", "title": "Open this in your browser?", "text": url, "confirm": "Open", "then": open }) });
}

/** What a click, a key or typing does: one of the open screen's checked actions, by its name in `acts`. */
fn act(name: &str, by_hand: bool, button: bool) {
    let a = st(|s| s.acts[name].clone());
    if a.get("link").is_some() {
        return do_link(&a);
    }
    if let Some(o) = a.get("open") {
        return ask(Why::Go, Place { screen: o["screen"].as_str().unwrap_or("").into(), params: o["params"].clone() }, json!({}));
    }
    let (Some(send), Some(here)) = (a.get("send"), st(|s| s.here.clone())) else { return };
    if button && st(|s| s.sending.is_some()) {
        return;
    }
    let fields: Value = st(|s| s.fields.iter().filter_map(|(id, f)| Some((f["id"].as_str()?.to_string(), json!(s.typed.get(id)?)))).collect::<ab::serde_json::Map<_, _>>()).into();
    // `press` says a person did this: the app marks real clicks and keys, and nothing else can (docs: by_hand).
    ask(Why::Sent, here, json!({ "event": send["event"], "data": send["data"], "fields": fields, "press": by_hand }));
    if button {
        st(|s| s.sending = Some((s.seq, name.to_string())));
        show_fields();
    }
}

fn init() {
    ab::lean();
    ab::on_lite("start", |p| {
        if p["resumed"] == true {
            return;
        }
        // Reloaded with the view open (an order changed the settings): back to where it was.
        let at = ab::ctx("data.store_view.at");
        if ab::ctx("data.store_view.open") == true {
            st(|s| (s.open, s.view) = (true, json!({ "open": true })));
            st(|s| s.lists = "again".into());
            ask(Why::Go, Place { screen: at["screen"].as_str().unwrap_or("").into(), params: at["params"].clone() }, json!({}));
        } else {
            ab::run(json!({ "do": "script.suspend", "name": ME }));
        }
    });
    ab::action_lite("store.open", |_| {
        if !st(|s| std::mem::replace(&mut s.open, true)) {
            st(|s| s.view = json!({ "open": true }));
            start();
        }
    });
    ab::action_lite("store.close", |_| close());
    ab::action_lite("store.retry", |_| match st(|s| s.here.clone()) {
        Some(here) => ask(Why::Again, here, json!({})),
        None => start(),
    });
    ab::action_lite("store.note.close", |_| show(json!({ "note": null })));
    ab::action_lite("store.back", |_| match st(|s| s.trail.last().cloned()) {
        Some(p) => ask(Why::Back, p, json!({})),
        None => close(),
    });
    ab::action_lite("store.screen.do", |a| act(a["act"].as_str().unwrap_or(""), a["by_hand"] == true, true));
    ab::action_lite("store.screen.type", |a| {
        let (id, text, by_hand) = (a["id"].as_str().unwrap_or("").to_string(), a["text"].as_str().unwrap_or("").to_string(), a["by_hand"] == true);
        let Some(f) = st(|s| s.fields.get(&id).cloned()) else { return };
        if let Some(o) = f["options"].as_array() {
            if !o.contains(&json!(text)) {
                return;
            }
        }
        st(|s| s.typed.insert(id, text));
        show_fields();
        if a["enter"] == true || f["live"] == true {
            act(f["act"].as_str().unwrap_or(""), by_hand, false);
        }
    });
    ab::action_lite("store.screen.link", |a| helper(&json!({ "link": a["url"] }).to_string()));
    ab::on_lite("window.resized", |_| {
        let narrow = window_size().0 < NARROW;
        if st(|s| s.here.is_some() && s.narrow != narrow) {
            again();
        }
    });
}
