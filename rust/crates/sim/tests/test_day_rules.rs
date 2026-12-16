//! The day rules in SimLab: a new trade is sized down to fit the room left before the daily loss limit (with the
//! overnight gap allowance for a trade held to the next day), refused once a limit or the profit stop is reached,
//! and a GTT the rules stop is cancelled with the reason. Also the lab's greeks for the risk view across desks.
mod common;

use common::{cfg, sim_expiries, t0};
use dcore::clock::Dt;
use feeds::feeds::{BrokerFeed, SyntheticFeed, SyntheticOptions};
use misc::day_rules::DayRules;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::{json, Value};
use sim::simlab::SimulationSession;
use std::sync::Arc;

static CLOCK: Lazy<Arc<Mutex<Dt>>> = Lazy::new(|| Arc::new(Mutex::new(t0())));
static SERIAL: Mutex<()> = Mutex::new(());

fn lab(rules: Option<DayRules>) -> SimulationSession {
    *CLOCK.lock() = t0();
    let mut feed = SyntheticFeed::new(SyntheticOptions {
        spot: 24000.0,
        vix: 13.0,
        expiries: Some(sim_expiries()),
        move_spot: false,
        seed: 5,
        cfg: cfg(),
        ..Default::default()
    });
    let frame = feed.fetch_frame(&t0()).unwrap();
    let mut lab = SimulationSession::new(&cfg());
    let c = CLOCK.clone();
    lab.clock = Some(Arc::new(move || *c.lock()));
    lab.seed(Arc::new(frame), "synthetic", Some(&cfg()), true).unwrap();
    lab.day_rules = rules;
    lab
}

fn calls(units: i64) -> Vec<Value> {
    vec![json!({"kind": "U", "strike": 24100.0, "expiry": "2026-12-02", "side": "buy", "units": units})]
}

fn daily(limit: f64) -> DayRules {
    DayRules { daily_loss: limit, monthly_loss: 0.0, profit_stop: 0.0, gap_factor: 1.5, ..DayRules::default() }
}

fn execute(lab: &mut SimulationSession, legs: &[Value], sl: f64) -> Result<String, String> {
    lab.execute_basket("t", legs, None, "synthetic", None, None, Some(sl), Some(1e9), None, None, false, false).map_err(|e| e.to_string())
}

#[test]
fn a_trade_inside_the_room_goes_through_untouched() {
    let _s = SERIAL.lock();
    let mut lab = lab(Some(daily(2500.0)));
    let tid = execute(&mut lab, &calls(4), -1000.0).unwrap();
    let p = lab.position(&tid).unwrap();
    assert_eq!(p.legs[0].units, 4);
    assert!(lab.day_rules_note.is_none());
}

#[test]
fn a_trade_is_sized_down_to_the_room_left() {
    let _s = SERIAL.lock();
    let mut lab = lab(Some(daily(2500.0)));
    // 4 lots losing Rs 4,000 at the stop: Rs 1,000 a lot, 2 fit in Rs 2,500
    let tid = execute(&mut lab, &calls(4), -4000.0).unwrap();
    let p = lab.position(&tid).unwrap();
    assert_eq!(p.legs[0].units, 2);
    assert!((p.sl_gd - -2000.0).abs() < 1e-6, "{}", p.sl_gd);
    assert!(lab.day_rules_note.as_deref().unwrap().contains("sized down from 4 to 2"));
    // held overnight, a lot counts Rs 1,500: one fits in the Rs 2,500 left (the open trade is flat)
    lab.day_rules_overnight = true;
    let tid = execute(&mut lab, &calls(4), -4000.0).unwrap();
    assert_eq!(lab.position(&tid).unwrap().legs[0].units, 1);
    assert!(lab.day_rules_note.as_deref().unwrap().contains("overnight gap"));
}

