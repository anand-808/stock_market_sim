//! Golden comparison with Python (python/golden/gen_sim.py -> rust/golden/data/sim.json): a simulator session over
//! SyntheticFeed frames, SimLab scenarios, harness backtests over the shipped daily history and exit-guard steps
//! over a prepared SQLite file with a fake feed.
mod common;

use chrono::{Duration, NaiveDate, NaiveTime};
use common::{cfg, day};
use dcore::clock::{combine, date_iso, Dt};
use dcore::config::Settings;
use dcore::model::{ChainFrame, Event};
use dcore::pyjson::{fnum, json_diff, onum};
use feeds::feeds::{BrokerFeed, SyntheticFeed, SyntheticOptions};
use indexmap::IndexMap;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use quant::pricing::{price_chain_arc, PricedChain};
use quant::util::Bar;
use quant::volatility::rule_regime_default;
use serde_json::{json, Map, Value};
use sim::exit_guard::{self as eg, ExitGuard, GuardClocks, GuardError, GuardFeed, GuardNotifier, GuardOptions};
use sim::harness::*;
use sim::simlab::{hit_note, level_hit, trail_levels, LabResult, SimulationSession};
use sim::simulator::{SimResult, Simulator, SimulatorOptions};
use std::path::PathBuf;
use std::sync::Arc;
use strat::buyer::{BuyerExitRules, Mark, RiskBook, RiskLimits};
use strat::carry::EveryCloseBuilder;
use strat::exits::ExitManager;
use strat::strategies::{build, StrategyBuild, StrategyTemplate, BUYING_LIBRARY, LIBRARY};

const RTOL: f64 = 1e-9;
const ATOL: f64 = 1e-9;
const WALL: f64 = 1_000_000.0;

fn repo() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."))
}

static DATA: Lazy<Value> = Lazy::new(|| {
    let text = std::fs::read_to_string(repo().join("rust/golden/data/sim.json")).expect("run python/golden/gen_sim.py first");
    serde_json::from_str(&text).unwrap()
});

fn golden() -> &'static Value {
    &DATA["golden"]
}

fn inputs() -> &'static Value {
    &DATA["inputs"]
}

/// Compare, and report the largest relative difference among numbers that differ at all.
fn same(mine: &Value, python: &Value, what: &str) {
    let mut diffs = vec![];
    json_diff(mine, python, RTOL, ATOL, what, &mut diffs, 20);
    assert!(diffs.is_empty(), "{what}:\n{}", diffs.join("\n"));
    let mut worst = (0.0f64, String::new());
    largest(mine, python, what, &mut worst);
    eprintln!("{what}: largest relative difference {:.3e} {}", worst.0, worst.1);
}

/// What the Rust lab works out from the newest live chain and Python from the chain it was seeded with (deploy/PAYOFF_TODAY.md).
/// Everything else on live prices still has to match: every price, P and L, stop, target, note, exit and margin.
const FROM_THE_LIVE_CHAIN: [&str; 14] = ["source_mode", "base_ts", "base_spot", "base_vix", "spot_change", "spot_change_pct", "max_days_forward",
    "iv", "net_greeks", "curve", "position_curves", "sim_px", "greeks", "day_from"];

fn without_live_chain(v: &Value) -> Value {
    match v {
        // what a closed leg would be worth now is worked out, not a price of the market
        Value::Object(m) => Value::Object(m.iter().filter(|(k, _)| !FROM_THE_LIVE_CHAIN.contains(&k.as_str()) && !(*k == "mark" && m["status"] == "exited")).map(|(k, x)| (k.clone(), without_live_chain(x))).collect()),
        Value::Array(a) => Value::Array(a.iter().map(without_live_chain).collect()),
        x => x.clone(),
    }
}

fn largest(a: &Value, b: &Value, path: &str, worst: &mut (f64, String)) {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
            if x != y {
                let rel = (x - y).abs() / x.abs().max(y.abs());
                if rel > worst.0 {
                    *worst = (rel, path.to_string());
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                largest(p, q, &format!("{path}[{i}]"), worst);
            }
        }
        (Value::Object(x), Value::Object(y)) => {
            for (k, p) in x {
                if let Some(q) = y.get(k) {
                    largest(p, q, &format!("{path}.{k}"), worst);
                }
            }
        }
        _ => {}
    }
}

fn at(y: i32, m: u32, d: u32, hh: u32, mm: u32) -> Dt {
    combine(day(y, m, d), NaiveTime::from_hms_opt(hh, mm, 0).unwrap(), &cfg())
}

