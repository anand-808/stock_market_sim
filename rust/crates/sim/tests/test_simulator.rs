//! Step 5: simulator upgrade (shared by both sides) — tests/test_simulator.py.
mod common;

use chrono::Duration;
use common::*;
use dcore::model::ChainRow;
use feeds::feeds::{BrokerFeed, ManualFeed, SyntheticFeed};
use sim::harness::fixed_buyer_rules;
use sim::simulator::{SafeExitRule, SimError, Simulator, SimulatorOptions};
use std::sync::Arc;
use store::telemetry::TelemetryStore;
use strat::strategies::{BUYING_LIBRARY, LIBRARY};

fn with_store(name: &str) -> Simulator {
    let path = tmp_dir(name).join("sim.db");
    let store = TelemetryStore::open(Some(path.to_str().unwrap()), &cfg()).unwrap();
    Simulator::new(&cfg(), SimulatorOptions { store: Some(Arc::new(store)), ..Default::default() }).unwrap()
}

fn actions(sim: &Simulator, id: &str) -> Vec<String> {
    sim.journal(Some(id)).iter().map(|x| x["action"].as_str().unwrap().to_string()).collect()
}

#[test]
fn test_place_track_exit_short_straddle_and_iron_condor() {
    let mut sim = with_store("straddle");
    let (t0, p0) = (t0(), p0());
    let a = sim.place(&mk(&LIBRARY["short_straddle"], &p0), &p0, Some(t0), "intraday", None, None, None).unwrap();
    let b = sim.place(&mk(&LIBRARY["iron_condor"], &p0), &p0, Some(t0), "intraday", None, None, None).unwrap();
    {
        let (pa, pb) = (&sim.positions[&a], &sim.positions[&b]);
        assert!(pa.family == "selling" && pb.family == "selling");
        assert!(pa.sl_gd < 0.0 && 0.0 < pa.target_gd && pa.costs_paid > 0.0);
    }
    let t1 = t0 + Duration::minutes(30);
    let marks = sim.mark(Some(&priced_at(t1, 24050.0)), Some(t1), &[]).unwrap();
    let ma = marks.iter().find(|m| m.trade_id == a).unwrap();
    let mb = marks.iter().find(|m| m.trade_id == b).unwrap();
    let pa = &sim.positions[&a];
    assert!(approx(ma.distance_to_sl, ma.gd - pa.sl_gd));
    assert!(approx(ma.distance_to_target, pa.target_gd - ma.gd));
    assert!(ma.margin_used > 0.0 && ma.premium_left_pct.is_nan());
    assert!(ma.net_greeks.theta > 0.0);
    assert!(ma.net_greeks.gamma < 0.0);
    assert!(ma.breakeven_distance.abs() < 300.0);
    assert!(mb.margin_used < ma.margin_used);

    let t2 = t0 + Duration::minutes(60);
    sim.mark(Some(&priced_at(t2, 24600.0)), Some(t2), &[]).unwrap();
    for id in [&a, &b] {
        let pos = &sim.positions[id];
        assert_eq!(pos.status, "exited");
        assert_eq!(pos.exit_reason.as_deref(), Some("sl"));
    }
    let pa = &sim.positions[&a];
    assert!(pa.final_gd.unwrap() < pa.sl_gd);
    let store = sim.store.clone().unwrap();
    for id in [&a, &b] {
        let acts = actions(&sim, id);
        assert_eq!(acts, ["place", "exit"]);
        let stored: Vec<String> = store.sim_actions(Some(id)).unwrap().iter().map(|x| x["action"].as_str().unwrap().to_string()).collect();
        assert_eq!(stored, acts);
        let record = store.sim_trade_journal(id).unwrap();
        assert_eq!(record["status"], "exited");
        assert_eq!(record["exit_reason"], "sl");
        assert!(approx(record["gd"].as_f64().unwrap(), sim.positions[id].final_gd.unwrap()));
    }
}

#[test]
fn test_target_exit() {
    let mut sim = with_store("target");
    let (t0, p0) = (t0(), p0());
    let id = sim.place(&mk(&LIBRARY["short_straddle"], &p0), &p0, Some(t0), "intraday", None, None, None).unwrap();
    let when = at(12, 2, 14, 0);
    sim.mark(Some(&priced_at(when, 24000.0)), Some(when), &[]).unwrap();
    let pos = &sim.positions[&id];
    assert_eq!(pos.exit_reason.as_deref(), Some("target"));
    assert!(pos.final_gd.unwrap() > pos.target_gd);
}

