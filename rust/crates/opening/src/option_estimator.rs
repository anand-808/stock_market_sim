//! Option prices for backtests and the algo: any Nifty option at any minute, estimated from Nifty and India VIX
//! (option_estimator.py).
//!
//! `IV(strike, minute) = ATM IV(days to expiry, VIX) x smile(standardised moneyness, days to expiry)`, priced
//! with Black-76 on the forward `spot x e^(carry x tau)`. Time to expiry is counted in trading time
//! ([`TradingClock`]). `expiry_calendar` gives the Nifty expiries for any day since 2015.
//!
//! Left out (offline research on pandas DataFrames of NSE closing chains): `load_eod_chain`,
//! `parity_forwards`, `_otm_ivs`, `_atm_by_chain`, `calibrate`, `ChainSurfaces.build/to_frame/save/load`
//! (Parquet), `validate_anchored` and `validate`.

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use dcore::model::Kind;
use dcore::num::{clip, ndtr, np_arange, np_interp, np_maximum, py_round, py_round0};
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

pub const YEAR_DAYS: f64 = 252.0;
pub const RATE: f64 = 0.065;
/// Share of a trading day's variance in the gap before its open.
pub const OVERNIGHT_SHARE: f64 = 0.37;
/// A non-trading calendar day, in trading days.
pub const WEEKEND_WEIGHT: f64 = 0.2;
/// Time-to-expiry buckets (trading days, upper bound inclusive) for the ATM IV fit.
pub const DTE_EDGES: [f64; 11] = [1.0, 2.0, 3.0, 4.0, 5.0, 7.0, 10.0, 15.0, 21.0, 30.0, 45.0];
/// Groups for the smile.
pub const SMILE_GROUPS: [f64; 5] = [1.0, 3.0, 5.0, 10.0, 45.0];

pub fn expiry_close() -> NaiveTime {
    NaiveTime::from_hms_opt(15, 30, 0).unwrap()
}

pub fn session_open() -> NaiveTime {
    NaiveTime::from_hms_opt(9, 15, 0).unwrap()
}

/// `X_GRID`: -5 to 5 by 0.25.
pub fn x_grid() -> Vec<f64> {
    np_arange(-5.0, 5.01, 0.25).into_iter().map(|x| py_round(x, 2)).collect()
}

/// Nifty weekly options began (first expiry 14 Feb 2019).
pub fn weekly_start() -> NaiveDate {
    NaiveDate::from_ymd_opt(2019, 2, 11).unwrap()
}

/// Nifty expiries moved from Thursday to Tuesday.
pub fn tuesday_start() -> NaiveDate {
    NaiveDate::from_ymd_opt(2025, 9, 1).unwrap()
}

fn wd(d: NaiveDate) -> u32 {
    d.weekday().num_days_from_monday()
}

/// `np.searchsorted(a, v)` (side left); NaN sorts last.
fn search_left(a: &[f64], v: f64) -> usize {
    if v.is_nan() {
        return a.len();
    }
    a.partition_point(|&x| x < v)
}

/// `np.clip(i, 0, n - 1)` for an index.
fn clip_index(i: usize, n: usize) -> usize {
    if n == 0 {
        0
    } else {
        i.min(n - 1)
    }
}

// ---- expiries ---------------------------------------------------------------------------------

/// Nifty option expiries between start and end, from the exchange's rules and the trading days given.
///
/// Weekly expiries since February 2019 (Thursday, Tuesday from September 2025), monthly (last Thursday, then
/// last Tuesday) before. An expiry that falls on a holiday moves to the trading day before.
pub fn expiry_calendar(trading_days: &[NaiveDate], start: Option<NaiveDate>, end: Option<NaiveDate>) -> Vec<NaiveDate> {
    let days: Vec<NaiveDate> = trading_days.iter().copied().collect::<BTreeSet<_>>().into_iter().collect();
    if days.is_empty() {
        return vec![];
    }
    let start = start.unwrap_or(days[0]);
    let end = end.unwrap_or(days[days.len() - 1] + Duration::days(70));
    let open_days: HashSet<NaiveDate> = days.iter().copied().collect();
    let last_known = days[days.len() - 1];
    let shift = |mut d: NaiveDate| -> NaiveDate {
        if d > last_known {
            while !dcore::clock::is_operating_day(d, &dcore::Holidays::new()) {
                d -= Duration::days(1);
            }
            return d;
        }
        while !open_days.contains(&d) && d >= days[0] {
            d -= Duration::days(1);
        }
        d
    };
    let mut out: BTreeSet<NaiveDate> = BTreeSet::new();
    let mut d = start - Duration::days(wd(start) as i64);
    while d <= end + Duration::days(7) {
        for w in [1i64, 3] {
            let day = d + Duration::days(w);
            let rule = if day >= tuesday_start() { 1 } else { 3 };
            if w != rule {
                continue;
            }
            if day >= weekly_start() || is_last_weekday_of_month(day) {
                out.insert(shift(day));
            }
        }
        d += Duration::days(7);
    }
    out.into_iter().filter(|e| start <= *e && *e <= end).collect()
}

