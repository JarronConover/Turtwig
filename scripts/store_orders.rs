/* Store orders for a.box (built in; settings `store.orders: false` turns it off).
Connects the box: `abox://store/connect` links from the store (a sheet asks first), or palette "Connect to store"
(a code from the store page, or a code this box shows). When `<settings dir>/store.json` exists, keeps the live
link running (`bin/store-checkout listen`: the store's stream, so orders, undos and updates are claimed within a
second) and asks every 30s (`bin/store-checkout next`) only while that link is down. Each ask is the box's (an undo,
then a result another runner made, `next_apply`: its pending checks run here before it goes in, or it goes back to
that runner as a fix) and then this box's own runner's (`claim` on the runner protocol). Publishes every run's
progress as `.data.store_orders`, posts an inbox note when an order is in your box or failed, offers Undo in the
palette, and restarts the app on an adopted build once you have been away from the window a minute.
Palette "Publish this to the store" (the selected worktree) and "Publish my settings changes to the store" run
`bin/store-checkout publish`: it packages the change, checks it on core and sends the store a draft; the pill shows its
progress and the inbox note links the draft to confirm.
*/

use std::cell::RefCell;
use std::collections::HashMap;

#[derive(Default)]
struct St {
    settings: String,
    runs_dir: String,
    source: String,                // the box's agent-box checkout
    seen: HashMap<String, String>, // run -> last status seen
    primed: bool,
    polling: bool,
    away_ticks: u32, // refreshes (5s apart) since the window last lost focus
    link_started: f64,
    keepalive_at: f64,
    link_state: String,
    told_reconnect: bool,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
}

const ACTIVE: [&str; 11] = ["queued", "claimed", "planning", "plan_ready", "applying", "adapting", "verifying", "adopting", "undoing", "drafting", "publishing"];
const QUIET_TICKS: u32 = 12; // a minute of refreshes
const DEVICE_TITLE: &str = "Connect to the store";

fn env(name: &str) -> String {
    ab::call_sync("env", json!({ "name": name })).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
}

fn label(status: &str, kind: &str) -> &'static str {
    match (status, kind) {
        ("queued" | "claimed", "core" | "move") => "Waiting to start",
        ("planning" | "plan_ready" | "applying" | "adapting", "core") => "Getting a.box ready",
        ("verifying", "core") => "Building and checking a.box",
        ("adopting", "core") => "Updating a.box",
        ("adopted", "core") => "a.box is updated",
        ("undoing", "core") => "Going back to the a.box you had",
        ("planning" | "plan_ready" | "applying" | "adapting", "move") => "Getting your box ready to move",
        ("verifying", "move") => "Building and checking your box on core",
        ("adopting", "move") => "Moving your box onto core",
        ("adopted", "move") => "Your box is on core",
        ("undoing", "move") => "Putting your box back as it was",
        ("adopting", "update") => "Updating in your box",
        ("adopting", "remove") => "Taking out of your box",
        ("adopted", "update") => "Updated",
        ("adopted", "remove") => "Out of your box",
        ("undoing", "remove") => "Putting back in your box",
        ("queued", "publish") => "Waiting to publish",
        ("drafting", "publish") => "Writing the listing",
        ("verifying", "publish") => "Checking on core",
        ("publishing", _) => "Publishing",
        ("claimed" | "planning" | "plan_ready" | "applying" | "adapting" | "verifying", "install_check") => "Checking on core",
        ("verifying", "apply") => "Checking on your box",
        ("published", _) => "In the store",
        ("ready", "publish") => "Ready to confirm",
        ("failed", "publish") => "Publish failed",
        _ => label_of(status),
    }
}

fn label_of(status: &str) -> &'static str {
    match status {
        "claimed" => "Picked up",
        "planning" => "Planning",
        "plan_ready" => "Plan ready",
        "applying" => "Applying",
        "adapting" => "Adapting",
        "verifying" => "Checking",
        "adopting" => "Adding to your box",
        "undoing" => "Taking out of your box",
        "adopted" => "In your box",
        "apply_ready" => "Going into your box",
        "fix_requested" => "Sent back to fix",
        "undone" => "Undone",
        "failed" => "Failed",
        "cancelled" => "Cancelled",
        "skipped" => "Left for another box",
        _ => "Queued",
    }
}

