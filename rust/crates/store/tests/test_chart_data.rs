//! Port of tests/test_chart_data.py, plus the bar series from stored candles, ticks and INDstocks.
mod common;

use chrono::Duration;
use common::*;
use dcore::clock::session_bounds;
use parking_lot::Mutex;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::sync::Arc;
use store::chart_data::*;
use store::history_days::BrokerGet;

const ALGO_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS algo_trades (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    source TEXT NOT NULL, style TEXT, shadow INTEGER NOT NULL, side INTEGER, trade TEXT,
    expiry TEXT, strike REAL, kind TEXT, lots INTEGER, qty INTEGER, delta REAL,
    signal_ts INTEGER, entry_ts INTEGER, spot_in REAL, prem_in REAL, prem_in_mid REAL, atr REAL,
    stop REAL, target REAL, best REAL, moved INTEGER DEFAULT 0, prem_stop REAL, last_ts INTEGER,
    checked_ts INTEGER, stop_dist REAL, risk REAL,
    exit_ts INTEGER, spot_out REAL, prem_out REAL, reason TEXT, gross REAL, costs REAL, net REAL, r REAL,
    mark REAL, status TEXT NOT NULL DEFAULT 'open'
);
";

fn no_feed() -> FeedGetter {
    Box::new(|| None)
}

#[test]
fn markers_levels_and_backtest() {
    let dir = TempDir::new("chart");
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(ALGO_SCHEMA).unwrap();
    let cols = "source, style, shadow, side, trade, expiry, strike, kind, lots, qty, entry_ts, stop, target, moved, status";
    conn.execute_batch(&format!(
        "INSERT INTO algo_trades ({cols}, exit_ts, reason, net) VALUES ('ema_cross_5m', 'intraday', 1, 1, 'sell', '2026-12-15', 25750, 'PE', 1, 65, 1000, 25600, 25900, 0, 'closed', 1600, 'target', 1491.9);
         INSERT INTO algo_trades ({cols}) VALUES ('orb_15m', 'intraday', 0, -1, 'buy', '2026-12-15', 25700, 'PE', 2, 130, 2000, 25800, 25500, 1, 'open');"
    ))
    .unwrap();
    let bars = ChartBars::nifty(Arc::new(Mutex::new(conn)), no_feed(), &cfg(), Default::default()).unwrap();
    let marks = bars.markers(Some(0));
    let kinds: Vec<(String, bool)> = marks.iter().map(|m| (m["kind"].as_str().unwrap().into(), m["shadow"].as_bool().unwrap())).collect();
    assert_eq!(kinds, [("entry".to_string(), true), ("exit".to_string(), true), ("entry".to_string(), false)]);
    assert!(marks[1]["text"].as_str().unwrap().contains("target +1492"));
    assert!(marks[0]["text"].as_str().unwrap().contains("sell 25750 PE"));
    assert_eq!(
        bars.levels(),
        [json!({"source": "orb_15m", "shadow": false, "side": -1, "stop": 25800.0, "target": 25500.0, "trailing": true})]
    );
    let f = dir.join("bt.json");
    std::fs::write(
        &f,
        json!({"built": "2026-12-12T02:00:00", "columns": ["entry", "exit", "side", "reason", "net"],
               "trades": {"ema_cross_5m": [[900, 950, 1, "stop", -10.0], [1500, 1600, -1, "target", 20.0]]}})
        .to_string(),
    )
    .unwrap();
    let (names, built, got) = backtest_trades(Some(1000), Some("ema_cross_5m"), &f);
    assert_eq!(names, ["ema_cross_5m"]);
    assert!(built.as_str().unwrap().starts_with("2026-12-12"));
    assert_eq!(got.iter().map(|t| t["entry"].clone()).collect::<Vec<_>>(), [json!(1500)]);
    assert!(backtest_trades(Some(1000), None, &f).2.is_empty());
    assert!(backtest_trades(Some(1000), Some("nope"), &f).2.is_empty());
    assert_eq!(backtest_trades(Some(0), Some("x"), &dir.join("missing.json")), (vec![], Value::Null, vec![]));
    // without the algo's table there are no markers or levels
    let empty = ChartBars::nifty(Arc::new(Mutex::new(Connection::open_in_memory().unwrap())), no_feed(), &cfg(), Default::default()).unwrap();
    assert!(empty.markers(Some(0)).is_empty() && empty.levels().is_empty());
}

