//! Step 25: a strategy ranker trained on history ("which strategy now?") (ranker.py).
//!
//! Every session of the shipped Nifty/VIX history is replayed: each strategy is built on a chain priced from that
//! close and VIX and managed the way the desk manages it; the label is the result as a share of the capital the
//! trade ties up. Features are the day's (VIX, realised volatility, moves, regime, sessions to expiry, events) and
//! the strategy's own exposures. The model is the premium model's StagedTrees.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use chrono::{Duration, NaiveDate};
use dcore::clock::{combine, date_iso, localize, parse_date, weekday, Dt};
use dcore::config::Settings;
use dcore::costs::CostModel;
use dcore::model::{Event, Kind};
use dcore::num::{np_mean, np_std, py_max, py_min};
use dcore::pyjson::fnum;
use decide::picker::{PickerRules, Situation};
use feeds::feeds::{BrokerFeed, SyntheticFeed, SyntheticOptions};
use once_cell::sync::OnceCell;
use quant::pricing::{price_chain, PricedChain};
use quant::util::{day10, Bar};
use quant::volatility::rule_regime_default;
use serde_json::{json, Map, Value};
use strat::strategies::{
    build, exit_levels, extremes, is_plain_buy, margin_estimate, payoff_today, Leg, PayoffOpts, StrategyBuild,
    FULL_LIBRARY,
};

use crate::premium_model::{Matrix, StagedTrees, TreeParams};
use crate::suggest::{fit as rule_fit, holding_view, profile, Profile};

/// Nifty weekly expiry moved from Thursday to Tuesday.
pub fn tuesday_from() -> NaiveDate {
    NaiveDate::from_ymd_opt(2025, 9, 1).expect("date")
}
pub const SMILE_SLOPE: f64 = -0.6;
pub const SMILE_CURVE: f64 = 3.0;
pub const YEAR: f64 = 365.0;

pub const DAY_FEATURES: [&str; 20] = [
    "vix", "vix_chg1", "vix_chg5", "vix_rank", "rv5", "rv20", "rv60", "vrp5", "vrp20", "ret1_z", "ret5_z", "ret20_z",
    "ma20_gap", "range", "gap", "regime_trending", "regime_stressed", "sessions_left", "weekday", "event_ahead",
];
pub const STRATEGY_FEATURES: [&str; 12] = [
    "buying", "credit", "defined_risk", "legs", "direction", "volatility", "big_move", "theta_share", "premium_share",
    "max_loss_share", "max_profit_share", "width",
];
pub const N_DAY: usize = DAY_FEATURES.len();
pub const N_FEATURES: usize = N_DAY + STRATEGY_FEATURES.len();

/// `FEATURES` (day features then strategy features).
pub fn features() -> Vec<&'static str> {
    DAY_FEATURES.iter().chain(STRATEGY_FEATURES.iter()).copied().collect()
}

fn feature_index(name: &str) -> Option<usize> {
    DAY_FEATURES.iter().chain(STRATEGY_FEATURES.iter()).position(|f| *f == name)
}

fn day_of(bar: &Bar) -> NaiveDate {
    parse_date(day10(&bar.day)).expect("bar day")
}

/// Index of the weekly expiry after day t (the Thursday, Tuesday from September 2025, after it, or the last
/// session before that when it is a holiday). Bank Nifty: its next real expiry after day t (weekly to Nov 2024,
/// monthly since), from the bhavcopy calendar.
pub fn expiry_index(days: &[NaiveDate], t: usize) -> Option<usize> {
    if !dcore::underlyings::active().is_nifty() {
        return calendar_expiry_index(days, t);
    }
    let d = days[t];
    let wd: i64 = if d >= tuesday_from() { 1 } else { 3 };
    let mut ahead = (wd - weekday(d) as i64).rem_euclid(7);
    if ahead == 0 {
        ahead = 7;
    }
    let mut nominal = d + Duration::days(ahead);
    for _ in 0..3 {
        let i = days.partition_point(|x| *x <= nominal) as i64 - 1;
        if i > t as i64 {
            return if nominal <= days[days.len() - 1] { Some(i as usize) } else { None };
        }
        nominal += Duration::days(7);
    }
    None
}

type CalendarKey = (NaiveDate, NaiveDate, usize);
static CAL: once_cell::sync::Lazy<parking_lot::Mutex<std::collections::HashMap<CalendarKey, Arc<Vec<NaiveDate>>>>> =
    once_cell::sync::Lazy::new(|| parking_lot::Mutex::new(std::collections::HashMap::new()));

/// `_calendar_expiry_index`: the session index of the first expiry of the process's index (Bank Nifty, Sensex,
/// Fin Nifty, Midcap Select, Next 50) strictly after day t.
pub fn calendar_expiry_index(days: &[NaiveDate], t: usize) -> Option<usize> {
    let (first, last) = (days[0], days[days.len() - 1]);
    let key = (first, last, days.len());
    let cal = {
        let mut map = CAL.lock();
        Arc::clone(map.entry(key).or_insert_with(|| {
            Arc::new(dcore::underlyings::expiry_calendar(dcore::underlyings::active(), days, Some(first), Some(last + Duration::days(60))))
        }))
    };
    let k = cal.partition_point(|e| *e <= days[t]); // first expiry strictly after day t
    if k >= cal.len() || cal[k] > last {
        return None;
    }
    let i = days.partition_point(|d| *d <= cal[k]) as i64 - 1;
    if i > t as i64 {
        Some(i as usize)
    } else {
        None
    }
}

pub fn smile_iv(strike: f64, fwd: f64, vix: f64) -> f64 {
    let k = (strike / fwd).ln();
    py_max(0.03, vix / 100.0 + SMILE_SLOPE * k + SMILE_CURVE * k * k)
}

