/* Tactical Quest Rail script for a.box (locked Mockup K-v2).
Consumes live `.factory` state pushed by `agent-boxd` (zero UI polling):
- 3-level drill-down (`All > Feature > Leg`) with live `select` focus-following
- Distinct Section/Feature aggregate status vs Worktree/Leg pipeline status
- Live 1s elapsed phase clocks computed locally from `phase_since` and `.now`
- Kinetic 3-bar active-worker pulse and 2-stage impact frames on phase transitions, resolutions, and loads
*/

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

struct UiState {
    level: String, // "overall" | "feature" | "leg"
    tab: String,   // "active" | "completed"
    active_feature: String,
    active_leg: String,
    open: bool,
    orch_open: bool,
    leg_details_open: bool,
    collapsed_features: HashSet<String>,
    collapsed_legs: HashSet<String>,
    skip_next_follow: bool,
    hovered_leg: Option<String>,
    last_selected_wt: String,
    last_selected_chat: String,
    // Track previous phases to automatically fire 2-stage impact frames on live transitions!
    prev_phases: HashMap<String, (String, u64)>, // leg_id -> (phase, scenarios_done)
    beat: u8,
    tick_offset: f64, // seconds elapsed since last ctx.now snapshot
    last_ctx_now: f64,
    impact_leg: Option<String>,
    impact_stage: u8, // 0 none, 1 flash, 2 settle
    impact_label: String,
    impact_global: u8,
    impact_global_label: String,
    refreshing: bool,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            level: "feature".into(),
            tab: "active".into(),
            active_feature: String::new(),
            active_leg: String::new(),
            open: true,
            orch_open: false,
            leg_details_open: false,
            collapsed_features: HashSet::new(),
            collapsed_legs: HashSet::new(),
            skip_next_follow: false,
            hovered_leg: None,
            last_selected_wt: String::new(),
            last_selected_chat: String::new(),
            prev_phases: HashMap::new(),
            beat: 0,
            tick_offset: 0.0,
            last_ctx_now: 0.0,
            impact_leg: None,
            impact_stage: 0,
            impact_label: String::new(),
            impact_global: 0,
            impact_global_label: String::new(),
            refreshing: false,
        }
    }
}

thread_local! {
    static UI: RefCell<UiState> = RefCell::new(UiState::default());
}

fn fmt_clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s < 3600 {
        format!("{}:{:02}", s / 60, s % 60)
    } else {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    }
}

fn tone_color(tone: &str) -> &'static str {
    match tone {
        "needs" => "@warning",
        "working" => "@accent",
        "done" => "@success",
        "error" => "@danger",
        _ => "@text_muted",
    }
}

fn tone_tint(tone: &str) -> &'static str {
    match tone {
        "needs" => "#e5a94e1c",
        "working" => "#6b9eff16",
        "done" => "#5ec28b18",
        "error" => "#e06c6c1c",
        _ => "#ffffff08",
    }
}

fn trigger_leg_impact(leg_id: String, label: String) {
    // 3-beat choreography: 55ms GPUI motion hitstop -> high-contrast flash frame -> tinted settle frame.
    ab::run(json!({ "do": "ui.hitstop", "ms": 55 }));
    UI.with(|c| {
        let mut st = c.borrow_mut();
        st.impact_leg = Some(leg_id.clone());
        st.impact_stage = 1;
        st.impact_label = label;
    });
    publish(&ab::context());
    let l2 = leg_id.clone();
    ab::after(165, move || {
        UI.with(|c| {
            let mut st = c.borrow_mut();
            if st.impact_leg.as_deref() == Some(l2.as_str()) {
                st.impact_stage = 2;
            }
        });
        publish(&ab::context());
    });
    ab::after(780, move || {
        UI.with(|c| {
            let mut st = c.borrow_mut();
            if st.impact_leg.as_deref() == Some(leg_id.as_str()) {
                st.impact_leg = None;
                st.impact_stage = 0;
                st.impact_label.clear();
            }
        });
        publish(&ab::context());
    });
}

fn trigger_global_impact(label: String) {
    ab::run(json!({ "do": "ui.hitstop", "ms": 55 }));
    UI.with(|c| {
        let mut st = c.borrow_mut();
        st.impact_global = 1;
        st.impact_global_label = label;
    });
    publish(&ab::context());
    ab::after(170, || {
        UI.with(|c| c.borrow_mut().impact_global = 2);
        publish(&ab::context());
    });
    ab::after(900, || {
        UI.with(|c| {
            let mut st = c.borrow_mut();
            st.impact_global = 0;
            st.impact_global_label.clear();
        });
        publish(&ab::context());
    });
}

fn detect_transitions(ctx: &Value) {
    let legs = match ctx["factory"]["legs"].as_array() {
        Some(a) => a,
        None => return,
    };
    let mut impacts: Vec<(String, String)> = vec![];
    UI.with(|c| {
        let mut st = c.borrow_mut();
        let initial = st.prev_phases.is_empty();
        for l in legs {
            let id = l["id"].as_str().unwrap_or("").to_string();
            let phase = l["phase"].as_str().unwrap_or("").to_string();
            let label = l["phase_label"].as_str().unwrap_or(&phase).to_string();
            let sc_done = l["scenarios_done"].as_u64().unwrap_or(0);
            let sc_tot = l["scenarios_total"].as_u64().unwrap_or(0);
            if id.is_empty() {
                continue;
            }
            if let Some((old_phase, old_sc)) = st.prev_phases.get(&id) {
                if *old_phase != phase && !initial {
                    let stamp = match phase.as_str() {
                        "ready_to_merge" => "READY TO SHIP".into(),
                        "done" => "SHIPPED".into(),
                        _ => format!("-> {}", label.to_uppercase()),
                    };
                    impacts.push((id.clone(), stamp));
                } else if sc_done > *old_sc && sc_tot > 0 && !initial {
                    impacts.push((id.clone(), format!("SCENARIO {sc_done}/{sc_tot}")));
                }
            }
            st.prev_phases.insert(id, (phase, sc_done));
        }
    });
    if let Some((leg_id, stamp)) = impacts.into_iter().last() {
        trigger_leg_impact(leg_id, stamp);
    }
}

