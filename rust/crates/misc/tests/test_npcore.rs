//! Port of tests/test_npcore.py. The pandas side of each check is the Python desk's own output, recorded by
//! python/golden/gen_misc.py (which also checks numpy npcore against pandas, so the comparison is transitive).
mod common;

use chrono::NaiveDate;
use common::{bars, check_summary, fl, golden};
use misc::npcore;

fn names(v: &serde_json::Value) -> Vec<String> {
    v.as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect()
}

#[test]
fn test_panel_and_inputs_match_pandas() {
    let g = &golden()["npcore"]["A"];
    assert!(g["pandas_max_rel"].as_f64().unwrap() < 1e-7, "Python's numpy and pandas panels disagree");
    let b = bars(&g["bars"]);
    let p = npcore::feature_panel(&b, Some(&bars(&g["vix"])), &[5, 15], None);
    let dl = fl(&g["days_left"]);
    let x = npcore::model_inputs(&p, &b, Some(&dcore::num::np_linspace(dl[0], dl[1], b.len())));
    assert_eq!(p.names().to_vec(), names(&g["columns"]));
    assert_eq!(x.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(), names(&g["input_columns"]));
    for (col, v) in p.iter() {
        check_summary(col, v, &g["panel"][col], 1e-7).unwrap();
    }
    for (col, v) in &x {
        let v: Vec<f64> = v.iter().map(|&e| e as f64).collect();
        check_summary(col, &v, &g["inputs"][col.as_str()], 1e-6).unwrap();
    }
}

#[test]
fn test_longer_daily_history_is_used_for_daily_indicators() {
    let g = &golden()["npcore"]["B"];
    let b = bars(&g["bars"]);
    let before = g["history_before"].as_str().unwrap();
    let hist: Vec<_> = dcore::trained::history_bars().into_iter().filter(|h| h.day.as_str() < before).collect();
    assert!(hist.len() > 250, "the stored daily history is too short for a 200-day average");
    let days: Vec<NaiveDate> = hist.iter().map(|h| NaiveDate::parse_from_str(&h.day, "%Y-%m-%d").unwrap()).collect();
    let daily = npcore::daily_bars(
        &days,
        hist.iter().map(|h| h.open).collect(),
        hist.iter().map(|h| h.high).collect(),
        hist.iter().map(|h| h.low).collect(),
        hist.iter().map(|h| h.close).collect(),
    );
    let p = npcore::feature_panel(&b, None, &[5, 15], Some(&daily));
    for col in ["sma200_d", "ema50_d", "rsi14_d", "adx_d", "st_dir_d"] {
        check_summary(col, p.col(col), &g["panel"][col], 1e-9).unwrap();
    }
    assert!(p.col("sma200_d").iter().all(|x| x.is_finite()));
}

#[test]
fn test_pandas_ewm_gaps_are_aged() {
    let x = [f64::NAN, 1.0, 2.0, f64::NAN, f64::NAN, 5.0, 4.0, f64::NAN, 3.0];
    let reference: Vec<f64> = golden()["npcore"]["ewm_gaps_pandas"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap_or(-1.0)).collect();
    let got = npcore::ewm_alpha(&x, 0.3, 2);
    assert_eq!(got.len(), reference.len());
    for (a, b) in got.iter().zip(&reference) {
        let a = if a.is_nan() { -1.0 } else { *a };
        assert!((a - b).abs() <= 1e-12, "{got:?} vs {reference:?}");
    }
}

#[test]
fn simple_averages_and_ffill() {
    let x = [1.0, 2.0, 3.0, 4.0];
    let s = npcore::sma(&x, 2);
    assert!(s[0].is_nan() && s[1..] == [1.5, 2.5, 3.5]);
    assert_eq!(npcore::ema(&[2.0, 2.0, 2.0], 3)[2], 2.0);
    let f = npcore::ffill(&[f64::NAN, 1.0, f64::NAN, 3.0, f64::NAN]);
    assert!(f[0].is_nan() && f[1..] == [1.0, 1.0, 3.0, 3.0]);
    assert_eq!(npcore::from_minutes(npcore::to_minutes(&NaiveDate::from_ymd_opt(2026, 12, 9).unwrap().and_hms_opt(9, 15, 0).unwrap())).to_string(), "2026-12-09 09:15:00");
}

#[test]
fn test_shared_feature_panel_is_computed_once_and_equal() {
    let start = npcore::to_minutes(&NaiveDate::from_ymd_opt(2026, 12, 10).unwrap().and_hms_opt(9, 15, 0).unwrap());
    let ts: Vec<i64> = (0..375).map(|k| start + k).collect();
    let mut rng = dcore::pyrand::NpRng::new(3);
    let mut c = Vec::with_capacity(ts.len());
    let mut run = 0.0;
    for _ in 0..ts.len() {
        run += rng.normal(0.0, 5.0);
        c.push(25000.0 + run);
    }
    let up: Vec<f64> = c.iter().map(|x| x + 3.0).collect();
    let dn: Vec<f64> = c.iter().map(|x| x - 3.0).collect();
    let b = npcore::Bars::new(ts.clone(), c.clone(), up.clone(), dn.clone(), c.clone());
    let p1 = npcore::shared_feature_panel(&b, None, None);
    let p2 = npcore::shared_feature_panel(&npcore::Bars::new(ts.clone(), c.clone(), up, dn, c.clone()), None, None);
    assert!(std::sync::Arc::ptr_eq(&p1, &p2));
    let mut c2 = c.clone();
    *c2.last_mut().unwrap() += 1.0;
    let b2 = npcore::Bars::new(ts, c2.clone(), c2.iter().map(|x| x + 3.0).collect(), c2.iter().map(|x| x - 3.0).collect(), c2);
    let p3 = npcore::shared_feature_panel(&b2, None, None);
    assert!(!std::sync::Arc::ptr_eq(&p1, &p3));
    let reference = npcore::feature_panel(&b, None, &[5, 15], None);
    assert_eq!(reference.names(), p1.names());
    for (k, v) in reference.iter() {
        let got = p1.col(k);
        assert!(v.iter().zip(got).all(|(a, b)| a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan())), "{k}");
    }
}
