/*! The terminal extension, app half: the `terminal` node, a folder's terminal tabs and the actions that drive them.
The shells run in tmux sessions on the folder's machine, under its daemon (`daemon/`, crate `abox-ext-terminal-daemon`),
so they outlive the app.

A folder's tabs are UI state, so they outlive it too: `terms:PATH` lists them, `term_active:PATH` names the one
shown. The views here are what's attached now. */

mod settings;
mod view;

use abox_ext::{AppExt, Caller, Facts, Host, Node, Place};
use gpui_kit::*;
use serde_json::{json, Map, Value};
use settings::TerminalSettings;
use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};
use view::{Shell, TerminalView};

/** How long `focus` waits for a terminal the same action just opened: it's made when it first draws. */
const FOCUS_WAIT: Duration = Duration::from_millis(500);

/** A view on a shell, and the folder whose tab it is (none for a session a node named itself). */
struct Open {
    view: Entity<TerminalView>,
    folder: Option<String>,
}

#[derive(Default)]
struct Terminals {
    settings: TerminalSettings,
    /** By view key: a folder's first shell under its path, its others under `PATH#ID`, a session under the node's key. */
    open: HashMap<String, Open>,
    /** By machine and the id its daemon gave: ids are only unique per daemon. */
    by_id: HashMap<(String, u64), WeakEntity<TerminalView>>,
    /** Output that came before the answer saying whose it is: a shell's first prompt, often. */
    early: HashMap<(String, u64), Vec<String>>,
    /** The folder whose terminal gets the typing when it's drawn, and until when. */
    focus_next: Option<(String, Instant)>,
}

thread_local! {
    static TERMINALS: RefCell<Terminals> = RefCell::default();
}

/** Nothing that draws, updates a view or asks the app may run inside `f`: it could come back here. */
fn with<R>(f: impl FnOnce(&mut Terminals) -> R) -> R {
    TERMINALS.with(|t| f(&mut t.borrow_mut()))
}

/** A daemon said which id a view's terminal has. Returns what that terminal already wrote. */
fn opened(machine: &str, id: u64, view: WeakEntity<TerminalView>) -> Vec<String> {
    with(|t| {
        let key = (machine.to_string(), id);
        t.by_id.insert(key.clone(), view);
        t.early.remove(&key).unwrap_or_default()
    })
}

/** A folder's terminal tabs: [{id, label, command?, cwd?, host?}]; the first shell has id "1". */
fn tabs(app: &dyn Facts, path: &str) -> Vec<Value> {
    match app.state(&format!("terms:{path}")) {
        Some(Value::Array(t)) if !t.is_empty() => t,
        _ => vec![json!({"id": "1", "label": app.text("terminal", "Terminal", &[])})],
    }
}

/** The tab shown: the one chosen, if it's still there. */
fn active(app: &dyn Facts, path: &str) -> String {
    let want = app.state(&format!("term_active:{path}"));
    active_of(&tabs(app, path), want.as_ref().and_then(Value::as_str))
}

fn active_of(tabs: &[Value], want: Option<&str>) -> String {
    let want = want.unwrap_or("1");
    let has = tabs.iter().any(|t| t["id"].as_str() == Some(want));
    if has { want.to_string() } else { tabs.first().and_then(|t| t["id"].as_str()).unwrap_or("1").to_string() }
}

fn view_key(path: &str, id: &str) -> String {
    if id == "1" { path.to_string() } else { format!("{path}#{id}") }
}

fn existing(key: &str) -> Option<Entity<TerminalView>> {
    with(|t| t.open.get(key).map(|o| o.view.clone()))
}

fn make(key: String, folder: Option<String>, what: Shell, host: &mut dyn Host) -> Entity<TerminalView> {
    let daemon = host.daemon(&what.host);
    let settings = with(|t| t.settings.clone());
    let view = host.window().1.new(|cx| TerminalView::new(daemon, what, &settings, cx));
    with(|t| t.open.insert(key, Open { view: view.clone(), folder }));
    view
}

