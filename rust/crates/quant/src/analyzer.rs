//! Step 4: chain analyzer (analyzer.py).
//!
//! Reads the option chain and finds where activity and likely support and resistance sit: call wall and put
//! wall, OI change per strike read with the price move, volume per strike, PCR by OI and by volume, max pain,
//! IV skew, market depth imbalance at near strikes, and distance from the spot to each wall.
//!
//! Every number here is a feature to be tested, not a fact.

use crate::pricing::{closest_strike, PricedChain};
use crate::util::{fmt_f, fmt_g};
use chrono::{Duration, NaiveDate};
use dcore::clock::{date_iso, tau_years, Dt};
use dcore::model::{finite, ChainFrame, ChainRow, Kind};
use dcore::num::{py_max, py_sum};
use dcore::pyjson::fnum;
use dcore::Settings;
use serde_json::{json, Map, Value};
use std::collections::HashMap;

pub const LONG_BUILD_UP: &str = "long build-up"; // price up, OI up
pub const SHORT_BUILD_UP: &str = "short build-up"; // price down, OI up
pub const SHORT_COVERING: &str = "short covering"; // price up, OI down
pub const LONG_UNWINDING: &str = "long unwinding"; // price down, OI down
pub const FLAT: &str = "flat";
pub const BUILDUP_LABELS: [&str; 5] = [LONG_BUILD_UP, SHORT_BUILD_UP, SHORT_COVERING, LONG_UNWINDING, FLAT];

pub const CAUTION: &str = "Cautions: OI does not show which side holds the options; walls shift quickly during the day; \
depth is shallow and orders can be pulled. Treat these as features to test.";

