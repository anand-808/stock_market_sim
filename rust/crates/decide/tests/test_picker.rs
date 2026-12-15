//! Port of tests/test_picker.py (step 12) and the picker part of test_news.py. `picker_builder` and the
//! backtests over synthetic regime worlds (`regime_replays`) need the harness of a later crate.
mod common;

use common::*;
use decide::picker::{
    candidates_for, pick, pick_view, rank_with_evaluator, situation, Candidate, GivenRegime, PickInputs, PickerRules, Situation,
    NO_TRADE, SIDES,
};
use quant::util::Bar;
use std::collections::{HashMap, HashSet};
use strat::strategies::FULL_LIBRARY;

const UP: [&str; 2] = ["bull_put_spread", "long_call"];
const DOWN: [&str; 2] = ["bear_call_spread", "long_put"];
const DEFINED_OR_NOTHING: [&str; 3] = [NO_TRADE, "iron_condor", "iron_butterfly"];

fn sit() -> Situation {
    Situation {
        day: "2026-11-30".into(),
        spot: 24000.0,
        regime: "calm".into(),
        regime_probability: 0.9,
        regime_source: "given",
        trend: 0,
        trend_z: 0.2,
        strong_trend: false,
        iv: 0.14,
        forecast: 0.11,
        iv_gap: 0.03,
        iv_verdict: "rich".into(),
        call_wall: 24300.0,
        put_wall: 23700.0,
        inside_range: true,
        event: None,
        sharp_fall: false,
        iv_spiked: false,
        notes: vec![],
        headline: None,
    }
}

fn with(f: impl FnOnce(&mut Situation)) -> Situation {
    let mut s = sit();
    f(&mut s);
    s
}

fn cands(s: &Situation, side: &str) -> Vec<Candidate> {
    candidates_for(s, side).unwrap()
}

fn top(s: &Situation, side: &str) -> String {
    cands(s, side)[0].key.clone()
}

fn keys(s: &Situation, side: &str, n: usize) -> Vec<String> {
    cands(s, side).into_iter().take(n).map(|c| c.key).collect()
}

fn set(v: &[String]) -> HashSet<&str> {
    v.iter().map(String::as_str).collect()
}

// ---- selling rules ------------------------------------------------------------------------------

#[test]
fn selling_high_iv_sideways_suggests_strangle_or_iron_condor() {
    assert_eq!(set(&keys(&sit(), "selling", 2)), HashSet::from(["short_strangle", "iron_condor"]));
}

#[test]
fn selling_trend_suggests_rule_set_in_trend_direction() {
    let up = with(|s| {
        s.regime = "trending".into();
        s.trend = 1;
        s.trend_z = 1.6;
    });
    let down = with(|s| {
        s.regime = "trending".into();
        s.trend = -1;
        s.trend_z = -1.6;
    });
    assert_eq!(top(&up, "selling"), "bull_put_spread");
    assert_eq!(top(&down, "selling"), "bear_call_spread");
    let strong = with(|s| {
        s.trend = 1;
        s.trend_z = 2.4;
        s.strong_trend = true;
    });
    assert_eq!(top(&strong, "selling"), "bull_put_spread");
    let mild = with(|s| {
        s.trend = 1;
        s.trend_z = 1.2;
    });
    assert!(["short_strangle", "iron_condor"].contains(&top(&mild, "selling").as_str()));
}

#[test]
fn selling_stressed_suggests_defined_risk_or_no_trade() {
    let stressed = with(|s| s.regime = "stressed".into());
    assert!(DEFINED_OR_NOTHING.contains(&top(&stressed, "selling").as_str()));
    let cheap = with(|s| {
        s.regime = "stressed".into();
        s.iv_verdict = "cheap".into();
        s.iv_gap = -0.05;
    });
    assert_eq!(top(&cheap, "selling"), NO_TRADE);
    for c in cands(&stressed, "selling") {
        assert!(c.key == NO_TRADE || c.defined_risk);
    }
}

#[test]
fn selling_cheap_iv_and_events_push_towards_no_trade() {
    let cheap = with(|s| {
        s.iv_verdict = "cheap".into();
        s.iv_gap = -0.03;
    });
    assert_eq!(top(&cheap, "selling"), NO_TRADE);
    let before = cands(&with(|s| s.event = Some("Policy".into())), "selling");
    assert!(DEFINED_OR_NOTHING.contains(&before[0].key.as_str()));
    let open_risk: HashMap<String, f64> = before.iter().filter(|c| !c.defined_risk).map(|c| (c.key.clone(), c.score)).collect();
    let calm: HashMap<String, f64> = cands(&sit(), "selling").into_iter().map(|c| (c.key, c.score)).collect();
    assert!(open_risk.iter().all(|(k, v)| *v < calm[k]));
}

