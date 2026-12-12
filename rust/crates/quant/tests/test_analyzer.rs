//! tests/test_analyzer.py
mod common;

use chrono::{Duration, NaiveDate};
use common::*;
use dcore::clock::Dt;
use dcore::model::{ChainFrame, ChainRow, Kind};
use dcore::num::py_round0;
use quant::analyzer::*;

const STRIKES: [f64; 5] = [23800.0, 23900.0, 24000.0, 24100.0, 24200.0];
const UPPER_OI: [f64; 5] = [100.0, 300.0, 600.0, 900.0, 700.0];
const LOWER_OI: [f64; 5] = [800.0, 650.0, 500.0, 200.0, 50.0];
const UPPER_LTP: [f64; 5] = [250.0, 170.0, 100.0, 50.0, 20.0];
const LOWER_LTP: [f64; 5] = [20.0, 45.0, 80.0, 140.0, 220.0];

fn h() -> NaiveDate {
    day("2026-12-03")
}

fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() <= (1e-6 * b.abs()).max(1e-12)
}

fn hand_frame(ts: Dt, upper_oi: [f64; 5], lower_oi: [f64; 5], upper_ltp: [f64; 5], lower_ltp: [f64; 5]) -> ChainFrame {
    let mut rows = vec![];
    for i in 0..5 {
        let mut u = ChainRow::new(h(), STRIKES[i], Kind::Upper);
        u.ltp = upper_ltp[i];
        u.bid_qty = 300.0;
        u.ask_qty = 100.0;
        u.volume = 10.0 * upper_oi[i];
        u.oi = upper_oi[i];
        rows.push(u.normalized());
        let mut l = ChainRow::new(h(), STRIKES[i], Kind::Lower);
        l.ltp = lower_ltp[i];
        l.bid_qty = 100.0;
        l.ask_qty = 200.0;
        l.volume = 5.0 * lower_oi[i];
        l.oi = lower_oi[i];
        rows.push(l.normalized());
    }
    let mut f = ChainFrame::new(ts, 24030.0);
    f.rows = rows;
    f.vix = 12.5;
    f
}

fn default_frame(ts: Dt) -> ChainFrame {
    hand_frame(ts, UPPER_OI, LOWER_OI, UPPER_LTP, LOWER_LTP)
}

fn brute_force_extremum(frame: &ChainFrame) -> f64 {
    let mut best: Option<(f64, f64)> = None;
    for s in STRIKES {
        let mut owed: f64 = frame.rows.iter().filter(|r| r.kind == Kind::Upper).map(|r| r.oi * (s - r.strike).max(0.0)).sum();
        owed += frame.rows.iter().filter(|r| r.kind == Kind::Lower).map(|r| r.oi * (r.strike - s).max(0.0)).sum::<f64>();
        if best.map(|b| owed < b.0).unwrap_or(true) {
            best = Some((owed, s));
        }
    }
    best.unwrap().1
}

fn run(frame: &ChainFrame, prev: Option<&ChainFrame>) -> ChainFeatures {
    analyze(frame, Some(h()), prev, None, &AnalyzeOptions::default(), &cfg()).unwrap()
}

#[test]
fn test_classify_buildup() {
    assert_eq!(classify_buildup(5.0, 100.0, 0.0, 0.0), LONG_BUILD_UP);
    assert_eq!(classify_buildup(-5.0, 100.0, 0.0, 0.0), SHORT_BUILD_UP);
    assert_eq!(classify_buildup(5.0, -100.0, 0.0, 0.0), SHORT_COVERING);
    assert_eq!(classify_buildup(-5.0, -100.0, 0.0, 0.0), LONG_UNWINDING);
    assert_eq!(classify_buildup(0.1, 100.0, 0.5, 0.0), FLAT);
    assert_eq!(classify_buildup(f64::NAN, 100.0, 0.0, 0.0), FLAT);
}

#[test]
fn hand_frame_levels_and_ratios() {
    let f = default_frame(now());
    let feats = run(&f, None);
    let cw = feats.call_wall.unwrap();
    let pw = feats.put_wall.unwrap();
    assert_eq!(cw.strike, 24100.0);
    assert!(approx(cw.distance_points, 70.0));
    assert!(approx(cw.distance_pct, 70.0 / 24030.0 * 100.0));
    assert_eq!(pw.strike, 23800.0);
    assert!(approx(pw.distance_points, -230.0));
    assert_eq!(feats.top_walls.iter().map(|p| p.strike).collect::<Vec<_>>(), vec![24100.0, 24200.0, 24000.0]);
    let (su, sl): (f64, f64) = (UPPER_OI.iter().sum(), LOWER_OI.iter().sum());
    assert!(approx(feats.pcr_oi, sl / su));
    assert!(approx(feats.pcr_volume, 5.0 * sl / (10.0 * su)));
    assert_eq!(feats.max_pain, brute_force_extremum(&f));
    assert!(approx(feats.max_pain_distance, feats.max_pain - 24030.0));
    // 3 near steps of 100 around 24000 covers every strike: bid 5*300+5*100, ask 5*100+5*200
    assert!(approx(feats.queue_imbalance, (2000.0 - 1500.0) / 3500.0));
    let by_option = feats.queue_imbalance_by_option.iter().find(|(k, _)| k == "24000U").unwrap().1;
    assert!(approx(by_option, 0.5));
    assert!(feats.volume_leader_upper == 24100.0 && feats.volume_leader_lower == 23800.0);
    assert_eq!(density_levels(&f, Some(h())), (24100.0, 23800.0));
    assert_eq!(density_levels_json(&f, Some(h())), serde_json::json!({"call_wall": 24100.0, "put_wall": 23800.0}));
    assert!(feats.buildup_counts.iter().all(|(_, c)| *c == 0));
}

