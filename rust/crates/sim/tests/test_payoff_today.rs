//! A simulator that has been open for days counts from the real day and the newest live chain, not from the chain it was
//! first loaded with (Anand, 29 Dec 2026): the days of a payoff, the P and L line of today, the Greeks, What-if and the
//! time a trade is opened at. No stop, target or saved trade changes by it, and nothing closes.
mod common;

use chrono::{Duration, NaiveDate};
use common::{cfg, day};
use dcore::clock::{combine, dt_iso, parse_dt, Dt};
use dcore::model::ChainFrame;
use feeds::feeds::{BrokerFeed, SyntheticFeed, SyntheticOptions};
use parking_lot::Mutex;
use serde_json::{json, Value};
use sim::simlab::SimulationSession;
use std::sync::Arc;

struct Desk {
    lab: SimulationSession,
    clock: Arc<Mutex<Dt>>,
}

fn at(d: u32, hh: u32, mm: u32) -> Dt {
    combine(day(2026, 12, d), chrono::NaiveTime::from_hms_opt(hh, mm, 0).unwrap(), &cfg())
}

fn expiries() -> Vec<NaiveDate> {
    vec![day(2026, 12, 29), day(2027, 1, 5)]
}

fn chain(now: Dt, spot: f64, vix: f64) -> Arc<ChainFrame> {
    let expiries = expiries().into_iter().filter(|e| *e >= now.date_naive()).collect();
    let mut f = SyntheticFeed::new(SyntheticOptions { spot, vix, expiries: Some(expiries), move_spot: false, seed: 5, cfg: cfg(), ..Default::default() });
    Arc::new(f.fetch_frame(&now).unwrap())
}

fn pinned(lab: &mut SimulationSession, clock: &Arc<Mutex<Dt>>) {
    let c = clock.clone();
    lab.clock = Some(Arc::new(move || *c.lock()));
}

fn condor(expiry: &str) -> Vec<Value> {
    let leg = |kind: &str, strike: f64, side: &str| json!({"kind": kind, "strike": strike, "expiry": expiry, "side": side, "units": 1});
    vec![leg("U", 25600.0, "buy"), leg("U", 25800.0, "sell"), leg("L", 25200.0, "buy"), leg("L", 25000.0, "sell")]
}

/// Loaded on Monday 21 Dec at 10:01 with Nifty at 25,608 and one trade opened then.
fn loaded_dec21() -> Desk {
    let clock = Arc::new(Mutex::new(at(21, 10, 1)));
    let mut lab = SimulationSession::new(&cfg());
    pinned(&mut lab, &clock);
    let f = chain(at(21, 10, 1), 25608.35, 15.0);
    lab.seed(f.clone(), "live", Some(&cfg()), true).unwrap();
    let mut desk = Desk { lab, clock };
    desk.lab.set_live_mode(true);
    desk.open(f, "2027-01-05");
    desk
}

impl Desk {
    fn open(&mut self, f: Arc<ChainFrame>, expiry: &str) -> String {
        let id = self.lab.execute_basket("Condor", &condor(expiry), Some(f.clone()), "live", Some(65), None, Some(-9000.0), Some(9000.0), None, None, true, false).unwrap();
        self.lab.sync_live_frame(f, None).unwrap();
        id
    }
    fn tick(&mut self, now: Dt, spot: f64, vix: f64) {
        *self.clock.lock() = now;
        self.lab.sync_live_frame(chain(now, spot, vix), None).unwrap();
    }
    /// The session as the desk before this fix kept it: the chain, index and VIX of 21 Dec under the newest live prices,
    /// saved and read back.
    fn as_saved_before(&mut self) {
        let mut v = serde_json::to_value(&self.lab).unwrap();
        let mut old = SimulationSession::new(&cfg());
        old.seed(chain(at(21, 10, 1), 25608.35, 15.0), "live", Some(&cfg()), true).unwrap();
        let o = serde_json::to_value(&old).unwrap();
        for k in ["base_frame", "base_spot", "base_vix"] {
            v[k] = o[k].clone();
        }
        self.read_back(v);
    }
    fn read_back(&mut self, v: Value) {
        let mut lab: SimulationSession = serde_json::from_value(v).unwrap();
        lab.reprice_base().unwrap();
        pinned(&mut lab, &self.clock);
        self.lab = lab;
    }
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or(f64::NAN)
}

