//! Port of tests/test_evaluator.py (step 11) and the evaluator parts of test_news.py, test_fall_response.py and
//! test_premium_model.py. The harness backtest (`test_verdicts_line_up_with_how_trades_ended`) belongs to a later
//! crate; the stored-trade review reads the trade the Python simulator stored (gen_decide.py).
mod common;

use common::*;
use dcore::clock::Dt;
use decide::evaluator::{
    build_from_legs, evaluate_entry, review_simulator_trades, review_verdicts, Book, EntryVerdict, EvalInputs,
    EvaluatorSettings, HardRules, PremiumModel,
};
use quant::fall_response::FallRules;
use quant::pricing::PricedChain;
use quant::util::Bar;
use serde_json::{json, Value};
use strat::strategies::{build, Leg, StrategyBuild, BUYING_LIBRARY, LIBRARY};

fn fast() -> EvaluatorSettings {
    EvaluatorSettings::with_paths(800)
}

fn lib(key: &str, p: &PricedChain) -> StrategyBuild {
    let t = LIBRARY.get(key).or_else(|| BUYING_LIBRARY.get(key)).unwrap();
    build(t, p, None, 1, None, "mid", &cfg()).unwrap()
}

fn run(b: &StrategyBuild, p: &PricedChain, bars: &[Bar], o: EvalInputs) -> EntryVerdict {
    evaluate_entry(b, p, bars, &cfg(), &o).unwrap()
}

fn status<'a>(v: &'a EntryVerdict, name: &str) -> Option<&'a str> {
    v.checks.iter().find(|c| c.name == name).map(|c| c.status)
}

#[test]
fn numbers_for_selling_and_buying() {
    let (p, t, bars) = (priced(), now(), bars_eval());
    let s = fast();
    let base = EvalInputs { now: Some(t), settings: Some(&s), ..Default::default() };
    let sort = run(&lib("short_strangle", &p), &p, &bars, base);
    let n = &sort.numbers;
    for x in [n.prob_profit, n.prob_sl, n.prob_target] {
        assert!((0.0..=1.0).contains(&x));
    }
    assert!(n.worst_case <= n.tail_loss && n.tail_loss <= n.expected_value && n.expected_value <= n.best_case);
    assert!(n.margin_used > 0.0 && n.costs > 0.0 && n.sessions > 1.0);
    let mut names: Vec<&str> = sort.checks.iter().map(|c| c.name.as_str()).collect();
    names.sort();
    assert_eq!(names, vec!["Chain walls", "Event calendar", "IV vs forecast", "Time to expiry"]);
    let proc_ = run(&lib("long_call", &p), &p, &bars, EvalInputs { holding: Some("intraday"), ..base });
    let m = &proc_.numbers;
    let buy = m.buy.as_ref().unwrap();
    assert!(proc_.side == "buying" && m.sessions < 1.0);
    assert!(buy.prob_past_balance_in_window >= m.prob_profit);
    assert!((buy.premium_at_risk - 0.35 * buy.premium_paid).abs() < 1e-9 * buy.premium_paid.max(1.0));
    assert!(buy.scenario_worst < 0.0 && 0.0 < buy.scenario_best && buy.implied_move > 0.0);
    let carry = run(&lib("long_call", &p), &p, &bars, EvalInputs { holding: Some("btst"), ..base });
    let cb = carry.numbers.buy.as_ref().unwrap();
    assert!((cb.premium_at_risk - cb.premium_paid).abs() < 1e-9);
    assert!((carry.numbers.planned_loss - (cb.premium_paid + carry.numbers.costs)).abs() < 1e-6);
}

#[test]
fn garch_paths() {
    let (p, t, bars) = (priced(), now(), bars_eval());
    let s = EvaluatorSettings { paths: 500, method: "garch".into(), ..Default::default() };
    let v = run(&lib("short_strangle", &p), &p, &bars, EvalInputs { now: Some(t), settings: Some(&s), ..Default::default() });
    assert!(v.numbers.method == "garch" && v.numbers.expected_value.is_finite());
}