/** A run's kind for labels: `apply` while the box checks a result another runner made (status.json `ranOn`). */
fn kind_of(r: &Value) -> &str {
    if let k @ ("core" | "move") = change_of(r) {
        return k;
    }
    if r["ranOn"].is_string() { "apply" } else { r["kind"].as_str().unwrap_or("install") }
}

/** What an order changes: `core` for an update of a.box itself, else its own kind (`move` puts a box onto a.box core). */
fn change_of(r: &Value) -> &str {
    match r["kind"].as_str().unwrap_or("install") {
        "update" if r["items"][0]["slug"] == "abox-core" => "core",
        kind => kind,
    }
}

/** The pill's line while a run is going. A core update and a move say it all in their label. */
fn pill(r: &Value) -> String {
    let (status, kind) = (r["status"].as_str().unwrap_or(""), kind_of(r));
    match kind {
        "core" | "move" => match label(status, kind) {
            "Waiting to start" if kind == "core" => "a.box update: waiting to start".into(),
            "Waiting to start" => "Move onto core: waiting to start".into(),
            l => l.into(),
        },
        _ => format!("{}: {}", label(status, kind), short_title(r["title"].as_str().unwrap_or("store order"))),
    }
}

fn short_title(t: &str) -> String {
    if t.chars().count() <= 32 { t.to_string() } else { format!("{}…", t.chars().take(31).collect::<String>().trim_end()) }
}

fn runner(cmd: &str) -> String {
    let (settings, source) = ST.with(|s| (s.borrow().settings.clone(), s.borrow().source.clone()));
    format!("'{source}/bin/store-checkout' --repo '{source}' --settings-dir '{settings}' {cmd}")
}

/** Each listing of a run as `<store url>/l/<type>/<slug>` (the store opens its detail there). */
fn listing_links(r: &Value) -> Vec<String> {
    if let Some(u) = r["url"].as_str().filter(|u| u.starts_with("http")) {
        return vec![u.to_string()];
    }
    let url = r["storeUrl"].as_str().map(str::to_string).or_else(store_url).unwrap_or_default();
    if url.is_empty() {
        return vec![];
    }
    r["items"].as_array().cloned().unwrap_or_default().iter()
        .filter_map(|i| Some(format!("{}/l/{}/{}", url.trim_end_matches('/'), i["itemType"].as_str()?, i["slug"].as_str()?)))
        .collect()
}

fn store_url() -> Option<String> {
    let settings = ST.with(|s| s.borrow().settings.clone());
    ab::read(&format!("{settings}/store.json")).and_then(|t| ab::serde_json::from_str::<Value>(&t).ok())?["url"].as_str().map(str::to_string)
}

/** The store to connect to when none is connected: settings `store.url`. */
fn default_store() -> Option<String> {
    ab::context()["settings"]["store"]["url"].as_str().filter(|u| !u.is_empty()).map(str::to_string)
}

/** Shown while the order is in your box (`.data.store_orders.undoable`); undo itself refuses one a later order built on. */
fn add_undo_command(short: &str, title: &str, kind: &str) {
    let name = match kind {
        "core" => format!("Undo a.box update ({short})"),
        "move" => "Undo the move onto a.box core".to_string(),
        "update" => format!("Undo store update: {} ({short})", short_title(title)),
        "remove" => format!("Put back in your box: {}", short_title(title)),
        _ => format!("Undo store checkout: {}", short_title(title)),
    };
    ab::command(&name, json!({ "do": "store.undo", "order": short }),
        json!({ "if": format!("(.data.store_orders.undoable // []) | index({}) != null", Value::String(short.into())) }));
}

/** Every order in your box now: each sits on main as its own commit, so any of them can be taken out. */
fn undoable(runs: &[Value]) -> Value {
    Value::Array(runs.iter().filter(|r| r["status"] == "adopted" && r["supersededBy"].is_null()).map(|r| r["short"].clone()).collect())
}

