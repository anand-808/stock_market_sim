//! Port of tests/test_option_estimator.py. Not ported: test_calibrate_and_anchored_surfaces_recover_a_known_model
//! (calibrate and ChainSurfaces.build work on pandas frames of end-of-day chains and are not part of the Rust
//! port); the anchored pricing itself is covered by the golden tests with hand-built surfaces.
mod common;

use chrono::{Datelike, Duration, NaiveDate};
use common::*;
use dcore::model::Kind;
use opening::option_estimator::*;

fn weekdays(a: NaiveDate, b: NaiveDate, holidays: &[NaiveDate]) -> Vec<NaiveDate> {
    let mut out = vec![];
    let mut d = a;
    while d <= b {
        if d.weekday().num_days_from_monday() < 5 && !holidays.contains(&d) {
            out.push(d);
        }
        d += Duration::days(1);
    }
    out
}

#[test]
fn expiry_calendar_follows_the_exchange_rules() {
    let holiday = ymd(2019, 3, 21); // Holi, a Thursday
    let days = weekdays(ymd(2018, 11, 1), ymd(2025, 9, 30), &[holiday]);
    let cal = expiry_calendar(&days, Some(ymd(2018, 11, 1)), Some(ymd(2025, 9, 30)));
    // monthly only before weekly options: last Thursdays
    let early: Vec<NaiveDate> = cal.iter().copied().filter(|d| *d < ymd(2019, 2, 1)).collect();
    assert_eq!(early, [ymd(2018, 11, 29), ymd(2018, 12, 27), ymd(2019, 1, 31)]);
    assert!(cal.contains(&ymd(2019, 2, 14)) && cal.contains(&ymd(2019, 2, 21))); // weekly from February 2019
    assert!(!cal.contains(&holiday) && cal.contains(&ymd(2019, 3, 20))); // holiday moves it a day earlier
    assert!(cal.contains(&ymd(2025, 8, 28)) && cal.contains(&ymd(2025, 9, 2))); // last Thursday, then Tuesdays
    assert!(!cal.contains(&ymd(2025, 9, 4)));
    assert_eq!(next_expiries(&cal, naive("2025-09-02T15:29:00"), 2)[0], ymd(2025, 9, 2));
    assert_eq!(next_expiries(&cal, naive("2025-09-02T15:30:00"), 2)[0], ymd(2025, 9, 9));
}

#[test]
fn trading_clock_counts_sessions_nights_and_weekends() {
    let days = weekdays(ymd(2026, 11, 2), ymd(2026, 11, 30), &[]);
    let clock = TradingClock::new(&days, 0.2, 0.37, &[]);
    let tue = ymd(2026, 11, 17);
    assert_eq!(clock.tau_at(naive("2026-11-17T15:30:00"), tue), 0.0);
    assert!((clock.tau_at(naive("2026-11-17T09:15:00"), tue) * YEAR_DAYS - 0.63).abs() < 1e-9);
    assert!((clock.tau_at(naive("2026-11-17T08:00:00"), tue) * YEAR_DAYS - 1.0).abs() < 1e-9);
    // Friday's close to Tuesday's: Saturday and Sunday 0.2 each, Monday and Tuesday 1 each
    assert!((clock.tau_at_close(ymd(2026, 11, 13), tue) * YEAR_DAYS - 2.4).abs() < 1e-9);
    let arr = clock.tau_many(&[naive("2026-11-16T09:15:00"), naive("2026-11-16T12:22:00"), naive("2026-11-16T15:30:00")], tue);
    assert!(arr[0] > arr[1] && arr[1] > arr[2] && (arr[2] * YEAR_DAYS - 1.0).abs() < 1e-9);
}

#[test]
fn implied_vol_round_trip() {
    let (fwd, tau) = (24000.0, 5.0 / YEAR_DAYS);
    let strikes = [23000.0, 23500.0, 24000.0, 24500.0, 25000.0];
    let ivs = [0.18, 0.15, 0.13, 0.12, 0.14];
    for (k, v) in strikes.iter().zip(ivs) {
        let call = b76(fwd, *k, tau, v, 0.065, Kind::Upper);
        let got = implied_vol(call, fwd, *k, tau, true, RATE, 64);
        assert!((got - v).abs() <= 1e-6 + 1e-5 * v, "{k}: {got} vs {v}");
    }
    assert!(implied_vol(0.0, fwd, 25000.0, tau, true, RATE, 64).is_nan());
}

pub fn synthetic_estimator() -> OptionEstimator {
    let mut est = OptionEstimator::default();
    est.atm_a = vec![0.0; est.dte_edges.len()];
    est.atm_b = vec![1.0; est.dte_edges.len()];
    let grid = est.x_grid.clone();
    est.smile = est.smile_groups.iter().map(|_| grid.iter().map(|x| 1.0 + 0.02 * x.powi(2) - 0.03 * x).collect()).collect();
    est.carry = 0.07;
    est
}

#[test]
fn estimator_prices_are_sane() {
    let est = synthetic_estimator();
    let (spot, tau, vix) = (24000.0, 3.0 / YEAR_DAYS, 14.0);
    let strikes: Vec<f64> = (0..21).map(|i| 23000.0 + 100.0 * i as f64).collect();
    let c: Vec<f64> = strikes.iter().map(|k| est.price(spot, *k, tau, vix, true)).collect();
    let p: Vec<f64> = strikes.iter().map(|k| est.price(spot, *k, tau, vix, false)).collect();
    let fwd = est.forward(spot, tau);
    for (i, k) in strikes.iter().enumerate() {
        let parity = (-est.rate * tau).exp() * (fwd - k);
        assert!((c[i] - p[i] - parity).abs() <= 1e-6 + 1e-5 * parity.abs()); // put-call parity
        assert!(est.price(spot, *k, tau, 20.0, true) > c[i]); // higher VIX, dearer
        let intrinsic = (spot - k).max(0.0);
        assert!((est.price(spot, *k, 0.0, vix, true) - intrinsic).abs() <= 1e-8 + 1e-5 * intrinsic);
    }
    assert!(c.windows(2).all(|w| w[1] < w[0]) && p.windows(2).all(|w| w[1] > w[0]));
    let k = est.strike_for_delta(spot, tau, vix, true, 0.5, 50.0);
    assert!((k - fwd).abs() <= 100.0);
    let d = est.delta(spot, 24000.0, tau, vix, true);
    assert!(0.4 < d && d < 0.65);
}
