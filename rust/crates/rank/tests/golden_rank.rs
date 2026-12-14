//! Golden comparison with Python (python/golden/gen_rank.py -> rust/golden/data/rank.json).
mod common;

use common::*;
use dcore::config::Settings;
use quant::pricing::price_chain;
use rank::desk::{self, CarryContext, DeskOptions, EvaluationContext, PickContext};
use rank::ranker::TodayBar;
use rank::suggest::{suggest, RankerChoice, SuggestOptions};
use serde_json::{json, Value};

fn now() -> dcore::clock::Dt {
    dt(inputs()["now"].as_str().unwrap())
}

#[test]
fn desk_view_conftest_chain() {
    let fa = frame("A");
    let v = desk::desk_view(&fa, &cfg(), &DeskOptions { now: Some(now()), ..Default::default() }).unwrap();
    check("desk.A", &v, &golden()["desk"]["A"]);
}

fn desk_b() -> Value {
    let i = &inputs()["B"];
    let nowb = dt(i["now"].as_str().unwrap());
    let bars = real_bars(i["bars_before"].as_str().unwrap());
    let (prev, fb) = (frame("B0"), frame("B1"));
    let today_bar = quant::util::Bar { day: "2026-12-01".into(), open: fb.spot, high: fb.spot * 1.002, low: fb.spot * 0.997,
                                       close: fb.spot, vix_close: None, source: String::new() };
    let today = TodayBar { open: Some(fb.spot), high: Some(fb.spot * 1.002), low: Some(fb.spot * 0.997) };
    let carry = CarryContext::new(&bars, Some(&today_bar));
    let eval = EvaluationContext { key: Some("iron_condor"), bars: &bars, ..Default::default() };
    let pick = PickContext { bars: &bars, suggest: true, today: Some(&today), ..Default::default() };
    let o = DeskOptions {
        prev: Some(&prev),
        now: Some(nowb),
        volatility_bars: Some(&bars),
        carry_context: Some(&carry),
        evaluation_context: Some(&eval),
        pick_context: Some(&pick),
        ..Default::default()
    };
    desk::desk_view(&fb, &cfg(), &o).unwrap()
}

#[test]
fn desk_view_history_carry_evaluation_suggestions() {
    let first = desk_b();
    check("desk.B", &first, &golden()["desk"]["B"]);
    // the cached second call answers the same
    check("desk.B again", &desk_b(), &golden()["desk"]["B"]);
}

fn cfg_c() -> Settings {
    desk::settings_with(&cfg(), Some(&inputs()["C"]["settings"])).unwrap()
}

#[test]
fn desk_view_settings_templates_custom_second_expiry() {
    let i = &inputs()["C"];
    let cfg = cfg_c();
    let nowc = dt(i["now"].as_str().unwrap());
    let templates = desk::parse_template_overrides(Some(&i["templates"])).unwrap();
    let events = events_from(&i["events"]);
    let bars = stored_bars("syn300");
    let today = bar_from(&i["today_bar"]);
    let (prev, fc) = (frame("C0"), frame("C1"));
    let mut carry = CarryContext::new(&bars, Some(&today));
    carry.sessions = json!(2);
    let eval = EvaluationContext { key: Some("long_straddle"), holding: Some("btst"), bars: &bars, paths: Some(300),
                                   ..Default::default() };
    let pick = PickContext { bars: &bars, rank: true, suggest: true, ..Default::default() };
    let o = DeskOptions {
        prev: Some(&prev),
        now: Some(nowc),
        templates: Some(&templates),
        custom: Some(&i["custom"]),
        after_days: json!(2),
        volatility_bars: Some(&bars),
        edge_window_days: json!(3),
        events: &events,
        carry_context: Some(&carry),
        evaluation_context: Some(&eval),
        pick_context: Some(&pick),
        chain_expiry: Some(day(i["chain_expiry"].as_str().unwrap())),
        ..Default::default()
    };
    let v = desk::desk_view(&fc, &cfg, &o).unwrap();
    check("desk.C", &v, &golden()["desk"]["C"]);
}

#[test]
fn desk_view_late_session_news_custom_evaluation() {
    let i = &inputs()["D"];
    let nowd = dt(i["now"].as_str().unwrap());
    let news = news_from(&i["news"]);
    let events = events_from(&i["events"]);
    let bars = stored_bars("syn300");
    let bars = &bars[bars.len() - 40..];
    let fd = frame("D");
    let eval = EvaluationContext { key: Some("custom"), bars, news: &news, paths: Some(200), ..Default::default() };
    let pick = PickContext { bars, news: &news, suggest: true, ..Default::default() };
    let o = DeskOptions {
        now: Some(nowd),
        custom: Some(&i["custom"]),
        strikes_each_side: 6,
        after_days: json!(0),
        events: &events,
        volatility_bars: Some(bars),
        evaluation_context: Some(&eval),
        pick_context: Some(&pick),
        ..Default::default()
    };
    let v = desk::desk_view(&fd, &cfg(), &o).unwrap();
    check("desk.D", &v, &golden()["desk"]["D"]);
}

