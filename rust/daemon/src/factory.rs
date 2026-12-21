/*! Deterministic factory status store in `boxd.db`: features, legs (with automatic `phase_since`
stamping and transition history), open Needs-you items, atomic per-leg claims (replacing
feature-level locks), and pending self-heal / reload flags. */

use agent_box_protocol::{
    FactoryFeature, FactoryFeatureLegNode, FactoryLeg, FactoryNeed, FactoryNeedOption, FactorySnapshot,
    FactoryTransition,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::{db, util};

const MAX_ORCH_LOG: usize = 60;
const MAX_LEG_HISTORY: usize = 20;
const DEFAULT_CLAIM_TTL_SECS: f64 = 14_400.0; // 4h safety cap

/** Canonical phase metadata: (step 1..=7, human label, icon name, tone). */
pub fn phase_meta(phase: &str) -> (u8, &'static str, &'static str, &'static str) {
    match phase {
        "queued" | "todo" | "waiting" => (1, "Queued", "clock", "idle"),
        "building" | "implementing" => (1, "Building", "code", "working"),
        "fixing" | "ci_fixing" => (2, "Fixing", "code", "working"),
        "verifying" | "handed_off" => (2, "Verifying", "orbit", "working"),
        "in_review" | "reviewing" => (3, "In review", "eye", "working"),
        "ci" | "ci_running" | "ready" => (4, "CI running", "gitlab", "working"),
        "for_your_review" | "final_look" => (5, "For your review", "eye", "needs"),
        "awaiting_approval" => (5, "Awaiting approval", "clock", "idle"),
        "needs_you" | "blocked" | "parked" => (5, "Needs you", "bell", "needs"),
        "ready_to_merge" | "approved" => (6, "Ready to merge", "circle-check", "done"),
        "deploying" | "merged" => (7, "Deploying", "arrow-up", "done"),
        "deployed" | "after_merge" => (7, "Deployed", "circle-check", "done"),
        "done" | "shipped" => (7, "Shipped", "circle-check", "done"),
        "drift" | "error" => (5, "Drift", "bell", "error"),
        _ => (1, "Building", "code", "working"),
    }
}

pub fn normalize_phase(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "queued" | "todo" | "waiting" => "queued",
        "building" | "implementing" => "building",
        "fixing" | "ci_fixing" => "fixing",
        "verifying" | "handed_off" | "readying" => "verifying",
        "in_review" | "reviewing" | "reviewed" => "in_review",
        "ci" | "ci_running" | "ready" => "ci",
        "for_your_review" | "final_look" => "for_your_review",
        "awaiting_approval" | "approval_requested" => "awaiting_approval",
        "needs_you" | "blocked" | "parked" | "parked_blocker" | "parked_contract" => "needs_you",
        "ready_to_merge" | "approved" => "ready_to_merge",
        "deploying" | "merged" => "deploying",
        "deployed" | "after_merge" => "deployed",
        "done" | "shipped" => "done",
        "drift" | "error" => "drift",
        _ => "building",
    }
}

pub fn init(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS factory_features (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            slug TEXT,
            section_id TEXT,
            orch_chat_id TEXT,
            orch_state TEXT NOT NULL DEFAULT 'dormant',
            orch_passes INTEGER NOT NULL DEFAULT 0,
            orch_last_at REAL,
            orch_log_json TEXT NOT NULL DEFAULT '[]',
            meta_json TEXT NOT NULL DEFAULT '{}',
            updated_at REAL NOT NULL
        );
        CREATE TABLE IF NOT EXISTS factory_legs (
            id TEXT PRIMARY KEY,
            feature_id TEXT NOT NULL,
            title TEXT NOT NULL,
            worktree_path TEXT,
            branch TEXT,
            repo TEXT,
            phase TEXT NOT NULL,
            phase_since REAL NOT NULL,
            created_at REAL NOT NULL,
            step INTEGER NOT NULL,
            round INTEGER NOT NULL DEFAULT 1,
            mr_number INTEGER,
            mr_url TEXT,
            ci TEXT,
            worker TEXT,
            detail TEXT,
            scenarios_done INTEGER NOT NULL DEFAULT 0,
            scenarios_total INTEGER NOT NULL DEFAULT 0,
            meta_json TEXT NOT NULL DEFAULT '{}',
            updated_at REAL NOT NULL
        );
        CREATE INDEX IF NOT EXISTS factory_legs_feature ON factory_legs(feature_id, updated_at);
        CREATE TABLE IF NOT EXISTS factory_transitions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            leg_id TEXT NOT NULL,
            step INTEGER NOT NULL,
            phase TEXT NOT NULL,
            at REAL NOT NULL,
            duration_secs REAL,
            note TEXT
        );
        CREATE INDEX IF NOT EXISTS factory_transitions_leg ON factory_transitions(leg_id, id DESC);
        CREATE TABLE IF NOT EXISTS factory_needs (
            id TEXT PRIMARY KEY,
            leg_id TEXT NOT NULL,
            feature_id TEXT NOT NULL,
            title TEXT NOT NULL,
            problem TEXT,
            options_json TEXT NOT NULL DEFAULT '[]',
            recommend TEXT,
            created_at REAL NOT NULL,
            updated_at REAL NOT NULL,
            raised_chat TEXT,
            resolved_at REAL,
            resolution TEXT
        );
        CREATE INDEX IF NOT EXISTS factory_needs_open ON factory_needs(resolved_at, updated_at);
        CREATE TABLE IF NOT EXISTS factory_claims (
            leg_id TEXT PRIMARY KEY,
            owner TEXT NOT NULL,
            kind TEXT NOT NULL,
            claimed_at REAL NOT NULL,
            expires_at REAL NOT NULL
        );
        CREATE TABLE IF NOT EXISTS factory_meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );",
    )?;
    // Additive migrations for existing boxd.db files.
    let _ = conn.execute("ALTER TABLE factory_features ADD COLUMN meta_json TEXT NOT NULL DEFAULT '{}'", []);
    let _ = conn.execute("ALTER TABLE factory_legs ADD COLUMN meta_json TEXT NOT NULL DEFAULT '{}'", []);
    Ok(())
}

fn merge_meta(old_json: &str, patch: Option<&Value>) -> String {
    let mut base: serde_json::Map<String, Value> = serde_json::from_str(old_json).unwrap_or_default();
    if let Some(Value::Object(m)) = patch {
        for (k, v) in m {
            if v.is_null() {
                base.remove(k);
            } else {
                base.insert(k.clone(), v.clone());
            }
        }
    }
    serde_json::to_string(&Value::Object(base)).unwrap_or_else(|_| "{}".into())
}

fn meta_get(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row("SELECT value FROM factory_meta WHERE key = ?1", params![key], |r| r.get(0))
        .optional()
        .ok()
        .flatten()
}

fn meta_set(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO factory_meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

pub fn current_rev(conn: &Connection) -> i64 {
    meta_get(conn, "rev").and_then(|s| s.parse::<i64>().ok()).unwrap_or(0)
}

fn bump_rev(conn: &Connection) -> rusqlite::Result<i64> {
    let next = current_rev(conn) + 1;
    meta_set(conn, "rev", &next.to_string())?;
    Ok(next)
}

pub struct FeatureUpsert<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub slug: Option<&'a str>,
    pub section_id: Option<&'a str>,
    pub orch_chat_id: Option<&'a str>,
    pub orch_state: Option<&'a str>,
    pub orch_log_entry: Option<&'a str>,
    pub meta: Option<&'a Value>,
}

