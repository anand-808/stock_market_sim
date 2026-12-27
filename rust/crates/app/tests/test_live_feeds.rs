//! The synthetic-market desk parts of tests/test_live_feeds.py: search and watch, SimLab baskets with max profit
//! and loss, SL and target, GTT orders, and undo/reopen after a live auto-exit. The two tests that connect the
//! INDstocks feed through the desk (test_broker_registry_and_desk_state_live_mode,
//! test_live_picker_evaluator_and_simlab_whatif_exit_undo) are covered by the golden replay's live section
//! (tests/golden_app.rs, a fake broker) and by the feeds crate's own IndstocksFeed tests.

mod common;

use app::state::DeskState;
use common::*;
use serde_json::{json, Value};
use server::Desk;
use sim::simlab::SimulationSession;

fn lab(d: &DeskState, body: Value) -> Value {
    let out = post(d, "/data/simlab", &body);
    assert!(out.get("error").is_none(), "{out}");
    out
}

fn condor(d: &DeskState) -> Value {
    let v = post_view(d, json!({"source": {"mode": "synthetic", "action": "none"}}));
    v["strategies"].as_array().unwrap().iter().find(|s| s["key"] == "iron_condor").unwrap().clone()
}

#[test]
fn desk_state_synthetic_search_and_watch() {
    let dir = TmpDir::new("lf-search");
    let d = desk(&dir, 7);
    let res = get(&d, "/data/search?q=NIFTY");
    assert!(res["source"] == "synthetic" && !res["results"].as_array().unwrap().is_empty());
    let opt = res["results"].as_array().unwrap().iter().find(|r| r["instrument_type"] == "OPT").unwrap().clone();
    let added = post(&d, "/data/watch", &json!({"action": "add", "instrument": opt}));
    assert!(added["watched"].as_array().unwrap().len() == 1 && f(&added["watched"][0]["ltp"]) > 0.0);
    let removed = post(&d, "/data/watch", &json!({"action": "remove", "ws_code": opt["ws_code"]}));
    assert_eq!(removed["watched"], json!([]));
    d.close();
}

fn near(a: &Value, b: &Value, abs: f64) -> bool {
    (f(a) - f(b)).abs() <= abs
}

fn rel(a: &Value, b: &Value, r: f64) -> bool {
    (f(a) - f(b)).abs() <= r * f(b).abs()
}

#[test]
fn basket_max_profit_loss_sl_target_and_gtt_orders() {
    let dir = TmpDir::new("lf-basket");
    let d = desk(&dir, 7);
    let ic = condor(&d);
    assert_eq!(ic["legs"].as_array().unwrap().len(), 4);

    let preview = lab(&d, json!({"action": "preview_basket", "legs": ic["legs"], "sl_multiple": 1.0, "target_fraction": 0.5}));
    assert!(near(&preview["max_profit"], &ic["max_profit"], 1.0) && near(&preview["max_loss"], &ic["max_loss"], 1.0));
    assert!(near(&preview["sl_gd"], &ic["exit"]["sl_gd"], 1.0) && near(&preview["target_gd"], &ic["exit"]["target_gd"], 1.0));
    let m = &ic["margin"];
    assert!(f(&m["gross_exposure"]) > 0.0 && f(&m["buy_premium"]) > 0.0 && f(&m["broker_total"]) > f(&m["total"]));
    assert!(rel(&preview["margin_required"], &m["broker_total"], 0.05) && f(&preview["margin_required"]) > 40_000.0);

    let sim = lab(&d, json!({"action": "execute", "title": ic["title"], "legs": ic["legs"], "sl_multiple": 1.0, "target_fraction": 0.5}));
    let p = &sim["positions"][0];
    assert!(near(&p["max_profit"], &ic["max_profit"], 1.0) && near(&p["max_loss"], &ic["max_loss"], 1.0));
    assert!(near(&p["sl_gd"], &ic["exit"]["sl_gd"], 1.0) && near(&p["target_gd"], &ic["exit"]["target_gd"], 1.0));
    assert!(rel(&p["margin_required"], &preview["margin_required"], 0.05) && near(&sim["margin_required"], &p["margin_required"], 1.0));

    // A GTT order with its own SL and target.
    let trig_spot = ((f(&sim["base_spot"]) + 250.0) * 100.0).round() / 100.0;
    let gtt_res = lab(&d, json!({"action": "place_gtt", "title": "Breakout Iron condor", "trigger_type": "spot_above", "trigger_value": trig_spot,
                                 "legs": ic["legs"], "sl_gd": -2500.0, "target_gd": 6000.0}));
    let gtt = gtt_res["gtts"][0].clone();
    assert_eq!(gtt["status"], "pending");
    assert_eq!(lab(&d, json!({"action": "cancel_gtt", "gtt_id": gtt["gtt_id"]}))["gtts"][0]["status"], "cancelled");
    assert_eq!(lab(&d, json!({"action": "rearm_gtt", "gtt_id": gtt["gtt_id"]}))["gtts"][0]["status"], "pending");

    // The spot past the trigger: the GTT fires and opens a position with its SL and target.
    let after = lab(&d, json!({"action": "set_market", "spot": trig_spot + 25.0}));
    assert_eq!(after["gtts"][0]["status"], "triggered");
    assert_eq!(after["positions"].as_array().unwrap().len(), 2);
    assert!(approx(f(&after["positions"][1]["sl_gd"]), -2500.0) && approx(f(&after["positions"][1]["target_gd"]), 6000.0));
    d.close();
}