// --------------------------------------------------------------------------------------------
// Features known at the close
// --------------------------------------------------------------------------------------------

/// (close, vix, log return) series of the bars.
pub struct Series {
    pub close: Vec<f64>,
    pub vix: Vec<f64>,
    pub r: Vec<f64>,
}

pub fn series(bars: &[Bar]) -> Series {
    let close: Vec<f64> = bars.iter().map(|b| b.close).collect();
    let vix = bars
        .iter()
        .map(|b| match b.vix_close {
            Some(v) if v != 0.0 => v,
            _ => f64::NAN,
        })
        .collect();
    let mut r = vec![f64::NAN];
    for i in 1..close.len() {
        r.push(close[i].ln() - close[i - 1].ln());
    }
    Series { close, vix, r }
}

/// The day's features (DAY_FEATURES in order) with the trend z, the regime and the expiry index.
#[derive(Clone, Debug, PartialEq)]
pub struct DayFeatures {
    pub values: [f64; N_DAY],
    pub trend_z: f64,
    pub regime: String,
    pub expiry: Option<usize>,
}

impl DayFeatures {
    pub fn get(&self, name: &str) -> f64 {
        match DAY_FEATURES.iter().position(|f| *f == name) {
            Some(i) => self.values[i],
            None => f64::NAN,
        }
    }
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        for (k, v) in DAY_FEATURES.iter().zip(self.values) {
            m.insert((*k).into(), fnum(v));
        }
        m.insert("_trend_z".into(), fnum(self.trend_z));
        m.insert("_regime".into(), json!(self.regime));
        if let Some(e) = self.expiry {
            m.insert("_expiry".into(), json!(e));
        }
        Value::Object(m)
    }
}

fn std0(a: &[f64]) -> f64 {
    np_std(a, 0)
}

pub fn features_at(bars: &[Bar], s: &Series, t: usize, sessions_left: i64, regime: &str, event_ahead: bool) -> Option<DayFeatures> {
    let (close, vix, r) = (&s.close, &s.vix, &s.r);
    if t < 260 || !vix[t].is_finite() || !vix[t - 5].is_finite() || !vix[t - 1].is_finite() {
        return None;
    }
    let rv = |n: usize| std0(&r[t + 1 - n..t + 1]) * 252f64.sqrt();
    let mut sd = std0(&r[t - 59..t + 1]);
    if sd == 0.0 {
        sd = 1e-9;
    }
    let year: Vec<f64> = vix[t - 250..t + 1].iter().copied().filter(|v| v.is_finite()).collect();
    let trend_z = (close[t] / close[t - 5]).ln() / (sd * 5f64.sqrt());
    let vix_rank = if year.is_empty() {
        f64::NAN
    } else {
        np_mean(&year.iter().map(|y| if *y <= vix[t] { 1.0 } else { 0.0 }).collect::<Vec<_>>())
    };
    let (rv5, rv20, rv60) = (rv(5), rv(20), rv(60));
    let values = [
        vix[t],
        vix[t] - vix[t - 1],
        vix[t] - vix[t - 5],
        vix_rank,
        rv5,
        rv20,
        rv60,
        vix[t] / 100.0 - rv5,
        vix[t] / 100.0 - rv20,
        r[t] / sd,
        trend_z,
        (close[t] / close[t - 20]).ln() / (sd * 20f64.sqrt()),
        close[t] / np_mean(&close[t - 19..t + 1]) - 1.0,
        (bars[t].high - bars[t].low) / close[t],
        bars[t].open / close[t - 1] - 1.0,
        if regime == "trending" { 1.0 } else { 0.0 },
        if regime == "stressed" { 1.0 } else { 0.0 },
        sessions_left as f64,
        weekday(day_of(&bars[t])) as f64,
        if event_ahead { 1.0 } else { 0.0 },
    ];
    Some(DayFeatures { values, trend_z, regime: regime.to_string(), expiry: None })
}

fn major_days(events: &[Event]) -> Vec<NaiveDate> {
    let mut out: Vec<NaiveDate> = events.iter().filter(|e| e.importance >= 3).map(|e| e.day).collect();
    out.sort();
    out
}

/// One entry per bar (None where the history is too short, the VIX is missing or no expiry follows).
pub fn day_feature_table(bars: &[Bar], events: &[Event]) -> Vec<Option<DayFeatures>> {
    let days: Vec<NaiveDate> = bars.iter().map(day_of).collect();
    let s = series(bars);
    let regimes = rule_regime_default(bars);
    let major = major_days(events);
    let mut out = Vec::with_capacity(bars.len());
    for t in 0..bars.len() {
        let f = expiry_index(&days, t).and_then(|e| {
            let regime = regimes.get(&bars[t].day).copied().unwrap_or("calm");
            let ahead = major.iter().any(|x| days[t] < *x && *x <= days[e]);
            features_at(bars, &s, t, (e - t) as i64, regime, ahead).map(|mut f| {
                f.expiry = Some(e);
                f
            })
        });
        out.push(f);
    }
    out
}

/// The session's open, high and low so far (each None when unknown).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TodayBar {
    pub open: Option<f64>,
    pub high: Option<f64>,
    pub low: Option<f64>,
}

/// `float(x or default)`.
fn or_value(x: Option<f64>, default: f64) -> f64 {
    match x {
        Some(v) if v != 0.0 => v,
        _ => default,
    }
}