/** The view of a folder's tab, made if it isn't there; None while its machine is out of reach. */
fn tab_view(path: &str, id: &str, host: &mut dyn Host) -> Option<Entity<TerminalView>> {
    tab_view_with(path, id, None, None, host)
}

/** The view for one terminal tab, made on first show: the tab's own command, folder and machine (`terminal.new`),
else `cwd` and `command` given here (a `terminal` node's props), else a shell in the folder. Each id is its own
shell, so several `terminal` nodes with their own `id` (tiles) for one folder each get one. */
fn tab_view_with(path: &str, id: &str, cwd: Option<String>, command: Option<String>, host: &mut dyn Host) -> Option<Entity<TerminalView>> {
    let key = view_key(path, id);
    if let Some(v) = existing(&key) {
        return Some(v);
    }
    let place = host.place(Some(path))?;
    let tab = tabs(host.facts(), path).into_iter().find(|t| t["id"].as_str() == Some(id)).unwrap_or(Value::Null);
    let of = |k: &str| tab[k].as_str().map(str::to_string);
    // A tab may name its own folder and machine (`terminal.new {cwd, host}`).
    let machine = of("host").unwrap_or(place.host);
    if !host.online(Some(&machine)) {
        return None;
    }
    let what = Shell {
        host: machine,
        session: None,
        cwd: Some(of("cwd").or(cwd).unwrap_or(place.path)),
        name: (id != "1").then(|| id.to_string()),
        command: of("command").or(command),
    };
    Some(make(key, Some(path.to_string()), what, host))
}

/** Lets go of views without ending their shells. */
fn detach(which: impl Fn(&str, &Open) -> bool, cx: &mut App) {
    let gone: Vec<Open> = with(|t| {
        let keys: Vec<String> = t.open.iter().filter(|(k, o)| which(k, o)).map(|(k, _)| k.clone()).collect();
        keys.iter().filter_map(|k| t.open.remove(k)).collect()
    });
    for o in gone {
        o.view.read(cx).detach();
    }
    with(|t| t.by_id.retain(|_, v| v.upgrade().is_some()));
}

fn text(a: &Map<String, Value>, k: &str) -> Option<String> {
    a.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
}

/** The folder an action is about: `path`, or the selected one. */
fn folder(a: &Map<String, Value>, host: &dyn Facts) -> Option<String> {
    text(a, "path").or_else(|| host.place(None).map(|p| p.path))
}

/** Shows the bottom panel's terminal side (the state keys the layouts use). */
fn show(path: &str, id: &str, host: &mut dyn Host) {
    host.set_state(&format!("term_active:{path}"), id.into());
    host.set_state("bottom_tab", "terminal".into());
}

fn new_tab(path: &str, a: &Map<String, Value>, host: &mut dyn Host) {
    let mut tabs = tabs(host.facts(), path);
    let id = text(a, "id").unwrap_or_else(|| {
        let last = tabs.iter().filter_map(|t| t["id"].as_str()?.parse::<u32>().ok()).max().unwrap_or(1);
        (last + 1).to_string()
    });
    if !tabs.iter().any(|t| t["id"].as_str() == Some(id.as_str())) {
        let n = (tabs.len() + 1).to_string();
        let mut tab = json!({"id": id, "label": text(a, "label").unwrap_or_else(|| host.text("terminal_n", "Terminal {n}", &[("n", &n)]))});
        // Its own folder and machine instead of the worktree's.
        for k in ["command", "cwd", "host"] {
            if let Some(v) = text(a, k) {
                tab[k] = v.into();
            }
        }
        tabs.push(tab);
        host.set_state(&format!("terms:{path}"), tabs.into());
    }
    show(path, &id, host);
    host.set_state("terminal_open", true.into());
}

