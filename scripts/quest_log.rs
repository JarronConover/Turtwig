/* The quest journal: all in-progress work as quests, published as `.data.questlog` for the Journal*
components. Features, sections, loose worktrees and loose chats, from durable state with no model calls.
Loaded only while `quest_journal.enabled` is on. */

const SHIPPED: [&str; 2] = ["done", "deployed"];
const YOURS: [&str; 3] = ["needs_you", "for_your_review", "ready_to_merge"];

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

fn cap(t: &str) -> String {
    let mut c = t.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

fn ids(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

/** What holds a built sub-quest's merge request back, if anything: its tests, or that it's still a draft. */
fn held(l: &Value) -> Option<&'static str> {
    if !matches!(s(l, "phase"), "ci" | "for_your_review" | "ready_to_merge") {
        return None;
    }
    match s(l, "ci").to_lowercase().as_str() {
        "failed" => Some("failed"),
        "success" | "passed" => l["mr_draft"].as_bool().filter(|d| *d).map(|_| "draft"),
        "" if l["mr_number"].is_null() => None,
        _ => Some("tests"),
    }
}

/** A sub-quest's phase. One that's held can't be reviewed or shipped yet, so it counts as still in its checks. */
fn phase_of(l: &Value) -> &str {
    if held(l).is_some() { "ci" } else { s(l, "phase") }
}

/** Filed as ready for a person, but held: nobody can act on it now. */
fn not_yet(l: &Value) -> bool {
    YOURS.contains(&s(l, "phase")) && held(l).is_some()
}

fn objective(l: &Value, has_need: bool) -> Value {
    let phase = phase_of(l);
    let state = if SHIPPED.contains(&phase) {
        "done"
    } else if has_need || YOURS.contains(&phase) {
        "yours"
    } else if phase == "queued" {
        "todo"
    } else {
        "active"
    };
    let line = if has_need && not_yet(l) { "It has a question for you.".to_string() } else { sub_line(l) };
    json!({ "id": s(l, "id"), "title": cap(s(l, "title")), "state": state, "line": line,
            "path": s(l, "worktree_path"), "repo": s(l, "repo"), "sub": "leg" })
}

/** Days since 1970 as (year, month, day), and back. */
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + (m <= 2) as i64, m, doy - (153 * mp + 2) / 5 + 1)
}

fn days_of(y: i64, m: i64, d: i64) -> i64 {
    let y = y - (m <= 2) as i64;
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468
}

/** Seconds since 1970 on a Mountain time clock: daylight time from March's second Sunday to November's first. */
fn mountain(ts: f64) -> f64 {
    let (y, _, _) = civil(((ts - 7.0 * 3600.0) / 86400.0).floor() as i64);
    let sunday = |m: i64, nth: i64| {
        let first = days_of(y, m, 1);
        first + (7 - (first + 4).rem_euclid(7)) % 7 + 7 * (nth - 1)
    };
    let start = (sunday(3, 2) * 86400 + 9 * 3600) as f64;
    let end = (sunday(11, 1) * 86400 + 8 * 3600) as f64;
    ts - if ts >= start && ts < end { 6.0 } else { 7.0 } * 3600.0
}

/** "Dec 14" in Mountain time, from epoch seconds. */
fn short_date(ts: f64) -> String {
    if ts <= 0.0 {
        return String::new();
    }
    let (_, m, d) = civil((mountain(ts) / 86400.0).floor() as i64);
    let names = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    format!("{} {d}", names[(m - 1) as usize])
}

fn rank(o: &Value) -> u8 {
    match s(o, "state") {
        "yours" => 0,
        "broken" => 1,
        "active" => 2,
        "todo" => 3,
        _ => 4,
    }
}