/// The day's features now: the stored daily bars before today plus today's bar so far, the live spot and VIX as
/// its close. None with fewer than 261 bars before today, or no spot or VIX.
#[allow(clippy::too_many_arguments)]
pub fn live_features(
    bars: &[Bar],
    spot: f64,
    vix: f64,
    now: &Dt,
    expiry: NaiveDate,
    sessions_left: i64,
    events: &[Event],
    today: Option<&TodayBar>,
) -> Option<DayFeatures> {
    let day = now.date_naive();
    let before: Vec<&Bar> = bars.iter().filter(|b| day_of(b) < day).collect();
    if before.len() < 261 || spot == 0.0 || vix == 0.0 {
        return None;
    }
    let prev = before[before.len() - 1].close;
    let today = today.copied().unwrap_or_default();
    let bar = Bar {
        day: date_iso(day),
        open: or_value(today.open, prev),
        close: spot,
        high: py_max(or_value(today.high, spot), spot),
        low: py_min(or_value(today.low, spot), spot),
        vix_close: Some(vix),
        source: String::new(),
    };
    let start = before.len().saturating_sub(300);
    let mut rows: Vec<Bar> = before[start..].iter().map(|b| (*b).clone()).collect();
    rows.push(bar);
    let regime = rule_regime_default(&rows).get(&date_iso(day)).copied().unwrap_or("calm");
    let ahead = major_days(events).iter().any(|x| day < *x && *x <= expiry);
    let s = series(&rows);
    features_at(&rows, &s, rows.len() - 1, sessions_left, regime, ahead)
}

/// STRATEGY_FEATURES in order. An Err is Python's ValueError (legs on several expiries).
pub fn strategy_features(b: &StrategyBuild, p: &Profile, capital: f64, family: &str, spot: f64) -> Result<[f64; 12], String> {
    let (mp, ml) = extremes(b)?;
    let strikes: Vec<f64> = b.legs.iter().map(|c| c.strike).collect();
    let smax = strikes.iter().copied().fold(f64::NEG_INFINITY, py_max);
    let smin = strikes.iter().copied().fold(f64::INFINITY, py_min);
    Ok([
        if family == "buying" { 1.0 } else { 0.0 },
        if b.net_premium() > 0.0 { 1.0 } else { 0.0 },
        if p.defined_risk { 1.0 } else { 0.0 },
        b.legs.len() as f64,
        p.direction(),
        p.volatility(),
        p.big_move(),
        p.theta / p.scale(),
        b.net_premium() / capital,
        if ml.is_finite() { py_max(ml / capital, -20.0) } else { -20.0 },
        if mp.is_finite() { py_min(mp / capital, 20.0) } else { 20.0 },
        (smax - smin) / spot,
    ])
}

/// What the trade ties up: the premium for a plain buy; otherwise what a broker blocks, never less than the most
/// it can lose.
pub fn capital_of(b: &StrategyBuild, spot: f64, tau: f64, rate: f64, cfg: &Settings) -> f64 {
    let premium = py_max(-b.net_premium(), 0.0);
    if is_plain_buy(b) {
        return py_max(premium, 1.0);
    }
    let ml = extremes(b).map(|x| x.1).unwrap_or(f64::NAN);
    let worst = if ml.is_finite() && ml > -1e7 { -ml } else { 0.0 };
    let total = margin_estimate(b, spot, tau, rate, cfg, None).broker_total;
    py_max(py_max(py_max(total, premium), worst), 1.0)
}

// --------------------------------------------------------------------------------------------
// Rows
// --------------------------------------------------------------------------------------------

/// One row: a strategy on a day, with its result (replays) and its features (FEATURES order; NaN when absent).
#[derive(Clone, Debug, PartialEq)]
pub struct FeatureRow {
    pub day: String,
    pub key: String,
    pub ret: f64,
    pub pnl: f64,
    pub capital: f64,
    pub exit: String,
    pub rule_fit: f64,
    pub values: [f64; N_FEATURES],
}

impl FeatureRow {
    pub fn new(key: &str) -> FeatureRow {
        FeatureRow {
            day: String::new(),
            key: key.to_string(),
            ret: f64::NAN,
            pnl: f64::NAN,
            capital: f64::NAN,
            exit: String::new(),
            rule_fit: f64::NAN,
            values: [f64::NAN; N_FEATURES],
        }
    }
    pub fn day_from(&mut self, f: &DayFeatures) {
        self.values[..N_DAY].copy_from_slice(&f.values);
    }
    pub fn strategy_from(&mut self, s: &[f64; 12]) {
        self.values[N_DAY..].copy_from_slice(s);
    }
    pub fn get(&self, name: &str) -> f64 {
        feature_index(name).map(|i| self.values[i]).unwrap_or(f64::NAN)
    }
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("day".into(), json!(self.day));
        m.insert("key".into(), json!(self.key));
        m.insert("ret".into(), fnum(self.ret));
        m.insert("pnl".into(), fnum(self.pnl));
        m.insert("capital".into(), fnum(self.capital));
        m.insert("exit".into(), json!(self.exit));
        m.insert("rule_fit".into(), fnum(self.rule_fit));
        for (k, v) in features().into_iter().zip(self.values) {
            m.insert(k.into(), fnum(v));
        }
        Value::Object(m)
    }
}

/// The feature matrix of rows (non-finite values as NaN).
pub fn matrix(rows: &[FeatureRow], names: &[String]) -> Matrix {
    let idx: Vec<Option<usize>> = names.iter().map(|n| feature_index(n)).collect();
    let mut m = Matrix::new(names.len());
    let mut row = vec![0.0; names.len()];
    for r in rows {
        for (dst, i) in row.iter_mut().zip(&idx) {
            let v = i.map(|i| r.values[i]).unwrap_or(f64::NAN);
            *dst = if v.is_finite() { v } else { f64::NAN };
        }
        m.push(&row);
    }
    m
}

// --------------------------------------------------------------------------------------------
// Replay
// --------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub pnl: f64,
    pub capital: f64,
    pub exit_session: usize,
    pub reason: &'static str,
}

impl Outcome {
    pub fn ret(&self) -> f64 {
        self.pnl / self.capital
    }
}