fn close_tab(path: &str, id: &str, host: &mut dyn Host) {
    let mut tabs = tabs(host.facts(), path);
    let Some(i) = tabs.iter().position(|t| t["id"].as_str() == Some(id)).filter(|_| tabs.len() > 1) else {
        // A shell drawn by a `terminal` node with this id (a tile) ends too, tab or not.
        if !tabs.iter().any(|t| t["id"].as_str() == Some(id)) {
            if let Some(o) = with(|t| t.open.remove(&view_key(path, id))) {
                o.view.read(host.window().1).kill();
            }
        }
        return;
    };
    let was_active = active(host.facts(), path) == id;
    tabs.remove(i);
    if let Some(o) = with(|t| t.open.remove(&view_key(path, id))) {
        o.view.read(host.window().1).kill();
    }
    if was_active {
        let next = tabs[i.min(tabs.len() - 1)]["id"].clone();
        host.set_state(&format!("term_active:{path}"), next);
    }
    host.set_state(&format!("terms:{path}"), tabs.into());
}

/** Actions on one open terminal: tab `id` (default the active one) of the folder. */
fn drive(name: &str, a: &Map<String, Value>, host: &mut dyn Host) {
    let found = folder(a, host.facts()).and_then(|path| {
        let id = text(a, "id").unwrap_or_else(|| active(host.facts(), &path));
        existing(&view_key(&path, &id))
    });
    let Some(t) = found else { return host.note(format!("{name}: no open terminal there")) };
    let (_, cx) = host.window();
    match name {
        "terminal.type" => {
            let text = a.get("text").and_then(Value::as_str);
            let keys: Vec<&str> = match a.get("keys") {
                Some(Value::Array(k)) => k.iter().filter_map(Value::as_str).collect(),
                Some(Value::String(k)) => vec![k],
                _ => vec![],
            };
            let bad: Vec<&str> = t.update(cx, |t, cx| {
                if let Some(text) = text {
                    t.type_text(text);
                }
                cx.notify();
                keys.into_iter().filter(|k| !t.press(k)).collect()
            });
            if !bad.is_empty() {
                host.note(format!("terminal.type: unknown keys {bad:?}"));
            }
        }
        "terminal.scroll" => {
            let bottom = a.get("to").and_then(Value::as_str) == Some("bottom");
            let lines = a.get("lines").and_then(Value::as_i64).unwrap_or(0) as i32;
            t.update(cx, |t, cx| {
                if bottom { t.to_bottom() } else { t.scroll(lines) }
                cx.notify();
            });
        }
        "terminal.select_text" => {
            let at = |k: &str| {
                let p = a.get(k)?;
                Some((p.get("line").and_then(Value::as_i64).unwrap_or(0) as i32, p.get("column").and_then(Value::as_u64).unwrap_or(0) as usize))
            };
            let all = a.get("all").and_then(Value::as_bool) == Some(true);
            let text = t.update(cx, |t, cx| {
                t.select_text(all, at("from"), at("to"));
                cx.notify();
                t.selection_text()
            });
            if let Some(text) = text.filter(|_| a.get("copy").and_then(Value::as_bool) == Some(true)) {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        }
        "terminal.paste" => {
            let text = a.get("text").and_then(Value::as_str).map(str::to_string).or_else(|| cx.read_from_clipboard().and_then(|c| c.text()));
            if let Some(text) = text {
                t.update(cx, |t, cx| {
                    t.paste(&text);
                    cx.notify();
                });
            }
        }
        _ => {
            if let Some(text) = t.read(cx).selection_text() {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        }
    }
}

/** Gives the typing to the active terminal of `path`; false when it isn't there to take it. */
fn focus_now(path: &str, host: &mut dyn Host) -> bool {
    let Some(v) = existing(&view_key(path, &active(host.facts(), path))) else { return false };
    let (window, cx) = host.window();
    v.read(cx).focus_handle(cx).focus(window, cx);
    true
}

pub struct Terminal;

pub static EXT: Terminal = Terminal;

impl AppExt for Terminal {
    fn name(&self) -> &'static str {
        "terminal"
    }
    fn capabilities(&self) -> Vec<(&'static str, &'static str)> {
        vec![
            ("terminal:view", "the `terminal` node, a folder's terminal tabs and the `terminal.*` actions"),
            ("terminal:session", "a `terminal` node on any tmux session (`props.session`), let go of with `terminal.detach`"),
            ("terminal:focus_path", "`focus {area: terminal, path}` gives typing to the active terminal tab at that path; without it the call goes to the selected worktree's"),
        ]
    }
    fn nodes(&self) -> &'static [(&'static str, &'static str)] {
        &[("terminal", "The built-in terminal for a worktree: its active tab. `props.path` (default the selected worktree). Or any tmux session: `props.session`, on machine `props.host`, kept under `props.key` (default the session) until `terminal.detach`; `props.focus` gives it the typing when it opens. Look: settings `terminal`, or `props.font_size`, `font_family`, `line_height`, `padding`.")]
    }
    fn actions(&self) -> &'static [(&'static str, &'static str)] {
        &[
            ("terminal.new", "{path?, id?, label?, command?, cwd?, host?}: a terminal tab under the worktree (a fresh shell, or `command`), in the worktree's folder on its machine unless cwd / host say otherwise"),
            ("terminal.select / terminal.close", "{path?, id}: show or close a terminal tab (the last one can't be closed); `.selected.terminals` lists them"),
            ("terminal.detach", "{key, then?}: let go of a `terminal` node's session (it keeps running); `then` runs if that terminal had the typing"),
            ("terminal.type", "{text?, keys?: [\"enter\", \"ctrl-c\", \"up\", ...], path?, id?}: type into the worktree's active terminal tab (or tab `id`); text first, then each key"),
            ("terminal.scroll", "{lines?, to?: \"bottom\", path?, id?}: scroll a terminal's own history (lines > 0 goes back)"),
            ("terminal.copy", "{path?, id?}: copy a terminal's selection to the clipboard"),
            ("terminal.select_text", "{all? | from: {line, column}, to?: {line, column}, copy?, path?, id?}: select a terminal's text (lines as inspect.json's `cursor`: 0 is the screen's top, negative is history); neither clears it; copy also copies it"),
            ("terminal.paste", "{text?, path?, id?}: paste text (default: the clipboard) into a terminal, bracketed when the program asked for it"),
            ("shell.open", "{task, output, label?, path?}: a terminal tab following a background shell's output file"),
        ]
    }
    fn settings(&self) -> &'static [(&'static str, &'static str)] {
        &[("terminal", "Terminal font, size, padding, colors.")]
    }

    /** Tab and shift-Tab go to the shell (see `view::init`). */
    fn app_started(&self, cx: &mut App) {
        view::init(cx);
    }
    fn window_opened(&self, _: &mut App) {
        let old = with(std::mem::take);
        drop(old);
    }
    fn settings_changed(&self, app: &dyn Facts, cx: &mut App) {
        let read = app.setting("terminal").map(serde_json::from_value::<TerminalSettings>).unwrap_or_else(|| Ok(TerminalSettings::default()));
        let settings = match read {
            Ok(s) => s,
            // The last good ones stay.
            Err(e) => return app.note(format!("settings `terminal`: {e}")),
        };
        let views: Vec<Entity<TerminalView>> = with(|t| {
            t.settings = settings.clone();
            t.open.values().map(|o| o.view.clone()).collect()
        });
        for v in views {
            v.update(cx, |v, cx| {
                v.apply_settings(&settings);
                cx.notify();
            });
        }
    }
    fn place_selected(&self, place: &Place, host: &mut dyn Host) {
        let (eager, keep) = with(|t| (t.settings.open_on_select, t.settings.keep_views.max(1)));
        if eager {
            tab_view(&place.path, "1", host);
        }
        let recent: Vec<String> = std::iter::once(place.path.clone()).chain(host.recent_places().into_iter().filter(|p| *p != place.path)).take(keep).collect();
        detach(|_, o| o.folder.as_ref().is_some_and(|f| !recent.contains(f)), host.window().1);
    }

    fn node(&self, n: Node, host: &mut dyn Host) -> Vec<AnyElement> {
        let mut take_typing = false;
        let view = match text(n.props, "session") {
            Some(session) => {
                let key = text(n.props, "key").unwrap_or_else(|| session.clone());
                let machine = text(n.props, "host").or_else(|| host.place(None).map(|p| p.host)).unwrap_or_default();
                existing(&key).or_else(|| {
                    host.online(Some(&machine)).then(|| {
                        take_typing = n.props.get("focus").and_then(Value::as_bool) == Some(true);
                        make(key, None, Shell { host: machine, session: Some(session), ..Default::default() }, host)
                    })
                })
            }
            None => folder(n.props, host.facts()).and_then(|path| {
                // A node with an `id` draws that tab's own shell (a tile), started on first show; without, the active tab.
                let v = match text(n.props, "id") {
                    Some(id) => tab_view_with(&path, &id, text(n.props, "cwd"), text(n.props, "command"), host),
                    None => tab_view(&path, &active(host.facts(), &path), host),
                };
                take_typing = v.is_some() && with(|t| t.focus_next.take_if(|(p, _)| *p == path).is_some());
                v
            }),
        };
        let Some(view) = view else { return vec![] };
        let overrides = view::overrides(n.props, |name| host.theme(name));
        let (window, cx) = host.window();
        let active = window.is_window_active();
        view.update(cx, |t, cx| {
            t.set_overrides(overrides, cx);
            t.note_shown(n.frame, active);
        });
        if take_typing {
            view.read(cx).focus_handle(cx).focus(window, cx);
        }
        vec![div().size_full().child(view).into_any_element()]
    }

    fn action(&self, name: &str, a: &Map<String, Value>, _: Caller, host: &mut dyn Host) {
        let path = folder(a, host.facts());
        match name {
            "terminal.new" => {
                if let Some(path) = path {
                    new_tab(&path, a, host);
                }
            }
            "terminal.select" => {
                if let (Some(path), Some(id)) = (path, text(a, "id")) {
                    show(&path, &id, host);
                }
            }
            "terminal.close" => {
                if let (Some(path), Some(id)) = (path, text(a, "id")) {
                    close_tab(&path, &id, host);
                }
            }
            "terminal.detach" => {
                let Some(key) = text(a, "key") else { return host.note("terminal.detach needs a key".into()) };
                let Some(v) = existing(&key) else { return };
                let (window, cx) = host.window();
                let typing = v.read(cx).is_focused(window);
                drop(v);
                detach(|k, _| k == key, cx);
                if let Some(then) = a.get("then").filter(|_| typing) {
                    host.then(then, &[]);
                }
            }
            "shell.open" => {
                if let (Some(path), Some(task), Some(output)) = (path, text(a, "task"), text(a, "output")) {
                    let label = text(a, "label").unwrap_or_else(|| host.text("background_shell", "Background shell", &[]));
                    let quoted = format!("'{}'", output.replace('\'', "'\\''"));
                    let tab = json!({"id": format!("task-{task}"), "label": label, "command": format!("tail -n +1 -F {quoted}")});
                    new_tab(&path, tab.as_object().unwrap_or(&Map::new()), host);
                }
            }
            _ => drive(name, a, host),
        }
    }

    /** The wait for a terminal to focus is over. */
    fn woken(&self, host: &mut dyn Host) {
        if let Some((path, _)) = with(|t| t.focus_next.take_if(|(_, until)| *until <= Instant::now())) {
            host.note(format!("focus: no terminal at {path}"));
        }
    }

    fn daemon_events(&self) -> &'static [&'static str] {
        &["term_output", "term_exit"]
    }
    fn daemon_event(&self, machine: &str, event: &str, data: &Value, cx: &mut App) {
        let Some(id) = data["term_id"].as_u64() else { return };
        let key = (machine.to_string(), id);
        if event.ends_with("exit") {
            with(|t| t.early.remove(&key));
            return;
        }
        let Some(bytes) = data["data"].as_str() else { return };
        match with(|t| t.by_id.get(&key).cloned()) {
            // Straight to its view, which draws itself.
            Some(v) => {
                let _ = v.update(cx, |t, cx| t.output(bytes, cx));
            }
            None => with(|t| t.early.entry(key).or_default().push(bytes.to_string())),
        }
    }
    fn daemon_lost(&self, machine: &str, cx: &mut App) {
        let views: Vec<(String, Entity<TerminalView>)> = with(|t| {
            t.by_id.retain(|(m, _), _| m != machine);
            t.early.retain(|(m, _), _| m != machine);
            t.open.iter().map(|(k, o)| (k.clone(), o.view.clone())).collect()
        });
        let gone: Vec<String> = views.into_iter().filter(|(_, v)| v.read(cx).host == machine).map(|(k, _)| k).collect();
        let closed: Vec<Option<Open>> = with(|t| gone.iter().map(|k| t.open.remove(k)).collect());
        drop(closed);
    }

    fn context(&self, app: &dyn Facts) -> Vec<(&'static str, Value)> {
        let Some(place) = app.place(None) else { return vec![("selected.terminals", json!([]))] };
        let on = active(app, &place.path);
        let tabs: Vec<Value> = tabs(app, &place.path)
            .into_iter()
            .map(|mut t| {
                let shown = t["id"].as_str() == Some(on.as_str());
                if let Value::Object(o) = &mut t {
                    o.insert("active".into(), shown.into());
                }
                t
            })
            .collect();
        vec![("selected.terminals", tabs.into())]
    }
    /** Which view the node shows, and what it would be made from. */
    fn news(&self, _: &str, props: &Value, app: &dyn Facts) -> u64 {
        let mut s = std::collections::hash_map::DefaultHasher::new();
        let prop = |k: &str| props.get(k).and_then(Value::as_str);
        if let Some(session) = prop("session") {
            existing(prop("key").unwrap_or(session)).map(|v| v.entity_id()).hash(&mut s);
            app.online(prop("host")).hash(&mut s);
        } else if let Some(place) = app.place(prop("path")) {
            let id = active(app, &place.path);
            existing(&view_key(&place.path, &id)).map(|v| v.entity_id()).hash(&mut s);
            (app.online(Some(&place.host)), place.path.as_str(), Value::from(tabs(app, &place.path)).to_string(), id).hash(&mut s);
        }
        s.finish()
    }

    fn areas(&self) -> &'static [&'static str] {
        &["terminal"]
    }
    fn focus(&self, _: &str, path: Option<&str>, host: &mut dyn Host) {
        let Some(place) = host.place(None).filter(|_| path.is_none()) else {
            return self.focus_soon(path, host);
        };
        self.place_selected(&place, host);
        self.focus_soon(Some(&place.path), host);
    }
    fn focused(&self, window: &Window, cx: &App) -> Option<&'static str> {
        let views: Vec<Entity<TerminalView>> = with(|t| t.open.values().map(|o| o.view.clone()).collect());
        views.iter().any(|v| v.read(cx).is_focused(window)).then_some("terminal")
    }

    fn inspect(&self) -> Value {
        with(|t| json!({"attached": t.open.len(), "early": t.early.len()}))
    }
    /** Every attached terminal, by view key. */
    fn views(&self, app: &dyn Facts, cx: &App) -> Option<(&'static str, Value)> {
        let n = app.setting("inspect.terminal_lines").and_then(|v| v.as_f64()).unwrap_or(40.).max(0.) as usize;
        let views: Vec<(String, Entity<TerminalView>)> = with(|t| t.open.iter().map(|(k, o)| (k.clone(), o.view.clone())).collect());
        // Each with its `path` and `id` (`PATH` is a folder's first shell, `PATH#ID` a tab or tile, `screen:CHAT` an agent's screen).
        let entry = |k: &str, v: &Entity<TerminalView>| {
            let mut d = v.read(cx).describe(n);
            let (path, id) = match (k.strip_prefix("screen:"), k.split_once('#')) {
                (Some(chat), _) => (chat.to_string(), Value::Null),
                (None, Some((p, id))) => (p.to_string(), Value::String(id.to_string())),
                (None, None) => (k.to_string(), Value::String("1".into())),
            };
            if let Value::Object(o) = &mut d {
                o.insert("path".into(), Value::String(path));
                o.insert("id".into(), id);
            }
            d
        };
        Some(("terminals", Value::Object(views.iter().map(|(k, v)| (k.clone(), entry(k, v))).collect())))
    }
}