/// The pinned clock of the run (Python monkeypatches now_local).
static CLOCK: Lazy<Arc<Mutex<Dt>>> = Lazy::new(|| Arc::new(Mutex::new(at(2026, 11, 30, 9, 30))));

fn set_clock(t: Dt) {
    *CLOCK.lock() = t;
}

fn advance(minutes: i64) {
    let t = *CLOCK.lock();
    set_clock(t + Duration::minutes(minutes));
}

fn clock() -> sim::util::Clock {
    let c = CLOCK.clone();
    Arc::new(move || *c.lock())
}

/// Every test here moves the one pinned clock: run them one at a time.
static SERIAL: Mutex<()> = Mutex::new(());

fn sim_expiries() -> Vec<NaiveDate> {
    vec![day(2026, 12, 2), day(2026, 12, 9)]
}

fn feed(spot: f64, vix: f64, expiries: Vec<NaiveDate>, move_spot: bool, seed: i64) -> SyntheticFeed {
    SyntheticFeed::new(SyntheticOptions { spot, vix, expiries: Some(expiries), move_spot, seed, cfg: cfg(), ..Default::default() })
}

fn priced(frame: ChainFrame, now: Dt) -> PricedChain {
    price_chain_arc(Arc::new(frame), &cfg(), Some(now), "black-76").unwrap()
}

fn mk(t: &StrategyTemplate, p: &PricedChain, units: i64) -> StrategyBuild {
    build(t, p, None, units, None, "mid", &cfg()).unwrap()
}

fn ok_or<T, E: std::fmt::Display>(r: Result<T, E>, f: impl Fn(T) -> Value) -> Value {
    match r {
        Ok(x) => json!({"ok": f(x)}),
        Err(e) => json!({"error": e.to_string()}),
    }
}

fn mark_json(m: &Mark) -> Value {
    let g = &m.net_greeks;
    json!({"trade_id": m.trade_id, "ts": dcore::clock::dt_iso(&m.ts), "spot": fnum(m.spot), "gd": fnum(m.gd),
           "open_value": fnum(m.open_value), "premium_paid": fnum(m.premium_paid), "premium_left_pct": fnum(m.premium_left_pct),
           "margin_used": fnum(m.margin_used),
           "net_greeks": {"delta": fnum(g.delta), "gamma": fnum(g.gamma), "theta": fnum(g.theta), "vega": fnum(g.vega)},
           "decay_per_day": fnum(m.decay_per_day), "distance_to_sl": fnum(m.distance_to_sl),
           "distance_to_target": fnum(m.distance_to_target), "breakeven_distance": fnum(m.breakeven_distance),
           "days_held": fnum(m.days_held), "sessions_held": m.sessions_held})
}

fn marks_json(marks: &[Mark]) -> Value {
    Value::Array(marks.iter().map(mark_json).collect())
}

fn ids_json(sim: &Simulator, open: bool) -> Value {
    let ps = if open { sim.open_positions() } else { sim.closed_positions() };
    json!(ps.iter().map(|p| p.trade_id.clone()).collect::<Vec<_>>())
}

// ---- 1. the simulator --------------------------------------------------------------------------------------