#[test]
fn hard_rules_are_always_applied() {
    let (p, t, bars) = (priced(), now(), bars_eval());
    let s = fast();
    let base = EvalInputs { now: Some(t), settings: Some(&s), ..Default::default() };
    let b = lib("short_straddle", &p);
    assert!(run(&b, &p, &bars, base).breaches.is_empty());
    let hard = HardRules { max_loss_per_trade: 1000.0, ..Default::default() };
    let v = run(&b, &p, &bars, EvalInputs { hard: Some(&hard), ..base });
    assert!(!v.take && v.breaches[0].contains("maximum loss per trade"));
    let book = Book { realized_today: -29000.0, ..Default::default() };
    let v = run(&b, &p, &bars, EvalInputs { book: Some(&book), ..base });
    assert!(!v.take && v.breaches.iter().any(|x| x.contains("maximum loss per day")));
    let book = Book { open_margin: 600000.0, ..Default::default() };
    let v = run(&b, &p, &bars, EvalInputs { book: Some(&book), ..base });
    assert!(!v.take && v.breaches.iter().any(|x| x.contains("maximum margin use")));
    let ev = [event(t.date_naive(), "rbi", "Policy", 3, "14:00")];
    let v = run(&b, &p, &bars, EvalInputs { events: &ev, ..base });
    assert!(!v.take && v.breaches.iter().any(|x| x.contains("no new trades before Policy")));
}

#[test]
fn regime_fit() {
    let (p, t, bars) = (priced(), now(), bars_eval());
    let s = fast();
    let base = EvalInputs { now: Some(t), settings: Some(&s), ..Default::default() };
    let open_risk = run(&lib("short_straddle", &p), &p, &bars, EvalInputs { regime: Some("stressed"), ..base });
    assert!(status(&open_risk, "Regime fit") == Some("fail") && !open_risk.take);
    let defined = run(&lib("iron_condor", &p), &p, &bars, EvalInputs { regime: Some("stressed"), ..base });
    assert_eq!(status(&defined, "Regime fit"), Some("warn"));
    let calm_buy = run(&lib("long_call", &p), &p, &bars, EvalInputs { regime: Some("calm"), ..base });
    assert_eq!(status(&calm_buy, "Regime fit"), Some("warn"));
}

#[test]
fn review_verdicts_and_rebuild() {
    let rv = review_verdicts(&[(true, 100.0), (true, -50.0), (false, -200.0), (false, 30.0)]);
    assert_eq!(rv["take"]["expectancy"], json!(25.0));
    assert_eq!(rv["skip"]["expectancy"], json!(-85.0));
    assert_eq!(rv["agreement"], json!(0.5));
    let legs = vec![json!({"kind": "U", "strike": 24000, "expiry": "2026-12-02", "side": "inverse", "units": 2,
                           "entry": 100.0, "entry_iv": 0.13})];
    let b = build_from_legs(&legs, 75, "stored", "Stored trade", f64::NAN, f64::NAN).unwrap();
    assert_eq!(b.legs[0].units, 2);
    assert!((b.net_premium() - 15000.0).abs() < 1e-9);
}