fn follow_selection(ctx: &Value) {
    let wt_path = ctx["selected"]["worktree"]["path"].as_str().unwrap_or("").to_string();
    let wt_branch = ctx["selected"]["worktree"]["branch"].as_str().unwrap_or("").to_string();
    let wt_sec_id = ctx["selected"]["worktree"]["section"]["id"].as_str().unwrap_or("").to_string();
    let chat_id = ctx["selected"]["chat"]["id"].as_str().unwrap_or("").to_string();
    let chat_scope = ctx["selected"]["chat"]["scope"].as_str().unwrap_or("").to_string();

    let features = ctx["factory"]["features"].as_array();
    let legs = ctx["factory"]["legs"].as_array();

    UI.with(|c| {
        let mut st = c.borrow_mut();
        if st.skip_next_follow {
            st.skip_next_follow = false;
            st.last_selected_wt = wt_path.clone();
            st.last_selected_chat = chat_id.clone();
            return;
        }
        if st.last_selected_wt == wt_path && st.last_selected_chat == chat_id {
            return;
        }
        st.last_selected_wt = wt_path.clone();
        st.last_selected_chat = chat_id.clone();

        // 1. Explicit chat scope (`*`, `feature:<id>`, `leg:<id>`) wins first.
        if chat_scope == "*" {
            st.level = "overall".into();
            return;
        }
        if let Some(fid) = chat_scope.strip_prefix("feature:") {
            st.active_feature = fid.to_string();
            st.level = "feature".into();
            return;
        }
        if let Some(lid) = chat_scope.strip_prefix("leg:") {
            if let Some(l) = legs.and_then(|arr| arr.iter().find(|x| x["id"].as_str() == Some(lid))) {
                st.active_feature = l["feature_id"].as_str().unwrap_or("").to_string();
                st.active_leg = lid.to_string();
                st.level = "leg".into();
                return;
            }
        }

        // 2. Match selected worktree path or branch to a tracked leg -> Level 2.
        if let Some(arr) = legs {
            if let Some(l) = arr.iter().find(|x| {
                (!wt_path.is_empty() && x["worktree_path"].as_str() == Some(wt_path.as_str()))
                    || (!wt_branch.is_empty() && x["branch"].as_str() == Some(wt_branch.as_str()))
            }) {
                st.active_feature = l["feature_id"].as_str().unwrap_or("").to_string();
                st.active_leg = l["id"].as_str().unwrap_or("").to_string();
                st.level = "leg".into();
                return;
            }
        }

        // 3. Match selected worktree's sidebar section (id or name) or branch slug to a tracked feature -> Level 1.
        let sec_match = if !wt_path.is_empty() {
            ctx["sections"].as_array().and_then(|secs| {
                secs.iter().find(|s| {
                    s["items"]
                        .as_array()
                        .is_some_and(|items| items.iter().any(|it| it["path"].as_str() == Some(wt_path.as_str())))
                })
            })
        } else {
            None
        };
        let sec_id = sec_match.and_then(|s| s["id"].as_str()).unwrap_or(wt_sec_id.as_str());
        let sec_name = sec_match.and_then(|s| s["name"].as_str()).unwrap_or("");
        if let Some(farr) = features {
            let found = farr.iter().find(|x| {
                (!sec_id.is_empty() && x["section_id"].as_str() == Some(sec_id))
                    || (!sec_name.is_empty()
                        && x["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(sec_name)))
                    || (!wt_branch.is_empty()
                        && x["slug"].as_str().is_some_and(|sl| !sl.is_empty() && wt_branch.contains(sl)))
            });
            if let Some(f) = found {
                st.active_feature = f["id"].as_str().unwrap_or("").to_string();
                st.level = "feature".into();
            }
        }
    });
}

fn publish(ctx: &Value) {
    let factory = &ctx["factory"];
    let ctx_now = ctx["now"].as_f64().unwrap_or(0.0);
    let empty_vec: Vec<Value> = vec![];
    let default_repo = ctx["settings"]["worktree"]["default_repo"].as_str().or(ctx["app"]["default_repo"].as_str()).unwrap_or("");
    let in_links = ctx["settings"]["daemon"]["factory"]["link_name"].as_str().map(|n| format!(" in {n}")).unwrap_or_default();
    let raw_features = factory["features"].as_array().unwrap_or(&empty_vec);
    let raw_legs = factory["legs"].as_array().unwrap_or(&empty_vec);
    let raw_needs = factory["needs"].as_array().unwrap_or(&empty_vec);

    let pending_reload = factory["pending_reload"].as_bool().unwrap_or(false);
    let pending_reload_note = factory["pending_reload_note"]
        .as_str()
        .unwrap_or("Self-healed changes ready to load")
        .to_string();
    let last_sync_at = factory["last_sync_at"].as_f64().unwrap_or(0.0);

    UI.with(|c| {
        let mut st = c.borrow_mut();
        if ctx_now > 0.0 && (ctx_now - st.last_ctx_now).abs() > 0.5 {
            st.last_ctx_now = ctx_now;
            st.tick_offset = 0.0;
        }
        let now = if st.last_ctx_now > 0.0 {
            st.last_ctx_now + st.tick_offset
        } else {
            ctx_now
        };

        // Ensure active_feature and active_leg point to real entries when present.
        if !raw_features.is_empty()
            && !raw_features.iter().any(|f| f["id"].as_str() == Some(st.active_feature.as_str()))
        {
            st.active_feature = raw_features[0]["id"].as_str().unwrap_or("").to_string();
        }
        if !raw_legs.is_empty() && !raw_legs.iter().any(|l| l["id"].as_str() == Some(st.active_leg.as_str())) {
            st.active_leg = raw_legs
                .iter()
                .find(|l| l["feature_id"].as_str() == Some(st.active_feature.as_str()))
                .or_else(|| raw_legs.first())
                .and_then(|l| l["id"].as_str())
                .unwrap_or("")
                .to_string();
        }

        let stage_defs = [
            (1u64, "Build", "code"),
            (2, "Verify", "orbit"),
            (3, "Review", "eye"),
            (4, "CI", "gitlab"),
            (5, "Decision", "bell"),
            (6, "Ready", "circle-check"),
            (7, "Shipped", "arrow-up"),
        ];

        let raw_chats = ctx["chats"].as_array().unwrap_or(&empty_vec);
        let selected_chat_id = ctx["selected"]["chat"]["id"].as_str().unwrap_or("");
        let find_main_chat_info = |want_scope: &str, orch_id: Option<&str>| -> Option<&Value> {
            let mut best: Option<&Value> = None;
            for ch in raw_chats {
                let cid = ch["id"].as_str().unwrap_or("");
                if orch_id == Some(cid) || ch["kind"].as_str() == Some("orchestrator") {
                    continue;
                }
                let sc = ch["scope"].as_str().unwrap_or("");
                if sc.split(',').any(|p| p.trim() == want_scope) {
                    let is_alive = ch["alive"].as_bool() == Some(true);
                    let best_alive = best.and_then(|b| b["alive"].as_bool()).unwrap_or(false);
                    if best.is_none() || (is_alive && !best_alive) {
                        best = Some(ch);
                    }
                }
            }
            best
        };
        let meta_chat = find_main_chat_info("*", None);
        let has_meta_chat = meta_chat.is_some();
        let meta_chat_alive = meta_chat.and_then(|c| c["alive"].as_bool()).unwrap_or(false);
        let meta_chat_state = meta_chat.and_then(|c| c["state"].as_str()).unwrap_or("");
        let meta_chat_selected = meta_chat.and_then(|c| c["id"].as_str()) == Some(selected_chat_id) && !selected_chat_id.is_empty();

        let feature_order: Vec<String> = factory["feature_order"]
            .as_array()
            .unwrap_or(&empty_vec)
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        let has_custom_order = !feature_order.is_empty();

        // Sort raw features first so both Quest Rail `features` and Sidebar `main_chats` share your priority order.
        let mut sorted_features: Vec<&Value> = raw_features.iter().collect();
        sorted_features.sort_by_key(|f| {
            let fid = f["id"].as_str().unwrap_or("");
            let pos = feature_order.iter().position(|x| x == fid);
            let needs = f["needs_count"].as_u64().unwrap_or(0);
            let active = f["active_count"].as_u64().unwrap_or(0);
            let total = f["total_count"].as_u64().unwrap_or(0);
            let rank = if needs > 0 {
                0u8
            } else if active > 0 {
                1
            } else if total > 0 {
                2
            } else {
                3
            };
            (pos.is_none(), pos.unwrap_or(usize::MAX), rank, std::cmp::Reverse(needs), f["name"].as_str().unwrap_or("").to_string())
        });

        let mut main_chats_out: Vec<Value> = Vec::new();
        let mut section_main_map = ab::serde_json::Map::new();
        let mut features_out = Vec::new();
        for f in sorted_features {
            let fid = f["id"].as_str().unwrap_or("");
            let fname = f["name"].as_str().unwrap_or(fid);
            let tone = f["tone"].as_str().unwrap_or("working");
            let ready = f["ready_count"].as_u64().unwrap_or(0);
            let total = f["total_count"].as_u64().unwrap_or(0);
            let since = f["status_since"].as_f64().unwrap_or(now);
            let flinear = f["linear_url"].as_str().unwrap_or("");
            let want_scope = format!("feature:{fid}");
            let main_chat = find_main_chat_info(&want_scope, f["orch_chat_id"].as_str());
            let has_main_chat = main_chat.is_some();
            let main_chat_alive = main_chat.and_then(|c| c["alive"].as_bool()).unwrap_or(false);
            let main_chat_state = main_chat.and_then(|c| c["state"].as_str()).unwrap_or("");
            let main_chat_id = main_chat.and_then(|c| c["id"].as_str()).unwrap_or("");
            let main_chat_name = main_chat.and_then(|c| c["name"].as_str()).unwrap_or("Main chat");
            let main_chat_selected = !main_chat_id.is_empty() && main_chat_id == selected_chat_id;

            let sec_entry = json!({
                "feature_id": fid,
                "feature_name": fname,
                "chat_id": main_chat_id,
                "name": if has_main_chat { main_chat_name } else { "Main chat" },
                "has_chat": has_main_chat,
                "alive": main_chat_alive,
                "state": main_chat_state,
                "selected": main_chat_selected,
                "needs": f["needs_count"].as_u64().unwrap_or(0),
            });
            section_main_map.insert(fname.to_ascii_lowercase(), sec_entry.clone());
            if let Some(sid) = f["section_id"].as_str().filter(|s| !s.is_empty()) {
                section_main_map.insert(sid.to_string(), sec_entry.clone());
            }
            if has_main_chat {
                main_chats_out.push(json!({
                    "id": main_chat_id,
                    "feature_id": fid,
                    "name": main_chat_name,
                    "feature_name": fname,
                    "alive": main_chat_alive,
                    "state": main_chat_state,
                    "selected": main_chat_selected,
                    "needs": f["needs_count"].as_u64().unwrap_or(0),
                }));
            }
            let nodes: Vec<Value> = f["leg_nodes"]
                .as_array()
                .unwrap_or(&empty_vec)
                .iter()
                .map(|n| {
                    let nt = n["tone"].as_str().unwrap_or("working");
                    let ns = n["phase_since"].as_f64().unwrap_or(now);
                    json!({
                        "id": n["id"],
                        "title": n["title"],
                        "phase": n["phase_label"],
                        "icon": n["icon"],
                        "color": tone_color(nt),
                        "tint": tone_tint(nt),
                        "step": n["step"],
                        "elapsed": fmt_clock(now - ns),
                    })
                })
                .collect();
            let mut feat_val = json!({
                "id": fid,
                "name": f["name"],
                "needs": f["needs_count"],
                "active": f["active_count"],
                "ready": ready,
                "total": total,
                "legs_label": if total == 1 { "1 leg".to_string() } else { format!("{total} legs") },
                "fraction": format!("{ready}/{total}"),
                "feature_status": f["status"],
                "icon": f["icon"],
                "tone": tone,
                "color": tone_color(tone),
                "tint": tone_tint(tone),
                "elapsed": fmt_clock(now - since),
                "leg_nodes": nodes,
                "orch_chat_id": f["orch_chat_id"],
                "orch_state": f["orch_state"],
                "orch_passes": f["orch_passes"],
                "orch_log": f["orch_log"],
            });
            let fstatus = f["status"].as_str().unwrap_or("");
            let is_completed = matches!(fstatus, "Deployed" | "Shipped");
            let collapsed = st.collapsed_features.contains(fid);
            if let Some(fm) = feat_val.as_object_mut() {
                fm.insert("has_main_chat".into(), json!(has_main_chat));
                fm.insert("main_chat_alive".into(), json!(main_chat_alive));
                fm.insert("selected".into(), json!(fid == st.active_feature));
                fm.insert("linear_url".into(), json!(flinear));
                fm.insert("has_linear".into(), json!(!flinear.is_empty()));
                fm.insert("is_completed".into(), json!(is_completed));
                fm.insert("collapsed".into(), json!(collapsed));
            }
            features_out.push(feat_val);
        }

        let b = st.beat;
        let build_leg = |l: &Value, focused: bool| -> Value {
            let id = l["id"].as_str().unwrap_or("");
            let tone = l["tone"].as_str().unwrap_or("working");
            let step = l["step"].as_u64().unwrap_or(1);
            let since = l["phase_since"].as_f64().unwrap_or(now);
            let created = l["created_at"].as_f64().unwrap_or(since);
            let sc_done = l["scenarios_done"].as_u64().unwrap_or(0);
            let sc_total = l["scenarios_total"].as_u64().unwrap_or(0);
            let is_working = tone == "working";
            let (eq1, eq2, eq3) = if is_working {
                match b % 4 {
                    0 => (4, 11, 6),
                    1 => (10, 6, 12),
                    2 => (6, 12, 5),
                    _ => (12, 5, 9),
                }
            } else {
                (3, 3, 3)
            };
            let steps: Vec<Value> = stage_defs
                .iter()
                .map(|(idx, name, ico)| {
                    let s = if *idx < step { "done" } else if *idx == step { "current" } else { "pending" };
                    json!({ "idx": idx, "name": name, "icon": ico, "state": s })
                })
                .collect();
            let scenarios: Vec<Value> = (0..sc_total)
                .map(|i| {
                    let s = if i < sc_done { "done" } else if i == sc_done && step == 2 { "running" } else { "pending" };
                    json!({ "i": i + 1, "state": s })
                })
                .collect();

            let open_need = raw_needs.iter().find(|n| n["leg_id"].as_str() == Some(id));
            let (need_id, needs_title, needs_a_key, needs_a, needs_b_key, needs_b, has_needs_b) = match open_need {
                Some(n) => {
                    let opts = n["options"].as_array().unwrap_or(&empty_vec);
                    let a_k = opts.first().and_then(|o| o["key"].as_str()).unwrap_or("a").to_string();
                    let a_l = opts.first().and_then(|o| o["label"].as_str()).unwrap_or("Proceed").to_string();
                    let b_k = opts.get(1).and_then(|o| o["key"].as_str()).unwrap_or("b").to_string();
                    let b_l = opts.get(1).and_then(|o| o["label"].as_str()).unwrap_or("Hold").to_string();
                    let has_b = opts.len() > 1;
                    (
                        n["id"].as_str().map(str::to_string),
                        n["title"].as_str().map(str::to_string),
                        Some(a_k),
                        Some(a_l),
                        Some(b_k),
                        if has_b { Some(b_l) } else { None },
                        has_b,
                    )
                }
                None => (None, None, None, None, None, None, false),
            };

            let is_impact = st.impact_leg.as_deref() == Some(id);
            let impact_stage = if is_impact { st.impact_stage } else { 0 };
            let mr_text = l["mr_number"].as_u64().map(|n| format!("!{n}")).unwrap_or_else(|| "—".into());
            let total_mins = ((now - created).max(0.0) / 60.0) as u64;
            let round = l["round"].as_u64().unwrap_or(1);

            let mr_url = l["mr_url"].as_str().unwrap_or("");
            let lgtm_url = l["lgtm_url"].as_str().filter(|s| !s.is_empty()).unwrap_or(mr_url);
            let has_lgtm = !lgtm_url.is_empty();
            let mr_draft = l["mr_draft"].as_bool().unwrap_or(false);
            let mr_approved = l["mr_approved"].as_bool().unwrap_or(false);
            let mr_tooltip = if has_lgtm {
                let state_tag = if mr_approved {
                    " · approved"
                } else if mr_draft {
                    " · draft"
                } else {
                    " · ready"
                };
                format!("Open {mr_text}{in_links}{state_tag}")
            } else {
                String::new()
            };

            let linear_url = l["linear_url"].as_str().unwrap_or("");
            let has_linear = !linear_url.is_empty();
            let linear_status = l["linear_status"].as_str().unwrap_or("");
            let linear_tooltip = if !linear_status.is_empty() {
                format!("Linear: {id} · {linear_status}")
            } else {
                format!("Open {id} in Linear")
            };

            let cursor_url = l["cursor_url"].as_str().unwrap_or("");
            let has_cursor = !cursor_url.is_empty();

            let ci_str = l["ci"].as_str().unwrap_or("");
            let ci_url = l["ci_url"].as_str().unwrap_or("");
            let has_ci = !ci_str.is_empty();
            let has_ci_url = !ci_url.is_empty();
            let (ci_icon, ci_color) = match ci_str.to_ascii_lowercase().as_str() {
                "success" | "passed" => ("circle-check", "@success"),
                "failed" | "canceled" => ("circle-x", "@danger"),
                "running" | "pending" | "created" | "preparing" => ("loader", "@accent"),
                _ => ("gitlab", "@text_muted"),
            };
            let ci_tooltip = if has_ci_url {
                format!("CI: {ci_str} · click to open pipeline{in_links}")
            } else {
                format!("CI: {ci_str}")
            };

            let base_branch = l["base_branch"].as_str().unwrap_or("");
            let is_stacked = !base_branch.is_empty() && base_branch != "main";
            let base_tooltip = format!("Base: {base_branch}");

            let review_verdict = l["review_verdict"].as_str().unwrap_or("");
            let review_stale = l["review_stale"].as_bool().unwrap_or(false);
            let open_decides = l["open_decides"].as_u64().unwrap_or(0);
            let proxies_open = l["proxies_open"].as_u64().unwrap_or(0);
            let has_review = !review_verdict.is_empty();
            let review_color = match review_verdict {
                "clean" => if review_stale { "@text_muted" } else { "@success" },
                "decide" => "@warning",
                "fix" => "@danger",
                _ => "@text_muted",
            };
            let review_badge = if review_stale { format!("r{round}*") } else { format!("r{round}") };
            let mut review_tip = format!("Review r{round}: {review_verdict}");
            if review_stale {
                review_tip.push_str(" (head moved)");
            }
            if open_decides > 0 {
                review_tip.push_str(&format!(" · {open_decides} decide open"));
            }
            if proxies_open > 0 {
                review_tip.push_str(&format!(" · {proxies_open} proxies to accept"));
            }

            let am_open = l["after_merge_open"].as_u64().unwrap_or(0);
            let am_total = l["after_merge_total"].as_u64().unwrap_or(0);
            let has_after_merge = am_total > 0;
            let am_done = am_total.saturating_sub(am_open);
            let am_label = format!("{am_done}/{am_total}");
            let am_color = if am_open > 0 { "@warning" } else { "@success" };
            let am_tooltip = format!("After Merge: {am_open} of {am_total} open");

            let notes_vec: Vec<String> = l["notes"]
                .as_array()
                .unwrap_or(&empty_vec)
                .iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            let notes_count = notes_vec.len();
            let has_notes = !notes_vec.is_empty();
            let notes_tooltip = if has_notes {
                notes_vec.iter().map(|n| format!("• {n}")).collect::<Vec<_>>().join("\n")
            } else {
                String::new()
            };

            let repo_str = l["repo"].as_str().unwrap_or("");
            let is_other_repo = !repo_str.is_empty() && repo_str != default_repo;
            let repo_short = ctx["settings"]["daemon"]["repos"][repo_str]["short"].as_str().unwrap_or(repo_str);
            let has_action_bar = has_lgtm || has_linear || has_cursor || has_ci || has_review
                || is_stacked || has_after_merge || has_notes || is_other_repo;

            let history: Vec<Value> = l["history"]
                .as_array()
                .unwrap_or(&empty_vec)
                .iter()
                .rev()
                .take(8)
                .map(|h| {
                    let dur = h["duration_secs"].as_f64().map(fmt_clock).unwrap_or_else(|| "—".into());
                    json!({
                        "phase": h["phase"].as_str().unwrap_or(""),
                        "duration": dur,
                        "note": h["note"].as_str().unwrap_or(""),
                    })
                })
                .collect();

            let mut leg_val = json!({
                "id": id,
                "feature_id": l["feature_id"],
                "title": l["title"],
                "phase": l["phase_label"],
                "phase_key": l["phase"],
                "icon": l["icon"],
                "tone": tone,
                "is_working": is_working,
                "color": tone_color(tone),
                "tint": tone_tint(tone),
                "step": step,
                "steps": steps,
                "scenarios": scenarios,
                "show_scenarios": step == 2 && sc_total > 0,
                "eq1": eq1,
                "eq2": eq2,
                "eq3": eq3,
                "elapsed": fmt_clock(now - since),
                "meta": format!("r{round} · {total_mins}m"),
                "mr": mr_text,
                "mr_url": mr_url,
                "ci": ci_str,
                "worker": l["worker"].as_str().unwrap_or(""),
                "detail": l["detail"].as_str().unwrap_or(""),
                "focused": focused,
            });
            if let Some(m) = leg_val.as_object_mut() {
                m.insert("lgtm_url".into(), json!(lgtm_url));
                m.insert("has_lgtm".into(), json!(has_lgtm));
                m.insert("mr_draft".into(), json!(mr_draft));
                m.insert("mr_approved".into(), json!(mr_approved));
                m.insert("mr_tooltip".into(), json!(mr_tooltip));
                m.insert("linear_url".into(), json!(linear_url));
                m.insert("has_linear".into(), json!(has_linear));
                m.insert("linear_status".into(), json!(linear_status));
                m.insert("linear_tooltip".into(), json!(linear_tooltip));
                m.insert("cursor_url".into(), json!(cursor_url));
                m.insert("has_cursor".into(), json!(has_cursor));
                m.insert("ci_url".into(), json!(ci_url));
                m.insert("has_ci".into(), json!(has_ci));
                m.insert("has_ci_url".into(), json!(has_ci_url));
                m.insert("ci_icon".into(), json!(ci_icon));
                m.insert("ci_color".into(), json!(ci_color));
                m.insert("ci_tooltip".into(), json!(ci_tooltip));
                m.insert("base_branch".into(), json!(base_branch));
                m.insert("is_stacked".into(), json!(is_stacked));
                m.insert("base_tooltip".into(), json!(base_tooltip));
                m.insert("review_verdict".into(), json!(review_verdict));
                m.insert("has_review".into(), json!(has_review));
                m.insert("review_badge".into(), json!(review_badge));
                m.insert("review_color".into(), json!(review_color));
                m.insert("review_tooltip".into(), json!(review_tip));
                m.insert("open_decides".into(), json!(open_decides));
                m.insert("has_decides".into(), json!(open_decides > 0));
                m.insert("has_after_merge".into(), json!(has_after_merge));
                m.insert("am_label".into(), json!(am_label));
                m.insert("am_color".into(), json!(am_color));
                m.insert("am_tooltip".into(), json!(am_tooltip));
                m.insert("notes".into(), json!(notes_vec));
                m.insert("notes_count".into(), json!(notes_count));
                m.insert("has_notes".into(), json!(has_notes));
                m.insert("notes_tooltip".into(), json!(notes_tooltip));
                m.insert("is_other_repo".into(), json!(is_other_repo));
                m.insert("repo_short".into(), json!(repo_short));
                m.insert("has_action_bar".into(), json!(has_action_bar));
                m.insert("branch".into(), json!(l["branch"].as_str().unwrap_or("—")));
                m.insert("worktree_path".into(), json!(l["worktree_path"].as_str().unwrap_or("")));
                m.insert("claim_owner".into(), json!(l["claim_owner"].as_str().unwrap_or("")));
                m.insert("has_history".into(), json!(!history.is_empty()));
                m.insert("history".into(), json!(history));
                m.insert("details_open".into(), json!(st.leg_details_open));
                m.insert("collapsed".into(), json!(st.collapsed_legs.contains(id)));
                m.insert("hovered".into(), json!(st.hovered_leg.as_deref() == Some(id)));
                m.insert("has_need".into(), json!(open_need.is_some()));
                m.insert("need_id".into(), json!(need_id));
                m.insert("needs_title".into(), json!(needs_title));
                m.insert("needs_a_key".into(), json!(needs_a_key));
                m.insert("needs_a".into(), json!(needs_a));
                m.insert("needs_b_key".into(), json!(needs_b_key));
                m.insert("needs_b".into(), json!(needs_b));
                m.insert("has_needs_b".into(), json!(has_needs_b));
                m.insert("impact_flash".into(), json!(impact_stage == 1));
                m.insert("impact_settle".into(), json!(impact_stage == 2));
                m.insert("impact_any".into(), json!(impact_stage > 0));
                m.insert("impact_label".into(), json!(if is_impact { st.impact_label.clone() } else { String::new() }));
            }
            leg_val
        };

        let feature_legs: Vec<Value> = raw_legs
            .iter()
            .filter(|l| l["feature_id"].as_str() == Some(st.active_feature.as_str()) && l["phase"].as_str() != Some("done"))
            .map(|l| build_leg(l, l["id"].as_str() == Some(st.active_leg.as_str()) && st.level == "leg"))
            .collect();

        let focused_leg = raw_legs
            .iter()
            .find(|l| l["id"].as_str() == Some(st.active_leg.as_str()))
            .or_else(|| raw_legs.iter().find(|l| l["feature_id"].as_str() == Some(st.active_feature.as_str())))
            .or_else(|| raw_legs.first())
            .map(|l| build_leg(l, true))
            .unwrap_or(Value::Null);

        let current_feature = features_out
            .iter()
            .find(|f| f["id"].as_str() == Some(st.active_feature.as_str()))
            .cloned()
            .or_else(|| features_out.first().cloned())
            .unwrap_or(Value::Null);

        let orch_live = current_feature["orch_state"].as_str() == Some("live");

        let active_features: Vec<Value> = features_out
            .iter()
            .filter(|f| f["is_completed"].as_bool() != Some(true))
            .cloned()
            .collect();
        let completed_features: Vec<Value> = features_out
            .iter()
            .filter(|f| f["is_completed"].as_bool() == Some(true))
            .cloned()
            .collect();
        let visible_features: Vec<Value> = if st.tab == "completed" {
            completed_features.clone()
        } else {
            active_features.clone()
        };
        let all_cards_collapsed = if st.level == "overall" {
            !visible_features.is_empty() && visible_features.iter().all(|f| f["collapsed"].as_bool() == Some(true))
        } else {
            !feature_legs.is_empty() && feature_legs.iter().all(|l| l["collapsed"].as_bool() == Some(true))
        };

        let mut quest_val = json!({
            "has_data": !features_out.is_empty(),
            "level": st.level,
            "is_overall": st.level == "overall",
            "is_feature": st.level == "feature",
            "is_leg": st.level == "leg",
            "open": st.open,
            "features": visible_features,
            "feature": current_feature,
            "feature_legs": feature_legs,
            "leg": focused_leg,
            "refreshing": st.refreshing,
            "pending_reload": pending_reload,
            "pending_reload_note": pending_reload_note,
            "last_sync": if last_sync_at > 0.0 { fmt_clock(now - last_sync_at) } else { "—".into() },
            "sync_stale": last_sync_at <= 0.0 || now - last_sync_at > 300.0,
            "impact_global_flash": st.impact_global == 1,
            "impact_global_any": st.impact_global > 0,
            "impact_global_label": st.impact_global_label,
            "has_meta_chat": has_meta_chat,
            "meta_chat_alive": meta_chat_alive,
            "orch": {
                "open": st.orch_open,
                "live": orch_live,
                "chat_id": current_feature["orch_chat_id"],
                "log": current_feature["orch_log"],
            },
        });
        if let Some(m) = quest_val.as_object_mut() {
            m.insert("meta_chat_state".into(), json!(meta_chat_state));
            m.insert("meta_chat_selected".into(), json!(meta_chat_selected));
            m.insert("main_chats".into(), json!(main_chats_out));
            m.insert("section_main".into(), Value::Object(section_main_map));
            m.insert("has_custom_order".into(), json!(has_custom_order));
            m.insert("tab".into(), json!(st.tab));
            m.insert("is_active_tab".into(), json!(st.tab != "completed"));
            m.insert("is_completed_tab".into(), json!(st.tab == "completed"));
            m.insert("active_count".into(), json!(active_features.len()));
            m.insert("completed_count".into(), json!(completed_features.len()));
            m.insert("has_completed".into(), json!(!completed_features.is_empty()));
            m.insert("all_collapsed".into(), json!(all_cards_collapsed));
        }
        ab::data("quest", quest_val);
    });
}

fn init() {
    ab::on("start", |_, ctx| {
        follow_selection(&ctx);
        detect_transitions(&ctx);
        publish(&ctx);

        ab::every(450, || {
            let ctx = ab::context();
            let any_working = ctx["factory"]["legs"]
                .as_array()
                .is_some_and(|a| a.iter().any(|l| l["tone"].as_str() == Some("working")));
            if any_working {
                UI.with(|c| {
                    let mut st = c.borrow_mut();
                    st.beat = st.beat.wrapping_add(1);
                });
                publish(&ctx);
            }
        });

        ab::every(1000, || {
            let ctx = ab::context();
            if ctx["factory"]["features"].as_array().is_some_and(|a| !a.is_empty()) {
                UI.with(|c| {
                    c.borrow_mut().tick_offset += 1.0;
                });
                publish(&ctx);
            }
        });
    });

    ab::on("model", |_, ctx| {
        detect_transitions(&ctx);
        publish(&ctx);
    });

    ab::on("select", |_, ctx| {
        follow_selection(&ctx);
        publish(&ctx);
    });

    ab::action("quest.toggle_open", |_, ctx| {
        UI.with(|c| {
            let mut st = c.borrow_mut();
            st.open = !st.open;
        });
        publish(&ctx);
    });

    ab::action("quest.go_overall", |_, ctx| {
        UI.with(|c| {
            let mut st = c.borrow_mut();
            st.level = "overall".into();
            st.open = true;
        });
        publish(&ctx);
    });

    ab::action("quest.go_feature", |args, ctx| {
        let fid = args["id"].as_str().map(str::to_string);
        UI.with(|c| {
            let mut st = c.borrow_mut();
            if let Some(id) = fid.filter(|s| !s.is_empty()) {
                st.active_feature = id;
            }
            st.level = "feature".into();
            st.open = true;
        });
        publish(&ctx);
    });

    ab::action("quest.go_leg", |args, ctx| {
        let lid = args["id"].as_str().unwrap_or("").to_string();
        let jump = args["jump"].as_bool().unwrap_or(false);
        let mut jump_action: Option<Value> = None;
        UI.with(|c| {
            let mut st = c.borrow_mut();
            if let Some(l) = ctx["factory"]["legs"].as_array().and_then(|a| a.iter().find(|x| x["id"].as_str() == Some(lid.as_str()))) {
                let fid = l["feature_id"].as_str().unwrap_or("").to_string();
                st.active_feature = fid.clone();
                if st.active_leg != lid {
                    st.leg_details_open = false;
                }
                st.active_leg = lid.clone();
                st.level = "leg".into();
                st.open = true;

                if jump {
                    let phase = l["phase"].as_str().unwrap_or("");
                    let lgtm = l["lgtm_url"].as_str().filter(|s| !s.is_empty()).or_else(|| l["mr_url"].as_str().filter(|s| !s.is_empty()));
                    let wt = l["worktree_path"].as_str().filter(|s| !s.is_empty());
                    let has_open_need = ctx["factory"]["needs"]
                        .as_array()
                        .is_some_and(|arr| arr.iter().any(|n| n["leg_id"].as_str() == Some(lid.as_str())));

                    // Check if the leg's worktree exists in a.box and whether it has an actively waiting chat.
                    let wt_entry = wt.and_then(|p| {
                        ctx["worktrees"]
                            .as_array()
                            .and_then(|arr| arr.iter().find(|w| w["path"].as_str() == Some(p)))
                    });
                    let wt_has_waiting_chat = wt_entry.is_some_and(|w| {
                        w["chat_ids"].as_array().is_some_and(|cids| {
                            ctx["chats"].as_array().is_some_and(|chats| {
                                chats.iter().any(|ch| {
                                    cids.iter().any(|cid| cid.as_str() == ch["id"].as_str())
                                        && ch["state"].as_str() == Some("waiting")
                                })
                            })
                        })
                    });

                    if matches!(phase, "for_your_review" | "ready_to_merge") {
                        if let Some(url) = lgtm {
                            jump_action = Some(json!({ "do": "open", "url": url }));
                        } else if wt_entry.is_some() {
                            st.skip_next_follow = true;
                            jump_action = Some(json!({ "do": "select", "worktree": wt.unwrap() }));
                        }
                    } else if matches!(phase, "needs_you" | "drift") || has_open_need {
                        if wt_has_waiting_chat {
                            st.skip_next_follow = true;
                            jump_action = Some(json!({ "do": "select", "worktree": wt.unwrap() }));
                        } else if !fid.is_empty() {
                            // Jump right into the feature's Main chat while keeping Level 2 pinned on this leg's blocker card!
                            st.skip_next_follow = true;
                            jump_action = Some(json!({ "do": "factory.open_main", "feature": fid }));
                        } else if let Some(url) = lgtm {
                            jump_action = Some(json!({ "do": "open", "url": url }));
                        }
                    } else if wt_entry.is_some() {
                        st.skip_next_follow = true;
                        jump_action = Some(json!({ "do": "select", "worktree": wt.unwrap() }));
                    }
                }
            }
        });
        if let Some(act) = jump_action {
            ab::run(act);
        }
        publish(&ctx);
    });

    ab::action("quest.open_feature_needs", |args, ctx| {
        let fid = args["id"].as_str().unwrap_or("").to_string();
        let first_leg = ctx["factory"]["legs"].as_array().and_then(|arr| {
            arr.iter()
                .find(|l| {
                    l["feature_id"].as_str() == Some(fid.as_str())
                        && matches!(l["phase"].as_str(), Some("needs_you" | "for_your_review" | "drift" | "ready_to_merge"))
                })
                .and_then(|l| l["id"].as_str())
                .map(str::to_string)
        });
        if let Some(lid) = first_leg {
            ab::run(json!({ "do": "quest.go_leg", "id": lid, "jump": true }));
        } else if !fid.is_empty() {
            ab::run(json!({ "do": "quest.go_feature", "id": fid }));
        }
    });

    ab::action("quest.tab_active", |_, ctx| {
        UI.with(|c| {
            let mut st = c.borrow_mut();
            st.tab = "active".into();
            st.level = "overall".into();
        });
        publish(&ctx);
    });

    ab::action("quest.tab_completed", |_, ctx| {
        UI.with(|c| {
            let mut st = c.borrow_mut();
            st.tab = "completed".into();
            st.level = "overall".into();
        });
        publish(&ctx);
    });

    ab::action("quest.toggle_feature_collapse", |args, ctx| {
        let fid = args["id"].as_str().unwrap_or("").to_string();
        if !fid.is_empty() {
            UI.with(|c| {
                let mut st = c.borrow_mut();
                if !st.collapsed_features.remove(&fid) {
                    st.collapsed_features.insert(fid);
                }
            });
            publish(&ctx);
        }
    });

    ab::action("quest.toggle_leg_collapse", |args, ctx| {
        let lid = args["id"].as_str().unwrap_or("").to_string();
        if !lid.is_empty() {
            UI.with(|c| {
                let mut st = c.borrow_mut();
                if !st.collapsed_legs.remove(&lid) {
                    st.collapsed_legs.insert(lid);
                }
            });
            publish(&ctx);
        }
    });

    ab::action("quest.toggle_all_cards", |_, ctx| {
        UI.with(|c| {
            let mut st = c.borrow_mut();
            if st.level == "overall" {
                let ids: Vec<String> = ctx["factory"]["features"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|f| {
                        let done = matches!(f["status"].as_str(), Some("Deployed" | "Shipped"));
                        if st.tab == "completed" { done } else { !done }
                    })
                    .filter_map(|f| f["id"].as_str().map(str::to_string))
                    .collect();
                let all_closed = !ids.is_empty() && ids.iter().all(|id| st.collapsed_features.contains(id));
                if all_closed {
                    for id in ids {
                        st.collapsed_features.remove(&id);
                    }
                } else {
                    for id in ids {
                        st.collapsed_features.insert(id);
                    }
                }
            } else {
                let ids: Vec<String> = ctx["factory"]["legs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|l| l["feature_id"].as_str() == Some(st.active_feature.as_str()) && l["phase"].as_str() != Some("done"))
                    .filter_map(|l| l["id"].as_str().map(str::to_string))
                    .collect();
                let all_closed = !ids.is_empty() && ids.iter().all(|id| st.collapsed_legs.contains(id));
                if all_closed {
                    for id in ids {
                        st.collapsed_legs.remove(&id);
                    }
                } else {
                    for id in ids {
                        st.collapsed_legs.insert(id);
                    }
                }
            }
        });
        publish(&ctx);
    });

    ab::action("quest.toggle_leg_details", |_, ctx| {
        UI.with(|c| {
            let mut st = c.borrow_mut();
            st.leg_details_open = !st.leg_details_open;
        });
        publish(&ctx);
    });

    ab::action("quest.hover_leg", |args, ctx| {
        let lid = args["id"].as_str().map(str::to_string).filter(|s| !s.is_empty());
        UI.with(|c| c.borrow_mut().hovered_leg = lid);
        publish(&ctx);
    });

    ab::action("quest.hover_leg_end", |args, ctx| {
        let lid = args["id"].as_str().unwrap_or("");
        UI.with(|c| {
            let mut st = c.borrow_mut();
            if st.hovered_leg.as_deref() == Some(lid) {
                st.hovered_leg = None;
            }
        });
        publish(&ctx);
    });

    ab::action("quest.resolve_need", |args, _| {
        let need_id = args["need_id"].as_str().unwrap_or("").to_string();
        let leg_id = args["leg_id"].as_str().unwrap_or("").to_string();
        let choice = args["choice"].as_str().unwrap_or("a").to_string();
        let next_phase = args["next_phase"].as_str().map(str::to_string);
        if !need_id.is_empty() {
            ab::run(json!({
                "do": "factory.resolve_need",
                "id": need_id,
                "resolution": choice,
                "next_phase": next_phase,
            }));
            trigger_leg_impact(leg_id, "LOCKED IN".into());
        }
    });

    ab::action("quest.refresh", |_, ctx| {
        let had_reload = ctx["factory"]["pending_reload"].as_bool().unwrap_or(false);
        UI.with(|c| c.borrow_mut().refreshing = true);
        publish(&ctx);
        ab::run(json!({ "do": "factory.refresh", "clear_reload": had_reload }));
        ab::after(450, move || {
            UI.with(|c| c.borrow_mut().refreshing = false);
            trigger_global_impact(if had_reload { "CHANGES LOADED".into() } else { "SYNCED".into() });
        });
    });

    ab::action("quest.discuss_need", |args, _| {
        let leg = args["leg_title"].as_str().unwrap_or("this leg");
        let title = args["title"].as_str().unwrap_or("the open decision");
        let text = format!("Let's discuss the decision on {leg}: {title}");
        ab::run(json!({ "do": "composer.set", "text": text }));
    });

    ab::action("quest.open_main", |args, ctx| {
        let fid = args["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| UI.with(|c| c.borrow().active_feature.clone()));
        if !fid.is_empty() {
            UI.with(|c| {
                let mut st = c.borrow_mut();
                st.active_feature = fid.clone();
                if st.level == "overall" {
                    st.level = "feature".into();
                }
            });
            ab::run(json!({ "do": "factory.open_main", "feature": fid }));
            publish(&ctx);
        }
    });

    ab::action("quest.open_meta", |_, ctx| {
        UI.with(|c| c.borrow_mut().level = "overall".into());
        ab::run(json!({ "do": "factory.open_main", "feature": "*" }));
        publish(&ctx);
    });

    ab::action("quest.toggle_orch", |_, ctx| {
        UI.with(|c| {
            let mut st = c.borrow_mut();
            st.orch_open = !st.orch_open;
        });
        publish(&ctx);
    });

    ab::action("quest.attach_orch", |_, ctx| {
        let fid = UI.with(|c| c.borrow().active_feature.clone());
        if !fid.is_empty() {
            ab::run(json!({ "do": "factory.open_orch", "feature": fid }));
        }
        publish(&ctx);
    });

    ab::action("quest.sleep_orch", |_, ctx| {
        let fid = UI.with(|c| {
            let mut st = c.borrow_mut();
            st.orch_open = false;
            st.active_feature.clone()
        });
        ab::run(json!({ "do": "factory.sleep_orch", "feature": fid }));
        publish(&ctx);
    });
}
