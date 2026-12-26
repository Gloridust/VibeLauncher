//! Read only Codex usage events. Never store chat text or open authentication files.
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

#[derive(Clone, Copy, Default, Debug, PartialEq, Serialize, Deserialize)]
pub struct Window {
    observed: i64,
    pub left: i32,
    pub reset: i64,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub observed: i64,
    pub short: Option<Window>,
    pub week: Option<Window>,
}

#[derive(Debug, PartialEq)]
pub enum Recovery {
    Confirmed,
    Scheduled,
}

impl Usage {
    // Compare successive snapshots, never the initial load. A missing window
    // is evidence of expiry only after its advertised reset time.
    pub fn recovery(self, next: Self, now: i64) -> Option<Recovery> {
        let mut result = None;
        for (before, after) in [(self.short, next.short), (self.week, next.week)] {
            if after.is_some_and(|w| w.left == 0) {
                return None;
            }
            let Some(old) = before.filter(|w| w.left == 0) else { continue };
            match after {
                Some(w) if w.observed > old.observed => {
                    result.get_or_insert(Recovery::Confirmed);
                }
                None if now >= old.reset => result = Some(Recovery::Scheduled),
                _ => return None,
            }
        }
        result
    }
}

impl Usage {
    // Different sessions can report only one of the two windows.
    fn merge(&mut self, newer: Self) {
        for (slot, candidate) in [(&mut self.short, newer.short), (&mut self.week, newer.week)] {
            if let Some(w) = candidate {
                if slot.is_none_or(|old| w.observed >= old.observed) {
                    *slot = Some(w);
                }
            }
        }
        self.observed = self.observed.max(newer.observed);
    }

    pub fn current(mut self, now: i64) -> Self {
        self.short = self.short.filter(|w| w.reset > now);
        self.week = self.week.filter(|w| w.reset > now);
        self
    }
}

pub fn countdown(w: Option<Window>, now: i64) -> String {
    let Some(w) = w else { return "—".into() };
    let m = (w.reset - now + 59) / 60;
    match m {
        ..=0 => "—".into(),
        1..=59 => format!("{m}m"),
        60..=1439 => format!("{}h{:02}", m / 60, m % 60),
        _ => format!("{}d{:02}h", m / 1440, m / 60 % 24),
    }
}

#[derive(Deserialize)]
struct Event {
    timestamp: String,
    payload: Payload,
}
#[derive(Deserialize)]
struct Payload {
    r#type: String,
    rate_limits: Limits,
}
#[derive(Deserialize)]
struct Limits {
    limit_id: Option<String>,
    primary: Option<Raw>,
    secondary: Option<Raw>,
}
#[derive(Deserialize)]
struct Raw {
    window_minutes: i64,
    used_percent: f64,
    resets_at: i64,
}

pub(crate) fn event(line: &[u8]) -> Option<Usage> {
    if !std::str::from_utf8(line).ok()?.contains("\"rate_limits\"") {
        return None;
    }
    let e: Event = serde_json::from_slice(line).ok()?;
    let l = e.payload.rate_limits;
    if e.payload.r#type != "token_count" || l.limit_id.as_deref().is_some_and(|s| s != "codex") {
        return None;
    }
    let mut u = Usage { observed: chrono::DateTime::parse_from_rfc3339(&e.timestamp).ok()?.timestamp_millis(), ..Usage::default() };
    for w in [l.primary, l.secondary].into_iter().flatten() {
        if !(0.0..=100.0).contains(&w.used_percent) || w.resets_at <= 0 || w.resets_at > u.observed / 1000 + 604860 {
            continue;
        }
        let left = if w.used_percent >= 100.0 { 0 } else { ((100.0 - w.used_percent).round() as i32).max(1) };
        let value = Some(Window { observed: u.observed, left, reset: w.resets_at });
        match w.window_minutes {
            300 => u.short = value,
            10080 => u.week = value,
            _ => (),
        }
    }
    (u.short.is_some() || u.week.is_some()).then_some(u)
}

fn collect(path: &Path, depth: u8, files: &mut Vec<(SystemTime, PathBuf, u64)>) {
    let Ok(entries) = fs::read_dir(path) else { return };
    for e in entries.flatten() {
        let Ok(kind) = e.file_type() else { continue };
        if depth > 0 && kind.is_dir() {
            collect(&e.path(), depth - 1, files);
        }
        if kind.is_file() && e.path().extension().is_some_and(|x| x == "jsonl") {
            if let Ok(m) = e.metadata() {
                if let Ok(t) = m.modified() {
                    files.push((t, e.path(), m.len()))
                }
            }
        }
    }
}