#[test]
fn shipped_backtest_file_reads() {
    if let Some(p) = backtest_trades_path().filter(|p| p.exists()) {
        let (names, built, _) = backtest_trades(Some(0), None, &p);
        assert!(names.iter().any(|n| n == "ema_cross_5m") && !built.is_null());
    }
}

struct Candles {
    asked: Mutex<usize>,
}

impl BrokerGet for Candles {
    fn get_json(&self, path: &str, params: &[(&str, String)], _timeout: f64) -> Result<Value, String> {
        *self.asked.lock() += 1;
        assert_eq!(path, "/market/historical/1minute");
        let start: i64 = params.iter().find(|(k, _)| *k == "start_time").unwrap().1.parse().unwrap();
        let rows: Vec<Value> = (0..375)
            .map(|i| json!({"ts": start / 1000 + 60 * i, "o": 100.0 + i as f64, "h": 101.0 + i as f64, "l": 99.0, "c": 100.5 + i as f64}))
            .collect();
        Ok(json!({"data": {"NIDX_40000001": {"candles": rows}}}))
    }
}

#[test]
fn bars_come_from_indstocks_then_the_store_then_desk_ticks() {
    let cfg = cfg();
    let dir = TempDir::new("chart");
    let tstore = store::telemetry::TelemetryStore::open(Some(&dir.db("desk.db")), &cfg).unwrap();
    let day = session_day();
    let now = at_day(day + Duration::days(1), 8, 0, 0);
    // ticks only for the last day
    let open = session_bounds(day, &cfg).0;
    for (i, spot) in [24000.0, 24010.0, 23990.0, 24005.0].iter().enumerate() {
        tstore.save_tick(&(open + Duration::seconds(10 * i as i64)), *spot, f64::NAN, 13.0, "test").unwrap();
    }
    let bars = ChartBars::nifty(tstore.shared_conn(), no_feed(), &cfg, Default::default()).unwrap();
    let (out, sources) = bars.series(2, Some(&now)).unwrap();
    assert_eq!(sources.into_iter().collect::<Vec<_>>(), ["desk ticks"]);
    assert_eq!(out.len(), 1);
    assert_eq!((out[0].o, out[0].h, out[0].l, out[0].c), (Some(24000.0), Some(24010.0), Some(23990.0), Some(24005.0)));

    let feed = Arc::new(Candles { asked: Mutex::new(0) });
    let f2 = feed.clone();
    let getter: FeedGetter = Box::new(move || Some(f2.clone() as Arc<dyn BrokerGet + Send + Sync>));
    let bars = ChartBars::nifty(tstore.shared_conn(), getter, &cfg, Default::default()).unwrap();
    let payload = bars.bars(2, Some(&now), None).unwrap();
    assert_eq!(payload["source"], json!("indstocks"));
    assert_eq!(payload["bars"].as_array().unwrap().len(), 375); // today has not opened: only the last session
    assert_eq!(payload["tz_offset_seconds"], json!(19800));
    assert_eq!(payload["note"], json!(""));
    assert_eq!(*feed.asked.lock(), 1);
    // a stored full day is never fetched again
    bars.bars(2, Some(&now), None).unwrap();
    assert_eq!(*feed.asked.lock(), 1);
}

/// Candles for the asked day: FULL_DAY + 5 bars for `full`, 10 for any other day; every ask is recorded.
struct DayCandles {
    cfg: dcore::Settings,
    full: chrono::NaiveDate,
    calls: Mutex<Vec<chrono::NaiveDate>>,
}

impl BrokerGet for DayCandles {
    fn get_json(&self, _path: &str, params: &[(&str, String)], _timeout: f64) -> Result<Value, String> {
        let start: i64 = params.iter().find(|(k, _)| *k == "start_time").unwrap().1.parse().unwrap();
        let start = start / 1000;
        let day = chrono::DateTime::from_timestamp(start, 0).unwrap().with_timezone(&dcore::clock::market_zone(&self.cfg)).date_naive();
        self.calls.lock().push(day);
        let lo = session_bounds(day, &self.cfg).0.timestamp();
        let n = if day == self.full { FULL_DAY + 5 } else { 10 };
        let rows: Vec<Value> = (0..n).map(|k| json!({"ts": lo + 60 * k, "o": 1.0, "h": 1.0, "l": 1.0, "c": 1.0})).collect();
        Ok(json!({"data": {"NIDX_40000001": {"candles": rows}}}))
    }
}