/// What must never move: entries, stops, targets, notes, state and P and L.
fn trades(s: &Value) -> Vec<Value> {
    s["positions"].as_array().unwrap().iter().map(|p| {
        let legs: Vec<Value> = p["legs"].as_array().unwrap().iter().map(|l| json!([l["leg_id"], l["entry"], l["mark"], l["pnl"], l["status"], l["exit_price"]])).collect();
        json!([p["trade_id"], p["opened_at"], p["spot_at_entry"], p["sl_gd"], p["original_sl_gd"], p["target_gd"], p["peak_gd"], p["sl_note"], p["level_status"], p["margin_required"], p["max_profit"], p["max_loss"], p["total_pnl"], legs])
    }).collect()
}

/// The line "now" of a trade at the index's price now, against the trade's own P and L.
fn line_miss(s: &Value, id: &str) -> f64 {
    let (xs, ys) = (s["curve"]["prices"].as_array().unwrap(), s["position_curves"][id]["now"].as_array().unwrap());
    let x = f(&s["sim_spot"]);
    let i = (1..xs.len()).find(|&i| f(&xs[i]) >= x).unwrap();
    let w = (x - f(&xs[i - 1])) / (f(&xs[i]) - f(&xs[i - 1]));
    let y = f(&ys[i - 1]) * (1.0 - w) + f(&ys[i]) * w;
    let p = s["positions"].as_array().unwrap().iter().find(|p| p["trade_id"] == id).unwrap();
    (y - f(&p["total_pnl"])).abs()
}

#[test]
fn a_session_loaded_days_ago_counts_from_today_when_it_is_read_back() {
    let mut d = loaded_dec21();
    d.tick(at(29, 9, 49), 25392.75, 13.4);
    let good = d.lab.state();
    d.as_saved_before();
    let s = d.lab.state();
    assert_eq!(s["day_from"], json!(dt_iso(&at(29, 9, 49))));
    assert_eq!(s["base_ts"], json!(dt_iso(&at(29, 9, 49))));
    assert_eq!((f(&s["base_spot"]), f(&s["base_vix"])), (25392.75, 13.4));
    assert_eq!(trades(&s), trades(&good), "no trade changed");
    assert!(line_miss(&s, "S0001") < 2.0, "the line of today goes through the P and L now: {} apart", line_miss(&s, "S0001"));
    // and with the next price
    d.tick(at(29, 9, 50), 25390.0, 13.5);
    let s = d.lab.state();
    assert_eq!(s["day_from"], json!(dt_iso(&at(29, 9, 50))));
    assert!(line_miss(&s, "S0001") < 2.0);
}

#[test]
fn a_trade_opened_later_has_its_own_day_price_and_time() {
    let mut d = loaded_dec21();
    *d.clock.lock() = at(28, 11, 30);
    let id = d.open(chain(at(28, 11, 30), 25470.0, 14.0), "2027-01-05");
    let s = d.lab.state();
    let p = &s["positions"][1];
    assert_eq!((p["trade_id"].as_str().unwrap(), &p["opened_at"]), (id.as_str(), &json!(dt_iso(&at(28, 11, 30)))));
    assert_eq!(f(&p["spot_at_entry"]), 25470.0);
    assert_eq!(s["positions"][0]["opened_at"], json!(dt_iso(&at(21, 10, 1))), "the first keeps its own");
    // the entry is recorded at that time too
    let fills = d.lab.take_fills();
    assert_eq!(fills.last().unwrap().ts, dcore::clock::timestamp(&at(28, 11, 30)) as i64);
    // a waiting order that opens by itself, days after the simulator was loaded
    d.lab.place_gtt("Later", "spot_below", 25400.0, &condor("2027-01-05"), Some(-9000.0), Some(9000.0), None, None, true, Some(65)).unwrap();
    d.tick(at(29, 10, 15), 25390.0, 14.0);
    let s = d.lab.state();
    assert_eq!(s["positions"][2]["opened_at"], json!(dt_iso(&at(29, 10, 15))));
}

#[test]
fn margin_of_an_order_is_worked_out_at_the_index_now() {
    let (mut old, clock) = (loaded_dec21(), at(29, 9, 49));
    let f29 = chain(clock, 25392.75, 13.4);
    old.tick(clock, 25392.75, 13.4);
    let mut fresh = SimulationSession::new(&cfg());
    fresh.seed(f29, "live", Some(&cfg()), true).unwrap();
    let ask = |l: &SimulationSession| l.preview_basket(&condor("2027-01-05"), Some(65), None, None).unwrap();
    assert_eq!(ask(&old.lab), ask(&fresh));
}