/** Execute a write closure inside a `BEGIN IMMEDIATE` transaction (or reuse an enclosing transaction).
Acquiring the SQLite RESERVED write lock up front guarantees strict serializability / linearizability
across concurrent CLI, ingester, worker, and daemon writers while eliminating read-to-write upgrade deadlocks. */
fn with_immediate_tx<T, F>(conn: &Connection, f: F) -> rusqlite::Result<T>
where
    F: FnOnce(&Connection) -> rusqlite::Result<T>,
{
    if !conn.is_autocommit() {
        return f(conn);
    }
    conn.execute_batch("BEGIN IMMEDIATE")?;
    match f(conn) {
        Ok(v) => {
            conn.execute_batch("COMMIT")?;
            Ok(v)
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

fn registry_chats_dir() -> PathBuf {
    util::agent_home().join("state").join("registry").join("chats")
}

/** True when `chat_id` exists in `chats_dir` as a non-archived user-facing Main chat (never an orchestrator). */
pub fn is_user_main_chat_in(chats_dir: &Path, chat_id: &str) -> bool {
    if chat_id.is_empty() {
        return false;
    }
    let path = chats_dir.join(format!("{chat_id}.json"));
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("");
    if s("status") == "archived" {
        return false;
    }
    let kind = s("kind");
    let name = s("name");
    if kind == "orchestrator" || name.starts_with("Orchestrator · ") {
        return false;
    }
    let scope = s("scope");
    kind == "primary"
        || name.starts_with("Main · ")
        || name == "Meta Main"
        || scope.split(',').any(|p| {
            let p = p.trim();
            p == "*" || p.starts_with("feature:")
        })
}

pub fn validate_orch_chat_id(chats_dir: &Path, orch_chat_id: Option<&str>) -> Result<(), String> {
    if let Some(cid) = orch_chat_id.filter(|s| !s.is_empty()) {
        if is_user_main_chat_in(chats_dir, cid) {
            return Err(format!("refusing to set orch_chat_id to user-facing main chat {cid}"));
        }
    }
    Ok(())
}

pub fn upsert_feature(conn: &Connection, f: &FeatureUpsert, now: f64) -> rusqlite::Result<i64> {
    upsert_feature_with_chats_dir(conn, f, now, &registry_chats_dir())
}

pub fn upsert_feature_with_chats_dir(conn: &Connection, f: &FeatureUpsert, now: f64, chats_dir: &Path) -> rusqlite::Result<i64> {
    let incoming_orch = f.orch_chat_id.filter(|cid| !cid.is_empty() && !is_user_main_chat_in(chats_dir, cid));
    with_immediate_tx(conn, |conn| {
    let existing: Option<(Option<String>, String, u32, Option<f64>, String, String)> = conn
        .query_row(
            "SELECT orch_chat_id, orch_state, orch_passes, orch_last_at, orch_log_json, meta_json FROM factory_features WHERE id = ?1",
            params![f.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;
    let (old_orch, old_state, mut passes, mut last_at, old_log, old_meta) =
        existing.unwrap_or_else(|| (None, "dormant".into(), 0, None, "[]".into(), "{}".into()));
    let next_orch = incoming_orch.map(str::to_string).or_else(|| {
        old_orch.filter(|cid| !cid.is_empty() && !is_user_main_chat_in(chats_dir, cid))
    });
    let mut log: Vec<String> = serde_json::from_str(&old_log).unwrap_or_default();
    if let Some(entry) = f.orch_log_entry.filter(|s| !s.is_empty()) {
        log.push(entry.to_string());
        if log.len() > MAX_ORCH_LOG {
            let drain = log.len() - MAX_ORCH_LOG;
            log.drain(0..drain);
        }
        passes += 1;
        last_at = Some(now);
    }
    let state = f.orch_state.unwrap_or(old_state.as_str());
    let log_json = serde_json::to_string(&log).unwrap_or_else(|_| "[]".into());
    let meta_json = merge_meta(&old_meta, f.meta);
    conn.execute(
        "INSERT INTO factory_features (id, name, slug, section_id, orch_chat_id, orch_state, orch_passes, orch_last_at, orch_log_json, meta_json, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT(id) DO UPDATE SET
           name = excluded.name,
           slug = COALESCE(excluded.slug, factory_features.slug),
           section_id = COALESCE(excluded.section_id, factory_features.section_id),
           orch_chat_id = excluded.orch_chat_id,
           orch_state = excluded.orch_state,
           orch_passes = excluded.orch_passes,
           orch_last_at = COALESCE(excluded.orch_last_at, factory_features.orch_last_at),
           orch_log_json = excluded.orch_log_json,
           meta_json = excluded.meta_json,
           updated_at = excluded.updated_at",
        params![f.id, f.name, f.slug, f.section_id, next_orch, state, passes, last_at, log_json, meta_json, now],
    )?;
    bump_rev(conn)
    })
}

pub struct LegUpsert<'a> {
    pub id: &'a str,
    pub feature_id: &'a str,
    pub title: &'a str,
    pub worktree_path: Option<&'a str>,
    pub branch: Option<&'a str>,
    pub repo: Option<&'a str>,
    pub phase: &'a str,
    pub round: Option<u32>,
    pub mr_number: Option<u64>,
    pub mr_url: Option<&'a str>,
    pub ci: Option<&'a str>,
    pub worker: Option<&'a str>,
    pub detail: Option<&'a str>,
    pub scenarios_done: Option<u32>,
    pub scenarios_total: Option<u32>,
    pub note: Option<&'a str>,
    pub meta: Option<&'a Value>,
}

/** Upsert a leg. When `phase` changes, records the completed phase in `factory_transitions` with its exact
duration and stamps a fresh `phase_since = now`. When `phase` is unchanged, preserves `phase_since`. */
pub fn upsert_leg(conn: &Connection, l: &LegUpsert, now: f64) -> rusqlite::Result<(bool, i64)> {
    with_immediate_tx(conn, |conn| {
    let phase = normalize_phase(l.phase);
    let (step, _, _, _) = phase_meta(phase);
    // Ensure parent feature exists so feature rollups never orphan a leg.
    conn.execute(
        "INSERT OR IGNORE INTO factory_features (id, name, orch_state, orch_passes, orch_log_json, updated_at)
         VALUES (?1, ?1, 'dormant', 0, '[]', ?2)",
        params![l.feature_id, now],
    )?;

    let existing: Option<(String, f64, u8, String)> = conn
        .query_row(
            "SELECT phase, phase_since, step, meta_json FROM factory_legs WHERE id = ?1",
            params![l.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;

    let (phase_changed, phase_since, old_meta) = match existing {
        Some((ref old_phase, old_since, old_step, ref meta)) if old_phase != phase => {
            let dur = (now - old_since).max(0.0);
            conn.execute(
                "INSERT INTO factory_transitions (leg_id, step, phase, at, duration_secs, note)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![l.id, old_step, old_phase, now, dur, l.note],
            )?;
            (true, now, meta.clone())
        }
        Some((_, old_since, _, ref meta)) => (false, old_since, meta.clone()),
        None => (true, now, "{}".into()),
    };
    let meta_json = merge_meta(&old_meta, l.meta);

    conn.execute(
        "INSERT INTO factory_legs (
            id, feature_id, title, worktree_path, branch, repo, phase, phase_since, created_at,
            step, round, mr_number, mr_url, ci, worker, detail, scenarios_done, scenarios_total, meta_json, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?9)
         ON CONFLICT(id) DO UPDATE SET
            feature_id = excluded.feature_id,
            title = excluded.title,
            worktree_path = COALESCE(excluded.worktree_path, factory_legs.worktree_path),
            branch = COALESCE(excluded.branch, factory_legs.branch),
            repo = COALESCE(excluded.repo, factory_legs.repo),
            phase = excluded.phase,
            phase_since = excluded.phase_since,
            step = excluded.step,
            round = COALESCE(?11, factory_legs.round),
            mr_number = COALESCE(excluded.mr_number, factory_legs.mr_number),
            mr_url = COALESCE(excluded.mr_url, factory_legs.mr_url),
            ci = COALESCE(excluded.ci, factory_legs.ci),
            worker = COALESCE(excluded.worker, factory_legs.worker),
            detail = COALESCE(excluded.detail, factory_legs.detail),
            scenarios_done = COALESCE(?17, factory_legs.scenarios_done),
            scenarios_total = COALESCE(?18, factory_legs.scenarios_total),
            meta_json = excluded.meta_json,
            updated_at = excluded.updated_at",
        params![
            l.id,
            l.feature_id,
            l.title,
            l.worktree_path,
            l.branch,
            l.repo,
            phase,
            phase_since,
            now,
            step,
            l.round.unwrap_or(1),
            l.mr_number.map(|n| n as i64),
            l.mr_url,
            l.ci,
            l.worker,
            l.detail,
            l.scenarios_done.unwrap_or(0),
            l.scenarios_total.unwrap_or(0),
            meta_json,
        ],
    )?;
    // Preserve explicit COALESCE behavior for round/scenarios on existing rows when caller passed None.
    if existing.is_some() {
        if let Some(r) = l.round {
            let _ = conn.execute("UPDATE factory_legs SET round = ?2 WHERE id = ?1", params![l.id, r]);
        }
        if let Some(d) = l.scenarios_done {
            let _ = conn.execute("UPDATE factory_legs SET scenarios_done = ?2 WHERE id = ?1", params![l.id, d]);
        }
        if let Some(t) = l.scenarios_total {
            let _ = conn.execute("UPDATE factory_legs SET scenarios_total = ?2 WHERE id = ?1", params![l.id, t]);
        }
    }
    let rev = bump_rev(conn)?;
    Ok((phase_changed, rev))
    })
}

pub fn delete_leg(conn: &Connection, id: &str) -> rusqlite::Result<(usize, i64)> {
    with_immediate_tx(conn, |conn| {
    let n = conn.execute("DELETE FROM factory_legs WHERE id = ?1", params![id])?;
    let _ = conn.execute("DELETE FROM factory_claims WHERE leg_id = ?1", params![id]);
    let _ = conn.execute("DELETE FROM factory_needs WHERE leg_id = ?1", params![id]);
    let _ = conn.execute("DELETE FROM factory_transitions WHERE leg_id = ?1", params![id]);
    let rev = bump_rev(conn)?;
    Ok((n, rev))
    })
}

pub fn delete_feature(conn: &Connection, id: &str) -> rusqlite::Result<(usize, i64)> {
    with_immediate_tx(conn, |conn| {
    let _ = conn.execute(
        "DELETE FROM factory_claims WHERE leg_id IN (SELECT id FROM factory_legs WHERE feature_id = ?1)",
        params![id],
    );
    let _ = conn.execute(
        "DELETE FROM factory_transitions WHERE leg_id IN (SELECT id FROM factory_legs WHERE feature_id = ?1)",
        params![id],
    );
    let _ = conn.execute("DELETE FROM factory_needs WHERE feature_id = ?1", params![id]);
    let _ = conn.execute("DELETE FROM factory_legs WHERE feature_id = ?1", params![id]);
    let n = conn.execute("DELETE FROM factory_features WHERE id = ?1", params![id])?;
    if let Some(raw) = meta_get(conn, "feature_order") {
        if let Ok(mut ord) = serde_json::from_str::<Vec<String>>(&raw) {
            let before = ord.len();
            ord.retain(|x| x != id);
            if ord.len() != before {
                let _ = meta_set(conn, "feature_order", &serde_json::to_string(&ord).unwrap_or_else(|_| "[]".into()));
            }
        }
    }
    let rev = bump_rev(conn)?;
    Ok((n, rev))
    })
}

pub fn reorder_features(conn: &Connection, order: &[String]) -> rusqlite::Result<i64> {
    with_immediate_tx(conn, |conn| {
    let mut dedup: Vec<String> = Vec::with_capacity(order.len());
    for id in order {
        if !id.is_empty() && !dedup.contains(id) {
            dedup.push(id.clone());
        }
    }
    let raw = serde_json::to_string(&dedup).unwrap_or_else(|_| "[]".into());
    meta_set(conn, "feature_order", &raw)?;
    bump_rev(conn)
    })
}

pub fn need_post(
    conn: &Connection,
    id: &str,
    leg_id: &str,
    feature_id: &str,
    title: &str,
    problem: Option<&str>,
    options: &[FactoryNeedOption],
    recommend: Option<&str>,
    now: f64,
) -> rusqlite::Result<i64> {
    with_immediate_tx(conn, |conn| {
    let opts_json = serde_json::to_string(options).unwrap_or_else(|_| "[]".into());
    conn.execute(
        "INSERT INTO factory_needs (id, leg_id, feature_id, title, problem, options_json, recommend, created_at, updated_at, resolved_at, resolution)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, NULL, NULL)
         ON CONFLICT(id) DO UPDATE SET
           leg_id = excluded.leg_id,
           feature_id = excluded.feature_id,
           title = excluded.title,
           problem = excluded.problem,
           options_json = excluded.options_json,
           recommend = excluded.recommend,
           updated_at = excluded.updated_at,
           resolved_at = NULL,
           resolution = NULL",
        params![id, leg_id, feature_id, title, problem, opts_json, recommend, now],
    )?;
    bump_rev(conn)
    })
}

pub fn need_mark_raised(conn: &Connection, id: &str, chat_id: &str) -> rusqlite::Result<i64> {
    with_immediate_tx(conn, |conn| {
    conn.execute(
        "UPDATE factory_needs SET raised_chat = ?2 WHERE id = ?1 AND resolved_at IS NULL",
        params![id, chat_id],
    )?;
    bump_rev(conn)
    })
}

pub fn need_resolve(
    conn: &Connection,
    id: &str,
    resolution: &str,
    next_phase: Option<&str>,
    note: Option<&str>,
    now: f64,
) -> rusqlite::Result<(bool, i64)> {
    with_immediate_tx(conn, |conn| {
    let leg_info: Option<(String, String)> = conn
        .query_row(
            "SELECT leg_id, feature_id FROM factory_needs WHERE id = ?1 AND resolved_at IS NULL",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let n = conn.execute(
        "UPDATE factory_needs SET resolved_at = ?2, resolution = ?3, updated_at = ?2 WHERE id = ?1 AND resolved_at IS NULL",
        params![id, now, resolution],
    )?;
    if let Some((leg_id, feature_id)) = leg_info {
        let phase = next_phase.unwrap_or("fixing");
        let existing_title: String = conn
            .query_row("SELECT title FROM factory_legs WHERE id = ?1", params![&leg_id], |r| r.get(0))
            .unwrap_or_else(|_| leg_id.clone());
        let detail = note
            .map(str::to_string)
            .unwrap_or_else(|| format!("Resolved ({resolution})"));
        let _ = upsert_leg(
            conn,
            &LegUpsert {
                id: &leg_id,
                feature_id: &feature_id,
                title: &existing_title,
                worktree_path: None,
                branch: None,
                repo: None,
                phase,
                round: None,
                mr_number: None,
                mr_url: None,
                ci: None,
                worker: Some("orchestrator"),
                detail: Some(&detail),
                scenarios_done: None,
                scenarios_total: None,
                note: Some(&detail),
                meta: None,
            },
            now,
        );
    }
    let rev = bump_rev(conn)?;
    Ok((n > 0, rev))
    })
}

/** Atomically claim a leg. Fails with the current owner if another live unexpired claim holds it. */
pub fn claim_leg(
    conn: &Connection,
    leg_id: &str,
    owner: &str,
    kind: &str,
    ttl_secs: Option<f64>,
    now: f64,
) -> rusqlite::Result<Result<i64, String>> {
    with_immediate_tx(conn, |conn| {
    let ttl = ttl_secs.unwrap_or(DEFAULT_CLAIM_TTL_SECS).max(30.0);
    let expires = now + ttl;
    let existing: Option<(String, String, f64)> = conn
        .query_row(
            "SELECT owner, kind, expires_at FROM factory_claims WHERE leg_id = ?1",
            params![leg_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if let Some((cur_owner, cur_kind, cur_exp)) = existing {
        if cur_owner != owner && cur_exp > now {
            return Ok(Err(format!("leg {leg_id} claimed by {cur_owner} ({cur_kind})")));
        }
    }
    conn.execute(
        "INSERT INTO factory_claims (leg_id, owner, kind, claimed_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(leg_id) DO UPDATE SET
           owner = excluded.owner,
           kind = excluded.kind,
           claimed_at = excluded.claimed_at,
           expires_at = excluded.expires_at",
        params![leg_id, owner, kind, now, expires],
    )?;
    let rev = bump_rev(conn)?;
    Ok(Ok(rev))
    })
}

pub fn release_leg(conn: &Connection, leg_id: &str, owner: Option<&str>) -> rusqlite::Result<(usize, i64)> {
    with_immediate_tx(conn, |conn| {
    let n = match owner {
        Some(o) => conn.execute("DELETE FROM factory_claims WHERE leg_id = ?1 AND owner = ?2", params![leg_id, o])?,
        None => conn.execute("DELETE FROM factory_claims WHERE leg_id = ?1", params![leg_id])?,
    };
    let rev = bump_rev(conn)?;
    Ok((n, rev))
    })
}

pub fn set_reload(conn: &Connection, pending: bool, note: Option<&str>) -> rusqlite::Result<i64> {
    with_immediate_tx(conn, |conn| {
    meta_set(conn, "pending_reload", if pending { "1" } else { "0" })?;
    if let Some(n) = note {
        meta_set(conn, "pending_reload_note", n)?;
    } else if !pending {
        meta_set(conn, "pending_reload_note", "")?;
    }
    bump_rev(conn)
    })
}

/** The ingester's heartbeat: set after every completed sync pass, so "synced N ago" is real. */
pub fn mark_synced(conn: &Connection, now: f64) -> rusqlite::Result<i64> {
    with_immediate_tx(conn, |conn| {
        meta_set(conn, "last_sync_at", &format!("{now:.3}"))?;
        bump_rev(conn)
    })
}

pub fn request_refresh(conn: &Connection, clear_reload: bool, now: f64) -> rusqlite::Result<i64> {
    with_immediate_tx(conn, |conn| {
    meta_set(conn, "refresh_requested_at", &format!("{now:.3}"))?;
    if clear_reload {
        meta_set(conn, "pending_reload", "0")?;
        meta_set(conn, "pending_reload_note", "")?;
    }
    bump_rev(conn)
    })
}

/** Build the complete deterministic FactorySnapshot, deriving every feature's aggregate status
directly from its legs and open needs so section and leg state can never drift. */
pub fn snapshot(conn: &Connection, now: f64) -> FactorySnapshot {
    snapshot_with_chats_dir(conn, now, &registry_chats_dir())
}

pub fn snapshot_with_chats_dir(conn: &Connection, now: f64, chats_dir: &Path) -> FactorySnapshot {
    let rev = current_rev(conn);
    let pending_reload = meta_get(conn, "pending_reload").as_deref() == Some("1");
    let pending_reload_note = meta_get(conn, "pending_reload_note").filter(|s| !s.is_empty());
    let last_sync_at = meta_get(conn, "last_sync_at").and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
    let refresh_requested_at = meta_get(conn, "refresh_requested_at").and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
    let feature_order: Vec<String> = meta_get(conn, "feature_order")
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    // Active unexpired claims
    let mut claims: HashMap<String, (String, String, f64)> = HashMap::new();
    if let Ok(mut st) = conn.prepare("SELECT leg_id, owner, kind, claimed_at FROM factory_claims WHERE expires_at > ?1") {
        if let Ok(rows) = st.query_map(params![now], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, f64>(3)?))) {
            for (leg, owner, kind, at) in rows.flatten() {
                claims.insert(leg, (owner, kind, at));
            }
        }
    }

    // Recent transitions per leg
    let mut transitions: HashMap<String, Vec<FactoryTransition>> = HashMap::new();
    if let Ok(mut st) = conn.prepare("SELECT leg_id, step, phase, at, duration_secs, note FROM factory_transitions ORDER BY id DESC LIMIT 500") {
        if let Ok(rows) = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                FactoryTransition {
                    step: r.get::<_, u8>(1)?,
                    phase: r.get::<_, String>(2)?,
                    at: r.get::<_, f64>(3)?,
                    duration_secs: r.get::<_, Option<f64>>(4)?,
                    note: r.get::<_, Option<String>>(5)?,
                },
            ))
        }) {
            for (leg_id, tr) in rows.flatten() {
                let entry = transitions.entry(leg_id).or_default();
                if entry.len() < MAX_LEG_HISTORY {
                    entry.push(tr);
                }
            }
        }
    }
    for v in transitions.values_mut() {
        v.reverse();
    }

    // Open needs
    let mut needs: Vec<FactoryNeed> = vec![];
    if let Ok(mut st) = conn.prepare(
        "SELECT id, leg_id, feature_id, title, problem, options_json, recommend, created_at, updated_at, raised_chat, resolved_at, resolution
         FROM factory_needs WHERE resolved_at IS NULL ORDER BY created_at ASC",
    ) {
        if let Ok(rows) = st.query_map([], |r| {
            let opts_raw: String = r.get(5)?;
            let options: Vec<FactoryNeedOption> = serde_json::from_str(&opts_raw).unwrap_or_default();
            Ok(FactoryNeed {
                id: r.get(0)?,
                leg_id: r.get(1)?,
                feature_id: r.get(2)?,
                title: r.get(3)?,
                problem: r.get(4)?,
                options,
                recommend: r.get(6)?,
                created_at: r.get(7)?,
                updated_at: r.get(8)?,
                raised_chat: r.get(9)?,
                resolved_at: r.get(10)?,
                resolution: r.get(11)?,
            })
        }) {
            needs = rows.flatten().collect();
        }
    }

    // Legs
    let mut legs: Vec<FactoryLeg> = vec![];
    if let Ok(mut st) = conn.prepare(
        "SELECT id, feature_id, title, worktree_path, branch, repo, phase, phase_since, created_at,
                step, round, mr_number, mr_url, ci, worker, detail, scenarios_done, scenarios_total, updated_at, meta_json
         FROM factory_legs ORDER BY created_at ASC, id ASC",
    ) {
        if let Ok(rows) = st.query_map([], |r| {
            let id: String = r.get(0)?;
            let phase: String = r.get(6)?;
            let (meta_step, phase_label, icon, tone) = phase_meta(&phase);
            let step: u8 = r.get::<_, u8>(9).unwrap_or(meta_step);
            let claim = claims.get(&id);
            let meta_raw: String = r.get::<_, String>(19).unwrap_or_else(|_| "{}".into());
            let meta: Value = serde_json::from_str(&meta_raw).unwrap_or(Value::Null);
            let ms = |k: &str| meta.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
            let mb = |k: &str| meta.get(k).and_then(Value::as_bool).unwrap_or(false);
            let mu = |k: &str| meta.get(k).and_then(Value::as_u64).unwrap_or(0) as u32;
            let notes: Vec<String> = meta
                .get("notes")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string).collect())
                .unwrap_or_default();
            Ok(FactoryLeg {
                id: id.clone(),
                feature_id: r.get(1)?,
                title: r.get(2)?,
                worktree_path: r.get(3)?,
                branch: r.get(4)?,
                repo: r.get(5)?,
                phase,
                phase_label: phase_label.into(),
                icon: icon.into(),
                tone: tone.into(),
                phase_since: r.get(7)?,
                created_at: r.get(8)?,
                step,
                round: r.get(10)?,
                mr_number: r.get::<_, Option<i64>>(11)?.map(|n| n as u64),
                mr_url: r.get(12)?,
                lgtm_url: ms("lgtm_url"),
                linear_url: ms("linear_url"),
                linear_status: ms("linear_status"),
                cursor_url: ms("cursor_url"),
                ci: r.get(13)?,
                ci_url: ms("ci_url"),
                base_branch: ms("base_branch"),
                mr_draft: mb("mr_draft"),
                mr_approved: mb("mr_approved"),
                review_verdict: ms("review_verdict"),
                review_stale: mb("review_stale"),
                open_decides: mu("open_decides"),
                proxies_open: mu("proxies_open"),
                after_merge_open: mu("after_merge_open"),
                after_merge_total: mu("after_merge_total"),
                notes,
                worker: r.get(14)?,
                detail: r.get(15)?,
                scenarios_done: r.get(16)?,
                scenarios_total: r.get(17)?,
                history: transitions.remove(&id).unwrap_or_default(),
                claim_owner: claim.map(|c| c.0.clone()),
                claim_kind: claim.map(|c| c.1.clone()),
                claim_at: claim.map(|c| c.2),
                updated_at: r.get(18)?,
            })
        }) {
            legs = rows.flatten().collect();
        }
    }

    // If a leg has an open Need, its effective tone/phase reflects Needs you even before an external upsert.
    let open_need_legs: HashMap<String, f64> = needs.iter().map(|n| (n.leg_id.clone(), n.created_at)).collect();
    for l in &mut legs {
        if open_need_legs.contains_key(&l.id) && l.tone != "needs" {
            l.tone = "needs".into();
            l.icon = "bell".into();
        }
    }

    // Features with deterministically derived aggregate health & leg nodes
    let mut features: Vec<FactoryFeature> = vec![];
    if let Ok(mut st) = conn.prepare(
        "SELECT id, name, slug, section_id, orch_chat_id, orch_state, orch_passes, orch_last_at, orch_log_json, meta_json
         FROM factory_features ORDER BY updated_at DESC, id ASC",
    ) {
        if let Ok(rows) = st.query_map([], |r| {
            let log_raw: String = r.get(8)?;
            let orch_log: Vec<String> = serde_json::from_str(&log_raw).unwrap_or_default();
            let meta_raw: String = r.get::<_, String>(9).unwrap_or_else(|_| "{}".into());
            let meta: Value = serde_json::from_str(&meta_raw).unwrap_or(Value::Null);
            let linear_url = meta.get("linear_url").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
            let object = |key: &str| meta.get(key).filter(|v| v.is_object()).cloned();
            Ok(FactoryFeature {
                id: r.get(0)?,
                name: r.get(1)?,
                slug: r.get(2)?,
                section_id: r.get(3)?,
                linear_url,
                orch_chat_id: r.get(4)?,
                orch_state: r.get(5)?,
                orch_passes: r.get(6)?,
                orch_last_at: r.get(7)?,
                orch_log,
                quest: object("quest"),
                quest_card: object("quest_card"),
                ..Default::default()
            })
        }) {
            features = rows.flatten().collect();
        }
    }

    for f in &mut features {
        let flegs: Vec<&FactoryLeg> = legs.iter().filter(|l| l.feature_id == f.id && l.phase != "done").collect();
        let blocked_c = flegs.iter().filter(|l| l.phase == "needs_you" || l.phase == "drift" || open_need_legs.contains_key(&l.id)).count() as u32;
        let review_me_c = flegs.iter().filter(|l| l.phase == "for_your_review" && !open_need_legs.contains_key(&l.id)).count() as u32;
        let approval_c = flegs.iter().filter(|l| l.phase == "awaiting_approval" && !open_need_legs.contains_key(&l.id)).count() as u32;
        let working_c = flegs.iter().filter(|l| matches!(l.phase.as_str(), "queued" | "building" | "fixing" | "verifying" | "in_review" | "ci") && !open_need_legs.contains_key(&l.id)).count() as u32;
        let ready_merge_c = flegs.iter().filter(|l| l.phase == "ready_to_merge").count() as u32;
        let deploying_c = flegs.iter().filter(|l| l.phase == "deploying").count() as u32;
        let deployed_c = flegs.iter().filter(|l| l.phase == "deployed").count() as u32;

        let needs_c = blocked_c + review_me_c;
        let active_c = working_c + approval_c;
        let ready_c = ready_merge_c + deploying_c + deployed_c;
        let total_c = flegs.len() as u32;
        f.needs_count = needs_c;
        f.active_count = active_c;
        f.ready_count = ready_c;
        f.total_count = total_c;

        if total_c == 0 && !legs.iter().any(|l| l.feature_id == f.id) {
            // Nothing planned yet. "Shipped" would archive its Main chat (factory-ingest's cleanup).
            f.status = "Not started".into();
            f.tone = "idle".into();
            f.icon = "clock".into();
            f.status_since = f.orch_last_at.unwrap_or(now);
        } else if total_c == 0 {
            f.status = "Shipped".into();
            f.tone = "done".into();
            f.icon = "circle-check".into();
            f.status_since = f.orch_last_at.unwrap_or(now);
        } else if blocked_c > 0 {
            f.status = format!("Needs decision ({blocked_c})");
            f.tone = "needs".into();
            f.icon = "bell".into();
            f.status_since = flegs
                .iter()
                .filter(|l| l.phase == "needs_you" || l.phase == "drift" || open_need_legs.contains_key(&l.id))
                .map(|l| l.phase_since)
                .fold(f64::INFINITY, f64::min);
        } else if review_me_c > 0 {
            f.status = format!("For your review ({review_me_c})");
            f.tone = "needs".into();
            f.icon = "eye".into();
            f.status_since = flegs
                .iter()
                .filter(|l| l.phase == "for_your_review")
                .map(|l| l.phase_since)
                .fold(f64::INFINITY, f64::min);
        } else if working_c > 0 {
            f.status = "In flight".into();
            f.tone = "working".into();
            f.icon = "orbit".into();
            f.status_since = flegs
                .iter()
                .filter(|l| l.tone == "working" || l.tone == "idle")
                .map(|l| l.phase_since)
                .fold(f64::INFINITY, f64::min);
        } else if approval_c > 0 {
            f.status = format!("Awaiting approval ({approval_c})");
            f.tone = "idle".into();
            f.icon = "clock".into();
            f.status_since = flegs
                .iter()
                .filter(|l| l.phase == "awaiting_approval")
                .map(|l| l.phase_since)
                .fold(f64::INFINITY, f64::min);
        } else if ready_merge_c > 0 {
            f.status = "Ready to ship".into();
            f.tone = "done".into();
            f.icon = "circle-check".into();
            f.status_since = flegs.iter().filter(|l| l.phase == "ready_to_merge").map(|l| l.phase_since).fold(f64::INFINITY, f64::min);
        } else if deploying_c > 0 {
            f.status = "Deploying".into();
            f.tone = "done".into();
            f.icon = "arrow-up".into();
            f.status_since = flegs.iter().filter(|l| l.phase == "deploying").map(|l| l.phase_since).fold(f64::INFINITY, f64::min);
        } else {
            f.status = "Deployed".into();
            f.tone = "done".into();
            f.icon = "circle-check".into();
            f.status_since = flegs.iter().map(|l| l.phase_since).fold(f64::INFINITY, f64::min);
        }
        if !f.status_since.is_finite() {
            f.status_since = now;
        }
        f.leg_nodes = flegs
            .iter()
            .map(|l| FactoryFeatureLegNode {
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

    // Self-heal any legacy DB row where orch_chat_id points to a user-facing Main chat.
    for feat in &mut features {
        if let Some(ref cid) = feat.orch_chat_id {
            if is_user_main_chat_in(chats_dir, cid) {
                let _ = conn.execute(
                    "UPDATE factory_features SET orch_chat_id = NULL WHERE id = ?1 AND orch_chat_id = ?2",
                    params![feat.id, cid],
                );
                feat.orch_chat_id = None;
            }
        }
    }

    FactorySnapshot {
        features,
        legs,
        needs,
        pending_reload,
        pending_reload_note,
        last_sync_at,
        refresh_requested_at,
        feature_order,
        rev,
    }
}

/** `agent-boxd factory <cmd>` CLI (reads JSON on stdin for write commands, works even when daemon is down). */
pub fn cli(args: &[String]) -> i32 {
    let conn = match db::open() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("factory: {e}");
            return 1;
        }
    };
    let read_stdin = || -> Value {
        let mut s = String::new();
        let _ = std::io::stdin().read_to_string(&mut s);
        serde_json::from_str(&s).unwrap_or(Value::Null)
    };
    let now = util::now();
    match args.first().map(String::as_str) {
        Some("snapshot") => {
            println!("{}", serde_json::to_string(&snapshot(&conn, now)).unwrap_or_else(|_| "{}".into()));
            0
        }
        Some("upsert-feature") => {
            let v = read_stdin();
            let s = |k: &str| v.get(k).and_then(Value::as_str);
            let (Some(id), Some(name)) = (s("id"), s("name")) else {
                eprintln!("factory upsert-feature: needs id and name");
                return 2;
            };
            if let Err(e) = validate_orch_chat_id(&registry_chats_dir(), s("orch_chat_id")) {
                eprintln!("factory upsert-feature: {e}");
                return 2;
            }
            match upsert_feature(
                &conn,
                &FeatureUpsert {
                    id,
                    name,
                    slug: s("slug"),
                    section_id: s("section_id"),
                    orch_chat_id: s("orch_chat_id"),
                    orch_state: s("orch_state"),
                    orch_log_entry: s("orch_log_entry"),
                    meta: v.get("meta"),
                },
                now,
            ) {
                Ok(rev) => {
                    println!("{}", json!({"ok": true, "rev": rev}));
                    0
                }
                Err(e) => {
                    eprintln!("factory upsert-feature: {e}");
                    1
                }
            }
        }
        Some("upsert-leg") => {
            let v = read_stdin();
            let s = |k: &str| v.get(k).and_then(Value::as_str);
            let u = |k: &str| v.get(k).and_then(Value::as_u64);
            let (Some(id), Some(feature_id), Some(title), Some(phase)) =
                (s("id"), s("feature_id"), s("title"), s("phase"))
            else {
                eprintln!("factory upsert-leg: needs id, feature_id, title, phase");
                return 2;
            };
            match upsert_leg(
                &conn,
                &LegUpsert {
                    id,
                    feature_id,
                    title,
                    worktree_path: s("worktree_path"),
                    branch: s("branch"),
                    repo: s("repo"),
                    phase,
                    round: u("round").map(|n| n as u32),
                    mr_number: u("mr_number"),
                    mr_url: s("mr_url"),
                    ci: s("ci"),
                    worker: s("worker"),
                    detail: s("detail"),
                    scenarios_done: u("scenarios_done").map(|n| n as u32),
                    scenarios_total: u("scenarios_total").map(|n| n as u32),
                    note: s("note"),
                    meta: v.get("meta"),
                },
                now,
            ) {
                Ok((changed, rev)) => {
                    println!("{}", json!({"ok": true, "phase_changed": changed, "rev": rev}));
                    0
                }
                Err(e) => {
                    eprintln!("factory upsert-leg: {e}");
                    1
                }
            }
        }
        Some("delete-leg") => {
            let Some(id) = args.get(1) else {
                eprintln!("factory delete-leg ID");
                return 2;
            };
            match delete_leg(&conn, id) {
                Ok((deleted, rev)) => {
                    println!("{}", json!({"ok": true, "deleted": deleted, "rev": rev}));
                    0
                }
                Err(e) => {
                    eprintln!("factory delete-leg: {e}");
                    1
                }
            }
        }
        Some("delete-feature") => {
            let Some(id) = args.get(1) else {
                eprintln!("factory delete-feature ID");
                return 2;
            };
            match delete_feature(&conn, id) {
                Ok((deleted, rev)) => {
                    println!("{}", json!({"ok": true, "deleted": deleted, "rev": rev}));
                    0
                }
                Err(e) => {
                    eprintln!("factory delete-feature: {e}");
                    1
                }
            }
        }
        Some("need-post") => {
            let v = read_stdin();
            let s = |k: &str| v.get(k).and_then(Value::as_str);
            let (Some(id), Some(leg_id), Some(feature_id), Some(title)) =
                (s("id"), s("leg_id"), s("feature_id"), s("title"))
            else {
                eprintln!("factory need-post: needs id, leg_id, feature_id, title");
                return 2;
            };
            let options: Vec<FactoryNeedOption> = v
                .get("options")
                .and_then(|o| serde_json::from_value(o.clone()).ok())
                .unwrap_or_default();
            match need_post(&conn, id, leg_id, feature_id, title, s("problem"), &options, s("recommend"), now) {
                Ok(rev) => {
                    println!("{}", json!({"ok": true, "rev": rev}));
                    0
                }
                Err(e) => {
                    eprintln!("factory need-post: {e}");
                    1
                }
            }
        }
        Some("need-resolve") => {
            let v = read_stdin();
            let s = |k: &str| v.get(k).and_then(Value::as_str);
            let (Some(id), Some(resolution)) = (s("id"), s("resolution")) else {
                eprintln!("factory need-resolve: needs id and resolution");
                return 2;
            };
            match need_resolve(&conn, id, resolution, s("next_phase"), s("note"), now) {
                Ok((resolved, rev)) => {
                    println!("{}", json!({"ok": true, "resolved": resolved, "rev": rev}));
                    0
                }
                Err(e) => {
                    eprintln!("factory need-resolve: {e}");
                    1
                }
            }
        }
        Some("need-raised") => {
            let (Some(id), Some(chat_id)) = (args.get(1), args.get(2)) else {
                eprintln!("factory need-raised ID CHAT_ID");
                return 2;
            };
            match need_mark_raised(&conn, id, chat_id) {
                Ok(rev) => {
                    println!("{}", json!({"ok": true, "rev": rev}));
                    0
                }
                Err(e) => {
                    eprintln!("factory need-raised: {e}");
                    1
                }
            }
        }
        Some("claim") => {
            let v = read_stdin();
            let s = |k: &str| v.get(k).and_then(Value::as_str);
            let (Some(leg_id), Some(owner), Some(kind)) = (s("leg_id"), s("owner"), s("kind")) else {
                eprintln!("factory claim: needs leg_id, owner, kind");
                return 2;
            };
            let ttl = v.get("ttl_secs").and_then(Value::as_f64);
            match claim_leg(&conn, leg_id, owner, kind, ttl, now) {
                Ok(Ok(rev)) => {
                    println!("{}", json!({"ok": true, "rev": rev}));
                    0
                }
                Ok(Err(why)) => {
                    println!("{}", json!({"ok": false, "error": why}));
                    3
                }
                Err(e) => {
                    eprintln!("factory claim: {e}");
                    1
                }
            }
        }
        Some("release") => {
            let Some(leg_id) = args.get(1) else {
                eprintln!("factory release LEG_ID [OWNER]");
                return 2;
            };
            match release_leg(&conn, leg_id, args.get(2).map(String::as_str)) {
                Ok((released, rev)) => {
                    println!("{}", json!({"ok": true, "released": released, "rev": rev}));
                    0
                }
                Err(e) => {
                    eprintln!("factory release: {e}");
                    1
                }
            }
        }
        Some("set-reload") => {
            let v = read_stdin();
            let pending = v.get("pending").and_then(Value::as_bool).unwrap_or(false);
            let note = v.get("note").and_then(Value::as_str);
            match set_reload(&conn, pending, note) {
                Ok(rev) => {
                    println!("{}", json!({"ok": true, "rev": rev}));
                    0
                }
                Err(e) => {
                    eprintln!("factory set-reload: {e}");
                    1
                }
            }
        }
        Some("synced") => match mark_synced(&conn, now) {
            Ok(rev) => {
                println!("{}", json!({"ok": true, "rev": rev}));
                0
            }
            Err(e) => {
                eprintln!("factory synced: {e}");
                1
            }
        },
        Some("refresh") => {
            let clear = args.iter().any(|a| a == "--clear-reload");
            match request_refresh(&conn, clear, now) {
                Ok(rev) => {
                    println!("{}", json!({"ok": true, "rev": rev}));
                    0
                }
                Err(e) => {
                    eprintln!("factory refresh: {e}");
                    1
                }
            }
        }
        Some("reorder-features") => {
            let v = read_stdin();
            let order: Vec<String> = v
                .get("order")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            match reorder_features(&conn, &order) {
                Ok(rev) => {
                    println!("{}", json!({"ok": true, "rev": rev}));
                    0
                }
                Err(e) => {
                    eprintln!("factory reorder-features: {e}");
                    1
                }
            }
        }
        _ => {
            eprintln!("usage: agent-boxd factory snapshot | upsert-feature | upsert-leg | delete-leg | delete-feature | need-post | need-resolve | need-raised | claim | release | set-reload | refresh");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem_db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        init(&c).unwrap();
        c
    }

    #[test]
    fn phase_since_preserves_same_phase_and_records_transition_on_change() {
        let c = mem_db();
        upsert_feature(&c, &FeatureUpsert { id: "f1", name: "Email Routing", slug: Some("email"), section_id: None, orch_chat_id: None, orch_state: None, orch_log_entry: None, meta: None }, 100.0).unwrap();
        let (changed1, _) = upsert_leg(&c, &LegUpsert {
            id: "leg-1", feature_id: "f1", title: "sign-in hold", worktree_path: Some("/wt/1"),
            branch: Some("me/email/1"), repo: Some("orchard"), phase: "building", round: Some(1),
            mr_number: None, mr_url: None, ci: None, worker: Some("impl"), detail: Some("coding"),
            scenarios_done: None, scenarios_total: None, note: None, meta: None,
        }, 100.0).unwrap();
        assert!(changed1);

        // Same phase later -> phase_since stays 100.0
        let (changed2, _) = upsert_leg(&c, &LegUpsert {
            id: "leg-1", feature_id: "f1", title: "sign-in hold", worktree_path: None,
            branch: None, repo: None, phase: "building", round: None,
            mr_number: Some(42), mr_url: None, ci: None, worker: None, detail: Some("pushing"),
            scenarios_done: None, scenarios_total: None, note: None, meta: None,
        }, 160.0).unwrap();
        assert!(!changed2);
        let snap = snapshot(&c, 160.0);
        assert_eq!(snap.legs[0].phase_since, 100.0);
        assert_eq!(snap.legs[0].mr_number, Some(42));
        assert!(snap.legs[0].history.is_empty());

        // Move to verifying -> stamps phase_since=220.0 and records 120s building history
        let (changed3, _) = upsert_leg(&c, &LegUpsert {
            id: "leg-1", feature_id: "f1", title: "sign-in hold", worktree_path: None,
            branch: None, repo: None, phase: "verifying", round: None,
            mr_number: None, mr_url: None, ci: None, worker: Some("cursor:1"), detail: Some("2/3"),
            scenarios_done: Some(2), scenarios_total: Some(3), note: Some("handed off"), meta: None,
        }, 220.0).unwrap();
        assert!(changed3);
        let snap = snapshot(&c, 225.0);
        assert_eq!(snap.legs[0].phase, "verifying");
        assert_eq!(snap.legs[0].phase_since, 220.0);
        assert_eq!(snap.legs[0].scenarios_done, 2);
        assert_eq!(snap.legs[0].scenarios_total, 3);
        assert_eq!(snap.legs[0].history.len(), 1);
        assert_eq!(snap.legs[0].history[0].phase, "building");
        assert_eq!(snap.legs[0].history[0].duration_secs, Some(120.0));
    }

    #[test]
    fn feature_status_derives_from_legs_and_needs_resolution() {
        let c = mem_db();
        upsert_feature(&c, &FeatureUpsert { id: "f1", name: "Email", slug: None, section_id: None, orch_chat_id: None, orch_state: None, orch_log_entry: None, meta: None }, 10.0).unwrap();
        upsert_leg(&c, &LegUpsert {
            id: "l1", feature_id: "f1", title: "approvals", worktree_path: None, branch: None, repo: None,
            phase: "needs_you", round: Some(1), mr_number: None, mr_url: None, ci: None, worker: None,
            detail: None, scenarios_done: None, scenarios_total: None, note: None, meta: None,
        }, 10.0).unwrap();
        upsert_leg(&c, &LegUpsert {
            id: "l2", feature_id: "f1", title: "metrics", worktree_path: None, branch: None, repo: None,
            phase: "ready_to_merge", round: Some(1), mr_number: None, mr_url: None, ci: None, worker: None,
            detail: None, scenarios_done: None, scenarios_total: None, note: None, meta: None,
        }, 12.0).unwrap();
        need_post(&c, "n1", "l1", "f1", "Require magic link?", None, &[FactoryNeedOption { key: "a".into(), label: "Yes".into() }], Some("a"), 15.0).unwrap();

        let s1 = snapshot(&c, 20.0);
        assert_eq!(s1.features[0].status, "Needs decision (1)");
        assert_eq!(s1.features[0].ready_count, 1);
        assert_eq!(s1.features[0].needs_count, 1);
        assert_eq!(s1.needs.len(), 1);

        need_resolve(&c, "n1", "a", Some("ready_to_merge"), Some("Approved"), 25.0).unwrap();
        let s2 = snapshot(&c, 30.0);
        assert!(s2.needs.is_empty());
        assert_eq!(s2.features[0].status, "Ready to ship");
        assert_eq!(s2.features[0].ready_count, 2);
    }

    #[test]
    fn a_quest_without_legs_is_not_started_and_one_with_all_legs_done_is_shipped() {
        let c = mem_db();
        for id in ["new", "done"] {
            upsert_feature(&c, &FeatureUpsert { id, name: id, slug: None, section_id: None, orch_chat_id: None, orch_state: None, orch_log_entry: None, meta: None }, 10.0).unwrap();
        }
        upsert_leg(&c, &LegUpsert {
            id: "l1", feature_id: "done", title: "leg", worktree_path: None, branch: None, repo: None,
            phase: "done", round: None, mr_number: None, mr_url: None, ci: None, worker: None,
            detail: None, scenarios_done: None, scenarios_total: None, note: None, meta: None,
        }, 10.0).unwrap();
        let s = snapshot(&c, 20.0);
        let status = |id: &str| s.features.iter().find(|f| f.id == id).unwrap().status.clone();
        assert_eq!((status("new"), status("done")), ("Not started".into(), "Shipped".into()));
    }

    #[test]
    fn per_leg_claims_prevent_collision_and_allow_takeover_after_expiry() {
        let c = mem_db();
        assert!(claim_leg(&c, "l1", "worker-1", "implement", Some(60.0), 100.0).unwrap().is_ok());
        assert!(claim_leg(&c, "l1", "worker-2", "fix", Some(60.0), 120.0).unwrap().is_err());
        // Same owner refreshes cleanly
        assert!(claim_leg(&c, "l1", "worker-1", "implement", Some(60.0), 120.0).unwrap().is_ok());
        // Expired claim allows takeover
        assert!(claim_leg(&c, "l1", "worker-2", "fix", Some(60.0), 200.0).unwrap().is_ok());
        // Release by wrong owner does nothing
        assert_eq!(release_leg(&c, "l1", Some("worker-1")).unwrap().0, 0);
        assert_eq!(release_leg(&c, "l1", Some("worker-2")).unwrap().0, 1);
    }

    #[test]
    fn concurrent_immediate_tx_claims_are_linearizable_and_deadlock_free() {
        let dir = std::env::temp_dir().join(format!("abx-factory-lin-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let db_file = dir.join("boxd.db");
        {
            let c = Connection::open(&db_file).unwrap();
            c.pragma_update(None, "journal_mode", "WAL").unwrap();
            init(&c).unwrap();
        }
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let wins = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut threads = vec![];
        for i in 0..8 {
            let db_file = db_file.clone();
            let barrier = barrier.clone();
            let wins = wins.clone();
            threads.push(std::thread::spawn(move || {
                let c = Connection::open(&db_file).unwrap();
                c.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
                barrier.wait();
                let res = claim_leg(&c, "contended-leg", &format!("worker-{i}"), "fix", Some(120.0), 1000.0)
                    .expect("no SQLITE_BUSY deadlock");
                if res.is_ok() {
                    wins.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            }));
        }
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(wins.load(std::sync::atomic::Ordering::SeqCst), 1, "exactly one concurrent worker wins atomic claim");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rich_meta_fields_and_feature_order_persist_and_migrate() {
        let c = mem_db();
        let fmeta = json!({ "linear_url": "https://linear.app/example/issue/ABC-1" });
        upsert_feature(&c, &FeatureUpsert {
            id: "ABC-1", name: "Frost alerts", slug: Some("frost-alerts"),
            section_id: None, orch_chat_id: None, orch_state: None, orch_log_entry: None, meta: Some(&fmeta),
        }, 10.0).unwrap();
        let lmeta = json!({
            "lgtm_url": "https://review.example.com/open?url=https%3A%2F%2Fgitlab.com%2Fexample%2F-%2Fmerge_requests%2F101",
            "linear_url": "https://linear.app/example/issue/ABC-3",
            "linear_status": "Reviewing",
            "cursor_url": "https://cursor.com/agents/bc-123",
            "ci_url": "https://review.example.com/open?url=https%3A%2F%2Fgitlab.com%2Fexample%2F-%2Fpipelines%2F99",
            "base_branch": "stacked: ABC-2",
            "mr_draft": false,
            "mr_approved": true,
            "review_verdict": "clean",
            "review_stale": false,
            "open_decides": 0,
            "after_merge_open": 2,
            "after_merge_total": 3,
            "notes": ["Linear 'Reviewing' matches MR", "F3 not_fixed"]
        });
        upsert_leg(&c, &LegUpsert {
            id: "ABC-3", feature_id: "ABC-1", title: "warn the night before",
            worktree_path: None, branch: Some("me/frost/1"), repo: Some("orchard"), phase: "ready_to_merge",
            round: Some(2), mr_number: Some(101), mr_url: Some("https://gitlab.com/example/-/merge_requests/101"),
            ci: Some("success"), worker: None, detail: Some("ready: approved"),
            scenarios_done: None, scenarios_total: None, note: None, meta: Some(&lmeta),
        }, 20.0).unwrap();
        reorder_features(&c, &["ABC-1".into(), "ABC-9".into()]).unwrap();

        let snap = snapshot(&c, 30.0);
        assert_eq!(snap.feature_order, vec!["ABC-1", "ABC-9"]);
        assert_eq!(snap.features[0].linear_url.as_deref(), Some("https://linear.app/example/issue/ABC-1"));
        let leg = &snap.legs[0];
        assert!(leg.lgtm_url.as_deref().unwrap().starts_with("https://review.example.com/open?url="));
        assert_eq!(leg.linear_url.as_deref(), Some("https://linear.app/example/issue/ABC-3"));
        assert_eq!(leg.linear_status.as_deref(), Some("Reviewing"));
        assert_eq!(leg.cursor_url.as_deref(), Some("https://cursor.com/agents/bc-123"));
        assert_eq!(leg.base_branch.as_deref(), Some("stacked: ABC-2"));
        assert!(leg.mr_approved);
        assert_eq!(leg.review_verdict.as_deref(), Some("clean"));
        assert_eq!(leg.after_merge_open, 2);
        assert_eq!(leg.after_merge_total, 3);
        assert_eq!(leg.notes.len(), 2);

        // Delete feature prunes feature_order too
        delete_feature(&c, "ABC-1").unwrap();
        let snap2 = snapshot(&c, 40.0);
        assert_eq!(snap2.feature_order, vec!["ABC-9"]);
    }

    #[test]
    fn orch_chat_id_rejects_and_heals_user_main_chat_collision() {
        let c = mem_db();
        let dir = std::env::temp_dir().join(format!("abx-factory-orch-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let main_id = "e7aa07f3-2846-4d27-ac1b-3581cf7a2b54";
        let orch_id = "11111111-2222-3333-4444-555555555555";
        std::fs::write(
            dir.join(format!("{main_id}.json")),
            json!({
                "id": main_id,
                "name": "Main · Frost alerts",
                "kind": "feature",
                "scope": "feature:frost-alerts",
                "status": "running"
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.join(format!("{orch_id}.json")),
            json!({
                "id": orch_id,
                "name": "Orchestrator · Frost alerts",
                "kind": "primary",
                "scope": "feature:frost-alerts",
                "status": "running"
            })
            .to_string(),
        )
        .unwrap();

        assert!(is_user_main_chat_in(&dir, main_id));
        assert!(!is_user_main_chat_in(&dir, orch_id));
        assert!(validate_orch_chat_id(&dir, Some(main_id)).is_err());
        assert!(validate_orch_chat_id(&dir, Some(orch_id)).is_ok());

        // upsert_feature_with_chats_dir must drop colliding main_id, and snapshot_with_chats_dir heals legacy DB rows.
        upsert_feature_with_chats_dir(
            &c,
            &FeatureUpsert {
                id: "frost-alerts",
                name: "Frost alerts",
                slug: None,
                section_id: None,
                orch_chat_id: Some(main_id),
                orch_state: Some("working"),
                orch_log_entry: None,
                meta: None,
            },
            10.0,
            &dir,
        )
        .unwrap();
        let snap1 = snapshot_with_chats_dir(&c, 11.0, &dir);
        assert_eq!(snap1.features[0].orch_chat_id, None);

        c.execute(
            "UPDATE factory_features SET orch_chat_id = ?1 WHERE id = 'frost-alerts'",
            params![main_id],
        )
        .unwrap();
        let snap2 = snapshot_with_chats_dir(&c, 12.0, &dir);
        assert_eq!(snap2.features[0].orch_chat_id, None);
        let stored: Option<String> = c
            .query_row("SELECT orch_chat_id FROM factory_features WHERE id = 'frost-alerts'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(stored, None);

        // A genuine live orchestrator chat ("Orchestrator · ...") is preserved.
        upsert_feature_with_chats_dir(
            &c,
            &FeatureUpsert {
                id: "frost-alerts",
                name: "Frost alerts",
                slug: None,
                section_id: None,
                orch_chat_id: Some(orch_id),
                orch_state: Some("live"),
                orch_log_entry: None,
                meta: None,
            },
            13.0,
            &dir,
        )
        .unwrap();
        let snap3 = snapshot_with_chats_dir(&c, 14.0, &dir);
        assert_eq!(snap3.features[0].orch_chat_id.as_deref(), Some(orch_id));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