impl Terminal {
    /** Now, or when the terminal first draws; said so when it never does. */
    fn focus_soon(&self, path: Option<&str>, host: &mut dyn Host) {
        let Some(path) = path.filter(|p| !focus_now(p, host)) else { return };
        with(|t| t.focus_next = Some((path.to_string(), Instant::now() + FOCUS_WAIT)));
        let cx = host.window().1;
        let wait = cx.background_executor().timer(FOCUS_WAIT);
        cx.background_executor()
            .spawn(async move {
                wait.await;
                abox_ext::wake("terminal");
            })
            .detach();
        host.refresh();
    }
}

#[cfg(test)]
mod tests {
    // Not all of it: gpui's `test` would take the place of Rust's.
    use super::{active_of, opened, view_key, with, AppExt as _, WeakEntity, EXT};
    use serde_json::json;

    #[test]
    fn the_shown_tab_is_one_that_exists() {
        let tabs = [json!({"id": "1"}), json!({"id": "task-a"})];
        assert_eq!(active_of(&tabs, None), "1");
        assert_eq!(active_of(&tabs, Some("task-a")), "task-a");
        assert_eq!(active_of(&tabs, Some("gone")), "1");
        assert_eq!(active_of(&tabs[1..], Some("gone")), "task-a");
    }