pub fn is_last_weekday_of_month(day: NaiveDate) -> bool {
    (day + Duration::days(7)).month() != day.month()
}

/// The next `count` expiries still open at `now` (an expiry is open until 15:30 on its day).
pub fn next_expiries(calendar: &[NaiveDate], now: NaiveDateTime, count: usize) -> Vec<NaiveDate> {
    let today = now.date();
    let after_close = now.time() >= expiry_close();
    calendar.iter().copied().filter(|e| *e > today || (*e == today && !after_close)).take(count).collect()
}

/// Something that gives the time to an expiry in years (the algo's clock; tests stand in for it).
pub trait TauClock: Send + Sync {
    fn tau(&self, ts: NaiveDateTime, expiry: NaiveDate) -> f64;
}

/// Time to an expiry in trading time (years of 252 trading days).
///
/// Each trading day is one unit: OVERNIGHT_SHARE of it is the gap before its open, the rest is spread evenly
/// over the session (09:15 to 15:30). Every other calendar day (weekend, holiday) is WEEKEND_WEIGHT of a unit.
/// Days after the last known trading day count as trading days on weekdays (unless listed as holidays).
#[derive(Debug)]
pub struct TradingClock {
    pub days: HashSet<NaiveDate>,
    pub last: NaiveDate,
    pub first: NaiveDate,
    pub holidays: HashSet<NaiveDate>,
    pub w: f64,
    pub o: f64,
    cache: Mutex<HashMap<(NaiveDate, NaiveDate), f64>>,
}

