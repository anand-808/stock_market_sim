//! Golden comparison with the Python desk (python/golden/gen_decide.py → rust/golden/data/decide.json).
mod common;

use chrono::{Duration, NaiveTime};
use common::*;
use dcore::clock::{combine, Dt, Holidays};
use dcore::model::Event;
use decide::evaluator::{
    build_from_legs, evaluate_entry, holding_sessions, review_simulator_trades, review_verdicts, Book, EvalInputs,
    EvaluatorSettings, HardRules, PremiumModel,
};
use decide::models_view::{market_now, model_cards, position_insights, runtime_map};
use decide::overnight::{
    apply_decision, next_open, overnight_change, overnight_decision, protective_legs, NightInputs, OvernightPlanner,
    OvernightRules,
};
use decide::picker::{
    candidates_for, pick, pick_view, rank_with_evaluator, situation, GivenRegime, PickInputs, PickerRules, Situation, SIDES,
};
use decide::track_record as tr;
use quant::fall_response::FallRules;
use quant::pricing::PricedChain;
use quant::util::Bar;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use store::news::NewsItem;
use strat::carry::Cue;
use strat::strategies::{build, pick_expiry, Leg, FULL_LIBRARY};

fn lock() -> parking_lot::MutexGuard<'static, ()> {
    CALIBRATION.lock()
}

/// Key order of every object, recursively (serde_json keeps insertion order).
fn same_key_order(name: &str, a: &Value, b: &Value) {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            let kx: Vec<&String> = x.keys().collect();
            let ky: Vec<&String> = y.keys().collect();
            assert_eq!(kx, ky, "{name}: key order");
            for (k, v) in x {
                same_key_order(&format!("{name}.{k}"), v, &y[k]);
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                same_key_order(&format!("{name}[{i}]"), p, q);
            }
        }
        _ => {}
    }
}

fn err_json(e: String) -> Value {
    json!({ "error": e })
}

// ------------------------------------------------------------------------------------------------
// Evaluator
// ------------------------------------------------------------------------------------------------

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

/// The owned inputs of one evaluate_entry variant (gen_decide.py's `variant`).
#[derive(Default)]
struct Variant {
    bars: Vec<Bar>,
    settings: Option<EvaluatorSettings>,
    hard: Option<HardRules>,
    regime: Option<&'static str>,
    sigma: Option<f64>,
    events: Vec<Event>,
    book: Option<Book>,
    news: Vec<NewsItem>,
    fall: bool,
    fall_rules: Option<FallRules>,
    holding: Option<&'static str>,
    premium: Option<FixedModel>,
}

fn variant(name: &str, priced: &PricedChain, t: &Dt) -> Variant {
    let mut v = Variant { bars: bars_eval(), settings: Some(EvaluatorSettings::with_paths(300)), ..Default::default() };
    let garch = || EvaluatorSettings { paths: 300, method: "garch".into(), ..Default::default() };
    let today = t.date_naive();
    match name {
        "base" => {}
        "garch" => v.settings = Some(garch()),
        "stressed" => v.regime = Some("stressed"),
        "calm" => v.regime = Some("calm"),
        "trending" => v.regime = Some("trending"),
        "event" => {
            v.events = vec![
                event(today, "rbi", "Policy", 3, "14:00"),
                event(today + Duration::days(1), "fed", "Fed", 3, "00:30"),
                event(today, "global", "CPI", 2, "17:30"),
            ]
        }
        "book" => v.book = Some(Book { realized_today: -29000.0, open_loss: 4000.0, open_margin: 600000.0 }),
        "hard" => {
            v.hard = Some(HardRules { capital: 500000.0, max_loss_per_trade: 1000.0, max_margin_use: 0.1, ..Default::default() })
        }
        "news" => {
            v.news = vec![news(*t - minutes(20), "Shares plunge as oil shock hits"), news(*t - minutes(5), "Traders await data")]
        }
        "fall" | "fall_garch" | "strict_fall" => {
            v.bars = scaled300(priced.frame.spot / 0.978);
            v.fall = true;
            if name == "fall_garch" {
                v.settings = Some(garch());
            }
            if name == "strict_fall" {
                v.fall_rules = Some(FallRules { fail_multiple: 1.05, ..Default::default() });
            }
        }
        "btst" => v.holding = Some("btst"),
        "swing" => v.holding = Some("swing"),
        "premium_up" => v.premium = Some(FixedModel(0.01)),
        "premium_down" => v.premium = Some(FixedModel(-0.03)),
        "sigma" => v.sigma = Some(0.22),
        "loose" => {
            v.settings = Some(EvaluatorSettings {
                paths: 300,
                require_profit_ge_loss: false,
                return_window: 10,
                max_prob_sl: 0.6,
                ..Default::default()
            })
        }
        "paths2000" => v.settings = None,
        other => panic!("unknown variant {other}"),
    }
    v
}

