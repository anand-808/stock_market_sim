//! Step 22: buyer edge check (edge.py).
//!
//! A correct direction call still loses when the premium paid already priced the move in. For a candidate
//! option and a holding window this compares the implied move (ATM straddle for the window), the forecast move
//! (volatility forecast) and an optional move model, and works out the breakeven move, the probability of
//! exceeding it, the expected value after theta and costs, the IV percentile and the IV vs forecast gap. Events
//! inside the window are flagged (IV crush). The verdict is cheap, fair or rich.

use crate::buyer::{days, event_at};
use crate::strategies::strike_style;
use chrono::NaiveDate;
use dcore::clock::{date_iso, Dt};
use dcore::config::Settings;
use dcore::costs::CostModel;
use dcore::model::{finite, Event, Kind};
use dcore::num::{py_max, py_min};
use dcore::pyjson::{fnum, onum};
use quant::pricing::{atm_iv, black_76_value, implied_move, norm_cdf, percentile_rank, PricedChain};
use quant::util::{fmt_f, fmt_g};
use serde_json::{json, Map, Value};

pub const VERDICTS: [&str; 3] = ["cheap", "fair", "rich"];

/// sqrt(2 / pi).
pub const SQRT_2_OVER_PI: f64 = 0.7978845608028654;

/// `np.polynomial.hermite_e.hermegauss(40)` nodes and the weights divided by their sum.
pub const HERMITE_NODES: [f64; 40] = [-11.45337784154873, -10.481560534674266, -9.673556366934031, -8.949504543855554, -8.278940623659476, -7.646163764541462, -7.041738406453829, -6.459423377583767, -5.894805675372018, -5.344605445720086, -4.8062871920938735, -4.2778261563627495, -3.757559776168986, -3.24408873299987, -2.736208340465431, -2.232859218634872, -1.7330905906317213, -1.2360320047991582, -0.7408707252859305, -0.24683289602272435, 0.24683289602272435, 0.7408707252859305, 1.2360320047991582, 1.7330905906317213, 2.232859218634872, 2.736208340465431, 3.24408873299987, 3.757559776168986, 4.2778261563627495, 4.8062871920938735, 5.344605445720086, 5.894805675372018, 6.459423377583767, 7.041738406453829, 7.646163764541462, 8.278940623659476, 8.949504543855554, 9.673556366934031, 10.481560534674266, 11.45337784154873];
pub const HERMITE_WEIGHTS: [f64; 40] = [1.461839873869401e-29, 4.820467940200815e-25, 1.4486094315515697e-21, 1.12227520682712e-18, 3.3898534432483364e-16, 4.968088529197764e-14, 4.037638581695203e-12, 1.9891185260277719e-10, 6.32589718854888e-09, 1.360342421574878e-07, 2.0488974360814553e-06, 2.221177143247588e-05, 0.00017707292879924041, 0.0010558790169018133, 0.004773544881823359, 0.016537844142569407, 0.04427455520227685, 0.09217657917006077, 0.14992111176357076, 0.19105900966199035, 0.19105900966199035, 0.14992111176357076, 0.09217657917006077, 0.04427455520227685, 0.016537844142569407, 0.004773544881823359, 0.0010558790169018133, 0.00017707292879924041, 2.221177143247588e-05, 2.0488974360814553e-06, 1.360342421574878e-07, 6.32589718854888e-09, 1.9891185260277719e-10, 4.037638581695203e-12, 4.968088529197764e-14, 3.3898534432483364e-16, 1.12227520682712e-18, 1.4486094315515697e-21, 4.820467940200815e-25, 1.461839873869401e-29];

/// Expected absolute spot move over the window from an annual volatility forecast.
pub fn forecast_move_points(spot: f64, sigma: f64, window_days: f64) -> f64 {
    let t = py_max(window_days, 0.0) / 365.0;
    spot * sigma * t.sqrt() * SQRT_2_OVER_PI
}