#[test]
fn expiry_day_its_close_and_the_days_after() {
    let mut d = loaded_dec21();
    d.open(chain(at(21, 10, 1), 25608.35, 15.0), "2026-12-29");
    d.tick(at(29, 15, 29), 25392.75, 13.4);
    let before = d.lab.state();
    assert_eq!(before["day_from"].as_str().unwrap()[..10], *"2026-12-29");
    // after the close, read back that evening
    *d.clock.lock() = at(29, 19, 0);
    let v = serde_json::to_value(&d.lab).unwrap();
    d.read_back(v);
    let s = d.lab.state();
    assert_eq!(s["day_from"], json!(dt_iso(&at(29, 19, 0))));
    assert_eq!(trades(&s), trades(&before));
    // the next days the index moves far: the expired trade keeps its last prices and nothing closes on them
    for (k, spot) in [(30, 25900.0), (31, 24800.0)] {
        d.tick(at(k, 9, 20), spot, 13.4);
        let s = d.lab.state();
        assert_eq!(trades(&s)[1], trades(&before)[1], "the expired trade on {k} Dec");
        assert_eq!(s["positions"][1]["status"], "open");
        let g = &s["positions"][1]["net_greeks"];
        assert_eq!((f(&g["delta"]), f(&g["theta"])), (0.0, 0.0), "an expired option has no Greeks");
    }
}

#[test]
fn a_weekend_and_a_desk_without_prices() {
    let mut d = loaded_dec21();
    // Christmas is a Friday: the last prices are Thursday's
    d.tick(at(24, 15, 30), 25550.0, 14.0);
    let thursday = d.lab.state();
    let v = serde_json::to_value(&d.lab).unwrap();
    for (dd, hh) in [(25, 11), (26, 12), (27, 23), (28, 8)] {
        *d.clock.lock() = at(dd, hh, 0);
        d.read_back(v.clone());
        let s = d.lab.state();
        assert_eq!(s["day_from"], json!(dt_iso(&at(dd, hh, 0))), "today is the real day");
        assert_eq!(trades(&s), trades(&thursday));
        assert_eq!(s["position_curves"], thursday["position_curves"], "the line now is that of the last prices");
        assert!(line_miss(&s, "S0001") < 2.0);
    }
}

#[test]
fn what_if_starts_at_the_last_live_prices() {
    let mut d = loaded_dec21();
    d.tick(at(29, 9, 49), 25392.75, 13.4);
    d.as_saved_before();
    let live = d.lab.state();
    d.lab.set_live_mode(false);
    let s = d.lab.state();
    assert_eq!(trades(&s), trades(&live), "the P and L does not jump when live prices go off");
    d.lab.set_market(Some(25500.0), Some(15.0), Some(2.0)).unwrap();
    let moved = d.lab.state();
    assert_ne!(moved["open_pnl"], live["open_pnl"]);
    assert_eq!(moved["day_from"], live["day_from"]);
    d.lab.reset_market();
    let back = d.lab.state();
    assert_eq!((f(&back["sim_spot"]), f(&back["sim_vix"])), (25392.75, 13.4));
    assert_eq!(back["open_pnl"], live["open_pnl"]);
    // days forward reach the last expiry and no further
    assert!((f(&back["max_days_forward"]) - 7.24).abs() < 0.02, "{}", back["max_days_forward"]);
    d.lab.set_live_mode(true);
    d.tick(at(29, 9, 51), 25392.75, 13.4);
    assert_eq!(d.lab.state()["positions"][0]["status"], "open");
}

#[test]
fn the_practice_market_keeps_its_own_day() {
    let clock = Arc::new(Mutex::new(at(29, 9, 49)));
    let mut lab = SimulationSession::new(&cfg());
    pinned(&mut lab, &clock);
    lab.seed(chain(at(21, 10, 1), 25608.35, 15.0), "synthetic", Some(&cfg()), true).unwrap();
    lab.execute_basket("Condor", &condor("2027-01-05"), None, "synthetic", Some(65), None, None, None, None, None, true, false).unwrap();
    let s = lab.state();
    assert_eq!(s["day_from"], s["base_ts"]);
    assert_eq!(s["positions"][0]["opened_at"], s["base_ts"]);
    let from = parse_dt(s["day_from"].as_str().unwrap(), &cfg()).unwrap();
    assert!((from - at(21, 10, 1)).abs() < Duration::seconds(1));
}