fn eval_case(chain_name: &str, key: &str, var: &str) -> Value {
    let (p, t) = chain(chain_name);
    let template = &FULL_LIBRARY[key];
    let expiry = match &template.expiry_rule {
        Some(r) => pick_expiry(&p, Some(r)),
        None => p.nearest_expiry(),
    };
    let b = match build(template, &p, expiry, 1, None, "mid", &cfg()) {
        Ok(b) => b,
        Err(e) => return json!({"error": e, "stage": "build"}),
    };
    let v = variant(var, &p, &t);
    let o = EvalInputs {
        now: Some(t),
        holding: v.holding,
        settings: v.settings.as_ref(),
        hard: v.hard.as_ref(),
        regime: v.regime,
        sigma_forecast: v.sigma,
        events: &v.events,
        book: v.book.as_ref(),
        news: &v.news,
        fall_table: if v.fall { Some(fall_table()) } else { None },
        fall_rules: v.fall_rules.as_ref(),
        premium_model: v.premium.as_ref().map(|m| m as &dyn PremiumModel),
        ..Default::default()
    };
    match evaluate_entry(&b, &p, &v.bars, &cfg(), &o) {
        Ok(v) => v.summary(),
        Err(e) => json!({"error": e, "stage": "evaluate"}),
    }
}

fn compare_errors(name: &str, rust: &Value, py: &Value) {
    if py.get("error").is_some() {
        assert!(rust.get("error").is_some(), "{name}: Python raised {py}, Rust gave a verdict");
        assert_eq!(rust["stage"], py["stage"], "{name}");
        if py["stage"] == "build" {
            assert_eq!(rust["error"], py["error"], "{name}");
        }
    } else {
        assert!(rust.get("error").is_none(), "{name}: Rust failed with {rust}");
    }
}

#[test]
fn golden_evaluate_entry_over_the_library() {
    let _g = lock();
    let cases = inputs()["eval_cases"].as_array().unwrap();
    let golden_cases = golden()["eval_cases"].as_array().unwrap();
    assert_eq!(cases.len(), golden_cases.len());
    let mut worst: f64 = 0.0;
    for (c, py) in cases.iter().zip(golden_cases) {
        let (ch, key, var) = (c[0].as_str().unwrap(), c[1].as_str().unwrap(), c[2].as_str().unwrap());
        let name = format!("eval[{ch}|{key}|{var}]");
        let rust = eval_case(ch, key, var);
        if rust.get("error").is_some() || py.get("error").is_some() {
            compare_errors(&name, &rust, py);
            continue;
        }
        worst = worst.max(check(&name, &rust, py));
        same_key_order(&name, &rust, py);
    }
    println!("evaluate_entry: {} cases, max relative difference {worst:e}", cases.len());
}

#[test]
fn golden_evaluator_tests_and_helpers() {
    let _g = lock();
    let (p, t) = (priced(), now());
    let fast = EvaluatorSettings::with_paths(800);
    let bars = bars_eval();
    let daily = daily_bars();
    let lib = |k: &str| build(&FULL_LIBRARY[k], &p, None, 1, None, "mid", &cfg()).unwrap();
    let run = |k: &str, bars: &[Bar], o: EvalInputs| evaluate_entry(&lib(k), &p, bars, &cfg(), &o).unwrap().summary();
    let base = EvalInputs { now: Some(t), settings: Some(&fast), ..Default::default() };
    let g = &golden()["eval_tests"];
    check("strangle", &run("short_strangle", &bars, base), &g["strangle"]);
    check("long_call", &run("long_call", &bars, EvalInputs { holding: Some("intraday"), ..base }), &g["long_call"]);
    check("long_call_btst", &run("long_call", &bars, EvalInputs { holding: Some("btst"), ..base }), &g["long_call_btst"]);
    let g500 = EvaluatorSettings { paths: 500, method: "garch".into(), ..Default::default() };
    check("garch500", &run("short_strangle", &bars, EvalInputs { settings: Some(&g500), ..base }), &g["garch500"]);
    check("default_settings", &run("iron_condor", &bars, EvalInputs { now: Some(t), ..Default::default() }), &g["default_settings"]);
    let calm = EvalInputs { now: Some(t), regime: Some("calm"), ..Default::default() };
    check("news_plain", &run("iron_condor", &daily, calm), &g["news_plain"]);
    let quiet = [news(t, "Traders await data")];
    check("news_quiet", &run("iron_condor", &daily, EvalInputs { news: &quiet, ..calm }), &g["news_quiet"]);
    let loud = [news(t - minutes(20), "Shares plunge as oil shock hits")];
    check("news_loud", &run("iron_condor", &daily, EvalInputs { news: &loud, ..calm }), &g["news_loud"]);

    let mut hs = Map::new();
    for key in ["short_strangle", "long_call"] {
        for ch in chain_names().iter().filter(|c| c.as_str() != "lab") {
            let (pc, tc) = chain(ch);
            let b = build(&FULL_LIBRARY[key], &pc, None, 1, None, "mid", &cfg()).unwrap();
            for h in ["intraday", "btst", "swing"] {
                hs.insert(format!("{key}|{ch}|{h}"), json!(holding_sessions(&b, &tc, h, &cfg()).unwrap()));
            }
        }
    }
    check("holding_sessions", &Value::Object(hs), &g["holding_sessions"]);

    check("review_verdicts", &review_verdicts(&[(true, 100.0), (true, -50.0), (false, -200.0), (false, 30.0)]), &golden()["review_verdicts"]);
    check("review_verdicts_empty", &review_verdicts(&[]), &golden()["review_verdicts_empty"]);
    check("review_verdicts_one", &review_verdicts(&[(true, 0.0)]), &golden()["review_verdicts_one"]);
    let legs: Vec<Value> = inputs()["build_from_legs"].as_array().unwrap().clone();
    let b = build_from_legs(&legs, 75, "stored", "Stored trade", f64::NAN, f64::NAN).unwrap();
    check("build_from_legs", &b.to_dict(), &golden()["build_from_legs"]);
}