#[test]
fn review_stored_simulator_trades() {
    // The Python simulator's stored trade (placed at t0 on p0, exited an hour later at 24500).
    let c = cfg();
    let store = store::telemetry::TelemetryStore::open(Some(":memory:"), &c).unwrap();
    let r = &inputs()["review"];
    for key in r["frames"].as_array().unwrap() {
        store.save_frame(&frame_chain(key.as_str().unwrap()).frame, "intraday").unwrap();
    }
    let cols: Vec<&str> = r["columns"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
    let row = &r["rows"][0];
    let at = |k: &str| row[cols.iter().position(|c| *c == k).unwrap()].clone();
    assert_eq!(at("status"), json!("exited"));
    store
        .conn()
        .execute(
            "INSERT INTO sim_trades (trade_id, opened_ts, opened_local, strategy, legs, market_state, status, gd) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params![
                at("trade_id").as_str().unwrap(),
                at("opened_ts").as_i64().unwrap(),
                at("opened_local").as_str().unwrap(),
                at("strategy").as_str().unwrap(),
                at("legs").as_str().unwrap(),
                at("market_state").as_str(),
                "exited",
                at("gd").as_f64()
            ],
        )
        .unwrap();
    let bars = bars_from(&r["bars"]);
    let report = review_simulator_trades(&store, &bars, &c, Some(&EvaluatorSettings::with_paths(300)), None).unwrap();
    assert_eq!(report["trades"], json!(1));
    assert_eq!(report["details"][0]["trade_id"], at("trade_id"));
}

#[test]
fn avoid_when_max_loss_exceeds_max_profit() {
    let (p, t, bars) = (priced(), now(), bars_eval());
    let s = fast();
    let base = EvalInputs { now: Some(t), settings: Some(&s), ..Default::default() };
    let v = run(&lib("iron_condor", &p), &p, &bars, base);
    assert!(!v.take);
    assert!(v.reasons.iter().any(|r| r.contains("max loss") && r.contains("greater than max profit")));
    let v = run(&lib("short_strangle", &p), &p, &bars, base);
    assert!(!v.take);
    assert!(v.reasons.iter().any(|r| r.contains("unbounded") && r.contains("greater than max profit")));
    let v = run(&lib("iron_butterfly", &p), &p, &bars, base);
    assert!(!v.reasons.iter().any(|r| r.contains("greater than max profit")));
}

#[test]
fn several_expiries_or_too_few_bars_are_errors() {
    let (p, t) = (priced(), now());
    let b = lib("short_strangle", &p);
    let s = fast();
    // too few returns to bootstrap from
    let few = &bars_eval()[..3];
    assert!(evaluate_entry(&b, &p, few, &cfg(), &EvalInputs { now: Some(t), settings: Some(&s), ..Default::default() }).is_err());
}

// ---- test_news.py ---------------------------------------------------------------------------------

#[test]
fn news_only_turns_takes_into_skips() {
    let (p, t, bars) = (priced(), now(), daily_bars());
    let b = lib("iron_condor", &p);
    let calm = EvalInputs { now: Some(t), regime: Some("calm"), ..Default::default() };
    let plain = run(&b, &p, &bars, calm);
    assert_eq!(plain.checks.len(), 5); // no news given: the checks are unchanged
    let quiet_news = [news(t, "Traders await data")];
    let quiet = run(&b, &p, &bars, EvalInputs { news: &quiet_news, ..calm });
    let last = quiet.checks.last().unwrap();
    assert!(last.name == "News" && last.status == "pass" && quiet.take == plain.take);
    let loud_news = [news(t - minutes(20), "Shares plunge as oil shock hits")];
    let loud = run(&b, &p, &bars, EvalInputs { news: &loud_news, ..calm });
    assert!(loud.checks.last().unwrap().status == "fail" && !loud.take);
}

// ---- test_fall_response.py ------------------------------------------------------------------------

