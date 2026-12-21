//! The simulator's redesign: GTT exits on any open trade (stop and target, one cancels the other), the archive of
//! trades closed on an earlier day, and the payoff of each position on its own.
mod common;

use common::{at, cfg, sim_expiries, t0};
use dcore::clock::Dt;
use feeds::feeds::{BrokerFeed, SyntheticFeed, SyntheticOptions};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::{json, Value};
use sim::simlab::SimulationSession;
use std::sync::Arc;

static CLOCK: Lazy<Arc<Mutex<Dt>>> = Lazy::new(|| Arc::new(Mutex::new(t0())));
static SERIAL: Mutex<()> = Mutex::new(());

fn set_clock(t: Dt) {
    *CLOCK.lock() = t;
}

fn lab() -> SimulationSession {
    set_clock(t0());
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
    lab
}

fn straddle() -> Vec<Value> {
    vec![
        json!({"kind": "U", "strike": 24000.0, "expiry": "2026-12-02", "side": "sell", "units": 1}),
        json!({"kind": "L", "strike": 24000.0, "expiry": "2026-12-02", "side": "sell", "units": 1}),
    ]
}

fn long_call() -> Vec<Value> {
    vec![json!({"kind": "U", "strike": 24100.0, "expiry": "2026-12-02", "side": "buy", "units": 1})]
}

fn open(lab: &mut SimulationSession, title: &str, legs: &[Value]) -> String {
    // no SL or target of its own, so only the GTT exits close it
    lab.execute_basket(title, legs, None, "synthetic", None, None, Some(-1e9), Some(1e9), None, None, false, false).unwrap()
}

fn gtt<'a>(state: &'a Value, id: &str) -> &'a Value {
    state["exit_gtts"].as_array().unwrap().iter().find(|g| g["gtt_id"] == id).unwrap()
}

fn position<'a>(state: &'a Value, tid: &str) -> &'a Value {
    state["positions"].as_array().unwrap().iter().find(|p| p["trade_id"] == tid).unwrap()
}

fn all_exited(pos: &Value) -> bool {
    pos["legs"].as_array().unwrap().iter().all(|l| l["status"] == "exited")
}

#[test]
fn a_stop_and_target_pair_fires_once_and_cancels_the_other() {
    let _s = SERIAL.lock();
    let mut lab = lab();
    let tid = open(&mut lab, "Short straddle", &straddle());
    let placed = lab
        .place_exit_gtt(&tid, None, &[("spot_above".into(), 24200.0), ("spot_below".into(), 23800.0)])
        .unwrap();
    assert_eq!(placed.len(), 2);
    assert!(placed[0].oco.is_some() && placed[0].oco == placed[1].oco);
    let st = lab.state();
    assert_eq!(gtt(&st, &placed[0].gtt_id)["status"], "pending");
    assert!(!all_exited(position(&st, &tid)));

    set_clock(at(11, 30, 10, 5));
    lab.set_market(Some(24250.0), None, None).unwrap();
    let st = lab.state();
    assert_eq!(gtt(&st, &placed[0].gtt_id)["status"], "triggered");
    assert_eq!(gtt(&st, &placed[1].gtt_id)["status"], "cancelled");
    assert!(all_exited(position(&st, &tid)));

    // moving back does nothing more: the pair is spent
    lab.set_market(Some(23700.0), None, None).unwrap();
    let st = lab.state();
    assert_eq!(gtt(&st, &placed[1].gtt_id)["status"], "cancelled");
}

#[test]
fn a_trigger_already_met_fires_at_once_like_a_broker_gtt() {
    let _s = SERIAL.lock();
    let mut lab = lab();
    let tid = open(&mut lab, "Long call", &long_call());
    let placed = lab.place_exit_gtt(&tid, None, &[("spot_above".into(), 23000.0)]).unwrap();
    let st = lab.state();
    assert_eq!(gtt(&st, &placed[0].gtt_id)["status"], "triggered");
    assert!(all_exited(position(&st, &tid)));
}