    /** Saved layouts and other tools read views by these keys. */
    #[test]
    fn a_first_shell_is_kept_under_its_folder() {
        assert_eq!(view_key("/w", "1"), "/w");
        assert_eq!(view_key("/w", "2"), "/w#2");
    }

    /** A shell often prints its prompt before the answer that says which view it belongs to. */
    #[test]
    fn output_before_the_answer_is_kept_for_its_view() {
        with(|t| t.early.insert(("a".into(), 3), vec!["cHJvbXB0".into()]));
        assert!(opened("b", 3, WeakEntity::new_invalid()).is_empty(), "another machine's 3");
        assert_eq!(opened("a", 3, WeakEntity::new_invalid()), ["cHJvbXB0"]);
        assert!(opened("a", 3, WeakEntity::new_invalid()).is_empty());
    }

    /** The manifest's list is what a build without this extension says it's missing. */
    #[test]
    fn the_manifest_offers_what_the_extension_has() {
        let manifest = include_str!("../Cargo.toml");
        for (names, key) in [(EXT.nodes(), "nodes"), (EXT.actions(), "actions")] {
            let line = manifest.lines().find(|l| l.starts_with(&format!("{key} = "))).unwrap();
            let offered: Vec<&str> = line.split('"').skip(1).step_by(2).collect();
            let has: Vec<&str> = names.iter().flat_map(|(n, _)| n.split(" / ")).collect();
            assert_eq!(offered, has);
        }
    }
}