/** A name a person would say: no ticket ids, "r2:"-style prefixes, hyphens or underscores; first letter capitalized. */
fn humanize(t: &str) -> String {
    let mut t = t.trim().to_string();
    if let Some((head, rest)) = t.split_once(':') {
        let h = head.trim();
        if !rest.trim().is_empty() && h.len() <= 12 && !h.contains(' ') && h.chars().any(|c| c.is_ascii_digit()) {
            t = rest.trim().to_string();
        }
    }
    let words: Vec<String> = t
        .replace(['_', '/'], " ")
        .split_whitespace()
        .filter(|w| {
            let b = w.trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
            !b.split_once('-').is_some_and(|(a, n)| a.len() >= 2 && a.chars().all(|c| c.is_ascii_uppercase()) && !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        })
        .map(|w| if w.chars().any(|c| c.is_lowercase()) && !w.chars().skip(1).any(|c| c.is_uppercase()) { w.replace('-', " ") } else { w.to_string() })
        .collect();
    cap(words.join(" ").trim())
}

/** Mountain time pieces for epoch seconds: (day number, "4:49 PM"). */
fn local_time(ts: f64) -> (i64, String) {
    let local = mountain(ts);
    let day = (local / 86400.0).floor() as i64;
    let secs = (local - day as f64 * 86400.0) as i64;
    let (h, m) = (secs / 3600, (secs % 3600) / 60);
    let h12 = if h % 12 == 0 { 12 } else { h % 12 };
    (day, format!("{h12}:{m:02} {}", if h < 12 { "AM" } else { "PM" }))
}

fn day_label(ts: f64, now: f64) -> String {
    let (d, _) = local_time(ts);
    let (today, _) = local_time(now);
    match today - d {
        0 => "Today".to_string(),
        1 => "Yesterday".to_string(),
        _ => short_date(ts),
    }
}

/** What a sub-quest is doing, from its phase alone (the factory's detail text is for agents). */
fn sub_line(l: &Value) -> String {
    let d = s(l, "detail").to_lowercase();
    match phase_of(l) {
        "queued" if d.contains("cancel") => "Canceled.",
        "queued" => "Not started yet.",
        "building" => "Being built.",
        "fixing" => "Being fixed.",
        "verifying" => "Being tested.",
        "in_review" => "Being reviewed.",
        "ci" => match held(l) {
            Some("failed") => "Waiting on tests. Some are failing.",
            Some("tests") => "Waiting on tests.",
            Some(_) => "Tests pass. Its code is still a draft.",
            None => "One last check before it ships.",
        },
        "for_your_review" => "Ready for you to review.",
        "awaiting_approval" => "Built and tested. Waiting for a reviewer to approve it.",
        "needs_you" => "Waiting for you to decide something.",
        "ready_to_merge" => "Ready to ship.",
        "deploying" => "Done. Going live soon.",
        "deployed" => "Live.",
        "done" => "Finished.",
        "drift" => "Something broke. We're looking into it.",
        _ => "Being built.",
    }
    .to_string()
}

/** The same, as a sentence that names the sub-quest. */
fn named_line(l: &Value, n: &str) -> String {
    let p = format!("The “{n}” part");
    match phase_of(l) {
        "queued" => format!("{p} hasn't started yet."),
        "fixing" => format!("{p} is being fixed."),
        "verifying" => format!("{p} is being tested."),
        "in_review" => format!("{p} is being reviewed."),
        "ci" => match held(l) {
            Some("failed") => format!("{p} is waiting on tests. Some are failing."),
            Some("tests") => format!("{p} is waiting on tests."),
            Some(_) => format!("{p} passed its tests, but its code is still a draft."),
            None => format!("{p} is getting one last check."),
        },
        "for_your_review" => format!("{p} is ready for you to review."),
        "awaiting_approval" => format!("{p} is built and tested. It needs a reviewer to approve it."),
        "needs_you" => format!("{p} needs a decision from you."),
        "ready_to_merge" => format!("{p} is ready for you to ship."),
        "deploying" => format!("{p} is done and going live soon."),
        "deployed" => format!("{p} is live."),
        "done" => format!("{p} is finished."),
        "drift" => format!("{p} hit a problem. We're looking into it."),
        _ => format!("{p} is being built."),
    }
}

fn canceled(l: &Value) -> bool {
    s(l, "phase") == "queued" && s(l, "detail").to_lowercase().contains("cancel")
}

/** How long something may be broken before it counts as nobody's: retries usually start well within it. */
const BROKEN_AFTER_SECS: f64 = 1800.0;

/** A sub-quest that broke and that nobody picked up. */
fn abandoned(l: &Value, now: f64) -> bool {
    s(l, "phase") == "drift" && s(l, "claim_owner").is_empty() && now - l["phase_since"].as_f64().unwrap_or(now) > BROKEN_AFTER_SECS
}

/** Whether the quest went on after this part broke: its orchestrator wrote its status, or another part moved. Then
the part is one that was left behind, not a quest that's broken. */
fn went_on(l: &Value, legs: &[&Value], written_at: Option<f64>) -> bool {
    let broke = l["phase_since"].as_f64().unwrap_or(f64::MAX);
    written_at.is_some_and(|a| a > broke) || legs.iter().any(|o| s(o, "phase") != "drift" && o["phase_since"].as_f64().is_some_and(|a| a > broke))
}

/** A quest's progress bar: how full, one state that sets its color, and the words beside it. The fill comes
from bin/quest-brief, which keeps it from slipping back; a quest split off another averages its own parts. */
fn bar(card: &Value, legs: &[&Value], objs: &[Value], paused: bool, completed: bool, yours: bool, broken: bool) -> Value {
    let parts: Vec<&&Value> = legs.iter().filter(|l| !canceled(l)).collect();
    let total = parts.len();
    let done = parts.iter().filter(|l| SHIPPED.contains(&s(l, "phase"))).count();
    let p = &card["progress"];
    let own: Vec<f64> = parts.iter().filter_map(|l| p["parts"][s(l, "id")].as_f64()).collect();
    let whole = p["parts"].as_object().is_some_and(|m| m.len() == total);
    let fill = match p["value"].as_f64() {
        _ if completed => 1.0,
        Some(v) if whole => v.min(0.97),
        _ if total > 0 && own.len() == total => (own.iter().sum::<f64>() / total as f64).min(0.97),
        _ => (done as f64 / total.max(1) as f64).min(0.97),
    };
    let has = |state: &str| objs.iter().any(|o| s(o, "state") == state);
    let (state, label) = if paused {
        ("paused", "Paused")
    } else if completed {
        ("done", "Done and live")
    } else if yours || has("yours") {
        ("yours", "Needs you")
    } else if broken {
        ("broken", "Broken")
    } else if has("active") {
        ("active", "Being worked on")
    } else if done > 0 || (total == 0 && !objs.is_empty()) {
        ("todo", "Nothing running")
    } else {
        ("todo", "Not started")
    };
    let mut count = if total > 1 { format!("{done} of {total} done") } else { String::new() };
    let added = p["added"].as_u64().unwrap_or(0);
    if added > 0 && whole && !count.is_empty() && !completed {
        count.push_str(&format!(", {added} just added"));
    }
    json!({ "state": state, "label": label, "count": count, "width": format!("{}%", (fill * 100.0).round()) })
}

/** A done or next item as its title and description. Older journals hold plain sentences, which get no title. */
fn item(v: &Value) -> Option<Value> {
    let (title, text) = match v {
        Value::String(one) => ("", one.trim()),
        v => (s(v, "title").trim(), s(v, "text").trim()),
    };
    match (title, text) {
        ("", "") => None,
        (only, "") => Some(json!({ "title": "", "text": only })),
        _ => Some(json!({ "title": title, "text": text })),
    }
}

fn untitled(text: String) -> Value {
    json!({ "title": "", "text": text })
}

/** A sentence built here about one part, as its name over the rest: "The “X” part is live." is X, "Live." */
fn titled(line: String) -> Value {
    let named = line.split_once('“').and_then(|(before, rest)| rest.split_once('”').map(|(name, after)| (before.trim(), name, after.trim())));
    let text = match named {
        Some(("The", _, after)) => {
            let after = after.strip_prefix("part ").unwrap_or(after);
            let after = ["is ", "was "].iter().find_map(|w| after.strip_prefix(w)).unwrap_or(after);
            let mut c = after.chars();
            c.next().map(|first| first.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        }
        Some((before, _, after)) => format!("{}{after}", before.trim_end_matches(" about")),
        None => return untitled(line),
    };
    json!({ "title": named.map(|n| n.1).unwrap_or(""), "text": text })
}

/** A sub-quest of a quest you paused: nothing moves, so only what waits for you still stands out. */
fn pause(o: &mut Value, l: &Value, has_need: bool) {
    let phase = phase_of(l);
    let line = match phase {
        _ if SHIPPED.contains(&phase) => return,
        _ if has_need => "Paused. It has a question for you.",
        "queued" => return,
        _ if YOURS.contains(&phase) => return,
        "drift" => "Something broke. Paused for now.",
        _ => "Paused for now.",
    };
    o["line"] = json!(line);
    if !has_need {
        o["state"] = json!("todo");
    }
}

/** What still waits for you on a paused quest, a line per sub-quest. */
fn paused_asks(legs: &[&Value], need_legs: &[String], names: &dyn Fn(&Value) -> String) -> Vec<String> {
    legs.iter()
        .filter(|l| !SHIPPED.contains(&s(l, "phase")))
        .filter_map(|l| match need_legs.iter().filter(|n| *n == s(l, "id")).count() {
            0 => YOURS.contains(&phase_of(l)).then(|| named_line(l, &names(l))),
            1 => Some(format!("You have a question to answer about “{}”.", names(l))),
            n => Some(format!("You have {n} questions to answer about “{}”.", names(l))),
        })
        .collect()
}

/** A feature's journal: the orchestrator's plain text in `meta.quest` when it is newer than every phase
change, else sentences built from phases. `log` merges its plain entries with a short line per newer receipt. */
struct Journal {
    status: String,
    yours: bool,
    next: Vec<Value>,
    done: Vec<Value>,
    log: Vec<(f64, String)>,
}

fn journal(f: Option<&Value>, q: &Value, legs: &[&Value], objs: &[Value], names: &dyn Fn(&Value) -> String, total: usize, paused: Option<Vec<String>>) -> Journal {
    let at = q["at"].as_f64();
    // Words that ask for a review or a merge are out of date once the tests or a draft hold it back.
    let asks_too_soon = q["yours"].as_bool() != Some(false) && legs.iter().any(|l| not_yet(l)) && !objs.iter().any(|o| s(o, "state") == "yours");
    let fresh = !asks_too_soon && legs.iter().all(|l| at.map_or(true, |a| l["phase_since"].as_f64().unwrap_or(0.0) <= a + 5.0));
    let text = |k: &str| q[k].as_str().map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
    let list = |k: &str| -> Option<Vec<Value>> {
        let given = match &q[k] {
            Value::String(one) => vec![json!(one)],
            v => v.as_array()?.clone(),
        };
        let v: Vec<Value> = given.iter().filter_map(item).collect();
        (!v.is_empty()).then_some(v)
    };
    let yours_leg = |l: &&&Value| YOURS.contains(&phase_of(l));
    let rank = |l: &&Value| match phase_of(l) {
        "needs_you" => 0,
        "for_your_review" => 1,
        "ready_to_merge" => 2,
        "drift" => 3,
        "queued" => 6,
        "deployed" | "done" => 7,
        "awaiting_approval" | "deploying" => 5,
        _ => 4,
    };
    let mut by: Vec<&Value> = legs.iter().filter(|l| !canceled(l)).copied().collect();
    by.sort_by_key(|l| rank(l));
    let (status, yours) = match (fresh, text("status")) {
        _ if paused.is_some() => {
            let running = objs.iter().any(|o| s(o, "state") == "active");
            (if running { "Paused for now." } else { "Paused for now. Nothing is running." }.to_string(), false)
        }
        (true, Some(t)) => {
            let y = q["yours"].as_bool().unwrap_or(t.starts_with("You ") || t.starts_with("Waiting for you"));
            (t, y)
        }
        _ => match by.first() {
            Some(l) if SHIPPED.contains(&s(l, "phase")) => ("Everything in this quest is live.".to_string(), false),
            Some(l) => (named_line(l, &names(l)), legs.iter().any(|l| yours_leg(&l))),
            None if total == 0 => ("Still being planned.".to_string(), false),
            None => {
                let o = objs.iter().find(|o| s(o, "state") == "yours").or(objs.iter().find(|o| s(o, "state") == "active")).or(objs.first());
                match o.map(|o| (s(o, "state"), s(o, "title"))) {
                    Some(("yours", t)) => (format!("{t} is waiting for your answer."), true),
                    Some(("active", _)) => ("We're working on it now.".to_string(), false),
                    _ => ("Nothing is running right now.".to_string(), false),
                }
            }
        },
    };
    let next = match (fresh, list("next")) {
        (true, Some(v)) => v,
        _ if paused.is_some() => paused.filter(|v| !v.is_empty()).unwrap_or_else(|| vec!["It picks up where it left off when you unpause it.".to_string()]).into_iter().map(titled).collect(),
        _ => {
            let mut v: Vec<String> = by.iter().filter(|l| !SHIPPED.contains(&s(l, "phase")) && s(l, "phase") != "queued").take(3).map(|l| named_line(l, &names(l))).collect();
            if let Some(l) = by.iter().find(|l| s(l, "phase") == "queued" && !s(l, "detail").to_lowercase().contains("cancel")) {
                if v.len() < 3 {
                    v.push(format!("The “{}” part is next in line.", names(l)));
                }
            }
            v.retain(|x| *x != status);
            v.into_iter().map(titled).collect()
        }
    };
    let done = list("done").unwrap_or_else(|| {
        let mut rows: Vec<(f64, String)> = legs
            .iter()
            .filter_map(|l| {
                let ts = l["phase_since"].as_f64().unwrap_or(0.0);
                let n = names(l);
                let on = if ts > 0.0 { format!(" on {}", short_date(ts)) } else { String::new() };
                let line = match phase_of(l) {
                    "deployed" => format!("The “{n}” part went live{on}."),
                    "done" => format!("The “{n}” part is finished."),
                    "deploying" => format!("The “{n}” part was finished{on}. It goes live soon."),
                    "for_your_review" | "ready_to_merge" | "awaiting_approval" => format!("The “{n}” part was built and tested."),
                    _ => return None,
                };
                Some((ts, line))
            })
            .collect();
        rows.sort_by(|a, b| b.0.total_cmp(&a.0));
        let n = rows.len();
        let mut out: Vec<String> = rows.into_iter().take(5).map(|r| r.1).collect();
        if n > 5 {
            out.push(format!("And {} more finished pieces.", n - 5));
        }
        out.into_iter().map(titled).collect()
    });
    let mut log: Vec<(f64, String)> = q["log"]
        .as_array()
        .map(|a| a.iter().filter_map(|e| Some((e["at"].as_f64()?, e["text"].as_str()?.trim().to_string()))).filter(|e| !e.1.is_empty()).collect())
        .unwrap_or_default();
    let newest = log.iter().map(|e| e.0).fold(q["at"].as_f64().unwrap_or(0.0), f64::max);
    if let Some(f) = f {
        let last_at = f["orch_last_at"].as_f64().unwrap_or(0.0);
        let mut day = (last_at / 86400.0).floor();
        let mut prev: Option<i64> = None;
        for e in f["orch_log"].as_array().into_iter().flatten().rev().filter_map(Value::as_str) {
            let Some((hm, rest)) = e.split_once(' ') else { continue };
            let Some((h, m)) = hm.split_once(':').and_then(|(h, m)| Some((h.parse::<i64>().ok()?, m.parse::<i64>().ok()?))) else { continue };
            let mins = h * 60 + m;
            if prev.is_some_and(|p| mins > p) {
                day -= 1.0;
            }
            prev = Some(mins);
            let ts = day * 86400.0 + (mins * 60) as f64;
            if ts <= newest + 60.0 || rest.contains("adopted onto") {
                continue;
            }
            let toks: Vec<&str> = rest.split(|c: char| !c.is_alphanumeric() && c != '-').collect();
            let who = legs.iter().find(|l| {
                let id = s(l, "id");
                let num = id.rsplit('-').next().unwrap_or(id);
                toks.contains(&id) || (num.chars().all(|c| c.is_ascii_digit()) && rest.split(|c: char| !c.is_ascii_digit()).any(|t| t == num))
            });
            if let Some(l) = who {
                log.push((ts, format!("We kept working on the “{}” part.", names(l))));
            }
        }
    }
    log.sort_by(|a, b| b.0.total_cmp(&a.0));
    log.dedup_by(|a, b| a.1 == b.1 && a.1.starts_with("We kept working") && local_time(a.0).0 == local_time(b.0).0);
    Journal { status, yours, next, done, log }
}

struct Ctx<'a> {
    dirs: &'a Dirs,
    main_chats: &'a Value,
    need_legs: &'a [String],
    tracked: &'a [String],
    kinds: &'a Value,
    cards: &'a Value,
    now: f64,
}

#[allow(clippy::too_many_arguments)]
fn quest(id: &str, name: &str, main_id: &str, legs: &[&Value], c: &Ctx, branched_from: Option<&str>, extra: &[Value], over: Value, f: Option<&Value>) -> Value {
    let card = if over["card"].is_object() { &over["card"] } else { &c.cards[main_id] };
    let paused = card["paused"].as_bool() == Some(true);
    let fq = f.map(|f| f["quest"].clone()).unwrap_or(Value::Null);
    let names = |l: &Value| -> String {
        let lid = s(l, "id");
        fq["names"][lid].as_str().or(card["titles"][lid].as_str()).map(humanize).unwrap_or_else(|| humanize(s(l, "title")))
    };
    let written_at = fq["at"].as_f64();
    let mut objs: Vec<Value> = legs
        .iter()
        .map(|l| {
            let mut o = objective(l, c.need_legs.iter().any(|n| n == s(l, "id")));
            o["title"] = json!(names(l));
            let fresh = written_at.map_or(true, |a| l["phase_since"].as_f64().unwrap_or(0.0) <= a + 5.0);
            if let Some(t) = fq["subs"][s(l, "id")].as_str().filter(|t| fresh && !not_yet(l) && !t.trim().is_empty()) {
                o["line"] = json!(t);
            }
            if !paused && abandoned(l, c.now) && s(&o, "state") == "active" {
                let (state, line) = if went_on(l, legs, written_at) { ("todo", "Stopped before it finished.") } else { ("broken", "Something broke, and nobody is on it yet.") };
                o["state"] = json!(state);
                o["line"] = json!(line);
            }
            if paused {
                pause(&mut o, l, c.need_legs.iter().any(|n| n == s(l, "id")));
            }
            o
        })
        .collect();
    objs.extend(extra.iter().cloned());
    for o in objs.iter_mut() {
        let chat = c.dirs.get(s(o, "path")).and_then(|v| v.first()).map(|x| s(x, "id").to_string());
        if let (Some(m), Some(ch)) = (o.as_object_mut(), chat) {
            m.entry("chat").or_insert(json!(ch));
        }
    }
    objs.sort_by_key(rank);
    let total = objs.len();
    let done = objs.iter().filter(|o| s(o, "state") == "done").count();
    let dropped = legs.iter().filter(|l| canceled(l)).count();
    let busy = extra.iter().any(|o| matches!(s(o, "state"), "active" | "yours"));
    let completed = done > 0 && done + dropped == if busy { total } else { legs.len() };
    let asks = (paused && !completed).then(|| if legs.is_empty() { vec!["Open its chat to pick it back up.".to_string()] } else { paused_asks(legs, c.need_legs, &names) });
    let j = journal(f, &fq, legs, &objs, &names, total, asks);
    let broken = objs.iter().any(|o| s(o, "state") == "broken");
    let bar = bar(card, legs, &objs, paused, completed, j.yours, broken);
    let on_it = |t: &str| if broken { t.replace("We're looking into it.", "Nobody is on it yet.") } else { t.to_string() };
    let mut next_items: Vec<Value> = j.next.iter().map(|x| json!({ "title": s(x, "title"), "text": on_it(s(x, "text")) })).collect();
    if next_items.is_empty() {
        next_items.push(untitled(if completed { "Nothing left. Every piece is finished." } else if total == 0 { "Still being planned." } else if j.yours { j.status.as_str() } else { "Pick up a sub-quest below." }.to_string()));
    }
    let texts = |v: &[Value]| -> Vec<String> { v.iter().map(|x| s(x, "text").to_string()).collect() };
    let mut days: Vec<Value> = vec![];
    for e in &j.log {
        let d = day_label(e.0, c.now);
        if days.last().map(|x| s(x, "day") != d).unwrap_or(true) {
            days.push(json!({ "day": d, "items": [] }));
        }
        if let Some(items) = days.last_mut().and_then(|x| x["items"].as_array_mut()) {
            items.push(json!({ "time": local_time(e.0).1, "text": e.1 }));
        }
    }
    let what = branched_from.map(|p| format!("Branched from {p}."));
    let summary = [fq["summary"].as_str().unwrap_or(""), s(card, "summary"), s(card, "what")].into_iter().find(|x| !x.is_empty()).unwrap_or("").to_string();
    let reward = s(&card["reward"], "value");
    let kind = c.kinds[id].as_str().or(over["kind"].as_str()).unwrap_or(if branched_from.is_some() { "side" } else { "main" }).to_string();
    let mut q = json!({
        "id": id,
        "main_id": main_id,
        "virtual": branched_from.is_some(),
        "virtual_of": if branched_from.is_some() { main_id } else { "" },
        "leg_id": id.strip_prefix("branch:").unwrap_or(""),
        "raw_name": name,
        "name": fq["title"].as_str().filter(|t| !t.is_empty()).map(str::to_string).unwrap_or_else(|| humanize(name)),
        "is_main": kind == "main",
        "tracked": c.tracked.iter().any(|t| t == id),
        "completed": completed,
        "total": total,
        "what": what.unwrap_or(summary),
        "status": on_it(&j.status),
        "status_you": j.yours,
        "bar": bar,
        "subtitle": Some(s(card, "subtitle")).filter(|x| !x.is_empty() && branched_from.is_none()),
        "has_done": !j.done.is_empty(),
        "done_list": texts(&j.done),
        "next_list": texts(&next_items),
        "done_items": j.done,
        "next_items": next_items,
        "has_log": !j.log.is_empty(),
        "log_days": days,
        "has_reward": !reward.is_empty(),
        "reward": reward,
        "objectives": objs,
        "source": "feature",
        "main_chat": "",
        "main_dir": "",
        "repo": "",
    });
    if let (Some(m), Some(o)) = (q.as_object_mut(), over.as_object()) {
        m.extend(o.iter().filter(|(k, _)| !matches!(k.as_str(), "kind" | "card")).map(|(k, v)| (k.clone(), v.clone())));
    }
    q
}

fn tab_of(q: &Value) -> &'static str {
    if q["completed"].as_bool() == Some(true) {
        "completed"
    } else if q["tracked"].as_bool() == Some(true) {
        "tracking"
    } else {
        "untracked"
    }
}

