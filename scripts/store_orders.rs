/* Store orders for a.box (built in; settings `store.orders: false` turns it off).
When `<settings dir>/store.json` exists, asks the store every 30s for an order or adopt this box should run
(`bin/store-checkout next`, which claims it and starts the runner in the background, so a script reload
never stops a run). Publishes every run's progress as `.data.store_orders` and says when one is ready.
*/

use std::cell::RefCell;
use std::collections::HashMap;

#[derive(Default)]
struct St {
    settings: String,
    runs_dir: String,
    source: String, // the box's agent-box checkout
    seen: HashMap<String, String>, // run -> last status seen
    primed: bool,
    polling: bool,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
}

const ACTIVE: [&str; 7] = ["claimed", "planning", "plan_ready", "applying", "adapting", "verifying", "queued"];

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
        "ready_to_adopt" => "Ready to adopt",
        "adopted" => "Adopted",
        "failed" => "Failed",
        "cancelled" => "Cancelled",
        _ => "Queued",
    }
}

fn short_title(t: &str) -> String {
    if t.chars().count() <= 32 { t.to_string() } else { format!("{}…", t.chars().take(31).collect::<String>().trim_end()) }
}

/** Reads every run's status.json and publishes them; says once when a run becomes ready or fails. */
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
        let before = ST.with(|s| s.borrow_mut().seen.insert(id.clone(), status.clone()));
        if !primed || before.as_deref() == Some(status.as_str()) {
            continue;
        }
        let title = r["title"].as_str().unwrap_or("Store order");
        let message = r["message"].as_str().unwrap_or("");
        if status == "ready_to_adopt" || status == "failed" {
            let head = if status == "failed" { format!("Checkout failed: {title}") } else { format!("Ready to adopt: {title}") };
            ab::notify(&head);
            ab::run(json!({ "do": "inbox.post", "title": head, "text": message, "source": "store", "key": format!("store-{id}") }));
        }
    }
    ST.with(|s| s.borrow_mut().primed = true);
    let active = runs.iter().find(|r| ACTIVE.contains(&r["status"].as_str().unwrap_or(""))).cloned();
    let active = active.map(|r| {
        let status = r["status"].as_str().unwrap_or("");
        json!({
            "order": r["order"], "short": r["short"], "status": status,
            "label": format!("{}: {}", label(status), short_title(r["title"].as_str().unwrap_or("store order"))),
            "message": r["message"],
        })
    });
    let next = json!({ "runs": runs, "active": active, "connected": ab::fs::exists(&format!("{}/store.json", ST.with(|s| s.borrow().settings.clone()))) });
    if ab::context()["data"]["store_orders"] != next {
        ab::data("store_orders", next);
    }
}

/** Asks the store for work; the runner claims it and starts in the background. */
fn poll() {
    let (settings, source, polling) = ST.with(|s| {
        let s = s.borrow();
        (s.settings.clone(), s.source.clone(), s.polling)
    });
    if polling || !ab::fs::exists(&format!("{settings}/store.json")) {
        return;
    }
    ST.with(|s| s.borrow_mut().polling = true);
    let cmd = format!("'{source}/bin/store-checkout' --repo '{source}' --settings-dir '{settings}' next");
    ab::shell(&cmd, json!({ "timeout": 60 }), |r, err| {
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
        ST.with(|s| {
            let mut s = s.borrow_mut();
            s.runs_dir = format!("{parent}/store-checkouts");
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
}
