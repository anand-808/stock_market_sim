//! Port of tests/test_minute_store.py (with the store's own bar files in place of Parquet).
mod common;

use chrono::{Duration, NaiveDate, NaiveDateTime};
use common::*;
use dcore::pyrand::PyRandom;
use store::minute_store::*;

fn day_bars(day: &str, start_price: f64, n: usize, step: i64) -> MinuteBars {
    let start = NaiveDateTime::parse_from_str(&format!("{day} 09:15:00"), "%Y-%m-%d %H:%M:%S").unwrap();
    let mut rng = PyRandom::new(day.bytes().map(|b| b as i64).sum());
    let mut out = MinuteBars::default();
    let mut prev = start_price;
    let mut level = start_price;
    for i in 0..n {
        level *= rng.gauss(0.0, 1e-4).exp();
        let (open, close) = (prev, level);
        out.push(start + Duration::minutes(step * i as i64), open, open.max(close) * 1.0002, open.min(close) * 0.9998, close, 0.0);
        prev = close;
    }
    out
}

#[test]
fn classify_by_level_and_spacing() {
    assert_eq!(classify_series(&day_bars("2024-01-02", 21_700.0, 375, 1)).as_deref(), Some("nifty_1m"));
    assert_eq!(classify_series(&day_bars("2024-01-02", 14.5, 75, 5)).as_deref(), Some("vix_5m"));
    assert_eq!(classify_series(&day_bars("2024-01-02", 900.0, 375, 1)), None);
    assert_eq!(classify_series(&MinuteBars::default()), None);
}

#[test]
fn merge_replaces_and_keeps() {
    let dir = TempDir::new("minute");
    let store = MinuteStore::new(dir.path());
    let a = day_bars("2024-01-02", 21_700.0, 375, 1);
    let report = store.merge("nifty_1m", &a).unwrap();
    assert!(report.starts_with("375 bars (+375), 1 days, 2024-01-02 to 2024-01-02 -> "), "{report}");
    let b = day_bars("2024-01-03", 21_800.0, 375, 1);
    let mut changed = a.slice(0, 10);
    for c in changed.close.iter_mut() {
        *c += 1.0;
    }
    let mut new = b.clone();
    new.extend(&changed);
    let report = store.merge("nifty_1m", &new).unwrap();
    assert!(report.starts_with("750 bars (+375), 2 days, 2024-01-02 to 2024-01-03"), "{report}");
    let df = store.load("nifty_1m", None, None).unwrap();
    assert_eq!(df.len(), 750);
    assert!((df.close[0] - (a.close[0] + 1.0)).abs() < 1e-9);
    let one = store.load("nifty_1m", Some(&Bound::Day(d(2024, 1, 3))), Some(&Bound::Day(d(2024, 1, 3)))).unwrap();
    assert_eq!(one.len(), 375);
    assert_eq!(one.ts[0].date(), d(2024, 1, 3));
    // an end at a time is exclusive; an end at midnight means the whole day
    let part = store
        .load("nifty_1m", Some(&Bound::Text("2024-01-03 09:20".into())), Some(&Bound::At(d(2024, 1, 3).and_hms_opt(9, 30, 0).unwrap())))
        .unwrap();
    assert_eq!(part.len(), 10);
    let whole = store.load("nifty_1m", None, Some(&Bound::At(d(2024, 1, 2).and_hms_opt(0, 0, 0).unwrap()))).unwrap();
    assert_eq!(whole.len(), 375);
    assert_eq!(store.series(), ["nifty_1m"]);
    assert!(store.load("vix_1m", None, None).is_err());
    // bars with a price of 0 or NaN are dropped
    let mut bad = MinuteBars::default();
    bad.push(d(2024, 1, 4).and_hms_opt(9, 15, 0).unwrap(), 0.0, 1.0, 1.0, 1.0, 0.0);
    bad.push(d(2024, 1, 4).and_hms_opt(9, 16, 0).unwrap(), f64::NAN, 1.0, 1.0, 1.0, 0.0);
    assert!(store.merge("nifty_1m", &bad).unwrap().starts_with("750 bars (+0)"));
}

#[test]
fn resample_anchors_at_open_and_daily_matches() {
    let df = day_bars("2024-01-02", 21_700.0, 375, 1);
    let five = resample(&df, 5);
    assert_eq!(five.ts[0], d(2024, 1, 2).and_hms_opt(9, 15, 0).unwrap());
    assert_eq!(five.ts[1], d(2024, 1, 2).and_hms_opt(9, 20, 0).unwrap());
    assert_eq!(five.len(), 75);
    assert_eq!(five.open[0], df.open[0]);
    assert_eq!(five.close[0], df.close[4]);
    assert_eq!(five.high[0], df.high[..5].iter().copied().fold(f64::MIN, f64::max));
    let daily_bars = daily(&df);
    assert_eq!(daily_bars.close[0], *df.close.last().unwrap());
    assert_eq!(daily_bars.low[0], df.low.iter().copied().fold(f64::MAX, f64::min));
    assert_eq!(resample(&df, 1), df);
}

#[test]
fn coverage_flags_short_days() {
    let dir = TempDir::new("minute");
    let store = MinuteStore::new(dir.path());
    let mut both = day_bars("2024-01-02", 21_700.0, 375, 1);
    both.extend(&day_bars("2024-11-01", 24_000.0, 60, 1));
    store.merge("nifty_1m", &both).unwrap();
    let cov = store.coverage("nifty_1m").unwrap();
    let get = |day: NaiveDate| cov.iter().find(|c| c.day == day).unwrap().clone();
    assert!(get(d(2024, 1, 2)).full && !get(d(2024, 11, 1)).full);
    assert_eq!(full_days(&store, "nifty_1m").unwrap().into_iter().collect::<Vec<_>>(), [d(2024, 1, 2)]);
    assert_eq!(session_days(&store, "nifty_1m").unwrap().len(), 2);
}

#[test]
fn csv_round_trip() {
    let df = day_bars("2024-01-02", 21_700.0, 5, 1);
    let back = MinuteBars::from_csv(&df.to_csv()).unwrap();
    assert_eq!(back, df);
    let aware = MinuteBars::from_csv("ts,open,high,low,close\n2024-01-02T03:45:00+00:00,1,2,0.5,1.5\n").unwrap();
    assert_eq!(aware.ts[0], d(2024, 1, 2).and_hms_opt(9, 15, 0).unwrap());
    assert_eq!(aware.volume[0], 0.0);
}
