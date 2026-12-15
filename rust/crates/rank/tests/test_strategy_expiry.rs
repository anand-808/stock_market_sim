//! The strategies page builds on the expiry you pick (DeskOptions::strategy_expiry), not only the nearest.
mod common;

use common::*;
use rank::desk::{desk_view, DeskOptions};
use serde_json::Value;

fn view(exp: Option<chrono::NaiveDate>) -> Value {
    let fa = frame("A");
    let now = dt(inputs()["now"].as_str().unwrap());
    desk_view(&fa, &cfg(), &DeskOptions { now: Some(now), strategy_expiry: exp, ..Default::default() }).unwrap()
}

fn leg_expiries(v: &Value) -> Vec<String> {
    let mut out = vec![];
    for s in v["strategies"].as_array().unwrap() {
        if let Some(Value::Array(legs)) = s.get("legs") {
            for l in legs {
                if let Some(e) = l.get("expiry").and_then(|e| e.as_str()) {
                    out.push(e.to_string());
                }
            }
        }
    }
    out
}

#[test]
fn strategies_follow_the_picked_expiry() {
    let base = view(None);
    let nearest = base["expiry"].as_str().unwrap().to_string();
    assert_eq!(base["strategy_expiry"], nearest.as_str());
    let all: Vec<String> = base["expiries"].as_array().unwrap().iter().map(|e| e.as_str().unwrap().to_string()).collect();
    assert!(all.len() >= 2, "the test chain needs two expiries: {all:?}");
    let later = all[1].clone();
    let base_legs = leg_expiries(&base);
    assert!(!base_legs.is_empty());

    let picked = view(Some(day(&later)));
    assert_eq!(picked["strategy_expiry"], later.as_str());
    assert_eq!(picked["expiry"], nearest.as_str(), "the rest of the page keeps the nearest expiry");
    assert!(picked["strategy_days_to_expiry"].as_f64().unwrap() > base["strategy_days_to_expiry"].as_f64().unwrap());
    let legs = leg_expiries(&picked);
    assert!(!legs.is_empty());
    // strategies that do not choose their own expiry are built on the picked one
    let on_later = legs.iter().filter(|e| **e == later).count();
    let on_later_before = base_legs.iter().filter(|e| **e == later).count();
    assert!(on_later > on_later_before, "{on_later} legs on {later} (was {on_later_before})");
    assert_ne!(base["strategies"], picked["strategies"]);
}

#[test]
fn an_expiry_the_chain_does_not_have_falls_back_to_the_nearest() {
    let base = view(None);
    let v = view(Some(day("2031-01-01")));
    assert_eq!(v["strategy_expiry"], base["expiry"]);
    assert_eq!(v["strategies"], base["strategies"]);
}