#[test]
fn undo_and_reopen_after_live_auto_exit() {
    let dir = TmpDir::new("lf-undo");
    // in market hours: after 15:30 a stop waits for the next session
    let d = desk_with(&dir, 7, app::state::DeskOptions { skip_broker_restore: true, ..TestClock::new(at(2026, 12, 10, 11, 0)).options() });
    let ic = condor(&d);
    // an SL above 0 so live evaluation trips it at once with live_mode on
    lab(&d, json!({"action": "execute", "title": ic["title"], "legs": ic["legs"], "sl_gd": 100.0, "target_gd": 5000.0}));
    let frame = d.market_frame();
    let trade_id = d.with_inner(|g| {
        g.simlab.set_live_mode(true);
        g.simlab.sync_live_frame(frame.clone(), None).unwrap();
        let pos = g.simlab.state()["positions"][0].clone();
        assert!(pos["status"] == "exited" && pos["level_status"] == "sl_hit");

        // Undo reopens the legs and pauses auto-exit, so later ticks leave it open.
        assert_eq!(g.simlab.undo_exit(), ic["legs"].as_array().unwrap().len());
        g.simlab.sync_live_frame(frame.clone(), None).unwrap();
        let after_undo = g.simlab.state()["positions"][0].clone();
        assert!(after_undo["status"] == "open" && after_undo["auto_exit_armed"] == false);
        let tid = s(&after_undo["trade_id"]).to_string();

        // With the undo history emptied (Python: simlab._undo_stack.clear()), undo still finds the exited legs.
        g.simlab.exit_position(&tid).unwrap();
        let mut saved = store::persist::to_value(&g.simlab).unwrap();
        saved["undo_stack"] = json!([]);
        let mut emptied: SimulationSession = store::persist::from_value(&saved).unwrap();
        emptied.clock = g.simlab.clock.clone();
        emptied.reprice_base().unwrap();
        g.simlab = emptied;
        assert!(g.simlab.undo_exit() >= 1);
        assert!(g.simlab.state()["positions"][0]["legs"].as_array().unwrap().iter().all(|l| l["status"] == "open"));
        tid
    });

    // Setting the levels again re-arms auto-exit on live ticks.
    let rearm = lab(&d, json!({"action": "set_levels", "trade_id": trade_id, "sl_gd": 200.0, "target_gd": 5000.0}));
    assert!(rearm["positions"][0]["auto_exit_armed"] == true && rearm["positions"][0]["status"] == "exited");
    d.close();
}

#[test]
fn a_stop_waits_when_orders_have_ended_and_the_price_goes_on() {
    let dir = TmpDir::new("lf-late");
    let clock = TestClock::new(at(2026, 12, 10, 15, 35));
    let d = desk_with(&dir, 7, app::state::DeskOptions { skip_broker_restore: true, ..clock.options() });
    let ic = condor(&d);
    lab(&d, json!({"action": "execute", "title": ic["title"], "legs": ic["legs"], "sl_gd": -50_000.0, "target_gd": 50_000.0}));
    let frame = d.market_frame();
    let id = d.with_inner(|g| {
        g.simlab.set_live_mode(true);
        g.simlab.positions[0].sl_gd = 100.0; // any price is past this stop
        g.simlab.state()["positions"][0]["trade_id"].clone()
    });
    let status = |d: &DeskState| {
        d.with_inner(|g| {
            g.simlab.sync_live_frame(frame.clone(), None).unwrap();
            g.simlab.state()["positions"][0]["status"].clone()
        })
    };
    // any request tells the simulator the hour
    lab(&d, json!({"action": "set_auto_exit", "trade_id": id, "armed": true}));
    assert_eq!(status(&d), "open");
    clock.set(at(2026, 12, 11, 9, 16));
    lab(&d, json!({"action": "set_auto_exit", "trade_id": id, "armed": true}));
    assert_eq!(status(&d), "exited");
    d.close();
}