/// value_at(b, day, spot, vix, tau_entry) -> P and L before costs, or None (the VIX smile instead).
pub type ValueAt<'a> = &'a dyn Fn(&StrategyBuild, NaiveDate, f64, f64, f64) -> Option<f64>;

/// Hold a built strategy along `path` [(day, spot, vix), ...] after the entry close.
#[allow(clippy::too_many_arguments)]
pub fn manage(
    b: &StrategyBuild,
    family: &str,
    path: &[(NaiveDate, f64, f64)],
    entry_day: NaiveDate,
    expiry_day: NaiveDate,
    rate: f64,
    cfg: &Settings,
    costs: &CostModel,
    value_at: Option<ValueAt>,
) -> Result<Outcome, String> {
    let tau0 = (expiry_day - entry_day).num_days().max(0) as f64 / YEAR;
    let trip = costs.round_trip(&b.legs, b.multiple);
    let capital = capital_of(b, b.spot_at_build, tau0, rate, cfg);
    let default_value = |day: NaiveDate, spot: f64, vix: f64, tau_entry: f64| {
        let ahead = (day - entry_day).num_days() as f64;
        let tau_j = py_max(tau_entry - ahead / YEAR, 0.0);
        let ratio = (rate * tau_j).exp();
        let iv_for = |c: &Leg| smile_iv(c.strike, spot * ratio, vix);
        payoff_today(
            b,
            &[spot],
            tau_entry,
            rate,
            &PayoffOpts { iv_for: Some(&iv_for), futures_ratio: Some(ratio), days_ahead: ahead, ..Default::default() },
        )[0]
    };
    let worth = |day: NaiveDate, spot: f64, vix: f64| {
        let v = value_at.and_then(|f| f(b, day, spot, vix, tau0));
        v.unwrap_or_else(|| default_value(day, spot, vix, tau0))
    };
    if family == "buying" {
        let (day, spot, vix) = path[0];
        return Ok(Outcome { pnl: worth(day, spot, vix) - trip, capital, exit_session: 1, reason: "next close" });
    }
    let levels = exit_levels(b, cfg)?;
    for (j, &(day, spot, vix)) in path.iter().enumerate() {
        let j = j + 1;
        let gd = worth(day, spot, vix) - trip;
        if day >= expiry_day {
            return Ok(Outcome { pnl: gd, capital, exit_session: j, reason: "expiry" });
        }
        if gd <= levels.sl_gd {
            return Ok(Outcome { pnl: gd, capital, exit_session: j, reason: "stop" });
        }
        if gd >= levels.target_gd {
            return Ok(Outcome { pnl: gd, capital, exit_session: j, reason: "target" });
        }
    }
    let (day, spot, vix) = path[path.len() - 1];
    Ok(Outcome { pnl: worth(day, spot, vix) - trip, capital, exit_session: path.len(), reason: "expiry" })
}

/// The synthetic feed's chain at the close of `day` around this spot and VIX, priced.
pub fn synthetic_priced(spot: f64, vix: f64, day: NaiveDate, expiry: NaiveDate, cfg: &Settings, seed: i64) -> Result<PricedChain, String> {
    let when = localize(combine(day, cfg.market_close, cfg), cfg);
    let mut feed = SyntheticFeed::new(SyntheticOptions {
        spot,
        vix,
        expiries: Some(vec![expiry, expiry + Duration::days(7)]),
        move_spot: false,
        seed,
        strikes_each_side: 30,
        cfg: cfg.clone(),
        ..Default::default()
    });
    let frame = feed.fetch_frame(&when).map_err(|e| format!("{e:?}"))?;
    price_chain(&frame, cfg, Some(when), "black-76")
}

/// Rows (one per strategy) for the decision at the close of bars[t]: built on `priced` (a real chain) and
/// valued with `value_at` when given, else on the synthetic chain and the VIX smile.
pub fn replay_day(
    bars: &[Bar],
    t: usize,
    feats: &DayFeatures,
    cfg: &Settings,
    keys: Option<&[String]>,
    priced: Option<&PricedChain>,
    value_at: Option<ValueAt>,
) -> Result<Vec<FeatureRow>, String> {
    let e = feats.expiry.ok_or("features without an expiry")?;
    let days: Vec<NaiveDate> = bars.iter().map(day_of).collect();
    let spot = bars[t].close;
    let vix = bars[t].vix_close.unwrap_or(f64::NAN);
    if !(t + 1..=e).all(|j| matches!(bars[j].vix_close, Some(v) if v != 0.0)) {
        return Ok(vec![]);
    }
    let own;
    let priced = match priced {
        Some(p) => p,
        None => match synthetic_priced(spot, vix, days[t], days[e], cfg, t as i64) {
            Ok(p) => {
                own = p;
                &own
            }
            Err(_) => return Ok(vec![]),
        },
    };
    let expiry = days[e];
    if !priced.expiries().contains(&expiry) {
        return Ok(vec![]);
    }
    let costs = CostModel::from_settings(cfg);
    let path: Vec<(NaiveDate, f64, f64)> =
        (t + 1..=e).map(|j| (days[j], bars[j].close, bars[j].vix_close.unwrap_or(f64::NAN))).collect();
    let s = rule_situation(feats, spot, vix, None);
    let all_keys: Vec<String>;
    let keys: &[String] = match keys {
        Some(k) if !k.is_empty() => k,
        _ => {
            all_keys = FULL_LIBRARY.keys().cloned().collect();
            &all_keys
        }
    };
    let mut rows = vec![];
    for key in keys {
        let template = &FULL_LIBRARY[key.as_str()];
        let Ok(b) = build(template, priced, Some(expiry), 1, None, "mid", cfg) else { continue };
        let (mv, hold_days) = holding_view(&template.family, (e - t) as i64, feats.get("rv20"));
        let p = profile(&b, priced, mv, hold_days)?;
        let out = manage(&b, &template.family, &path, days[t], expiry, priced.rate, cfg, &costs, value_at)?;
        let f = rule_fit(&p, &s, &template.family, (e - t) as i64, 300.0);
        let mut row = FeatureRow::new(key);
        row.day = bars[t].day.clone();
        row.ret = out.ret();
        row.pnl = out.pnl;
        row.capital = out.capital;
        row.exit = out.reason.into();
        row.rule_fit = f.score;
        row.day_from(feats);
        row.strategy_from(&strategy_features(&b, &p, out.capital, &template.family, spot)?);
        rows.push(row);
    }
    Ok(rows)
}

