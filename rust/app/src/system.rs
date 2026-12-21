/*! The system meters: each host's CPU, memory and disk (its daemon's `System` reply), with a short history
for the sparklines, shaped for `.system`. */

use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};

#[derive(Default)]
pub struct Meters {
    /** Each host's last reply, and when it came (unix seconds). */
    pub raw: HashMap<String, (Value, f64)>,
    /** Each host's recent CPU and memory percents, oldest first. */
    pub history: HashMap<String, VecDeque<(f64, f64)>>,
}

impl Meters {
    pub fn record(&mut self, host: &str, v: Value, now: f64, keep: usize) {
        if v.get("error").is_some() || v.get("memory").is_none() {
            return;
        }
        let h = self.history.entry(host.to_string()).or_default();
        h.push_back((v["cpu"]["percent"].as_f64().unwrap_or(0.), v["memory"]["percent"].as_f64().unwrap_or(0.)));
        while h.len() > keep.max(1) {
            h.pop_front();
        }
        self.raw.insert(host.to_string(), (v, now));
    }

    /** `.system`: `{hosts: [{host, cpu, memory, swap, disks, top, cpu_history, memory_history, level, stale}], level}`
    in `order`; each meter has `percent`, `level` (ok | warning | danger, past `warn`/`danger` percent) and texts. */
    pub fn to_json(&self, order: &[String], labels: &Value, now: f64, warn: f64, danger: f64, stale_secs: f64) -> Value {
        let level = |p: f64| if p >= danger { "danger" } else if p >= warn { "warning" } else { "ok" };
        let rank = |l: &str| match l { "danger" => 2, "warning" => 1, _ => 0 };
        let mut hosts = vec![];
        let mut worst = "ok";
        let mut keys: Vec<&String> = self.raw.keys().collect();
        keys.sort_by_key(|h| (order.iter().position(|o| o == *h).unwrap_or(usize::MAX), (*h).clone()));
        for host in keys {
            let (v, at) = &self.raw[host];
            let cpu_p = v["cpu"]["percent"].as_f64().unwrap_or(0.);
            let cores = v["cpu"]["cores"].as_f64().unwrap_or(0.);
            let load = v["cpu"]["load"].get(0).and_then(Value::as_f64);
            let (mu, mt) = (v["memory"]["used"].as_u64().unwrap_or(0), v["memory"]["total"].as_u64().unwrap_or(0));
            let mem_p = v["memory"]["percent"].as_f64().unwrap_or(0.);
            let (su, st) = (v["memory"]["swap_used"].as_u64().unwrap_or(0), v["memory"]["swap_total"].as_u64().unwrap_or(0));
            let disks: Vec<Value> = v["disks"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|d| {
                    let p = d["percent"].as_f64().unwrap_or(0.);
                    json!({
                        "name": d["name"], "path": d["path"], "percent": p, "level": level(p),
                        "text": format!("{} of {}", bytes(d["used"].as_u64().unwrap_or(0)), bytes(d["total"].as_u64().unwrap_or(0))),
                        "free_text": format!("{} free", bytes(d["free"].as_u64().unwrap_or(0))),
                    })
                })
                .collect();
            let mut host_level = level(cpu_p.max(mem_p));
            for d in &disks {
                let l = d["level"].as_str().unwrap_or("ok");
                if rank(l) > rank(host_level) {
                    host_level = if l == "danger" { "danger" } else { "warning" };
                }
            }
            if rank(host_level) > rank(worst) {
                worst = host_level;
            }
            let fmt_cores = if cores.fract() == 0. { format!("{cores:.0}") } else { format!("{cores:.1}") };
            let top = |k: &str| -> Vec<Value> {
                v["top"][k]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|p| {
                        let n = p["count"].as_u64().unwrap_or(1);
                        json!({
                            "name": if n > 1 { format!("{} ×{n}", p["name"].as_str().unwrap_or("")) } else { p["name"].as_str().unwrap_or("").to_string() },
                            "cpu_text": format!("{:.0}%", p["cpu"].as_f64().unwrap_or(0.)),
                            "memory_text": memory(p["memory"].as_u64().unwrap_or(0)),
                        })
                    })
                    .collect()
            };
            let hist = self.history.get(host);
            let fullest = disks.iter().max_by(|a, b| a["percent"].as_f64().unwrap_or(0.).total_cmp(&b["percent"].as_f64().unwrap_or(0.))).cloned().unwrap_or(Value::Null);
            hosts.push(json!({
                "host": host,
                "label": labels.get(host.as_str()).and_then(Value::as_str).unwrap_or(host),
                "disk": fullest,
                "ago": (now - at).max(0.).round(),
                "level": host_level,
                "stale": now - at > stale_secs,
                "container": v["container"],
                "cpu": {
                    "percent": cpu_p, "level": level(cpu_p), "text": format!("{cpu_p:.0}%"),
                    "detail": format!("{} cores{}{}", fmt_cores, if v["container"] == true { " (its share)" } else { "" }, load.map(|l| format!(" · load {l:.1}")).unwrap_or_default()),
                },
                "memory": {
                    "percent": mem_p, "level": level(mem_p), "text": format!("{mem_p:.0}%"),
                    "detail": format!("{} of {}", memory(mu), memory(mt)),
                },
                "swap": (st > 0 && su > 0).then(|| json!({"text": format!("Swap {} of {}", memory(su), memory(st))})),
                "disks": disks,
                "top_cpu": top("cpu"),
                "top_memory": top("memory"),
                "cpu_history": hist.map(|h| h.iter().map(|x| x.0).collect::<Vec<_>>()).unwrap_or_default(),
                "memory_history": hist.map(|h| h.iter().map(|x| x.1).collect::<Vec<_>>()).unwrap_or_default(),
            }));
        }
        json!({"hosts": hosts, "level": worst})
    }
}

