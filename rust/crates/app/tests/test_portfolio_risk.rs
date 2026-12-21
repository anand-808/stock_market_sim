//! The risk view across desks and the day rules' settings through the desk's routes: GET /data/portfolio_risk adds
//! this desk's books to the other desk's snapshot in the shared folder (Bank Nifty with a bank stock counted as one
//! bet), and POST /data/day_rules saves the rules both desks' algo books follow. The simulator (SimLab) follows none.

mod common;

use common::*;
use misc::portfolio_risk::{write_snapshot, BookRisk, DeskSnapshot, Exposure, BANKS};
use serde_json::{json, Value};

fn short_call(d: &app::state::DeskState, sl: f64, units: i64) -> Value {
    let frame = d.market_frame();
    let e = dcore::clock::date_iso(frame.expiries()[0]);
    let strike = (frame.spot / 50.0).round() * 50.0;
    json!({"action": "execute", "title": "Short call", "source_mode": "synthetic", "sl_gd": sl, "target_gd": 1e9,
        "legs": [{"kind": "U", "side": "sell", "strike": strike, "expiry": e, "units": units}]})
}

fn other_desk() -> DeskSnapshot {
    let book = |name: &str, und: &str, spot: f64, delta: f64| BookRisk {
        source: "algo".into(),
        book: name.into(),
        underlying: und.into(),
        spot,
        exposure: Exposure { positions: 1, margin: 100_000.0, delta, gamma: 0.0, theta: -500.0, vega: -2000.0 },
    };
    DeskSnapshot {
        desk: "Bank Nifty".into(),
        written_unix: chrono::Utc::now().timestamp(),
        written_at: "now".into(),
        books: vec![book("p5i", "BANKNIFTY", 55_000.0, -30.0), book("stocks", "HDFCBANK", 1_900.0, -550.0)],
    }
}

#[test]
fn the_risk_view_adds_up_both_desks() {
    let dir = TmpDir::new("risk_view");
    let d = desk(&dir, 7);
    write_snapshot(&dir.join("shared"), &other_desk()).unwrap();
    let out = post(&d, "/data/simlab", &short_call(&d, -1e9, 1));
    assert!(out.get("error").is_none(), "{out}");
    let v = get(&d, "/data/portfolio_risk");
    let risk = &v["risk"];
    let desks: Vec<&str> = risk["desks"].as_array().unwrap().iter().map(|x| x["desk"].as_str().unwrap()).collect();
    assert_eq!(desks.len(), 2, "{desks:?}");
    assert!(desks.contains(&"Bank Nifty"));
    let rows = risk["rows"].as_array().unwrap();
    let lab = rows.iter().find(|r| r["book"] == "SimLab").expect("SimLab row");
    assert_eq!(lab["positions"], 1);
    assert!(lab["delta"].as_f64().unwrap() < 0.0, "{lab}"); // a sold call
    assert_eq!(risk["total"]["positions"], 3);
    let banks = risk["groups"].as_array().unwrap().iter().find(|g| g["name"] == BANKS).expect("banks group");
    let expected = -30.0 * 55_000.0 + -550.0 * 1_900.0 * 0.95;
    assert!((banks["delta_rupees"].as_f64().unwrap() - expected).abs() < 1.0, "{banks}");
    assert_eq!(banks["members"].as_array().unwrap().len(), 2);
    // this desk's own snapshot is in the shared folder now, for the other desk
    let mine = misc::portfolio_risk::read_snapshots(&dir.join("shared"));
    assert_eq!(mine.len(), 2);
    // the day rules part: off in tests, and the simulator has no row (it follows no day rules)
    assert_eq!(v["day_rules"]["enabled"], false);
    assert!(!v["day_rule_books"].as_array().unwrap().iter().any(|b| b["book"] == "SimLab"));
}

#[test]
fn day_rules_are_saved_for_both_desks_and_the_simulator_ignores_them() {
    let dir = TmpDir::new("day_rules_route");
    let d = desk(&dir, 7);
    let (code, msg) = refused(&d, "POST", "/data/day_rules", Some(&json!({"daily_loss": -5})));
    assert_eq!(code, 400, "{msg}");
    let (code, _) = refused(&d, "POST", "/data/day_rules", Some(&json!({"gap_factor": 0.5})));
    assert_eq!(code, 400);
    let saved = post(&d, "/data/day_rules", &json!({"enabled": true, "daily_loss": "2,000", "monthly_loss": 10000, "profit_stop": 3000, "gap_factor": 1.5}));
    assert_eq!(saved["day_rules"]["daily_loss"], 2000.0);
    assert_eq!(saved["day_rules"]["placeholder"], false);
    let file = misc::day_rules::load(&dir.join("shared"));
    assert!(file.enabled && file.daily_loss == 2000.0 && file.monthly_loss == 10000.0);
    let v = get(&d, "/data/portfolio_risk");
    assert_eq!(v["day_rules"]["profit_stop"], 3000.0);
    // the simulator: four lots losing Rs 4,000 at the stop go through whole, past the Rs 2,000 limit
    let out = post(&d, "/data/simlab", &short_call(&d, -4000.0, 4));
    assert!(out.get("day_rules_note").is_none(), "{out}");
    assert_eq!(out["positions"].as_array().unwrap().last().unwrap()["legs"][0]["units"], 4);
    // held overnight, and with no real stop at all: still whole, still allowed
    let mut body = short_call(&d, -4000.0, 4);
    body["holding"] = json!("btst");
    let out = post(&d, "/data/simlab", &body);
    assert_eq!(out["positions"].as_array().unwrap().last().unwrap()["legs"][0]["units"], 4);
    let out = post(&d, "/data/simlab", &short_call(&d, -1e9, 1));
    assert!(out.get("error").is_none(), "{out}");
    // as many trades as you like: ten more in a row all open
    for _ in 0..10 {
        let out = post(&d, "/data/simlab", &short_call(&d, -4000.0, 1));
        assert!(out.get("error").is_none(), "{out}");
    }
    let out = get(&d, "/data/simlab");
    assert_eq!(out["archive"]["open_count"], 13);
}