#[test]
fn golden_review_of_stored_simulator_trades() {
    let _g = lock();
    let c = cfg();
    let store = store::telemetry::TelemetryStore::open(Some(":memory:"), &c).unwrap();
    let r = &inputs()["review"];
    for key in r["frames"].as_array().unwrap() {
        store.save_frame(&frame_chain(key.as_str().unwrap()).frame, "intraday").unwrap();
    }
    let cols: Vec<&str> = r["columns"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
    for row in r["rows"].as_array().unwrap() {
        let vals: Vec<rusqlite::types::Value> = row
            .as_array()
            .unwrap()
            .iter()
            .map(|v| match v {
                Value::Null => rusqlite::types::Value::Null,
                Value::String(s) => rusqlite::types::Value::Text(s.clone()),
                Value::Number(n) if n.is_i64() => rusqlite::types::Value::Integer(n.as_i64().unwrap()),
                Value::Number(n) => rusqlite::types::Value::Real(n.as_f64().unwrap()),
                other => rusqlite::types::Value::Text(other.to_string()),
            })
            .collect();
        let sql = format!("INSERT INTO sim_trades ({}) VALUES ({})", cols.join(", "), vec!["?"; cols.len()].join(", "));
        store.conn().execute(&sql, rusqlite::params_from_iter(vals)).unwrap();
    }
    let bars = bars_from(&r["bars"]);
    let report = review_simulator_trades(&store, &bars, &c, Some(&EvaluatorSettings::with_paths(300)), None).unwrap();
    check("review", &report, &golden()["review"]);
    same_key_order("review", &report, &golden()["review"]);
}

// ------------------------------------------------------------------------------------------------
// Picker
// ------------------------------------------------------------------------------------------------

fn source_of(s: &str) -> &'static str {
    match s {
        "model" => "model",
        "rules" => "rules",
        _ => "given",
    }
}

fn situation_from(v: &Value) -> Situation {
    Situation {
        day: v["day"].as_str().unwrap().into(),
        spot: f(&v["spot"]),
        regime: v["regime"].as_str().unwrap().into(),
        regime_probability: f(&v["regime_probability"]),
        regime_source: source_of(v["regime_source"].as_str().unwrap()),
        trend: v["trend"].as_i64().unwrap(),
        trend_z: f(&v["trend_z"]),
        strong_trend: v["strong_trend"].as_bool().unwrap(),
        iv: f(&v["iv"]),
        forecast: f(&v["forecast"]),
        iv_gap: f(&v["iv_gap"]),
        iv_verdict: v["iv_verdict"].as_str().unwrap().into(),
        call_wall: f(&v["call_wall"]),
        put_wall: f(&v["put_wall"]),
        inside_range: v["inside_range"].as_bool().unwrap(),
        event: v["event"].as_str().map(str::to_string),
        sharp_fall: v["sharp_fall"].as_bool().unwrap(),
        iv_spiked: v["iv_spiked"].as_bool().unwrap(),
        notes: vec![],
        headline: v.get("headline").and_then(|h| h.as_str()).map(str::to_string),
    }
}

