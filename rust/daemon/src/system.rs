/*! What this machine has left: CPU, memory and disk, for the app's system meters. In a container (the Coder
box) CPU and memory are the cgroup's: its CPU quota and memory limit, not the host's. */

use serde_json::{json, Value};
use std::sync::Mutex;
use std::time::Instant;
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System};

struct State {
    sys: System,
    /** The cgroup's CPU time at the last call, and when. */
    cgroup_cpu: Option<(u64, Instant)>,
    /** When processes were last read (their CPU use is the difference since). */
    procs_at: Option<Instant>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/** `{cpu: {percent, cores, load}, memory: {used, total, percent, swap_used, swap_total}, disks: [{name, path,
used, total, free, percent}], container, top?: {cpu: [..], memory: [..]}}`. `detail` adds the busiest processes. */
pub fn snapshot(detail: bool) -> Value {
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let first = guard.is_none();
    if first {
        match System::new_with_specifics(RefreshKind::nothing()) {
            Ok(sys) => *guard = Some(State { sys, cgroup_cpu: None, procs_at: None }),
            Err(e) => return json!({"error": e.to_string()}),
        }
    }
    let Some(state) = guard.as_mut() else { return json!({"error": "no system info"}) };
    let cg = cgroup();
    // CPU use is a difference between two readings: the first call takes two.
    if first {
        state.sys.refresh_cpu_usage();
        if let Some(c) = &cg {
            state.cgroup_cpu = c.usage_usec().map(|u| (u, Instant::now()));
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    state.sys.refresh_cpu_usage();
    state.sys.refresh_memory();
    let load = System::load_average().map(|l| json!([l.one, l.five, l.fifteen])).unwrap_or(Value::Null);
    let mut cpu = json!({"percent": state.sys.global_cpu_usage(), "cores": state.sys.cpus().len(), "load": load});
    let total = state.sys.total_memory();
    let mut memory = json!({"used": state.sys.used_memory(), "total": total, "swap_used": state.sys.used_swap(), "swap_total": state.sys.total_swap()});
    if let Some(c) = &cg {
        if let Some(cores) = c.cores() {
            cpu["cores"] = json!(cores);
        }
        if let Some(now) = c.usage_usec() {
            let at = Instant::now();
            if let Some((then, when)) = state.cgroup_cpu {
                let secs = at.duration_since(when).as_secs_f64();
                let cores = c.cores().unwrap_or(state.sys.cpus().len() as f64);
                if secs > 0. && cores > 0. {
                    cpu["percent"] = json!(((now.saturating_sub(then)) as f64 / 1e6 / secs / cores * 100.).min(100.));
                }
            }
            state.cgroup_cpu = Some((now, at));
        }
        if let (Some(limit), Some(used)) = (c.memory_max(), c.memory_used()) {
            memory["total"] = json!(limit);
            memory["used"] = json!(used);
        }
    }
    let pct = |u: u64, t: u64| if t == 0 { 0. } else { u as f64 * 100. / t as f64 };
    memory["percent"] = json!(pct(memory["used"].as_u64().unwrap_or(0), memory["total"].as_u64().unwrap_or(0)));
    let mut out = json!({"cpu": cpu, "memory": memory, "disks": disks(), "container": cg.is_some()});
    if detail {
        let kind = ProcessRefreshKind::nothing().with_cpu().with_memory();
        if state.procs_at.is_none_or(|t| t.elapsed().as_secs() > 30) {
            state.sys.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        state.sys.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
        state.procs_at = Some(Instant::now());
        let cores = out["cpu"]["cores"].as_f64().unwrap_or(1.).max(1.);
        // By program: a browser's dozens of helpers, or every claude, count as one.
        let mut by: std::collections::HashMap<String, (f64, u64, u32)> = std::collections::HashMap::new();
        for p in state.sys.processes().values().filter(|p| p.thread_kind().is_none()) {
            let e = by.entry(p.name().to_string_lossy().into_owned()).or_default();
            e.0 += p.cpu_usage() as f64 / cores;
            e.1 += p.memory();
            e.2 += 1;
        }
        let mut procs: Vec<(String, f64, u64, u32)> = by.into_iter().map(|(n, (c, m, k))| (n, c, m, k)).collect();
        let row = |p: &(String, f64, u64, u32)| json!({"name": p.0, "cpu": p.1, "memory": p.2, "count": p.3});
        procs.sort_by(|a, b| b.1.total_cmp(&a.1));
        let by_cpu: Vec<Value> = procs.iter().take(5).map(row).collect();
        procs.sort_by(|a, b| b.2.cmp(&a.2));
        let by_memory: Vec<Value> = procs.iter().take(5).map(row).collect();
        out["top"] = json!({"cpu": by_cpu, "memory": by_memory});
    }
    out
}

/** The home folder's disk, and the root's when it's a different one. */
fn disks() -> Vec<Value> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
    let mut out = vec![];
    let mut seen = vec![];
    for (name, path) in [("Home", home.as_str()), ("System", "/")] {
        let Some((dev, total, free)) = statvfs(path) else { continue };
        if seen.contains(&dev) {
            continue;
        }
        seen.push(dev);
        let used = total.saturating_sub(free);
        out.push(json!({"name": name, "path": path, "used": used, "total": total, "free": free, "percent": if total == 0 { 0. } else { used as f64 * 100. / total as f64 }}));
    }
    out
}

/** (device, total bytes, bytes free to a user) of the filesystem holding `path`. */
fn statvfs(path: &str) -> Option<(u64, u64, u64)> {
    let c = std::ffi::CString::new(path).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::stat(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let frsize = s.f_frsize as u64;
    Some((st.st_dev as u64, s.f_blocks as u64 * frsize, s.f_bavail as u64 * frsize))
}

/** A cgroup v2 this process is limited by (Linux containers). */
struct Cgroup(std::path::PathBuf);

fn cgroup() -> Option<Cgroup> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let dir = std::path::PathBuf::from("/sys/fs/cgroup");
    let limited = |f: &str| std::fs::read_to_string(dir.join(f)).is_ok_and(|s| s.split_whitespace().next().is_some_and(|v| v != "max"));
    (limited("memory.max") || limited("cpu.max")).then_some(Cgroup(dir))
}

impl Cgroup {
    fn read(&self, f: &str) -> Option<String> {
        std::fs::read_to_string(self.0.join(f)).ok()
    }

    /** The CPU quota in cores ("120000 100000": 1.2). */
    fn cores(&self) -> Option<f64> {
        let s = self.read("cpu.max")?;
        let mut it = s.split_whitespace();
        let (quota, period) = (it.next()?.parse::<f64>().ok()?, it.next()?.parse::<f64>().ok()?);
        (period > 0.).then(|| quota / period)
    }

    fn usage_usec(&self) -> Option<u64> {
        self.read("cpu.stat")?.lines().find_map(|l| l.strip_prefix("usage_usec ")?.trim().parse().ok())
    }

    fn memory_max(&self) -> Option<u64> {
        self.read("memory.max")?.trim().parse().ok()
    }

    /** What the cgroup holds minus all page cache and reclaimable slab, which the kernel frees on demand.
    Active file cache counts too: Bazel's re-reads keep most of it active. Shmem sits in `file` but stays. */
    fn memory_used(&self) -> Option<u64> {
        let current: u64 = self.read("memory.current")?.trim().parse().ok()?;
        let stat = self.read("memory.stat").unwrap_or_default();
        let field = |k: &str| stat.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix(' ')?.trim().parse::<u64>().ok()).unwrap_or(0);
        let freeable = field("file").saturating_sub(field("shmem")) + field("slab_reclaimable");
        Some(current.saturating_sub(freeable))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_this_machine() {
        let s = super::snapshot(true);
        println!("{s}");
        assert!(s["memory"]["total"].as_u64().unwrap_or(0) > 0);
        assert!(s["disks"].as_array().is_some_and(|d| !d.is_empty()));
        assert_eq!(s["top"]["memory"].as_array().map(Vec::len), Some(5));
    }
}