#[test]
fn a_leg_gtt_exits_only_that_leg_and_pnl_triggers_watch_the_trade() {
    let _s = SERIAL.lock();
    let mut lab = lab();
    let tid = open(&mut lab, "Short straddle", &straddle());
    let st = lab.state();
    let call_leg = position(&st, &tid)["legs"].as_array().unwrap().iter().find(|l| l["option_type"] == "CE").unwrap()["leg_id"]
        .as_str()
        .unwrap()
        .to_string();
    let ltp_now = position(&st, &tid)["legs"].as_array().unwrap().iter().find(|l| l["leg_id"] == call_leg.as_str()).unwrap()["mark"]
        .as_f64()
        .unwrap();
    let placed = lab.place_exit_gtt(&tid, Some(&call_leg), &[("ltp_above".into(), ltp_now * 1.5)]).unwrap();
    let pnl_gtt = lab.place_exit_gtt(&tid, None, &[("pnl_below".into(), -1e8)]).unwrap();
    set_clock(at(11, 30, 10, 5));
    lab.set_market(Some(24400.0), None, None).unwrap();
    let st = lab.state();
    assert_eq!(gtt(&st, &placed[0].gtt_id)["status"], "triggered");
    let legs = position(&st, &tid)["legs"].as_array().unwrap().clone();
    for l in legs {
        let want = if l["leg_id"] == call_leg.as_str() { "exited" } else { "open" };
        assert_eq!(l["status"], want, "{l}");
    }
    assert_eq!(gtt(&st, &pnl_gtt[0].gtt_id)["status"], "pending");
}

#[test]
fn exit_gtts_of_a_trade_closed_another_way_are_cancelled() {
    let _s = SERIAL.lock();
    let mut lab = lab();
    let tid = open(&mut lab, "Short straddle", &straddle());
    let placed = lab.place_exit_gtt(&tid, None, &[("pnl_above".into(), 1e8)]).unwrap();
    lab.exit_position(&tid).unwrap();
    let st = lab.state();
    assert_eq!(gtt(&st, &placed[0].gtt_id)["status"], "cancelled");
    // a closed trade takes no new GTT, and bad input is refused
    assert!(lab.place_exit_gtt(&tid, None, &[("pnl_above".into(), 10.0)]).is_err());
    let tid2 = open(&mut lab, "Long call", &long_call());
    assert!(lab.place_exit_gtt(&tid2, None, &[]).is_err());
    assert!(lab.place_exit_gtt(&tid2, None, &[("spot_sideways".into(), 1.0)]).is_err());
    assert!(lab.place_exit_gtt(&tid2, None, &[("spot_below".into(), -5.0)]).is_err());
    let three = [("spot_below".into(), 1.0), ("spot_above".into(), 2.0), ("pnl_above".into(), 3.0)];
    assert!(lab.place_exit_gtt(&tid2, None, &three).is_err());
    let g = lab.place_exit_gtt(&tid2, None, &[("pnl_above".into(), 1e8)]).unwrap();
    lab.cancel_exit_gtt(&g[0].gtt_id).unwrap();
    assert_eq!(gtt(&lab.state(), &g[0].gtt_id)["status"], "cancelled");
}

#[test]
fn trades_closed_on_an_earlier_day_move_to_the_archive() {
    let _s = SERIAL.lock();
    let mut lab = lab();
    let old = open(&mut lab, "Short straddle", &straddle());
    lab.exit_position(&old).unwrap();
    let st = lab.state();
    assert_eq!(position(&st, &old)["archived"], false, "closed today stays on the main view");
    assert_eq!(st["archive"]["count"], 0);

    set_clock(at(12, 1, 10, 0));
    let live = open(&mut lab, "Long call", &long_call());
    let st = lab.state();
    assert_eq!(position(&st, &old)["archived"], true);
    assert_eq!(position(&st, &old)["archived_on"], "2026-11-30");
    assert_eq!(position(&st, &live)["archived"], false);
    let arc = &st["archive"];
    assert_eq!(arc["count"], 1);
    assert_eq!(arc["today"], "2026-12-01");
    let old_pnl = position(&st, &old)["total_pnl"].as_f64().unwrap();
    assert!((arc["realized_pnl"].as_f64().unwrap() - old_pnl).abs() < 0.01);
    assert_eq!(arc["days"][0]["date"], "2026-11-30");
    // the main P and L is the active book alone
    let live_pnl = position(&st, &live)["total_pnl"].as_f64().unwrap();
    assert!((arc["active_total_pnl"].as_f64().unwrap() - live_pnl).abs() < 0.01);
}

