//! Port of tests/test_practice_and_history.py: practice market changes in place, and the live chain recorded for
//! the History tab.

mod common;

use common::*;
use dcore::Settings;
use feeds::feeds::{BrokerFeed, SyntheticFeed, SyntheticOptions};
use serde_json::{json, Value};
use store::telemetry::TelemetryStore;

fn view(d: &app::state::DeskState, source: Value, extra: Value) -> (u16, Value) {
    let mut body = json!({"source": source});
    if let Value::Object(m) = extra {
        body.as_object_mut().unwrap().extend(m);
    }
    call(d, "POST", "/data/view", Some(&body))
}

fn open(payload: &Value) -> Vec<Value> {
    payload["simulator"]["positions"].as_array().unwrap().iter().filter(|p| p["status"] == "open").cloned().collect()
}

#[test]
fn changing_the_practice_market_keeps_the_time_and_open_trades() {
    let dir = TmpDir::new("practice-keep");
    let d = desk(&dir, 7);
    let (status, before) = view(&d, json!({"mode": "synthetic", "action": "none"}), json!({"simulator": {"action": "place", "key": "short_strangle"}}));
    assert!(status == 200 && open(&before).len() == 1);
    let clock = d.market_clock();

    let spot = f(&before["spot"]) + 50.0;
    let (status, after) = view(&d, json!({"mode": "synthetic", "action": "adjust", "market": {"spot": spot, "vix": 14}}), json!({}));
    assert_eq!(status, 200);
    assert_eq!(d.market_clock(), clock); // same minute: nothing was restarted
    assert!(f(&after["market"]["spot"]) == spot && f(&after["market"]["vix"]) == 14.0);
    assert_eq!(f(&after["spot"]), spot);
    assert_eq!(open(&after).len(), 1); // the paper trade is still there, marked at the new prices
    assert_eq!(after["simulator"]["positions"][0]["trade_id"], before["simulator"]["positions"][0]["trade_id"]);

    // A big move is felt at once: the short strangle hits its stop-loss without waiting for a step.
    let (status, crash) = view(&d, json!({"mode": "synthetic", "action": "adjust", "market": {"spot": spot + 500.0, "vix": 20}}), json!({}));
    assert!(status == 200 && open(&crash).is_empty());
    assert_eq!(crash["simulator"]["positions"][0]["exit_reason"], "sl");
}

#[test]
fn only_the_changed_inputs_move() {
    let dir = TmpDir::new("practice-only");
    let d = desk(&dir, 7);
    view(&d, json!({"mode": "synthetic", "action": "step"}), json!({}));
    view(&d, json!({"mode": "synthetic", "action": "step"}), json!({}));
    let walked = d.market_frame().spot; // the spot has walked away from where it started
    let (status, v) = view(&d, json!({"mode": "synthetic", "action": "adjust", "market": {"vix": 25}}), json!({}));
    assert_eq!(status, 200);
    assert_eq!(f(&v["spot"]), walked); // changing VIX did not put the spot back
    assert_eq!(f(&v["vix"]), 25.0);
}

#[test]
fn a_bad_practice_input_is_refused_and_changes_nothing() {
    let dir = TmpDir::new("practice-bad");
    let d = desk(&dir, 7);
    let vix = d.market_frame().vix;
    let (status, payload) = view(&d, json!({"mode": "synthetic", "action": "adjust", "market": {"vix": 999}}), json!({}));
    assert!(status == 400 && s(&payload["error"]).contains("vix"), "{payload}");
    assert_eq!(d.market_frame().vix, vix);
}

#[test]
fn a_new_seed_still_starts_a_new_market() {
    let dir = TmpDir::new("practice-seed");
    let d = desk(&dir, 7);
    let (status, v) = view(&d, json!({"mode": "synthetic", "action": "reset", "seed": 11, "market": {}}), json!({}));
    assert!(status == 200 && v["seed"] == 11);
}

#[test]
fn the_live_chain_is_recorded_for_history_once_per_interval() {
    let dir = TmpDir::new("practice-record");
    let d = desk(&dir, 7);
    let cfg = Settings::default();
    let mut feed = SyntheticFeed::new(SyntheticOptions { cfg: cfg.clone(), ..Default::default() });
    let store = TelemetryStore::open(Some(&dir.join("desk.db").to_string_lossy()), &cfg).unwrap();
    let mut rec = |y, m, day, h, min| {
        d.record_live(&feed.fetch_frame(&at(y, m, day, h, min)).unwrap(), &store)
    };
    assert!(rec(2026, 12, 9, 10, 0));
    assert!(!rec(2026, 12, 9, 10, 1)); // too soon
    assert!(!rec(2026, 12, 9, 10, 3)); // still inside 5 minutes
    assert!(rec(2026, 12, 9, 10, 5));
    assert!(!rec(2026, 12, 9, 19, 0)); // market closed
    assert!(!rec(2026, 12, 13, 10, 0)); // a Sunday
    store.close();

    let captures = get(&d, "/data/captures");
    assert_eq!(captures["day"], "2026-12-09");
    assert_eq!(captures["captures"].as_array().unwrap().len(), 2);
}