#[test]
fn golden_candidates_for_many_situations() {
    let sits = inputs()["situations"].as_array().unwrap();
    let g = golden()["candidates"].as_array().unwrap();
    for (i, (s, py)) in sits.iter().zip(g).enumerate() {
        let s = situation_from(s);
        let mut out = Map::new();
        for side in SIDES {
            let c: Vec<Value> = candidates_for(&s, side).unwrap().iter().map(|c| c.to_json()).collect();
            out.insert(side.to_string(), Value::Array(c));
        }
        let out = Value::Object(out);
        check(&format!("candidates[{i}]"), &out, py);
        same_key_order(&format!("candidates[{i}]"), &out, py);
    }
    let s = situation_from(&inputs()["situations"][0]);
    assert_eq!(err_json(candidates_for(&s, "both").unwrap_err()), golden()["candidates_error"]);
}

fn flag_bars() -> Vec<Bar> {
    bars_from(&inputs()["flag_bars"])
}

#[test]
fn golden_situations_picks_and_views() {
    let _g = lock();
    let c = cfg();
    let daily = daily_bars();
    let flag = flag_bars();
    let eval_bars = bars_eval();
    let baseline = PickerRules { forecaster: "baseline".into(), ..Default::default() };
    let stressed = GivenRegime::Name("stressed".into());
    let call = GivenRegime::Call { regime: "trending".into(), probability: 0.7 };
    for ch in chain_names().iter().filter(|c| c.as_str() != "lab") {
        let (p, t) = chain(ch);
        let ev = [
            event(t.date_naive() + Duration::days(1), "rbi", "Policy", 3, "10:00"),
            event(t.date_naive(), "global", "GDP", 3, "17:30"),
        ];
        let surge = [news(t - minutes(20), "Stocks surge after unexpected policy rate cut")];
        for v in ["plain", "short30", "short8", "given", "call", "flag", "events", "news", "forecast", "eval_bars"] {
            let base = PickInputs { now: Some(t), ..Default::default() };
            let (bars, o): (&[Bar], PickInputs) = match v {
                "plain" => (&daily, base),
                "short30" => (&daily[..30], base),
                "short8" => (&daily[..8], base),
                "given" => (&daily, PickInputs { regime: Some(&stressed), ..base }),
                "call" => (&daily, PickInputs { regime: Some(&call), ..base }),
                "flag" => (&flag, PickInputs { rules: Some(&baseline), ..base }),
                "events" => (&daily, PickInputs { events: &ev, ..base }),
                "news" => (&daily, PickInputs { news: &surge, ..base }),
                "forecast" => (&daily, PickInputs { forecast: Some(0.08), ..base }),
                _ => (&eval_bars, base),
            };
            let name = format!("{ch}|{v}");
            let s = situation(&p, bars, &c, &o).to_json();
            check(&format!("situation[{name}]"), &s, &golden()["situations"][&name]);
            same_key_order(&name, &s, &golden()["situations"][&name]);
        }
    }

    // pick and the evaluator ranking
    let calm = GivenRegime::Name("calm".into());
    let trending = GivenRegime::Name("trending".into());
    let gp = &golden()["picks"];
    for ch in ["frame", "p0", "high", "fri"] {
        let (p, t) = chain(ch);
        for side in SIDES {
            let o = PickInputs { now: Some(t), regime: Some(&calm), forecast: Some(0.08), ..Default::default() };
            let base = pick(&p, &daily, side, &c, &o).unwrap();
            check(&format!("{ch}|{side}|pick"), &base.to_dict(), &gp[format!("{ch}|{side}|pick")]);
            let ranked = rank_with_evaluator(base, &p, &daily, Some(t), "intraday", &c, None, &[], None, 3);
            check(&format!("{ch}|{side}|rank3"), &ranked.to_dict(), &gp[format!("{ch}|{side}|rank3")]);
            let surge = [news(t - minutes(20), "Stocks surge after unexpected policy rate cut")];
            let o = PickInputs { now: Some(t), regime: Some(&calm), forecast: Some(0.1), news: &surge, ..Default::default() };
            check(&format!("{ch}|{side}|news"), &pick(&p, &daily, side, &c, &o).unwrap().to_dict(), &gp[format!("{ch}|{side}|news")]);
        }
        let o = PickInputs { now: Some(t), regime: Some(&trending), forecast: Some(0.2), ..Default::default() };
        let b = pick(&p, &eval_bars, "buying", &c, &o).unwrap();
        let book = Book { realized_today: -10000.0, ..Default::default() };
        let ranked = rank_with_evaluator(b, &p, &eval_bars, Some(t), "btst", &c, None, &[], Some(&book), 4);
        let key = format!("{ch}|buying|rank_btst");
        check(&key, &ranked.to_dict(), &gp[&key]);
        same_key_order(&key, &ranked.to_dict(), &gp[&key]);
    }

    // the desk's panel
    let gv = &golden()["pick_views"];
    let margin = Book { open_margin: 100000.0, ..Default::default() };
    for ch in chain_names().iter().filter(|c| c.as_str() != "lab") {
        let (p, t) = chain(ch);
        for side in SIDES {
            let v = pick_view(&p, &daily, side, Some(t), &[], false, &c, None, &[]).unwrap().unwrap();
            let key = format!("{ch}|{side}|plain");
            check(&key, &v, &gv[&key]);
            same_key_order(&key, &v, &gv[&key]);
            if ["frame", "late", "fri"].contains(&ch.as_str()) {
                let v = pick_view(&p, &daily, side, Some(t), &[], true, &c, Some(&margin), &[]).unwrap().unwrap();
                let key = format!("{ch}|{side}|evaluated");
                check(&key, &v, &gv[&key]);
                same_key_order(&key, &v, &gv[&key]);
            }
        }
    }
    let (p, t) = (priced(), now());
    assert_eq!(pick_view(&p, &daily[..5], "selling", Some(t), &[], false, &c, None, &[]).unwrap(), None);
    assert!(gv["frame|selling|short"].is_null());
    let surge = [news(t - minutes(20), "Stocks surge after unexpected policy rate cut")];
    let ev = [event(t.date_naive(), "rbi", "Policy", 3, "14:00")];
    let v = pick_view(&p, &eval_bars, "selling", Some(t), &ev, false, &c, None, &surge).unwrap().unwrap();
    check("frame|selling|eval_bars", &v, &gv["frame|selling|eval_bars"]);
}