// --------------------------------------------------------------------------------------------
// Real option prices (NSE's daily F&O files)
// --------------------------------------------------------------------------------------------

/// (day, expiry, strike key, "CE" or "PE") -> close.
pub type ChainCloses = std::collections::HashMap<(String, String, i64, String), f64>;

/// Every Nifty option close in the combined F&O file text (the settlement price where the close is 0 or empty).
pub fn chain_closes_text(text: &str) -> Result<ChainCloses, String> {
    use crate::training::py_float;
    let mut out = ChainCloses::new();
    let (_, records) = store::util::dict_reader(text);
    let f = |r: &store::util::DictRow, k: &str| -> Result<f64, String> {
        let s = r.get(k).and_then(|v| v.as_deref()).unwrap_or("");
        if s.is_empty() {
            return Ok(0.0);
        }
        py_float(s).ok_or_else(|| format!("could not convert string to float: '{s}'"))
    };
    let s = |r: &store::util::DictRow, k: &str| r.get(k).and_then(|v| v.clone()).unwrap_or_default();
    for r in records {
        if s(&r, "instrument") != "OPT" {
            continue;
        }
        let mut px = f(&r, "close")?;
        if px == 0.0 {
            px = f(&r, "settle")?;
        }
        if px > 0.0 {
            let strike = py_float(&s(&r, "strike")).ok_or("bad strike")?;
            out.insert((s(&r, "day"), s(&r, "expiry"), dcore::model::strike_key(strike), s(&r, "kind")), px);
        }
    }
    Ok(out)
}

pub fn chain_closes(chain_csv: &Path) -> Result<ChainCloses, String> {
    chain_closes_text(&std::fs::read_to_string(chain_csv).map_err(|e| e.to_string())?)
}

/// value_at for `manage`: every leg at that day's NSE close (intrinsic on expiry day); None when a leg has no
/// price that day.
pub fn real_value(closes: &ChainCloses) -> impl Fn(&StrategyBuild, NaiveDate, f64, f64, f64) -> Option<f64> + '_ {
    move |b: &StrategyBuild, day: NaiveDate, spot: f64, _vix: f64, _tau: f64| {
        let mut total = 0.0;
        for c in &b.legs {
            let px = if day >= c.expiry {
                if c.kind == Kind::Upper {
                    py_max(spot - c.strike, 0.0)
                } else {
                    py_max(c.strike - spot, 0.0)
                }
            } else {
                let key = (
                    date_iso(day),
                    date_iso(c.expiry),
                    dcore::model::strike_key(c.strike),
                    if c.kind == Kind::Upper { "CE" } else { "PE" }.to_string(),
                );
                *closes.get(&key)?
            };
            total += (c.side * c.units * b.multiple) as f64 * (px - c.entry);
        }
        Some(total)
    }
}

/// Rows for every session the F&O file covers, built on that day's real chain and valued at real closes.
pub fn real_dataset(
    bars: &[Bar],
    chain_csv: &Path,
    events: &[Event],
    cfg: &Settings,
    keys: Option<&[String]>,
    say: &mut dyn FnMut(&str),
) -> Result<Vec<FeatureRow>, String> {
    let table = day_feature_table(bars, events);
    let index: std::collections::HashMap<&str, usize> = bars.iter().enumerate().map(|(t, b)| (b.day.as_str(), t)).collect();
    let closes = chain_closes(chain_csv)?;
    let value_at = real_value(&closes);
    let (mut rows, mut skipped) = (Vec::<FeatureRow>::new(), 0usize);
    for (when, frame) in crate::training::chain_history(chain_csv, bars, 4, 1.0, cfg)? {
        let t = index.get(date_iso(when.date_naive()).as_str()).copied();
        let Some(t) = t.filter(|&t| table[t].is_some()) else {
            skipped += 1;
            continue;
        };
        let Ok(priced) = price_chain(&frame, cfg, Some(when), "black-76") else {
            skipped += 1;
            continue;
        };
        let got = replay_day(bars, t, table[t].as_ref().expect("features"), cfg, keys, Some(&priced), Some(&value_at))?;
        skipped += got.is_empty() as usize;
        rows.extend(got);
    }
    let sessions: std::collections::HashSet<&str> = rows.iter().map(|r| r.day.as_str()).collect();
    say(&format!("real chains: {} sessions replayed, {} skipped", sessions.len(), skipped));
    Ok(rows)
}