#[test]
fn no_rules_means_no_change() {
    let _s = SERIAL.lock();
    let mut lab = lab(None);
    let tid = execute(&mut lab, &calls(4), -400_000.0).unwrap();
    assert_eq!(lab.position(&tid).unwrap().legs[0].units, 4);
}

#[test]
fn a_loss_today_blocks_a_trade_that_no_longer_fits() {
    let _s = SERIAL.lock();
    let mut lab = lab(None);
    let tid = execute(&mut lab, &calls(2), -1e9).unwrap();
    lab.set_market(Some(23700.0), None, None).unwrap();
    lab.exit_position(&tid).unwrap();
    let pnl = lab.day_pnl();
    assert!(pnl.day < -100.0, "{pnl:?}");
    assert!((pnl.day - pnl.month).abs() < 1e-6);
    // a limit just past today's loss leaves less room than one lot needs
    lab.day_rules = Some(daily(-pnl.day + 50.0));
    let positions = lab.positions.len();
    let err = execute(&mut lab, &calls(1), -1000.0).unwrap_err();
    assert!(err.contains("day rules") && err.contains("one lot loses"), "{err}");
    assert_eq!(lab.positions.len(), positions);
    // at the limit, nothing at all
    lab.day_rules = Some(daily(-pnl.day));
    let err = execute(&mut lab, &calls(1), -1.0).unwrap_err();
    assert!(err.contains("daily loss limit"), "{err}");
}

#[test]
fn the_profit_stop_ends_new_trades_for_the_day() {
    let _s = SERIAL.lock();
    let mut lab = lab(None);
    let tid = execute(&mut lab, &calls(2), -1e9).unwrap();
    lab.set_market(Some(24300.0), None, None).unwrap();
    lab.exit_position(&tid).unwrap();
    let up = lab.day_pnl().day;
    assert!(up > 100.0);
    lab.day_rules = Some(DayRules { profit_stop: up - 1.0, daily_loss: 0.0, monthly_loss: 0.0, ..DayRules::default() });
    let err = execute(&mut lab, &calls(1), -100.0).unwrap_err();
    assert!(err.contains("profit stop"), "{err}");
}

#[test]
fn a_gtt_the_rules_stop_is_cancelled_with_the_reason() {
    let _s = SERIAL.lock();
    let mut lab = lab(None);
    let tid = execute(&mut lab, &calls(2), -1e9).unwrap();
    lab.set_market(Some(23700.0), None, None).unwrap();
    lab.exit_position(&tid).unwrap();
    let loss = -lab.day_pnl().day;
    lab.day_rules = Some(daily(loss));
    let g = lab.place_gtt("dip buy", "spot_below", 23800.0, &calls(1), Some(-500.0), None, None, None, false, None).unwrap();
    lab.set_market(Some(23750.0), None, None).unwrap();
    let st = lab.state();
    let gtt = st["gtts"].as_array().unwrap().iter().find(|x| x["gtt_id"] == g.gtt_id.as_str()).unwrap().clone();
    assert_eq!(gtt["status"], "cancelled");
    assert!(gtt["note"].as_str().unwrap().contains("daily loss limit"));
    assert_eq!(lab.positions.len(), 1);
}

#[test]
fn the_lab_reports_its_greeks_for_the_risk_view() {
    let _s = SERIAL.lock();
    let mut lab = lab(None);
    assert_eq!(lab.risk_exposure().positions, 0);
    execute(&mut lab, &calls(2), -1e9).unwrap();
    let e = lab.risk_exposure();
    assert_eq!(e.positions, 1);
    let mult = lab.unit_multiple as f64;
    // a bought call: positive delta under 1 per unit, positive gamma and vega, negative theta
    assert!(e.delta > 0.0 && e.delta < 2.0 * mult, "{e:?}");
    assert!(e.gamma > 0.0 && e.vega > 0.0 && e.theta < 0.0, "{e:?}");
    assert!(e.margin >= 0.0);
}