#[test]
fn chain_levels_change_the_scores() {
    let inside: HashMap<String, f64> = cands(&sit(), "selling").into_iter().map(|c| (c.key, c.score)).collect();
    let out_s = with(|s| {
        s.inside_range = false;
        s.spot = 24400.0;
    });
    let outside: HashMap<String, f64> = cands(&out_s, "selling").into_iter().map(|c| (c.key, c.score)).collect();
    assert!(outside["short_strangle"] < inside["short_strangle"]);
}

// ---- buying rules -------------------------------------------------------------------------------

#[test]
fn buying_clear_trend_with_fair_iv_suggests_futures_in_trend_direction() {
    let up = with(|s| {
        s.regime = "trending".into();
        s.trend = 1;
        s.trend_z = 1.8;
        s.iv_verdict = "cheap".into();
        s.iv_gap = -0.02;
    });
    let down = with(|s| {
        s.regime = "trending".into();
        s.trend = -1;
        s.trend_z = -1.8;
        s.iv_verdict = "fair".into();
        s.iv_gap = -0.005;
    });
    assert_eq!(top(&up, "buying"), "long_call");
    assert_eq!(top(&down, "buying"), "long_put");
    let mut rich = up.clone();
    rich.iv_verdict = "rich".into();
    rich.iv_gap = 0.03;
    assert_eq!(top(&rich, "buying"), NO_TRADE);
}

#[test]
fn buying_event_with_high_iv_suggests_outlay_set_or_no_buy() {
    let flat = with(|s| s.event = Some("Policy".into()));
    assert_eq!(top(&flat, "buying"), NO_TRADE);
    let trending = with(|s| {
        s.event = Some("Policy".into());
        s.regime = "trending".into();
        s.trend = -1;
        s.trend_z = -1.5;
    });
    assert_eq!(top(&trending, "buying"), NO_TRADE);
    assert!(keys(&trending, "buying", 2).contains(&"long_put".to_string()));
}

#[test]
fn buying_sideways_without_catalyst_is_no_buy() {
    let c = cands(
        &with(|s| {
            s.iv_verdict = "cheap".into();
            s.iv_gap = -0.02;
        }),
        "buying",
    );
    assert!(c[0].key == NO_TRADE && c[0].score >= 0.8);
}

#[test]
fn buying_after_sharp_fall_unless_iv_already_spiked() {
    let fall = with(|s| {
        s.regime = "stressed".into();
        s.sharp_fall = true;
        s.iv_verdict = "fair".into();
        s.iv_gap = 0.0;
    });
    assert_eq!(set(&keys(&fall, "buying", 2)), HashSet::from(["long_put"]));
    let mut spiked = fall.clone();
    spiked.iv_spiked = true;
    assert_eq!(top(&spiked, "buying"), NO_TRADE);
    assert!(!cands(&spiked, "buying").iter().any(|c| c.key == "long_put"));
}

#[test]
fn sides_share_one_situation_and_output_and_validate() {
    let s = sit();
    for side in SIDES {
        let c = cands(&s, side);
        assert!(!c.is_empty() && c.iter().all(|c| c.side == side && (0.0..=1.0).contains(&c.score) && !c.reasons.is_empty()));
        assert!(c.iter().all(|c| c.key == NO_TRADE || FULL_LIBRARY[c.key.as_str()].family == side));
        let scores: Vec<f64> = c.iter().map(|c| c.score).collect();
        let mut sorted = scores.clone();
        sorted.sort_by(|a, b| b.partial_cmp(a).unwrap());
        assert_eq!(scores, sorted);
    }
    assert!(candidates_for(&s, "both").is_err());
}

// ---- situation from data and the evaluator ranking ---------------------------------------------

#[test]
fn situation_from_frame_and_bars() {
    let (p, t, bars, c) = (priced(), now(), daily_bars(), cfg());
    let o = PickInputs { now: Some(t), ..Default::default() };
    let s = situation(&p, &bars, &c, &o);
    assert!(["calm", "trending", "stressed"].contains(&s.regime.as_str()) && s.regime_source == "model");
    assert!(s.iv.is_finite() && s.forecast.is_finite() && ["rich", "fair", "cheap"].contains(&s.iv_verdict.as_str()));
    assert!((s.iv_gap - (s.iv - s.forecast)).abs() < 1e-9);
    assert!(s.put_wall < s.call_wall);
    let short = situation(&p, &bars[..30], &c, &o);
    assert_eq!(short.regime_source, "rules");
    let stressed = GivenRegime::Name("stressed".into());
    let given = situation(&p, &bars, &c, &PickInputs { regime: Some(&stressed), ..o });
    assert!(given.regime == "stressed" && given.regime_source == "given");
}

