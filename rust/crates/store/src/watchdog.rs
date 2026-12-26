//! Data logger watchdog: alert when no snapshot has been written for too long in market hours (watchdog.py).
//!
//! It runs as its own process, separate from the logger, so a logger that hangs or dies is still noticed. It
//! only reads the database. During a trading session (operating day, not a holiday in the events calendar,
//! after a grace period from the open, before the close) it looks at the newest session snapshot; if none is
//! newer than `max_silence_minutes` it sends a message in the "feed" category, repeated at most every
//! `repeat_minutes` while the silence lasts, and one more message when snapshots resume.

use crate::telemetry::SESSION_KINDS;
use crate::util::{fmt_f0, StopEvent};
use chrono::Duration;
use dcore::clock::{from_timestamp, is_operating_day, localize, now_local, seconds_between, session_bounds, Dt, Holidays};
use dcore::Settings;
use rusqlite::{Connection, OpenFlags};
use std::path::Path;

pub const ALERT_KEY: &str = "watchdog:silent";

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WatchdogRules {
    /// Alert when the newest snapshot is older than this.
    pub max_silence_minutes: f64,
    /// No alert in the first minutes of the session.
    pub grace_after_open_minutes: f64,
    /// Repeat the alert this often while it lasts.
    pub repeat_minutes: f64,
}

impl Default for WatchdogRules {
    fn default() -> Self {
        WatchdogRules { max_silence_minutes: 10.0, grace_after_open_minutes: 10.0, repeat_minutes: 30.0 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Health {
    pub ok: bool,
    pub in_session: bool,
    pub reason: String,
    pub last_capture: Option<Dt>,
    pub silence_minutes: Option<f64>,
}

impl Health {
    fn new(ok: bool, in_session: bool, reason: impl Into<String>, last: Option<Dt>, silence: Option<f64>) -> Self {
        Health { ok, in_session, reason: reason.into(), last_capture: last, silence_minutes: silence }
    }
}

/// Newest session snapshot (epoch seconds) and the holidays, read-only.
fn read(db_path: &Path) -> rusqlite::Result<(Option<f64>, Holidays)> {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    let marks = vec!["?"; SESSION_KINDS.len()].join(",");
    let newest: Option<f64> = conn.query_row(
        &format!("SELECT MAX(ts) FROM snapshots WHERE kind IN ({marks})"),
        rusqlite::params_from_iter(SESSION_KINDS.iter()),
        |r| crate::util::get_f(r, 0),
    )?;
    let mut holidays = Holidays::new();
    if let Ok(mut st) = conn.prepare("SELECT day FROM events WHERE category = 'holiday'") {
        let days = st.query_map([], |r| crate::util::get_s(r, 0))?;
        for d in days.flatten().flatten() {
            if let Some(day) = dcore::clock::parse_date(&d).filter(|_| d.trim().len() == 10) {
                holidays.insert(day);
            }
        }
    }
    Ok((newest, holidays))
}

pub fn check(db_path: &Path, now: Option<&Dt>, cfg: &Settings, rules: &WatchdogRules) -> Health {
    let now = now.map(|n| localize(*n, cfg)).unwrap_or_else(|| now_local(cfg));
    let mut problem: Option<String> = None;
    let (mut newest, mut holidays) = (None, Holidays::new());
    if !db_path.exists() {
        problem = Some(format!("database {} does not exist", db_path.display()));
    } else {
        match read(db_path) {
            Ok((n, h)) => {
                newest = n;
                holidays = h;
            }
            Err(err) => problem = Some(format!("cannot read {}: {err}", db_path.display())),
        }
    }
    let last = newest.map(|ts| from_timestamp(ts, cfg));

    if !is_operating_day(now.date_naive(), &holidays) {
        return Health::new(true, false, "not a trading day", last, None);
    }
    let (open, close) = session_bounds(now.date_naive(), cfg);
    let grace = Duration::microseconds((rules.grace_after_open_minutes * 60e6).round() as i64);
    if now < open + grace || now > close {
        return Health::new(true, false, "outside market hours", last, None);
    }
    if let Some(p) = problem {
        return Health::new(false, true, p, None, None);
    }
    let since = match last {
        Some(l) if l > open => l,
        _ => open,
    };
    let silence = seconds_between(&now, &since) / 60.0;
    if silence <= rules.max_silence_minutes {
        return Health::new(true, true, "snapshots are arriving", last, Some(silence));
    }
    let mut when = match &last {
        Some(l) => format!("the last one was at {}", l.format("%Y-%m-%d %H:%M")),
        None => "there are none yet".to_string(),
    };
    if let Some(l) = &last {
        if *l < open {
            when = format!("none since the open (the last one was at {})", l.format("%Y-%m-%d %H:%M"));
        }
    }
    Health::new(false, true, format!("no snapshot for {} min; {when}", fmt_f0(silence)), last, Some(silence))
}

/// Where alerts go (the desk's Telegram notifier); `notify` returns whether a message was sent.
pub trait Notifier {
    fn notify(&mut self, category: &str, text: &str, key: Option<&str>, cooldown: Option<f64>) -> bool;
}

/// Checks one database and alerts through a Notifier (or only logs, with None).
pub struct Watchdog<N: Notifier> {
    pub db_path: std::path::PathBuf,
    pub cfg: Settings,
    pub rules: WatchdogRules,
    pub notifier: Option<N>,
    pub alerting: bool,
    /// Silent spells so far; each gets its own alert key.
    pub episodes: u64,
}

impl<N: Notifier> Watchdog<N> {
    pub fn new(db_path: impl Into<std::path::PathBuf>, cfg: &Settings, rules: WatchdogRules, notifier: Option<N>) -> Self {
        Watchdog { db_path: db_path.into(), cfg: cfg.clone(), rules, notifier, alerting: false, episodes: 0 }
    }

    fn send(&mut self, text: &str, key: &str, cooldown: f64) {
        if let Some(n) = self.notifier.as_mut() {
            n.notify("feed", text, Some(key), Some(cooldown));
        }
    }

    pub fn tick(&mut self, now: Option<&Dt>) -> Health {
        dcore::calendar::refresh();
        let health = check(&self.db_path, now, &self.cfg, &self.rules);
        if !health.ok {
            log::warn!("data logger watchdog: {}", health.reason);
            if !self.alerting {
                self.episodes += 1;
            }
            let text = dcore::tgfmt::Card::new("⚠️", &dcore::tgfmt::b("Data logger silent: history is being lost"))
                .text(&health.reason)
                .text("Check the logger.")
                .html();
            let key = format!("{ALERT_KEY}:{}", self.episodes);
            self.send(&text, &key, self.rules.repeat_minutes * 60.0);
            self.alerting = true;
        } else if self.alerting && health.in_session {
            log::info!("data logger watchdog: snapshots resumed");
            let key = format!("watchdog:resumed:{}", self.episodes);
            self.send(&dcore::tgfmt::Card::new("✅", &dcore::tgfmt::b("Data logger is writing again")).html(), &key, 0.0);
            self.alerting = false;
        } else if !health.in_session {
            self.alerting = false;
        }
        health
    }

    pub fn run(&mut self, every_seconds: f64, stop: &StopEvent) {
        while !stop.is_set() {
            // a check cannot fail here (errors become a Health), and a panic would end the process anyway
            self.tick(None);
            stop.wait(every_seconds);
        }
    }
}