#[derive(Clone, Debug, PartialEq)]
pub struct EdgeVerdict {
    pub expiry: NaiveDate,
    pub kind: &'static str,
    pub strike: f64,
    pub style: Option<String>,
    pub window_days: f64,
    /// per option, at the touch
    pub premium: f64,
    /// round-trip costs per option, in price points
    pub cost_points: f64,
    pub implied_move: f64,
    pub forecast_move: f64,
    pub model_move: Option<f64>,
    /// spot move needed by the end of the window (signed)
    pub balance_move: f64,
    pub prob_exceed: f64,
    /// expected value per option after theta and costs, in price points
    pub ev_per_option: f64,
    /// in currency for the units asked
    pub ev: f64,
    pub iv: f64,
    pub iv_percentile: f64,
    /// IV minus the forecast
    pub iv_gap: f64,
    pub iv_crush_event: Option<String>,
    pub verdict: &'static str,
    pub suggestion: Option<String>,
    pub reasons: Vec<String>,
}

impl EdgeVerdict {
    /// `verdict.__dict__` (the expiry as ISO text).
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("expiry".into(), json!(date_iso(self.expiry)));
        m.insert("kind".into(), json!(self.kind));
        m.insert("strike".into(), fnum(self.strike));
        m.insert("style".into(), json!(self.style));
        m.insert("window_days".into(), fnum(self.window_days));
        m.insert("premium".into(), fnum(self.premium));
        m.insert("cost_points".into(), fnum(self.cost_points));
        m.insert("implied_move".into(), fnum(self.implied_move));
        m.insert("forecast_move".into(), fnum(self.forecast_move));
        m.insert("model_move".into(), onum(self.model_move));
        m.insert("balance_move".into(), fnum(self.balance_move));
        m.insert("prob_exceed".into(), fnum(self.prob_exceed));
        m.insert("ev_per_option".into(), fnum(self.ev_per_option));
        m.insert("ev".into(), fnum(self.ev));
        m.insert("iv".into(), fnum(self.iv));
        m.insert("iv_percentile".into(), fnum(self.iv_percentile));
        m.insert("iv_gap".into(), fnum(self.iv_gap));
        m.insert("iv_crush_event".into(), json!(self.iv_crush_event));
        m.insert("verdict".into(), json!(self.verdict));
        m.insert("suggestion".into(), json!(self.suggestion));
        m.insert("reasons".into(), json!(self.reasons));
        Value::Object(m)
    }
}

fn value_after(kind: Kind, strike: f64, spot_then: f64, ratio: f64, tau_left: f64, iv: f64, rate: f64) -> f64 {
    black_76_value(spot_then * ratio, strike, tau_left, iv, rate, kind)
}

/// Spot level at the end of the window where the option is worth `need` (bisection).
#[allow(clippy::too_many_arguments)]
fn balance_level(kind: Kind, strike: f64, ratio: f64, tau_left: f64, iv: f64, rate: f64, need: f64, spot: f64) -> f64 {
    let rising = kind == Kind::Upper;
    let (mut lo, mut hi) = (spot * 0.5, spot * 1.5);
    let f = |x: f64| value_after(kind, strike, x, ratio, tau_left, iv, rate) - need;
    if (rising && f(hi) < 0.0) || (!rising && f(lo) < 0.0) {
        return f64::NAN;
    }
    for _ in 0..80 {
        let mid = 0.5 * (lo + hi);
        let above = f(mid) >= 0.0;
        if rising {
            if above {
                hi = mid;
            } else {
                lo = mid;
            }
        } else if above {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    0.5 * (lo + hi)
}

fn events_in_window<'a>(events: &'a [Event], start: Dt, window_days: f64, min_importance: i64, cfg: &Settings) -> Option<&'a Event> {
    let end = start + days(window_days);
    events.iter().find(|ev| {
        let at = event_at(ev, cfg);
        ev.importance >= min_importance && start < at && at <= end
    })
}

/// A move model: function(priced, window_days) -> expected absolute move in points.
pub type MoveModel<'a> = &'a dyn Fn(&PricedChain, f64) -> f64;