#[test]
fn each_open_position_has_its_own_payoff_curve() {
    let _s = SERIAL.lock();
    let mut lab = lab();
    let a = open(&mut lab, "Short straddle", &straddle());
    let b = open(&mut lab, "Long call", &long_call());
    let st = lab.state();
    let n = st["curve"]["prices"].as_array().unwrap().len();
    assert!(n > 10);
    for tid in [&a, &b] {
        let c = &st["position_curves"][tid.as_str()];
        assert_eq!(c["now"].as_array().unwrap().len(), n);
        assert_eq!(c["at_expiry"].as_array().unwrap().len(), n);
    }
    // the long call's payoff at expiry rises with spot, the short straddle's falls away from the strike
    let ce = st["position_curves"][b.as_str()]["at_expiry"].as_array().unwrap();
    assert!(ce[n - 1].as_f64().unwrap() > ce[0].as_f64().unwrap());
    let sd = st["position_curves"][a.as_str()]["at_expiry"].as_array().unwrap();
    let mid = sd.iter().map(|v| v.as_f64().unwrap()).fold(f64::MIN, f64::max);
    assert!(mid > sd[0].as_f64().unwrap() && mid > sd[n - 1].as_f64().unwrap());
    // a closed trade has no curve
    lab.exit_position(&b).unwrap();
    assert!(lab.state()["position_curves"].get(b.as_str()).is_none());
}

#[test]
fn every_fill_is_recorded_for_the_desk_and_an_undo_cancels_its_exit() {
    let _s = SERIAL.lock();
    let mut lab = lab();
    let tid = open(&mut lab, "Short straddle", &straddle());
    let entries = lab.take_fills();
    assert_eq!(entries.len(), 2);
    for f in &entries {
        assert_eq!((f.book.as_str(), f.source.as_str(), f.phase.as_str(), f.side), ("simlab", "practice", "entry", -1));
        assert!(f.trade.starts_with(&format!("{tid}/L")));
        assert_eq!(f.expected, f.filled); // the lab fills at the price it shows
        assert!(f.qty > 0 && f.strike == 24000.0 && f.expiry == "2026-12-02");
    }
    assert_eq!((entries[0].kind.as_str(), entries[1].kind.as_str()), ("CE", "PE"));
    assert!(lab.take_fills().is_empty()); // taken once

    lab.exit_position(&tid).unwrap();
    let exits = lab.take_fills();
    assert_eq!(exits.len(), 2);
    assert!(exits.iter().all(|f| f.phase == "exit" && f.side == 1 && f.reason == "trader"));
    assert_eq!(lab.undo_exit(), 2);
    let undone = lab.take_fills();
    assert_eq!(undone.len(), 2);
    assert!(undone.iter().all(|f| f.phase == "undo"));

    // the desk's summary leaves the undone exits out
    let all: Vec<_> = entries.iter().chain(&exits).chain(&undone).cloned().collect();
    assert_eq!(dcore::fills::summary(&all)["all"]["n"], 2);
    // and they survive a round trip through the database
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    assert_eq!(dcore::fills::record(&conn, &all).unwrap(), 6);
    let back: Vec<Value> = dcore::fills::load(&conn, Some("simlab"), None).unwrap().iter().map(|f| f.to_json()).collect();
    assert_eq!(back, all.iter().map(|f| f.to_json()).collect::<Vec<_>>());
}

