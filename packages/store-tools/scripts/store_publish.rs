/* Publishing to the store, from the app (the layer store-tools).
Palette "Publish this to the store" (the selected worktree) and "Publish my settings changes to the store" run
`bin/store-checkout publish`: it packages the change, checks it on core and sends the store a draft; the pill shows its
progress and the inbox note links the draft to confirm. A check of a listing from the store's queue shows here too.
The runs come from core's store_orders script (`.data.store_orders.others`).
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
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
}

fn env(name: &str) -> String {
    ab::call_sync("env", json!({ "name": name })).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
}

/** What the pill says while a run goes on; None once it is over. */
fn label(status: &str, kind: &str) -> Option<&'static str> {
    Some(match (status, kind) {
        ("queued", "publish") => "Waiting to publish",
        ("drafting", "publish") => "Writing the listing",
        ("publishing", "publish") => "Publishing",
        ("claimed" | "planning" | "plan_ready" | "applying" | "adapting" | "verifying", _) => "Checking on core",
        _ => return None,
    })
}

fn short_title(t: &str) -> String {
    if t.chars().count() <= 32 { t.to_string() } else { format!("{}…", t.chars().take(31).collect::<String>().trim_end()) }
}

fn runner(cmd: &str) -> String {
    let (settings, source) = ST.with(|s| (s.borrow().settings.clone(), s.borrow().source.clone()));
    format!("'{source}/bin/store-checkout' --repo '{source}' --settings-dir '{settings}' {cmd}")
}

/** Where a run's listing or draft is on the store. */
fn link(r: &Value) -> Option<String> {
    if let Some(u) = r["url"].as_str().filter(|u| u.starts_with("http")) {
        return Some(u.to_string());
    }
    let item = &r["items"][0];
    Some(format!("{}/l/{}/{}", r["storeUrl"].as_str()?.trim_end_matches('/'), item["itemType"].as_str()?, item["slug"].as_str()?))
}

/** The pill, and a note once when a run ends. */
fn refresh() {
    let others = ab::context()["data"]["store_orders"]["others"].clone();
    let Some(all) = others.as_array() else { return };
    // A publish's install check is its own run; the publish speaks for it (no notes, no pill of its own).
    let (parts, runs): (Vec<&Value>, Vec<&Value>) = all.iter().partition(|r| r["partOf"].is_string());
    let primed = ST.with(|s| std::mem::replace(&mut s.borrow_mut().primed, true));
    for r in &runs {
        let id = r["short"].as_str().unwrap_or("").to_string();
        let status = r["status"].as_str().unwrap_or("").to_string();
        let before = ST.with(|s| s.borrow_mut().seen.insert(id.clone(), status.clone()));
        if !primed || before.as_deref() == Some(status.as_str()) {
            continue;
        }
        let (title, message, at) = (r["title"].as_str().unwrap_or("A listing"), r["message"].as_str().unwrap_or(""), link(r));
        let all = at.as_ref().map(|l| format!("\n{l}")).unwrap_or_default();
        let (head, text) = match (status.as_str(), r["kind"].as_str().unwrap_or("")) {
            ("verified", "install_check") => (format!("Works on core: {title}"), format!("{message}{all}")),
            ("failed", "install_check") => (format!("Install check failed: {title}"), format!("{message} The listing keeps its last result.{all}")),
            ("ready", "publish") => (format!("Confirm {title} in the store"), format!("{message}{all}")),
            ("failed", "publish") => (format!("Publish failed: {title}"), format!("{message}{all}")),
            _ => continue,
        };
        ab::notify(format!("{head}{}", at.map(|l| format!(" · {l}")).unwrap_or_default()));
        ab::run(json!({ "do": "inbox.post", "title": head, "text": text, "source": "store", "key": format!("store-{id}") }));
    }
    let active = runs.iter().find_map(|r| {
        let going = label(r["status"].as_str()?, r["kind"].as_str().unwrap_or(""))?;
        // While a publish checks on core, its tooltip follows the check's own steps.
        let part = parts.iter().find(|p| p["partOf"] == r["short"] && label(p["status"].as_str().unwrap_or(""), "").is_some());
        Some(json!({ "label": format!("{going}: {}", short_title(r["title"].as_str().unwrap_or("a listing"))),
                     "message": part.map(|p| p["message"].clone()).unwrap_or_else(|| r["message"].clone()) }))
    });
    let next = json!({ "active": active });
    if ab::context()["data"]["store_publish"] != next {
        ab::data("store_publish", next);
    }
}

/** Publishes a worktree (the selected one unless given), or what you tried in your settings dir: the runner packages
it, checks it on core and sends the store a draft to confirm. */
fn publish(worktree: Option<String>, settings: bool) {
    let dir = ST.with(|s| s.borrow().runs_dir.clone());
    if settings {
        let cmd = format!("mkdir -p '{dir}' && nohup {} >> '{dir}/publish.log' 2>&1 &", runner("publish --settings"));
        ab::shell(&cmd, json!({ "timeout": 10 }), |_, err| match err {
            Some(e) => ab::notify(format!("Could not start the publish: {e}")),
            None => ab::notify("Publishing your settings changes to the store"),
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
        None => ab::notify(format!("Publishing {name} to the store")),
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
                "id": "store-publish-pill", "type": "Pill",
                "if": ".data.store_publish.active != null",
                "props": { "text": "{{ .data.store_publish.active.label }}", "icon": "download",
                           "tooltip": "{{ .data.store_publish.active.message }}" }
            },
            "after": "status-pill"
        }]));
        let connected = json!({ "if": ".data.store_orders.connected == true" });
        ab::command("Publish this to the store", json!({ "do": "store.publish" }), connected.clone());
        ab::command("Publish my settings changes to the store", json!({ "do": "store.publish", "settings": true }), connected);
        refresh();
        ab::every(2_000, refresh);
    });
    ab::action("store.publish", |args, _| publish(args["worktree"].as_str().map(str::to_string), args["settings"].as_bool() == Some(true)));
}