/// Keyword arguments of `edge_check` and `scan_edges` (Python defaults).
#[derive(Clone)]
pub struct EdgeOpts<'a> {
    pub costs: Option<CostModel>,
    pub units: i64,
    pub iv_history: Vec<f64>,
    pub events: &'a [Event],
    pub move_model: Option<MoveModel<'a>>,
    pub band: f64,
    pub crush_pct: f64,
    pub min_event_importance: i64,
}

impl Default for EdgeOpts<'_> {
    fn default() -> Self {
        EdgeOpts {
            costs: None,
            units: 1,
            iv_history: vec![],
            events: &[],
            move_model: None,
            band: 0.1,
            crush_pct: 0.15,
            min_event_importance: 3,
        }
    }
}

/// Cheap, fair or rich verdict for buying one option over a holding window.
#[allow(clippy::too_many_arguments)]
pub fn edge_check(
    priced: &PricedChain,
    kind: Kind,
    strike: f64,
    expiry: NaiveDate,
    window_days: f64,
    sigma_forecast: f64,
    cfg: &Settings,
    o: &EdgeOpts,
    style: Option<&str>,
) -> Result<EdgeVerdict, String> {
    let costs = o.costs.unwrap_or_else(|| CostModel::from_settings(cfg));
    let spot = priced.frame.spot;
    let tau = *priced.taus.get(&expiry).ok_or_else(|| date_iso(expiry))?;
    let window_days = py_min(window_days, tau * 365.0);
    let tau_left = py_max(tau - window_days / 365.0, 0.0);
    let ratio = priced.futures[&expiry] / spot;
    let row = priced
        .row(expiry, strike, kind)
        .ok_or_else(|| format!("strike {} is not quoted on {}", fmt_g(strike), date_iso(expiry)))?;
    let iv = if finite(row.iv) { row.iv } else { row.curve_iv };
    let premium = if finite(row.row.ask) && row.row.ask > 0.0 { row.row.ask } else { row.market_value };
    let mult = cfg.unit_multiple as f64;
    let cost_points = (2.0 * costs.order_cost(premium, mult)) / mult + 2.0 * costs.slippage_points;
    let need = premium + cost_points;
    let mut reasons: Vec<String> = vec![];

    let crush = events_in_window(o.events, priced.now, window_days, o.min_event_importance, cfg);
    let iv_after = if crush.is_some() { iv * (1.0 - o.crush_pct) } else { iv };
    if let Some(c) = crush {
        reasons.push(format!("IV crush risk: {} on {} falls inside the window", c.title, date_iso(c.day)));
    }

    let latent = implied_move(priced, expiry, Some(window_days)).points;
    let forecast = forecast_move_points(spot, sigma_forecast, window_days);
    let (model, baseline) = match o.move_model {
        Some(f) => {
            let m = f(priced, window_days);
            (Some(m), 0.5 * (forecast + m))
        }
        None => (None, forecast),
    };

    let level = balance_level(kind, strike, ratio, tau_left, iv_after, priced.rate, need, spot);
    let balance = if finite(level) { level - spot } else { f64::NAN };
    let sig = sigma_forecast * (py_max(window_days, 1e-6) / 365.0).sqrt();
    let prob = if finite(level) {
        let z = (level / spot).ln() / sig + 0.5 * sig;
        if kind == Kind::Upper {
            1.0 - norm_cdf(z)
        } else {
            norm_cdf(z)
        }
    } else {
        0.0
    };

    let drift = -0.5 * sig * sig;
    let mut values = [0.0f64; 40];
    for (v, z) in values.iter_mut().zip(HERMITE_NODES.iter()) {
        let end = spot * (drift + sig * z).exp();
        *v = value_after(kind, strike, end, ratio, tau_left, iv_after, priced.rate);
    }
    let ev_per_option = quant::util::dot_small(&values, &HERMITE_WEIGHTS) - need;

    let hist: Vec<f64> = o.iv_history.iter().copied().filter(|h| finite(*h)).collect();
    let pct = if hist.is_empty() { f64::NAN } else { percentile_rank(atm_iv(priced, expiry), &hist) };
    let iv_gap = iv - sigma_forecast;

    let move_ratio = if baseline > 0.0 { latent / baseline } else { f64::INFINITY };
    let mut verdict;
    if move_ratio > 1.0 + o.band {
        verdict = "rich";
        reasons.push(format!(
            "implied move {} is {}x the expected move {}",
            fmt_f(latent, 1, false, true),
            fmt_f(move_ratio, 2, false, false),
            fmt_f(baseline, 1, false, true)
        ));
    } else if move_ratio < 1.0 - o.band {
        verdict = "cheap";
        reasons.push(format!(
            "implied move {} is only {}x the expected move {}",
            fmt_f(latent, 1, false, true),
            fmt_f(move_ratio, 2, false, false),
            fmt_f(baseline, 1, false, true)
        ));
    } else {
        verdict = "fair";
        reasons.push(format!(
            "implied move {} is close to the expected move {}",
            fmt_f(latent, 1, false, true),
            fmt_f(baseline, 1, false, true)
        ));
    }
    if crush.is_some() && verdict == "cheap" {
        verdict = "fair";
    }
    if ev_per_option < 0.0 {
        reasons.push(format!(
            "expected value after theta and costs is {} points per option",
            fmt_f(ev_per_option, 1, false, true)
        ));
    }
    let suggestion = if verdict == "rich" || crush.is_some() {
        Some("Premium is rich: switch to an debit spread (buy this strike, sell a further one) or skip".to_string())
    } else {
        None
    };
    Ok(EdgeVerdict {
        expiry,
        kind: kind.value(),
        strike,
        style: style.map(|s| s.to_string()),
        window_days,
        premium,
        cost_points,
        implied_move: latent,
        forecast_move: forecast,
        model_move: model,
        balance_move: balance,
        prob_exceed: prob,
        ev_per_option,
        ev: ev_per_option * mult * o.units as f64,
        iv,
        iv_percentile: pct,
        iv_gap,
        iv_crush_event: crush.map(|c| c.title.clone()),
        verdict,
        suggestion,
        reasons,
    })
}