// ------------------------------------------------------------------------------------------------
// Overnight
// ------------------------------------------------------------------------------------------------

fn rules_from(v: &Value) -> OvernightRules {
    let mut r = OvernightRules::default();
    for (k, x) in v.as_object().unwrap() {
        match k.as_str() {
            "no_naked_hold_into_event" => r.no_naked_hold_into_event = x.as_bool().unwrap(),
            "tail_sl_multiple" => r.tail_sl_multiple = f(x),
            "max_through_sl" => r.max_through_sl = f(x),
            "tail_q" => r.tail_q = f(x),
            other => panic!("rule {other}"),
        }
    }
    r.validate().unwrap()
}

fn night_event(name: &str) -> Event {
    let all: Vec<Event> = inputs()["night_events"].as_array().unwrap().iter().map(event_from).collect();
    all.into_iter().find(|e| e.title == if name == "policy" { "Policy" } else { "CPI" }).unwrap()
}

#[test]
fn golden_overnight_decisions() {
    let _g = lock();
    let c = cfg();
    let cases = inputs()["night_cases"].as_array().unwrap();
    let g = golden()["night"].as_array().unwrap();
    let eval_bars = bars_eval();
    let mut worst: f64 = 0.0;
    for (i, (case, py)) in cases.iter().zip(g).enumerate() {
        let (pos_key, ch, model, o) = (case[0].as_str().unwrap(), case[1].as_str().unwrap(), case[2].as_str().unwrap(), &case[3]);
        let pos = position(pos_key);
        let (p, t) = chain(ch);
        let gm = gap_model(model);
        let events: Vec<Event> = o.get("events").map(|e| e.as_array().unwrap().iter().map(|x| night_event(x.as_str().unwrap())).collect()).unwrap_or_default();
        let rules = o.get("rules").map(rules_from);
        let today = o.get("today").map(|k| bar_from(&inputs()["night_bars"][k.as_str().unwrap()]));
        let cues = o.get("cues").map(|v| Cue { gift_nifty: v.get("gift_nifty").and_then(Value::as_f64), us_close: v.get("us_close").and_then(Value::as_f64) });
        let book = o.get("book").map(|b| Book { open_margin: f(&b["open_margin"]), ..Default::default() });
        let holidays: Option<Holidays> = o.get("holidays").map(|h| h.as_array().unwrap().iter().map(|d| day(d.as_str().unwrap())).collect());
        let bars: &[Bar] = if o.get("bars").is_some() { &eval_bars } else { &[] };
        let inp = NightInputs {
            today: today.as_ref(),
            events: &events,
            holidays: holidays.as_ref(),
            cues: cues.as_ref(),
            regime: o.get("regime").and_then(Value::as_str),
            rules: rules.as_ref(),
            book: book.as_ref(),
            capital: o.get("capital").and_then(Value::as_f64),
            news_alert: o.get("news_alert").and_then(Value::as_str),
            ..Default::default()
        };
        let rust = match overnight_decision(&pos, &p, &t, &gm, bars, &c, &inp) {
            Ok(d) => d.summary(),
            Err(e) => err_json(e),
        };
        let name = format!("night[{i}:{pos_key}|{ch}|{model}]");
        worst = worst.max(check(&name, &rust, py));
        same_key_order(&name, &rust, py);
    }
    println!("overnight_decision: max relative difference {worst:e}");

    let p_dec = priced_at(&decision_time(), 24000.0);
    let mut legs = Map::new();
    for k in ["strangle", "condor", "straddle", "bull_put", "single", "carry_btst"] {
        for s in [1, 2, 4] {
            let v = match protective_legs(&position(k), &p_dec, s) {
                Ok(l) => Value::Array(l.iter().map(Leg::to_dict).collect()),
                Err(e) => err_json(e),
            };
            legs.insert(format!("{k}|{s}"), v);
        }
    }
    check("protective_legs", &Value::Object(legs), &golden()["protective_legs"]);

    let mut opens = Map::new();
    for t in ["2026-11-30T15:10:00+05:30", "2026-12-04T15:10:00+05:30", "2026-12-04T08:00:00+05:30", "2026-12-05T11:00:00+05:30",
              "2026-12-24T16:00:00+05:30"] {
        for h in ["", "2026-12-07", "2026-12-25,2026-12-28"] {
            let hol: Holidays = h.split(',').filter(|x| !x.is_empty()).map(day).collect();
            opens.insert(format!("{t}|{h}"), json!(dcore::clock::dt_iso(&next_open(&dt(t), &c, &hol))));
        }
    }
    check("next_open", &Value::Object(opens), &golden()["next_open"]);

    let errs: Vec<Value> = [
        OvernightRules { tail_q: 0.7, ..Default::default() },
        OvernightRules { book_fraction: 1.0, ..Default::default() },
        OvernightRules { book_fraction: 0.0, ..Default::default() },
        OvernightRules { tail_q: 0.0, ..Default::default() },
    ]
    .into_iter()
    .map(|r| match r.validate() {
        Ok(_) => Value::Null,
        Err(e) => err_json(e),
    })
    .collect();
    check("rules_errors", &Value::Array(errs), &golden()["rules_errors"]);

    let strangle = position("strangle");
    let dv = overnight_change(&strangle.build.legs, &[1, 1], 75, &p_dec, &decision_time(), &[-0.02, -0.005, 0.0, 0.004, 0.015], 0.75,
                              &[0.01, 0.0, -0.005, 0.0, 0.002], &c);
    check("overnight_change", &json!(dv), &golden()["overnight_change"]);
}