#[derive(Default)]
pub struct Cache {
    checked: HashMap<PathBuf, (Instant, bool, Usage)>,
    saved: Option<HashMap<String, Usage>>,
    dirty: bool,
    files: HashMap<PathBuf, (SystemTime, u64, Option<Usage>)>,
}

impl Cache {
    pub fn load(&mut self, file: &Path) {
        self.saved.get_or_insert_with(|| fs::read(file).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default());
    }

    pub fn flush(&mut self, file: &Path, active: &[String]) {
        let Some(saved) = &mut self.saved else { return };
        let count = saved.len();
        saved.retain(|key, _| active.contains(key));
        self.dirty |= saved.len() != count;
        if self.dirty {
            if let Ok(bytes) = serde_json::to_vec(saved) {
                self.dirty = vl_core::paths::write_atomic(file, &bytes).is_err();
            }
        }
    }

    pub fn read(&mut self, home: PathBuf, key: &str, running: bool) -> Usage {
        let mut usage = self.saved.as_ref().and_then(|map| map.get(key)).copied().unwrap_or_default();
        usage.merge(self.scan(home, running));
        let usage = usage.current(chrono::Utc::now().timestamp());
        if usage.short.is_some() || usage.week.is_some() {
            let saved = self.saved.get_or_insert_with(HashMap::new);
            if saved.get(key) != Some(&usage) {
                saved.insert(key.to_owned(), usage);
                self.dirty = true;
            }
        } else if let Some(saved) = &mut self.saved {
            self.dirty |= saved.remove(key).is_some();
        }
        usage
    }