/** Reads every run's status.json and publishes them; says once when a run is adopted, fails, or is undone. */
fn refresh() {
    let dir = ST.with(|s| s.borrow().runs_dir.clone());
    let mut runs: Vec<Value> = ab::fs::list(&dir)
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter(|e| e["dir"].as_bool() == Some(true))
        .filter_map(|e| ab::read(&format!("{}/status.json", e["path"].as_str().unwrap_or(""))))
        .filter_map(|t| ab::serde_json::from_str::<Value>(&t).ok())
        .collect();
    runs.sort_by(|a, b| b["at"].as_str().unwrap_or("").cmp(a["at"].as_str().unwrap_or("")));
    // A publish's install check is its own run; the publish speaks for it (no notes, no pill of its own).
    let (parts, runs): (Vec<Value>, Vec<Value>) = runs.into_iter().partition(|r| r["partOf"].is_string());
    let primed = ST.with(|s| s.borrow().primed);
    for r in &runs {
        let id = r["short"].as_str().unwrap_or("").to_string();
        let status = r["status"].as_str().unwrap_or("").to_string();
        let title = r["title"].as_str().unwrap_or("Store order").to_string();
        let kind = change_of(r).to_string();
        let before = ST.with(|s| s.borrow_mut().seen.insert(id.clone(), status.clone()));
        if before.as_deref() == Some(status.as_str()) {
            continue;
        }
        if status == "adopted" {
            add_undo_command(&id, &title, &kind);
        }
        if !primed || before.as_deref() == Some("removed") {
            continue;
        }
        let message = r["message"].as_str().unwrap_or("");
        let links = listing_links(r);
        let first = links.first().map(|l| format!(" · {l}")).unwrap_or_default();
        let all = if links.is_empty() { String::new() } else { format!("\n{}", links.join("\n")) };
        let unchanged = if message.contains("Nothing in your box changed") { "" } else { " Nothing in your box changed." };
        let note = match (status.as_str(), kind.as_str()) {
            ("adopted", "core") => Some(("a.box is updated".into(),
                format!("{message} To go back, use Undo on the order in the store, or \"Undo a.box update\" in the palette.{all}"))),
            ("adopted", "move") => Some(("Your box is on a.box core".into(),
                format!("{message} To go back, use Undo on the order in the store, or \"Undo the move onto a.box core\" in the palette.{all}"))),
            ("failed", "core") => Some(("a.box wasn't updated".into(), format!("{message}{unchanged}{all}"))),
            ("failed", "move") => Some(("Your box wasn't moved".into(), format!("{message}{unchanged}{all}"))),
            ("undone", "core") => Some(("You have the a.box you had before".into(), format!("{message}{all}"))),
            ("undone", "move") => Some(("Your box is back as it was".into(), format!("{message}{all}"))),
            ("adopted", "update") => Some((format!("{title} is updated"),
                format!("{message} To go back to the version you had, use Undo on the order in the store.{all}"))),
            ("adopted", "remove") => Some((format!("{title} is out of your box"),
                format!("{message} To put it back, use Undo on the order in the store, or \"Put back in your box\" in the palette.{all}"))),
            ("adopted", _) => Some((format!("{title} is in your box"),
                format!("{message} To undo it, use Undo on the order in the store, or \"Undo store checkout\" in the palette.{all}"))),
            ("failed", "update") => Some((format!("Update failed: {title}"), format!("{message}{unchanged}{all}"))),
            ("failed", "remove") => Some((format!("Remove failed: {title}"), format!("{message}{unchanged}{all}"))),
            ("verified", "install_check") => Some((format!("Works on core: {title}"), format!("{message}{all}"))),
            ("failed", "install_check") => Some((format!("Install check failed: {title}"), format!("{message} The listing keeps its last result.{all}"))),
            ("failed", k) if k != "publish" => Some((format!("Checkout failed: {title}"), format!("{message}{unchanged}{all}"))),
            ("undone", _) => Some((format!("Undone: {title}"), format!("{message}{all}"))),
            ("fix_requested", _) => Some((format!("Sent back to fix: {title}"), format!("{message}{all}"))),
            ("published", _) => Some((format!("{title} is in the store"), format!("{message}{all}"))),
            ("ready", "publish") => Some((format!("Confirm {title} in the store"), format!("{message}{all}"))),
            ("failed", "publish") => Some((format!("Publish failed: {title}"), format!("{message}{all}"))),
            _ => None,
        };
        if let Some((head, text)) = note {
            ab::notify(format!("{head}{first}"));
            ab::run(json!({ "do": "inbox.post", "title": head, "text": text, "source": "store", "key": format!("store-{id}") }));
        }
    }
    ST.with(|s| s.borrow_mut().primed = true);
    let active = runs.iter().find(|r| ACTIVE.contains(&r["status"].as_str().unwrap_or(""))).map(|r| {
        let status = r["status"].as_str().unwrap_or("");
        // While a publish checks on core, its tooltip follows the check's own steps.
        let part = parts.iter().find(|p| p["partOf"] == r["short"] && ACTIVE.contains(&p["status"].as_str().unwrap_or("")));
        json!({
            "order": r["order"], "short": r["short"], "status": status,
            "label": pill(r),
            "message": part.map(|p| p["message"].clone()).unwrap_or_else(|| r["message"].clone()),
        })
    });
    let settings = ST.with(|s| s.borrow().settings.clone());
    let connected = ab::fs::exists(&format!("{settings}/store.json"));
    let link = if connected { keep_link(&dir) } else { Value::Null };
    let next = json!({ "runs": runs, "active": active, "booted": true, "undoable": undoable(&runs),
                       "connected": connected, "link": link,
                       "restart_pending": ab::fs::exists(&format!("{dir}/restart-pending.json")) });
    if ab::context()["data"]["store_orders"] != next {
        ab::data("store_orders", next);
    }
    maybe_restart(&dir);
}