#[test]
fn a_stop_the_trader_moves_back_down_after_the_trail_stays_where_they_put_it() {
    let _s = SERIAL.lock();
    let mut lab = lab();
    let tid = lab
        .execute_basket("Long call", &long_call(), None, "synthetic", None, None, Some(-3000.0), Some(1000.0), None, None, true, false)
        .unwrap();
    let pnl_at = |lab: &SimulationSession| lab.position_pnl(lab.positions.iter().find(|p| p.trade_id == tid).unwrap());
    let sl_of = |lab: &SimulationSession| lab.positions.iter().find(|p| p.trade_id == tid).unwrap().sl_gd;
    // Nifty rises until the trade is past 75% of its target: the trailing SL locks half the target
    let mut spot = 24000.0;
    while pnl_at(&lab) < 800.0 {
        spot += 5.0;
        lab.set_market(Some(spot), None, None).unwrap();
        assert!(spot < 24600.0, "the call never gained");
    }
    assert_eq!(sl_of(&lab), 500.0);
    // it falls back a little (still above the locked SL) and the trader widens the SL by hand
    while pnl_at(&lab) > 650.0 {
        spot -= 2.0;
        lab.set_market(Some(spot), None, None).unwrap();
    }
    let open_before = lab.positions.iter().find(|p| p.trade_id == tid).unwrap().is_open();
    assert!(open_before);
    lab.set_position_levels(&tid, Some(-2000.0), None, None).unwrap();
    lab.evaluate_levels();
    assert_eq!(sl_of(&lab), -2000.0, "the trail pulled the trader's SL back up");
    lab.set_market(Some(spot - 4.0), None, None).unwrap();
    assert_eq!(sl_of(&lab), -2000.0);
    // a new high counted from the edit still trails it
    while pnl_at(&lab) < 800.0 && spot < 24800.0 {
        spot += 5.0;
        lab.set_market(Some(spot), None, None).unwrap();
    }
    assert_eq!(sl_of(&lab), 500.0);
}

#[test]
fn clear_undo_and_counts_leave_the_archive_alone() {
    let _s = SERIAL.lock();
    let mut lab = lab();
    let old = open(&mut lab, "Short straddle", &straddle());
    lab.exit_position(&old).unwrap();

    // the next day: one basket open, one closed today, yesterday's in the archive
    set_clock(at(12, 1, 10, 0));
    let live = open(&mut lab, "Long call", &long_call());
    let today = open(&mut lab, "Short straddle 2", &straddle());
    lab.exit_position(&today).unwrap();
    let st = lab.state();
    assert_eq!(st["archive"]["open_count"], 1);
    assert_eq!(st["archive"]["closed_today_count"], 1);
    assert_eq!(st["archive"]["active_count"], 2, "the archive is not counted");
    assert_eq!(st["archive"]["count"], 1);

    // Undo all exits reopens today's exit, never the archived basket
    assert_eq!(lab.undo_all_exits(), 2);
    let st = lab.state();
    assert_eq!(position(&st, &old)["archived"], true);
    assert_eq!(position(&st, &today)["status"], "open");
    assert_eq!(st["has_exited"], false);
    assert_eq!(st["can_undo"], false, "only archived exits are left, and Undo does not touch them");
    assert_eq!(lab.undo_exit(), 0);
    assert_eq!(position(&lab.state(), &old)["archived"], true);

    // Clear empties the current book and keeps the archive
    lab.clear();
    let st = lab.state();
    let ids: Vec<&str> = st["positions"].as_array().unwrap().iter().map(|p| p["trade_id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec![old.as_str()]);
    assert!(!ids.contains(&live.as_str()));
    assert_eq!(st["archive"]["active_count"], 0);
    assert_eq!(st["archive"]["count"], 1);

    // Clear archive deletes the archive on its own
    let keep = open(&mut lab, "Long call again", &long_call());
    assert_eq!(lab.clear_archive(), 1);
    let st = lab.state();
    let ids: Vec<&str> = st["positions"].as_array().unwrap().iter().map(|p| p["trade_id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec![keep.as_str()]);
    assert_eq!(st["archive"]["count"], 0);
}
