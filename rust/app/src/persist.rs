/*! Non-blocking background persistence and local disk caches (transcripts, history, UI state).

All writes are coalesced per target path on a single background thread using atomic temp-file
renames, so the GPUI UI thread never blocks on disk I/O during typing, tab switches, or script bursts. */

use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, LazyLock, Mutex};

const MAX_CACHED_TRANSCRIPTS: usize = 120;

struct Writer {
    pending: Mutex<HashMap<PathBuf, Vec<u8>>>,
    wake: Condvar,
}

static WRITER: LazyLock<Writer> = LazyLock::new(|| {
    let w = Writer { pending: Mutex::new(HashMap::new()), wake: Condvar::new() };
    std::thread::Builder::new()
        .name("abox-persist".into())
        .spawn(|| {
            let mut transcript_writes = 0usize;
            loop {
                let batch = {
                    let mut map = WRITER.pending.lock().unwrap();
                    while map.is_empty() {
                        map = WRITER.wake.wait(map).unwrap();
                    }
                    std::mem::take(&mut *map)
                };
                for (path, bytes) in batch {
                    if let Some(parent) = path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
                    tmp_name.push(".tmp");
                    let tmp = path.with_file_name(tmp_name);
                    if std::fs::write(&tmp, &bytes).is_ok() {
                        let _ = std::fs::rename(&tmp, &path);
                    }
                    if path.parent().and_then(|p| p.file_name()).is_some_and(|n| n == "transcripts") {
                        transcript_writes += 1;
                        if transcript_writes % 20 == 0 {
                            if let Some(dir) = path.parent() {
                                prune_dir(dir, MAX_CACHED_TRANSCRIPTS);
                            }
                        }
                    }
                }
            }
        })
        .ok();
    w
});

/** Enqueues an atomic write to `path` on the background thread; repeated writes to the same path
before the writer wakes collapse into a single write of the newest bytes. */
pub(crate) fn write_async(path: PathBuf, bytes: impl Into<Vec<u8>>) {
    let mut map = WRITER.pending.lock().unwrap();
    map.insert(path, bytes.into());
    WRITER.wake.notify_one();
}

/** Flush helper for tests: waits briefly until `path` is no longer queued. */
#[cfg(test)]
fn flush_path(path: &Path) {
    for _ in 0..100 {
        if !WRITER.pending.lock().unwrap().contains_key(path) {
            std::thread::sleep(std::time::Duration::from_millis(10));
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn prune_dir(dir: &Path, keep: usize) {
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "json") {
                let mtime = e.metadata().ok()?.modified().ok()?;
                Some((mtime, p))
            } else {
                None
            }
        })
        .collect();
    if files.len() <= keep {
        return;
    }
    files.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, old) in files.into_iter().skip(keep) {
        let _ = std::fs::remove_file(old);
    }
}

fn safe_filename(id: &str) -> String {
    id.chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' })
        .collect()
}

pub(crate) fn transcript_cache_dir() -> PathBuf {
    crate::settings::dir().join("cache").join("transcripts")
}

pub(crate) fn transcript_path(dir: &Path, chat_id: &str) -> PathBuf {
    dir.join(format!("{}.json", safe_filename(chat_id)))
}

/** Loads a cached transcript tail `(start_line, entries)` from disk, if present. */
pub(crate) fn load_transcript(chat_id: &str) -> Option<(usize, Vec<Value>)> {
    load_transcript_from(&transcript_cache_dir(), chat_id)
}

pub(crate) fn load_transcript_from(dir: &Path, chat_id: &str) -> Option<(usize, Vec<Value>)> {
    let text = std::fs::read_to_string(transcript_path(dir, chat_id)).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let start = v.get("start")?.as_u64()? as usize;
    let entries = v.get("entries")?.as_array()?.clone();
    Some((start, entries))
}

/** Saves a chat's recent transcript tail asynchronously. */
pub(crate) fn save_transcript(chat_id: &str, start: usize, entries: Vec<Value>) {
    save_transcript_to(&transcript_cache_dir(), chat_id, start, entries);
}

pub(crate) fn save_transcript_to(dir: &Path, chat_id: &str, start: usize, entries: Vec<Value>) {
    if entries.is_empty() {
        return;
    }
    let payload = json!({ "start": start, "entries": entries });
    if let Ok(bytes) = serde_json::to_vec(&payload) {
        write_async(transcript_path(dir, chat_id), bytes);
    }
}

pub(crate) fn remove_transcript(chat_id: &str) {
    let p = transcript_path(&transcript_cache_dir(), chat_id);
    WRITER.pending.lock().unwrap().remove(&p);
    let _ = std::fs::remove_file(p);
}

fn history_cache_path() -> PathBuf {
    crate::settings::dir().join("cache").join("history.json")
}

pub(crate) fn load_history() -> Vec<Value> {
    std::fs::read_to_string(history_cache_path())
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<Value>>(&t).ok())
        .unwrap_or_default()
}

pub(crate) fn save_history(items: &[Value]) {
    if let Ok(bytes) = serde_json::to_vec(items) {
        write_async(history_cache_path(), bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_cache_roundtrips_and_sanitizes_ids() {
        let dir = std::env::temp_dir().join(format!("abox-persist-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let id = "sub:parent/chat:agent-1";
        let entries = vec![
            json!({"type": "user", "message": {"role": "user", "content": "hi"}}),
            json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": "hello"}]}}),
        ];
        save_transcript_to(&dir, id, 40, entries.clone());
        flush_path(&transcript_path(&dir, id));
        let loaded = load_transcript_from(&dir, id);
        assert_eq!(loaded, Some((40, entries)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