/// Label one strike's move from the change in price and the change in OI (eps defaults 0).
pub fn classify_buildup(price_change: f64, oi_change: f64, price_eps: f64, oi_eps: f64) -> &'static str {
    if !(finite(price_change) && finite(oi_change)) {
        return FLAT;
    }
    if price_change.abs() <= price_eps || oi_change.abs() <= oi_eps {
        return FLAT;
    }
    if oi_change > 0.0 {
        if price_change > 0.0 {
            LONG_BUILD_UP
        } else {
            SHORT_BUILD_UP
        }
    } else if price_change > 0.0 {
        SHORT_COVERING
    } else {
        LONG_UNWINDING
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WallInfo {
    pub strike: f64,
    pub oi: f64,
    /// Strike minus spot.
    pub distance_points: f64,
    pub distance_pct: f64,
}

impl WallInfo {
    pub fn to_json(&self) -> Value {
        json!({"strike": fnum(self.strike), "oi": fnum(self.oi), "distance_points": fnum(self.distance_points),
               "distance_pct": fnum(self.distance_pct)})
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct StrikeActivity {
    pub strike: f64,
    pub upper_oi: f64,
    pub lower_oi: f64,
    pub upper_volume: f64,
    pub lower_volume: f64,
    pub upper_oi_change: f64,
    pub lower_oi_change: f64,
    pub upper_price_change: f64,
    pub lower_price_change: f64,
    pub upper_label: Option<&'static str>,
    pub lower_label: Option<&'static str>,
}

impl StrikeActivity {
    pub fn new(strike: f64) -> Self {
        StrikeActivity {
            strike,
            upper_oi: 0.0,
            lower_oi: 0.0,
            upper_volume: 0.0,
            lower_volume: 0.0,
            upper_oi_change: f64::NAN,
            lower_oi_change: f64::NAN,
            upper_price_change: f64::NAN,
            lower_price_change: f64::NAN,
            upper_label: None,
            lower_label: None,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({"strike": fnum(self.strike), "upper_oi": fnum(self.upper_oi), "lower_oi": fnum(self.lower_oi),
               "upper_volume": fnum(self.upper_volume), "lower_volume": fnum(self.lower_volume),
               "upper_oi_change": fnum(self.upper_oi_change), "lower_oi_change": fnum(self.lower_oi_change),
               "upper_price_change": fnum(self.upper_price_change), "lower_price_change": fnum(self.lower_price_change),
               "upper_label": self.upper_label, "lower_label": self.lower_label})
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChainFeatures {
    pub ts: Dt,
    pub expiry: NaiveDate,
    pub days_to_expiry: f64,
    pub spot: f64,
    pub vix: f64,
    pub strike_step: f64,
    pub call_wall: Option<WallInfo>,
    pub put_wall: Option<WallInfo>,
    pub top_walls: Vec<WallInfo>,
    pub top_troughs: Vec<WallInfo>,
    pub pcr_oi: f64,
    pub pcr_volume: f64,
    pub max_pain: f64,
    pub max_pain_distance: f64,
    /// IV of lower minus IV of upper at matching delta.
    pub asymmetry: f64,
    /// Same from the IV smile at a fixed percent distance.
    pub curve_asymmetry: f64,
    /// (bid qty - ask qty) / total at near strikes.
    pub queue_imbalance: f64,
    pub queue_imbalance_by_option: Vec<(String, f64)>,
    /// Counts in `BUILDUP_LABELS` order.
    pub buildup_counts: Vec<(&'static str, i64)>,
    pub volume_leader_upper: f64,
    pub volume_leader_lower: f64,
    pub activity: Vec<StrikeActivity>,
}

impl ChainFeatures {
    /// `buildup_counts.get(label, 0)`.
    pub fn count(&self, label: &str) -> i64 {
        self.buildup_counts.iter().find(|(l, _)| *l == label).map(|(_, c)| *c).unwrap_or(0)
    }

    /// Flat scalar features for storage or later models (`as_dict`), in the Python key order.
    pub fn as_dict(&self) -> Vec<(String, f64)> {
        let mut out: Vec<(String, f64)> = vec![
            ("spot".into(), self.spot),
            ("vix".into(), self.vix),
            ("days_to_expiry".into(), self.days_to_expiry),
            ("pcr_oi".into(), self.pcr_oi),
            ("pcr_volume".into(), self.pcr_volume),
            ("max_pain".into(), self.max_pain),
            ("max_pain_distance".into(), self.max_pain_distance),
            ("asymmetry".into(), self.asymmetry),
            ("curve_asymmetry".into(), self.curve_asymmetry),
            ("queue_imbalance".into(), self.queue_imbalance),
            ("volume_leader_upper".into(), self.volume_leader_upper),
            ("volume_leader_lower".into(), self.volume_leader_lower),
        ];
        for (name, info) in [("call_wall", &self.call_wall), ("put_wall", &self.put_wall)] {
            out.push((name.into(), info.map(|i| i.strike).unwrap_or(f64::NAN)));
            out.push((format!("{name}_oi"), info.map(|i| i.oi).unwrap_or(f64::NAN)));
            out.push((format!("{name}_distance"), info.map(|i| i.distance_points).unwrap_or(f64::NAN)));
            out.push((format!("{name}_distance_pct"), info.map(|i| i.distance_pct).unwrap_or(f64::NAN)));
        }
        for label in BUILDUP_LABELS {
            out.push((format!("count_{}", label.replace([' ', '-'], "_")), self.count(label) as f64));
        }
        out
    }

    /// `as_dict` as a JSON object (NaN as null).
    pub fn as_dict_json(&self) -> Value {
        let mut m = Map::new();
        for (k, v) in self.as_dict() {
            m.insert(k, fnum(v));
        }
        Value::Object(m)
    }

    /// Every field as JSON (for the page and the golden tests).
    pub fn to_json(&self) -> Value {
        let mut qi = Map::new();
        for (k, v) in &self.queue_imbalance_by_option {
            qi.insert(k.clone(), fnum(*v));
        }
        let mut counts = Map::new();
        for (k, v) in &self.buildup_counts {
            counts.insert((*k).into(), json!(v));
        }
        json!({
            "ts": dcore::clock::dt_iso(&self.ts),
            "expiry": date_iso(self.expiry),
            "days_to_expiry": fnum(self.days_to_expiry),
            "spot": fnum(self.spot),
            "vix": fnum(self.vix),
            "strike_step": fnum(self.strike_step),
            "call_wall": self.call_wall.map(|w| w.to_json()),
            "put_wall": self.put_wall.map(|w| w.to_json()),
            "top_walls": self.top_walls.iter().map(|w| w.to_json()).collect::<Vec<_>>(),
            "top_troughs": self.top_troughs.iter().map(|w| w.to_json()).collect::<Vec<_>>(),
            "pcr_oi": fnum(self.pcr_oi),
            "pcr_volume": fnum(self.pcr_volume),
            "max_pain": fnum(self.max_pain),
            "max_pain_distance": fnum(self.max_pain_distance),
            "asymmetry": fnum(self.asymmetry),
            "curve_asymmetry": fnum(self.curve_asymmetry),
            "queue_imbalance": fnum(self.queue_imbalance),
            "queue_imbalance_by_option": qi,
            "buildup_counts": counts,
            "volume_leader_upper": fnum(self.volume_leader_upper),
            "volume_leader_lower": fnum(self.volume_leader_lower),
            "activity": self.activity.iter().map(|a| a.to_json()).collect::<Vec<_>>(),
        })
    }
}

// ------------------------------------------------------------------------------------------------
// Building blocks
// ------------------------------------------------------------------------------------------------

fn wall_info(strike: f64, oi: f64, spot: f64) -> WallInfo {
    let distance = strike - spot;
    let pct = if finite(spot) && spot != 0.0 { distance / spot * 100.0 } else { f64::NAN };
    WallInfo { strike, oi, distance_points: distance, distance_pct: pct }
}

/// Adds `value` to the entry of `key` in an insertion-ordered list (Python `d[k] = d.get(k, 0.0) + v`).
fn add_to(book: &mut Vec<(f64, f64)>, key: f64, value: f64) {
    match book.iter_mut().rev().find(|(k, _)| *k == key) {
        Some(slot) => slot.1 += value,
        None => book.push((key, 0.0 + value)),
    }
}

/// Strikes with the highest OI for one kind, largest first (`count` defaults to 3).
pub fn top_levels(rows: &[&ChainRow], kind: Kind, spot: f64, count: usize) -> Vec<WallInfo> {
    let mut totals: Vec<(f64, f64)> = vec![];
    for r in rows {
        if r.kind == kind {
            add_to(&mut totals, r.strike, r.oi);
        }
    }
    let mut ranked: Vec<(f64, f64)> = totals.into_iter().filter(|(_, oi)| *oi > 0.0).collect();
    ranked.sort_by(|a, b| (-a.1, a.0).partial_cmp(&(-b.1, b.0)).unwrap_or(std::cmp::Ordering::Equal));
    ranked.into_iter().take(count).map(|(k, oi)| wall_info(k, oi, spot)).collect()
}

/// `(call_wall, put_wall)` strikes for an expiry (nearest by default); NaN when missing.
pub fn density_levels(frame: &ChainFrame, expiry: Option<NaiveDate>) -> (f64, f64) {
    let expiry = expiry.or_else(|| frame.nearest_expiry(None));
    let rows = match expiry {
        Some(h) => frame.rows_for(h, None),
        None => vec![],
    };
    let walls = top_levels(&rows, Kind::Upper, frame.spot, 1);
    let troughs = top_levels(&rows, Kind::Lower, frame.spot, 1);
    (walls.first().map(|w| w.strike).unwrap_or(f64::NAN), troughs.first().map(|w| w.strike).unwrap_or(f64::NAN))
}

/// `density_levels` as the Python dict `{"call_wall": .., "put_wall": ..}`.
pub fn density_levels_json(frame: &ChainFrame, expiry: Option<NaiveDate>) -> Value {
    let (c, p) = density_levels(frame, expiry);
    json!({"call_wall": fnum(c), "put_wall": fnum(p)})
}

/// Strike where the total intrinsic value owed to holders across all strikes is smallest.
pub fn max_pain(rows: &[&ChainRow]) -> f64 {
    let mut upper: Vec<(f64, f64)> = vec![];
    let mut lower: Vec<(f64, f64)> = vec![];
    for r in rows {
        match r.kind {
            Kind::Upper => add_to(&mut upper, r.strike, r.oi),
            Kind::Lower => add_to(&mut lower, r.strike, r.oi),
        }
    }
    let mut strikes: Vec<f64> = upper.iter().chain(lower.iter()).map(|(k, _)| *k).collect();
    strikes.sort_by(|a, b| a.total_cmp(b));
    strikes.dedup();
    if strikes.is_empty() {
        return f64::NAN;
    }
    let owed = |level: f64| -> f64 {
        py_sum(upper.iter().map(|&(k, oi)| oi * py_max(level - k, 0.0)))
            + py_sum(lower.iter().map(|&(k, oi)| oi * py_max(k - level, 0.0)))
    };
    let mut best: Option<(f64, f64)> = None;
    for &n in &strikes {
        let o = owed(n);
        match best {
            None => best = Some((n, o)),
            Some((bn, bo)) => {
                if o < bo || (o == bo && n < bn) {
                    best = Some((n, o));
                }
            }
        }
    }
    best.unwrap().0
}

/// PCR: lower total over upper total for `attr` ("oi" or "volume").
pub fn put_call_ratio(rows: &[&ChainRow], attr: &str) -> f64 {
    let get = |r: &ChainRow| match attr {
        "oi" => r.oi,
        "volume" => r.volume,
        "bid_qty" => r.bid_qty,
        "ask_qty" => r.ask_qty,
        other => panic!("unknown attribute {other}"),
    };
    let upper = py_sum(rows.iter().filter(|r| r.kind == Kind::Upper).map(|r| get(r)));
    let lower = py_sum(rows.iter().filter(|r| r.kind == Kind::Lower).map(|r| get(r)));
    if upper > 0.0 {
        lower / upper
    } else {
        f64::NAN
    }
}

/// Bid versus ask quantity at the strikes within `near_steps` of `center` (default 3).
pub fn queue_imbalance(rows: &[&ChainRow], center: f64, step: f64, near_steps: i64) -> (f64, Vec<(String, f64)>) {
    let mut by_option: Vec<(String, f64)> = vec![];
    let (mut total_in, mut total_out) = (0.0, 0.0);
    for r in rows {
        if (r.strike - center).abs() > near_steps as f64 * step + 1e-9 {
            continue;
        }
        let size = r.bid_qty + r.ask_qty;
        let key = format!("{}{}", fmt_g(r.strike), r.kind.value());
        let v = if size > 0.0 { (r.bid_qty - r.ask_qty) / size } else { f64::NAN };
        match by_option.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = v,
            None => by_option.push((key, v)),
        }
        total_in += r.bid_qty;
        total_out += r.ask_qty;
    }
    let total = total_in + total_out;
    (if total > 0.0 { (total_in - total_out) / total } else { f64::NAN }, by_option)
}

fn activity(
    rows: &[&ChainRow],
    prev: Option<&ChainFrame>,
    spot: f64,
    price_basis: &str,
    price_eps: f64,
    oi_eps_frac: f64,
) -> Vec<StrikeActivity> {
    let prev_index = prev.map(|p| p.index()).unwrap_or_default();
    let spot_move = prev.map(|p| spot - p.spot).unwrap_or(f64::NAN);
    let mut by_strike: Vec<StrikeActivity> = vec![];
    for r in rows {
        let pos = match by_strike.iter().rposition(|a| a.strike == r.strike) {
            Some(i) => i,
            None => {
                by_strike.push(StrikeActivity::new(r.strike));
                by_strike.len() - 1
            }
        };
        let old = prev_index.get(&r.key());
        let oi_change = old.map(|o| r.oi - o.oi).unwrap_or(f64::NAN);
        let price_change = if price_basis == "spot" {
            spot_move
        } else {
            match old {
                Some(o) if finite(r.ltp) && finite(o.ltp) => r.ltp - o.ltp,
                _ => f64::NAN,
            }
        };
        let label = old.map(|o| classify_buildup(price_change, oi_change, price_eps, oi_eps_frac * o.oi));
        let item = &mut by_strike[pos];
        match r.kind {
            Kind::Upper => {
                item.upper_oi += r.oi;
                item.upper_volume += r.volume;
                item.upper_oi_change = oi_change;
                item.upper_price_change = price_change;
                item.upper_label = label;
            }
            Kind::Lower => {
                item.lower_oi += r.oi;
                item.lower_volume += r.volume;
                item.lower_oi_change = oi_change;
                item.lower_price_change = price_change;
                item.lower_label = label;
            }
        }
    }
    by_strike.sort_by(|a, b| a.strike.total_cmp(&b.strike));
    by_strike
}

fn leader(rows: &[&ChainRow], kind: Kind) -> f64 {
    let mut best: Option<&ChainRow> = None;
    for r in rows {
        if r.kind != kind || !(r.volume > 0.0) {
            continue;
        }
        match best {
            None => best = Some(r),
            Some(b) => {
                let (k, bk) = (-r.volume, -b.volume);
                if k < bk || (k == bk && r.strike < b.strike) {
                    best = Some(r);
                }
            }
        }
    }
    best.map(|r| r.strike).unwrap_or(f64::NAN)
}

// ------------------------------------------------------------------------------------------------
// Analysis
// ------------------------------------------------------------------------------------------------

/// Options of `analyze` (Python keyword defaults).
#[derive(Clone, Debug, PartialEq)]
pub struct AnalyzeOptions {
    pub near_steps: i64,
    pub asymmetry_delta: f64,
    pub curve_asymmetry_pct: f64,
    /// "option" reads each option's own LTP change; "spot" reads the spot move.
    pub price_basis: String,
    pub price_eps: f64,
    pub oi_eps_frac: f64,
    pub top: usize,
}

impl Default for AnalyzeOptions {
    fn default() -> Self {
        AnalyzeOptions {
            near_steps: 3,
            asymmetry_delta: 0.25,
            curve_asymmetry_pct: 0.02,
            price_basis: "option".into(),
            price_eps: 0.0,
            oi_eps_frac: 0.0,
            top: 3,
        }
    }
}

/// Features for one snapshot. `prev`: the previous snapshot, for OI change and build-up labels; `priced`:
/// a PricedChain for the same frame, for IV skew.
pub fn analyze(
    frame: &ChainFrame,
    expiry: Option<NaiveDate>,
    prev: Option<&ChainFrame>,
    priced: Option<&PricedChain>,
    opts: &AnalyzeOptions,
    cfg: &Settings,
) -> Result<ChainFeatures, String> {
    if opts.price_basis != "option" && opts.price_basis != "spot" {
        return Err("price_basis must be 'option' or 'spot'".into());
    }
    let expiry = match expiry.or_else(|| frame.nearest_expiry(None)) {
        Some(h) => h,
        None => return Err("frame has no expiry on or after its own date".into()),
    };
    let rows = frame.rows_for(expiry, None);
    if rows.is_empty() {
        return Err(format!("no rows for expiry {}", date_iso(expiry)));
    }
    let spot = frame.spot;
    let step = frame.strike_step(expiry, cfg.strike_step);
    let center = closest_strike(&frame.strikes(expiry), spot).unwrap();

    let walls = top_levels(&rows, Kind::Upper, spot, opts.top);
    let troughs = top_levels(&rows, Kind::Lower, spot, opts.top);
    let act = activity(&rows, prev, spot, &opts.price_basis, opts.price_eps, opts.oi_eps_frac);
    let mut counts: HashMap<&'static str, i64> = HashMap::new();
    for item in &act {
        for label in [item.upper_label, item.lower_label].into_iter().flatten() {
            *counts.entry(label).or_insert(0) += 1;
        }
    }

    let (mut asymmetry, mut curve_asymmetry) = (f64::NAN, f64::NAN);
    if let Some(p) = priced {
        if p.rows.contains_key(&expiry) {
            let low_row = p.nearest_delta(expiry, Kind::Lower, -opts.asymmetry_delta);
            let up_row = p.nearest_delta(expiry, Kind::Upper, opts.asymmetry_delta);
            if let (Some(l), Some(u)) = (low_row, up_row) {
                if finite(l.iv) && finite(u.iv) {
                    asymmetry = l.iv - u.iv;
                }
            }
            if let Some(curve) = p.curves.get(&expiry) {
                curve_asymmetry = curve.asymmetry_pct(opts.curve_asymmetry_pct);
            }
        }
    }

    let extremum = max_pain(&rows);
    let (imbalance, imbalance_by_option) = queue_imbalance(&rows, center, step, opts.near_steps);
    let days = match priced.and_then(|p| p.taus.get(&expiry)) {
        Some(t) => t * cfg.year_days,
        None => tau_years(&frame.ts, expiry, cfg) * cfg.year_days,
    };

    Ok(ChainFeatures {
        ts: frame.ts,
        expiry,
        days_to_expiry: days,
        spot,
        vix: frame.vix,
        strike_step: step,
        call_wall: walls.first().copied(),
        put_wall: troughs.first().copied(),
        top_walls: walls,
        top_troughs: troughs,
        pcr_oi: put_call_ratio(&rows, "oi"),
        pcr_volume: put_call_ratio(&rows, "volume"),
        max_pain: extremum,
        max_pain_distance: if finite(extremum) { extremum - spot } else { f64::NAN },
        asymmetry,
        curve_asymmetry,
        queue_imbalance: imbalance,
        queue_imbalance_by_option: imbalance_by_option,
        buildup_counts: BUILDUP_LABELS.iter().map(|&l| (l, counts.get(l).copied().unwrap_or(0))).collect(),
        volume_leader_upper: leader(&rows, Kind::Upper),
        volume_leader_lower: leader(&rows, Kind::Lower),
        activity: act,
    })
}

fn fmt_or(value: f64, decimals: usize, plus: bool, missing: &str) -> String {
    if finite(value) {
        fmt_f(value, decimals, plus, true)
    } else {
        missing.to_string()
    }
}

/// Readable summary of one snapshot's features.
pub fn summary_text(f: &ChainFeatures) -> String {
    let mut lines = vec![
        format!(
            "Chain summary {}  expiry {} ({} days)",
            f.ts.format("%Y-%m-%d %H:%M"),
            date_iso(f.expiry),
            fmt_f(f.days_to_expiry, 2, false, false)
        ),
        format!("Spot {}   VIX {}", fmt_or(f.spot, 2, false, "n/a"), fmt_or(f.vix, 2, false, "n/a")),
    ];
    for (label, info) in [("Call wall  ", f.call_wall), ("Put wall", f.put_wall)] {
        if let Some(i) = info {
            lines.push(format!(
                "{label} {}  OI {}  {} pts ({}%)",
                fmt_f(i.strike, 0, false, true),
                fmt_f(i.oi, 0, false, true),
                fmt_f(i.distance_points, 1, true, true),
                fmt_f(i.distance_pct, 2, true, false)
            ));
        }
    }
    let rest = |v: &[WallInfo]| -> String {
        v[1..]
            .iter()
            .map(|p| format!("{} ({})", fmt_f(p.strike, 0, false, true), fmt_f(p.distance_points, 0, true, true)))
            .collect::<Vec<_>>()
            .join(", ")
    };
    if f.top_walls.len() > 1 {
        lines.push(format!("Next walls     {}", rest(&f.top_walls)));
    }
    if f.top_troughs.len() > 1 {
        lines.push(format!("Next troughs   {}", rest(&f.top_troughs)));
    }
    lines.push(format!("PCR by OI {} | by volume {}", fmt_or(f.pcr_oi, 2, false, "n/a"), fmt_or(f.pcr_volume, 2, false, "n/a")));
    lines.push(format!(
        "Max pain {} ({} pts)",
        fmt_or(f.max_pain, 0, false, "n/a"),
        fmt_or(f.max_pain_distance, 0, true, "n/a")
    ));
    if finite(f.asymmetry) {
        let side = if f.asymmetry > 0.0 { "lower richer" } else { "upper richer" };
        lines.push(format!("IV skew {} IV pts ({side})", fmt_f(f.asymmetry * 100.0, 2, true, false)));
    }
    if finite(f.curve_asymmetry) {
        lines.push(format!("IV smile asymmetry {} IV pts", fmt_f(f.curve_asymmetry * 100.0, 2, true, false)));
    }
    if finite(f.queue_imbalance) {
        let side = if f.queue_imbalance > 0.0 { "bid heavier" } else { "ask heavier" };
        lines.push(format!(
            "Market depth imbalance near strikes {} ({side})",
            fmt_f(f.queue_imbalance, 2, true, false)
        ));
    }
    lines.push(format!(
        "Volume leaders: upper {}, lower {}",
        fmt_or(f.volume_leader_upper, 0, false, "n/a"),
        fmt_or(f.volume_leader_lower, 0, false, "n/a")
    ));
    if BUILDUP_LABELS.iter().any(|l| f.count(l) != 0) {
        lines.push(format!(
            "OI change: {}",
            BUILDUP_LABELS.iter().map(|l| format!("{l} {}", f.count(l))).collect::<Vec<_>>().join(", ")
        ));
    }
    lines.push(CAUTION.to_string());
    lines.join("\n")
}

// ------------------------------------------------------------------------------------------------
// First test: does wall distance carry information?
// ------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct WallBandStudy {
    pub samples: i64,
    pub band_hit_rate: f64,
    pub baseline_hit_rate: f64,
    pub lift: f64,
}

impl WallBandStudy {
    pub fn to_json(&self) -> Value {
        json!({"samples": self.samples, "band_hit_rate": fnum(self.band_hit_rate),
               "baseline_hit_rate": fnum(self.baseline_hit_rate), "lift": fnum(self.lift)})
    }
}

/// How often the later spot stays inside [put wall, call wall]; the baseline is a band of the same width
/// centred on the spot at the time of the features.
pub fn wall_band_study(pairs: &[(&ChainFeatures, f64)]) -> WallBandStudy {
    let (mut samples, mut hits, mut baseline_hits) = (0i64, 0i64, 0i64);
    for (feats, later) in pairs {
        let (Some(cw), Some(pw)) = (feats.call_wall, feats.put_wall) else { continue };
        if !finite(*later) {
            continue;
        }
        let (low, high) = if pw.strike <= cw.strike { (pw.strike, cw.strike) } else { (cw.strike, pw.strike) };
        let width = high - low;
        if width <= 0.0 {
            continue;
        }
        samples += 1;
        hits += (low <= *later && *later <= high) as i64;
        baseline_hits += (feats.spot - width / 2.0 <= *later && *later <= feats.spot + width / 2.0) as i64;
    }
    if samples == 0 {
        return WallBandStudy { samples: 0, band_hit_rate: f64::NAN, baseline_hit_rate: f64::NAN, lift: f64::NAN };
    }
    let n = samples as f64;
    WallBandStudy {
        samples,
        band_hit_rate: hits as f64 / n,
        baseline_hit_rate: baseline_hits as f64 / n,
        lift: (hits - baseline_hits) as f64 / n,
    }
}

/// What `pairs_from_store` needs from the telemetry store (implemented by the store crate).
pub trait CaptureSource {
    /// Capture ids of the intraday snapshots between `start` and `end`, in time order.
    fn intraday_captures_between(&self, start: &Dt, end: &Dt) -> Vec<i64>;
    /// The frame of one capture.
    fn load_frame(&self, capture_id: i64) -> Option<ChainFrame>;
    /// The intraday snapshot in force at `at` (capture id and frame), if any.
    fn replay_intraday(&self, at: &Dt) -> Option<(i64, ChainFrame)>;
}

/// (features, spot `lookahead_minutes` later) for each intraday snapshot, same day only.
pub fn pairs_from_store<S: CaptureSource + ?Sized>(
    store: &S,
    start: &Dt,
    end: &Dt,
    lookahead_minutes: f64,
    cfg: &Settings,
) -> Vec<(ChainFeatures, f64)> {
    let mut out = vec![];
    let ahead = Duration::microseconds((lookahead_minutes * 60e6).round() as i64);
    for cap in store.intraday_captures_between(start, end) {
        let Some(frame) = store.load_frame(cap) else { continue };
        let Some((later_id, later)) = store.replay_intraday(&(frame.ts + ahead)) else { continue };
        if later_id == cap || later.ts.date_naive() != frame.ts.date_naive() {
            continue;
        }
        if let Ok(f) = analyze(&frame, None, None, None, &AnalyzeOptions::default(), cfg) {
            out.push((f, later.spot));
        }
    }
    out
}
