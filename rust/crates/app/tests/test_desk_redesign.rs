//! The desk redesign through the HTTP routes: the strategies' expiry, GTT exits on simulator trades, and the
//! chart of another instrument.
mod common;

use common::*;
use serde_json::{json, Value};
use server::Desk;

fn synthetic(extra: Value) -> Value {
    let mut body = json!({"source": {"mode": "synthetic", "action": "none"}});
    if let (Value::Object(b), Value::Object(e)) = (&mut body, extra) {
        b.extend(e);
    }
    body
}

#[test]
fn the_view_builds_strategies_on_the_picked_expiry() {
    let dir = TmpDir::new("redesign-expiry");
    let d = desk(&dir, 7);
    let v = post_view(&d, synthetic(json!({})));
    let nearest = v["expiry"].as_str().unwrap().to_string();
    assert_eq!(v["strategy_expiry"], nearest.as_str());
    let all: Vec<String> = v["expiries"].as_array().unwrap().iter().map(|e| e.as_str().unwrap().to_string()).collect();
    assert!(all.len() >= 2, "{all:?}");
    let later = all[1].clone();
    let w = post_view(&d, synthetic(json!({"strategy_expiry": later})));
    assert_eq!(w["strategy_expiry"], later.as_str());
    assert_eq!(w["expiry"], nearest.as_str());
    // a date the chain does not have, or none, is the nearest expiry
    let x = post_view(&d, synthetic(json!({"strategy_expiry": "2040-01-01"})));
    assert_eq!(x["strategy_expiry"], nearest.as_str());
    let y = post_view(&d, synthetic(json!({"strategy_expiry": null})));
    assert_eq!(y["strategy_expiry"], nearest.as_str());
    d.close();
}

#[test]
fn gtt_exits_through_the_simulator_route() {
    let dir = TmpDir::new("redesign-xgtt");
    let d = desk(&dir, 7);
    let frame = d.market_frame();
    let e = dcore::clock::date_iso(frame.expiries()[0]);
    let strike = (frame.spot / 50.0).round() * 50.0;
    let out = post(&d, "/data/simlab", &json!({"action": "execute", "title": "Short call", "source_mode": "synthetic",
        "sl_gd": -1e9, "target_gd": 1e9,
        "legs": [{"kind": "U", "side": "sell", "strike": strike, "expiry": e, "units": 1}]}));
    let tid = out["positions"][0]["trade_id"].as_str().unwrap().to_string();
    let spot = out["sim_spot"].as_f64().unwrap();
    let st = post(&d, "/data/simlab", &json!({"action": "place_exit_gtt", "trade_id": tid,
        "triggers": [{"trigger_type": "spot_above", "trigger_value": spot + 200.0},
                     {"trigger_type": "pnl_above", "trigger_value": 1e8}]}));
    let gtts = st["exit_gtts"].as_array().unwrap();
    assert_eq!(gtts.len(), 2);
    assert!(gtts.iter().all(|g| g["status"] == "pending" && g["oco"].is_string()));
    // a bad trigger is refused with a message
    let (code, bad) = call(&d, "POST", "/data/simlab", Some(&json!({"action": "place_exit_gtt", "trade_id": tid,
        "triggers": [{"trigger_type": "spot_sideways", "trigger_value": 1.0}]})));
    assert_eq!(code, 400, "{bad}");
    // the market moves through the stop: the trade is exited and the other half of the pair cancelled
    let st = post(&d, "/data/simlab", &json!({"action": "set_market", "spot": spot + 250.0}));
    let g = st["exit_gtts"].as_array().unwrap();
    assert_eq!(g[0]["status"], "triggered");
    assert_eq!(g[1]["status"], "cancelled");
    assert!(st["positions"][0]["legs"].as_array().unwrap().iter().all(|l| l["status"] == "exited"));
    // cancelling one by hand
    let out = post(&d, "/data/simlab", &json!({"action": "execute", "title": "Short call", "source_mode": "synthetic",
        "sl_gd": -1e9, "target_gd": 1e9,
        "legs": [{"kind": "U", "side": "sell", "strike": strike, "expiry": e, "units": 1}]}));
    let tid2 = out["positions"].as_array().unwrap().last().unwrap()["trade_id"].as_str().unwrap().to_string();
    let st = post(&d, "/data/simlab", &json!({"action": "place_exit_gtt", "trade_id": tid2,
        "triggers": [{"trigger_type": "pnl_below", "trigger_value": -1e8}]}));
    let id = st["exit_gtts"].as_array().unwrap().last().unwrap()["gtt_id"].as_str().unwrap().to_string();
    let st = post(&d, "/data/simlab", &json!({"action": "cancel_exit_gtt", "gtt_id": id}));
    assert_eq!(st["exit_gtts"].as_array().unwrap().last().unwrap()["status"], "cancelled");
    assert!(st.get("archive").is_some() && st.get("position_curves").is_some());
    d.close();
}

#[test]
fn the_chart_of_another_instrument_says_what_it_needs() {
    let dir = TmpDir::new("redesign-chart");
    let d = desk(&dir, 7);
    // no broker connected: an empty chart with a note, not an error
    let v = get(&d, "/data/instrument_chart?code=NSE_2885&name=RELIANCE&days=30");
    assert_eq!(v["bars"], json!([]));
    assert_eq!(v["interval"], "60minute");
    assert!(v["note"].as_str().unwrap().contains("INDstocks"), "{v}");
    let v = get(&d, "/data/instrument_chart?expiry=2026-12-29&strike=25000&option_type=CE&name=NIFTY%2025000%20CE");
    assert_eq!(v["bars"], json!([]));
    assert!(!v["note"].as_str().unwrap().is_empty());
    // bad input is refused
    let (code, _) = call(&d, "GET", "/data/instrument_chart?code=NSE_1&interval=2minute", None);
    assert_eq!(code, 400);
    let (code, _) = call(&d, "GET", "/data/instrument_chart?code=NSE%201;drop", None);
    assert_eq!(code, 400);
    let (code, _) = call(&d, "GET", "/data/instrument_chart?code=NSE_1&days=x", None);
    assert_eq!(code, 400);
    d.close();
}