fn now() -> f64 {
    ab::context()["now"].as_f64().unwrap_or(0.)
}

fn link_file(dir: &str) -> Value {
    ab::read(&format!("{dir}/link.json")).and_then(|t| ab::serde_json::from_str::<Value>(&t).ok()).unwrap_or(Value::Null)
}

/** The live link while connected: tells the listener a.box is running, starts one when none is alive, and returns
`{state, box, error}` (state: connecting, live, offline, unsupported, revoked) for `.data.store_orders.link`. */
fn keep_link(dir: &str) -> Value {
    let t = now();
    if t - ST.with(|s| s.borrow().keepalive_at) >= 5. {
        ST.with(|s| s.borrow_mut().keepalive_at = t);
        ab::write(&format!("{dir}/link-keepalive"), &format!("{t}"), |_| {});
    }
    let link = link_file(dir);
    let beat = link["beatAt"].as_f64().unwrap_or(0.);
    let alive = t - beat < 30. && link["state"] != "stopped";
    if !alive && t - ST.with(|s| s.borrow().link_started) > 30. {
        ST.with(|s| s.borrow_mut().link_started = t);
        ab::write(&format!("{dir}/link-keepalive"), &format!("{t}"), move |_| {
            let log = format!("{}/link.log", ST.with(|s| s.borrow().runs_dir.clone()));
            ab::shell(&format!("nohup {} >> '{log}' 2>&1 &", runner("listen")), json!({ "timeout": 10 }), |_, err| {
                if let Some(e) = err {
                    ab::log(format!("store_orders: could not start the live link: {e}"));
                }
            });
        });
    }
    let state = if alive { link["state"].as_str().unwrap_or("connecting") } else { "connecting" };
    let was = ST.with(|s| std::mem::replace(&mut s.borrow_mut().link_state, state.to_string()));
    if state == "revoked" && was != "revoked" && !was.is_empty() {
        ab::notify("Disconnected from store: it no longer accepts this box. Connect again from the store.");
    }
    json!({ "state": state, "box": link["box"]["label"], "error": link["lastError"] })
}

/** Whether the live link is up (or the store refused this box): then the 30s poll stays quiet. */
fn link_holds() -> bool {
    let dir = ST.with(|s| s.borrow().runs_dir.clone());
    let link = link_file(&dir);
    now() - link["beatAt"].as_f64().unwrap_or(0.) < 30. && (link["state"] == "live" || link["state"] == "revoked")
}

/** Runs `store-checkout connect ...` and acts on each line it prints ({confirm}, {device}, {connected}, {error}). */
fn connect(args: &str, env: Value, link: Option<String>) {
    let cmd = runner(&format!("connect {args}"));
    let mut env = env;
    if let Some(l) = &link {
        env["ABOX_LINK"] = json!(l);
    }
    ab::spawn(json!(cmd), json!({ "env": env }), move |kind, line| match kind {
        ab::Proc::Stdout => on_connect_line(line.as_str().unwrap_or(""), link.clone()),
        ab::Proc::Stderr => ab::log(format!("store connect: {}", line.as_str().unwrap_or(""))),
        _ => {}
    });
}