    fn scan(&mut self, home: PathBuf, running: bool) -> Usage {
        if let Some((at, was_running, u)) = self.checked.get(&home) {
            if running == *was_running && at.elapsed() < Duration::from_secs(30) {
                return *u;
            }
        }
        let mut files = Vec::new();
        collect(&home.join("sessions"), 3, &mut files);
        collect(&home.join("archived_sessions"), 1, &mut files);
        files.sort_unstable_by(|a, b| b.0.cmp(&a.0));
        let mut best = Usage::default();
        for (modified, path, len) in files.into_iter().take(48) {
            if let (Some(short), Some(week)) = (best.short, best.week) {
                if modified.duration_since(SystemTime::UNIX_EPOCH).is_ok_and(|d| (d.as_millis() as i64) < short.observed.min(week.observed))
                {
                    break;
                }
            }
            let entry = self.files.entry(path.clone()).or_insert((SystemTime::UNIX_EPOCH, 0, None));
            if (entry.0, entry.1) != (modified, len) {
                let Ok(mut f) = File::open(path) else { continue };
                let growing = len > entry.1 && entry.1 > 0;
                let offset = if growing { entry.1.saturating_sub(8192) } else { 0 }.max(len.saturating_sub(512 * 1024));
                let mut bytes = Vec::new();
                if f.seek(SeekFrom::Start(offset)).is_err() || f.take(512 * 1024).read_to_end(&mut bytes).is_err() {
                    continue;
                }
                let mut found = if growing { entry.2.unwrap_or_default() } else { Usage::default() };
                for u in bytes.split(|c| *c == b'\n').filter_map(event) {
                    found.merge(u);
                }
                *entry = (modified, len, Some(found));
            }
            if let Some(u) = entry.2 {
                best.merge(u);
            }
        }
        self.checked.insert(home, (Instant::now(), running, best));
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recovery_requires_the_last_blocking_limit_to_clear() {
        let empty = Usage::default();
        let exhausted = Window { observed: 1, left: 0, reset: 100 };
        let blocked = Usage { short: Some(exhausted), ..empty };
        let ready = Usage { short: Some(Window { observed: 2, left: 80, reset: 200 }), ..empty };
        assert_eq!(empty.recovery(ready, 90), None);
        assert_eq!(blocked.recovery(blocked, 90), None);
        assert_eq!(blocked.recovery(empty, 99), None);
        assert_eq!(blocked.recovery(empty, 100), Some(Recovery::Scheduled));
        assert_eq!(empty.recovery(empty, 101), None);
        assert_eq!(blocked.recovery(ready, 90), Some(Recovery::Confirmed));
        assert_eq!(ready.recovery(ready, 91), None);
        let both = Usage { week: Some(Window { reset: 300, ..exhausted }), ..blocked };
        let weekly = Usage { short: None, ..both };
        assert_eq!(both.recovery(weekly, 100), None);
        assert_eq!(weekly.recovery(empty, 300), Some(Recovery::Scheduled));
        assert_eq!(both.recovery(empty, 300), Some(Recovery::Scheduled));
    }

    #[test]
    fn cached_usage_survives_trailing_partial_lines() {
        let home =
            std::env::temp_dir().join(format!("vl-quota-{}-{}", std::process::id(), chrono::Utc::now().timestamp_nanos_opt().unwrap()));
        let dir = home.join("sessions/2026/01/02");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("session.jsonl");
        let sample = r#"{"timestamp":"1970-01-01T00:01:00Z","payload":{"type":"token_count","rate_limits":{"primary":{"window_minutes":300,"used_percent":51,"resets_at":3600},"secondary":{"window_minutes":10080,"used_percent":14,"resets_at":86400}}}}"#;
        fs::write(&file, format!("{sample}\n{{")).unwrap();
        let mut cache = Cache::default();
        assert_eq!(cache.scan(home.clone(), true).short.unwrap().left, 49);
        fs::write(&file, format!("{sample}\n{}\n", sample.replace("51", "99"))).unwrap();
        cache.checked.clear();
        assert_eq!(cache.scan(home.clone(), true).short.unwrap().left, 1);
        assert!(cache.scan(home.clone(), true).current(3600).short.is_none());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn closing_and_reopening_preserves_independent_windows() {
        let home = std::env::temp_dir().join(format!("vl-usage-reopen-{}", std::process::id()));
        let dir = home.join("sessions");
        fs::create_dir_all(&dir).unwrap();
        let disk = home.join("quota.json");
        let session = dir.join("session.jsonl");
        let now = chrono::Utc::now();
        let sample = |minutes, used| {
            serde_json::json!({
                "timestamp":now.to_rfc3339(),
                "payload":{"type":"token_count","rate_limits":{"primary":{
                    "window_minutes":minutes,"used_percent":used,"resets_at":now.timestamp()+1200
                }}}
            })
            .to_string()
        };
        let mut cache = Cache::default();
        cache.load(&disk);
        fs::write(&session, sample(10080, 10)).unwrap();
        assert_eq!(cache.read(home.clone(), "a", true).week.unwrap().left, 90);
        fs::write(&session, sample(300, 25)).unwrap();
        let closed = cache.read(home.clone(), "a", false);
        assert_eq!(closed.short.unwrap().left, 75);
        assert_eq!(closed.week.unwrap().left, 90);
        cache.flush(&disk, &["a".into()]);
        fs::remove_file(session).unwrap();
        let mut reopened = Cache::default();
        reopened.load(&disk);
        assert_eq!(reopened.read(home.clone(), "a", false), closed);
        assert!(reopened.read(home.clone(), "b", false).short.is_none());
        reopened.flush(&disk, &[]);
        assert_eq!(fs::read_to_string(disk).unwrap(), "{}");
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn usage_and_expiry() {
        let line=br#"{"timestamp":"1970-01-01T00:00:00Z","payload":{"type":"token_count","rate_limits":{"limit_id":"codex","secondary":{"window_minutes":300,"used_percent":80,"resets_at":3600},"primary":{"window_minutes":10080,"used_percent":100,"resets_at":86400}}}}"#;
        let u = event(line).unwrap();
        assert_eq!(u.short.unwrap().left, 20);
        assert_eq!(countdown(u.short, 0), "1h00");
        assert_eq!(countdown(u.week, 0), "1d00h");
        assert_eq!(u.current(3600).week, Some(Window { observed: 0, left: 0, reset: 86400 }));
        assert!(u.current(86400).week.is_none());
        assert!(event(&line[..line.len() - 2]).is_none());
        assert!(event(String::from_utf8_lossy(line).replace("codex", "other").as_bytes()).is_none());
    }
}

impl Usage {
    pub fn view(self) -> crate::QuotaView {
        let now = chrono::Utc::now().timestamp();
        let usage = self.current(now);
        let updated = chrono::DateTime::from_timestamp_millis(usage.observed)
            .filter(|_| usage.short.is_some() || usage.week.is_some())
            .map(|d| d.with_timezone(&chrono::Local).format("%d/%m %H:%M").to_string())
            .unwrap_or_default();
        let reset = |window: Option<Window>| {
            window.and_then(|w| chrono::DateTime::from_timestamp(w.reset, 0))
                .map(|d| d.with_timezone(&chrono::Local).format("%d/%m %H:%M").to_string())
                .unwrap_or_default().into()
        };
        crate::QuotaView {
            short_reset: reset(usage.short),
            week_reset: reset(usage.week),
            short_left: usage.short.map_or(-1, |w| w.left),
            week_left: usage.week.map_or(-1, |w| w.left),
            short_time: countdown(usage.short, now).into(),
            week_time: countdown(usage.week, now).into(),
            updated: updated.into(),
        }
    }
}