#[test]
fn max_pain_simple() {
    let h = h();
    let mk = |strike: f64, kind: Kind, oi: f64| {
        let mut r = ChainRow::new(h, strike, kind);
        r.oi = oi;
        r.normalized()
    };
    let rows = [mk(100.0, Kind::Upper, 10.0), mk(200.0, Kind::Upper, 1.0), mk(100.0, Kind::Lower, 1.0), mk(200.0, Kind::Lower, 10.0)];
    let refs: Vec<&ChainRow> = rows.iter().collect();
    // at 100: lower 200 owes 10*100 = 1000; at 200: upper 100 owes 10*100 = 1000, ties go to the lower strike
    assert_eq!(max_pain(&refs), 100.0);
    assert!(approx(put_call_ratio(&refs, "oi"), 1.0));
}

#[test]
fn buildup_labels_from_previous_frame() {
    let ts = now();
    let prev = default_frame(ts - Duration::minutes(3));
    let cur = hand_frame(
        ts,
        [100.0, 350.0, 550.0, 900.0, 700.0],
        [850.0, 600.0, 500.0, 200.0, 50.0],
        [250.0, 180.0, 95.0, 50.0, 20.0],
        [18.0, 50.0, 80.0, 140.0, 220.0],
    );
    let feats = run(&cur, Some(&prev));
    let at = |s: f64| feats.activity.iter().find(|a| a.strike == s).unwrap();
    assert_eq!(at(23900.0).upper_label, Some(LONG_BUILD_UP)); // LTP 170->180, OI 300->350
    assert_eq!(at(24000.0).upper_label, Some(LONG_UNWINDING)); // LTP 100->95, OI 600->550
    assert_eq!(at(23800.0).lower_label, Some(SHORT_BUILD_UP)); // LTP 20->18, OI 800->850
    assert_eq!(at(23900.0).lower_label, Some(SHORT_COVERING)); // LTP 45->50, OI 650->600
    assert_eq!(at(24100.0).upper_label, Some(FLAT));
    assert_eq!(feats.count(LONG_BUILD_UP), 1);
    assert_eq!(feats.buildup_counts.iter().map(|(_, c)| c).sum::<i64>(), 10);
    let mut labels: Vec<&str> = feats.buildup_counts.iter().map(|(l, _)| *l).collect();
    let mut want = BUILDUP_LABELS.to_vec();
    labels.sort();
    want.sort();
    assert_eq!(labels, want);
}

#[test]
fn synthetic_walls_and_asymmetry() {
    let cfg = cfg();
    let feats = analyze(&FRAME, None, None, Some(&PRICED), &AnalyzeOptions::default(), &cfg).unwrap();
    let step = feats.strike_step;
    let center = py_round0(FRAME.spot / step) * step;
    assert_eq!(feats.call_wall.unwrap().strike, center + 4.0 * step);
    assert_eq!(feats.put_wall.unwrap().strike, center - 6.0 * step);
    assert!(feats.asymmetry > 0.0); // synthetic curve makes lower options richer
    assert!(feats.curve_asymmetry > 0.0);
    let text = summary_text(&feats);
    assert!(text.contains("Call wall") && text.contains("Max pain") && text.contains("Cautions"));
    let flat = feats.as_dict();
    assert_eq!(flat.iter().find(|(k, _)| k == "call_wall").unwrap().1, feats.call_wall.unwrap().strike);
    assert!(flat.iter().any(|(k, _)| k == "count_long_build_up"));
}

#[test]
fn test_wall_band_study() {
    let feats = run(&default_frame(now()), None); // band 23800..24100 (width 300), spot 24030
    let pairs = [(&feats, 23850.0), (&feats, 24050.0), (&feats, 24300.0), (&feats, f64::NAN)];
    let stats = wall_band_study(&pairs);
    assert_eq!(stats.samples, 3);
    assert!(approx(stats.band_hit_rate, 2.0 / 3.0));
    assert!(approx(stats.baseline_hit_rate, 1.0 / 3.0)); // baseline 23880..24180
    assert!(approx(stats.lift, 1.0 / 3.0));
    assert_eq!(wall_band_study(&[]).samples, 0);
}