type Dirs = std::collections::HashMap<String, Vec<Value>>;

fn host_of(path: &str) -> &'static str {
    if path.starts_with("/Users/") { "mac" } else { "box" }
}

fn slug(t: &str) -> String {
    let mut out = String::new();
    for ch in t.to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').chars().take(40).collect()
}

/** Chats that are work (not archived, not an orchestrator), by folder, newest first. */
fn chat_dirs(ctx: &Value) -> Dirs {
    let orch: Vec<&str> = ctx["factory"]["features"].as_array().map(|a| a.iter().map(|f| s(f, "orch_chat_id")).collect()).unwrap_or_default();
    let mut m: Dirs = Default::default();
    for c in ctx["chats"].as_array().into_iter().flatten() {
        if s(c, "status") == "archived" || s(c, "kind") == "orchestrator" || orch.contains(&s(c, "id")) {
            continue;
        }
        m.entry(s(c, "dir").to_string()).or_default().push(c.clone());
    }
    for v in m.values_mut() {
        v.sort_by(|a, b| b["last_activity"].as_f64().unwrap_or(0.0).total_cmp(&a["last_activity"].as_f64().unwrap_or(0.0)));
    }
    m
}

fn chat_state(c: &Value) -> (&'static str, &'static str) {
    let running = s(c, "status") == "running";
    let asks = c["asks"].as_array().is_some_and(|a| !a.is_empty());
    if running && (!c["waiting_on"].is_null() || asks) {
        ("yours", "Your call")
    } else if running && c["alive"].as_bool() == Some(true) && !matches!(s(c, "state"), "" | "idle") {
        ("active", "Working")
    } else if running {
        ("todo", "Idle")
    } else {
        ("todo", "Stopped")
    }
}

#[allow(clippy::too_many_arguments)]
/** A worktree or chat as a sub-quest, in the words of its chat's state. */
fn sub(id: &str, title: &str, state: &str, label: &str, ts: f64, path: &str, chat: &str, repo: &str, kind: &str) -> Value {
    let ago = short_date(ts);
    let line = match label {
        "Your call" => "Waiting for your answer.".to_string(),
        "Working" => "We're on it.".to_string(),
        "Idle" => format!("Quiet since {ago}."),
        "Stopped" => format!("Stopped on {ago}. Click to pick it back up."),
        _ => "No chat yet. Click to start one.".to_string(),
    };
    json!({ "id": id, "title": humanize(title), "state": state, "line": line, "path": path, "chat": chat, "repo": repo, "sub": kind })
}

/** A worktree as a sub-quest: titled by its branch, in the state of its liveliest chat. */
fn wt_sub(w: &Value, dirs: &Dirs, strip: &str, prefix: &str) -> Value {
    let path = s(w, "path");
    let chats = dirs.get(path).cloned().unwrap_or_default();
    let best = chats.iter().map(chat_state).min_by_key(|(st, _)| match *st { "yours" => 0, "active" => 1, _ => 2 });
    let (state, label) = match best {
        Some(("todo", "Stopped")) | None if chats.iter().all(|c| s(c, "status") != "running") => ("todo", if chats.is_empty() { "No chat yet" } else { "Stopped" }),
        Some(b) => b,
        None => ("todo", "No chat yet"),
    };
    let branch = Some(s(w, "branch")).filter(|b| !b.is_empty()).unwrap_or_else(|| s(w, "path").rsplit('/').next().unwrap_or(""));
    let tail = branch.strip_prefix(prefix).unwrap_or(branch);
    let tail = tail.strip_prefix(strip).and_then(|x| x.strip_prefix(['/', '-'])).unwrap_or(tail);
    let title = tail.replace(['-', '_', '/'], " ");
    let chat = chats.first().map(|c| s(c, "id")).unwrap_or("");
    sub(s(w, "id"), &title, state, label, w["age"].as_f64().unwrap_or(0.0), path, chat, s(w, "repo"), "worktree")
}

fn chat_sub(c: &Value) -> Value {
    let (state, label) = chat_state(c);
    sub(&format!("chat:{}", s(c, "id")), s(c, "name"), state, label, c["last_activity"].as_f64().unwrap_or(0.0), s(c, "dir"), s(c, "id"), s(c, "repo"), "chat")
}

/** A section's main chat: the one New quest named for it, else the newest in its worktrees. */
fn section_chat(name: &str, subs: &[Value], dirs: &Dirs) -> String {
    let main = format!("Main · {name}");
    let mut chats: Vec<&Value> = subs.iter().filter_map(|o| dirs.get(s(o, "path"))).flatten().collect();
    chats.sort_by(|a, b| b["last_activity"].as_f64().unwrap_or(0.0).total_cmp(&a["last_activity"].as_f64().unwrap_or(0.0)));
    chats.iter().find(|c| s(c, "name") == main).or(chats.first()).map(|c| s(c, "id").to_string()).unwrap_or_default()
}

/** One quest from sub-quests, with any branched-off sub-quest split into its own quest. */
fn push_group(out: &mut Vec<Value>, id: &str, name: &str, legs: &[&Value], subs: Vec<Value>, over: Value, c: &Ctx, branches: &Value) {
    let (branched, own): (Vec<Value>, Vec<Value>) = subs.into_iter().partition(|o| branches[s(o, "id")].as_str() == Some(id));
    out.push(quest(id, name, id, legs, c, None, &own, over.clone(), None));
    for o in branched {
        let qid = format!("branch:{}", s(&o, "id"));
        let mut ov = over.clone();
        ov["kind"] = json!("side");
        ov.as_object_mut().map(|m| m.remove("name"));
        ov["main_chat"] = json!(s(&o, "chat"));
        ov["main_dir"] = json!(s(&o, "path"));
        out.push(quest(&qid, s(&o, "title"), id, &[], c, Some(name), &[o.clone()], ov, None));
    }
}

/** A worktree's branch without whose it is (`prefix`) or which machine made the copy: `me/search` and `cloud-me-search`
are both `search`. A detached worktree goes by its folder. */
fn stem(w: &Value, prefix: &str) -> String {
    let branch = s(w, "branch");
    let full = if branch.is_empty() { s(w, "path").rsplit('/').next().unwrap_or("") } else { branch };
    let t = full.strip_prefix("cloud-").unwrap_or(full);
    t.strip_prefix(prefix).or(t.strip_prefix(&prefix.replace('/', "-"))).unwrap_or(t).replace('/', "-").to_lowercase()
}

/** Where a worktree nobody put in a quest belongs. */
enum Home {
    /** Another copy of a branch the quest already lists. */
    Copy(String),
    /** A piece of its own. */
    Own(String),
}

