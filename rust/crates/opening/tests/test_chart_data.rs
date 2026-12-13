//! The algo parts of tests/test_chart_data.py: the algo's trades (in the table made by algo_auto's SCHEMA) as
//! chart markers and open trades' levels, and the backtest trades file. (store's own tests port the same test
//! with a copy of the schema; here it is the real one.)
mod common;

use common::*;
use opening::algo_auto::SCHEMA as ALGO_SCHEMA;
use parking_lot::Mutex;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::sync::Arc;
use store::chart_data::{backtest_trades, ChartBars, FeedGetter};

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
}

/// The algo engine's own rows show on the chart: an engine run's trades become entry and exit markers.
#[test]
fn engine_trades_become_markers() {
    let m = minutes("m3");
    let eng = run_engine(&m, source_for("ema_cross_5m", true, 0.3), None, &[], None);
    let rows = eng.rows("1=1", &[]).unwrap();
    assert!(!rows.is_empty());
    let bars = ChartBars::nifty(eng.conn.clone(), no_feed(), &cfg(), Default::default()).unwrap();
    let marks = bars.markers(Some(0));
    let closed = rows.iter().filter(|r| r["status"] == "closed").count();
    assert_eq!(marks.len(), rows.len() + closed);
    assert!(bars.levels().len() == rows.iter().filter(|r| r["status"] == "open").count());
}