#[test]
fn golden_simulator_session() {
    let _serial = SERIAL.lock();
    let g = golden();
    let t0 = at(2026, 11, 30, 9, 30);
    let mut fd = feed(24000.0, 13.0, sim_expiries(), true, 11);
    let limits = RiskLimits {
        risk_per_trade_pct: 0.05,
        max_open_risk_pct: 1.0,
        max_premium_per_day: 40_000.0,
        max_premium_per_trade: 25_000.0,
        max_premium_per_week: 1e9,
        ..Default::default()
    };
    let mut sim = Simulator::new(
        &cfg(),
        SimulatorOptions {
            risk: Some(RiskBook::new(Some(limits), &cfg(), None)),
            exit_manager: Some(ExitManager::new(None, &cfg(), None, None)),
            clock: Some(clock()),
            ..Default::default()
        },
    )
    .unwrap();
    let events = vec![Event::new(day(2026, 11, 30), "rbi", "Policy", 3, Some(NaiveTime::from_hms_opt(14, 0, 0).unwrap()), "manual").unwrap()];
    let mut steps = vec![];
    let mut ids: IndexMap<&str, String> = IndexMap::new();
    for k in 0..36 {
        let now = t0 + Duration::minutes(10 * k);
        set_clock(now);
        let frame = fd.fetch_frame(&now).unwrap();
        let spot = frame.spot;
        let p = priced(frame, now);
        let mut acts = Map::new();
        if k == 0 {
            ids.insert("strangle", sim.place(&mk(&LIBRARY["short_strangle"], &p, 1), &p, Some(now), "intraday", None, None, None).unwrap());
            ids.insert("condor", sim.place(&mk(&LIBRARY["iron_condor"], &p, 1), &p, Some(now), "btst", None, None, None).unwrap());
            let rules = BuyerExitRules { premium_sl_pct: 0.5, book_at_r: 0.5, ..Default::default() };
            ids.insert("call", sim.place(&mk(&BUYING_LIBRARY["long_call"], &p, 2), &p, Some(now), "intraday", None, Some(rules), None).unwrap());
        }
        if k == 3 {
            let r = sim.place(&mk(&BUYING_LIBRARY["long_put"], &p, 3), &p, Some(now), "intraday", None, None, None);
            acts.insert("put".into(), ok_or(r, |x| json!(x)));
            let r = sim.place(&mk(&BUYING_LIBRARY["long_straddle"], &p, 40), &p, Some(now), "intraday", None, None, None);
            acts.insert("too_big".into(), ok_or(r, |x| json!(x)));
        }
        if k == 6 {
            let c = ids["condor"].clone();
            let sl = sim.positions[&c].sl_gd;
            acts.insert("set_sl".into(), ok_or(sim.set_sl(&c, sl * 0.8, "tighter", Some(now), None), |_| Value::Null));
            let sl = sim.positions[&c].sl_gd;
            acts.insert("widen".into(), ok_or(sim.set_sl(&c, sl * 3.0, "wider", Some(now), None), |_| Value::Null));
            acts.insert("target".into(), ok_or(sim.set_target(&c, 3000.0, "target", Some(now)), |_| Value::Null));
            let s = ids["strangle"].clone();
            acts.insert("usl".into(), ok_or(sim.set_underlying_sl(&s, 23000.0, "underlying", Some(now)), |_| Value::Null));
        }
        if k == 9 {
            let c = ids["call"].clone();
            acts.insert("book".into(), ok_or(sim.book(&c, 0.5, "book half", &p, now), |x| json!(x)));
        }
        if k == 12 {
            let r = sim.place(&mk(&LIBRARY["short_straddle"], &p, 1), &p, Some(now), "intraday", None, None, None);
            acts.insert("straddle".into(), ok_or(r, |x| json!(x)));
        }
        if k == 20 {
            let s = ids["strangle"].clone();
            let r: SimResult<String> = sim.exit(&s, "manual", Some(&p), Some(now)).map(|x| x.trade_id.clone());
            acts.insert("exit".into(), ok_or(r, |x| json!(x)));
            let r: SimResult<String> = sim.exit(&s, "manual", Some(&p), Some(now)).map(|x| x.trade_id.clone());
            acts.insert("exit_again".into(), ok_or(r, |x| json!(x)));
        }
        let marks = sim.mark(Some(&p), Some(now), &events).unwrap();
        steps.push(json!({"ts": dcore::clock::dt_iso(&now), "spot": fnum(spot), "acts": acts, "marks": marks_json(&marks)}));
    }
    let end = t0 + Duration::minutes(360);
    set_clock(end);
    let abandoned = sim.abandon_all("end of test", Some(end)).unwrap();
    let mine = json!({"steps": steps, "abandoned": abandoned, "state": sim.state(Some(end), 10_000),
                      "open": ids_json(&sim, true), "closed": ids_json(&sim, false)});
    same(&mine, &g["simulator"], "simulator");

    // live feed mode: marks come from the feed
    let t1 = at(2026, 12, 1, 10, 0);
    set_clock(t1);
    let mut live = Simulator::new(
        &cfg(),
        SimulatorOptions {
            feed: Some(Box::new(feed(24100.0, 14.0, sim_expiries(), true, 13))),
            mode: Some("live".into()),
            clock: Some(clock()),
            ..Default::default()
        },
    )
    .unwrap();
    let p = live.snapshot(Some(t1)).unwrap();
    live.place(&mk(&LIBRARY["iron_condor"], &p, 1), &p, Some(t1), "intraday", None, None, None).unwrap();
    live.place(&mk(&BUYING_LIBRARY["long_put"], &p, 1), &p, Some(t1), "intraday", None, None, None).unwrap();
    let mut lsteps = vec![];
    for k in 1..13 {
        let now = t1 + Duration::minutes(15 * k);
        set_clock(now);
        lsteps.push(marks_json(&live.mark(None, Some(now), &[]).unwrap()));
    }
    let last = *CLOCK.lock();
    let mine = json!({"steps": lsteps, "state": live.state(Some(last), 10_000)});
    same(&mine, &g["simulator_live"], "simulator_live");
}

