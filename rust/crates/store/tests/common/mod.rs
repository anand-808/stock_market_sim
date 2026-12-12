//! Test helpers: the conftest fixtures, a temporary folder and a port of `feeds.SyntheticFeed` (the feed the
//! Python tests capture from; it lives with the feeds, outside this crate).
#![allow(dead_code)]

use chrono::{Duration, NaiveDate, NaiveTime};
use dcore::clock::{combine, is_operating_day, localize, tau_years, Dt, Holidays};
use dcore::model::{ChainFrame, ChainRow, Kind};
use dcore::num::{norm_cdf, py_max, py_round, py_round0};
use dcore::pyrand::PyRandom;
use dcore::Settings;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use store::telemetry::{Feed, FeedError};

pub fn cfg() -> Settings {
    Settings::default()
}

pub fn next_operating(start: NaiveDate) -> NaiveDate {
    let mut day = start;
    while !is_operating_day(day, &Holidays::new()) {
        day += Duration::days(1);
    }
    day
}

pub fn session_day() -> NaiveDate {
    next_operating(NaiveDate::from_ymd_opt(2026, 11, 30).unwrap())
}

pub fn at_day(day: NaiveDate, hh: u32, mm: u32, ss: u32) -> Dt {
    combine(day, NaiveTime::from_hms_opt(hh, mm, ss).unwrap(), &cfg())
}

pub fn now() -> Dt {
    at_day(session_day(), 10, 30, 0)
}

pub fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

/// A folder removed when dropped (pytest's tmp_path).
pub struct TempDir(pub PathBuf);

static COUNTER: AtomicUsize = AtomicUsize::new(0);