#[test]
fn golden_overnight_plans_applied_and_the_planner() {
    let _g = lock();
    let c = cfg();
    let p_dec = priced_at(&decision_time(), 24000.0);
    let now = decision_time();
    let mut sim = RecSim::new(["strangle", "carry_btst", "condor"].iter().map(|k| position(k)).collect());
    let rules = OvernightRules { tail_sl_multiple: 50.0, max_through_sl: 0.2, ..Default::default() };
    let d = overnight_decision(&position("strangle"), &p_dec, &now, &gap_model("large_stressed"), &[], &c,
                               &NightInputs { regime: Some("stressed"), rules: Some(&rules), ..Default::default() })
        .unwrap();
    check("apply_base", &d.summary(), &golden()["apply_base"]);
    let mut hedged = d.clone();
    hedged.action = "hedge";
    hedged.hedge = protective_legs(&position("strangle"), &p_dec, 4).unwrap();
    let with = |action: &'static str| {
        let mut x = d.clone();
        x.action = action;
        x
    };
    let mut no_legs = hedged.clone();
    no_legs.hedge = vec![];
    let mut book_part = with("book_part");
    book_part.trade_id = position("carry_btst").trade_id;
    book_part.side = "buying".into();
    book_part.book_fraction = 0.5;
    let mut nope = with("exit");
    nope.trade_id = "nope".into();
    let mut hold = with("hold");
    hold.trade_id = position("condor").trade_id;
    hold.reasons = vec!["a".into(), "b".into()];
    for dd in [hedged, with("exit"), with("none"), no_legs, book_part, nope, hold] {
        apply_decision(&mut sim, &dd, &p_dec, &now);
    }
    check("apply_calls", &Value::Array(sim.calls.clone()), &golden()["apply_calls"]);

    let daily = daily_bars();
    let mut cues = HashMap::new();
    cues.insert("2025-06-10".to_string(), Cue { gift_nifty: Some(24100.0), us_close: None });
    let mut planner = OvernightPlanner::new(None, &c, cues, None);
    let mut psim = RecSim::new(["strangle", "condor", "carry_btst", "carry_put"].iter().map(|k| position(k)).collect());
    let policy = night_event("policy");
    let book = Book { open_margin: 100000.0, ..Default::default() };
    let mut plans = vec![];
    for n in [20usize, 35, 59, 60, 61, 80, 100, 101, 120, 140, 159] {
        let today = daily.get(n);
        let events: Vec<Event> = if n % 2 == 1 { vec![policy.clone()] } else { vec![] };
        let made = planner.decide_and_apply(&mut psim, &p_dec, &now, &daily[..n], today, &events, None, Some(&book), None).unwrap();
        plans.push(json!({"n": n, "decisions": made.iter().map(|x| x.summary()).collect::<Vec<_>>()}));
    }
    check("planner", &Value::Array(plans), &golden()["planner"]);
    check("planner_calls", &Value::Array(psim.calls), &golden()["planner_calls"]);
    let regimes = |bars: &[Bar]| -> Value {
        let m: Map<String, Value> = OvernightPlanner::new(None, &c, HashMap::new(), None)
            .regimes(bars)
            .into_iter()
            .map(|(d, r)| (d, json!(r)))
            .collect();
        Value::Object(m)
    };
    check("planner_regimes", &regimes(&daily[..100]), &golden()["planner_regimes"]);
    check("planner_regimes_short", &regimes(&daily[..40]), &golden()["planner_regimes_short"]);
}

