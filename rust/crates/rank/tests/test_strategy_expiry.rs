//! The strategies page builds on the expiry you pick (DeskOptions::strategy_expiry), not only the nearest.
mod common;

use common::*;
use rank::desk::{build_for, desk_view, BuildOn, DeskOptions};
use quant::pricing::price_chain;
use serde_json::Value;
use strat::strategies::FULL_LIBRARY;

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
    // every one of them, the buying ones too: their own rule (the nearest, for a trade of a day) is for no pick at all
    assert!(legs.iter().all(|e| *e == later), "legs off {later}: {legs:?}");
    assert_ne!(base["strategies"], picked["strategies"]);
}

#[test]
fn an_expiry_the_chain_does_not_have_falls_back_to_the_nearest() {
    let base = view(None);
    let v = view(Some(day("2031-01-01")));
    assert_eq!(v["strategy_expiry"], base["expiry"]);
    assert_eq!(v["strategies"], base["strategies"]);
}

#[test]
fn both_sides_and_every_holding_time_are_on_the_picked_expiry() {
    let (fa, now) = (frame("A"), dt(inputs()["now"].as_str().unwrap()));
    let priced = price_chain(&fa, &cfg(), Some(now), "black-76").unwrap();
    for expiry in priced.expiries() {
        let v = view(Some(expiry));
        let built = v["strategies"].as_array().unwrap().iter().filter(|s| s["legs"].is_array());
        let sides: std::collections::BTreeSet<&str> = built.map(|s| s["family"].as_str().unwrap()).collect();
        assert_eq!(sides.into_iter().collect::<Vec<_>>(), ["buying", "selling"]);
        assert!(leg_expiries(&v).iter().all(|e| *e == expiry.to_string()));
        // what the entry evaluator judges
        for key in FULL_LIBRARY.keys() {
            for holding in ["intraday", "btst", "swing"] {
                let Ok(b) = build_for(key, &priced, BuildOn { expiry, picked: true }, &cfg(), None, None, holding) else { continue };
                assert!(b.legs.iter().all(|l| l.expiry == expiry), "{key} held {holding}: {:?}", b.legs);
            }
        }
    }
}

#[test]
fn a_later_expiry_reaches_its_far_strikes_and_the_nearest_does_not() {
    let (fa, now) = (frame("A"), dt(inputs()["now"].as_str().unwrap()));
    let all = fa.expiries();
    let (near, later) = (all[0], all[1]);
    // the chain as the feed splits it: a few strikes in the frame, the rest beside it
    let mid = (fa.spot / 50.0).round() * 50.0;
    let (rows, far): (Vec<_>, Vec<_>) = fa.rows.iter().cloned().partition(|r| (r.strike - mid).abs() <= 150.0);
    let narrow = dcore::ChainFrame { rows, ..fa.clone() };
    let build = |exp, far: &[dcore::ChainRow]| {
        let v = desk_view(&narrow, &cfg(), &DeskOptions { now: Some(now), strategy_expiry: Some(exp), strategy_far: far, ..Default::default() }).unwrap();
        v["strategies"].as_array().unwrap().iter().filter(|s| s["legs"].is_array()).count()
    };
    assert!(build(later, &far) > build(later, &[]));
    assert_eq!(build(near, &far), build(near, &[]));
}