impl TempDir {
    pub fn new(tag: &str) -> TempDir {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos();
        let p = std::env::temp_dir().join(format!("store-test-{tag}-{}-{n}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    pub fn db(&self, name: &str) -> String {
        self.join(name).to_string_lossy().into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn black_76(fwd: f64, strike: f64, tau: f64, iv: f64, rate: f64, kind: Kind) -> f64 {
    let intrinsic = match kind {
        Kind::Upper => py_max(fwd - strike, 0.0),
        Kind::Lower => py_max(strike - fwd, 0.0),
    };
    if tau <= 0.0 || iv <= 0.0 {
        return (-rate * py_max(tau, 0.0)).exp() * intrinsic;
    }
    let disc = (-rate * tau).exp();
    let s = iv * tau.sqrt();
    let d1 = ((fwd / strike).ln() + 0.5 * iv * iv * tau) / s;
    let d2 = d1 - s;
    match kind {
        Kind::Upper => disc * (fwd * norm_cdf(d1) - strike * norm_cdf(d2)),
        Kind::Lower => disc * (strike * norm_cdf(-d2) - fwd * norm_cdf(-d1)),
    }
}

/// `feeds.SyntheticFeed` with its default shape (IV smile, Black-76 values, OI with a wall and a trough).
pub struct SyntheticFeed {
    pub spot: f64,
    pub vix: f64,
    pub fixed_expiries: Option<Vec<NaiveDate>>,
    pub expiry_lead_days: Vec<i64>,
    pub strike_step: f64,
    pub strikes_each_side: i64,
    pub slope: f64,
    pub curvature: f64,
    pub wall_steps: f64,
    pub trough_steps: f64,
    pub rate: f64,
    pub price_tick: f64,
    pub move_spot: bool,
    pub cfg: Settings,
    pub realized_ratio: f64,
    pub rng: PyRandom,
    oi: HashMap<(NaiveDate, i64, Kind), f64>,
    last_ts: Option<Dt>,
    us_close: f64,
    pub feed_name: String,
    /// Headlines to answer `fetch_news` with (a "wire" feed in the news tests).
    pub news: Option<Box<dyn Fn(&Dt) -> Vec<serde_json::Value> + Send>>,
}

impl SyntheticFeed {
    pub fn new(seed: i64, move_spot: bool) -> Self {
        let cfg = cfg();
        SyntheticFeed {
            spot: 24000.0,
            vix: 13.0,
            fixed_expiries: None,
            expiry_lead_days: vec![2, 9],
            strike_step: 50.0,
            strikes_each_side: 20,
            slope: -0.6,
            curvature: 3.0,
            wall_steps: 4.0,
            trough_steps: -6.0,
            rate: cfg.carry_rate,
            price_tick: 0.05,
            move_spot,
            cfg,
            realized_ratio: 1.0,
            rng: PyRandom::new(seed),
            oi: HashMap::new(),
            last_ts: None,
            us_close: 6000.0,
            feed_name: "synthetic".into(),
            news: None,
        }
    }

    pub fn with_spot(mut self, spot: f64) -> Self {
        self.spot = spot;
        self
    }

    pub fn expiries_for(&self, now: &Dt) -> Vec<NaiveDate> {
        if let Some(e) = &self.fixed_expiries {
            let mut e = e.clone();
            e.sort();
            return e;
        }
        let mut out = vec![];
        for lead in &self.expiry_lead_days {
            let day = next_operating(now.date_naive() + Duration::days(*lead));
            out.push(day);
        }
        out.sort();
        out.dedup();
        out
    }

    fn iv_for(&self, strike: f64, fwd: f64) -> f64 {
        let k = (strike / fwd).ln();
        py_max(0.03, self.vix / 100.0 + self.slope * k + self.curvature * k * k)
    }

    fn tick_round(&self, value: f64) -> f64 {
        py_max(self.price_tick, py_round0(value / self.price_tick) * self.price_tick)
    }

    fn oi_level(&self, strike: f64, kind: Kind, central: f64) -> f64 {
        let dist = (strike - central) / self.strike_step;
        let bell = (-0.5 * (dist / 8.0).powi(2)).exp();
        let (side, bump) = match kind {
            Kind::Upper => (if dist >= 0.0 { 1.0 } else { 0.45 }, 1.6 * (-0.5 * ((dist - self.wall_steps) / 1.2).powi(2)).exp()),
            Kind::Lower => (if dist <= 0.0 { 1.0 } else { 0.45 }, 1.4 * (-0.5 * ((dist - self.trough_steps) / 1.2).powi(2)).exp()),
        };
        1_000_000.0 * (0.3 + bell * side + bump)
    }

    pub fn frame(&mut self, now: &Dt) -> ChainFrame {
        let now = localize(*now, &self.cfg);
        if self.move_spot {
            if let Some(last) = self.last_ts {
                let years = py_max(dcore::clock::seconds_between(&now, &last), 0.0) / (365.0 * 86400.0);
                self.spot *= (self.rng.gauss(0.0, 1.0) * self.vix / 100.0 * self.realized_ratio * years.sqrt()).exp();
            }
        }
        self.last_ts = Some(now);
        let unit = self.cfg.unit_multiple as f64;
        let central = py_round0(self.spot / self.strike_step) * self.strike_step;
        let expiries = self.expiries_for(&now);
        let mut rows = vec![];
        let mut fwd = self.spot;
        for (h_index, expiry) in expiries.iter().enumerate() {
            let tau = tau_years(&now, *expiry, &self.cfg);
            fwd = self.spot * (self.rate * tau).exp();
            for i in -self.strikes_each_side..=self.strikes_each_side {
                let strike = central + i as f64 * self.strike_step;
                let iv = self.iv_for(strike, fwd);
                for kind in [Kind::Upper, Kind::Lower] {
                    let fair = black_76(fwd, strike, tau, iv, self.rate, kind);
                    let ltp = self.tick_round(fair);
                    let half = self.tick_round(0.004 * fair);
                    let key = (*expiry, dcore::model::strike_key(strike), kind);
                    let level = self.oi_level(strike, kind, central) * if h_index == 0 { 1.0 } else { 0.5 };
                    let prev = self.oi.get(&key).copied();
                    let oi = match prev {
                        Some(p) if self.move_spot => py_max(0.0, p * (1.0 + 0.03 * self.rng.uniform(-1.0, 1.0))),
                        _ => level * (1.0 + 0.05 * self.rng.uniform(-1.0, 1.0)),
                    };
                    let oi = py_round0(oi / unit) * unit;
                    self.oi.insert(key, oi);
                    let volume = py_round0(oi * (0.5 + self.rng.random()) * (-(strike - fwd).abs() / (6.0 * self.strike_step)).exp());
                    let mut row = ChainRow::new(*expiry, strike, kind);
                    row.ltp = ltp;
                    row.bid = py_max(self.price_tick, ltp - half);
                    row.ask = ltp + half;
                    row.bid_qty = unit * self.rng.randint(1, 40) as f64;
                    row.ask_qty = unit * self.rng.randint(1, 40) as f64;
                    row.volume = volume;
                    row.oi = oi;
                    row.iv = iv;
                    rows.push(row);
                }
            }
        }
        let mut f = ChainFrame::new(now, py_round(self.spot, 2));
        f.rows = rows;
        f.futures = py_round(fwd, 2);
        f.vix = self.vix;
        f.source = self.feed_name.clone();
        f
    }
}

impl Feed for SyntheticFeed {
    fn name(&self) -> String {
        self.feed_name.clone()
    }

    fn fetch_frame(&mut self, now: &Dt) -> Result<ChainFrame, FeedError> {
        Ok(self.frame(now))
    }

    fn fetch_global_cues(&mut self, _now: &Dt) -> Option<Vec<(String, f64)>> {
        self.us_close *= self.rng.gauss(0.0, 0.01).exp();
        Some(vec![
            ("gift_nifty".into(), py_round(self.spot * (1.0 + self.rng.gauss(0.0, 0.002)), 2)),
            ("us_close".into(), py_round(self.us_close, 2)),
        ])
    }

    fn fetch_news(&mut self, now: &Dt) -> Option<Vec<serde_json::Value>> {
        self.news.as_ref().map(|f| f(now))
    }
}