/// The picker's Situation from the day's features (walls unknown; the forecast is the 20-session realised
/// volatility unless given).
pub fn rule_situation(feats: &DayFeatures, spot: f64, vix: f64, forecast: Option<f64>) -> Situation {
    let rules = PickerRules::default();
    let tz = feats.trend_z;
    let sign = |x: f64| if x > 0.0 { 1 } else if x < 0.0 { -1 } else { 0 };
    let mut trend = if tz.abs() >= rules.trend_z { sign(tz) } else { 0 };
    if feats.regime == "trending" && trend == 0 && tz != 0.0 {
        trend = sign(tz);
    }
    let fc = forecast.unwrap_or_else(|| feats.get("rv20"));
    let gap = vix / 100.0 - fc;
    let verdict = if gap > rules.iv_band {
        "rich"
    } else if gap < -rules.iv_band {
        "cheap"
    } else {
        "fair"
    };
    Situation {
        day: String::new(),
        spot,
        regime: feats.regime.clone(),
        regime_probability: f64::NAN,
        regime_source: "rules",
        trend,
        trend_z: tz,
        strong_trend: tz.abs() >= rules.strong_trend_z,
        iv: vix / 100.0,
        forecast: fc,
        iv_gap: gap,
        iv_verdict: verdict.into(),
        call_wall: f64::NAN,
        put_wall: f64::NAN,
        inside_range: false,
        event: if feats.get("event_ahead") != 0.0 { Some("scheduled event".into()) } else { None },
        sharp_fall: feats.get("ret1_z") < -rules.sharp_fall_sd,
        iv_spiked: feats.get("vix_chg5") >= rules.iv_spike_points,
        notes: vec![],
        headline: None,
    }
}

/// Rows for every usable session (every `every`-th one). `workers` above 1 sorts the rows by (day, key), as
/// Python's process pool does; the replay itself runs here in one thread.
pub fn build_dataset(bars: &[Bar], events: &[Event], cfg: &Settings, every: usize, workers: usize, say: &mut dyn FnMut(&str)) -> Result<Vec<FeatureRow>, String> {
    let table = day_feature_table(bars, events);
    let ts: Vec<usize> = (0..bars.len()).filter(|&t| table[t].is_some()).step_by(every.max(1)).collect();
    say(&format!("replaying {} sessions x {} strategies", ts.len(), FULL_LIBRARY.len()));
    let mut rows = vec![];
    for &t in &ts {
        rows.extend(replay_day(bars, t, table[t].as_ref().expect("features"), cfg, None, None, None)?);
    }
    if workers > 1 {
        rows.sort_by(|a, b| (&a.day, &a.key).cmp(&(&b.day, &b.key)));
    }
    Ok(rows)
}

// --------------------------------------------------------------------------------------------
// The model
// --------------------------------------------------------------------------------------------

pub const CORE: [&str; 6] = ["short_straddle", "short_strangle", "iron_condor", "iron_butterfly", "bull_put_spread", "bear_call_spread"];
pub const LABEL_CLIP: f64 = 1.5;
pub const FIRST_TEST_YEAR: i32 = 2014;

/// `FIRST_TEST_YEAR` for the process's underlying: walk-forward scores every year from here (Bank Nifty 2017:
/// weekly options from mid 2016).
pub fn first_test_year() -> i32 {
    // the others from their first full year of options: Sensex relaunched May 2023, Fin Nifty Jan 2021,
    // Midcap Select Jan 2022, Next 50 Apr 2024
    match dcore::underlyings::active().key {
        "nifty" => FIRST_TEST_YEAR,
        "sensex" => 2024,
        "finnifty" => 2022,
        "midcpnifty" => 2023,
        "niftynxt50" => 2025,
        _ => 2017,
    }
}

pub fn tree_params() -> TreeParams {
    TreeParams {
        n_trees: 300,
        learning_rate: 0.05,
        max_depth: 3,
        min_leaf: 300,
        subsample: 0.8,
        early_stop: 40,
        clip: 0.005,
        seed: 1,
        ..Default::default()
    }
}

/// Expected result (share of capital to expiry) of each core credit trade from the day's features and the
/// trade's own exposures; stand aside when none is expected to make money.
#[derive(Clone, Debug, PartialEq)]
pub struct Ranker {
    pub trees: Option<StagedTrees>,
    pub keys: Vec<String>,
    pub features: Vec<String>,
    pub min_edge: f64,
}

impl Default for Ranker {
    fn default() -> Self {
        Ranker {
            trees: None,
            keys: CORE.iter().map(|s| s.to_string()).collect(),
            features: features().into_iter().map(String::from).collect(),
            min_edge: 0.0,
        }
    }
}

impl Ranker {
    pub fn fit(self, rows: &[FeatureRow]) -> Result<Ranker, String> {
        self.fit_with(rows, tree_params())
    }

    /// `fit` with other tree settings (Python tests patch the module's TREE_PARAMS).
    pub fn fit_with(mut self, rows: &[FeatureRow], params: TreeParams) -> Result<Ranker, String> {
        let rows: Vec<FeatureRow> = rows.iter().filter(|r| self.keys.contains(&r.key)).cloned().collect();
        let y: Vec<f64> = rows.iter().map(|r| py_min(py_max(r.ret, -LABEL_CLIP), LABEL_CLIP)).collect();
        let y: Vec<f64> = rows.iter().zip(y).map(|(r, v)| if r.ret.is_nan() { f64::NAN } else { v }).collect();
        self.trees = Some(StagedTrees::new(params).fit(&matrix(&rows, &self.features), &y, None)?);
        Ok(self)
    }

    pub fn predict(&self, rows: &[FeatureRow]) -> Vec<f64> {
        if rows.is_empty() {
            return vec![];
        }
        self.trees.as_ref().expect("a fitted ranker").predict(&matrix(rows, &self.features))
    }

    pub fn to_dict(&self) -> Value {
        json!({"keys": self.keys, "features": self.features, "min_edge": self.min_edge,
               "trees": self.trees.as_ref().map(StagedTrees::to_dict)})
    }

    pub fn from_dict(raw: &Value) -> Result<Ranker, String> {
        let strs = |k: &str| -> Vec<String> {
            raw.get(k).and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default()
        };
        Ok(Ranker {
            trees: Some(StagedTrees::from_dict(raw.get("trees").ok_or("ranker without trees")?)?),
            keys: strs("keys"),
            features: strs("features"),
            min_edge: raw.get("min_edge").and_then(Value::as_f64).unwrap_or(0.0),
        })
    }
}