fn on_connect_line(line: &str, link: Option<String>) {
    let Ok(v) = ab::serde_json::from_str::<Value>(line.trim()) else { return };
    let s = |x: &Value| x.as_str().unwrap_or("").to_string();
    if let Some(c) = v.get("confirm") {
        let who = if s(&c["email"]).is_empty() { String::new() } else { format!(" as {}", s(&c["email"])) };
        let replacing = c["replacing"].as_str().map(|r| format!(" It replaces this box's connection to {}.", r.split("://").last().unwrap_or(r))).unwrap_or_default();
        ab::run(json!({
            "do": "confirm",
            "title": format!("Connect this box to {} ({}){who}?", s(&c["storeName"]), s(&c["host"])),
            "text": format!("Checkouts you start in that store will install on this Mac on their own.{replacing}"),
            "confirm": "Connect",
            "then": { "do": "store.connect_link", "url": link, "yes": true }
        }));
    } else if let Some(d) = v.get("device") {
        let url = s(&d["verificationUrl"]);
        ab::run(json!({ "do": "open", "url": url }));
        ab::run(json!({
            "do": "confirm",
            "title": DEVICE_TITLE,
            "text": format!("Your code is {}. Press Connect in the store page that just opened; this box connects on its own.", s(&d["userCode"])),
            "confirm": "Open the store again", "cancel": "Close",
            "then": { "do": "open", "url": url }
        }));
    } else if let Some(c) = v.get("connected") {
        if ab::context()["app"]["confirm"]["title"] == DEVICE_TITLE {
            ab::run(json!("confirm.cancel"));
        }
        let who = c["account"]["email"].as_str().filter(|e| !e.is_empty()).map(str::to_string)
            .or_else(|| c["box"]["label"].as_str().map(str::to_string)).unwrap_or_default();
        ab::notify(format!("Connected to {} as {who}", s(&c["storeName"])));
        ab::run(json!({ "do": "ui.hitstop" }));
        ST.with(|s| s.borrow_mut().link_started = 0.);
        refresh();
    } else if let Some(e) = v.get("error") {
        if ab::context()["app"]["confirm"]["title"] == DEVICE_TITLE {
            ab::run(json!("confirm.cancel"));
        }
        ab::notify(s(e));
    }
}

/** An adopted order rebuilt the app: start the new build once you have been away from the window a minute. */
fn maybe_restart(dir: &str) {
    let pending = format!("{dir}/restart-pending.json");
    if !ab::fs::exists(&pending) {
        return;
    }
    let ctx = ab::context();
    let app = &ctx["app"];
    let busy = app["focused"].as_bool() != Some(false)
        || !app["dialog"].is_null() || !app["confirm"].is_null() || !app["dictation"].is_null() || app["dragging"].as_bool() == Some(true);
    let away = ST.with(|s| {
        let mut s = s.borrow_mut();
        s.away_ticks = if busy { 0 } else { s.away_ticks + 1 };
        s.away_ticks
    });
    if away < QUIET_TICKS {
        return;
    }
    let command = ab::read(&pending)
        .and_then(|t| ab::serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["command"].as_str().map(str::to_string))
        .unwrap_or_else(|| "sleep 1; open \"$HOME/Applications/a.box.app\"".into());
    let _ = ab::fs::remove(&pending);
    ab::log("store_orders: restarting on the adopted build");
    let quoted = command.replace('\'', "'\\''");
    ab::shell(&format!("nohup /bin/sh -c '{quoted}' > /dev/null 2>&1 &"), json!({ "timeout": 10 }), |_, _| {
        ab::run(json!("app.quit"));
    });
}