// ---- 2. SimLab ---------------------------------------------------------------------------------------------

fn legs_of(v: &Value) -> Vec<Value> {
    v.as_array().unwrap().clone()
}

fn lab_ok<T>(r: LabResult<T>, f: impl Fn(T) -> Value) -> Value {
    ok_or(r, f)
}

#[test]
fn golden_simlab_scenarios() {
    let _serial = SERIAL.lock();
    let g = golden();
    let t0 = at(2026, 11, 30, 10, 0);
    set_clock(t0);
    let frame0 = feed(24000.0, 13.0, sim_expiries(), false, 5).fetch_frame(&t0).unwrap();
    let legs = &inputs()["simlab_legs"];
    let (condor, straddle, call) = (legs_of(&legs["condor"]), legs_of(&legs["straddle"]), legs_of(&legs["call"]));
    // the legs Python built match the strategies built here
    let p0 = priced(frame0.clone(), t0);
    let mine_legs: Vec<f64> = mk(&LIBRARY["iron_condor"], &p0, 1).legs.iter().map(|l| l.strike).collect();
    let py_legs: Vec<f64> = condor.iter().map(|l| l["strike"].as_f64().unwrap()).collect();
    assert_eq!(mine_legs, py_legs);

    let mut lab = SimulationSession::new(&cfg());
    lab.clock = Some(clock());
    let mut out: Vec<Value> = vec![];
    fn snap(out: &mut Vec<Value>, lab: &SimulationSession, label: &str, result: Value) {
        out.push(json!({"label": label, "result": result, "state": lab.state()}));
    }
    let r = lab.preview_basket(&[], None, None, None).unwrap();
    snap(&mut out, &lab, "preview_empty", r);
    lab.seed(Arc::new(frame0), "synthetic", Some(&cfg()), true).unwrap();
    let r = lab.preview_basket(&condor, None, Some(1.5), Some(0.5)).unwrap();
    snap(&mut out, &lab, "preview_condor", r);
    let r = lab.execute_basket("Iron condor", &condor, None, "synthetic", None, None, None, None, None, None, true, false).unwrap();
    snap(&mut out, &lab, "condor", json!(r));
    let r = lab
        .execute_basket("Short straddle", &straddle, None, "synthetic", None, None, Some(-8000.0), Some(6000.0), None, None, true, false)
        .unwrap();
    snap(&mut out, &lab, "straddle", json!(r));
    let r = lab.execute_basket("Long call", &call, None, "synthetic", Some(65), None, None, None, None, None, true, false).unwrap();
    snap(&mut out, &lab, "call", json!(r));
    let r = lab.execute_basket("x", &[], None, "synthetic", None, None, None, None, None, None, true, false);
    snap(&mut out, &lab, "empty_basket", lab_ok(r, |x| json!(x)));
    type Move = (&'static str, Option<f64>, Option<f64>, Option<f64>);
    let moves: [Move; 5] = [
        ("up", Some(24150.0), None, None),
        ("vix_days", None, Some(16.0), Some(1.0)),
        ("down", Some(23700.0), None, None),
        ("bad_spot", Some(-1.0), None, None),
        ("bad_vix", None, Some(200.0), None),
    ];
    for (label, s, v, d) in moves {
        advance(5);
        let r = lab.set_market(s, v, d);
        snap(&mut out, &lab, label, lab_ok(r, |_| Value::Null));
    }
    let r = lab.place_gtt("bad", "spot_sideways", 23650.0, &straddle, None, None, None, None, true, None);
    snap(&mut out, &lab, "gtt_bad", lab_ok(r, |g| json!(g.gtt_id)));
    let r = lab.place_gtt("bad", "spot_below", -5.0, &straddle, None, None, None, None, true, None);
    snap(&mut out, &lab, "gtt_bad_value", lab_ok(r, |g| json!(g.gtt_id)));
    let r = lab.place_gtt("GTT put side", "spot_below", 23650.0, &condor, None, None, Some(1.5), Some(0.5), true, None);
    snap(&mut out, &lab, "gtt", lab_ok(r, |g| json!(g.gtt_id)));
    let r = lab.place_gtt("GTT call", "ltp_above", 5000.0, &call, None, None, None, None, true, None);
    snap(&mut out, &lab, "gtt2", lab_ok(r, |g| json!(g.gtt_id)));
    let r = lab.cancel_gtt("G0002");
    snap(&mut out, &lab, "cancel_gtt2", lab_ok(r, |g| json!(g.status)));
    let r = lab.rearm_gtt("G0002");
    snap(&mut out, &lab, "rearm_gtt2", lab_ok(r, |g| json!(g.status)));
    let r = lab.cancel_gtt("G0002");
    snap(&mut out, &lab, "cancel_gtt2_again", lab_ok(r, |g| json!(g.status)));
    advance(5);
    let r = lab.set_market(Some(23600.0), None, None);
    snap(&mut out, &lab, "trigger", lab_ok(r, |_| Value::Null));
    let ids: Vec<String> = lab.positions.iter().map(|p| p.trade_id.clone()).collect();
    let first_leg = lab.positions[0].legs[0].leg_id.clone();
    advance(5);
    let r = lab.exit_leg(&ids[0], &first_leg);
    snap(&mut out, &lab, "exit_leg", lab_ok(r, |n| json!(n)));
    let r = lab.undo_exit();
    snap(&mut out, &lab, "undo", json!({"ok": r}));
    let r = lab.exit_position(&ids[2]);
    snap(&mut out, &lab, "exit_position", lab_ok(r, |n| json!(n)));
    let r = lab.reopen_position(&ids[2]);
    snap(&mut out, &lab, "reopen_position", lab_ok(r, |n| json!(n)));
    let r = lab.exit_leg(&ids[0], &first_leg);
    snap(&mut out, &lab, "exit_leg_again", lab_ok(r, |n| json!(n)));
    let r = lab.reopen_leg(&ids[0], &first_leg);
    snap(&mut out, &lab, "reopen_leg", lab_ok(r, |n| json!(n)));
    let r = lab.exit_all();
    snap(&mut out, &lab, "exit_all", json!({"ok": r}));
    let r = lab.undo_all_exits();
    snap(&mut out, &lab, "undo_all", json!({"ok": r}));
    let r = lab.set_position_levels(&ids[1], Some(-1000.0), Some(500.0), Some(false)).map(|_| ids[1].clone());
    snap(&mut out, &lab, "levels", lab_ok(r, |x| json!(x)));
    let r = lab.set_position_levels(&ids[0], None, Some(-5.0), None);
    snap(&mut out, &lab, "bad_target", lab_ok(r, |_| Value::Null));
    lab.reset_market();
    snap(&mut out, &lab, "reset", json!({"ok": null}));
    let r = lab.set_position_levels(&ids[0], Some(-3000.0), Some(1500.0), Some(true)).map(|_| ids[0].clone());
    snap(&mut out, &lab, "levels_condor", lab_ok(r, |x| json!(x)));
    lab.set_live_mode(true);
    snap(&mut out, &lab, "live_on", Value::Null);
    let r = lab.set_market(Some(24000.0), None, None);
    snap(&mut out, &lab, "live_set_market", lab_ok(r, |_| Value::Null));
    let mut fd = feed(23600.0, 13.0, sim_expiries(), true, 9);
    let mut live = vec![];
    for k in 1..16 {
        let now = t0 + Duration::minutes(30 + 15 * k);
        set_clock(now);
        lab.sync_live_frame(Arc::new(fd.fetch_frame(&now).unwrap()), None).unwrap();
        live.push(json!({"state": lab.state(), "book": lab.guard_book()}));
    }
    same(&without_live_chain(&Value::Array(live)), &without_live_chain(&g["simlab_live"]), "simlab_live");
    let r = lab.remove_position(&ids[2]);
    snap(&mut out, &lab, "remove", lab_ok(r, |p| json!(p.trade_id)));
    lab.set_live_mode(false);
    snap(&mut out, &lab, "live_off", Value::Null);
    lab.clear();
    snap(&mut out, &lab, "clear", Value::Null);
    // from the first live chain on, What-if starts from it
    let python = g["simlab"].as_array().unwrap();
    let live_from = python.iter().position(|x| x["label"] == "remove").unwrap();
    same(&json!(out[..live_from]), &json!(python[..live_from]), "simlab");
    let off = out.iter().position(|x| x["label"] == "live_off").unwrap();
    for k in (live_from..out.len()).filter(|k| *k != off) {
        same(&without_live_chain(&out[k]), &without_live_chain(&python[k]), "simlab after live prices");
    }
    // turning live prices off keeps each trade at the price it had (Python went back to its first chain)
    for p in out[off]["state"]["positions"].as_array().unwrap() {
        let live = out[off - 1]["state"]["positions"].as_array().unwrap().iter().find(|x| x["trade_id"] == p["trade_id"]).unwrap();
        assert_eq!(p["total_pnl"], live["total_pnl"], "{}", p["trade_id"]);
    }

    let mut grid = vec![];
    for pnl in [-6000.0, -2500.0, -999.5, 0.0, 400.0, 1800.0, 5200.0] {
        for peak in [0.0, 1500.0, 4000.0] {
            for trailing in [false, true] {
                let (p, s, note) = trail_levels(pnl, peak, -3000.0, -3000.0, 5000.0, trailing);
                let hit = level_hit(pnl, s, 5000.0);
                grid.push(json!([pnl, peak, trailing, fnum(p), fnum(s), note, hit, hit.map(|h| hit_note(h, s, 5000.0))]));
            }
        }
    }
    same(&Value::Array(grid), &g["simlab_levels"], "simlab_levels");
}

// ---- 3. harness --------------------------------------------------------------------------------------------

fn bar_json(b: &Bar) -> Value {
    json!({"day": b.day, "open": fnum(b.open), "high": fnum(b.high), "low": fnum(b.low), "close": fnum(b.close),
           "vix_close": onum(b.vix_close)})
}

fn groups_json(groups: Vec<(Value, Metrics)>) -> Value {
    let mut m = Map::new();
    for (k, v) in groups {
        let key = match &k {
            Value::Null => "None".to_string(),
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        m.insert(key, v.to_json());
    }
    Value::Object(m)
}

fn result_json(res: &HarnessResult) -> Value {
    let reasons: Map<String, Value> = res.reasons().into_iter().map(|(k, v)| (k, json!(v))).collect();
    json!({"result": res.to_json(), "metrics": res.metrics(None).to_json(), "risk_adjusted": res.risk_adjusted(None),
           "reasons": reasons, "overnight": res.overnight_metrics(None),
           "by_holding": groups_json(res.by("holding")), "by_regime": groups_json(res.by("regime"))})
}

#[test]
fn golden_harness_backtests() {
    let _serial = SERIAL.lock();
    let g = golden();
    let c: Settings = cfg();
    let real = dcore::trained::history_bars();
    let bars: Vec<Bar> = real[real.len() - 60..].to_vec();
    assert_eq!(json!({"first": bars[0].day, "count": bars.len()}), inputs()["harness_bars"]);
    let raw = bar_history(&bars, &c, &BarHistoryOptions { interval_minutes: 60, seed: 3, strikes_each_side: 10, ..Default::default() }).unwrap();
    let history = price_history(raw, &c);
    let regimes = rule_regime_default(&bars);
    let back: Vec<Value> = bars_from_history(&history).iter().map(bar_json).collect();
    same(&Value::Array(back), &g["harness_bars_back"], "harness_bars_back");

    let h = |hh, mm| NaiveTime::from_hms_opt(hh, mm, 0).unwrap();
    let plans: Vec<(Plan, u8)> = vec![
        (Plan::new("strangle", &LIBRARY["short_strangle"]), 0),
        (Plan::new("strangle managed", &LIBRARY["short_strangle"]), 1),
        (
            Plan { entry_times: vec![h(10, 0), h(13, 0)], max_open: 2, fill: "mid".into(), ..Plan::new("condor two entries", &LIBRARY["iron_condor"]) },
            0,
        ),
        (Plan { holding: "btst".into(), ..Plan::new("condor btst", &LIBRARY["iron_condor"]) }, 0),
        (Plan { units: 2, ..Plan::new("long straddle", &BUYING_LIBRARY["long_straddle"]) }, 2),
        (
            Plan { entry_times: vec![h(15, 10)], holding: "btst".into(), ..Plan::new("every close", &BUYING_LIBRARY["long_call"]) }
                .with_builder(EveryCloseBuilder::new(&c, 10, "btst")),
            0,
        ),
    ];
    let mut out = Map::new();
    for (plan, extra) in &plans {
        let mut o = BacktestOptions { regimes: Some(&regimes), ..Default::default() };
        match extra {
            1 => o.exit_manager = Some(ExitManager::new(None, &c, None, None)),
            2 => o.risk_limits = Some(RiskLimits { risk_per_trade_pct: 0.02, ..Default::default() }),
            _ => {}
        }
        let res = backtest(plan, &history, &c, o).unwrap();
        out.insert(plan.name.clone(), result_json(&res));
    }
    for (name, v) in &out {
        same(v, &g["harness"][name], &format!("harness[{name}]"));
    }
    assert_eq!(out.keys().collect::<Vec<_>>(), g["harness"].as_object().unwrap().keys().collect::<Vec<_>>());

    let days: Vec<NaiveDate> = history.iter().map(|(t, _)| t.date_naive()).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    let splits = walk_forward_splits(&days, 3, 0.2).unwrap();
    let simple = vec![
        Plan::new("strangle", &LIBRARY["short_strangle"]),
        Plan::new("condor", &LIBRARY["iron_condor"]),
        Plan::new("straddle", &LIBRARY["short_straddle"]),
    ];
    let choice = walk_forward_choice(&simple, &history, &splits, "expectancy", &c, &BacktestOptions::default).unwrap();
    let table = summary_table(&compare_plans(&simple, &history, &c, &BacktestOptions::default).unwrap());
    let splits_json: Vec<Value> = splits.iter().map(|(l, a, b)| json!([l, date_iso(*a), date_iso(*b)])).collect();
    same(&json!({"splits": splits_json, "choice": choice, "table": table}), &g["harness_walk"], "harness_walk");
}

// ---- 4. the exit guard -------------------------------------------------------------------------------------

struct MovingFeed(SyntheticFeed);

impl GuardFeed for MovingFeed {
    fn fetch_frame(&mut self, now: &Dt) -> Result<ChainFrame, GuardError> {
        self.0.fetch_frame(now).map_err(Into::into)
    }
}

#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<(String, String)>>>);

impl GuardNotifier for Recorder {
    fn notify(&self, category: &str, text: &str) -> Result<(), String> {
        self.0.lock().push((category.into(), text.into()));
        Ok(())
    }
}

fn db_rows(conn: &rusqlite::Connection) -> Value {
    let parse = |s: String| -> Value { serde_json::from_str(&s).unwrap() };
    let mut book = vec![];
    let mut st = conn.prepare("SELECT trade_id, version, payload, updated_ts FROM exit_book ORDER BY trade_id").unwrap();
    for r in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))).unwrap() {
        let (a, b, c, d) = r.unwrap();
        book.push(json!([a, b, parse(c), d]));
    }
    let mut events = vec![];
    let mut st = conn.prepare("SELECT id, trade_id, version, payload, created_ts, applied_ts, outcome FROM exit_events ORDER BY id").unwrap();
    let rows = st
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
            ))
        })
        .unwrap();
    for r in rows {
        let (a, b, c, d, e, f, h) = r.unwrap();
        events.push(json!([a, b, c, parse(d), e, f, h]));
    }
    let mut beats = vec![];
    let mut st = conn.prepare("SELECT name, ts, wall, status, detail FROM process_heartbeats ORDER BY name").unwrap();
    for r in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, f64>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?))).unwrap() {
        let (a, b, c, d, e) = r.unwrap();
        beats.push(json!([a, b, c, d, parse(e)]));
    }
    json!({"exit_book": book, "exit_events": events, "heartbeats": beats})
}

