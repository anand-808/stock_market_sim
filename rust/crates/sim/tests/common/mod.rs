//! Shared helpers of the sim tests (tests/conftest.py).
#![allow(dead_code)]

use chrono::{NaiveDate, NaiveTime};
use dcore::clock::{combine, Dt};
use dcore::config::Settings;
use feeds::feeds::{BrokerFeed, SyntheticFeed, SyntheticOptions};
use quant::pricing::{price_chain_arc, PricedChain};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use strat::strategies::{build, StrategyBuild, StrategyTemplate};

pub fn cfg() -> Settings {
    Settings::default()
}

pub fn day(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).unwrap()
}

pub fn hm(h: u32, m: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, 0).unwrap()
}

/// `at(month, day, hh, mm)`: 2026 in the market zone.
pub fn at(month: u32, d: u32, hh: u32, mm: u32) -> Dt {
    combine(day(2026, month, d), hm(hh, mm), &cfg())
}

pub fn t0() -> Dt {
    at(11, 30, 10, 0)
}

pub const SIM_EXPIRIES: [(i32, u32, u32); 2] = [(2026, 12, 2), (2026, 12, 9)];

pub fn sim_expiries() -> Vec<NaiveDate> {
    SIM_EXPIRIES.iter().map(|&(y, m, d)| day(y, m, d)).collect()
}

/// `priced_at(when, spot, seed=3, vix=13)`.
pub fn priced_with(when: Dt, spot: f64, seed: i64, vix: f64) -> PricedChain {
    let mut feed = SyntheticFeed::new(SyntheticOptions {
        spot,
        vix,
        expiries: Some(sim_expiries()),
        move_spot: false,
        seed,
        cfg: cfg(),
        ..Default::default()
    });
    let frame = feed.fetch_frame(&when).unwrap();
    price_chain_arc(Arc::new(frame), &cfg(), Some(when), "black-76").unwrap()
}

pub fn priced_at(when: Dt, spot: f64) -> PricedChain {
    priced_with(when, spot, 3, 13.0)
}

pub fn p0() -> PricedChain {
    priced_at(t0(), 24000.0)
}

/// `build(template, priced)` (mid fills, one unit).
pub fn mk(template: &StrategyTemplate, priced: &PricedChain) -> StrategyBuild {
    build(template, priced, None, 1, None, "mid", &cfg()).unwrap()
}

pub fn mk_units(template: &StrategyTemplate, priced: &PricedChain, units: i64) -> StrategyBuild {
    build(template, priced, None, units, None, "mid", &cfg()).unwrap()
}

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// A fresh folder of its own under the temp dir (tmp_path).
pub fn tmp_dir(name: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("sim-tests-{}-{}-{}", std::process::id(), name, n));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

pub fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6 * b.abs().max(1e-12)
}