// ------------------------------------------------------------------------------------------------
// Models view
// ------------------------------------------------------------------------------------------------

fn market_of(name: &str) -> Value {
    let m = &inputs()["markets"][name];
    let hb = dcore::trained::history_bars();
    let bars = &hb[..m["bars"].as_u64().unwrap() as usize];
    let c = cfg();
    let t = match m["now"].as_str() {
        Some(s) => dt(s),
        None => combine(day(&bars[bars.len() - 1].day), NaiveTime::from_hms_opt(16, 0, 0).unwrap(), &c),
    };
    let events = if m.get("events").and_then(Value::as_bool).unwrap_or(false) { dcore::trained::history_events() } else { vec![] };
    let holidays: Holidays = m.get("holidays").map(|h| h.as_array().unwrap().iter().map(|d| day(d.as_str().unwrap())).collect()).unwrap_or_default();
    market_now(
        bars,
        m["spot"].as_f64().unwrap_or(f64::NAN),
        f(&m["vix"]),
        &t,
        &events,
        m.get("iv").and_then(Value::as_f64),
        m.get("expiry").and_then(Value::as_str).map(day),
        &c,
        &holidays,
        m.get("calibrated").and_then(Value::as_bool).unwrap_or(true),
    )
}

#[test]
fn golden_models_view() {
    let _g = lock();
    dcore::calibration::reset();
    let cards = Value::Array(model_cards());
    check("model_cards", &cards, &golden()["model_cards"]);
    same_key_order("model_cards", &cards, &golden()["model_cards"]);
    let rm = json!([runtime_map(None), runtime_map(Some("watching 1 position(s)"))]);
    check("runtime_map", &rm, &golden()["runtime_map"]);
    same_key_order("runtime_map", &rm, &golden()["runtime_map"]);
    let mut worst: f64 = 0.0;
    for name in inputs()["markets"].as_object().unwrap().keys() {
        let m = market_of(name);
        let py = &golden()["market_now"][name];
        worst = worst.max(check(&format!("market_now[{name}]"), &m, py));
        same_key_order(&format!("market_now[{name}]"), &m, py);
    }
    let mut d = Map::new();
    d.insert("nights".into(), json!(120));
    dcore::calibration::set_scale("gap", Some(1.4), d);
    let mut d = Map::new();
    d.insert("falls".into(), json!(40));
    dcore::calibration::set_scale("fall", Some(1.25), d);
    let scaled = market_of("fall");
    dcore::calibration::reset();
    worst = worst.max(check("market_now_scaled", &scaled, &golden()["market_now_scaled"]));
    println!("market_now: max relative difference {worst:e}");

    // Position insights, on Python's own market views.
    let (lab_chain, _) = chain("lab");
    let c = cfg();
    for mk in ["after_close", "during", "iv", "fall", "raw", "short"] {
        let market = &golden()["market_now"][mk];
        let t = dt(inputs()["markets"][mk]["now"].as_str().unwrap());
        for (sk, spot) in [("lab", lab_chain.frame.spot), ("none", f64::NAN)] {
            let lab = Lab::from_inputs(spot);
            let out = Value::Array(position_insights(&lab, market, &t, &c));
            let key = format!("{mk}|{sk}");
            check(&format!("position_insights[{key}]"), &out, &golden()["position_insights"][&key]);
            same_key_order(&key, &out, &golden()["position_insights"][&key]);
        }
    }
}

// ------------------------------------------------------------------------------------------------
// Track record
// ------------------------------------------------------------------------------------------------

fn seeded_store() -> store::telemetry::TelemetryStore {
    let st = store::telemetry::TelemetryStore::open(Some(":memory:"), &cfg()).unwrap();
    store::trained_seed::seed_daily_bars(&st).unwrap();
    store::trained_seed::seed_events_and_cues(&st).unwrap();
    st
}

