//! The trade journal: simulator trades keep the order gateway's advice and the trader's reason, and the
//! journal adds them up by day, by whether the advice was followed, and by strategy.

mod common;

use common::*;
use serde_json::{json, Value};
use server::Desk;

fn place(d: &app::state::DeskState, title: &str, advice: Value) -> String {
    let frame = d.market_frame();
    let e = dcore::clock::date_iso(frame.expiries()[0]);
    let strike = (frame.spot / 50.0).round() * 50.0;
    let out = post(d, "/data/simlab", &json!({"action": "execute", "title": title, "source_mode": "synthetic",
        "sl_gd": -1e9, "target_gd": 1e9, "advice": advice,
        "legs": [{"kind": "U", "side": "sell", "strike": strike, "expiry": e, "units": 1}]}));
    out["positions"].as_array().unwrap().last().unwrap()["trade_id"].as_str().unwrap().to_string()
}

#[test]
fn closed_trades_come_with_the_gateways_advice() {
    let dir = TmpDir::new("journal");
    let d = desk(&dir, 7);
    let a = place(&d, "Short call A", json!({"take": true, "side": "selling", "prob_profit": 0.71, "expected_value": 420.5,
        "reasons": ["theta is on your side"], "suggested_sl": -3000, "sl_gd": -2500, "why": "range day, IV high",
        "secret": "dropped", "via": "gateway"}));
    let b = place(&d, "Short call B", json!({"take": false, "reasons": ["event tomorrow"], "why": "felt lucky"}));
    let c = place(&d, "Short call C", Value::Null);
    let st = post(&d, "/data/simlab", &json!({"action": "state"}));
    let pa = st["positions"].as_array().unwrap().iter().find(|p| p["trade_id"] == a.as_str()).unwrap().clone();
    assert_eq!(pa["advice"]["take"], true);
    assert_eq!(pa["advice"]["why"], "range day, IV high");
    assert!(pa["advice"].get("secret").is_none(), "unknown fields are dropped: {}", pa["advice"]);

    // open trades are not in the journal yet
    let j = get(&d, "/data/journal?days=7");
    assert_eq!(j["entries"].as_array().unwrap().iter().filter(|e| e["source"] == "simulator").count(), 0, "{j}");

    for id in [&a, &b, &c] {
        post(&d, "/data/simlab", &json!({"action": "exit_position", "trade_id": id}));
    }
    post(&d, "/data/simlab", &json!({"action": "journal_note", "trade_id": b, "note": "should have waited for the event"}));
    let j = get(&d, "/data/journal?days=7");
    let sim: Vec<&Value> = j["entries"].as_array().unwrap().iter().filter(|e| e["source"] == "simulator").collect();
    assert_eq!(sim.len(), 3, "{j}");
    let eb = sim.iter().find(|e| e["id"] == b.as_str()).unwrap();
    assert_eq!(eb["group"], "against");
    assert_eq!(eb["why"], "felt lucky");
    assert_eq!(eb["note"], "should have waited for the event");
    assert_eq!(eb["advice"]["take"], false);
    assert_eq!(sim.iter().find(|e| e["id"] == a.as_str()).unwrap()["group"], "followed");
    assert_eq!(sim.iter().find(|e| e["id"] == c.as_str()).unwrap()["group"], "none");
    // the sums: every group seen once, the totals add up
    let groups: Vec<&str> = j["advice"].as_array().unwrap().iter().map(|g| g["group"].as_str().unwrap()).collect();
    for g in ["followed", "against", "none"] {
        assert!(groups.contains(&g), "{groups:?}");
    }
    let net: f64 = sim.iter().map(|e| e["net"].as_f64().unwrap()).sum();
    let algo_net: f64 = j["entries"].as_array().unwrap().iter().filter(|e| e["source"] == "algo").map(|e| e["net"].as_f64().unwrap()).sum();
    assert!((j["total"]["net"].as_f64().unwrap() - (net + algo_net)).abs() < 2.0, "{}", j["total"]);
    assert!(j["by_day"].as_array().unwrap().len() >= 1);
    assert!(j["by_signal"].as_array().unwrap().iter().any(|s| s["name"] == "Short call A"));

    // bad input
    assert_eq!(call(&d, "GET", "/data/journal?days=0", None).0, 400);
    assert_eq!(call(&d, "GET", "/data/journal?days=x", None).0, 400);
    let (code, _) = call(&d, "POST", "/data/simlab", Some(&json!({"action": "journal_note", "trade_id": "S9999", "note": "x"})));
    assert_eq!(code, 400);
    d.close();
}