/// Edge verdicts for the candidate strikes of each strike style, kind and live expiry (Python defaults:
/// styles atm, itm, otm; both kinds; every live expiry when `expiries` is empty).
#[allow(clippy::too_many_arguments)]
pub fn scan_edges(
    priced: &PricedChain,
    window_days: f64,
    sigma_forecast: f64,
    cfg: &Settings,
    styles: &[&str],
    kinds: &[Kind],
    expiries: &[NaiveDate],
    o: &EdgeOpts,
) -> Vec<EdgeVerdict> {
    let mut out = vec![];
    let live: Vec<NaiveDate> = if expiries.is_empty() {
        priced.expiries().into_iter().filter(|h| priced.taus[h] > 0.0).collect()
    } else {
        expiries.to_vec()
    };
    for expiry in live {
        for &kind in kinds {
            let sign = if kind == Kind::Upper { 1.0 } else { -1.0 };
            for &style in styles {
                let aim = strike_style(style).expect("unknown strike style");
                let Some(row) = priced.nearest_delta(expiry, kind, sign * aim) else { continue };
                if let Ok(v) = edge_check(priced, kind, row.strike(), expiry, window_days, sigma_forecast, cfg, o, Some(style)) {
                    out.push(v);
                }
            }
        }
    }
    out
}

/// `scan_edges` with the default styles and kinds.
pub fn scan_edges_default(
    priced: &PricedChain,
    window_days: f64,
    sigma_forecast: f64,
    cfg: &Settings,
    expiries: &[NaiveDate],
    o: &EdgeOpts,
) -> Vec<EdgeVerdict> {
    scan_edges(priced, window_days, sigma_forecast, cfg, &["atm", "itm", "otm"], &[Kind::Upper, Kind::Lower], expiries, o)
}

/// The edge verdict list as JSON (`[e.__dict__ for e in edges]`).
pub fn edges_json(edges: &[EdgeVerdict]) -> Value {
    Value::Array(edges.iter().map(|e| e.to_json()).collect())
}