/// What `suggest`, `day_picks` and the credit shadow need of a ranker (Python duck-types it: tests pass fixed
/// stand-ins).
pub trait RankModel {
    /// the strategies it ranks
    fn keys(&self) -> &[String];
    /// stand aside unless the best expectation is above this
    fn min_edge(&self) -> f64;
    /// expected result of each row
    fn predict(&self, rows: &[FeatureRow]) -> Vec<f64>;
}

impl RankModel for Ranker {
    fn keys(&self) -> &[String] {
        &self.keys
    }
    fn min_edge(&self) -> f64 {
        self.min_edge
    }
    fn predict(&self, rows: &[FeatureRow]) -> Vec<f64> {
        Ranker::predict(self, rows)
    }
}

/// Summary statistics of daily results (Python's `_stats`).
pub fn stats(values: &[f64]) -> Value {
    if values.is_empty() {
        return json!({"days": 0});
    }
    let sd = np_std(values, 0);
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n_tail = (values.len() / 20).max(1);
    let mean = np_mean(values);
    let traded = np_mean(&values.iter().map(|v| if *v != 0.0 { 1.0 } else { 0.0 }).collect::<Vec<_>>());
    json!({"days": values.len(), "mean_pct": fnum(mean * 100.0), "sd_pct": fnum(sd * 100.0),
           "mean_per_sd": fnum(if sd != 0.0 { mean / sd } else { 0.0 }),
           "worst_5pct_pct": fnum(np_mean(&sorted[..n_tail]) * 100.0), "traded_pct": fnum(traded * 100.0)})
}

/// Per day, the result of each way of choosing (Python's `day_picks` lists).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Picks {
    pub day: Vec<String>,
    pub pick: Vec<String>,
    pub model: Vec<f64>,
    pub model_gate: Vec<f64>,
    pub short_straddle: Vec<f64>,
    pub rules: Vec<f64>,
    pub rules_core: Vec<f64>,
    pub average: Vec<f64>,
}

pub const CHOICES: [&str; 6] = ["model", "model_gate", "short_straddle", "rules", "rules_core", "average"];

impl Picks {
    pub fn of(&self, choice: &str) -> &[f64] {
        match choice {
            "model" => &self.model,
            "model_gate" => &self.model_gate,
            "short_straddle" => &self.short_straddle,
            "rules" => &self.rules,
            "rules_core" => &self.rules_core,
            _ => &self.average,
        }
    }
}

fn first_max_by<'a>(rows: impl Iterator<Item = &'a FeatureRow>) -> Option<&'a FeatureRow> {
    let mut best: Option<&FeatureRow> = None;
    for r in rows {
        if best.is_none_or(|b| r.rule_fit > b.rule_fit) {
            best = Some(r);
        }
    }
    best
}

/// Per day, the model's best core trade (and with stand-aside), the short straddle, the rules' best of all and of
/// the core six, and the average of all. `models(day)` gives the Ranker for that day.
pub fn day_picks<'m>(rows: &[FeatureRow], models: &dyn Fn(&str) -> &'m dyn RankModel) -> Picks {
    let mut by: BTreeMap<&str, indexmap::IndexMap<&str, &FeatureRow>> = BTreeMap::new();
    for r in rows {
        by.entry(r.day.as_str()).or_default().insert(r.key.as_str(), r);
    }
    let mut out = Picks::default();
    for (day, rs) in by {
        let core: Vec<&FeatureRow> = CORE.iter().filter_map(|k| rs.get(k).copied()).collect();
        if core.len() < CORE.len() {
            continue;
        }
        let m = models(day);
        let core_owned: Vec<FeatureRow> = core.iter().map(|r| (*r).clone()).collect();
        let pred = m.predict(&core_owned);
        let (mut j, mut pmax) = (0usize, pred[0]);
        for (i, &v) in pred.iter().enumerate() {
            if !pmax.is_nan() && (v > pmax || v.is_nan()) {
                j = i;
                pmax = v;
            }
        }
        let best = core[j];
        out.day.push(day.to_string());
        out.pick.push(if pmax > m.min_edge() { best.key.clone() } else { String::new() });
        out.model.push(best.ret);
        out.model_gate.push(if pmax > m.min_edge() { best.ret } else { 0.0 });
        out.short_straddle.push(rs["short_straddle"].ret);
        out.rules.push(first_max_by(rs.values().copied()).expect("rows").ret);
        out.rules_core.push(first_max_by(core.iter().copied()).expect("rows").ret);
        out.average.push(np_mean(&rs.values().map(|r| r.ret).collect::<Vec<_>>()));
    }
    out
}

/// Overall and per-year statistics of each way of choosing, and in how many years the gated model's result per
/// unit of swing beat the rules' and the straddle's.
pub fn compare(picks: &Picks) -> Value {
    let years: Vec<i32> = picks.day.iter().map(|d| d[..4].parse().unwrap_or(0)).collect();
    let mut overall = Map::new();
    for k in CHOICES {
        overall.insert(k.into(), stats(picks.of(k)));
    }
    let mut ys: Vec<i32> = years.clone();
    ys.sort();
    ys.dedup();
    let mut yearly = Map::new();
    for y in &ys {
        let mut per = Map::new();
        for k in CHOICES {
            let v: Vec<f64> = picks.of(k).iter().zip(&years).filter(|(_, yy)| *yy == y).map(|(v, _)| *v).collect();
            per.insert(k.into(), stats(&v));
        }
        yearly.insert(y.to_string(), Value::Object(per));
    }
    let mps = |v: &Value, k: &str| v[k]["mean_per_sd"].as_f64().unwrap_or(f64::NAN);
    let mut beats = Map::new();
    for other in ["rules", "short_straddle"] {
        let n = yearly.values().filter(|v| mps(v, "model_gate") > mps(v, other)).count();
        beats.insert(other.into(), json!(n));
    }
    json!({"overall": overall, "yearly": yearly, "years": yearly.len(), "gate_beats_years": beats})
}

