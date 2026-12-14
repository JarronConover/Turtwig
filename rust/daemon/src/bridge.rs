/*! Which connected a.box app relays a `host_exec` to another machine, and since when that bridge is down
(`log/bridge.log`). Any app that configured this daemon may relay, test instances and old builds included. */

use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;

/** What an app sends back for one relayed request. */
pub enum Msg {
    Ack,
    Reply(Value),
}

/** One app connection that may relay. Times are unix seconds, 0 for never. */
pub struct Candidate {
    /** Sends `HostExecAck` as soon as a request arrives (`Configure { host_exec: 1 }`). */
    pub acks: bool,
    pub ok_at: u64,
    /** Last time it took a request and never answered; its next answer clears it. */
    pub struck_at: u64,
}

/** Indexes into `cands` (oldest connection first) in the order to try them. */
pub fn order(cands: &[Candidate], now: u64, strike_secs: u64) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..cands.len()).collect();
    let struck = |c: &Candidate| c.struck_at > 0 && now.saturating_sub(c.struck_at) < strike_secs;
    idx.sort_by_key(|&i| {
        let c = &cands[i];
        (!c.acks, struck(c), std::cmp::Reverse(c.ok_at), std::cmp::Reverse(i))
    });
    idx
}

#[derive(Default)]
struct Status {
    down_since: Option<u64>,
    failed: u32,
    last_ok: Option<u64>,
}

/** Whether each target host's bridge is answering, by host name. */
#[derive(Default)]
pub struct Health(Mutex<HashMap<String, Status>>);

impl Health {
    pub fn ok(&self, target: &str, now: u64) {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let s = map.entry(target.to_string()).or_default();
        if let Some(since) = s.down_since.take() {
            log(&format!("bridge to {target} is back after {} ({} requests failed)", span(now.saturating_sub(since)), s.failed));
        }
        s.failed = 0;
        s.last_ok = Some(now);
    }

    /** Records a failed relay to `target`; returns the error's suffix saying since when it's down. */
    pub fn failed(&self, target: &str, why: &str, now: u64) -> String {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let s = map.entry(target.to_string()).or_default();
        let since = *s.down_since.get_or_insert_with(|| {
            log(&format!("bridge to {target} is down: {why}"));
            now
        });
        s.failed += 1;
        let last = s.last_ok.map(|t| format!(", last answer {}", stamp(t))).unwrap_or_default();
        format!(" (bridge to {target} down since {}, {} failed{last})", stamp(since), s.failed)
    }
}

fn log(line: &str) {
    use std::io::Write;
    if cfg!(test) {
        return;
    }
    let dir = crate::util::agent_home().join("log");
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("bridge.log")) {
        let _ = writeln!(f, "{} {line}", stamp(crate::util::now() as u64));
    }
}

fn span(secs: u64) -> String {
    match secs {
        s if s < 120 => format!("{s}s"),
        s if s < 7200 => format!("{}m", s / 60),
        s => format!("{}h{:02}m", s / 3600, s % 3600 / 60),
    }
}

/** Unix seconds as `2026-12-14T20:00:51Z` (civil-from-days, Howard Hinnant). */
pub fn stamp(secs: u64) -> String {
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(acks: bool, ok_at: u64, struck_at: u64) -> Candidate {
        Candidate { acks, ok_at, struck_at }
    }

    #[test]
    fn a_newer_app_that_cannot_ack_never_goes_ahead_of_one_that_answered() {
        let cands = [c(false, 1_000, 0), c(false, 0, 0)];
        assert_eq!(order(&cands, 2_000, 300), vec![0, 1]);
    }

    #[test]
    fn acking_apps_come_first_and_a_recent_strike_sends_an_app_back() {
        let cands = [c(false, 1_900, 0), c(true, 1_800, 1_950), c(true, 0, 0), c(true, 0, 0)];
        assert_eq!(order(&cands, 2_000, 300), vec![3, 2, 1, 0]);
        assert_eq!(order(&cands, 2_400, 300), vec![1, 3, 2, 0]);
    }

    #[test]
    fn stamp_formats_utc() {
        assert_eq!(stamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(stamp(1_797_282_051), "2026-12-14T21:00:51Z");
    }
}