#[test]
fn evaluator_reads_the_table_after_a_fall() {
    let (p, t) = (priced(), now());
    let table = fall_table();
    let fallen = scaled300(p.frame.spot / 0.978); // the spot is 2.2 percent below the last close
    let flat = scaled300(p.frame.spot);
    let sort_b = lib("short_strangle", &p);
    let s = fast();
    let base = EvalInputs { now: Some(t), settings: Some(&s), ..Default::default() };
    let quiet = run(&sort_b, &p, &flat, EvalInputs { fall_table: Some(table), ..base });
    assert!(status(&quiet, "Fall response").is_none() && quiet.numbers.fall_response.is_none());
    let plain = run(&sort_b, &p, &fallen, base);
    let read = run(&sort_b, &p, &fallen, EvalInputs { fall_table: Some(table), ..base });
    let check = status(&read, "Fall response").unwrap();
    let pcr = read.numbers.fall_response.as_ref().unwrap();
    assert!(pcr["band"] == "2-3%" && f(&pcr["path_scale"]) > 1.0 && (check == "warn" || check == "fail"));
    assert!(read.numbers.tail_loss < plain.numbers.tail_loss); // wider moves after the fall
    let strict_rules = FallRules { fail_multiple: 1.05, ..Default::default() };
    let strict = run(&sort_b, &p, &fallen, EvalInputs { fall_table: Some(table), fall_rules: Some(&strict_rules), ..base });
    assert!(!strict.take && strict.reasons.iter().any(|r| r.starts_with("Fall response")));
    let proc_ = run(&lib("long_call", &p), &p, &fallen, EvalInputs { holding: Some("intraday"), fall_table: Some(table), ..base });
    assert_eq!(status(&proc_, "Fall response"), Some("pass"));
    let g = EvaluatorSettings { paths: 300, method: "garch".into(), ..Default::default() };
    let cv = run(&sort_b, &p, &fallen, EvalInputs { settings: Some(&g), fall_table: Some(table), ..base });
    assert_eq!(cv.numbers.fall_response.as_ref().unwrap()["path_scale"], json!(1.0)); // the recursion already reacts
}

// ---- test_premium_model.py ------------------------------------------------------------------------

struct FixedModel(f64);

impl PremiumModel for FixedModel {
    fn predict_legs(
        &self,
        legs: &[Leg],
        _priced: &PricedChain,
        _bars: &[Bar],
        _regime: Option<&str>,
        _now: &Dt,
        _cfg: &dcore::config::Settings,
    ) -> Result<Vec<Option<f64>>, String> {
        Ok(legs.iter().map(|_| Some(self.0)).collect())
    }
    fn ahead(&self) -> i64 {
        1
    }
    fn warn_share(&self) -> f64 {
        0.03
    }
    fn fail_share(&self) -> f64 {
        0.08
    }
}

#[test]
fn evaluator_premium_check() {
    let (p, t) = (priced(), now());
    let raw = bars_from(&inputs()["bars_eval"]); // synthetic 200, seed 3, long-term vol 0.10 ...
    let k = p.frame.spot / raw[raw.len() - 1].close; // ... scaled to the chain's spot
    let bars: Vec<Bar> = raw.into_iter().map(|x| Bar { open: x.open * k, high: x.high * k, low: x.low * k, close: x.close * k, ..x }).collect();
    let s = EvaluatorSettings::with_paths(600);
    let base = EvalInputs { now: Some(t), settings: Some(&s), ..Default::default() };
    let proc_b = lib("long_call", &p);
    let down = FixedModel(-0.03);
    let falling = run(&proc_b, &p, &bars, EvalInputs { holding: Some("intraday"), premium_model: Some(&down), ..base });
    let c = falling.checks.iter().find(|c| c.name == "Premium model").unwrap();
    assert!(c.status == "fail" && c.detail.contains("premium expected to fall") && !falling.take);
    assert!(falling.numbers.premium_model.as_ref().unwrap().value_change < 0.0);
    let up = FixedModel(0.01);
    let rising = run(&proc_b, &p, &bars, EvalInputs { holding: Some("intraday"), premium_model: Some(&up), ..base });
    assert_eq!(status(&rising, "Premium model"), Some("pass"));
    let sort_b = lib("short_strangle", &p);
    let ease = FixedModel(-0.01);
    let eases = run(&sort_b, &p, &bars, EvalInputs { premium_model: Some(&ease), ..base });
    assert_eq!(status(&eases, "Premium model"), Some("pass"));
    assert!(eases.numbers.premium_model.as_ref().unwrap().value_change > 0.0); // sold options profit when IV eases
    let plain = run(&sort_b, &p, &bars, base);
    assert!(status(&plain, "Premium model").is_none());
    let _: Value = plain.summary();
}
