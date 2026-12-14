//! The desk parts of tests/test_models_view.py: position insights for a SimLab condor opened through the desk,
//! the /data/models route, and the exit manager getting the fall model and the regime.

mod common;

use app::background::LabAdapter;
use common::*;
use dcore::clock::Holidays;
use dcore::Settings;
use decide::models_view::{market_now, position_insights, runtime_map};
use serde_json::json;
use server::Desk;

#[test]
fn position_insights_for_a_simlab_condor() {
    let bars = dcore::trained::history_bars();
    if bars.len() < 300 {
        return;
    }
    let cfg = Settings::default();
    let after_close = at(2026, 12, 9, 18, 0);
    let dir = TmpDir::new("models-insights");
    let d = desk(&dir, 7);
    let v = post_view(&d, json!({"source": {"mode": "synthetic", "action": "none"}}));
    let condor = v["strategies"].as_array().unwrap().iter().find(|s| s["key"] == "iron_condor").unwrap().clone();
    post(&d, "/data/simlab", &json!({"action": "execute", "title": condor["title"], "legs": condor["legs"], "sl_gd": -3000.0, "target_gd": 5000.0}));
    d.with_inner(|g| {
        let lab = &g.simlab;
        let market = market_now(&bars, lab.sim_spot, lab.sim_vix, &after_close, &[], None, None, &cfg, &Holidays::new(), true);
        let items = position_insights(&LabAdapter(lab), &market, &after_close, &cfg);
        assert_eq!(items.len(), 1);
        let item = &items[0];
        assert_eq!(item["side"], "net seller");
        let be = item["expiry_odds"]["breakevens"].as_array().unwrap();
        assert!(f(&be[0]) < lab.sim_spot && lab.sim_spot < f(&be[1])); // a condor profits between its breakevens
        let chance = f(&item["expiry_odds"]["chance_profit"]);
        assert!(0.0 < chance && chance < 1.0);
        let o = &item["overnight"];
        assert!(f(&o["pnl_worst_1pct"]) <= f(&o["pnl_q05"]) && f(&o["pnl_q05"]) <= f(&o["pnl_median"]));
    });
    d.close();
}

#[test]
fn models_route_and_runtime_map() {
    let dir = TmpDir::new("models-route");
    let d = desk(&dir, 7);
    let (status, payload) = call(&d, "GET", "/data/models", None);
    assert!(status == 200 && payload["models"].as_array().unwrap().len() == 6 && !payload["runtime"].as_array().unwrap().is_empty());
    d.close();
    let parts: Vec<String> = runtime_map(Some("watching 1 position(s)")).iter().map(|r| s(&r["part"]).to_string()).collect();
    for want in ["Desk (web server)", "Exit guard", "Trained models"] {
        assert!(parts.iter().any(|p| p == want), "{want}");
    }
}

#[test]
fn exit_manager_gets_the_fall_model_and_regime() {
    let dir = TmpDir::new("models-em");
    let d = desk(&dir, 7);
    post_view(&d, json!({"source": {"mode": "synthetic", "action": "none"}}));
    d.set_exit_manager(&json!({"on": true}), &Settings::default()).unwrap();
    d.with_inner(|g| {
        let em = g.sim.exit_manager.as_ref().unwrap();
        assert!(em.fall_table.is_some());
        assert!(["calm", "trending", "stressed"].contains(&em.regime.as_deref().unwrap_or("")), "{:?}", em.regime);
    });
    d.close();
}