/** Asks the store for work; the runner claims it and starts in the background. */
fn poll() {
    let (settings, polling) = ST.with(|s| (s.borrow().settings.clone(), s.borrow().polling));
    if polling || !ab::fs::exists(&format!("{settings}/store.json")) || link_holds() {
        return;
    }
    ST.with(|s| s.borrow_mut().polling = true);
    ab::shell(&runner("next"), json!({ "timeout": 120 }), |r, err| {
        ST.with(|s| s.borrow_mut().polling = false);
        let out = r["stdout"].as_str().unwrap_or("").trim().to_string();
        if let Some(e) = err {
            ab::log(format!("store_orders: {e}"));
        } else if let Ok(v) = ab::serde_json::from_str::<Value>(&out) {
            if v["started"].is_string() {
                ab::log(format!("store_orders: started {} for {}", v["started"], v["order"]));
                refresh();
            } else if v["reconnect"] == true && !ST.with(|s| std::mem::replace(&mut s.borrow_mut().told_reconnect, true)) {
                ab::notify("Connect this box to the store again so it can keep running checkouts (palette: Connect to store)");
            }
        } else if !out.is_empty() || r["code"].as_i64().unwrap_or(0) != 0 {
            ab::log(format!("store_orders: next said {} {}", out, r["stderr"].as_str().unwrap_or("")));
        }
    });
}

/** Publishes a worktree (the selected one unless given), or what you tried in your settings dir: the runner packages
it, checks it on core and sends the store a draft to confirm. */
fn publish(worktree: Option<String>, settings: bool) {
    let dir = ST.with(|s| s.borrow().runs_dir.clone());
    if settings {
        let cmd = format!("mkdir -p '{dir}' && nohup {} >> '{dir}/publish.log' 2>&1 &", runner("publish --settings"));
        ab::shell(&cmd, json!({ "timeout": 10 }), |_, err| match err {
            Some(e) => ab::notify(format!("Could not start the publish: {e}")),
            None => {
                ab::notify("Publishing your settings changes to the store");
                refresh();
            }
        });
        return;
    }
    let ctx = ab::context();
    let Some(path) = worktree.or_else(|| ctx["selected"]["worktree"]["path"].as_str().map(str::to_string)).filter(|p| !p.is_empty()) else {
        ab::notify("Select the worktree to publish first");
        return;
    };
    if !ab::fs::exists(&path) {
        ab::notify(format!("{path} is not on this Mac; publish from the box that has it"));
        return;
    }
    let quoted = path.replace('\'', "'\\''");
    let cmd = format!("mkdir -p '{dir}' && nohup {} >> '{dir}/publish.log' 2>&1 &", runner(&format!("publish --worktree '{quoted}'")));
    let name = path.rsplit('/').next().unwrap_or("worktree").to_string();
    ab::shell(&cmd, json!({ "timeout": 10 }), move |_, err| match err {
        Some(e) => ab::notify(format!("Could not start the publish: {e}")),
        None => {
            ab::notify(format!("Publishing {name} to the store"));
            refresh();
        }
    });
}