#[test]
fn test_time_exit() {
    let mut sim = with_store("time");
    let (t0, p0) = (t0(), p0());
    let id = sim.place(&mk(&LIBRARY["short_straddle"], &p0), &p0, Some(t0), "intraday", None, None, None).unwrap();
    let when = at(12, 2, 15, 1);
    sim.mark(Some(&priced_at(when, 24180.0)), Some(when), &[]).unwrap();
    assert_eq!(sim.positions[&id].exit_reason.as_deref(), Some("time"));
}

#[test]
fn test_safe_exit_arms_then_exits_at_cost() {
    let mut sim = with_store("safe");
    let (t0, p0) = (t0(), p0());
    let rule = SafeExitRule { arm_fraction: 0.5, floor_gd: 0.0 };
    let id = sim.place(&mk(&LIBRARY["short_straddle"], &p0), &p0, Some(t0), "intraday", Some(rule), None, None).unwrap();
    let first = at(12, 1, 14, 0);
    sim.mark(Some(&priced_at(first, 24000.0)), Some(first), &[]).unwrap();
    assert!(sim.positions[&id].is_open() && sim.positions[&id].safe_exit_armed);
    let second = at(12, 1, 14, 30);
    sim.mark(Some(&priced_at(second, 24200.0)), Some(second), &[]).unwrap();
    let pos = &sim.positions[&id];
    assert_eq!(pos.exit_reason.as_deref(), Some("safe_exit"));
    let g = pos.final_gd.unwrap();
    assert!(pos.sl_gd < g && g <= 0.0);
    assert_eq!(actions(&sim, &id), ["place", "safe_exit_armed", "exit"]);
}

#[test]
fn test_expiry_settlement() {
    let mut sim = with_store("expiry");
    let (t0, p0) = (t0(), p0());
    let id = sim.place(&mk(&LIBRARY["short_strangle"], &p0), &p0, Some(t0), "intraday", None, None, None).unwrap();
    let after = at(12, 2, 16, 0);
    sim.mark(Some(&priced_at(after, 24000.0)), Some(after), &[]).unwrap();
    let r = sim.positions[&id].exit_reason.clone().unwrap();
    assert!(r == "expiry" || r == "time");
}

