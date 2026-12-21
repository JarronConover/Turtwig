/*! Wire protocol between `agent-boxd` and the Turtwig app: newline-delimited JSON over ssh.
Requests get a `Response` with the same `id`; the daemon pushes `Event`s at any time. */

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

pub const PROTOCOL_VERSION: u32 = 1;

/** `Configure.host_exec` from an app that answers `Event::HostExecOffer` with `Call::HostExecAck`. */
pub const HOST_EXEC_ACKS: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    #[serde(flatten)]
    pub call: Call,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Call {
    Hello { client: String },
    /** Receive `Event::Model` now and on every change, plus hook events after `from_seq`. */
    Subscribe { from_seq: Option<i64> },
    /** Transcript entries from line `from` on; also starts `Event::Transcript` pushes for the chat. */
    /** With `tail` (and `from` 0), only the last `tail` entries; `from` in the reply says where they start. */
    TranscriptRead {
        chat_id: String,
        from: usize,
        #[serde(default)]
        tail: Option<usize>,
        /** With `tail`: the `tail` lines before this line instead (an older page); the watch is left alone. */
        #[serde(default)]
        before: Option<usize>,
    },
    TranscriptUnwatch { chat_id: String },
    ChatNew {
        name: String,
        kind: String,
        branch: Option<String>,
        base: Option<String>,
        dir: Option<String>,
        repo: Option<String>,
        prompt: Option<String>,
        model: Option<String>,
        /** Which agent CLI runs it (a key of the daemon's `agents`); None: the default (claude). */
        #[serde(default)]
        agent: Option<String>,
        /** `name` is a placeholder: the chat takes its agent's own title (auto_title). */
        #[serde(default)]
        auto_name: bool,
        /** Optional Main Session scope subscription (`leg:<id>`, `feature:<id>`, or `*`). */
        #[serde(default)]
        scope: Option<String>,
        /** When true with `scope`, reuse/restart an existing non-orchestrator chat for that scope instead of creating a duplicate. */
        #[serde(default)]
        idempotent_scope: bool,
    },
    ChatStart { chat_id: String },
    /** A new chat in the same folder that starts with a copy of this one's conversation; replies like ChatNew. */
    ChatFork { chat_id: String },
    /** Run the chat on another model of its agent: saved, and a running chat restarts on it (resumed). */
    ChatModel { chat_id: String, model: String },
    /** Toggle whether the chat skips tool permission prompts: saved, and a running chat restarts on it (resumed). */
    ChatPermissions { chat_id: String, skip: bool },
    /** Switch the chat to another agent: a new chat in its folder that carries the conversation over (an
    empty one is just replaced), on `model` (None: the agent's default); replies like ChatNew, with the
    source chat stopped. */
    ChatHandoff { chat_id: String, agent: String, #[serde(default)] model: Option<String> },
    ChatStop { chat_id: String },
    ChatArchive { chat_id: String },
    /** Type text into the chat and submit it. */
    ChatSend { chat_id: String, text: String },
    /** tmux key names (`Up`, `Down`, `Enter`, `Escape`, `C-c`) for prompts and questions. */
    ChatKeys { chat_id: String, keys: Vec<String> },
    /** An SDK chat (transport "sdk"): a control request to its `claude` process (`{subtype: "interrupt" |
    "set_model" | "set_permission_mode" | "set_max_thinking_tokens" | …, …}`); the reply is the process's response. */
    ChatControl { chat_id: String, request: Value },
    /** An SDK chat's answer to what it waits on (`waiting_on.request_id`, or its current request): a permission
    `{behavior: "allow", updatedInput?, updatedPermissions?}` or `{behavior: "deny", message}`; a question's
    `answers` go in `updatedInput`. */
    ChatAnswer { chat_id: String, request_id: Option<String>, response: Value },
    SectionCreate { name: String },
    SectionRename { id: String, name: String },
    SectionDelete { id: String },
    SectionAssign { path: String, section: Option<String> },
    WorktreeDelete { path: String },
    /** Put a worktree in `section` (None: back under its project) before `before` (a path), or last. */
    WorktreeMove { path: String, section: Option<String>, before: Option<String> },
    SectionMove { id: String, index: usize },
    /** The worktree's name in the sidebar (a leading emoji becomes its icon). */
    WorktreeLabel { path: String, label: String },
    WorktreeRenameBranch { path: String, branch: String },
    /** A worktree on `branch` (checked out if it exists here or on origin, else new from origin's default
    branch); replies `{path, branch}`. `WorktreeCreateWith` also takes a base and a folder name. */
    WorktreeCreate { repo: String, branch: String },
    /** Run a shell command on this host (bash -lc, in bin/agent-env): `{code, stdout, stderr}`. For scripts that
    add host-side abilities; off when the `exec_allowed` option is false. */
    Exec { cmd: String, cwd: Option<String>, timeout_secs: Option<u64> },
    /** Run a shell command on ANY connected host (`mac`, `box`, or local host id). When targeting a remote
    host without direct SSH (e.g. box -> mac), relays seamlessly over the live `a.box` app connection. */
    HostExec {
        host: String,
        cmd: String,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        timeout_secs: Option<u64>,
        #[serde(default)]
        env: Option<HashMap<String, String>>,
    },
    /** An app can take the offered `req_id` (`Event::HostExecOffer`); the daemon then sends it the request. */
    HostExecAck { req_id: String },
    /** Reply from `a.box.app` carrying the completed result of an `Event::HostExecRequest`. */
    HostExecReply {
        req_id: String,
        ok: bool,
        code: i32,
        stdout: String,
        stderr: String,
        #[serde(default)]
        duration_ms: u64,
        #[serde(default)]
        error: Option<String>,
    },
    ProjectMove { repo: String, index: usize },
    /** `{diff, base, from, truncated}`: unified diff text; `base` "uncommitted" (default) or "branch". */
    WorktreeDiff { path: String, base: Option<String> },
    /** The app's `daemon` settings for this host's daemon and scripts (timings, limits, parsing); sent on
    connect and whenever settings change. `own` is what that app's user set themselves and `app` names the
    app, so several apps on one daemon merge instead of each replacing the others' (see config.rs). */
    Configure {
        options: Value,
        #[serde(default)]
        own: Option<Value>,
        #[serde(default)]
        app: Option<String>,
        /** `HOST_EXEC_ACKS` from an app that answers `Event::HostExecOffer`; 0 from older apps. */
        #[serde(default)]
        host_exec: u32,
    },
    /** Token usage of every Claude Code session on this machine (see the daemon's usage.rs). */
    Usage,
    /** CPU, memory and disk on this machine (see the daemon's system.rs); `detail` adds the busiest processes. */
    System {
        #[serde(default)]
        detail: bool,
    },
    /** The Mac app's view of itself for agents on this machine: a file of the settings folder
    (inspect.json, activity.log, problems.txt, snapshot.png), base64. */
    AppFile { name: String, data: String },
    /** Past chats, newest first: `{chats: [{id, name, dir, host, agent, kind, branch, last_activity, closed}]}`.
    `ChatStart` reopens any of them. */
    History { limit: Option<usize> },
    /** `History` for `host` (None: this one; "*": every host in the shared registry). */
    HistoryQuery {
        #[serde(default)]
        limit: Option<usize>,
        #[serde(default)]
        host: Option<String>,
    },
    /** `WorktreeCreate` from `origin/<base>` (None: the default branch), in a folder named `name` where the repo's
    worktree template uses one. */
    WorktreeCreateWith {
        repo: String,
        branch: String,
        #[serde(default)]
        base: Option<String>,
        #[serde(default)]
        name: Option<String>,
    },
    /** The options in effect: `{options, agents, resolved: {host_id, host, hosts, repos, ...}, host_id}`. */
    ConfigGet,
    /** Hook events from the log, oldest first: after `from_seq`, at or after `since` (unix seconds), of one
    session; at most `limit` (default `hook_events_limit`). `{events, last_seq}`. */
    HookEvents {
        #[serde(default)]
        session_id: Option<String>,
        #[serde(default)]
        from_seq: Option<i64>,
        #[serde(default)]
        since: Option<f64>,
        #[serde(default)]
        limit: Option<usize>,
    },
    /** Snapshot every queued worktree and push this host's sessions branch now (bin/sync-worker, detached). */
    SyncNow,
    /** The model, built now (so it shows calls that just returned), without subscribing: for scripts on this
    machine (`abx state` off the Mac), which must not receive the app's relayed actions. */
    Model,
    /** WIP snapshots on every host's sessions branch (one worktree's with `path`): `{wips: [{host, key, path,
    branch, head, at}]}`. */
    WipList {
        #[serde(default)]
        path: Option<String>,
    },
    /** Apply `from`'s (None: the other host's) latest WIP for the worktree's branch (bin/wip-restore). */
    WipRestore {
        path: String,
        #[serde(default)]
        from: Option<String>,
    },
    /** The last `lines` lines of a log named in the `logs` option (boxd, agent-box, supervisor, boxd-build, ...):
    `{name, path, text}`. */
    LogTail {
        name: String,
        #[serde(default)]
        lines: Option<usize>,
    },
    ChatRename { chat_id: String, name: String },
    /** Add an inbox item, or update the one with the same `key`: an update that changes the title or text (or any
    with `force`) makes it unread again. `{id, changed}`. */
    InboxPost {
        title: String,
        #[serde(default)]
        text: String,
        #[serde(default)]
        chat: Option<String>,
        #[serde(default)]
        source: Option<String>,
        #[serde(default)]
        key: Option<String>,
        #[serde(default)]
        force: bool,
    },
    /** Mark inbox items read: these `ids`, every item linked to `chat`, or `all`. `{read}` (rows changed). */
    InboxRead {
        #[serde(default)]
        ids: Vec<i64>,
        #[serde(default)]
        chat: Option<String>,
        #[serde(default)]
        all: bool,
    },
    /** The branch a worktree targets (its merge request's target, the diff base). */
    WorktreeSetTarget { path: String, branch: String },
    SectionCollapse { id: String, collapsed: bool },
    /** Move a chat (with its worktree or whole section, `scope`) to host `to`; this host runs bin/chat move, so
    it must reach the other end over ssh (an error says when it can't). */
    ChatMove {
        chat_id: String,
        to: String,
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        dry_run: bool,
    },
    /** Check a chat's branch (or `branch` of `repo`) out on this host with its latest WIP from its host (or
    `from`), for manual testing. */
    TestLocal {
        #[serde(default)]
        chat_id: Option<String>,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default)]
        repo: Option<String>,
        #[serde(default)]
        from: Option<String>,
    },
    /** Start the chat branch's stack here (its repo's worktree_tool `start`), detached in tmux. */
    StackStart { chat_id: String },
    /** (Re)install the daemon's hooks for an agent CLI (bin/agent-hooks). */
    HooksInstall { agent: String },
    /** Copy the personal agent setup to `host` (None: every other host with ssh) and back (bin/env-push). */
    EnvPush {
        #[serde(default)]
        host: Option<String>,
    },
    /** Current deterministic factory status snapshot (features, legs, open needs, claims, reload state). */
    FactorySnapshot,
    /** Create or update a tracked feature/section record in the factory store. */
    FactoryUpsertFeature {
        id: String,
        name: String,
        #[serde(default)]
        slug: Option<String>,
        #[serde(default)]
        section_id: Option<String>,
        #[serde(default)]
        orch_chat_id: Option<String>,
        #[serde(default)]
        orch_state: Option<String>,
        #[serde(default)]
        orch_log_entry: Option<String>,
        #[serde(default)]
        meta: Option<Value>,
    },
    /** Create or update a ticket leg; stamps `phase_since` automatically when `phase` changes. */
    FactoryUpsertLeg {
        id: String,
        feature_id: String,
        title: String,
        #[serde(default)]
        worktree_path: Option<String>,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default)]
        repo: Option<String>,
        phase: String,
        #[serde(default)]
        round: Option<u32>,
        #[serde(default)]
        mr_number: Option<u64>,
        #[serde(default)]
        mr_url: Option<String>,
        #[serde(default)]
        ci: Option<String>,
        #[serde(default)]
        worker: Option<String>,
        #[serde(default)]
        detail: Option<String>,
        #[serde(default)]
        scenarios_done: Option<u32>,
        #[serde(default)]
        scenarios_total: Option<u32>,
        #[serde(default)]
        note: Option<String>,
        #[serde(default)]
        meta: Option<Value>,
    },
    /** Persist the person's own feature card order in the Quest Rail (empty vec resets to urgency order). */
    FactoryReorderFeatures {
        #[serde(default)]
        order: Vec<String>,
    },
    /** Remove a leg from active factory tracking. */
    FactoryDeleteLeg { id: String },
    /** Remove a finished feature (and its legs/needs/claims/transitions) from active factory tracking. */
    FactoryDeleteFeature { id: String },
    /** Post or update an open Needs-you decision on a leg. */
    FactoryNeedPost {
        id: String,
        leg_id: String,
        feature_id: String,
        title: String,
        #[serde(default)]
        problem: Option<String>,
        #[serde(default)]
        options: Vec<FactoryNeedOption>,
        #[serde(default)]
        recommend: Option<String>,
    },
    /** Resolve an open Needs-you decision (and optionally advance the leg's phase atomically). */
    FactoryNeedResolve {
        id: String,
        resolution: String,
        #[serde(default)]
        next_phase: Option<String>,
        #[serde(default)]
        note: Option<String>,
    },
    /** Record which single Main Session chat proactively raised this Needs-you item. */
    FactoryNeedMarkRaised { id: String, chat_id: String },
    /** Atomically claim a leg for a worker/orchestrator pass (replaces feature-level locks). */
    FactoryClaimLeg {
        leg_id: String,
        owner: String,
        kind: String,
        #[serde(default)]
        ttl_secs: Option<f64>,
    },
    /** Release a leg claim (if `owner` is Some, only when owned by that owner). */
    FactoryReleaseLeg {
        leg_id: String,
        #[serde(default)]
        owner: Option<String>,
    },
    /** Flag (or clear) pending self-healed/rebuilt changes awaiting the person's click on Load changes. */
    FactorySetReload {
        pending: bool,
        #[serde(default)]
        note: Option<String>,
    },
    /** Request an immediate refresh/sync from the box ingester (and clear pending_reload if requested). */
    FactoryRefresh {
        #[serde(default)]
        feature_id: Option<String>,
        #[serde(default)]
        clear_reload: bool,
    },
    /** Set or clear a Main Session chat's subscription scope (`leg:<id>`, `feature:<id>`, `*`, etc.). */
    ChatSetScope {
        chat_id: String,
        #[serde(default)]
        scope: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ServerMessage {
    Response(Response),
    Event(Event),
    Ext(ExtEvent),
}

/** A request that isn't core's: a native extension's `ext.NAME.METHOD`, or the name it had when it was core's. The
same JSON line as a `Request`. */
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtRequest {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/** An event that isn't core's: `ext.NAME.EVENT`, or an old name. The same JSON line as an `Event`. */
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtEvent {
    pub event: String,
    #[serde(default)]
    pub data: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", content = "data", rename_all = "snake_case")]
pub enum Event {
    /** The whole model; small enough to resend on every change. */
    Model(Model),
    /** A Claude Code hook fired; stored in the daemon's event log as `seq`. */
    Hook(HookEvent),
    Transcript { chat_id: String, from: usize, entries: Vec<Value> },
    /** An SDK chat's reply as it's written: the assistant message so far, shaped like a transcript entry, with
    `live: true`; null once the turn ends. The transcript file gets the finished message a moment later. */
    ChatLive { chat_id: String, message: Option<Value> },
    /** An action an agent on this machine asked the app to run (its settings folder's run.json). */
    AppAction { action: Value },
    /** Asks an app whether it can take request `req_id`, before the command itself goes to one app only. Sent
    only to apps that answer it (`Configure.host_exec`). */
    HostExecOffer { req_id: String },
    /** Cross-host command execution request relayed through the connected `a.box` app. */
    HostExecRequest {
        req_id: String,
        target_host: String,
        cmd: String,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        timeout_secs: Option<u64>,
        #[serde(default)]
        env: Option<HashMap<String, String>>,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Model {
    pub host: String,
    pub ssh_host: String,
    pub projects: Vec<Project>,
    pub sections: Vec<Section>,
    pub chats: Vec<Chat>,
    pub last_seq: i64,
    /** The host's display name (`hosts.HOST.label`). */
    #[serde(default)]
    pub host_label: Option<String>,
    /** This host's transcript and WIP backup (bin/sync-worker). */
    #[serde(default)]
    pub sync: Option<SyncStatus>,
    /** The unread items of this host's inbox, newest first. */
    #[serde(default)]
    pub inbox: Vec<InboxItem>,
    /** Request IDs of mutations already reflected in this snapshot (per-connection). Older daemons omit this. */
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub applied_req_ids: Vec<u64>,
    /** Monotonic per-daemon snapshot revision for linearizable stale-snapshot fencing (0 = older daemon). */
    #[serde(default)]
    pub model_rev: u64,
    /** Deterministic factory status (features, legs, phase_since clocks, open needs, reload flag). */
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub factory: Option<FactorySnapshot>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FactorySnapshot {
    #[serde(default)]
    pub features: Vec<FactoryFeature>,
    #[serde(default)]
    pub legs: Vec<FactoryLeg>,
    #[serde(default)]
    pub needs: Vec<FactoryNeed>,
    #[serde(default)]
    pub pending_reload: bool,
    #[serde(default)]
    pub pending_reload_note: Option<String>,
    #[serde(default)]
    pub last_sync_at: f64,
    #[serde(default)]
    pub refresh_requested_at: f64,
    #[serde(default)]
    pub feature_order: Vec<String>,
    #[serde(default)]
    pub rev: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FactoryFeatureLegNode {
    pub id: String,
    pub title: String,
    pub phase: String,
    pub phase_label: String,
    pub icon: String,
    pub tone: String,
    pub step: u8,
    pub phase_since: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FactoryFeature {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub section_id: Option<String>,
    #[serde(default)]
    pub linear_url: Option<String>,
    #[serde(default)]
    pub orch_chat_id: Option<String>,
    #[serde(default)]
    pub orch_state: String,
    #[serde(default)]
    pub orch_passes: u32,
    #[serde(default)]
    pub orch_last_at: Option<f64>,
    #[serde(default)]
    pub orch_log: Vec<String>,
    /** Derived aggregate section status (e.g. "Needs decision (1)", "Not started", "In flight", "Ready to ship", "Shipped"). */
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub icon: String,
    #[serde(default)]
    pub tone: String,
    #[serde(default)]
    pub ready_count: u32,
    #[serde(default)]
    pub active_count: u32,
    #[serde(default)]
    pub needs_count: u32,
    #[serde(default)]
    pub total_count: u32,
    #[serde(default)]
    pub status_since: f64,
    #[serde(default)]
    pub leg_nodes: Vec<FactoryFeatureLegNode>,
    /** The quest journal's text, written by the orchestrator: `{at, title, summary, status, yours, next, done, names, subs, log}`. */
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quest: Option<Value>,
    /** What `bin/quest-brief` reads from the design file: `{what, summary, reward: {value, basis} | null, titles, sig}`. */
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quest_card: Option<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FactoryTransition {
    pub step: u8,
    pub phase: String,
    pub at: f64,
    #[serde(default)]
    pub duration_secs: Option<f64>,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FactoryLeg {
    pub id: String,
    pub feature_id: String,
    pub title: String,
    #[serde(default)]
    pub worktree_path: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub repo: Option<String>,
    /** Canonical phase key: queued | building | fixing | verifying | in_review | ci | needs_you | ready_to_merge | deploying | done | drift */
    pub phase: String,
    #[serde(default)]
    pub phase_label: String,
    #[serde(default)]
    pub icon: String,
    #[serde(default)]
    pub tone: String,
    pub phase_since: f64,
    pub created_at: f64,
    pub step: u8,
    #[serde(default)]
    pub round: u32,
    #[serde(default)]
    pub mr_number: Option<u64>,
    #[serde(default)]
    pub mr_url: Option<String>,
    #[serde(default)]
    pub lgtm_url: Option<String>,
    #[serde(default)]
    pub linear_url: Option<String>,
    #[serde(default)]
    pub linear_status: Option<String>,
    #[serde(default)]
    pub cursor_url: Option<String>,
    #[serde(default)]
    pub ci: Option<String>,
    #[serde(default)]
    pub ci_url: Option<String>,
    #[serde(default)]
    pub base_branch: Option<String>,
    #[serde(default)]
    pub mr_draft: bool,
    #[serde(default)]
    pub mr_approved: bool,
    #[serde(default)]
    pub review_verdict: Option<String>,
    #[serde(default)]
    pub review_stale: bool,
    #[serde(default)]
    pub open_decides: u32,
    #[serde(default)]
    pub proxies_open: u32,
    #[serde(default)]
    pub after_merge_open: u32,
    #[serde(default)]
    pub after_merge_total: u32,
    #[serde(default)]
    pub notes: Vec<String>,
    #[serde(default)]
    pub worker: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub scenarios_done: u32,
    #[serde(default)]
    pub scenarios_total: u32,
    #[serde(default)]
    pub history: Vec<FactoryTransition>,
    #[serde(default)]
    pub claim_owner: Option<String>,
    #[serde(default)]
    pub claim_kind: Option<String>,
    #[serde(default)]
    pub claim_at: Option<f64>,
    pub updated_at: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FactoryNeedOption {
    pub key: String,
    pub label: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FactoryNeed {
    pub id: String,
    pub leg_id: String,
    pub feature_id: String,
    pub title: String,
    #[serde(default)]
    pub problem: Option<String>,
    #[serde(default)]
    pub options: Vec<FactoryNeedOption>,
    #[serde(default)]
    pub recommend: Option<String>,
    pub created_at: f64,
    pub updated_at: f64,
    #[serde(default)]
    pub raised_chat: Option<String>,
    #[serde(default)]
    pub resolved_at: Option<f64>,
    #[serde(default)]
    pub resolution: Option<String>,
}

/** Something waiting for the user: posted by an agent, a script, or a chat that needs them. `rev` grows on every
update that made it unread again. */
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct InboxItem {
    pub id: i64,
    #[serde(default)]
    pub key: Option<String>,
    pub at: f64,
    pub updated_at: f64,
    pub rev: i64,
    #[serde(default)]
    pub source: Option<String>,
    pub title: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub chat: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SyncStatus {
    /** The last push failed and waits for the next turn. */
    pub pending: bool,
    /** Worktrees waiting to be snapshotted. */
    pub queued: u32,
    pub last_push_at: Option<String>,
    pub error: Option<String>,
    /** The sessions branch it pushes. */
    #[serde(default)]
    pub branch: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Project {
    pub name: String,
    pub repo: String,
    pub hue: f32,
    pub items: Vec<Worktree>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Section {
    pub id: String,
    pub name: String,
    pub collapsed: bool,
    pub items: Vec<Worktree>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Worktree {
    pub id: String,
    pub path: String,
    pub branch: Option<String>,
    pub title: String,
    pub project: String,
    pub repo: String,
    pub hue: f32,
    pub is_primary: bool,
    pub uncommitted: u32,
    pub unpushed: u32,
    pub behind: bool,
    pub mr: Option<MergeRequest>,
    /** Newest activity (a chat transcript or the last commit), unix seconds. */
    pub age: Option<f64>,
    pub chat_ids: Vec<String>,
    /** The machine it's on: a host id (the daemon's `hosts`; originally "box" or "mac"). */
    #[serde(default = "default_host")]
    pub host: String,
    /** Made outside Turtwig and super.engineering (by hand with `git worktree add`, or another tool). */
    #[serde(default)]
    pub external: bool,
    /** The branch it targets (`WorktreeSetTarget`), when one was set. */
    #[serde(default)]
    pub target_branch: Option<String>,
    /** Commits its upstream has that it doesn't. */
    #[serde(default)]
    pub behind_count: u32,
    /** Its upstream branch (`origin/x`). */
    #[serde(default)]
    pub upstream: Option<String>,
    /** The oldest commit on its branch that the base branch doesn't have: worktrees that share it grew from the same
    work. Empty when it has none; None until it has been looked up. */
    #[serde(default)]
    pub root: Option<String>,
}

fn default_host() -> String {
    "box".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MergeRequest {
    pub number: u64,
    pub url: String,
    /** opened | draft | merged | closed */
    pub state: String,
    /** passing | failing | pending */
    pub checks: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub pipeline_url: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Chat {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub host: String,
    pub status: String,
    pub dir: Option<String>,
    pub branch: Option<String>,
    pub rc_url: Option<String>,
    pub alive: bool,
    /** idle | working | waiting | stopped */
    pub state: String,
    /** The permission or question it's waiting on, from the last hook. */
    pub waiting_on: Option<Value>,
    pub last_activity: Option<f64>,
    pub tmux: String,
    /** Claude Code's prompt suggestion (the dim text in its empty input box) while idle. */
    #[serde(default)]
    pub suggestion: Option<String>,
    /** The agent CLI it runs: a key of the daemon's `agents` (claude, codex). */
    #[serde(default = "default_agent")]
    pub agent: String,
    /** The agent's own session id when it picks one (Codex); usage is filed under it. */
    #[serde(default)]
    pub session: Option<String>,
    /** The rest of its registry entry. */
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /** The orchestrator chat that started it. */
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub feature: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub forked_from: Option<String>,
    /** When its agent last started (unix seconds). */
    #[serde(default)]
    pub launched_at: Option<f64>,
    /** Its transcript file on this host. */
    #[serde(default)]
    pub transcript: Option<String>,
    /** What the agent's own status line says while it works, read from its pane. */
    #[serde(default)]
    pub status_line: Option<Activity>,
    /** Its agent shows a screen of its own (a menu like Claude Code's /artifacts) in place of its input box. */
    #[serde(default)]
    pub screen: bool,
    /** Stopped for sitting idle (`idle_stop_secs`), not by you: its tab stays, and using it resumes it. */
    #[serde(default)]
    pub paused: bool,
    /** Whether the chat skips tool permission prompts (turbo / bypass mode). */
    #[serde(default)]
    pub skip_permissions: bool,
    /** Main Session subscription scope (`leg:<id>`, `feature:<id>`, `*`, or comma-separated scopes). */
    #[serde(default)]
    pub scope: Option<String>,
    /** How its agent runs: "tui" (the interactive CLI in tmux, driven by keys) or "sdk" (Claude Code's
    stream-json mode, driven by messages and control requests). */
    #[serde(default = "default_transport")]
    pub transport: String,
    /** An SDK chat's permission mode (default | acceptEdits | plan | auto | bypassPermissions). */
    #[serde(default)]
    pub mode: Option<String>,
    /** An SDK chat's effort level (low | medium | high | xhigh), when set. */
    #[serde(default)]
    pub effort: Option<String>,
}

fn default_transport() -> String {
    "tui".into()
}

/** A working agent's status line, like Claude Code's "✻ Concocting… (4m 17s · ↓ 6.5k tokens)". */
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Activity {
    /** "Concocting" */
    pub verb: String,
    /** When the turn started, from the time it shows (unix seconds). */
    pub since: Option<f64>,
    /** "↓ 6.5k tokens" */
    pub tokens: Option<String>,
    /** When `tokens` last changed (or the line first showed): how long the agent has sent nothing. */
    pub changed_at: f64,
    /** The line's other parts ("thinking with high effort"). */
    pub notes: Vec<String>,
}

fn default_agent() -> String {
    "claude".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HookEvent {
    pub seq: i64,
    pub at: f64,
    pub event: String,
    pub session_id: Option<String>,
    pub payload: Value,
}

pub fn encode<T: Serialize>(msg: &T) -> String {
    let mut s = serde_json::to_string(msg).expect("protocol messages serialize");
    s.push('\n');
    s
}