#[test]
fn desk_evaluation_errors() {
    let bars = stored_bars("syn300");
    let b40 = &bars[bars.len() - 40..];
    let fa = frame("A");
    for (name, key, bars) in [("unknown", "nope", b40), ("custom_empty", "custom", b40), ("short", "iron_condor", &b40[..5])] {
        let eval = EvaluationContext { key: Some(key), bars, ..Default::default() };
        let v = desk::desk_view(&fa, &cfg(), &DeskOptions { now: Some(now()), evaluation_context: Some(&eval), ..Default::default() })
            .unwrap();
        check(name, &v["evaluation"], &golden()["desk_evaluation_errors"][name]);
    }
}

#[test]
fn news_panel() {
    let i = &inputs()["D"];
    let nowd = dt(i["now"].as_str().unwrap());
    let news = news_from(&i["news"]);
    let ed = events_from(&i["events"]);
    let mut both = events_from(&inputs()["C"]["events"]);
    both.extend(ed.iter().cloned());
    let g = &golden()["news_view"];
    check("plain", &desk::news_view(&news, &ed, &nowd, &cfg(), None, 20), &g["plain"]);
    check("limit1", &desk::news_view(&news, &both, &(nowd + chrono::Duration::hours(1)), &cfg(), None, 1), &g["limit1"]);
    check("empty", &desk::news_view(&[], &[], &nowd, &cfg(), None, 20), &g["empty"]);
}

#[test]
fn settings_and_template_parsing() {
    for (name, raw) in inputs()["settings_cases"].as_object().unwrap() {
        let raw = if raw.is_null() { None } else { Some(raw) };
        let got = match desk::settings_with(&cfg(), raw) {
            Ok(s) => desk::settings_json(&s),
            Err(e) => json!({"error": e}),
        };
        check(name, &got, &golden()["settings_with"][name]);
    }
    for (name, raw) in inputs()["template_cases"].as_object().unwrap() {
        let got = match desk::parse_template_overrides(Some(raw)) {
            Ok(t) => Value::Object(
                t.iter().map(|(k, (t, u))| (k.clone(), json!([strat::strategies::template_to_dict(t), u]))).collect(),
            ),
            Err(e) => json!({"error": e}),
        };
        check(name, &got, &golden()["templates"][name]);
    }
    let fa = frame("A");
    let pa = price_chain(&fa, &cfg(), Some(now()), "black-76").unwrap();
    for (name, spec) in inputs()["custom_cases"].as_object().unwrap() {
        let got = match desk::custom_build(spec, &pa, pa.nearest_expiry().unwrap(), &cfg()) {
            Ok(b) => json!({"legs": b.legs.len()}),
            Err(e) => json!({"error": e}),
        };
        check(name, &got, &golden()["custom_build"][name]);
    }
}

#[test]
fn suggestions_on_seeded_chains() {
    let syn = stored_bars("syn300");
    for case in inputs()["suggest_cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let when = dt(case["now"].as_str().unwrap());
        let bars = if case["bars"] == "real" { real_bars(&when.date_naive().to_string()) } else { syn.clone() };
        let f = frame(name);
        let p = price_chain(&f, &cfg(), Some(when), "black-76").unwrap();
        let today = TodayBar { open: Some(f.spot * 0.998), high: Some(f.spot * 1.003), low: Some(f.spot * 0.995) };
        let v = desk::suggest_view(&p, &bars, &[], &cfg(), None, None, &[], Some(&today));
        check(name, &v, &golden()["suggest"][name]);
        let o = SuggestOptions { now: Some(when), ranker: RankerChoice::Off, top: 4, evaluate: 6, paths: 200, ..Default::default() };
        let off = suggest(&p, &bars, &cfg(), &o).unwrap();
        check(&format!("{name}_off"), &off, &golden()["suggest"][&format!("{name}_off")]);
    }
    let c = &inputs()["suggest_cases"][1];
    let when = dt(c["now"].as_str().unwrap());
    let cfg = cfg_c();
    let p0 = price_chain(&frame(c["name"].as_str().unwrap()), &cfg, Some(when), "black-76").unwrap();
    let templates = desk::parse_template_overrides(Some(&inputs()["C"]["templates"])).unwrap();
    let events = events_from(&inputs()["C"]["events"]);
    let news = news_from(&inputs()["D"]["news"]);
    let v = desk::suggest_view(&p0, &real_bars(&when.date_naive().to_string()), &events, &cfg, Some(&templates), None, &news, None);
    check("settings_templates", &v, &golden()["suggest"]["settings_templates"]);
    let v = desk::suggest_view(&p0, &syn[..5], &[], &dcore::config::Settings::default(), None, None, &[], None);
    check("short_history", &v, &golden()["suggest"]["short_history"]);
}