/// Fit on every day before 24 December of the year before, score the year; (picks, comparison).
pub fn walk_forward(rows: &[FeatureRow], first_year: i32, say: &mut dyn FnMut(&str)) -> Result<(Picks, Value), String> {
    let year = |r: &FeatureRow| r.day[..4].parse::<i32>().unwrap_or(0);
    let last = rows.iter().map(year).max().ok_or("no rows")?;
    let mut models: BTreeMap<i32, Ranker> = BTreeMap::new();
    for y in first_year..=last {
        let cut = format!("{}-12-24", y - 1);
        let train: Vec<FeatureRow> = rows.iter().filter(|r| r.day.as_str() < cut.as_str()).cloned().collect();
        let m = Ranker::default().fit(&train)?;
        let n = rows.iter().filter(|r| CORE.contains(&r.key.as_str()) && r.day.as_str() < cut.as_str()).count();
        say(&format!("  {y}: fitted on {n} rows, {} trees", m.trees.as_ref().map(|t| t.trees.len()).unwrap_or(0)));
        models.insert(y, m);
    }
    let test: Vec<FeatureRow> = rows.iter().filter(|r| year(r) >= first_year).cloned().collect();
    let picks = day_picks(&test, &|d: &str| &models[&d[..4].parse::<i32>().unwrap_or(0)] as &dyn RankModel);
    let cmp = compare(&picks);
    Ok((picks, cmp))
}

/// The gated model ranks the suggestions only if, walk-forward on the synthetic history, its result per unit of
/// swing beat the rule-based pick overall and in most years, and, on real NSE prices when checked, beat it too.
pub fn usable_for_desk(validation: &Value) -> bool {
    let syn = validation.get("synthetic").filter(|v| dcore::pyjson::truthy(v)).cloned().unwrap_or(json!({}));
    let o = syn.get("overall").filter(|v| dcore::pyjson::truthy(v)).cloned().unwrap_or(json!({}));
    if o.as_object().is_none_or(|m| m.is_empty()) {
        return false;
    }
    let f = |v: &Value| v.as_f64().unwrap_or(f64::NAN);
    let (gate, rules) = (f(&o["model_gate"]["mean_per_sd"]), f(&o["rules"]["mean_per_sd"]));
    let mut ok = gate > rules
        && f(&o["model_gate"]["mean_pct"]) > 0.0
        && f(&syn["gate_beats_years"]["rules"]) * 2.0 > f(&syn["years"]);
    let real = validation.get("real").and_then(|r| r.get("overall")).filter(|v| dcore::pyjson::truthy(v));
    if let Some(real) = real {
        ok = ok && f(&real["model_gate"]["mean_per_sd"]) > f(&real["rules"]["mean_per_sd"]);
    }
    ok
}

struct Trained {
    model: Option<Arc<Ranker>>,
    info: Value,
}

static TRAINED: OnceCell<Trained> = OnceCell::new();

/// trained/ranker.json when its validation allows the desk to use it (loaded once).
pub fn trained_ranker() -> Option<Arc<Ranker>> {
    TRAINED
        .get_or_init(|| {
            let raw = dcore::trained::load_model_json("ranker");
            let model = raw.as_ref().and_then(|raw| {
                let ok = raw.as_object().is_some_and(|m| !m.is_empty())
                    && raw.get("used_by_desk").is_some_and(dcore::pyjson::truthy)
                    && usable_for_desk(raw.get("validation").unwrap_or(&Value::Null));
                if ok {
                    Ranker::from_dict(raw.get("model")?).ok().map(Arc::new)
                } else {
                    None
                }
            });
            Trained { model, info: raw.unwrap_or(Value::Null) }
        })
        .model
        .clone()
}

/// What the suggestions say about the trained model (Python's `suggest._model_info`); every value None until
/// `trained_ranker` has read the file.
pub fn model_info() -> Value {
    let empty = json!({});
    let raw = TRAINED.get().map(|t| &t.info).filter(|v| dcore::pyjson::truthy(v)).unwrap_or(&empty);
    let or_empty = |v: Option<&Value>| v.filter(|x| dcore::pyjson::truthy(x)).cloned().unwrap_or(json!({}));
    let sm = or_empty(raw.get("samples"));
    let val = or_empty(raw.get("validation"));
    let syn = or_empty(val.get("synthetic"));
    let real = or_empty(val.get("real"));
    let get = |v: &Value, k: &str| v.get(k).cloned().unwrap_or(Value::Null);
    let beats = or_empty(syn.get("gate_beats_years"));
    let per_sd = |o: &Value| {
        let mut m = Map::new();
        if let Some(obj) = or_empty(o.get("overall")).as_object() {
            for (k, v) in obj {
                let v = if dcore::pyjson::truthy(v) { v.clone() } else { json!({}) };
                m.insert(k.clone(), get(&v, "mean_per_sd"));
            }
        }
        Value::Object(m)
    };
    let keys = match sm.get("ranked") {
        Some(Value::Array(a)) => Value::Array(a.clone()),
        _ => json!([]),
    };
    let real_days = or_empty(or_empty(real.get("overall")).get("model_gate")).get("days").cloned().unwrap_or(Value::Null);
    json!({"trained_at": get(raw, "trained_at"), "first_day": get(&sm, "first_day"), "last_day": get(&sm, "last_day"),
           "keys": keys, "years": get(&syn, "years"), "beats_rules_years": get(&beats, "rules"),
           "beats_straddle_years": get(&beats, "short_straddle"), "mean_per_sd": per_sd(&syn),
           "real_mean_per_sd": per_sd(&real), "real_days": real_days})
}