#[test]
fn series_keeps_complete_days_and_backs_off_short_ones() {
    // A complete past day is read once and kept; a past day the download leaves short is not asked for again
    // every minute (only after PAST_RETRY_SECONDS).
    let cfg = cfg();
    let now = at_day(d(2026, 12, 11), 11, 0, 0);
    let shared = Arc::new(Mutex::new(Connection::open_in_memory().unwrap()));
    let probe = ChartBars::nifty(shared.clone(), no_feed(), &cfg, Default::default()).unwrap();
    let days = probe.days(3, &now);
    let (full, short) = (days[0], days[1]);
    let feed = Arc::new(DayCandles { cfg: cfg.clone(), full, calls: Mutex::new(vec![]) });
    let f2 = feed.clone();
    let getter: FeedGetter = Box::new(move || Some(f2.clone() as Arc<dyn BrokerGet + Send + Sync>));
    let clock = Arc::new(Mutex::new(1000.0));
    let c2 = clock.clone();
    let bars = ChartBars::nifty(shared.clone(), getter, &cfg, Default::default()).unwrap().with_clock(move || *c2.lock());
    let (first, _) = bars.series(3, Some(&now)).unwrap();
    {
        let calls = feed.calls.lock();
        assert!(calls.contains(&full) && calls.contains(&short));
    }
    feed.calls.lock().clear();
    assert_eq!(bars.complete_days(), [full]);
    // the complete day is no longer read from the database: take it away there and it still comes back
    let (lo, hi) = (session_bounds(full, &cfg).0.timestamp(), session_bounds(full, &cfg).1.timestamp());
    shared.lock().execute("DELETE FROM chart_bars WHERE ts >= ? AND ts < ?", [lo, hi]).unwrap();
    *clock.lock() += 60.0;
    let (again, _) = bars.series(3, Some(&(now + Duration::minutes(1)))).unwrap();
    {
        let calls = feed.calls.lock();
        assert!(!calls.contains(&short) && !calls.contains(&full));
    }
    let k = (FULL_DAY + 5) as usize;
    assert_eq!(again[..k], first[..k]);
    *clock.lock() += PAST_RETRY_SECONDS;
    bars.series(3, Some(&(now + Duration::minutes(31)))).unwrap();
    let calls = feed.calls.lock();
    assert!(calls.contains(&short) && !calls.contains(&full));
}

/// Every minute of the asked day up to the clock.
struct LiveCandles {
    cfg: dcore::Settings,
    now: Arc<Mutex<i64>>,
}

impl BrokerGet for LiveCandles {
    fn get_json(&self, _path: &str, params: &[(&str, String)], _timeout: f64) -> Result<Value, String> {
        let start: i64 = params.iter().find(|(k, _)| *k == "start_time").unwrap().1.parse().unwrap();
        let day = chrono::DateTime::from_timestamp(start / 1000, 0).unwrap().with_timezone(&dcore::clock::market_zone(&self.cfg)).date_naive();
        let (lo, hi) = (session_bounds(day, &self.cfg).0.timestamp(), session_bounds(day, &self.cfg).1.timestamp());
        let until = hi.min(*self.now.lock());
        let rows: Vec<Value> = (lo..until).step_by(60).map(|ts| json!({"ts": ts, "o": 1.0, "h": 1.0, "l": 1.0, "c": 1.0})).collect();
        Ok(json!({"data": {"NIDX_40000001": {"candles": rows}}}))
    }
}

#[test]
fn todays_bars_run_to_the_close() {
    // On 14 and 15 Dec 2026 the live bars stopped at 15:24 (FULL_DAY bars counted as a complete day).
    let cfg = cfg();
    let shared = Arc::new(Mutex::new(Connection::open_in_memory().unwrap()));
    let at = Arc::new(Mutex::new(0));
    let feed = Arc::new(LiveCandles { cfg: cfg.clone(), now: at.clone() });
    let getter: FeedGetter = Box::new(move || Some(feed.clone() as Arc<dyn BrokerGet + Send + Sync>));
    let clock = Arc::new(Mutex::new(1000.0));
    let c2 = clock.clone();
    let bars = ChartBars::nifty(shared, getter, &cfg, Default::default()).unwrap().with_clock(move || *c2.lock());
    for (h, m) in [(15, 20), (15, 25), (15, 26), (15, 28), (15, 30)] {
        let now = at_day(d(2026, 12, 11), h, m, 5);
        *at.lock() = now.timestamp();
        *clock.lock() += 60.0;
        let (got, _) = bars.series(1, Some(&now)).unwrap();
        assert_eq!(got.last().unwrap().ts, at_day(d(2026, 12, 11), h, m, 0).timestamp() - if (h, m) == (15, 30) { 60 } else { 0 });
    }
}
