//! tests/test_fall_response.py (step 7: fall-response study). The evaluator, exit-manager and CLI tests
//! belong to other crates and are not ported here.
mod common;

use common::*;
use dcore::clock::Holidays;
use once_cell::sync::Lazy;
use quant::fall_response::*;
use quant::util::{bar, Bar, DayMap};
use quant::volatility::{synthetic_daily_bars, synthetic_daily_bars_default, AsymmetricParams};
use std::sync::Arc;

static LONG_BARS: Lazy<Vec<Bar>> = Lazy::new(|| synthetic_daily_bars_default(day("2018-01-01"), 1500, 11));
static TABLE: Lazy<FallResponseTable> = Lazy::new(|| FallResponseTable::from_bars_default(&LONG_BARS).unwrap());

fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() <= (1e-6 * b.abs()).max(1e-12)
}

fn scaled_bars(last_close: f64, days: usize, seed: i64) -> Vec<Bar> {
    let raw = synthetic_daily_bars(day("2025-01-06"), days, seed, 24000.0, 0.12, None, 1.1, 0.2);
    let k = last_close / raw[raw.len() - 1].close;
    raw.into_iter()
        .map(|b| Bar { open: b.open * k, high: b.high * k, low: b.low * k, close: b.close * k, ..b })
        .collect()
}

fn f64_at(v: &serde_json::Value, path: &[&str]) -> f64 {
    let mut cur = v;
    for p in path {
        cur = &cur[*p];
    }
    cur.as_f64().unwrap()
}

#[test]
fn bands() {
    assert!(band_of(-0.7) == Some("0.5-1%") && band_of(-1.0) == Some("1-2%") && band_of(-2.5) == Some("2-3%") && band_of(-3.5) == Some("3%+"));
    assert!(band_of(-0.2).is_none() && band_of(0.8).is_none() && band_of(f64::NAN).is_none());
    assert_eq!(BAND_LABELS, ["0.5-1%", "1-2%", "2-3%", "3%+"]);
}

#[test]
fn events_line_up_with_the_next_sessions() {
    let closes = [100.0, 101.0, 100.0, 101.0, 100.0, 98.0, 99.0, 97.0, 97.5];
    let bars: Vec<Bar> =
        closes.iter().enumerate().map(|(i, &c)| bar(&format!("2026-01-{:02}", i + 5), c, c, c, c, Some(10.0 + i as f64))).collect();
    let regimes: DayMap<&str> = bars.iter().enumerate().map(|(i, b)| (b.day.clone(), if i == 4 { "stressed" } else { "calm" })).collect();
    let ev = fall_events(&bars, Some(&regimes), 3, None).unwrap();
    let i = ev.days.iter().position(|d| d == "2026-01-10").unwrap(); // the 2 percent fall from 100 to 98
    assert!(approx(ev.move_pct[i], -2.0));
    assert_eq!(ev.regime[i], Some("stressed")); // the regime at the previous close
    assert!(approx(ev.payoff("vix_change")[i], 1.0));
    let r: Vec<f64> = closes.windows(2).map(|w| (w[1] / w[0]).ln()).collect();
    let base = r[1..4].iter().map(|x| x * x).sum::<f64>() / 3.0; // the three sessions before the fall
    assert!(approx(ev.payoff("vol_multiple_1")[i], r[5].abs() / base.sqrt()));
    assert!(approx(ev.payoff("vol_multiple_2")[i], ((r[5] * r[5] + r[6] * r[6]) / 2.0 / base).sqrt()));
    assert!(ev.payoff("vol_multiple_5")[i].is_nan()); // not enough sessions left
}

#[test]
fn falls_raise_vix_and_volatility() {
    let table = &*TABLE;
    let cell = &table.study[ALL]["1-2%"];
    let calm = &table.study[ALL][NO_FALL];
    assert!(f64_at(cell, &["vix_change", "count"]) >= 50.0);
    assert!(f64_at(cell, &["vix_change", "q50"]) > f64_at(calm, &["vix_change", "q50"]) + 0.5);
    assert!(f64_at(cell, &["vol_multiple_1", "q50"]) > f64_at(calm, &["vol_multiple_1", "q50"]) * 1.1);
    let slopes = &table.slopes()[ALL];
    assert!(f64_at(slopes, &["vix_change", "per_pct_fall"]) > 3.0 * f64_at(slopes, &["vix_change", "se"]));
    assert!(f64_at(slopes, &["vol_multiple_1", "per_pct_fall"]) > 0.0);
}

