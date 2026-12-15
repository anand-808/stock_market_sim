//! Port of tests/test_watchdog.py.
mod common;

use chrono::{Datelike, Duration};
use common::*;
use std::path::PathBuf;
use store::telemetry::TelemetryStore;
use store::watchdog::*;

#[derive(Default)]
struct FakeNotifier {
    sent: Vec<(String, String, Option<String>)>,
}

impl Notifier for FakeNotifier {
    fn notify(&mut self, category: &str, text: &str, key: Option<&str>, _cooldown: Option<f64>) -> bool {
        self.sent.push((category.into(), text.into(), key.map(str::to_string)));
        true
    }
}

fn store_with_snapshot(dir: &TempDir, ts: &dcore::clock::Dt) -> PathBuf {
    let db = dir.join("logger.db");
    let store = TelemetryStore::open(Some(&db.to_string_lossy()), &cfg()).unwrap();
    store.save_frame(&SyntheticFeed::new(3, false).frame(ts), "intraday").unwrap();
    store.close();
    db
}

#[test]
fn quiet_outside_market_hours_and_on_weekends() {
    let dir = TempDir::new("dog");
    let (cfg, day) = (cfg(), session_day());
    let rules = WatchdogRules::default();
    let db = store_with_snapshot(&dir, &at_day(day, 10, 0, 0));
    assert!(!check(&db, Some(&at_day(day, 8, 0, 0)), &cfg, &rules).in_session);
    assert!(check(&db, Some(&at_day(day, 9, 20, 0)), &cfg, &rules).ok);
    assert!(check(&db, Some(&at_day(day, 16, 0, 0)), &cfg, &rules).ok);
    let saturday = day + Duration::days(((5 - day.weekday().num_days_from_monday() as i64) % 7 + 7) % 7);
    assert_eq!(check(&db, Some(&at_day(saturday, 11, 0, 0)), &cfg, &rules).reason, "not a trading day");
    assert!(check(&dir.join("missing.db"), Some(&at_day(day, 8, 0, 0)), &cfg, &rules).ok);
}

#[test]
fn alerts_on_silence_repeats_once_per_spell_and_reports_recovery() {
    let dir = TempDir::new("dog");
    let (cfg, day) = (cfg(), session_day());
    let rules = WatchdogRules::default();
    let db = store_with_snapshot(&dir, &at_day(day, 10, 0, 0));
    assert!(check(&db, Some(&at_day(day, 10, 5, 0)), &cfg, &rules).ok);
    let late = check(&db, Some(&at_day(day, 10, 30, 0)), &cfg, &rules);
    assert!(!late.ok && late.in_session && late.silence_minutes.unwrap().round() == 30.0);
    assert_eq!(late.reason, "no snapshot for 30 min; the last one was at 2026-11-30 10:00");

    let mut dog = Watchdog::new(&db, &cfg, WatchdogRules { max_silence_minutes: 10.0, ..Default::default() }, Some(FakeNotifier::default()));
    dog.tick(Some(&at_day(day, 10, 30, 0)));
    dog.tick(Some(&at_day(day, 10, 31, 0)));
    {
        let sent = &dog.notifier.as_ref().unwrap().sent;
        assert_eq!(sent.iter().map(|s| s.0.as_str()).collect::<Vec<_>>(), ["feed", "feed"]);
        assert_eq!(sent[0].2, sent[1].2);
        assert_eq!(sent[0].2.as_deref(), Some("watchdog:silent:1"));
        assert!(sent[0].1.contains("Data logger silent"));
    }
    let store = TelemetryStore::open(Some(&db.to_string_lossy()), &cfg).unwrap();
    store.save_frame(&SyntheticFeed::new(3, false).frame(&at_day(day, 10, 32, 0)), "intraday").unwrap();
    store.close();
    dog.tick(Some(&at_day(day, 10, 33, 0)));
    assert!(dog.notifier.as_ref().unwrap().sent.last().unwrap().1.contains("again"));
    assert!(!dog.alerting);
}

#[test]
fn yesterday_snapshot_does_not_hide_a_silent_open() {
    let dir = TempDir::new("dog");
    let (cfg, day) = (cfg(), session_day());
    let rules = WatchdogRules::default();
    let db = store_with_snapshot(&dir, &at_day(day - Duration::days(1), 15, 20, 0));
    let health = check(&db, Some(&at_day(day, 9, 40, 0)), &cfg, &rules);
    assert!(!health.ok && health.reason.contains("since the open"));
    assert!(!check(&dir.join("missing.db"), Some(&at_day(day, 11, 0, 0)), &cfg, &rules).ok);
}