fn init() {
    ab::on("start", |_, _| {
        let home = env("HOME");
        let settings = Some(env("AGENT_BOX_SETTINGS_DIR")).filter(|s| !s.is_empty()).unwrap_or(format!("{home}/.agent-box/state/settings"));
        let source = Some(env("AGENT_BOX_SOURCE")).filter(|s| !s.is_empty()).unwrap_or(format!("{home}/dev/agent-box"));
        let parent = settings.trim_end_matches('/').rsplit_once('/').map(|(p, _)| p.to_string()).unwrap_or_default();
        let runs_dir = format!("{parent}/store-checkouts");
        // A fresh app process (not a script reload) already runs the newest build.
        if ab::context()["data"]["store_orders"]["booted"].as_bool() != Some(true) {
            let _ = ab::fs::remove(&format!("{runs_dir}/restart-pending.json"));
        }
        ST.with(|s| {
            let mut s = s.borrow_mut();
            s.runs_dir = runs_dir;
            s.source = source;
            s.settings = settings;
        });
        ab::patch(json!([{
            "insert": {
                "id": "store-orders-pill", "type": "Pill",
                "if": ".data.store_orders.active != null",
                "props": { "text": "{{ .data.store_orders.active.label }}", "icon": "download",
                           "tooltip": "{{ .data.store_orders.active.message }}" }
            },
            "after": "status-pill"
        }]));
        // Palette entries are settings overlay, which a script can only add once it has started.
        ab::command("Connect to store", json!({ "do": "store.connect" }), json!({}));
        ab::command("Disconnect from store", json!({
            "do": "confirm", "title": "Disconnect this box from the store?",
            "text": "New checkouts stop arriving here. Anything already in your box stays, with its Undo.",
            "confirm": "Disconnect", "then": { "do": "store.disconnect" }
        }), json!({ "if": ".data.store_orders.connected == true" }));
        let connected = json!({ "if": ".data.store_orders.connected == true" });
        ab::command("Publish this to the store", json!({ "do": "store.publish" }), connected.clone());
        ab::command("Publish my settings changes to the store", json!({ "do": "store.publish", "settings": true }), connected);
        refresh();
        poll();
        ab::every(5_000, refresh);
        ab::every(30_000, poll);
        // A claim or a status change shows at once, not at the next refresh.
        let dir = ST.with(|s| s.borrow().runs_dir.clone());
        let _ = ab::fs::mkdir(&dir);
        ab::fs::watch(&dir, |paths| {
            let hit = paths.as_array().is_some_and(|p| p.iter().any(|p| {
                let p = p.as_str().unwrap_or("");
                p.ends_with("/status.json") || p.ends_with("/link.json")
            }));
            if hit {
                refresh();
            }
        });
    });
    ab::on("url", |p, _| {
        if p["host"] == "store" && p["path"].as_str().unwrap_or("").trim_end_matches('/') == "/connect" {
            connect("", json!({}), p["url"].as_str().map(str::to_string));
        }
    });
    ab::action("store.connect_link", |a, _| {
        let Some(url) = a["url"].as_str().map(str::to_string) else { return };
        connect(if a["yes"] == true { "--yes" } else { "" }, json!({}), Some(url));
    });
    ab::action("store.connect", |_, _| {
        let store = store_url().or_else(default_store).unwrap_or_default();
        ab::run(json!({
            "do": "form", "title": "Connect to store", "button": "Connect",
            "fields": [{ "label": "Code from the store page (empty: get a code here)" }, { "label": "Store", "value": store }],
            "then": { "do": "store.connect_code", "code": "{{ .inputs[0] }}", "store": "{{ .inputs[1] }}" }
        }));
    });
    // The store's page; before this box is connected, connecting is the way in.
    ab::action("store.browse", |_, _| match store_url() {
        Some(url) => ab::run(json!({ "do": "open", "url": url })),
        None => ab::run(json!({ "do": "store.connect" })),
    });
    ab::action("store.connect_code", |a, _| {
        let code = a["code"].as_str().unwrap_or("").trim().to_string();
        let store = a["store"].as_str().unwrap_or("").trim().to_string();
        let Some(store) = Some(store).filter(|s| !s.is_empty()).or_else(default_store) else {
            ab::run(json!({ "do": "notify", "text": "Which store? Type its address, or set store.url in settings." }));
            return;
        };
        let mut env = json!({ "ABOX_STORE": store });
        if !code.is_empty() {
            env["ABOX_CODE"] = json!(code); // else the box shows a code to confirm in the store
        }
        connect("", env, None);
    });
    ab::action("store.disconnect", |_, _| {
        ab::shell(&runner("disconnect"), json!({ "timeout": 20 }), |_, err| {
            ab::notify(err.map(|e| format!("Could not disconnect: {e}")).unwrap_or_else(|| "Disconnected from the store".into()));
            refresh();
        });
    });
    ab::action("store.poll", |_, _| poll());
    ab::action("store.publish", |args, _| publish(args["worktree"].as_str().map(str::to_string), args["settings"].as_bool() == Some(true)));
    ab::action("store.undo", |args, _| {
        let Some(order) = args["order"].as_str().map(str::to_string) else { return };
        let log = format!("{}/{order}/runner.log", ST.with(|s| s.borrow().runs_dir.clone()));
        ab::shell(&format!("nohup {} >> '{log}' 2>&1 &", runner(&format!("undo '{order}'"))), json!({ "timeout": 10 }), move |_, err| {
            if let Some(e) = err {
                ab::notify(format!("Could not start the undo: {e}"));
            } else {
                ab::notify(format!("Undoing the store checkout {order}"));
            }
        });
    });
}