#[test]
fn done_when_stable_across_periods() {
    let rep = stability_report::<&str>(&LONG_BARS, None, &StabilityOptions::default()).unwrap();
    assert_eq!(rep["stable"], true, "{}", rep["reasons"]);
    assert!(rep["periods"].as_array().unwrap().iter().all(|p| p["falls"].as_i64().unwrap() >= 20));
    for name in ["vix_change", "vol_multiple_1", "vol_multiple_5"] {
        assert!(rep["payoffs"][name]["same_sign"] == true && rep["payoffs"][name]["close"] == true, "{name}");
    }
}

#[test]
fn a_history_whose_reaction_changes_is_not_stable() {
    let daily_long = 0.15f64.powi(2) / 252.0;
    let flat = AsymmetricParams { omega: daily_long, alpha: 0.0, lean: 0.0, beta: 0.0 }; // no reaction to anything
    let bars = concatenate_bars(
        &synthetic_daily_bars_default(day("2018-01-01"), 750, 11),
        &synthetic_daily_bars(day("2018-01-01"), 750, 61, 24000.0, 0.15, Some(flat), 1.1, 0.2),
        &Holidays::new(),
    );
    let days: Vec<&String> = bars.iter().map(|b| &b.day).collect();
    assert!(days.windows(2).all(|w| w[0] < w[1])); // sorted and unique
    let rep = stability_report::<&str>(&bars, None, &StabilityOptions::default()).unwrap();
    assert!(rep["stable"] == false && !rep["reasons"].as_array().unwrap().is_empty());
}

#[test]
fn lookup_fallbacks_and_quantiles() {
    let table = &*TABLE;
    let band = table.lookup(-1.4, Some("calm"));
    assert!(band.source == "band" && band.regime == "calm" && band.band == Some("1-2%") && band.count >= table.min_count);
    let deep = table.lookup(-2.6, Some("calm"));
    assert!(deep.source == "regression" && deep.band == Some("2-3%"));
    let thin = table.lookup(-1.4, Some("stressed")); // few stressed falls: pooled numbers
    assert_eq!(thin.regime, ALL);
    let none = table.lookup(0.4, Some("calm"));
    assert!(!none.is_fall() && none.source == "none" && none.no_fall.vix_change.is_finite());
    for r in [&band, &deep] {
        let q = &r.vix_change;
        assert!(q["q10"] <= q["q25"] && q["q25"] <= q["q50"] && q["q50"] <= q["q75"] && q["q75"] <= q["q90"]);
        assert_eq!(r.vol_multiple.len(), 5);
        assert!(r.vol_multiple.iter().all(|(_, m)| m["q50"] > 0.0));
    }
    assert!(table.lookup(-4.0, None).vix_median() > table.lookup(-2.5, None).vix_median());
    assert!(table.lookup(-4.0, None).vol_median(1) > table.lookup(-2.5, None).vol_median(1));
    assert!(table.lookup(-2.5, None).vol_median(1) > 1.0);
    assert!(deep.text(2).contains("after a fall of 2.6%"));
}

#[test]
fn save_and_load() {
    let table = &*TABLE;
    let path = std::env::temp_dir().join(format!("quant-fall-{}.json", std::process::id()));
    table.save(&path).unwrap();
    let again = FallResponseTable::load(&path).unwrap();
    std::fs::remove_file(&path).ok();
    for (mv, regime) in [(-1.4, Some("calm")), (-2.6, None), (-0.7, Some("trending"))] {
        let (a, b) = (table.lookup(mv, regime), again.lookup(mv, regime));
        assert_eq!((a.source, a.regime, a.count), (b.source, b.regime, b.count));
        assert!(approx(a.vix_median(), b.vix_median()) && approx(a.vol_median(3), b.vol_median(3)));
    }
    assert!(FallResponseTable::from_dict(&serde_json::json!({"kind": "other"})).is_err());
}

#[test]
fn session_move_and_cache() {
    let bars = scaled_bars(24000.0, 300, 3);
    let last = day(&bars[bars.len() - 1].day);
    let next = (last + chrono::Duration::days(1)).to_string();
    assert!(approx(session_move_pct(&bars, 23520.0, &next), -2.0));
    assert!(approx(session_move_pct(&bars, 23520.0, &last.to_string()), (23520.0 / bars[bars.len() - 2].close - 1.0) * 100.0));
    assert!(session_move_pct(&[], 100.0, &last.to_string()).is_nan());
    assert!(fall_table_cached(&bars[..100], 250).is_none());
    let (a, b) = (fall_table_cached(&bars, 250).unwrap(), fall_table_cached(&bars, 250).unwrap());
    assert!(Arc::ptr_eq(&a, &b));
}

// Not ported (other crates): test_evaluator_reads_the_table_after_a_fall (evaluator, strategies),
// test_exit_manager_fall_rule (exits, simulator), test_cli_fall_study_and_evaluate (cli).
