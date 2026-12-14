/* Store orders for a.box (built in; settings `store.orders: false` turns it off).
When `<settings dir>/store.json` exists, asks the store every 30s for work (`bin/store-checkout next`: an undo the
store asked for, else the next order, started in the background so a script reload never stops it). Publishes
every run's progress as `.data.store_orders`, posts an inbox note when an order is in your box or failed, offers
Undo in the palette, and restarts the app on an adopted build once you have been away from the window a minute.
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
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
}

const ACTIVE: [&str; 8] = ["queued", "claimed", "planning", "plan_ready", "applying", "adapting", "verifying", "adopting"];
const QUIET_TICKS: u32 = 12; // a minute of refreshes

fn env(name: &str) -> String {
    ab::call_sync("env", json!({ "name": name })).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
}

fn label(status: &str) -> &'static str {
    match status {
        "claimed" => "Picked up",
        "planning" => "Planning",
        "plan_ready" => "Plan ready",
        "applying" => "Applying",
        "adapting" => "Adapting",
        "verifying" => "Checking",
        "adopting" => "Adding to your box",
        "adopted" => "In your box",
        "undone" => "Undone",
        "failed" => "Failed",
        "cancelled" => "Cancelled",
        "skipped" => "Left for another box",
        _ => "Queued",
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

/** Shown only while this order's build is the live one (`.data.store_orders.undoable`, the latest adopted order). */
fn add_undo_command(short: &str, title: &str) {
    ab::command(&format!("Undo store checkout: {}", short_title(title)), json!({ "do": "store.undo", "order": short }),
        json!({ "if": format!(".data.store_orders.undoable == {}", Value::String(short.into())) }));
}

/** The adopted order whose build is live: the one adopted last. */
fn undoable(runs: &[Value]) -> Value {
    runs.iter()
        .filter(|r| r["status"] == "adopted")
        .max_by(|a, b| a["adoptedAt"].as_str().unwrap_or("").cmp(b["adoptedAt"].as_str().unwrap_or("")))
        .map(|r| r["short"].clone())
        .unwrap_or(Value::Null)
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
    let primed = ST.with(|s| s.borrow().primed);
    for r in &runs {
        let id = r["short"].as_str().unwrap_or("").to_string();
        let status = r["status"].as_str().unwrap_or("").to_string();
        let title = r["title"].as_str().unwrap_or("Store order").to_string();
        let before = ST.with(|s| s.borrow_mut().seen.insert(id.clone(), status.clone()));
        if before.as_deref() == Some(status.as_str()) {
            continue;
        }
        if status == "adopted" {
            add_undo_command(&id, &title);
        }
        if !primed {
            continue;
        }
        let message = r["message"].as_str().unwrap_or("");
        let links = listing_links(r);
        let first = links.first().map(|l| format!(" · {l}")).unwrap_or_default();
        let all = if links.is_empty() { String::new() } else { format!("\n{}", links.join("\n")) };
        let note = match status.as_str() {
            "adopted" => Some((format!("{title} is in your box"),
                format!("{message} To undo it, use Undo on the order in the store, or \"Undo store checkout\" in the palette.{all}"))),
            "failed" => Some((format!("Checkout failed: {title}"), format!("{message} Nothing in your box changed.{all}"))),
            "undone" => Some((format!("Undone: {title}"), format!("{message}{all}"))),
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
        json!({
            "order": r["order"], "short": r["short"], "status": status,
            "label": format!("{}: {}", label(status), short_title(r["title"].as_str().unwrap_or("store order"))),
            "message": r["message"],
        })
    });
    let settings = ST.with(|s| s.borrow().settings.clone());
    let next = json!({ "runs": runs, "active": active, "booted": true, "undoable": undoable(&runs),
                       "connected": ab::fs::exists(&format!("{settings}/store.json")),
                       "restart_pending": ab::fs::exists(&format!("{dir}/restart-pending.json")) });
    if ab::context()["data"]["store_orders"] != next {
        ab::data("store_orders", next);
    }
    maybe_restart(&dir);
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
    if polling || !ab::fs::exists(&format!("{settings}/store.json")) {
        return;
    }
    ST.with(|s| s.borrow_mut().polling = true);
    ab::shell(&runner("next"), json!({ "timeout": 60 }), |r, err| {
        ST.with(|s| s.borrow_mut().polling = false);
        let out = r["stdout"].as_str().unwrap_or("").trim().to_string();
        if let Some(e) = err {
            ab::log(format!("store_orders: {e}"));
        } else if let Ok(v) = ab::serde_json::from_str::<Value>(&out) {
            if v["started"].is_string() {
                ab::log(format!("store_orders: started {} for {}", v["started"], v["order"]));
                refresh();
            }
        } else if !out.is_empty() || r["code"].as_i64().unwrap_or(0) != 0 {
            ab::log(format!("store_orders: next said {} {}", out, r["stderr"].as_str().unwrap_or("")));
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
        refresh();
        poll();
        ab::every(5_000, refresh);
        ab::every(30_000, poll);
    });
    ab::action("store.poll", |_, _| poll());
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