#[test]
fn situation_flags_sharp_fall_and_iv_spike() {
    let (p, t, c) = (priced(), now(), cfg());
    let mut bars: Vec<Bar> = daily_bars();
    let n = bars.len();
    bars[n - 1].close = bars[n - 2].close * 0.95; // a five percent fall in the last session
    for b in bars[n - 5..].iter_mut() {
        b.vix_close = Some(p.frame.vix - 6.0);
    }
    let rules = PickerRules { forecaster: "baseline".into(), ..Default::default() };
    let s = situation(&p, &bars, &c, &PickInputs { now: Some(t), rules: Some(&rules), ..Default::default() });
    assert!(s.sharp_fall && s.iv_spiked);
}

#[test]
fn evaluator_ranking_keeps_every_candidate() {
    let (p, t, bars, c) = (priced(), now(), daily_bars(), cfg());
    let calm = GivenRegime::Name("calm".into());
    let base = pick(&p, &bars, "selling", &c, &PickInputs { now: Some(t), regime: Some(&calm), forecast: Some(0.08), ..Default::default() })
        .unwrap();
    let mut before: Vec<String> = base.candidates.iter().map(|c| c.key.clone()).collect();
    let ranked = rank_with_evaluator(base, &p, &bars, Some(t), "intraday", &c, None, &[], None, 3);
    let mut after: Vec<String> = ranked.candidates.iter().map(|c| c.key.clone()).collect();
    before.sort();
    after.sort();
    assert_eq!(before, after);
    let evaluated: Vec<&Candidate> = ranked.candidates.iter().filter(|c| c.evaluation.is_some()).collect();
    assert!(!evaluated.is_empty());
    for c in &evaluated {
        let e = c.evaluation.as_ref().unwrap().to_json();
        assert!(e.get("expected_value").is_some() || e["take"] == false);
    }
    let first = &ranked.candidates[0];
    if first.key != NO_TRADE {
        assert!(first.evaluation.as_ref().unwrap().take());
    }
}

#[test]
fn pick_view_for_the_desk() {
    let (p, t, bars, c) = (priced(), now(), daily_bars(), cfg());
    for side in SIDES {
        let v = pick_view(&p, &bars, side, Some(t), &[], false, &c, None, &[]).unwrap().unwrap();
        assert!(v["side"] == side && !v["candidates"].as_array().unwrap().is_empty());
        assert!(v["situation"]["regime"].as_str().map(|r| !r.is_empty()).unwrap_or(false));
    }
    assert!(pick_view(&p, &bars[..5], "selling", Some(t), &[], false, &c, None, &[]).unwrap().is_none());
}

#[test]
fn trend_words_follow_the_true_direction() {
    // The done-when check of test_sensible_candidates_on_past_days, on hand-made situations: a directional
    // top pick leans with the trend.
    for (trend, z) in [(1, 1.7), (-1, -1.7)] {
        for side in SIDES {
            let s = with(|s| {
                s.regime = "trending".into();
                s.trend = trend;
                s.trend_z = z;
                s.iv_verdict = "fair".into();
                s.iv_gap = 0.0;
            });
            let k = top(&s, side);
            let dir = if UP.contains(&k.as_str()) { 1 } else if DOWN.contains(&k.as_str()) { -1 } else { 0 };
            assert!(dir == 0 || dir == trend, "{side} {trend}: {k}");
        }
    }
}

// ---- test_news.py ---------------------------------------------------------------------------------

#[test]
fn news_never_adds_a_trade() {
    let (p, t, bars, c) = (priced(), now(), daily_bars(), cfg());
    let calm = GivenRegime::Name("calm".into());
    let surge = [news(t - minutes(20), "Stocks surge after unexpected policy rate cut")];
    for side in SIDES {
        let o = PickInputs { now: Some(t), regime: Some(&calm), forecast: Some(0.1), ..Default::default() };
        let with_news = pick(&p, &bars, side, &c, &PickInputs { news: &surge, ..o }).unwrap();
        assert_eq!(with_news.top().key, NO_TRADE);
        assert!(with_news.situation.headline.as_deref().unwrap().starts_with("Stocks surge"));
        let before: HashSet<String> = pick(&p, &bars, side, &c, &o).unwrap().candidates.into_iter().map(|c| c.key).collect();
        assert!(with_news.candidates.iter().all(|c| c.key == NO_TRADE || before.contains(&c.key)));
    }
}