/** Sections that are not features, loose worktrees and loose chats, as quests; plus each feature's extra worktrees.
Loose ones that belong to a quest go inside it. The rest are kept for their tabs and actions, and not listed. Returns
the quest of each folder that went inside one. */
fn work_quests(ctx: &Value, c: &Ctx, branches: &Value, quests: &mut Vec<Value>, feature_extra: &mut std::collections::HashMap<String, Vec<Value>>) -> Vec<(String, String)> {
    let prefix = branch_prefix(ctx);
    let features = ctx["factory"]["features"].as_array().cloned().unwrap_or_default();
    let legs = ctx["factory"]["legs"].as_array().cloned().unwrap_or_default();
    let claimed: Vec<&str> = legs.iter().map(|l| s(l, "worktree_path")).filter(|p| !p.is_empty()).collect();
    let orch = |w: &Value| s(w, "branch").ends_with("-orchestrator");
    let members = &ctx["state"]["quest_member_of"];
    let mut in_sections: Vec<String> = vec![];
    let mut groups: Vec<(String, String, Vec<Value>)> = vec![];
    let mut stems: std::collections::HashMap<(String, String), String> = Default::default();
    for l in legs.iter().filter(|l| !s(l, "branch").is_empty()) {
        stems.insert((s(l, "repo").to_string(), stem(l, prefix)), s(l, "feature_id").to_string());
    }
    for sec in ctx["sections"].as_array().into_iter().flatten() {
        let name = s(sec, "name");
        let items: Vec<&Value> = sec["items"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
        in_sections.extend(items.iter().map(|w| s(w, "path").to_string()));
        let subs: Vec<Value> = items.iter().filter(|w| !orch(w) && !claimed.contains(&s(w, "path"))).map(|w| wt_sub(w, c.dirs, &slug(name), prefix)).collect();
        let feat = features.iter().find(|f| s(f, "section_id") == s(sec, "id") || s(f, "name").eq_ignore_ascii_case(name));
        let home = feat.map(|f| s(f, "id").to_string()).or_else(|| groups.iter().find(|g| g.1.eq_ignore_ascii_case(name)).map(|g| g.0.clone())).unwrap_or_else(|| format!("section:{}", s(sec, "id")));
        for w in &items {
            stems.entry((s(w, "repo").to_string(), stem(w, prefix))).or_insert_with(|| home.clone());
        }
        match feat {
            Some(f) => feature_extra.entry(s(f, "id").to_string()).or_default().extend(subs),
            None => match groups.iter_mut().find(|g| g.1.eq_ignore_ascii_case(name)) {
                Some(g) => g.2.extend(subs),
                None => groups.push((format!("section:{}", s(sec, "id")), name.to_string(), subs)),
            },
        }
    }
    let wts: Vec<Value> = ctx["worktrees"].as_array().cloned().unwrap_or_default();
    let worktree_paths: Vec<&str> = wts.iter().filter(|w| w["is_primary"].as_bool() != Some(true)).map(|w| s(w, "path")).collect();
    let mut loose_chats: Vec<Value> = vec![];
    for chats in c.dirs.values() {
        for ch in chats {
            let scope = s(ch, "scope");
            let scoped = scope.starts_with("feature:") || scope.starts_with("leg:") || scope.starts_with("quest:");
            let dir = s(ch, "dir");
            if s(ch, "status") != "running" || scoped || !ch["feature"].is_null() || worktree_paths.contains(&dir) || claimed.contains(&dir) {
                continue;
            }
            match members[format!("chat:{}", s(ch, "id"))].as_str().and_then(|n| groups.iter_mut().find(|g| g.1 == n)) {
                Some(g) => g.2.push(chat_sub(ch)),
                None => loose_chats.push(ch.clone()),
            }
        }
    }
    let leg_of = |id: &str| legs.iter().find(|l| s(l, "id") == id).map(|l| s(l, "feature_id").to_string());
    // The quest each folder is already in, and the quests whose branches grew from each commit.
    let mut placed: std::collections::HashMap<&str, String> = legs.iter().filter(|l| !s(l, "worktree_path").is_empty()).map(|l| (s(l, "worktree_path"), s(l, "feature_id").to_string())).collect();
    for sec in ctx["sections"].as_array().into_iter().flatten() {
        for w in sec["items"].as_array().into_iter().flatten() {
            if let Some(q) = stems.get(&(s(w, "repo").to_string(), stem(w, prefix))) {
                placed.entry(s(w, "path")).or_insert_with(|| q.clone());
            }
        }
    }
    let mut roots: std::collections::HashMap<&str, Vec<String>> = Default::default();
    for w in wts.iter().filter(|w| !s(w, "root").is_empty()) {
        if let Some(q) = placed.get(s(w, "path")) {
            let at = roots.entry(s(w, "root")).or_default();
            if !at.contains(q) {
                at.push(q.clone());
            }
        }
    }
    let home = |w: &Value, groups: &[(String, String, Vec<Value>)]| -> Option<Home> {
        let stem = stem(w, prefix);
        if let Some(q) = stems.get(&(s(w, "repo").to_string(), stem.clone())) {
            return Some(Home::Copy(q.clone()));
        }
        let quest = |key: &str| features.iter().find(|f| s(f, "id") == key).map(|f| s(f, "id").to_string()).or_else(|| groups.iter().find(|g| g.0 == key || g.1.eq_ignore_ascii_case(key)).map(|g| g.0.clone()));
        let word = || stem.split(['-', '_']).find_map(|part| known(ctx).iter().find(|k| s(k, "repo") == s(w, "repo") && k["words"].as_array().is_some_and(|a| a.iter().any(|x| x == part))).and_then(|k| quest(s(k, "quest"))));
        let under = || features.iter().map(|f| s(f, "id")).find(|id| stem.strip_prefix(&id.to_lowercase()).is_some_and(|rest| rest.starts_with('-'))).map(str::to_string);
        if let Some(q) = under() {
            return Some(Home::Own(q));
        }
        // What a chat says it works on, else the quest of the folder its parent chat is in.
        let works_on = |ch: &Value| {
            let scoped = s(ch, "scope").split(',').find_map(|part| match part.trim().split_once(':')? {
                ("leg", id) => leg_of(id).and_then(|f| quest(&f)),
                ("feature" | "quest", id) => quest(id),
                _ => None,
            });
            scoped.or_else(|| quest(s(ch, "feature")))
        };
        let parent = |ch: &Value| c.dirs.values().flatten().find(|p| !s(ch, "parent").is_empty() && s(p, "id") == s(ch, "parent"));
        let mut linked: Vec<String> = vec![];
        for q in c.dirs.get(s(w, "path")).into_iter().flatten().filter_map(|ch| works_on(ch).or_else(|| parent(ch).and_then(|p| works_on(p).or_else(|| placed.get(s(p, "dir")).cloned())))) {
            if !linked.contains(&q) {
                linked.push(q);
            }
        }
        if linked.is_empty() {
            linked = roots.get(s(w, "root")).cloned().unwrap_or_default();
        }
        match linked.as_slice() {
            [q] => Some(Home::Own(q.clone())),
            // A daemon from before `root` says nothing of commits, so there the word is all there is.
            [] => word().filter(|_| w["root"].is_null()).map(Home::Own),
            many => word().filter(|q| many.contains(q)).map(Home::Own),
        }
    };
    let mut folded: Vec<(String, String)> = vec![];
    let mut listed: Vec<(String, String)> = vec![];
    for w in &wts {
        let path = s(w, "path");
        if w["is_primary"].as_bool() == Some(true) || orch(w) || in_sections.iter().any(|p| p == path) || claimed.contains(&path) {
            continue;
        }
        let Some(home) = home(w, &groups) else { continue };
        let (Home::Copy(quest) | Home::Own(quest)) = &home;
        folded.push((path.to_string(), quest.clone()));
        let key = (quest.clone(), stem(w, prefix));
        let synced = s(w, "branch").is_empty() && s(w, "path").rsplit('/').next().is_some_and(|f| f.starts_with("cloud-"));
        if matches!(home, Home::Copy(_)) || synced || listed.contains(&key) {
            continue;
        }
        listed.push(key);
        let part = wt_sub(w, c.dirs, "", prefix);
        match groups.iter_mut().find(|g| g.0 == *quest) {
            Some(g) => g.2.push(part),
            None => feature_extra.entry(quest.clone()).or_default().push(part),
        }
    }
    for (id, name, subs) in groups {
        if subs.is_empty() {
            continue;
        }
        let running = subs.iter().filter_map(|o| c.dirs.get(s(o, "path"))).flatten().any(|ch| s(ch, "status") == "running");
        let chats = subs.iter().any(|o| !s(o, "chat").is_empty());
        let about = known(ctx).iter().find(|k| s(k, "quest").eq_ignore_ascii_case(&name)).map(|k| s(k, "about")).unwrap_or("");
        let card = json!({ "paused": chats && !running, "summary": about });
        let main = c.main_chats[&id].as_str().map(str::to_string).unwrap_or_else(|| section_chat(&name, &subs, c.dirs));
        let dir = subs.first().map(|o| s(o, "path").to_string()).unwrap_or_default();
        let over = json!({ "source": "section", "kind": "main", "main_chat": main, "main_dir": dir, "name": name, "card": card });
        push_group(quests, &id, &name, &[], subs, over, c, branches);
    }
    for w in &wts {
        let path = s(w, "path");
        if w["is_primary"].as_bool() == Some(true) || orch(w) || in_sections.iter().any(|p| p == path) || claimed.contains(&path) || folded.iter().any(|(p, _)| p == path) {
            continue;
        }
        let chats = c.dirs.get(path).cloned().unwrap_or_default();
        let subs: Vec<Value> = chats.iter().map(|ch| chat_sub(ch)).collect();
        let name = chats.first().map(|ch| s(ch, "name").to_string()).filter(|n| !n.is_empty()).unwrap_or_else(|| s(w, "branch").replace(prefix, ""));
        let mut over = json!({ "source": "worktree", "kind": "side", "main_chat": chats.first().map(|ch| s(ch, "id")).unwrap_or(""), "main_dir": path, "repo": s(w, "repo"),
                           "what": format!("A worktree in {}.", s(w, "repo")) });
        if chats.is_empty() {
            over["status"] = json!("No chat yet.");
            over["next_list"] = json!(["Open its chat to get going."]);
            over["next_items"] = json!([untitled("Open its chat to get going.".to_string())]);
        }
        push_group(quests, s(w, "id"), &name, &[], subs, over, c, branches);
    }
    loose_chats.sort_by(|a, b| b["last_activity"].as_f64().unwrap_or(0.0).total_cmp(&a["last_activity"].as_f64().unwrap_or(0.0)));
    for ch in loose_chats {
        let meta = s(&ch, "scope") == "*";
        let where_ = if s(&ch, "repo").is_empty() { s(&ch, "dir").rsplit('/').next().unwrap_or("").to_string() } else { s(&ch, "repo").to_string() };
        let name = if meta {
            "Meta Main".to_string()
        } else if s(&ch, "name").trim().is_empty() {
            format!("Untitled chat in {where_}")
        } else {
            s(&ch, "name").to_string()
        };
        let over = json!({ "source": "chat", "kind": if meta { "main" } else { "side" }, "main_chat": s(&ch, "id"), "main_dir": s(&ch, "dir"), "repo": s(&ch, "repo"),
                           "what": if meta { "One chat for every quest.".to_string() } else { format!("A chat in {where_}.") } });
        quests.push(quest(&format!("chat:{}", s(&ch, "id")), &name, "", &[], c, None, &[chat_sub(&ch)], over, None));
    }
    folded
}

/** Whether this is a quest, and not a loose worktree or chat: those stay out of the journal's list. */
fn is_quest(q: &Value) -> bool {
    !matches!(s(q, "source"), "worktree" | "chat") || q["virtual"].as_bool() == Some(true)
}


thread_local! {
    static SRC: std::cell::RefCell<std::collections::HashMap<String, Value>> = Default::default();
    static TRAIL: std::cell::RefCell<Trail> = Default::default();
    /** The chat and the highlighted quest as last published. */
    static SHOWN: std::cell::RefCell<Option<(String, String)>> = const { std::cell::RefCell::new(None) };
    static SUB_STARTED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/** What the open and add actions need to know about a quest. */
fn source_of(q: &Value, ctx: &Value) -> Value {
    let first = q["objectives"].as_array().and_then(|a| a.iter().find(|o| !s(o, "path").is_empty())).cloned().unwrap_or(Value::Null);
    let pick = |opts: &[&str]| opts.iter().find(|x| !x.is_empty()).unwrap_or(&"").to_string();
    let path = pick(&[s(q, "main_dir"), s(&first, "path")]);
    let host = if path.is_empty() { default_host(ctx) } else { host_of(&path).to_string() };
    json!({ "source": q["source"], "is_main": q["is_main"], "name": if matches!(s(q, "source"), "worktree" | "chat") { &q["name"] } else { &q["raw_name"] }, "main_chat": q["main_chat"], "main_dir": path,
            "repo": pick(&[s(q, "repo"), s(&first, "repo"), &default_repo(ctx)]), "host": host })
}

/** The main chat `factory.open_main` goes to for a feature: scoped to it, not its orchestrator, running ones first.
The one it had (`quest_tab_main`) stays main while it's open, so a fork of it doesn't take over. */
fn feature_chat(fid: &str, ctx: &Value) -> Option<String> {
    let scope = format!("feature:{fid}");
    let features = ctx["factory"]["features"].as_array()?;
    let orch = features.iter().find(|f| s(f, "id") == fid).map(|f| s(f, "orch_chat_id")).unwrap_or("");
    let was = s(&ctx["state"]["quest_tab_main"], fid);
    let chats = ctx["chats"].as_array()?;
    chats
        .iter()
        .filter(|c| (orch.is_empty() || s(c, "id") != orch) && s(c, "scope").split(',').any(|p| p.trim() == scope))
        .max_by_key(|c| (s(c, "id") == was && c["open"].as_bool() == Some(true), c["alive"].as_bool() == Some(true), (c["last_activity"].as_f64().unwrap_or(0.0) * 1000.0) as i64))
        .map(|c| s(c, "id").to_string())
}

/** A quest's main chat, if it has one. */
fn quest_chat(id: &str, src: &Value, ctx: &Value) -> Option<String> {
    let chat = if s(src, "source") == "feature" { feature_chat(&main_feature(id, ctx), ctx) } else { Some(s(src, "main_chat").to_string()) };
    chat.filter(|c| !c.is_empty())
}

/** `quest_view` is the quest whose log shows in place of each chat, by chat id. Chats not in it show as chats. */
fn set_view(chat: &str, quest: Option<&str>, ctx: &Value) {
    let mut views = ctx["state"]["quest_view"].as_object().cloned().unwrap_or_default();
    match quest {
        Some(q) => views.insert(chat.to_string(), json!(q)),
        None => views.remove(chat),
    };
    ab::set("quest_view", Value::Object(views));
}

/** What says which quest a chat is in, besides its own scope: the worktrees of each quest's parts. */
struct Links {
    quests: Vec<String>,
    legs: std::collections::HashMap<String, String>,
    dirs: std::collections::HashMap<String, String>,
    orchs: std::collections::HashMap<String, String>,
    /** The quest of each worktree in a sidebar section: the one the section is, else the one its parts are all in. */
    places: std::collections::HashMap<String, String>,
}

fn links(quests: &[Value], legs: &[Value], folded: &[(String, String)], ctx: &Value) -> Links {
    let primary: Vec<&str> = ctx["worktrees"].as_array().into_iter().flatten().filter(|w| w["is_primary"].as_bool() == Some(true)).map(|w| s(w, "path")).collect();
    let mut dirs: std::collections::HashMap<String, String> = Default::default();
    for l in legs.iter().filter(|l| !s(l, "worktree_path").is_empty()) {
        dirs.insert(s(l, "worktree_path").to_string(), s(l, "feature_id").to_string());
    }
    for (path, quest) in folded {
        dirs.entry(path.clone()).or_insert_with(|| quest.clone());
    }
    let own: Vec<&Value> = quests.iter().filter(|q| s(q, "source") != "chat").collect();
    for q in &own {
        for path in q["objectives"].as_array().into_iter().flatten().map(|o| s(o, "path")).chain([s(q, "main_dir")]).filter(|p| !p.is_empty()) {
            dirs.entry(path.to_string()).or_insert_with(|| s(q, "id").to_string());
        }
    }
    dirs.retain(|path, _| !primary.contains(&path.as_str()));
    let mut places: std::collections::HashMap<String, String> = Default::default();
    for sec in ctx["sections"].as_array().into_iter().flatten() {
        let paths: Vec<&str> = sec["items"].as_array().into_iter().flatten().map(|w| s(w, "path")).filter(|p| !primary.contains(p)).collect();
        let is = ctx["factory"]["features"].as_array().into_iter().flatten().find(|f| !s(f, "section_id").is_empty() && s(f, "section_id") == s(sec, "id")).map(|f| s(f, "id").to_string());
        let mut parts: Vec<&String> = paths.iter().filter_map(|p| dirs.get(*p)).collect();
        parts.sort();
        parts.dedup();
        let Some(quest) = is.or_else(|| (parts.len() == 1).then(|| parts[0].clone())) else { continue };
        places.extend(paths.iter().map(|p| (p.to_string(), quest.clone())));
    }
    Links {
        places,
        quests: own.iter().map(|q| s(q, "id").to_string()).collect(),
        legs: legs.iter().map(|l| (s(l, "id").to_string(), s(l, "feature_id").to_string())).collect(),
        dirs,
        orchs: ctx["factory"]["features"].as_array().into_iter().flatten().map(|f| (s(f, "orch_chat_id").to_string(), s(f, "id").to_string())).filter(|o| !o.0.is_empty()).collect(),
    }
}

/** The quest whose tabs a chat is in: what its own scope says, else the quest its worktree is a part of. `*` is the Meta
Main chat, which is over every quest and in none. Orchestrators are in no quest's tabs (`quest_behind` has theirs). */
fn quest_of(chat: &Value, links: &Links) -> Option<String> {
    if s(chat, "kind") == "orchestrator" || links.orchs.contains_key(s(chat, "id")) {
        return None;
    }
    linked_quest(chat, links)
}

/** The quest a chat works for, orchestrators too: the one it orchestrates, else the one its scope, worktree or
worktree's section is part of. */
fn quest_behind(chat: &Value, links: &Links) -> Option<String> {
    let known = |q: &&String| links.quests.contains(q);
    links.orchs.get(s(chat, "id")).filter(known).cloned().or_else(|| linked_quest(chat, links)).or_else(|| links.places.get(s(chat, "dir")).filter(known).cloned())
}

fn linked_quest(chat: &Value, links: &Links) -> Option<String> {
    let known = |id: &str| links.quests.iter().any(|q| q == id).then(|| id.to_string());
    for part in s(chat, "scope").split(',').map(str::trim) {
        let found = match part.split_once(':') {
            None if part == "*" => Some("*".to_string()),
            Some(("quest" | "feature", id)) => known(id),
            Some(("leg", id)) => links.legs.get(id).and_then(|f| known(f)),
            _ => None,
        };
        if found.is_some() {
            return found;
        }
    }
    links.dirs.get(s(chat, "dir")).and_then(|q| known(q))
}

/** Each quest's tabs: its main chat, then its other open chats in the order they were opened (`quest_tabs`). A closed
chat that a pane still shows is in there too, marked not open. All its closed chats are under its clock. */
fn strips(quests: &[Value], links: &Links, ctx: &Value) -> (Value, Value) {
    let state = &ctx["state"];
    let mut order = state["quest_tabs"].as_object().cloned().unwrap_or_default();
    let mut mains = state["quest_tab_main"].as_object().cloned().unwrap_or_default();
    let mut shown: Vec<&str> = state["tiles"].as_array().into_iter().flatten().map(|t| s(t, "chat")).collect();
    shown.push(s(&ctx["selected"]["chat"], "id"));
    let titles: std::collections::HashMap<&str, &str> = ctx["worktrees"].as_array().into_iter().flatten().map(|w| (s(w, "path"), s(w, "title"))).collect();
    let mut of = json!({});
    let mut groups: std::collections::HashMap<String, Vec<&Value>> = Default::default();
    for c in ctx["chats"].as_array().into_iter().flatten().filter(|c| s(c, "status") != "archived") {
        if let Some(q) = quest_of(c, links) {
            of[s(c, "id")] = json!(q);
            groups.entry(q).or_default().push(c);
        }
    }
    let mut out = json!({});
    for q in quests.iter().filter(|q| s(q, "source") != "chat") {
        let id = s(q, "id");
        let main = SRC.with(|m| m.borrow().get(id).and_then(|src| quest_chat(id, src, ctx))).filter(|c| of[c] == json!(id));
        let mut chats = groups.remove(id).unwrap_or_default();
        if chats.is_empty() {
            continue;
        }
        chats.sort_by(|a, b| s(a, "created_at").cmp(s(b, "created_at")));
        let is_main = |c: &Value| main.as_deref() == Some(s(c, "id"));
        let open = |c: &&Value| c["open"].as_bool() == Some(true);
        let mut closed: Vec<&Value> = chats.iter().copied().filter(|c| !open(c)).collect();
        let mut tabs: Vec<&Value> = chats.into_iter().filter(|c| open(c) || shown.contains(&s(c, "id"))).collect();
        let before = order.get(id).map(ids).unwrap_or_default();
        let mut now: Vec<String> = before.iter().filter(|o| tabs.iter().any(|c| s(c, "id") == *o)).cloned().collect();
        now.extend(tabs.iter().map(|c| s(c, "id").to_string()).filter(|c| !before.contains(c)));
        tabs.sort_by_key(|c| (!is_main(c), now.iter().position(|o| o == s(c, "id"))));
        if now != before {
            order.insert(id.to_string(), json!(now));
        }
        if let Some(m) = &main {
            mains.insert(id.to_string(), json!(m));
        }
        let place = |c: &Value| titles.get(s(c, "dir")).filter(|t| !t.is_empty()).map(|t| t.to_string()).unwrap_or_else(|| s(c, "dir").rsplit('/').next().unwrap_or("").to_string());
        let count = closed.len();
        closed.sort_by(|a, b| b["last_activity"].as_f64().unwrap_or(0.0).total_cmp(&a["last_activity"].as_f64().unwrap_or(0.0)));
        out[id] = json!({
            "id": id,
            "name": q["name"],
            "main": main,
            "tabs": tabs.iter().map(|c| json!({ "id": c["id"], "name": c["name"], "state": c["state"], "host": c["host"], "agent": c["agent"], "skip_permissions": c["skip_permissions"],
                "open": c["open"], "main": is_main(c), "moved": s(c, "scope").contains("quest:"), "worktree": place(c) })).collect::<Vec<_>>(),
            "closed": closed.iter().map(|c| json!({ "id": c["id"], "name": c["name"], "host": c["host"], "agent": c["agent"], "age_text": c["age_text"] })).collect::<Vec<_>>(),
            "closed_count": count,
        });
    }
    for (key, v) in [("quest_tabs", order), ("quest_tab_main", mains)] {
        let v = Value::Object(v);
        if state[key] != v && !(state[key].is_null() && v == json!({})) {
            ab::set(key, v);
        }
    }
    (of, out)
}

/** The tile showing one of a quest's chats, the open tab's first: its id and chat. */
fn quest_tile(quest: &str, ctx: &Value) -> Option<(String, String)> {
    let tab = s(&ctx["state"], "tile_active_tab");
    let of = &ctx["data"]["questlog"]["of"];
    let tiles = ctx["state"]["tiles"].as_array()?;
    let here = |t: &&Value| of[s(t, "chat")].as_str() == Some(quest);
    tiles.iter().filter(|t| s(t, "tab") == tab).find(here).or_else(|| tiles.iter().find(here)).map(|t| (s(t, "id").to_string(), s(t, "chat").to_string()))
}

fn tiles_on(ctx: &Value) -> bool {
    ctx["state"]["tile_mode"].as_bool() != Some(false) && ctx["state"]["tiles"].is_array()
}

/** Whether you can see this chat's pane right now: its tile is on the open tab, or it's the chat that's showing. */
fn on_screen(chat: &str, ctx: &Value) -> bool {
    if !tiles_on(ctx) {
        return s(&ctx["selected"]["chat"], "id") == chat;
    }
    let tab = s(&ctx["state"], "tile_active_tab");
    ctx["state"]["tiles"].as_array().is_some_and(|a| a.iter().any(|t| s(t, "chat") == chat && s(t, "tab") == tab))
}

/** The chat TJ is looking at: the open tab's selected tile, or the one chat showing. */
fn shown_chat(ctx: &Value) -> &str {
    if !tiles_on(ctx) {
        return s(&ctx["selected"]["chat"], "id");
    }
    let tab = s(&ctx["state"], "tile_active_tab");
    let tile = s(&ctx["state"]["tile_selected_by_tab"], tab);
    ctx["state"]["tiles"].as_array().into_iter().flatten().find(|t| s(t, "id") == tile && s(t, "tab") == tab).map(|t| s(t, "chat")).unwrap_or("")
}

/** The quest to highlight for a chat: the one it's in or works for. A quest branched off that one shares its chat, so it's the
one highlighted when its row was clicked (`picked`) or its log is what shows (`log`). */
fn row_of(chat: &str, of: &Value, links: &Links, quests: &[Value], picked: &str, log: &str, ctx: &Value) -> String {
    let quest = match s(of, chat) {
        "*" => return String::new(),
        "" if chat.is_empty() && !tiles_on(ctx) => links.dirs.get(s(&ctx["selected"]["worktree"], "path")).cloned().unwrap_or_default(),
        "" => ctx["chats"].as_array().into_iter().flatten().find(|c| s(c, "id") == chat).and_then(|c| quest_behind(c, links)).unwrap_or_default(),
        q => q.to_string(),
    };
    let shares = |id: &&&str| {
        let Some(q) = quests.iter().find(|q| s(q, "id") == **id) else { return false };
        let own = || SRC.with(|m| m.borrow().get(**id).and_then(|src| quest_chat(id, src, ctx)));
        !quest.is_empty() && (**id == quest || (s(q, "virtual_of") == quest)) || (!chat.is_empty() && own().as_deref() == Some(chat))
    };
    [log, picked].iter().find(shares).map(|id| id.to_string()).unwrap_or(quest)
}

/** A stop in the app's back and forward list (`.app.nav`), with what the quest book and its pane showed there. */
#[derive(Clone, Default)]
struct Stop {
    place: (String, String),
    seen: bool,
    row: String,
    log: String,
}

#[derive(Default)]
struct Trail {
    at: usize,
    stops: Vec<Stop>,
}

/** Keeps the trail in step with the app's. Returns the stop when this is a move back or forward to one; the app
adds a new stop only after it has told scripts about the chat, so one that isn't in its list yet is new. */
fn arrive(ctx: &Value) -> Option<Stop> {
    let nav = &ctx["app"]["nav"];
    let at = nav["at"].as_u64().unwrap_or(0) as usize;
    let visits: Vec<(String, String)> = nav["visits"].as_array().into_iter().flatten().map(|v| (s(v, "worktree").to_string(), s(v, "chat").to_string())).collect();
    let here = (s(&ctx["selected"]["worktree"], "path").to_string(), s(&ctx["selected"]["chat"], "id").to_string());
    let blank = |place: &(String, String)| Stop { place: place.clone(), ..Default::default() };
    TRAIL.with(|t| {
        let mut t = t.borrow_mut();
        let settled = visits.get(at) == Some(&here);
        if t.stops.is_empty() || (settled && t.stops.len() != visits.len()) {
            t.stops = if visits.is_empty() { vec![blank(&here)] } else { visits.iter().map(blank).collect() };
            t.at = at.min(t.stops.len() - 1);
        }
        let was = t.at;
        if t.stops[was].place == here {
            if settled {
                t.at = at;
            }
            return None;
        }
        if at != was && at < t.stops.len() {
            t.at = at;
            let stop = t.stops[at].clone();
            if stop.place == here {
                return Some(stop).filter(|x| x.seen);
            }
            t.stops[at] = blank(&here);
            return None;
        }
        t.stops.truncate(was + 1);
        t.stops.push(blank(&here));
        if t.stops.len() > ctx["settings"]["nav"]["max"].as_u64().unwrap_or(200).max(2) as usize {
            t.stops.remove(0);
        }
        t.at = t.stops.len() - 1;
        None
    })
}

/** Remembers what shows at the current stop, for when he comes back to it. */
fn note_stop(chat: &str, row: &str, ctx: &Value) {
    if s(&ctx["selected"]["chat"], "id") != chat {
        return;
    }
    TRAIL.with(|t| {
        let mut t = t.borrow_mut();
        let at = t.at;
        if let Some(stop) = t.stops.get_mut(at) {
            (stop.seen, stop.row, stop.log) = (true, row.to_string(), s(&ctx["state"]["quest_view"], chat).to_string());
        }
    });
}

/** Scrolls the list to a quest's row when it's out of view. One under another tab or in a folded group stays there. */
fn reveal(row: &str, mains: &[&Value], sides: &[&Value], ctx: &Value) {
    if ctx["app"]["drag"]["kind"] == "quest" || ctx["state"]["sidebar_open"] == false {
        return;
    }
    let mut at = 0;
    for (group, quests) in [("main", mains), ("side", sides)] {
        if quests.is_empty() {
            continue;
        }
        at += 1;
        if ctx["state"]["quest_collapsed"][group] == true {
            continue;
        }
        if let Some(i) = quests.iter().position(|q| s(q, "id") == row) {
            ab::run(json!({ "do": "ui.scroll", "id": "quest-list", "row": at + i }));
            return;
        }
        at += quests.len();
    }
}

fn default_repo(ctx: &Value) -> String {
    ctx["settings"]["worktree"]["default_repo"].as_str().or(ctx["app"]["default_repo"].as_str()).unwrap_or("").to_string()
}

fn default_host(ctx: &Value) -> String {
    ctx["settings"]["worktree"]["default_host"].as_str().or(ctx["app"]["default_host"].as_str()).unwrap_or("box").to_string()
}

/** What the branches of new quests start with (`quest_journal.branch_prefix`, as "me/"); quest names leave it out. */
fn branch_prefix(ctx: &Value) -> &str {
    ctx["settings"]["quest_journal"]["branch_prefix"].as_str().unwrap_or("")
}

/** `quest_journal.known`: the words in a branch that settle which quest it's in when its links point at several. */
fn known(ctx: &Value) -> &[Value] {
    ctx["settings"]["quest_journal"]["known"].as_array().map(Vec::as_slice).unwrap_or(&[])
}

/** A new worktree for a sub-quest, moved into the quest's section, with a chat started in it. */
fn start_sub(section: &str, quest: &str, name: &str, repo: &str, host: &str, prefix: &str) {
    let leaf = format!("{}-{}", slug(quest), slug(name)).trim_matches('-').chars().take(48).collect::<String>();
    ab::run(json!({ "do": "worktree.new", "repo": repo, "host": host, "branch": format!("{prefix}{leaf}"), "name": leaf, "select": false,
        "then": [
            { "do": "section.assign", "path": "{{ .path }}", "section": section },
            { "do": "chat.new", "dir": "{{ .path }}", "name": name },
        ] }));
}

/** A sub-quest asked for on a quest that had no section yet starts once that section shows up. A loose
worktree or chat is a new quest from then on, so what you set on the old one moves to it. */
fn run_pending_sub(ctx: &Value) {
    let p = &ctx["state"]["quest_pending_sub"];
    let (name, from) = (s(p, "quest"), s(p, "from"));
    if name.is_empty() {
        return;
    }
    let Some(sec) = ctx["sections"].as_array().and_then(|a| a.iter().find(|x| s(x, "name").eq_ignore_ascii_case(name))) else { return };
    let key = format!("{name}/{}", s(p, "sub"));
    if SUB_STARTED.with(|v| v.borrow().contains(&key)) {
        return;
    }
    SUB_STARTED.with(|v| v.borrow_mut().push(key));
    if !from.is_empty() {
        let to = format!("section:{}", s(sec, "id"));
        for key in ["quest_tracked", "quest_order"] {
            let v = ids(&ctx["state"][key]);
            if v.iter().any(|x| x == from) {
                ab::set(key, v.iter().map(|x| if x == from { to.clone() } else { x.clone() }).collect::<Vec<_>>());
            }
        }
        for (key, value) in [("quest_kind", ctx["state"]["quest_kind"][from].clone()), ("quest_main", p["main_chat"].clone())] {
            if value.as_str().is_some_and(|x| !x.is_empty()) {
                let mut m = ctx["state"][key].as_object().cloned().unwrap_or_default();
                m.insert(to.clone(), value);
                ab::set(key, Value::Object(m));
            }
        }
        if s(&ctx["state"], "questlog_open") == from {
            ab::set("questlog_open", to);
        }
    }
    start_sub(s(sec, "id"), name, s(p, "sub"), s(p, "repo"), s(p, "host"), branch_prefix(ctx));
    ab::set("quest_pending_sub", Value::Null);
}

fn feature_section(fid: &str, ctx: &Value) -> Option<String> {
    let f = ctx["factory"]["features"].as_array()?.iter().find(|f| s(f, "id") == fid)?.clone();
    ctx["sections"].as_array()?.iter()
        .find(|x| s(x, "id") == s(&f, "section_id") || s(x, "name").eq_ignore_ascii_case(s(&f, "name")))
        .map(|x| s(x, "id").to_string())
}

fn publish(ctx: &Value) {
    publish_for(ctx, None);
}

/** Publishes the quest book. `next` is the chat an action is about to show, so its quest is highlighted at once. */
fn publish_for(ctx: &Value, next: Option<&str>) {
    publish_at(ctx, next, next.is_none().then(|| arrive(ctx)).flatten());
}

fn publish_at(ctx: &Value, next: Option<&str>, back: Option<Stop>) {
    let now;
    let ctx = match back {
        Some(stop) => {
            set_view(&stop.place.1, Some(stop.log.as_str()).filter(|q| !q.is_empty()), ctx);
            ab::set("questlog_open", stop.row);
            now = ab::context();
            &now
        }
        None => ctx,
    };
    let state = &ctx["state"];
    let tracked = ids(&state["quest_tracked"]);
    let branches = state["quest_branches"].clone();
    let features = ctx["factory"]["features"].as_array().cloned().unwrap_or_default();
    let legs = ctx["factory"]["legs"].as_array().cloned().unwrap_or_default();
    let need_legs: Vec<String> = ctx["factory"]["needs"]
        .as_array()
        .map(|a| a.iter().filter(|n| n["resolved_at"].is_null()).map(|n| s(n, "leg_id").to_string()).collect())
        .unwrap_or_default();
    let order = ids(&ctx["factory"]["feature_order"]);
    let dirs = chat_dirs(ctx);
    let cards: ab::serde_json::Map<String, Value> = features.iter().map(|f| (s(f, "id").to_string(), f["quest_card"].clone())).collect();
    let c = Ctx {
        dirs: &dirs,
        main_chats: &state["quest_main"],
        need_legs: &need_legs,
        tracked: &tracked,
        kinds: &state["quest_kind"],
        cards: &Value::Object(cards),
        now: ctx["now"].as_f64().unwrap_or(0.0),
    };
    let mut feature_extra: std::collections::HashMap<String, Vec<Value>> = Default::default();
    let mut others: Vec<Value> = vec![];
    let folded = work_quests(ctx, &c, &branches, &mut others, &mut feature_extra);

    let mut sorted = features.clone();
    sorted.sort_by_key(|f| order.iter().position(|o| o == s(f, "id")).unwrap_or(usize::MAX));
    let mut quests: Vec<Value> = Vec::new();
    for f in &sorted {
        let fid = s(f, "id");
        let is_branched = |l: &Value| branches[s(l, "id")].as_str() == Some(fid);
        let own: Vec<&Value> = legs.iter().filter(|l| s(l, "feature_id") == fid && !is_branched(l)).collect();
        let extra = feature_extra.remove(fid).unwrap_or_default();
        let (bx, ex): (Vec<Value>, Vec<Value>) = extra.into_iter().partition(|o| branches[s(o, "id")].as_str() == Some(fid));
        quests.push(quest(fid, s(f, "name"), fid, &own, &c, None, &ex, json!({}), Some(f)));
        for l in legs.iter().filter(|l| s(l, "feature_id") == fid && is_branched(l)) {
            let qid = format!("branch:{}", s(l, "id"));
            quests.push(quest(&qid, &cap(s(l, "title")), fid, &[l], &c, Some(s(f, "name")), &[], json!({}), None));
        }
        for o in bx {
            let qid = format!("branch:{}", s(&o, "id"));
            let ov = json!({ "kind": "side", "source": "worktree", "main_chat": s(&o, "chat"), "main_dir": s(&o, "path") });
            quests.push(quest(&qid, s(&o, "title"), fid, &[], &c, Some(s(f, "name")), &[o.clone()], ov, None));
        }
    }
    quests.extend(others);
    let pending = ids(&state["quest_pending_track"]);
    if !pending.is_empty() {
        let mut t = tracked.clone();
        let mut left = pending.clone();
        for q in quests.iter_mut() {
            if let Some(i) = left.iter().position(|n| n.eq_ignore_ascii_case(s(q, "raw_name"))) {
                left.remove(i);
                t.push(s(q, "id").to_string());
                q["tracked"] = json!(true);
            }
        }
        if left.len() != pending.len() {
            ab::set("quest_tracked", t);
            ab::set("quest_pending_track", left);
        }
    }
    run_pending_sub(ctx);
    SRC.with(|m| {
        *m.borrow_mut() = quests.iter().map(|q| (s(q, "id").to_string(), source_of(q, ctx))).collect();
    });
    let local = ids(&state["quest_order"]);
    if !local.is_empty() {
        quests.sort_by_key(|q| local.iter().position(|o| o == s(q, "id")).unwrap_or(usize::MAX));
    }
    ORDER.with(|o| *o.borrow_mut() = quests.iter().filter(|q| is_quest(q)).map(|q| (s(q, "id").to_string(), format!("{}/{}", tab_of(q), q["is_main"]))).collect());

    let tab = match s(state, "questlog_tab") {
        t @ ("tracking" | "untracked" | "completed") => t,
        _ if quests.iter().any(|q| is_quest(q) && tab_of(q) == "tracking") => "tracking",
        _ => "untracked",
    };
    let (mains, sides): (Vec<&Value>, Vec<&Value>) = quests.iter().filter(|q| is_quest(q) && tab_of(q) == tab).partition(|q| q["is_main"].as_bool() == Some(true));
    let views = &state["quest_view"];
    let links = links(&quests, &legs, &folded, ctx);
    let (of, strips) = strips(&quests, &links, ctx);
    let chat = next.unwrap_or_else(|| shown_chat(ctx));
    let row = row_of(chat, &of, &links, &quests, s(state, "questlog_open"), s(views, chat), ctx);
    if s(state, "questlog_open") != row {
        ab::set("questlog_open", row.as_str());
    }
    let current = quests.iter().find(|q| !row.is_empty() && s(q, "id") == row);
    let moved = SHOWN.with(|m| m.borrow_mut().replace((chat.to_string(), row.clone()))).is_some_and(|was| was.1 != row);
    if moved {
        reveal(&row, &mains, &sides, ctx);
    }
    note_stop(chat, &row, ctx);
    let mut pages = json!({});
    let mut showing: Vec<String> = views.as_object().into_iter().flat_map(|m| m.values()).filter_map(Value::as_str).map(str::to_string).collect();
    for q in quests.iter().filter(|q| s(state, "quest_view_next") == s(q, "id")) {
        let id = s(q, "id");
        let Some(chat) = SRC.with(|m| m.borrow().get(id).and_then(|src| quest_chat(id, src, ctx))) else { continue };
        set_view(&chat, Some(id), ctx);
        ab::set("quest_view_next", Value::Null);
        showing.push(id.to_string());
    }
    for q in quests.iter().filter(|q| showing.iter().any(|id| id == s(q, "id"))) {
        pages[s(q, "id")] = q.clone();
    }
    ab::data(
        "questlog",
        json!({
            "has_data": !quests.is_empty(),
            "tab": tab,
            "mains": mains,
            "sides": sides,
            "empty": mains.is_empty() && sides.is_empty(),
            "empty_text": match tab {
                "tracking" => "Nothing tracked. Right-click a quest and choose Track.",
                "completed" => "No completed quests yet.",
                _ => "Every open quest is tracked.",
            },
            "quest": current,
            "is_open": current.is_some(),
            "of": of,
            "strips": strips,
            "targets": quests.iter().filter(|q| is_quest(q) && q["completed"].as_bool() != Some(true) && q["virtual"].as_bool() != Some(true)).map(|q| json!({ "id": q["id"], "name": q["name"] })).collect::<Vec<_>>(),
            "pages": pages,
        }),
    );
}

thread_local! {
    /** Every quest's id in order, each with the list it shows in (its tab, and main story or sidequests). */
    static ORDER: std::cell::RefCell<Vec<(String, String)>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn toggle_in(key: &str, id: &str, ctx: &Value) {
    let mut v = ids(&ctx["state"][key]);
    if let Some(i) = v.iter().position(|x| x == id) {
        v.remove(i);
    } else {
        v.push(id.to_string());
    }
    ab::set(key, v);
}

fn main_feature(id: &str, ctx: &Value) -> String {
    match id.strip_prefix("branch:") {
        Some(leg) => ctx["factory"]["legs"].as_array().and_then(|a| a.iter().find(|l| s(l, "id") == leg)).map(|l| s(l, "feature_id").to_string()).unwrap_or_default(),
        None => id.to_string(),
    }
}

fn init() {
    ab::on("start", |_, ctx| {
        ab::patch(json!({ "id": "theme", "set": ctx["settings"]["quest_journal"]["theme"] }));
        publish(&ctx);
    });
    ab::on("model", |_, ctx| publish(&ctx));
    // Back and forward, the palette, History, notifications, shortcuts, a closed tab: whatever changes the chat.
    ab::on("select", |_, ctx| {
        let back = arrive(&ctx);
        // In tiles, its tile is only now coming forward.
        let chat = Some(s(&ctx["selected"]["chat"], "id")).filter(|c| !c.is_empty()).unwrap_or_else(|| shown_chat(&ctx));
        // The action that opened it already published it, unless its tab was closed until now.
        let log = &ctx["data"]["questlog"];
        let tabs = &log["strips"][s(&log["of"], chat)]["tabs"];
        let listed = tabs.as_array().is_none_or(|a| a.iter().any(|c| s(c, "id") == chat && c["open"] == true));
        let row = SHOWN.with(|m| m.borrow().as_ref().filter(|was| was.0 == chat && !chat.is_empty()).map(|was| was.1.clone()));
        match row.filter(|_| back.is_none() && listed) {
            Some(row) => note_stop(chat, &row, &ctx),
            None => publish_at(&ctx, Some(chat), back),
        }
    });
    // A tile, a tile tab, or going between tiles and one chat (tiles.rs). Its `select` follows when the chat changes too.
    ab::on("tiles.shown", |_, ctx| {
        if SHOWN.with(|m| m.borrow().as_ref().map(|was| was.0 != shown_chat(&ctx)).unwrap_or(true)) {
            publish(&ctx);
        }
    });
    ab::action("questlog.tab", |args, _| {
        if let Some(t) = args["tab"].as_str() {
            ab::set("questlog_tab", t);
        }
        publish(&ab::context());
    });
    // Goes to the quest's main chat, in its own tile when tiles are on. `log` true shows its quest log there,
    // false its chat. Without it the chat shows, unless that pane is already on screen, which keeps what it shows.
    ab::action("questlog.open", |args, ctx| {
        let id = args["id"].as_str().unwrap_or("").to_string();
        let log = args["log"].as_bool() == Some(true);
        let keep = args["log"].is_null();
        ab::set("questlog_open", id.as_str());
        let src = SRC.with(|m| m.borrow().get(&id).cloned()).unwrap_or(Value::Null);
        // A pane already on one of this quest's chats is the quest's pane, whichever of its tabs it shows.
        let quest = if s(&src, "source") == "feature" { main_feature(&id, &ctx) } else { id.clone() };
        let pane = if tiles_on(&ctx) {
            quest_tile(&quest, &ctx).map(|t| t.1)
        } else {
            Some(s(&ctx["selected"]["chat"], "id").to_string()).filter(|c| ctx["data"]["questlog"]["of"][c].as_str() == Some(quest.as_str()))
        };
        if let Some(chat) = &pane {
            if log {
                set_view(chat, Some(&id), &ctx);
            } else if !keep || !on_screen(chat, &ctx) {
                set_view(chat, None, &ctx);
            }
            if tiles_on(&ctx) {
                ab::run(json!({ "do": "tiles.open", "chat": chat }));
            }
            publish_for(&ab::context(), Some(chat));
            return;
        }
        let chat = quest_chat(&id, &src, &ctx);
        let feature = s(&src, "source") == "feature";
        let fid = main_feature(&id, &ctx);
        let name = if feature {
            ctx["factory"]["features"].as_array().and_then(|a| a.iter().find(|f| s(f, "id") == fid)).map(|f| s(f, "name").to_string()).unwrap_or_default()
        } else {
            s(&src, "name").to_string()
        };
        if let Some(chat) = &chat {
            if log {
                set_view(chat, Some(&id), &ctx);
            } else if !keep || !on_screen(chat, &ctx) {
                set_view(chat, None, &ctx);
            }
            if feature {
                ab::run(json!({ "do": "factory.open_main", "feature": fid, "name": name }));
            } else {
                ab::run(json!([{ "do": "chat.open", "chat": chat }, { "do": "chat.show", "chat": chat }]));
            }
            // Its tile was closed while it stayed the selected chat, so going to it alone would change nothing.
            if tiles_on(&ctx) && s(&ctx["selected"]["chat"], "id") == chat {
                ab::run(json!({ "do": "tiles.open", "chat": chat }));
            }
        } else {
            let start = if feature {
                json!({ "do": "factory.open_main", "feature": fid, "name": name })
            } else {
                json!({ "do": "chat.new", "dir": s(&src, "main_dir"), "name": format!("Main · {name}") })
            };
            if feature || !s(&src, "main_dir").is_empty() {
                let next = if log { json!(id) } else { Value::Null };
                ab::run(json!({ "do": "confirm", "title": "Start a chat for this quest?", "text": "It doesn't have a main chat yet.", "confirm": "Start a chat", "cancel": "Not now",
                    "then": [{ "do": "state.set", "key": "quest_view_next", "value": next }, start] }));
            }
        }
        publish_for(&ab::context(), chat.as_deref());
    });
    // A new chat in the quest, where its main chat works. `quest:` puts it in the quest without making it a main chat.
    ab::action("questlog.new_chat", |args, ctx| {
        let quest = s(&args, "quest").to_string();
        let src = SRC.with(|m| m.borrow().get(&quest).cloned()).unwrap_or(Value::Null);
        let main = quest_chat(&quest, &src, &ctx);
        let dir = main.and_then(|id| ctx["chats"].as_array()?.iter().find(|c| s(c, "id") == id).map(|c| s(c, "dir").to_string())).filter(|d| !d.is_empty());
        let dir = dir.unwrap_or_else(|| s(&src, "main_dir").to_string());
        if dir.is_empty() {
            return;
        }
        let tile = s(&args, "tile");
        let mut req = json!({ "do": if tile.is_empty() { "chat.new" } else { "tiles.new_chat_in_tile" }, "dir": dir, "scope": format!("quest:{quest}") });
        for (key, v) in [("id", tile), ("agent", s(&args, "agent")), ("model", s(&args, "model"))] {
            if !v.is_empty() {
                req[key] = json!(v);
            }
        }
        ab::run(req);
    });
    // Puts a chat in a quest, or with no `quest` back where its own worktree or scope has it.
    ab::action("questlog.move_chat", |args, ctx| {
        let chat = args["chat"].as_str().or(args["dragged"].as_str()).unwrap_or("");
        let quest = s(&args, "quest");
        let Some(c) = ctx["chats"].as_array().and_then(|a| a.iter().find(|c| s(c, "id") == chat)) else { return };
        let strips = &ctx["data"]["questlog"]["strips"];
        let of = s(&ctx["data"]["questlog"]["of"], chat);
        if of == "*" || s(&strips[of], "main") == chat || of == quest {
            return;
        }
        let rest: Vec<&str> = s(c, "scope").split(',').map(str::trim).filter(|p| !p.is_empty() && !p.starts_with("quest:") && (quest.is_empty() || !p.starts_with("feature:"))).collect();
        let scope = if quest.is_empty() { rest.join(",") } else { [format!("quest:{quest}")].into_iter().chain(rest.iter().map(|p| p.to_string())).collect::<Vec<_>>().join(",") };
        ab::run(json!({ "do": "chat.set_scope", "chat": chat, "scope": scope }));
    });
    // Closes a chat as its tab does anywhere (`chat.close`). With one chat showing, the quest's next tab takes its
    // place, not whichever chat is next in the closed one's worktree, which may be another quest's.
    ab::action("questlog.close_tab", |args, ctx| {
        let chat = s(&args, "chat");
        let log = &ctx["data"]["questlog"];
        let tabs = log["strips"][s(&log["of"], chat)]["tabs"].as_array().cloned().unwrap_or_default();
        let open: Vec<&str> = tabs.iter().filter(|c| c["open"].as_bool() == Some(true) || s(c, "id") == chat).map(|c| s(c, "id")).collect();
        let next = open.iter().position(|c| *c == chat).and_then(|i| open.get(i + 1).or_else(|| i.checked_sub(1).and_then(|p| open.get(p))));
        // A tile moves on to the quest's next chat first: closing the chat it shows would open the worktree's next one
        // in a tile of its own.
        let tiles: Vec<&Value> = ctx["state"]["tiles"].as_array().into_iter().flatten().filter(|_| tiles_on(&ctx)).collect();
        if let Some(tile) = tiles.iter().find(|t| s(t, "chat") == chat) {
            let free = |c: &&&str| **c != chat && !tiles.iter().any(|t| s(t, "chat") == **c);
            let at = open.iter().position(|c| *c == chat).unwrap_or(0);
            if let Some(next) = open[at..].iter().find(free).or_else(|| open[..at].iter().rev().find(free)) {
                ab::run(json!({ "do": "tiles.switch_chat", "id": tile["id"], "chat": next }));
            }
        }
        ab::run(json!({ "do": "chat.close", "chat": chat }));
        if let Some(next) = next.filter(|_| !tiles_on(&ctx) && s(&ctx["selected"]["chat"], "id") == chat) {
            ab::run(json!({ "do": "chat.show", "chat": next }));
        }
    });
    // A tab dragged beside another in its quest. The main chat stays first.
    ab::action("questlog.move_tab", |args, ctx| {
        let (chat, target) = (args["dragged"].as_str().unwrap_or(""), s(&args, "target"));
        let of = &ctx["data"]["questlog"]["of"];
        let quest = s(of, target);
        if chat.is_empty() || chat == target || s(of, chat) != quest {
            return;
        }
        let mut order = ctx["state"]["quest_tabs"].as_object().cloned().unwrap_or_default();
        let mut tabs = order.get(quest).map(ids).unwrap_or_default();
        tabs.retain(|c| c != chat);
        let at = tabs.iter().position(|c| c == target).map(|i| i + usize::from(s(&args, "zone") == "after")).unwrap_or(tabs.len());
        tabs.insert(at, chat.to_string());
        order.insert(quest.to_string(), json!(tabs));
        ab::set("quest_tabs", Value::Object(order));
        publish(&ab::context());
    });
    // The toggle in a quest's pane: its chat, or its log in the same place.
    ab::action("questlog.view", |args, ctx| {
        let chat = s(&args, "chat");
        if chat.is_empty() {
            return;
        }
        let quest = s(&args, "quest");
        set_view(chat, Some(quest).filter(|q| !q.is_empty()), &ctx);
        publish(&ab::context());
        ab::run(if quest.is_empty() { json!({ "do": "focus", "area": "composer", "chat": chat }) } else { json!({ "do": "focus", "area": "none" }) });
    });
    ab::action("questlog.track", |args, ctx| {
        let Some(id) = args["id"].as_str().or_else(|| args["dragged"].as_str()) else { return };
        match args["set"].as_bool() {
            Some(want) => {
                let mut v = ids(&ctx["state"]["quest_tracked"]);
                v.retain(|x| x != id);
                if want {
                    v.push(id.to_string());
                }
                ab::set("quest_tracked", v);
            }
            None => toggle_in("quest_tracked", id, &ctx),
        }
        publish(&ab::context());
    });
    ab::action("questlog.kind", |args, ctx| {
        let Some(id) = args["id"].as_str() else { return };
        let mut kinds = ctx["state"]["quest_kind"].as_object().cloned().unwrap_or_default();
        let is_main = SRC.with(|m| m.borrow().get(id).is_some_and(|q| q["is_main"].as_bool() == Some(true)));
        let want = args["kind"].as_str().unwrap_or(if is_main { "side" } else { "main" });
        kinds.insert(id.to_string(), json!(want));
        ab::set("quest_kind", Value::Object(kinds));
        publish(&ab::context());
    });
    // Branches an objective (leg) into its own quest; `merge` puts it back.
    ab::action("questlog.branch", |args, ctx| {
        let Some(leg) = args["leg"].as_str() else { return };
        let mut br = ctx["state"]["quest_branches"].as_object().cloned().unwrap_or_default();
        if args["merge"].as_bool() == Some(true) {
            br.remove(leg);
            ab::set("questlog_open", args["parent"].as_str().unwrap_or(""));
        } else {
            let parent = args["parent"].as_str().filter(|p| !p.is_empty()).map(str::to_string).unwrap_or_else(|| main_feature(&format!("branch:{leg}"), &ctx));
            br.insert(leg.to_string(), json!(parent));
            let qid = format!("branch:{leg}");
            let mut t = ids(&ctx["state"]["quest_tracked"]);
            if !t.contains(&qid) && t.contains(&parent) {
                t.push(qid.clone());
                ab::set("quest_tracked", t);
            }
            ab::set("questlog_open", qid.as_str());
        }
        ab::set("quest_branches", Value::Object(br));
        publish(&ab::context());
    });
    // The order stays in this app's state: the factory's own order also drives the quest rail.
    ab::action("questlog.move", |args, _| {
        let Some(id) = args["dragged"].as_str().or_else(|| args["id"].as_str()).map(str::to_string) else { return };
        let mut order = ORDER.with(|o| o.borrow().clone());
        let Some(from) = order.iter().position(|x| x.0 == id) else { return };
        let moved = order.remove(from);
        let at = if let Some(target) = args["target"].as_str() {
            order.iter().position(|x| x.0 == target).map(|i| i + (args["zone"].as_str() == Some("after")) as usize)
        } else if args["delta"].as_i64().unwrap_or(0) < 0 {
            // Past the row above it in its own list: the ones between are in lists that aren't showing.
            order[..from].iter().rposition(|x| x.1 == moved.1)
        } else {
            order[from..].iter().position(|x| x.1 == moved.1).map(|i| from + i + 1)
        };
        let Some(at) = at else { return };
        order.insert(at, moved);
        ab::set("quest_order", order.into_iter().map(|x| x.0).collect::<Vec<_>>());
        publish(&ab::context());
    });
    // A sub-quest's chat; a worktree without one gets one, and a part being built shows its worktree.
    ab::action("questlog.open_sub", |args, _| {
        let (chat, path) = (s(&args, "chat"), s(&args, "path"));
        if !chat.is_empty() {
            ab::run(json!([{ "do": "chat.open", "chat": chat }, { "do": "chat.show", "chat": chat }]));
        } else if path.is_empty() {
            return;
        } else if s(&args, "sub") == "worktree" {
            ab::run(json!({ "do": "chat.new", "dir": path, "name": s(&args, "title") }));
        } else {
            ab::run(json!({ "do": "select", "worktree": path }));
        }
    });
    // New quest: a section with that name, a worktree in it, and its main chat; it starts out tracked.
    ab::action("questlog.new", |args, ctx| {
        let name = args["name"].as_str().unwrap_or("").trim().to_string();
        let leaf = slug(&name);
        if leaf.is_empty() {
            ab::notify("A quest needs a name with letters or numbers.");
            return;
        }
        let repo = args["repo"].as_str().map(str::trim).filter(|r| !r.is_empty()).map(str::to_string).unwrap_or_else(|| default_repo(&ctx));
        ab::run(json!({ "do": "worktree.new", "repo": repo, "host": default_host(&ctx), "branch": format!("{}{leaf}", branch_prefix(&ctx)), "name": leaf, "select": false,
            "then": [
                { "do": "section.new", "name": name, "assign": "{{ .path }}" },
                { "do": "chat.new", "dir": "{{ .path }}", "name": format!("Main · {name}") },
            ] }));
        let mut p = ids(&ctx["state"]["quest_pending_track"]);
        p.push(name);
        ab::set("quest_pending_track", p);
        ab::set("questlog_tab", "tracking");
        publish(&ab::context());
    });
    ab::action("questlog.add_sub", |args, ctx| {
        let target = s(&ctx["state"], "quest_add_target").to_string();
        let id = args["id"].as_str().unwrap_or(&target);
        let name = s(&args, "name").trim();
        let Some(src) = SRC.with(|m| m.borrow().get(id).cloned()) else { return };
        if slug(name).is_empty() {
            ab::notify("A sub-quest needs a name with letters or numbers.");
            return;
        }
        let (repo, host, quest) = (s(&src, "repo"), s(&src, "host"), s(&src, "name"));
        let feature = s(&src, "source") == "feature";
        let section = if feature { feature_section(id, &ctx) } else { id.strip_prefix("section:").map(str::to_string) };
        if let Some(sec) = section {
            start_sub(&sec, quest, name, repo, host, branch_prefix(&ctx));
            return;
        }
        let mut new = json!({ "do": "section.new", "name": quest, "host": host });
        match s(&src, "source") {
            "worktree" => new["assign"] = src["main_dir"].clone(),
            "chat" => {
                let mut m = ctx["state"]["quest_member_of"].as_object().cloned().unwrap_or_default();
                m.insert(id.to_string(), json!(quest));
                ab::set("quest_member_of", Value::Object(m));
            }
            _ => {}
        }
        ab::set("quest_pending_sub", json!({ "quest": quest, "sub": name, "repo": repo, "host": host,
            "from": if feature { "" } else { id }, "main_chat": src["main_chat"] }));
        ab::run(new);
    });
}
