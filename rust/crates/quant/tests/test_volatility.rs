//! tests/test_volatility.py (step 6: volatility forecast and IV vs vol gap).
mod common;

use common::*;
use dcore::clock::{is_operating_day, Holidays};
use once_cell::sync::Lazy;
use quant::util::{bar, Bar};
use quant::volatility::*;

static BARS: Lazy<Vec<Bar>> = Lazy::new(|| synthetic_daily_bars_default(day("2022-01-03"), 900, 11));

fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() <= (1e-6 * b.abs()).max(1e-12)
}

#[test]
fn estimators_on_a_known_bar() {
    let b = bar("d", 100.0, 102.0, 99.0, 101.0, None);
    let hl = (102.0f64 / 99.0).ln();
    assert!(approx(parkinson_variance(&b), hl * hl / (4.0 * 2f64.ln())));
    assert!(approx(garman_klass_variance(&b), 0.5 * hl * hl - (2.0 * 2f64.ln() - 1.0) * 1.01f64.ln().powi(2)));
    let two = [bar("d1", 100.0, 101.0, 99.0, 100.0, None), bar("d2", 101.0, 103.0, 100.0, 102.0, None)];
    let total = daily_variances(&two, Estimator::Total);
    assert!(approx(total[1], (101.0f64 / 100.0).ln().powi(2) + garman_klass_variance(&two[1])));
}

#[test]
fn synthetic_bars_are_consistent() {
    let bars = &*BARS;
    assert_eq!(bars.len(), 900);
    for b in &bars[..200] {
        assert!(b.low <= b.open.min(b.close) && b.open.min(b.close) <= b.open.max(b.close) && b.open.max(b.close) <= b.high);
        assert!(is_operating_day(day(&b.day), &Holidays::new()));
    }
    let r = log_returns(bars);
    let tail = &r[r.len() - 20..];
    let expected = (tail.iter().map(|x| x * x).sum::<f64>() / 20.0 * 252.0).sqrt();
    assert!(approx(realized(bars, 20, Estimator::Close), expected));
}

#[test]
fn forecasters_fit_and_recover_asymmetry() {
    let bars = &*BARS;
    let asym = GJRGARCHForecaster::new().fit(bars).unwrap();
    let p = asym.params.unwrap();
    assert!(p.persistence() < 1.0);
    assert!(p.lean > p.alpha); // falls raise volatility more than rises
    let models = [
        Forecaster::Baseline(BaselineForecaster::default().fit(bars)),
        Forecaster::HarRv(HARRVForecaster::default().fit(bars).unwrap()),
        Forecaster::GjrGarch(asym),
    ];
    for model in &models {
        let (one, ten) = (model.forecast(1), model.forecast(10));
        assert!(0.02 < one && one < 1.0 && 0.02 < ten && ten < 1.0, "{}: {one} {ten}", model.name());
    }
    assert!(GJRGARCHForecaster::new().fit(&bars[..30]).is_err());
}

/// Done when: walk-forward error beats the baseline.
#[test]
fn walk_forward_error_beats_the_baseline() {
    for name in ["gjr_garch", "har_rv"] {
        let res = walk_forward_validation(&BARS, || Forecaster::by_name(name).unwrap(), 400, 50, Estimator::Close, 20).unwrap();
        assert!(res.days > 400);
        assert!(res.beats_baseline && res.qlike_model < res.qlike_baseline, "{name}");
    }
}

#[test]
fn uncertainty_gap_and_report() {
    let bars = &*BARS;
    assert_eq!(variance_risk_premium(0.16, 0.12, 0.01).verdict, "rich");
    assert_eq!(variance_risk_premium(0.16, 0.12, 0.01).favours, "sellers");
    assert_eq!(variance_risk_premium(0.10, 0.14, 0.01).verdict, "cheap");
    assert_eq!(variance_risk_premium(0.10, 0.14, 0.01).favours, "buyers");
    assert_eq!(variance_risk_premium(0.12, 0.125, 0.01).verdict, "fair");
    let rep = forecast_report(bars, Some(0.2), 7.0, "gjr_garch", None);
    let mut names: Vec<&str> = rep.forecasts.iter().map(|(n, _)| *n).collect();
    names.sort();
    assert_eq!(names, vec!["baseline", "gjr_garch", "har_rv"]);
    assert!(rep.model == "gjr_garch" && rep.sessions_to_expiry == 5);
    assert!(approx(rep.gap.as_ref().unwrap().gap, 0.2 - rep.to_expiry));
    let quick = forecast_report(bars, None, 5.0, "har_rv", Some(&["har_rv"]));
    let mut names: Vec<&str> = quick.forecasts.iter().map(|(n, _)| *n).collect();
    names.sort();
    assert_eq!(names, vec!["baseline", "har_rv"]);
}

#[test]
fn test_rule_regime() {
    let bars = &*BARS;
    let regimes = rule_regime_default(bars);
    assert!(regimes.values().all(|v| ["calm", "trending", "stressed"].contains(v)));
    let mut crash: Vec<Bar> = bars[..120].to_vec();
    crash[100].close = crash[99].close * 0.9;
    crash[100].low = crash[99].close * 0.89;
    assert_eq!(rule_regime_default(&crash)[&crash[101].day], "stressed");
}
