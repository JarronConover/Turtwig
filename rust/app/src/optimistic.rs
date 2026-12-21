/*! Unified optimistic mutation overlay for `Workspace`.

Every user mutation is applied locally onto the merged `Model` on frame 0 and held in
`pending_mutations` until either:
- the daemon confirms it in `Event::Model::applied_req_ids`,
- an older daemon's `Event::Model` reflects the expected state after the RPC succeeded, or
- the RPC fails (immediate rollback + toast), or the hold TTL expires. */

use agent_box_protocol::{InboxItem, Model};
use std::time::Instant;

#[derive(Debug, Clone)]
pub(crate) enum Mutation {
    /** Optimistic state transition for a chat (e.g. answer waiting card, interrupt, stop, start). */
    ChatState {
        chat_id: String,
        state: String,
        clear_waiting: bool,
        alive: Option<bool>,
    },
    ChatRename {
        chat_id: String,
        name: String,
    },
    ChatModel {
        chat_id: String,
        model: String,
    },
    ChatSkipPermissions {
        chat_id: String,
        skip: bool,
    },
    ChatArchive {
        chat_id: String,
    },
    WorktreeDelete {
        path: String,
    },
    WorktreeLabel {
        path: String,
        label: String,
    },
    WorktreeRenameBranch {
        path: String,
        branch: String,
    },
    SectionRename {
        id: String,
        name: String,
    },
    SectionDelete {
        id: String,
    },
    SectionAssign {
        path: String,
        section: Option<String>,
    },
    ProjectMove {
        repo: String,
        index: usize,
    },
    InboxRead {
        ids: Vec<i64>,
        chat: Option<String>,
        all: bool,
    },
    FactoryNeedResolve {
        id: String,
        resolution: String,
        next_phase: Option<String>,
        now: f64,
    },
    FactoryRefresh {
        clear_reload: bool,
        now: f64,
    },
    FactoryOrchState {
        feature_id: String,
        orch_state: String,
        orch_chat_id: Option<String>,
    },
    FactoryReorderFeatures {
        order: Vec<String>,
    },
    ChatScope {
        chat_id: String,
        scope: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct PendingMutation {
    pub serial: u64,
    pub host: String,
    pub req_id: Option<u64>,
    pub confirmed: bool,
    /** If true, retire as soon as `Model.applied_req_ids` includes `req_id`. If false (e.g. tmux
    keystrokes whose effect arrives via an async hook), retire once `is_reflected_in` holds or TTL passes. */
    pub retire_on_ack: bool,
    pub at: Instant,
    pub ttl_secs: f64,
    pub kind: Mutation,
}

impl Mutation {
    /** Applies this optimistic mutation to the merged model in place. */
    pub fn apply(&self, model: &mut Model) {
        match self {
            Mutation::ChatState { chat_id, state, clear_waiting, alive } => {
                if let Some(c) = model.chats.iter_mut().find(|c| c.id == *chat_id) {
                    c.state = state.clone();
                    if *clear_waiting {
                        c.waiting_on = None;
                    }
                    if let Some(a) = alive {
                        c.alive = *a;
                    }
                }
            }
            Mutation::ChatRename { chat_id, name } => {
                if let Some(c) = model.chats.iter_mut().find(|c| c.id == *chat_id) {
                    c.name = name.clone();
                }
            }
            Mutation::ChatModel { chat_id, model: new_model } => {
                if let Some(c) = model.chats.iter_mut().find(|c| c.id == *chat_id) {
                    c.model = if new_model.is_empty() { None } else { Some(new_model.clone()) };
                }
            }
            Mutation::ChatSkipPermissions { chat_id, skip } => {
                if let Some(c) = model.chats.iter_mut().find(|c| c.id == *chat_id) {
                    c.skip_permissions = *skip;
                }
            }
            Mutation::ChatArchive { chat_id } => {
                if let Some(c) = model.chats.iter_mut().find(|c| c.id == *chat_id) {
                    c.alive = false;
                    c.state = "stopped".into();
                    c.waiting_on = None;
                }
            }
            Mutation::WorktreeDelete { path } => {
                for p in &mut model.projects {
                    p.items.retain(|w| w.path != *path);
                }
                for s in &mut model.sections {
                    s.items.retain(|w| w.path != *path);
                }
            }
            Mutation::WorktreeLabel { path, label } => {
                for w in model
                    .projects
                    .iter_mut()
                    .flat_map(|p| p.items.iter_mut())
                    .chain(model.sections.iter_mut().flat_map(|s| s.items.iter_mut()))
                {
                    if w.path == *path {
                        w.title = label.clone();
                    }
                }
            }
            Mutation::WorktreeRenameBranch { path, branch } => {
                for w in model
                    .projects
                    .iter_mut()
                    .flat_map(|p| p.items.iter_mut())
                    .chain(model.sections.iter_mut().flat_map(|s| s.items.iter_mut()))
                {
                    if w.path == *path {
                        w.branch = Some(branch.clone());
                    }
                }
            }
            Mutation::SectionRename { id, name } => {
                if let Some(s) = model.sections.iter_mut().find(|s| s.id == *id) {
                    s.name = name.clone();
                }
            }
            Mutation::SectionDelete { id } => {
                if let Some(pos) = model.sections.iter().position(|s| s.id == *id) {
                    let removed = model.sections.remove(pos);
                    for w in removed.items {
                        if let Some(p) = model.projects.iter_mut().find(|p| p.repo == w.repo) {
                            p.items.push(w);
                        }
                    }
                }
            }
            Mutation::SectionAssign { path, section } => {
                crate::ui::actions::move_worktree_in(model, path, section.as_deref(), None);
            }
            Mutation::ProjectMove { repo, index } => {
                if let Some(from) = model.projects.iter().position(|p| p.repo == *repo) {
                    let p = model.projects.remove(from);
                    let to = (*index).min(model.projects.len());
                    model.projects.insert(to, p);
                }
            }
            Mutation::InboxRead { .. } => {
                // Applied via `filter_inbox` per host.
            }
            Mutation::FactoryNeedResolve { id, resolution, next_phase, now } => {
                if let Some(f) = model.factory.as_mut() {
                    let leg_id = f.needs.iter().find(|n| n.id == *id).map(|n| n.leg_id.clone());
                    f.needs.retain(|n| n.id != *id);
                    if let Some(lid) = leg_id {
                        let phase = next_phase.as_deref().unwrap_or("fixing");
                        if let Some(l) = f.legs.iter_mut().find(|l| l.id == lid) {
                            l.phase = phase.to_string();
                            l.phase_since = *now;
                            l.detail = Some(format!("Resolved ({resolution})"));
                            let (step, label, icon, tone) = match phase {
                                "ready_to_merge" => (6, "Ready to merge", "circle-check", "done"),
                                "verifying" => (2, "Verifying", "orbit", "working"),
                                "in_review" => (3, "In review", "eye", "working"),
                                "ci" => (4, "CI running", "gitlab", "working"),
                                "deploying" => (7, "Deploying", "arrow-up", "done"),
                                "done" => (7, "Shipped", "circle-check", "done"),
                                _ => (2, "Fixing", "code", "working"),
                            };
                            l.step = step;
                            l.phase_label = label.into();
                            l.icon = icon.into();
                            l.tone = tone.into();
                        }
                        // Re-derive parent feature counts immediately on frame 0
                        for feat in &mut f.features {
                            let flegs: Vec<_> = f.legs.iter().filter(|l| l.feature_id == feat.id && l.phase != "done").collect();
                            let needs_c = flegs.iter().filter(|l| l.tone == "needs" || l.tone == "error").count() as u32;
                            let active_c = flegs.iter().filter(|l| l.tone == "working" || l.tone == "idle").count() as u32;
                            let ready_c = flegs.iter().filter(|l| l.tone == "done").count() as u32;
                            feat.needs_count = needs_c;
                            feat.active_count = active_c;
                            feat.ready_count = ready_c;
                            feat.total_count = flegs.len() as u32;
                            if !f.legs.iter().any(|l| l.feature_id == feat.id) {
                                // No legs yet: the daemon's "Not started" stands.
                            } else if flegs.is_empty() {
                                feat.status = "Shipped".into();
                                feat.tone = "done".into();
                                feat.icon = "circle-check".into();
                            } else if needs_c > 0 {
                                feat.status = format!("Needs decision ({needs_c})");
                                feat.tone = "needs".into();
                                feat.icon = "bell".into();
                            } else if active_c > 0 {
                                feat.status = "In flight".into();
                                feat.tone = "working".into();
                                feat.icon = "orbit".into();
                            } else {
                                feat.status = "Ready to ship".into();
                                feat.tone = "done".into();
                                feat.icon = "circle-check".into();
                            }
                            feat.leg_nodes = flegs
                                .iter()
                                .map(|l| agent_box_protocol::FactoryFeatureLegNode {
                                    id: l.id.clone(),
                                    title: l.title.clone(),
                                    phase: l.phase.clone(),
                                    phase_label: l.phase_label.clone(),
                                    icon: l.icon.clone(),
                                    tone: l.tone.clone(),
                                    step: l.step,
                                    phase_since: l.phase_since,
                                })
                                .collect();
                        }
                    }
                }
            }
            Mutation::FactoryRefresh { clear_reload, now } => {
                if let Some(f) = model.factory.as_mut() {
                    f.last_sync_at = *now;
                    if *clear_reload {
                        f.pending_reload = false;
                        f.pending_reload_note = None;
                    }
                }
            }
            Mutation::FactoryOrchState { feature_id, orch_state, orch_chat_id } => {
                if let Some(f) = model.factory.as_mut() {
                    if let Some(feat) = f.features.iter_mut().find(|x| x.id == *feature_id) {
                        feat.orch_state = orch_state.clone();
                        if orch_chat_id.is_some() {
                            feat.orch_chat_id = orch_chat_id.clone();
                        }
                    }
                }
            }
            Mutation::FactoryReorderFeatures { order } => {
                if let Some(f) = model.factory.as_mut() {
                    f.feature_order = order.clone();
                }
            }
            Mutation::ChatScope { chat_id, scope } => {
                if let Some(c) = model.chats.iter_mut().find(|c| c.id == *chat_id) {
                    c.scope = scope.clone().filter(|s| !s.is_empty());
                }
            }
        }
    }

    /** True once a host's incoming `Model` already reflects this mutation (used for async hook
    transitions and as a fallback for older daemons that don't emit `applied_req_ids`). */
    pub fn is_reflected_in(&self, m: &Model) -> bool {
        match self {
            Mutation::ChatState { chat_id, state, clear_waiting, alive } => m
                .chats
                .iter()
                .find(|c| c.id == *chat_id)
                .is_none_or(|c| {
                    let state_ok = if *clear_waiting && state == "working" {
                        // Answering a waiting prompt is settled once the agent is no longer waiting.
                        c.state != "waiting" && c.waiting_on.is_none()
                    } else if state == "idle" {
                        c.state != "working" && c.state != "waiting"
                    } else {
                        c.state == *state
                    };
                    let alive_ok = alive.is_none_or(|a| c.alive == a);
                    state_ok && alive_ok
                }),
            Mutation::ChatRename { chat_id, name } => {
                m.chats.iter().find(|c| c.id == *chat_id).is_none_or(|c| c.name == *name)
            }
            Mutation::ChatModel { chat_id, model } => m.chats.iter().find(|c| c.id == *chat_id).is_none_or(|c| {
                let want = if model.is_empty() { None } else { Some(model.as_str()) };
                c.model.as_deref() == want
            }),
            Mutation::ChatSkipPermissions { chat_id, skip } => {
                m.chats.iter().find(|c| c.id == *chat_id).is_none_or(|c| c.skip_permissions == *skip)
            }
            Mutation::ChatArchive { chat_id } => {
                m.chats.iter().find(|c| c.id == *chat_id).is_none_or(|c| !c.alive)
            }
            Mutation::WorktreeDelete { path } => {
                !m.projects.iter().flat_map(|p| &p.items).chain(m.sections.iter().flat_map(|s| &s.items)).any(|w| w.path == *path)
            }
            Mutation::WorktreeLabel { path, label } => m
                .projects
                .iter()
                .flat_map(|p| &p.items)
                .chain(m.sections.iter().flat_map(|s| &s.items))
                .find(|w| w.path == *path)
                .is_none_or(|w| w.title == *label),
            Mutation::WorktreeRenameBranch { path, branch } => m
                .projects
                .iter()
                .flat_map(|p| &p.items)
                .chain(m.sections.iter().flat_map(|s| &s.items))
                .find(|w| w.path == *path)
                .is_none_or(|w| w.branch.as_deref() == Some(branch.as_str())),
            Mutation::SectionRename { id, name } => {
                m.sections.iter().find(|s| s.id == *id).is_none_or(|s| s.name == *name)
            }
            Mutation::SectionDelete { id } => !m.sections.iter().any(|s| s.id == *id),
            Mutation::SectionAssign { path, section } => match section {
                Some(sid) => m.sections.iter().find(|s| s.id == *sid).is_some_and(|s| s.items.iter().any(|w| w.path == *path)),
                None => m.projects.iter().flat_map(|p| &p.items).any(|w| w.path == *path),
            },
            Mutation::ProjectMove { repo, index } => {
                m.projects.iter().position(|p| p.repo == *repo) == Some((*index).min(m.projects.len().saturating_sub(1)))
            }
            Mutation::InboxRead { ids, chat, all } => {
                !m.inbox.iter().any(|i| *all || ids.contains(&i.id) || (chat.is_some() && i.chat == *chat))
            }
            Mutation::FactoryNeedResolve { id, .. } => {
                m.factory.as_ref().is_none_or(|f| !f.needs.iter().any(|n| n.id == *id))
            }
            Mutation::FactoryRefresh { clear_reload, .. } => {
                !*clear_reload || m.factory.as_ref().is_none_or(|f| !f.pending_reload)
            }
            Mutation::FactoryOrchState { feature_id, orch_state, .. } => m
                .factory
                .as_ref()
                .and_then(|f| f.features.iter().find(|x| x.id == *feature_id))
                .is_none_or(|feat| feat.orch_state == *orch_state),
            Mutation::FactoryReorderFeatures { order } => {
                m.factory.as_ref().is_none_or(|f| f.feature_order == *order)
            }
            Mutation::ChatScope { chat_id, scope } => {
                let want = scope.as_deref().filter(|s| !s.is_empty());
                m.chats.iter().find(|c| c.id == *chat_id).is_none_or(|c| c.scope.as_deref() == want)
            }
        }
    }

    pub fn hides_inbox_item(&self, item: &InboxItem) -> bool {
        match self {
            Mutation::InboxRead { ids, chat, all } => {
                *all || ids.contains(&item.id) || (chat.is_some() && item.chat == *chat)
            }
            _ => false,
        }
    }
}

/** Retires mutations for `host` that are either acknowledged by `incoming.applied_req_ids`,
reflected in `incoming` after confirmation, or past their TTL. */
pub(crate) fn reconcile(pending: &mut Vec<PendingMutation>, host: &str, incoming: &Model) {
    pending.retain(|pm| {
        if pm.at.elapsed().as_secs_f64() >= pm.ttl_secs {
            return false;
        }
        if pm.host != host {
            return true;
        }
        if pm.retire_on_ack {
            if let Some(rid) = pm.req_id {
                if incoming.applied_req_ids.contains(&rid) {
                    return false;
                }
            }
            // Fallback for older daemons that don't send `applied_req_ids`.
            if pm.confirmed && incoming.applied_req_ids.is_empty() && pm.kind.is_reflected_in(incoming) {
                return false;
            }
            true
        } else {
            // Async transition (e.g. tmux keystroke): wait until the real model reflects the state.
            !pm.kind.is_reflected_in(incoming)
        }
    });
}

/** Liveness sweep: drops expired unconfirmed/stalled mutations so the UI can never stay wedged. */
pub(crate) fn prune_expired(pending: &mut Vec<PendingMutation>) -> usize {
    let before = pending.len();
    pending.retain(|pm| pm.at.elapsed().as_secs_f64() < pm.ttl_secs);
    before - pending.len()
}

pub(crate) fn apply_all(model: &mut Model, pending: &[PendingMutation]) {
    for pm in pending {
        if pm.at.elapsed().as_secs_f64() < pm.ttl_secs {
            pm.kind.apply(model);
        }
    }
}

pub(crate) fn inbox_item_hidden(pending: &[PendingMutation], host: &str, item: &InboxItem) -> bool {
    pending.iter().any(|pm| {
        pm.host == host
            && pm.at.elapsed().as_secs_f64() < pm.ttl_secs
            && pm.kind.hides_inbox_item(item)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_box_protocol::{Chat, Project, Section, Worktree};

    fn sample_model() -> Model {
        Model {
            host: "box".into(),
            projects: vec![
                Project {
                    repo: "redo".into(),
                    name: "Redo".into(),
                    hue: 210.0,
                    items: vec![Worktree {
                        path: "/wt/a".into(),
                        repo: "redo".into(),
                        title: "Alpha".into(),
                        branch: Some("feat/a".into()),
                        host: "box".into(),
                        ..Default::default()
                    }],
                },
                Project { repo: "tools".into(), name: "Tools".into(), hue: 120.0, items: vec![] },
            ],
            sections: vec![Section {
                id: "sec-1".into(),
                name: "Sprint".into(),
                collapsed: false,
                items: vec![Worktree {
                    path: "/wt/b".into(),
                    repo: "redo".into(),
                    title: "Beta".into(),
                    host: "box".into(),
                    ..Default::default()
                }],
            }],
            chats: vec![Chat {
                id: "c1".into(),
                name: "Old Name".into(),
                state: "waiting".into(),
                alive: true,
                waiting_on: Some(serde_json::json!({"message": "Allow?"})),
                host: "box".into(),
                ..Default::default()
            }],
            inbox: vec![InboxItem { id: 42, title: "Ping".into(), chat: Some("c1".into()), ..Default::default() }],
            ..Default::default()
        }
    }

    #[test]
    fn mutations_apply_and_retire_on_server_ack() {
        let mut m = sample_model();
        let mut pending = vec![
            PendingMutation {
                serial: 1,
                host: "box".into(),
                req_id: Some(7),
                confirmed: false,
                retire_on_ack: true,
                at: Instant::now(),
                ttl_secs: 15.0,
                kind: Mutation::ChatRename { chat_id: "c1".into(), name: "New Name".into() },
            },
            PendingMutation {
                serial: 2,
                host: "box".into(),
                req_id: Some(8),
                confirmed: false,
                retire_on_ack: true,
                at: Instant::now(),
                ttl_secs: 15.0,
                kind: Mutation::WorktreeDelete { path: "/wt/a".into() },
            },
            PendingMutation {
                serial: 3,
                host: "box".into(),
                req_id: Some(9),
                confirmed: false,
                retire_on_ack: true,
                at: Instant::now(),
                ttl_secs: 15.0,
                kind: Mutation::InboxRead { ids: vec![42], chat: None, all: false },
            },
        ];

        apply_all(&mut m, &pending);
        assert_eq!(m.chats[0].name, "New Name");
        assert!(m.projects[0].items.is_empty());
        assert!(inbox_item_hidden(&pending, "box", &m.inbox[0]));

        // Stale snapshot (doesn't include req_id 7, 8, 9) keeps all three overlays alive.
        let stale = sample_model();
        reconcile(&mut pending, "box", &stale);
        assert_eq!(pending.len(), 3);

        // Snapshot acknowledging req_id 7 and 9 retires only those two.
        let mut acked = sample_model();
        acked.applied_req_ids = vec![7, 9];
        reconcile(&mut pending, "box", &acked);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].serial, 2);
    }

    #[test]
    fn waiting_answer_stays_dismissed_until_hook_clears_waiting() {
        let mut m = sample_model();
        let mut pending = vec![PendingMutation {
            serial: 1,
            host: "box".into(),
            req_id: Some(11),
            confirmed: true,
            retire_on_ack: false,
            at: Instant::now(),
            ttl_secs: 8.0,
            kind: Mutation::ChatState {
                chat_id: "c1".into(),
                state: "working".into(),
                clear_waiting: true,
                alive: None,
            },
        }];

        // Even if req_id 11 is acked (tmux keys sent), waiting card stays dismissed while daemon still says "waiting".
        let mut still_waiting = sample_model();
        still_waiting.applied_req_ids = vec![11];
        reconcile(&mut pending, "box", &still_waiting);
        assert_eq!(pending.len(), 1);

        apply_all(&mut m, &pending);
        assert_eq!(m.chats[0].state, "working");
        assert!(m.chats[0].waiting_on.is_none());

        // Once daemon hook updates chat to "working" with waiting_on: None, overlay retires.
        let mut working = sample_model();
        working.chats[0].state = "working".into();
        working.chats[0].waiting_on = None;
        reconcile(&mut pending, "box", &working);
        assert!(pending.is_empty());
    }

    #[test]
    fn section_delete_returns_worktrees_to_repo_project() {
        let mut m = sample_model();
        Mutation::SectionDelete { id: "sec-1".into() }.apply(&mut m);
        assert!(m.sections.is_empty());
        assert_eq!(m.projects[0].items.len(), 2);
        assert_eq!(m.projects[0].items[1].path, "/wt/b");
    }

    #[test]
    fn factory_need_resolve_refresh_and_scope_apply_frame_0() {
        let mut m = sample_model();
        m.factory = Some(agent_box_protocol::FactorySnapshot {
            rev: 1,
            pending_reload: true,
            pending_reload_note: Some("Updated quest_rail.rs".into()),
            last_sync_at: 100.0,
            refresh_requested_at: 0.0,
            feature_order: vec![],
            features: vec![agent_box_protocol::FactoryFeature {
                id: "F-1".into(),
                name: "Ask Redo".into(),
                slug: Some("ask-redo".into()),
                status: "Needs decision (1)".into(),
                tone: "needs".into(),
                icon: "bell".into(),
                needs_count: 1,
                total_count: 1,
                status_since: 50.0,
                orch_state: "dormant".into(),
                ..Default::default()
            }],
            legs: vec![agent_box_protocol::FactoryLeg {
                id: "L-1".into(),
                feature_id: "F-1".into(),
                repo: Some("redo".into()),
                title: "Add toggle".into(),
                branch: Some("me/toggle".into()),
                worktree_path: Some("/wt/a".into()),
                phase: "needs_you".into(),
                phase_label: "Needs you".into(),
                icon: "bell".into(),
                tone: "needs".into(),
                step: 5,
                phase_since: 50.0,
                created_at: 10.0,
                round: 1,
                mr_number: Some(42),
                ..Default::default()
            }],
            needs: vec![agent_box_protocol::FactoryNeed {
                id: "N-1".into(),
                feature_id: "F-1".into(),
                leg_id: "L-1".into(),
                title: "Use feature flag?".into(),
                created_at: 50.0,
                updated_at: 50.0,
                ..Default::default()
            }],
        });

        let resolve = Mutation::FactoryNeedResolve {
            id: "N-1".into(),
            resolution: "yes".into(),
            next_phase: Some("fixing".into()),
            now: 200.0,
        };
        assert!(!resolve.is_reflected_in(&m));
        resolve.apply(&mut m);
        let f = m.factory.as_ref().unwrap();
        assert!(f.needs.is_empty());
        assert_eq!(f.legs[0].phase, "fixing");
        assert_eq!(f.legs[0].phase_since, 200.0);
        assert_eq!(f.features[0].needs_count, 0);
        assert_eq!(f.features[0].status, "In flight");
        assert!(resolve.is_reflected_in(&m));

        let refresh = Mutation::FactoryRefresh { clear_reload: true, now: 210.0 };
        assert!(!refresh.is_reflected_in(&m));
        refresh.apply(&mut m);
        let f = m.factory.as_ref().unwrap();
        assert!(!f.pending_reload);
        assert_eq!(f.last_sync_at, 210.0);
        assert!(refresh.is_reflected_in(&m));

        let scope = Mutation::ChatScope { chat_id: "c1".into(), scope: Some("feature:F-1".into()) };
        assert!(!scope.is_reflected_in(&m));
        scope.apply(&mut m);
        assert_eq!(m.chats[0].scope.as_deref(), Some("feature:F-1"));
        assert!(scope.is_reflected_in(&m));

        let orch = Mutation::FactoryOrchState {
            feature_id: "F-1".into(),
            orch_state: "live".into(),
            orch_chat_id: Some("c1".into()),
        };
        assert!(!orch.is_reflected_in(&m));
        orch.apply(&mut m);
        assert_eq!(m.factory.as_ref().unwrap().features[0].orch_state, "live");
        assert!(orch.is_reflected_in(&m));

        // Liveness sweep drops expired overlays without blocking on server snapshots.
        let mut pending = vec![
            PendingMutation {
                serial: 1,
                host: "box".into(),
                req_id: Some(99),
                confirmed: false,
                retire_on_ack: true,
                at: Instant::now() - std::time::Duration::from_secs(20),
                ttl_secs: 5.0,
                kind: orch,
            },
            PendingMutation {
                serial: 2,
                host: "box".into(),
                req_id: Some(100),
                confirmed: false,
                retire_on_ack: true,
                at: Instant::now(),
                ttl_secs: 15.0,
                kind: scope,
            },
        ];
        assert_eq!(prune_expired(&mut pending), 1);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].serial, 2);
    }
}