fn store_bars(st: &store::telemetry::TelemetryStore) -> Vec<Bar> {
    st.daily_bars(None, None).unwrap().iter().map(decide::evaluator::bar_of).collect()
}

#[test]
fn golden_track_record_replay() {
    let _g = lock();
    dcore::calibration::reset();
    let c = cfg();
    assert_eq!(json!(tr::models_signature()), golden()["models_signature"]);
    assert_eq!(json!(tr::training_cutoff()), golden()["training_cutoff"]);
    let st = seeded_store();
    let n1 = tr::replay(&st, &c, 3, 0.0, None, None).unwrap();
    let n2 = tr::replay(&st, &c, 3, 0.0, None, None).unwrap();
    let rows3 = tr::load(&st.conn()).unwrap();
    let bars = store_bars(&st);
    let card3 = tr::scorecard(&rows3, &bars, tr::training_cutoff().as_deref());
    let n3 = tr::replay_as(&st, &c, 2, 0.0, None, None, "retrained").unwrap();
    let rows2 = tr::load(&st.conn()).unwrap();
    let out = json!({"written": [n1, n2, n3], "rows3": rows3, "rows2": rows2, "card3": card3});
    check("replay", &out, &golden()["replay"]);
    same_key_order("replay", &out, &golden()["replay"]);

    let hb = dcore::trained::history_bars();
    let events = dcore::trained::history_events();
    let mut fac = Map::new();
    for k in [hb.len() - 1, hb.len() - 2, hb.len() - 30, 59, 400] {
        let (p, made) = tr::forecast_after_close(&hb[..k], &c, &events, &Holidays::new());
        fac.insert(k.to_string(), json!({"payload": p, "made_at": made}));
    }
    check("forecast_after_close", &Value::Object(fac.clone()), &golden()["forecast_after_close"]);
    same_key_order("forecast_after_close", &Value::Object(fac), &golden()["forecast_after_close"]);
}

#[test]
fn golden_track_record_scoring() {
    let _g = lock();
    dcore::calibration::reset();
    let st = seeded_store();
    let bars = store_bars(&st);
    let rows: Vec<Value> = inputs()["track_rows"].as_array().unwrap().clone();
    let scored = tr::score_rows(&rows, &bars);
    check("score_rows", &Value::Array(scored.clone()), &golden()["score_rows"]);
    same_key_order("score_rows", &Value::Array(scored.clone()), &golden()["score_rows"]);
    let mut wf = tr::score_rows(&rows, &bars);
    let cal = tr::walk_forward(&mut wf);
    let out = json!({"calibration": cal, "scored": wf});
    check("walk_forward", &out, &golden()["walk_forward"]);
    same_key_order("walk_forward", &out, &golden()["walk_forward"]);
    let s = tr::summarize(&tr::score_rows(&rows, &bars));
    check("summarize", &s, &golden()["summarize"]);
    same_key_order("summarize", &s, &golden()["summarize"]);
    let cut = tr::training_cutoff();
    let mid = rows[80]["day"].as_str().unwrap().to_string();
    for cutoff in [cut.clone(), Some(mid), None] {
        let key = cutoff.clone().unwrap_or_else(|| "none".into());
        let card = tr::scorecard(&rows, &bars, cutoff.as_deref());
        check(&format!("scorecard[{key}]"), &card, &golden()["scorecards"][&key]);
        same_key_order(&key, &card, &golden()["scorecards"][&key]);
    }

    let t = &inputs()["test_rows"];
    let tb = bars_from(&t["bars"]);
    let trows: Vec<Value> = t["rows"].as_array().unwrap().clone();
    let out = json!({"scored": tr::score_rows(&trows, &tb), "summary": tr::summarize(&tr::score_rows(&trows, &tb)),
                     "card": tr::scorecard(&trows, &tb, Some("2026-01-01"))});
    check("test_rows", &out, &golden()["test_rows"]);
    same_key_order("test_rows", &out, &golden()["test_rows"]);
    let mut wf10: Vec<Value> = (1..=10)
        .map(|d| json!({"day": format!("2026-01-{d:02}"), "source": "replay",
                        "gap": {"actual": 0.9, "r90": 1.5, "r50": 3.0, "in90": false, "in50": false}}))
        .collect();
    let cal = tr::walk_forward_with(&mut wf10, 5, tr::FALL_MIN);
    check("walk_forward_10", &json!({"calibration": cal, "scored": wf10}), &golden()["walk_forward_10"]);

    let mut payloads = Map::new();
    for k in ["after_close", "fall", "short", "iv"] {
        payloads.insert(k.into(), tr::forecast_payload(&golden()["market_now"][k]).unwrap_or(Value::Null));
    }
    check("payloads", &Value::Object(payloads), &golden()["payloads"]);
}
