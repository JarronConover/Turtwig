// Feedback after answering a question card: the built-in card gives none until the agent moves on, so
// this watches activity.log for `chat.answer` and publishes `.data.answering`:
//   { <chat id>: { at, question } }
// cleared once the chat stops waiting (or after 45 s). Tiles show "Sending your answer…" meanwhile.

use std::cell::RefCell;

thread_local! {
    static SEEN: RefCell<usize> = RefCell::new(0);
    // A scan is already scheduled: the log changes on every action, so scans are batched.
    static PENDING: RefCell<bool> = RefCell::new(false);
}

fn schedule_scan() {
    if PENDING.with(|p| std::mem::replace(&mut *p.borrow_mut(), true)) {
        return;
    }
    ab::after(400, || {
        PENDING.with(|p| *p.borrow_mut() = false);
        scan();
    });
}

const LOG: &str = "/Users/jarron.conover/.agent-box/state/settings/activity.log";

fn scan() {
    let Some(text) = ab::read(LOG) else { return };
    let lines: Vec<&str> = text.lines().collect();
    let start = SEEN.with(|s| {
        let prev = *s.borrow();
        // The log is trimmed to its last lines; if it shrank, look at the tail only.
        if prev > lines.len() { lines.len().saturating_sub(5) } else { prev }
    });
    SEEN.with(|s| *s.borrow_mut() = lines.len());
    let now = ab::context()["now"].as_f64().unwrap_or(0.0);
    let mut d = ab::context()["data"]["answering"].clone();
    if !d.is_object() {
        d = json!({});
    }
    let mut changed = false;
    for line in &lines[start..] {
        if !line.contains("\"chat.answer\"") {
            continue;
        }
        let Some(json_start) = line.find('{') else { continue };
        let Ok(v) = line[json_start..].parse::<Value>() else { continue };
        if v["do"].as_str() != Some("chat.answer") || v["option"].as_str() == Some("cancel") {
            continue;
        }
        if let Some(chat) = v["chat"].as_str() {
            d[chat] = json!({ "at": now, "question": v["question"].as_i64().unwrap_or(0) });
            changed = true;
        }
    }
    if changed {
        ab::data("answering", d);
    }
}

fn prune() {
    let ctx = ab::context();
    let d = ctx["data"]["answering"].clone();
    let Some(obj) = d.as_object() else { return };
    if obj.is_empty() {
        return;
    }
    let now = ctx["now"].as_f64().unwrap_or(0.0);
    let chats = ctx["chats"].as_array().cloned().unwrap_or_default();
    let mut kept = json!({});
    for (id, v) in obj {
        let waiting = chats.iter().any(|c| c["id"].as_str() == Some(id.as_str()) && c["state"].as_str() == Some("waiting"));
        if waiting && now - v["at"].as_f64().unwrap_or(0.0) < 45.0 {
            kept[id.as_str()] = v.clone();
        }
    }
    if kept != d {
        ab::data("answering", kept);
    }
}

fn init() {
    ab::on("start", |_, _| {
        // Start from the current end of the log: only answers given from now on count.
        if let Some(text) = ab::read(LOG) {
            SEEN.with(|s| *s.borrow_mut() = text.lines().count());
        }
        ab::fs::watch(LOG, |_| schedule_scan());
        // Only matters while a "Sending your answer…" is showing.
        ab::every(2000, || {
            if ab::context()["data"]["answering"].as_object().map(|o| !o.is_empty()).unwrap_or(false) {
                prune();
            }
        });
    });
    ab::on("chat.state", |_, _| prune());
}