#[test]
fn golden_exit_guard_steps() {
    let _serial = SERIAL.lock();
    let g = golden();
    let c = cfg();
    let day0 = at(2026, 12, 9, 9, 45);
    set_clock(day0);
    let tmp = common::tmp_dir("golden_guard");
    let db = tmp.join("desk.db");
    let db_s = db.to_str().unwrap().to_string();
    let exp = vec![day(2026, 12, 16), day(2026, 12, 23)];
    let frame0 = feed(24000.0, 13.0, exp.clone(), false, 21).fetch_frame(&day0).unwrap();
    let legs = &inputs()["guard_legs"];
    let mut lab = SimulationSession::new(&c);
    lab.clock = Some(clock());
    lab.seed(Arc::new(frame0), "live", Some(&c), true).unwrap();
    let a = lab
        .execute_basket("Iron condor", &legs_of(&legs["condor"]), None, "synthetic", None, None, Some(-150.0), Some(120.0), None, None, true, false)
        .unwrap();
    let b = lab
        .execute_basket("Short straddle", &legs_of(&legs["straddle"]), None, "synthetic", None, None, Some(-250.0), Some(200.0), None, None, true, false)
        .unwrap();
    let cc = lab
        .execute_basket("Short strangle", &legs_of(&legs["strangle"]), None, "synthetic", None, None, Some(-60000.0), Some(60000.0), None, None, true, false)
        .unwrap();
    lab.set_live_mode(true);
    let mut conn = eg::connect(&db_s).unwrap();
    let rec = Recorder::default();
    let broker = tmp.join("desk.broker.json");
    std::fs::write(&broker, r#"{"broker": "kite", "credentials": {"token": "t"}}"#).unwrap();
    let moving = Arc::new(Mutex::new(Some(feed(24000.0, 13.0, exp.clone(), true, 21))));
    let factory: eg::FeedFactory = Arc::new(move |_, _, _, _| {
        let f = moving.lock().take().expect("the guard builds its feed once");
        Ok(Box::new(MovingFeed(f)) as Box<dyn GuardFeed>)
    });
    let clocks = GuardClocks { now: Some(clock()), wall: Arc::new(|| WALL), ..Default::default() };
    let mut guard = ExitGuard::new(
        &db_s,
        &c,
        GuardOptions { feed_factory: Some(factory), broker_path: Some(broker), notifier: Some(Box::new(rec.clone())), clocks: clocks.clone() },
    )
    .unwrap();
    let mut mine = Map::new();
    mine.insert("guard_idle".into(), guard.run_once(Some(day0)).unwrap().to_json());
    let first_book = lab.guard_book();
    eg::publish_book(&mut conn, &first_book, &day0).unwrap();
    mine.insert("guard_closed".into(), guard.run_once(Some(at(2026, 12, 9, 18, 0))).unwrap().to_json());
    mine.insert("guard_holiday".into(), guard.run_once(Some(at(2026, 12, 12, 11, 0))).unwrap().to_json());
    let mut steps = vec![];
    for k in 1..25 {
        let now = day0 + Duration::minutes(15 * k);
        set_clock(now);
        let out = guard.run_once(Some(now)).unwrap();
        let mut step = Map::new();
        step.insert("out".into(), out.to_json());
        step.insert("pending".into(), json!(eg::pending_exits(&conn).unwrap()));
        step.insert("sent".into(), json!(rec.0.lock().len()));
        if k == 14 {
            eg::beat(&conn, eg::DESK, "running", None, &now, WALL).unwrap();
        }
        if k == 8 {
            lab.set_position_levels(&cc, Some(-500.0), None, None).unwrap();
        }
        if k % 4 == 0 {
            let mut applied = vec![];
            for e in eg::pending_exits(&conn).unwrap() {
                let outcome = lab.apply_guard_exit(&e);
                eg::mark_applied(&conn, e["event_id"].as_i64().unwrap(), &outcome, &now).unwrap();
                applied.push(json!([e["trade_id"], outcome]));
            }
            step.insert("applied".into(), Value::Array(applied));
            eg::publish_book(&mut conn, &lab.guard_book(), &now).unwrap();
            step.insert("lab".into(), lab.state());
        }
        steps.push(Value::Object(step));
    }
    mine.insert("guard_steps".into(), Value::Array(steps));
    // the alert texts are the desk's own Telegram layout now; each must name its trade and the result, and the
    // rest of the record (what was sent, how many, in which category) still matches Python's
    let py_sent = g["guard_sent"].as_array().unwrap();
    let got = rec.0.lock().clone();
    assert_eq!(got.len(), py_sent.len());
    let sent: Vec<Value> = got
        .iter()
        .zip(py_sent)
        .map(|((a, b), py)| {
            let py_text = py[1].as_str().unwrap();
            let tid = py_text.split_whitespace().nth(3).unwrap();
            assert!(b.contains(&format!("SimLab {tid} exited by the exit guard")) && b.ends_with("<i>Exit guard</i>"), "{b}");
            json!([a, py_text])
        })
        .collect();
    mine.insert("guard_sent".into(), Value::Array(sent));
    mine.insert("guard_rows".into(), db_rows(&conn));
    mine.insert("guard_watching".into(), eg::ints_json(&eg::guard_watching(&conn, eg::GUARD_FRESH_SECONDS, WALL).unwrap()));
    mine.insert("guard_ids".into(), json!([a, b, cc]));
    // no broker file: the desk keeps the exits
    let other = tmp.join("other.db");
    let other_s = other.to_str().unwrap().to_string();
    let mut oconn = eg::connect(&other_s).unwrap();
    eg::publish_book(&mut oconn, &first_book, &day0).unwrap();
    let never: eg::FeedFactory = Arc::new(|_, _, _, _| Err(GuardError::new("AssertionError", "never built")));
    let mut g2 = ExitGuard::new(
        &other_s,
        &c,
        GuardOptions { feed_factory: Some(never), broker_path: Some(tmp.join("missing.json")), notifier: None, clocks },
    )
    .unwrap();
    mine.insert("guard_no_feed".into(), g2.run_once(Some(at(2026, 12, 9, 11, 0))).unwrap().to_json());
    mine.insert("guard_no_feed_rows".into(), db_rows(&oconn));
    guard.close();
    g2.close();
    for (k, v) in &mine {
        same(v, &g[k], k);
    }
}