/** Disk sizes as Finder shows them (1 GB = 10^9 bytes): 1.2 GB, 640 MB. */
pub fn bytes(n: u64) -> String {
    scaled(n as f64 / 1e9, n as f64 / 1e6)
}

/** Memory as Activity Monitor shows it (1 GB = 2^30 bytes, so a 48 GB Mac shows 48 GB). */
pub fn memory(n: u64) -> String {
    scaled(n as f64 / 1073741824., n as f64 / 1048576.)
}

fn scaled(gb: f64, mb: f64) -> String {
    if gb >= 100. {
        format!("{gb:.0} GB")
    } else if gb >= 1. {
        format!("{gb:.1} GB")
    } else {
        format!("{mb:.0} MB")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_and_texts() {
        let mut m = Meters::default();
        let reply = json!({"cpu": {"percent": 41.6, "cores": 12.0, "load": [23.5, 1., 1.]}, "container": true,
            "memory": {"used": 47_900_000_000u64, "total": 51_539_607_552u64, "percent": 93.0, "swap_used": 0, "swap_total": 0},
            "disks": [{"name": "Home", "path": "/home/coder", "used": 256_500_000_000u64, "total": 274_800_000_000u64, "free": 18_300_000_000u64, "percent": 93.3}]});
        m.record("box", reply, 100., 60);
        let j = m.to_json(&["mac".into(), "box".into()], &json!({"box": "Box"}), 101., 80., 90., 30.);
        let h = &j["hosts"][0];
        assert_eq!(j["level"], "danger");
        assert_eq!(h["cpu"]["detail"], "12 cores (its share) · load 23.5");
        assert_eq!(h["memory"]["detail"], "44.6 GB of 48.0 GB");
        assert_eq!(h["disks"][0]["text"], "256 GB of 275 GB");
        assert_eq!(h["disks"][0]["free_text"], "18.3 GB free");
        assert!(h["swap"].is_null());
        assert_eq!((h["label"].as_str(), h["disk"]["name"].as_str()), (Some("Box"), Some("Home")));
    }
}