impl TradingClock {
    pub fn new(trading_days: &[NaiveDate], weekend_weight: f64, overnight_share: f64, holidays: &[NaiveDate]) -> Self {
        let days: HashSet<NaiveDate> = trading_days.iter().copied().collect();
        TradingClock {
            last: days.iter().max().copied().unwrap_or(NaiveDate::MIN),
            first: days.iter().min().copied().unwrap_or(NaiveDate::MAX),
            days,
            holidays: holidays.iter().copied().collect(),
            w: weekend_weight,
            o: overnight_share,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// `TradingClock(days)` with the default weights and no holidays.
    pub fn with_days(trading_days: &[NaiveDate]) -> Self {
        Self::new(trading_days, WEEKEND_WEIGHT, OVERNIGHT_SHARE, &[])
    }

    /// `TradingClock(days, holidays=...)`.
    pub fn with_holidays(trading_days: &[NaiveDate], holidays: &[NaiveDate]) -> Self {
        Self::new(trading_days, WEEKEND_WEIGHT, OVERNIGHT_SHARE, holidays)
    }

    /// A clock on the regular sessions of the minute store (Muhurat and Saturday drills left out).
    pub fn from_store(holidays: &[NaiveDate]) -> Result<Self, String> {
        let ms = store::minute_store::MinuteStore::new(store::minute_store::default_store());
        let days = store::minute_store::session_days(&ms, dcore::underlyings::active().minute_series).map_err(|e| e.to_string())?;
        let days: Vec<NaiveDate> = days.into_iter().collect();
        Ok(Self::with_holidays(&days, holidays))
    }

    pub fn is_trading(&self, d: NaiveDate) -> bool {
        if self.first <= d && d <= self.last {
            return self.days.contains(&d);
        }
        wd(d) < 5 && !self.holidays.contains(&d)
    }

    /// Units of the whole days after `day` up to and including `expiry`.
    pub fn units_after(&self, day: NaiveDate, expiry: NaiveDate) -> f64 {
        if let Some(hit) = self.cache.lock().get(&(day, expiry)) {
            return *hit;
        }
        let mut hit = 0.0;
        let mut d = day + Duration::days(1);
        while d <= expiry {
            hit += if self.is_trading(d) { 1.0 } else { self.w };
            d += Duration::days(1);
        }
        self.cache.lock().insert((day, expiry), hit);
        hit
    }

    pub fn tau_at_close(&self, day: NaiveDate, expiry: NaiveDate) -> f64 {
        self.units_after(day, expiry) / YEAR_DAYS
    }

    /// Years of trading time from `ts` to 15:30 on `expiry`.
    pub fn tau_at(&self, ts: NaiveDateTime, expiry: NaiveDate) -> f64 {
        let d = ts.date();
        let t = ts.time();
        let nanos = t.num_seconds_from_midnight() as i64 * 1_000_000_000 + (t.nanosecond() as i64 % 1_000_000_000);
        let minutes = nanos as f64 / 60e9;
        let (open_m, close_m) = (555.0, 930.0);
        let frac = clip((close_m - minutes) / (close_m - open_m), 0.0, 1.0);
        if d > expiry {
            return 0.0;
        }
        let today = if self.is_trading(d) {
            if minutes < open_m {
                1.0
            } else {
                (1.0 - self.o) * frac
            }
        } else {
            0.0
        };
        let later = if d == expiry { 0.0 } else { self.units_after(d, expiry) };
        (today + later) / YEAR_DAYS
    }

    /// `tau` over an array of minutes.
    pub fn tau_many(&self, ts: &[NaiveDateTime], expiry: NaiveDate) -> Vec<f64> {
        ts.iter().map(|t| self.tau_at(*t, expiry)).collect()
    }
}

impl TauClock for TradingClock {
    fn tau(&self, ts: NaiveDateTime, expiry: NaiveDate) -> f64 {
        self.tau_at(ts, expiry)
    }
}

// ---- vectorised implied volatility --------------------------------------------------------------

/// One element of `pricing.black_76_value_array` (any strike).
#[inline]
pub fn b76(f: f64, strike: f64, t: f64, v: f64, rate: f64, kind: Kind) -> f64 {
    let disc = (-rate * np_maximum(t, 0.0)).exp();
    let live = t > 0.0 && v > 0.0;
    if live {
        let root = v * np_maximum(t, 1e-300).sqrt();
        let d1 = ((f / strike).ln() + 0.5 * root * root) / root;
        let d2 = d1 - root;
        match kind {
            Kind::Upper => disc * (f * ndtr(d1) - strike * ndtr(d2)),
            Kind::Lower => disc * (strike * ndtr(-d2) - f * ndtr(-d1)),
        }
    } else {
        match kind {
            Kind::Upper => disc * np_maximum(f - strike, 0.0),
            Kind::Lower => disc * np_maximum(strike - f, 0.0),
        }
    }
}

pub(crate) fn kind_of(is_call: bool) -> Kind {
    if is_call {
        Kind::Upper
    } else {
        Kind::Lower
    }
}

/// Black-76 implied volatility of one option (bisection between 0.1% and 500%); NaN where none fits.
pub fn implied_vol(price: f64, fwd: f64, strike: f64, tau: f64, is_call: bool, rate: f64, iterations: usize) -> f64 {
    let disc = (-rate * tau).exp();
    let intrinsic = disc * if is_call { np_maximum(fwd - strike, 0.0) } else { np_maximum(strike - fwd, 0.0) };
    let ceiling = disc * if is_call { fwd } else { strike };
    let ok = tau > 0.0 && price > intrinsic + 1e-9 && price < ceiling && fwd > 0.0 && strike > 0.0;
    let (mut lo, mut hi) = (1e-3, 5.0);
    let kind = kind_of(is_call);
    for _ in 0..iterations {
        let mid = 0.5 * (lo + hi);
        let val = b76(fwd, strike, tau, mid, rate, kind);
        if val > price {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    if ok {
        0.5 * (lo + hi)
    } else {
        f64::NAN
    }
}

/// `implied_vol` over arrays (all the same length) with the default rate and 64 iterations.
pub fn implied_vol_many(price: &[f64], fwd: &[f64], strike: &[f64], tau: &[f64], is_call: &[bool]) -> Vec<f64> {
    (0..price.len()).map(|i| implied_vol(price[i], fwd[i], strike[i], tau[i], is_call[i], RATE, 64)).collect()
}

// ---- the estimator ----------------------------------------------------------------------------

/// What the algo needs of a pricing model to pick a strike (the estimator; tests stand in for it).
pub trait StrikePicker: Send + Sync {
    fn strike_for_delta(&self, spot: f64, tau: f64, vix: f64, is_call: bool, target: f64, step: f64) -> f64;
    fn delta(&self, spot: f64, strike: f64, tau: f64, vix: f64, is_call: bool) -> f64;
}

#[derive(Clone, Debug, PartialEq)]
pub struct OptionEstimator {
    pub dte_edges: Vec<f64>,
    /// per DTE bucket: log ATM IV = a + b log VIX
    pub atm_a: Vec<f64>,
    pub atm_b: Vec<f64>,
    pub smile_groups: Vec<f64>,
    pub x_grid: Vec<f64>,
    /// per group: IV / ATM IV on x_grid
    pub smile: Vec<Vec<f64>>,
    /// forward = spot x exp(carry x tau)
    pub carry: f64,
    pub rate: f64,
    pub trained_on: Value,
    pub validation: Value,
}

impl Default for OptionEstimator {
    fn default() -> Self {
        OptionEstimator {
            dte_edges: DTE_EDGES.to_vec(),
            atm_a: vec![],
            atm_b: vec![],
            smile_groups: SMILE_GROUPS.to_vec(),
            x_grid: x_grid(),
            smile: vec![],
            carry: RATE,
            rate: RATE,
            trained_on: Value::Object(Map::new()),
            validation: Value::Object(Map::new()),
        }
    }
}

fn floats(v: Option<&Value>) -> Option<Vec<f64>> {
    v.and_then(|x| x.as_array()).map(|a| a.iter().map(|x| x.as_f64().unwrap_or(f64::NAN)).collect())
}

impl OptionEstimator {
    // -- IV and prices --

    pub fn atm_iv(&self, tau: f64, vix: f64) -> f64 {
        let dte = tau * YEAR_DAYS;
        let i = clip_index(search_left(&self.dte_edges, np_maximum(dte, 1.0) - 1e-9), self.atm_a.len());
        let (a, b) = (self.atm_a[i], self.atm_b[i]);
        (a + b * (np_maximum(vix, 1.0) / 100.0).ln()).exp()
    }

    pub fn smile_ratio(&self, x: f64, tau: f64) -> f64 {
        let dte = tau * YEAR_DAYS;
        let g = clip_index(search_left(&self.smile_groups, np_maximum(dte, 1.0) - 1e-9), self.smile.len());
        let grid = &self.x_grid;
        let xc = if x.is_nan() { x } else { clip(x, grid[0], grid[grid.len() - 1]) };
        np_interp(xc, grid, &self.smile[g])
    }

    pub fn forward(&self, spot: f64, tau: f64) -> f64 {
        spot * (self.carry * tau).exp()
    }

    pub fn iv(&self, spot: f64, strike: f64, tau: f64, vix: f64) -> f64 {
        let tau = np_maximum(tau, 1.0 / (YEAR_DAYS * 24.0 * 60.0));
        let atm = self.atm_iv(tau, vix);
        let fwd = self.forward(spot, tau);
        let x = (strike / fwd).ln() / (atm * tau.sqrt());
        atm * self.smile_ratio(x, tau)
    }

    /// Premium of a call (is_call true) or put.
    pub fn price(&self, spot: f64, strike: f64, tau: f64, vix: f64, is_call: bool) -> f64 {
        let live_tau = np_maximum(tau, 0.0);
        let iv = self.iv(spot, strike, np_maximum(live_tau, 1e-9), vix);
        let fwd = self.forward(spot, live_tau);
        b76(fwd, strike, live_tau, iv, self.rate, kind_of(is_call))
    }

    /// Delta by a small bump of the spot (the smile moves with it, as the estimator does).
    pub fn delta(&self, spot: f64, strike: f64, tau: f64, vix: f64, is_call: bool) -> f64 {
        let bump = spot * 1e-4;
        let up = self.price(spot + bump, strike, tau, vix, is_call);
        let dn = self.price(spot - bump, strike, tau, vix, is_call);
        (up - dn) / (2.0 * bump)
    }

    /// The listed strike (multiple of `step`) whose |delta| is nearest `target`.
    pub fn strike_for_delta(&self, spot: f64, tau: f64, vix: f64, is_call: bool, target: f64, step: f64) -> f64 {
        let centre = py_round0(spot / step) * step;
        let mut best: Option<(usize, f64)> = None;
        let mut strikes = Vec::with_capacity(81);
        for (n, k) in (-40i64..=40).enumerate() {
            let strike = centre + step * k as f64;
            strikes.push(strike);
            let d = self.delta(spot, strike, tau, vix, is_call).abs();
            let miss = (d - target).abs();
            // np.argmin: the first minimum, or the first NaN
            match best {
                Some((_, b)) if b.is_nan() => {}
                _ if miss.is_nan() => best = Some((n, miss)),
                None => best = Some((n, miss)),
                Some((_, b)) if miss < b => best = Some((n, miss)),
                _ => {}
            }
        }
        strikes[best.map(|b| b.0).unwrap_or(0)]
    }

    // -- storage --

    /// The stored form. The day edges and smile groups are whole numbers (Python keeps them as the ints of
    /// DTE_EDGES / SMILE_GROUPS or of the file), so whole values are written as ints.
    pub fn to_json(&self) -> Value {
        let whole = |v: &[f64]| -> Vec<Value> {
            v.iter().map(|x| if x.fract() == 0.0 && x.abs() < 1e15 { json!(*x as i64) } else { json!(x) }).collect()
        };
        json!({
            "dte_edges": whole(&self.dte_edges), "atm_a": self.atm_a, "atm_b": self.atm_b, "smile_groups": whole(&self.smile_groups),
            "x_grid": self.x_grid, "smile": self.smile, "carry": self.carry, "rate": self.rate,
            "trained_on": self.trained_on, "validation": self.validation,
        })
    }

    pub fn from_json(v: &Value) -> Result<Self, String> {
        let obj = v.as_object().ok_or("the estimator file is not an object")?;
        let known = ["dte_edges", "atm_a", "atm_b", "smile_groups", "x_grid", "smile", "carry", "rate", "trained_on", "validation"];
        if let Some(k) = obj.keys().find(|k| !known.contains(&k.as_str())) {
            return Err(format!("OptionEstimator.__init__() got an unexpected keyword argument '{k}'"));
        }
        let mut est = OptionEstimator::default();
        if let Some(x) = floats(obj.get("dte_edges")) {
            est.dte_edges = x;
        }
        if let Some(x) = floats(obj.get("atm_a")) {
            est.atm_a = x;
        }
        if let Some(x) = floats(obj.get("atm_b")) {
            est.atm_b = x;
        }
        if let Some(x) = floats(obj.get("smile_groups")) {
            est.smile_groups = x;
        }
        if let Some(x) = floats(obj.get("x_grid")) {
            est.x_grid = x;
        }
        if let Some(Value::Array(rows)) = obj.get("smile") {
            est.smile = rows.iter().map(|r| floats(Some(r)).unwrap_or_default()).collect();
        }
        if let Some(x) = obj.get("carry").and_then(|v| v.as_f64()) {
            est.carry = x;
        }
        if let Some(x) = obj.get("rate").and_then(|v| v.as_f64()) {
            est.rate = x;
        }
        if let Some(x) = obj.get("trained_on") {
            est.trained_on = x.clone();
        }
        if let Some(x) = obj.get("validation") {
            est.validation = x.clone();
        }
        Ok(est)
    }

    /// `save(path)`: indent 1, like the Python desk.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        std::fs::write(path, dcore::pyjson::py_dumps(&self.to_json(), Some(1)))
    }

    /// `OptionEstimator.load()`: the trained file shipped with the code (or on disk).
    pub fn load() -> Result<Self, String> {
        let v = dcore::trained::load_model_json("option_estimator").ok_or("trained/option_estimator.json not found")?;
        Self::from_json(&v)
    }

    pub fn load_path(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        Self::from_json(&v)
    }
}

impl StrikePicker for OptionEstimator {
    fn strike_for_delta(&self, spot: f64, tau: f64, vix: f64, is_call: bool, target: f64, step: f64) -> f64 {
        OptionEstimator::strike_for_delta(self, spot, tau, vix, is_call, target, step)
    }
    fn delta(&self, spot: f64, strike: f64, tau: f64, vix: f64, is_call: bool) -> f64 {
        OptionEstimator::delta(self, spot, strike, tau, vix, is_call)
    }
}

// ---- anchored surfaces: the previous close's real chain, moved with VIX and time ----------------

/// One expiry's IV surface at a close: ATM IV, the carry seen in its forward, and its smile on X_GRID.
#[derive(Clone, Debug, PartialEq)]
pub struct Surface {
    pub day: NaiveDate,
    pub expiry: NaiveDate,
    pub atm: f64,
    pub vix: f64,
    pub tau: f64,
    pub carry: f64,
    pub smile: Vec<f64>,
}

/// Real closing surfaces per (day, expiry), used as the starting point for the next day's prices.
///
/// For a minute on day D the surface of the last close before D is taken and moved to the minute: ATM IV
/// scales with the model's ATM IV for the new time to expiry and VIX, the smile keeps the close's shape. With
/// no surface for that expiry the plain model is used.
pub struct ChainSurfaces {
    pub est: OptionEstimator,
    pub surfaces: HashMap<(NaiveDate, NaiveDate), Surface>,
    pub days: Vec<NaiveDate>,
    pub clock: TradingClock,
    grid: Vec<f64>,
}

impl ChainSurfaces {
    pub fn new(est: OptionEstimator, surfaces: HashMap<(NaiveDate, NaiveDate), Surface>, clock: Option<TradingClock>) -> Self {
        let days: Vec<NaiveDate> = surfaces.keys().map(|k| k.0).collect::<BTreeSet<_>>().into_iter().collect();
        let clock = clock.unwrap_or_else(|| TradingClock::with_days(&days));
        ChainSurfaces { est, surfaces, days, clock, grid: x_grid() }
    }

    /// The surface of the last close strictly before `day` for this expiry.
    pub fn anchor(&self, day: NaiveDate, expiry: NaiveDate) -> Option<&Surface> {
        let mut i = self.days.partition_point(|d| *d < day) as i64 - 1;
        while i >= 0 {
            let d = self.days[i as usize];
            if let Some(s) = self.surfaces.get(&(d, expiry)) {
                return Some(s);
            }
            if (day - d).num_days() > 7 {
                return None;
            }
            i -= 1;
        }
        None
    }

    /// Premiums of one contract along a path of minutes of `day`.
    #[allow(clippy::too_many_arguments)]
    pub fn price_path(&self, day: NaiveDate, expiry: NaiveDate, ts: &[NaiveDateTime], spot: &[f64], vix: &[f64], strike: f64, is_call: bool) -> Vec<f64> {
        let tau = self.clock.tau_many(ts, expiry);
        match self.anchor(day, expiry) {
            None => (0..tau.len()).map(|i| self.est.price(spot[i], strike, tau[i], vix[i], is_call)).collect(),
            Some(s) => (0..tau.len()).map(|i| self.price_from_one(s, tau[i], spot[i], vix[i], strike, is_call)).collect(),
        }
    }

    pub fn price_from_one(&self, s: &Surface, tau: f64, spot: f64, vix: f64, strike: f64, is_call: bool) -> f64 {
        let est = &self.est;
        let live = np_maximum(tau, 1.0 / (YEAR_DAYS * 24.0 * 60.0));
        let scale = est.atm_iv(live, vix) / est.atm_iv(s.tau, s.vix);
        let atm = s.atm * scale;
        let fwd = spot * (s.carry * live).exp();
        let x = (strike / fwd).ln() / (atm * live.sqrt());
        let g = &self.grid;
        let xc = if x.is_nan() { x } else { clip(x, g[0], g[g.len() - 1]) };
        let ratio = np_interp(xc, g, &s.smile);
        let iv = atm * ratio;
        let tau0 = np_maximum(tau, 0.0);
        b76(fwd, strike, tau0, iv, est.rate, kind_of(is_call))
    }

    /// `price_from` over arrays of the same length.
    pub fn price_from(&self, s: &Surface, tau: &[f64], spot: &[f64], vix: &[f64], strike: &[f64], is_call: &[bool]) -> Vec<f64> {
        (0..tau.len()).map(|i| self.price_from_one(s, tau[i], spot[i], vix[i], strike[i], is_call[i])).collect()
    }
}