#[test]
fn test_mode_switch_is_logged_and_feeds_work() {
    let mut sim = with_store("mode");
    let t0 = t0();
    sim.set_feed(Some(Box::new(SyntheticFeed::with_seed(2, false))), "live", Some(t0)).unwrap();
    assert!(sim.snapshot(Some(t0)).unwrap().frame.spot > 0.0);
    let frame = SyntheticFeed::with_seed(2, false).fetch_frame(&t0).unwrap();
    let rows: Vec<ChainRow> = frame.rows.clone();
    sim.set_feed(Some(Box::new(ManualFeed::new(frame.spot, rows, frame.vix, f64::NAN))), "manual", Some(t0)).unwrap();
    assert_eq!(sim.snapshot(Some(t0)).unwrap().frame.source, "manual");
    let modes: Vec<String> = sim
        .journal(None)
        .iter()
        .filter(|x| x["action"] == "mode")
        .map(|x| x["detail"]["mode"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(modes, ["live", "manual"]);
    assert!(matches!(sim.set_feed(None, "sideways", None), Err(SimError::Value(_))));
}

#[test]
fn test_sl_guardrails() {
    let mut sim = with_store("guard");
    let (t0, p0) = (t0(), p0());
    let id = sim.place(&mk(&LIBRARY["iron_condor"], &p0), &p0, Some(t0), "intraday", None, None, None).unwrap();
    let original = sim.positions[&id].sl_gd;
    sim.set_sl(&id, original / 2.0, "tighten", Some(t0), None).unwrap();
    assert!(approx(sim.positions[&id].sl_gd, original / 2.0));
    assert!(matches!(sim.set_sl(&id, original * 0.9, "loosen", Some(t0), None), Err(SimError::Guardrail(_))));
    assert!(matches!(sim.set_sl(&id, original * 1.5, "loosen", Some(t0), Some("volatility")), Err(SimError::Guardrail(_))));
    sim.set_sl(&id, original, "back to plan", Some(t0), Some("explicit")).unwrap();
    assert!(matches!(sim.set_sl(&id, f64::NAN, "remove", Some(t0), None), Err(SimError::Guardrail(_))));
    let changes = sim.store.as_ref().unwrap().sim_trade_journal(&id).unwrap()["changes"].clone();
    let reasons: Vec<&str> = changes.as_array().unwrap().iter().map(|c| c["reason"].as_str().unwrap()).collect();
    assert_eq!(reasons, ["tighten", "back to plan"]);
}

#[test]
fn test_buying_tracker_fields() {
    let mut sim = with_store("buying");
    let (t0, p0) = (t0(), p0());
    let id = sim.place(&mk(&BUYING_LIBRARY["long_call"], &p0), &p0, Some(t0), "intraday", None, None, None).unwrap();
    let pos = &sim.positions[&id];
    assert!(pos.family == "buying" && pos.direction == 1);
    assert!(approx(pos.sl_gd, -0.35 * pos.premium_paid));
    let paid = pos.premium_paid;
    let t1 = t0 + Duration::minutes(15);
    let m = sim.mark(Some(&priced_at(t1, 24030.0)), Some(t1), &[]).unwrap()[0].clone();
    assert!(90.0 < m.premium_left_pct && m.premium_left_pct < 130.0);
    assert!(approx(m.premium_paid, paid));
    assert!(m.decay_per_day < 0.0);
    assert_eq!(m.margin_used, 0.0);
    assert!(m.breakeven_distance > 0.0);
}

#[test]
fn test_manual_exit_and_state() {
    let mut sim = with_store("manual");
    let (t0, p0) = (t0(), p0());
    let id = sim.place(&mk(&LIBRARY["short_strangle"], &p0), &p0, Some(t0), "intraday", None, None, None).unwrap();
    sim.exit(&id, "manual", Some(&p0), Some(t0 + Duration::minutes(5))).unwrap();
    let state = sim.state(Some(t0), 40);
    assert_eq!(state["positions"][0]["exit_reason"], "manual");
    assert_eq!(state["journal"][0]["action"], "exit");
    assert!(matches!(sim.exit(&id, "again", Some(&p0), Some(t0)), Err(SimError::Value(_))));
}

#[test]
fn test_touch_fills_exit_at_the_quote() {
    let (t0, p0) = (t0(), p0());
    let mut mid = Simulator::basic(&cfg());
    let mut touch = Simulator::new(&cfg(), SimulatorOptions { touch_fills: true, ..Default::default() }).unwrap();
    let t = t0 + Duration::minutes(30);
    let later = priced_at(t, 24050.0);
    let mut results = vec![];
    for sim in [&mut mid, &mut touch] {
        let id = sim.place(&mk(&BUYING_LIBRARY["long_call"], &p0), &p0, Some(t0), "intraday", None, None, None).unwrap();
        sim.exit(&id, "manual", Some(&later), Some(t)).unwrap();
        results.push(sim.positions[&id].final_gd.unwrap());
    }
    assert!(results[1] < results[0]);
}

#[test]
fn test_full_booking_stops_further_actions() {
    let (t0, p0) = (t0(), p0());
    let mut sim = Simulator::basic(&cfg());
    let b = mk_units(&BUYING_LIBRARY["long_call"], &p0, 2);
    let id = sim.place(&b, &p0, Some(t0), "intraday", None, Some(fixed_buyer_rules(0.35, 1.0)), None).unwrap();
    let t = t0 + Duration::minutes(40);
    sim.mark(Some(&priced_at(t, 24150.0)), Some(t), &[]).unwrap();
    let pos = &sim.positions[&id];
    assert_eq!(pos.status, "exited");
    assert_eq!(pos.exit_reason.as_deref(), Some("target_book"));
}

#[test]
fn test_trade_ids_continue_after_a_restart_on_the_same_store() {
    let (t0, p0) = (t0(), p0());
    let path = tmp_dir("restart").join("shared.db");
    let p = path.to_str().unwrap();
    let first = {
        let store = Arc::new(TelemetryStore::open(Some(p), &cfg()).unwrap());
        let mut s = Simulator::new(&cfg(), SimulatorOptions { store: Some(store), ..Default::default() }).unwrap();
        s.place(&mk(&LIBRARY["iron_condor"], &p0), &p0, Some(t0), "intraday", None, None, None).unwrap()
    };
    let store = Arc::new(TelemetryStore::open(Some(p), &cfg()).unwrap());
    let mut sim = Simulator::new(&cfg(), SimulatorOptions { store: Some(store), ..Default::default() }).unwrap();
    let second = sim.place(&mk(&LIBRARY["iron_condor"], &p0), &p0, Some(t0), "intraday", None, None, None).unwrap();
    assert_ne!(second, first);
    assert_eq!(actions(&sim, &second), ["place"]);
    let again = sim.place(&mk(&LIBRARY["iron_condor"], &p0), &p0, Some(t0), "intraday", None, None, Some(&first));
    assert!(matches!(again, Err(SimError::Value(_))));
    assert_eq!(sim.positions.keys().cloned().collect::<Vec<_>>(), [second]);
}
