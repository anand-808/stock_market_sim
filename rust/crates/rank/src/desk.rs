//! Desk view: one JSON-ready value per snapshot for the local UI (optionselling/desk.py).
//!
//! Trades the pricing engine, the chain analyzer and every strategy in the library on a frame and returns plain
//! values (NaN and infinities become null) so the page can render without any further computation. Accepts the
//! page's inputs: settings overrides, edited strategy templates (units, exit rules, strike-rule values) and a
//! custom strategy typed in leg by leg.
//!
//! The page polls this every few seconds, so the expensive parts are kept in small caches keyed on a 128-bit
//! fingerprint of everything they read (frame contents, settings, the time, the page's inputs, the history):
//! the priced chain and its analysis, the 61 library strategy views, the volatility, carry, evaluation and pick
//! views. A hit returns exactly what a fresh computation would.

use std::collections::hash_map::DefaultHasher;
use std::collections::VecDeque;
use std::fmt::{self, Debug, Write as _};
use std::hash::Hasher;
use std::sync::Arc;

use chrono::NaiveDate;
use dcore::clock::{date_iso, dt_iso, Dt, Holidays};
use dcore::config::Settings;
use dcore::model::{finite, ChainFrame, ChainRow, Event, Kind};
use dcore::num::{np_linspace, py_max, py_round, py_round0};
use dcore::pyjson::{fnum, truthy};
use decide::evaluator::{evaluate_entry, Book, EvalInputs, EvaluatorSettings, HardRules, PremiumModel as PremiumModelTrait};
use decide::levels::HoldPlan;
use decide::picker::{pick_view, sessions_to_expiry, PickerRules};
use indexmap::IndexMap;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use quant::analyzer::{analyze, summary_text, AnalyzeOptions, ChainFeatures, StrikeActivity, CAUTION};
use quant::fall_response::{fall_table_cached, FallResponseTable};
use quant::pricing::{atm_iv, black_76_value, implied_move, percentile_rank, price_chain, PricedChain};
use quant::regime::{regime_view, RegimeView};
use quant::util::{fmt_g, Bar};
use quant::volatility::{fit_cached, forecast_report};
use serde_json::{json, Map, Value};
use store::news::{calendar_features, is_major, news_features, NewsItem, NewsRules, NewsSL};
use strat::carry::{carry_decision, gap_model_cached, CarryInputs, CarryRules};
use strat::edge::{edges_json, scan_edges_default, EdgeOpts};
use strat::strategies::{
    build, describe, extremes, payoff_at_expiry, pick_expiry, side_of, strategy_info,
    template_from_dict, template_to_dict, with_holding, ExitRules, Leg, StrategyBuild, StrategyTemplate,
    DIRECT, FULL_LIBRARY, INVERSE, LIBRARY,
};

use crate::premium_model::trained_premium_model;
use crate::ranker::TodayBar;
use crate::suggest::{suggest, SuggestOptions};

pub const TABLE_MOVES_PCT: [i64; 7] = [-3, -2, -1, 0, 1, 2, 3];
pub const CUSTOM_KEY: &str = "custom";
pub const CUSTOM_TITLE: &str = "Custom strategy";
pub const MAX_CUSTOM_LEGS: usize = 12;

/// Integer or float limits of a page input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Limit {
    Int(i64, i64),
    Float(f64, f64),
}

/// Settings the page may override: (name, type and range).
pub const SETTING_LIMITS: [(&str, Limit); 7] = [
    ("unit_multiple", Limit::Int(1, 100_000)),
    ("carry_rate", Limit::Float(0.0, 0.5)),
    ("scan_move_pct", Limit::Float(0.005, 0.5)),
    ("exposure_pct", Limit::Float(0.0, 0.5)),
    ("fee_per_order", Limit::Float(0.0, 1000.0)),
    ("levy_pct", Limit::Float(0.0, 0.05)),
    ("slippage_points", Limit::Float(0.0, 50.0)),
];

pub const EXIT_LIMITS: [(&str, Limit); 3] = [
    ("sl_multiple", Limit::Float(0.01, 20.0)),
    ("target_fraction", Limit::Float(0.01, 1.0)),
    ("time_exit_minutes", Limit::Int(0, 600)),
];

/// Edited templates from the page: {key: (template, units)}.
pub type Templates = IndexMap<String, (StrategyTemplate, i64)>;

// ------------------------------------------------------------------------------------------------
// Input parsing
// ------------------------------------------------------------------------------------------------

/// Python's `float(text)`: surrounding whitespace, underscores between digits, inf / infinity / nan.
pub fn parse_py_float(text: &str) -> Option<f64> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    let cleaned: String;
    let t = if t.contains('_') {
        let b = t.as_bytes();
        for (i, &c) in b.iter().enumerate() {
            if c == b'_' && (i == 0 || i + 1 == b.len() || !b[i - 1].is_ascii_digit() || !b[i + 1].is_ascii_digit()) {
                return None;
            }
        }
        cleaned = t.replace('_', "");
        cleaned.as_str()
    } else {
        t
    };
    let lower = t.to_ascii_lowercase();
    let body = lower.trim_start_matches(['+', '-']);
    if lower.len() - body.len() > 1 {
        return None;
    }
    let negative = lower.starts_with('-');
    match body {
        "inf" | "infinity" => return Some(if negative { f64::NEG_INFINITY } else { f64::INFINITY }),
        "nan" => return Some(f64::NAN),
        _ => {}
    }
    if !body.bytes().all(|c| c.is_ascii_digit() || matches!(c, b'.' | b'e' | b'+' | b'-')) {
        return None;
    }
    t.parse::<f64>().ok()
}

/// `float(raw)` of a page value; None where Python raises TypeError or ValueError.
fn py_float(raw: &Value) -> Option<f64> {
    match raw {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::String(s) => parse_py_float(s),
        _ => None,
    }
}

/// A page number in range (`_bounded`): an i64 for integer limits (truncated like `int(float(raw))`).
fn bounded(name: &str, raw: &Value, limit: Limit) -> Result<f64, String> {
    let not_number = || format!("{name} must be a number");
    let x = py_float(raw).ok_or_else(not_number)?;
    let (value, lo, hi) = match limit {
        Limit::Float(lo, hi) => (x, lo, hi),
        Limit::Int(lo, hi) => {
            if x.is_nan() {
                return Err(not_number());
            }
            if x.is_infinite() {
                // int(float("inf")) raises OverflowError, which _bounded does not catch.
                return Err("cannot convert float infinity to integer".into());
            }
            (x.trunc(), lo as f64, hi as f64)
        }
    };
    if !(lo <= value && value <= hi) {
        return Err(format!("{name} must be between {} and {}", fmt_g(lo), fmt_g(hi)));
    }
    Ok(value)
}

pub fn bounded_f(name: &str, raw: &Value, lo: f64, hi: f64) -> Result<f64, String> {
    bounded(name, raw, Limit::Float(lo, hi))
}

pub fn bounded_i(name: &str, raw: &Value, lo: i64, hi: i64) -> Result<i64, String> {
    bounded(name, raw, Limit::Int(lo, hi)).map(|v| v as i64)
}

fn blank(v: &Value) -> bool {
    matches!(v, Value::Null) || matches!(v, Value::String(s) if s.is_empty())
}

/// Copy of cfg with whitelisted, range-checked overrides from the page.
pub fn settings_with(cfg: &Settings, overrides: Option<&Value>) -> Result<Settings, String> {
    let mut out = cfg.clone();
    let Some(Value::Object(m)) = overrides else { return Ok(out) };
    for (name, raw) in m {
        if blank(raw) {
            continue;
        }
        let Some((_, limit)) = SETTING_LIMITS.iter().find(|(n, _)| n == name) else {
            return Err(format!("unknown setting {name}"));
        };
        let v = bounded(name, raw, *limit)?;
        match name.as_str() {
            "unit_multiple" => out.unit_multiple = v as i64,
            "carry_rate" => out.carry_rate = v,
            "scan_move_pct" => out.scan_move_pct = v,
            "exposure_pct" => out.exposure_pct = v,
            "fee_per_order" => out.fee_per_order = v,
            "levy_pct" => out.levy_pct = v,
            "slippage_points" => out.slippage_points = v,
            _ => unreachable!(),
        }
    }
    Ok(out)
}

/// `{name: getattr(cfg, name) for name in SETTING_LIMITS}`.
pub fn settings_json(cfg: &Settings) -> Value {
    json!({
        "unit_multiple": cfg.unit_multiple,
        "carry_rate": fnum(cfg.carry_rate),
        "scan_move_pct": fnum(cfg.scan_move_pct),
        "exposure_pct": fnum(cfg.exposure_pct),
        "fee_per_order": fnum(cfg.fee_per_order),
        "levy_pct": fnum(cfg.levy_pct),
        "slippage_points": fnum(cfg.slippage_points),
    })
}

fn exit_from(raw: Option<&Value>, fallback: ExitRules) -> Result<ExitRules, String> {
    let mut out = fallback;
    if let Some(Value::Object(m)) = raw {
        for (name, value) in m {
            let Some((_, limit)) = EXIT_LIMITS.iter().find(|(n, _)| n == name) else { continue };
            if blank(value) {
                continue;
            }
            let v = bounded(&name.replace('_', " "), value, *limit)?;
            match name.as_str() {
                "sl_multiple" => out.sl_multiple = v,
                "target_fraction" => out.target_fraction = v,
                _ => out.time_exit_minutes = v as i64,
            }
        }
    }
    Ok(out)
}

/// {key: template dict (+ "units")} from the page -> {key: (StrategyTemplate, units)}.
pub fn parse_template_overrides(raw: Option<&Value>) -> Result<Templates, String> {
    let mut out = Templates::new();
    let Some(Value::Object(m)) = raw else { return Ok(out) };
    for (key, spec) in m {
        let Some(default) = FULL_LIBRARY.get(key) else {
            return Err(format!("unknown strategy {key}"));
        };
        let Value::Object(spec) = spec else {
            return Err(format!("strategy {key} must be an object"));
        };
        let mut data = spec.clone();
        let units_raw = data.shift_remove("units").unwrap_or(json!(1));
        let units = bounded_i("units", &units_raw, 1, 1000)?;
        data.insert("key".into(), json!(key));
        data.entry("title").or_insert_with(|| json!(default.title));
        data.entry("defined_risk").or_insert_with(|| json!(default.defined_risk));
        data.entry("family").or_insert_with(|| json!(default.family));
        let exit_raw = data.get("exit").cloned();
        check_spec_kinds(key, &data)?;
        let mut template =
            template_from_dict(&Value::Object(data)).map_err(|e| format!("strategy {key} is malformed: {e}"))?;
        template.exit = exit_from(exit_raw.as_ref(), default.exit)?;
        out.insert(key.clone(), (template, units));
    }
    Ok(out)
}

/// Python's `template_from_dict` reads each spec's kind first: a missing one is a KeyError (reported as
/// malformed), an unknown one a ValueError that reaches the page as it is.
fn check_spec_kinds(key: &str, data: &serde_json::Map<String, Value>) -> Result<(), String> {
    let Some(specs) = data.get("specs") else { return Err(format!("strategy {key} is malformed: 'specs'")) };
    let Some(specs) = specs.as_array() else { return Ok(()) };
    for s in specs {
        let Some(kind) = s.get("kind") else {
            if s.is_object() {
                return Err(format!("strategy {key} is malformed: 'kind'"));
            }
            return Ok(());
        };
        let text = match kind {
            Value::String(t) => t.clone(),
            other => other.to_string(),
        };
        if Kind::parse(&text).is_err() {
            return Err(match kind {
                Value::String(t) => format!("unknown kind: '{t}'"),
                other => format!("unknown kind: {other}"),
            });
        }
        let side_ok = matches!(s.get("side"), Some(Value::String(_)) | Some(Value::Number(_)));
        if s.get("side").is_none() {
            return Err(format!("strategy {key} is malformed: 'side'"));
        }
        if !side_ok {
            return Ok(());
        }
    }
    Ok(())
}

// ------------------------------------------------------------------------------------------------
// Strategy views
// ------------------------------------------------------------------------------------------------

fn iv_now(priced: &PricedChain) -> impl Fn(&Leg) -> f64 + '_ {
    move |c: &Leg| {
        let current = priced.current_iv(c.expiry, c.strike, c.kind);
        if finite(current) {
            current
        } else {
            c.entry_iv
        }
    }
}

/// Numbers for the page, cut to what a chart can show (keeps the JSON small).
fn rounded(values: &[f64], places: i32) -> Value {
    Value::Array(values.iter().map(|&v| fnum(py_round(v, places))).collect())
}

fn nums(values: &[f64]) -> Value {
    Value::Array(values.iter().map(|&v| fnum(v)).collect())
}

/// Black-76 values of single legs along a fixed grid of spot prices, shared by the strategies of one desk view
/// (most of the 61 library strategies reuse a few strikes). Each entry is exactly what `payoff_today` computes
/// for that leg, so the summed payoffs are bit for bit the same.
pub struct LegCurves {
    grid: Vec<f64>,
    values: std::collections::HashMap<(u64, bool, u64, u64, u64, u64), Arc<Vec<f64>>>,
}

impl LegCurves {
    pub fn new(grid: Vec<f64>) -> LegCurves {
        LegCurves { grid, values: Default::default() }
    }

    /// `payoff_today(b, grid, tau, rate, iv_for=iv_for, futures_ratio=ratio, days_ahead=days_ahead)` (IV shift 0,
    /// IV floor 1e-4, 365-day year).
    fn payoff(&mut self, b: &StrategyBuild, tau: f64, rate: f64, iv_for: &dyn Fn(&Leg) -> f64, ratio: f64, days_ahead: f64) -> Vec<f64> {
        let ratio = if ratio != 0.0 { ratio } else { b.futures_at_build / b.spot_at_build };
        let tau = py_max(tau - days_ahead / 365.0, 0.0);
        let mut total = vec![0.0; self.grid.len()];
        for c in &b.legs {
            let mut base = iv_for(c);
            if !finite(base) {
                base = c.entry_iv;
            }
            let iv = py_max(base + 0.0, 1e-4);
            let key = (c.strike.to_bits(), c.kind == Kind::Upper, iv.to_bits(), tau.to_bits(), ratio.to_bits(), rate.to_bits());
            let grid = &self.grid;
            let v = self
                .values
                .entry(key)
                .or_insert_with(|| Arc::new(grid.iter().map(|&x| black_76_value(x * ratio, c.strike, tau, iv, rate, c.kind)).collect()))
                .clone();
            let qty = (c.side * c.units * b.multiple) as f64;
            for (t, &v) in total.iter_mut().zip(v.iter()) {
                *t += qty * (v - c.entry);
            }
        }
        total
    }
}

/// Grids of `strategy_view`: the curve (spot +-span_pct in `points` steps) and the payoff table.
fn view_grids(spot: f64, span_pct: f64, points: usize) -> (Vec<f64>, Vec<f64>) {
    let grid: Vec<f64> = np_linspace(-span_pct, span_pct, points).into_iter().map(|x| spot * (1.0 + x)).collect();
    let table_grid: Vec<f64> = TABLE_MOVES_PCT.iter().map(|&m| spot * (1.0 + m as f64 / 100.0)).collect();
    (grid, table_grid)
}

/// describe() plus the payoff curves (at expiry, today, after N days) and the payoff table (Python defaults:
/// span_pct 0.04, points 121, after_days 1.0).
pub fn strategy_view(
    b: &StrategyBuild,
    priced: &PricedChain,
    cfg: &Settings,
    span_pct: f64,
    points: usize,
    after_days: f64,
) -> Result<Value, String> {
    let (grid, table_grid) = view_grids(priced.frame.spot, span_pct, points);
    strategy_view_with(b, priced, cfg, after_days, &mut LegCurves::new(grid), &mut LegCurves::new(table_grid))
}

/// `strategy_view` with the leg values shared through `curve` and `table` (grids from `view_grids`).
fn strategy_view_with(
    b: &StrategyBuild,
    priced: &PricedChain,
    cfg: &Settings,
    after_days: f64,
    curve: &mut LegCurves,
    table: &mut LegCurves,
) -> Result<Value, String> {
    let expiry = b.expiry()?;
    let spot = priced.frame.spot;
    let ratio = priced.futures[&expiry] / spot;
    let tau = *priced.taus.get(&expiry).ok_or_else(|| date_iso(expiry))?;
    let iv_for = iv_now(priced);
    let mut desc = describe(b, priced, cfg)?;
    let m = desc.as_object_mut().expect("describe gives an object");
    let today = curve.payoff(b, tau, priced.rate, &iv_for, ratio, 0.0);
    let after = curve.payoff(b, tau, priced.rate, &iv_for, ratio, after_days);
    m.insert(
        "curve".into(),
        json!({
            "prices": rounded(&curve.grid, 2),
            "at_expiry": rounded(&payoff_at_expiry(b, &curve.grid), 2),
            "today": rounded(&today, 2),
            "after": rounded(&after, 2),
            "after_days": fnum(after_days),
        }),
    );
    let h = payoff_at_expiry(b, &table.grid);
    let t = table.payoff(b, tau, priced.rate, &iv_for, ratio, 0.0);
    let a = table.payoff(b, tau, priced.rate, &iv_for, ratio, after_days);
    let rows: Vec<Value> = (0..TABLE_MOVES_PCT.len())
        .map(|i| {
            json!({"move_pct": TABLE_MOVES_PCT[i], "price": fnum(table.grid[i]), "at_expiry": fnum(h[i]),
                   "today": fnum(t[i]), "after": fnum(a[i])})
        })
        .collect();
    m.insert("table".into(), Value::Array(rows));
    Ok(desc)
}

/// The strategy's own payoff at expiry, for its icon on the page (Python default points 41).
pub fn payoff_icon(b: &StrategyBuild, spot: f64, points: usize) -> Value {
    let mut far = f64::NAN;
    for (i, c) in b.legs.iter().enumerate() {
        let d = (c.strike - spot).abs();
        far = if i == 0 { d } else { py_max(far, d) };
    }
    let reach = py_max(far, spot * 0.004) * 1.8 + spot * 0.003;
    let grid = np_linspace(spot - reach, spot + reach, points);
    json!({"prices": rounded(&grid, 1), "pnl": rounded(&payoff_at_expiry(b, &grid), 1), "spot": fnum(spot)})
}

fn outlook_about(key: &str) -> (&'static str, &'static str) {
    strategy_info(key).unwrap_or(("neutral", ""))
}

/// The expiry a strategy is built on: the one picked on the page, whatever the strategy's own rule says. Only with
/// none picked does a strategy with a rule (every buying one has it) choose for itself; the rest take the nearest.
fn expiry_for(template: &StrategyTemplate, priced: &PricedChain, on: BuildOn) -> NaiveDate {
    if on.picked || template.expiry_rule.is_none() {
        return on.expiry;
    }
    pick_expiry(priced, template.expiry_rule.as_ref()).unwrap_or(on.expiry)
}

/// The page's expiry for the strategies, and whether it was picked there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuildOn {
    pub expiry: NaiveDate,
    pub picked: bool,
}

#[allow(clippy::too_many_arguments)]
fn library_view(
    key: &str,
    template: &StrategyTemplate,
    units: i64,
    priced: &PricedChain,
    on: BuildOn,
    cfg: &Settings,
    edited: bool,
    after_days: f64,
    memo: &mut (LegCurves, LegCurves),
) -> Value {
    let mut built = || -> Result<Value, String> {
        let b = build(template, priced, Some(expiry_for(template, priced, on)), units, None, "mid", cfg)?;
        let mut view = strategy_view_with(&b, priced, cfg, after_days, &mut memo.0, &mut memo.1)?;
        view.as_object_mut().unwrap().insert("icon".into(), payoff_icon(&b, priced.frame.spot, 41));
        Ok(view)
    };
    let mut view = match built() {
        Ok(v) => v,
        Err(err) => json!({"key": key, "title": template.title, "error": err}),
    };
    let m = view.as_object_mut().unwrap();
    let (outlook, about) = outlook_about(key);
    m.insert("edited".into(), json!(edited));
    m.insert("units".into(), json!(units));
    m.insert("family".into(), json!(template.family));
    m.insert("outlook".into(), json!(outlook));
    m.insert("about".into(), json!(about));
    view
}

/// Python's `str(value)` for the few page values the custom legs read as text.
fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Null => "None".into(),
        other => other.to_string(),
    }
}

fn kind_of(raw: &Value) -> Result<Kind, String> {
    let text = py_str(raw);
    Kind::parse(&text).map_err(|_| match raw {
        Value::String(s) => format!("unknown kind: '{s}'"),
        other => format!("unknown kind: {}", py_str(other)),
    })
}

/// A strategy typed in by hand: legs with kind, side, strike, units and optional entry.
pub fn custom_build(spec: &Value, priced: &PricedChain, expiry: NaiveDate, cfg: &Settings) -> Result<StrategyBuild, String> {
    let raw_legs: &[Value] = match spec.get("legs") {
        Some(Value::Array(a)) => a,
        Some(v) if truthy(v) => return Err("legs must be a list".into()),
        _ => &[],
    };
    if raw_legs.is_empty() {
        return Err("add at least one leg".into());
    }
    if raw_legs.len() > MAX_CUSTOM_LEGS {
        return Err(format!("at most {MAX_CUSTOM_LEGS} legs"));
    }
    let fwd = priced.futures[&expiry];
    let tau = priced.taus[&expiry];
    let curve = priced.curves.get(&expiry);
    let fallback_iv = if finite(priced.frame.vix) { priced.frame.vix / 100.0 } else { 0.15 };
    let default_kind = json!("U");
    let default_side = json!("inverse");
    let one = json!(1);
    let mut legs = Vec::with_capacity(raw_legs.len());
    for (i, raw) in raw_legs.iter().enumerate() {
        let i = i + 1;
        let kind = kind_of(raw.get("kind").unwrap_or(&default_kind))?;
        let side_raw = py_str(raw.get("side").unwrap_or(&default_side)).to_lowercase();
        let side = match side_raw.as_str() {
            "inverse" | "-1" => INVERSE,
            "direct" | "1" => DIRECT,
            _ => return Err(format!("leg {i}: side must be inverse or direct")),
        };
        let strike = bounded_f(&format!("leg {i} strike"), raw.get("strike").unwrap_or(&Value::Null), 1e-6, 1e9)?;
        let units = bounded_i(&format!("leg {i} units"), raw.get("units").unwrap_or(&one), 1, 1000)?;
        let row = priced.row(expiry, strike, kind);
        let mut iv = priced.current_iv(expiry, strike, kind);
        if !finite(iv) {
            iv = match curve {
                Some(c) => c.iv_at(strike),
                None => fallback_iv,
            };
        }
        let entry = match raw.get("entry") {
            None => None,
            Some(v) if blank(v) => None,
            Some(v) => Some(bounded_f(&format!("leg {i} entry"), v, 0.0, 1e9)?),
        };
        let entry = match entry {
            Some(e) => e,
            None => match row {
                Some(p) if finite(p.market_value) && p.market_value > 0.0 => p.market_value,
                _ => black_76_value(fwd, strike, tau, iv, priced.rate, kind),
            },
        };
        legs.push(Leg::new(kind, strike, expiry, side, units, entry, iv));
    }
    let exit = exit_from(spec.get("exit"), LIBRARY["short_straddle"].exit)?;
    let mut b = StrategyBuild {
        key: CUSTOM_KEY.into(),
        title: CUSTOM_TITLE.into(),
        legs,
        multiple: cfg.unit_multiple,
        exit,
        defined_risk: false,
        spot_at_build: priced.frame.spot,
        futures_at_build: fwd,
        built_at: Some(priced.now),
    };
    b.defined_risk = finite(extremes(&b)?.1);
    Ok(b)
}

fn custom_view(spec: &Value, priced: &PricedChain, expiry: NaiveDate, cfg: &Settings, after_days: f64) -> Value {
    let built = (|| -> Result<Value, String> {
        let b = custom_build(spec, priced, expiry, cfg)?;
        let mut view = strategy_view(&b, priced, cfg, 0.04, 121, after_days)?;
        let m = view.as_object_mut().unwrap();
        m.insert("family".into(), json!(side_of(&b)));
        m.insert("icon".into(), payoff_icon(&b, priced.frame.spot, 41));
        Ok(view)
    })();
    let mut view = match built {
        Ok(v) => v,
        Err(err) => json!({"key": CUSTOM_KEY, "title": CUSTOM_TITLE, "error": err, "family": "custom"}),
    };
    view.as_object_mut().unwrap().insert("edited".into(), json!(true));
    view
}

// ------------------------------------------------------------------------------------------------
// Caches
// ------------------------------------------------------------------------------------------------

/// A 128-bit fingerprint of everything fed in (two independently keyed SipHash streams). Small inputs go in as
/// their Debug text; the big ones (frames, daily bars, headlines) field by field, which is much cheaper.
struct Fingerprint {
    a: DefaultHasher,
    b: DefaultHasher,
}

impl Fingerprint {
    fn new(tag: &str) -> Fingerprint {
        let mut f = Fingerprint { a: DefaultHasher::new(), b: DefaultHasher::new() };
        f.b.write(b"second stream\x1f");
        f.add(tag);
        f
    }

    fn add<T: Debug + ?Sized>(&mut self, v: &T) -> &mut Self {
        let _ = write!(self, "{v:?}\u{1f}");
        self
    }

    fn bytes(&mut self, v: &[u8]) -> &mut Self {
        self.a.write(v);
        self.b.write(v);
        self.a.write_u8(0x1f);
        self.b.write_u8(0x1f);
        self
    }

    fn u64(&mut self, v: u64) -> &mut Self {
        self.a.write_u64(v);
        self.b.write_u64(v);
        self
    }

    fn f64(&mut self, v: f64) -> &mut Self {
        self.u64(v.to_bits())
    }

    fn opt_f64(&mut self, v: Option<f64>) -> &mut Self {
        match v {
            None => self.u64(0x6e6f6e65),
            Some(x) => self.u64(1).f64(x),
        }
    }

    fn dt(&mut self, v: &Dt) -> &mut Self {
        self.u64(v.timestamp() as u64).u64(v.timestamp_subsec_nanos() as u64).u64(v.offset().local_minus_utc() as u64)
    }

    fn day(&mut self, d: NaiveDate) -> &mut Self {
        self.u64(chrono::Datelike::num_days_from_ce(&d) as u64)
    }

    fn frame(&mut self, f: &ChainFrame) -> &mut Self {
        self.dt(&f.ts).f64(f.spot).f64(f.futures).f64(f.vix).bytes(f.source.as_bytes()).u64(f.rows.len() as u64);
        for r in &f.rows {
            self.day(r.expiry).f64(r.strike).u64(r.kind as u64);
            for x in [r.ltp, r.bid, r.ask, r.bid_qty, r.ask_qty, r.volume, r.oi, r.iv] {
                self.f64(x);
            }
        }
        self
    }

    fn bars(&mut self, bars: &[Bar]) -> &mut Self {
        self.u64(bars.len() as u64);
        for b in bars {
            self.bytes(b.day.as_bytes()).f64(b.open).f64(b.high).f64(b.low).f64(b.close).opt_f64(b.vix_close);
            self.bytes(b.source.as_bytes());
        }
        self
    }

    fn news(&mut self, items: &[NewsItem]) -> &mut Self {
        self.u64(items.len() as u64);
        for i in items {
            self.dt(&i.ts).bytes(i.headline.as_bytes()).bytes(i.source.as_bytes()).bytes(i.topic.as_bytes());
            self.u64(i.importance as u64).f64(i.sentiment).add(&i.tags);
        }
        self
    }

    fn finish(&self) -> u128 {
        ((self.a.finish() as u128) << 64) | self.b.finish() as u128
    }
}

impl fmt::Write for Fingerprint {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.a.write(s.as_bytes());
        self.b.write(s.as_bytes());
        Ok(())
    }
}

/// Fingerprints of the daily bar slices seen during one desk view (the same history usually comes in four
/// times: volatility, carry, evaluation and picks), so each is hashed once.
#[derive(Default)]
struct BarKeys(Vec<(usize, usize, u128)>);

impl BarKeys {
    fn of(&mut self, bars: &[Bar]) -> u128 {
        let id = (bars.as_ptr() as usize, bars.len());
        if let Some(&(_, _, k)) = self.0.iter().find(|(p, n, _)| (*p, *n) == id) {
            return k;
        }
        let k = Fingerprint::new("bars").bars(bars).finish();
        self.0.push((id.0, id.1, k));
        k
    }
}

/// A few most recent results, newest last.
struct Recent<V: Clone> {
    cap: usize,
    items: Mutex<VecDeque<(u128, V)>>,
}

impl<V: Clone> Recent<V> {
    fn new(cap: usize) -> Recent<V> {
        Recent { cap, items: Mutex::new(VecDeque::new()) }
    }

    fn get(&self, key: u128) -> Option<V> {
        self.items.lock().iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone())
    }

    fn put(&self, key: u128, value: V) {
        let mut items = self.items.lock();
        if items.iter().any(|(k, _)| *k == key) {
            return;
        }
        if items.len() >= self.cap {
            items.pop_front();
        }
        items.push_back((key, value));
    }

    /// The cached value, or `make()` (kept only when it succeeds). The lock is not held while computing.
    fn get_or<E>(&self, key: u128, make: impl FnOnce() -> Result<V, E>) -> Result<V, E> {
        if let Some(v) = self.get(key) {
            return Ok(v);
        }
        let v = make()?;
        self.put(key, v.clone());
        Ok(v)
    }
}

type Base = (Arc<PricedChain>, Arc<ChainFeatures>);

static BASE_CACHE: Lazy<Recent<Base>> = Lazy::new(|| Recent::new(8));
static LATER_CACHE: Lazy<Recent<Arc<PricedChain>>> = Lazy::new(|| Recent::new(8));
static LIBRARY_CACHE: Lazy<Recent<Arc<Vec<Value>>>> = Lazy::new(|| Recent::new(8));
static VIEW_CACHE: Lazy<Recent<Arc<Value>>> = Lazy::new(|| Recent::new(32));
static REGIME_CACHE: Lazy<Recent<Arc<Option<RegimeView>>>> = Lazy::new(|| Recent::new(4));
static TEMPLATE_DICTS: Lazy<Value> = Lazy::new(|| Value::Array(FULL_LIBRARY.values().map(template_to_dict).collect()));

/// Drop every cached desk result (tests, or to free memory).
pub fn clear_caches() {
    BASE_CACHE.items.lock().clear();
    LATER_CACHE.items.lock().clear();
    LIBRARY_CACHE.items.lock().clear();
    VIEW_CACHE.items.lock().clear();
    REGIME_CACHE.items.lock().clear();
}

fn cached_view(key: u128, make: impl FnOnce() -> Result<Value, String>) -> Result<Value, String> {
    VIEW_CACHE.get_or(key, || make().map(Arc::new)).map(|v| (*v).clone())
}

// ------------------------------------------------------------------------------------------------
// Full desk view
// ------------------------------------------------------------------------------------------------

fn option_cell(priced: &PricedChain, expiry: NaiveDate, strike: f64, kind: Kind, activity: Option<&StrikeActivity>) -> Value {
    let Some(p) = priced.row(expiry, strike, kind) else { return Value::Null };
    let upper = kind == Kind::Upper;
    let s = p.sens;
    let g = |f: fn(&quant::pricing::Greeks) -> f64| s.as_ref().map(|s| fnum(f(s))).unwrap_or(Value::Null);
    json!({
        "value": fnum(p.market_value),
        "ltp": fnum(p.row.ltp),
        "bid": fnum(p.row.bid),
        "ask": fnum(p.row.ask),
        "bid_qty": fnum(p.row.bid_qty),
        "ask_qty": fnum(p.row.ask_qty),
        "iv": fnum(p.iv),
        "curve_iv": fnum(p.curve_iv),
        "gap": fnum(p.gap),
        "delta": g(|s| s.delta),
        "gamma": g(|s| s.gamma),
        "theta": g(|s| s.theta),
        "vega": g(|s| s.vega),
        "oi": fnum(p.row.oi),
        "volume": fnum(p.row.volume),
        "oi_change": activity.map(|a| fnum(if upper { a.upper_oi_change } else { a.lower_oi_change })).unwrap_or(Value::Null),
        "label": activity.map(|a| json!(if upper { a.upper_label } else { a.lower_label })).unwrap_or(Value::Null),
    })
}

fn vix_history(bars: &[Bar]) -> Vec<f64> {
    bars.iter().filter_map(|b| b.vix_close.filter(|&v| v != 0.0)).map(|v| v / 100.0).collect()
}

/// Step 6 forecast and IV gap, and step 22 edge verdicts for buying candidates.
fn volatility_view(
    priced: &PricedChain,
    expiry: NaiveDate,
    bars: Option<&[Bar]>,
    window_days: &Value,
    cfg: &Settings,
    events: &[Event],
) -> Result<Option<Value>, String> {
    let Some(bars) = bars.filter(|b| b.len() >= 60) else { return Ok(None) };
    let window_days = bounded_f("holding window", window_days, 0.05, 30.0)?;
    let iv = atm_iv(priced, expiry);
    let report = forecast_report(bars, Some(iv), priced.taus[&expiry] * 365.0, "gjr_garch", None);
    let sessions = (py_round0(window_days * 5.0 / 7.0) as i64).max(1);
    let sigma = match fit_cached(&report.model, bars) {
        Ok(f) => f.forecast(sessions as usize),
        Err(_) => report.to_expiry,
    };
    let history = vix_history(bars);
    let edges = scan_edges_default(
        priced,
        window_days,
        sigma,
        cfg,
        &[expiry],
        &EdgeOpts { iv_history: history.clone(), events, ..Default::default() },
    );
    let mut out = report.to_json();
    let m = out.as_object_mut().unwrap();
    m.insert("iv".into(), fnum(iv));
    m.insert("iv_percentile".into(), if history.is_empty() { Value::Null } else { fnum(percentile_rank(iv, &history)) });
    m.insert("window_days".into(), fnum(window_days));
    m.insert("window_sigma".into(), fnum(sigma));
    m.insert("bars".into(), json!(bars.len()));
    m.insert("edges".into(), edges_json(&edges));
    Ok(Some(out))
}

/// The page's carry inputs (`carry_context`).
#[derive(Clone, Debug)]
pub struct CarryContext<'a> {
    pub bars: &'a [Bar],
    pub today: Option<&'a Bar>,
    /// raw page value (default 1)
    pub sessions: Value,
    pub holidays: Option<&'a Holidays>,
}

impl<'a> CarryContext<'a> {
    pub fn new(bars: &'a [Bar], today: Option<&'a Bar>) -> Self {
        CarryContext { bars, today, sessions: json!(1), holidays: None }
    }
}

/// Step 23 carry or skip for the current snapshot (rule-based direction).
fn carry_view(priced: &PricedChain, ctx: Option<&CarryContext>, cfg: &Settings, events: &[Event]) -> Result<Option<Value>, String> {
    let Some(ctx) = ctx else { return Ok(None) };
    let Some(today) = ctx.today else { return Ok(None) };
    if ctx.bars.len() < 30 {
        return Ok(None);
    }
    let sessions = bounded_i("carry sessions", &ctx.sessions, 1, 5)?;
    let rules = CarryRules { max_sessions: sessions, paths: 400, ..Default::default() };
    let gap_model = gap_model_cached(ctx.bars, None);
    let empty = Holidays::new();
    let inputs = CarryInputs {
        signal: None,
        gap_model: Some(&gap_model),
        regimes: None,
        events,
        holidays: Some(ctx.holidays.unwrap_or(&empty)),
        risk: None,
        costs: None,
    };
    let decision = carry_decision(priced, ctx.bars, today, priced.now, cfg, &rules, &inputs);
    let mut out = decision.summary();
    out.as_object_mut().unwrap().insert("sessions".into(), json!(sessions));
    Ok(Some(out))
}

/// The build the desk shows for a strategy key (edited template, library default or the custom one; Python
/// default holding "intraday").
pub fn build_for(
    key: &str,
    priced: &PricedChain,
    on: BuildOn,
    cfg: &Settings,
    templates: Option<&Templates>,
    custom: Option<&Value>,
    holding: &str,
) -> Result<StrategyBuild, String> {
    if key == CUSTOM_KEY {
        return match custom.filter(|c| truthy(c)) {
            None => Err("the custom strategy has no legs yet".into()),
            Some(c) => custom_build(c, priced, on.expiry, cfg),
        };
    }
    let Some(default) = FULL_LIBRARY.get(key) else {
        return Err(format!("unknown strategy {key}"));
    };
    let (mut template, units) = match templates.and_then(|t| t.get(key)) {
        Some((t, u)) => (t.clone(), *u),
        None => (default.clone(), 1),
    };
    if template.family == "buying" {
        // an unknown holding is a KeyError in Python (raised past the view's ValueError handler)
        template = with_holding(&template, holding, None).map_err(|e| format!("{KEY_ERROR}{e}"))?;
    }
    build(&template, priced, Some(expiry_for(&template, priced, on)), units, None, "mid", cfg)
}

/// Prefix of an error that is a KeyError in Python (not a ValueError): `desk_view` passes it up as it is, and
/// the desk answers it as a 500 "KeyError: ..." the way Python's request handler does.
pub const KEY_ERROR: &str = "KeyError: ";

/// The page's evaluation inputs (`evaluation_context`).
#[derive(Clone, Default)]
pub struct EvaluationContext<'a> {
    pub key: Option<&'a str>,
    pub bars: &'a [Bar],
    /// "intraday" when None
    pub holding: Option<&'a str>,
    /// 1000 when None
    pub paths: Option<usize>,
    pub hard: Option<&'a HardRules>,
    pub book: Option<&'a Book>,
    pub news: &'a [NewsItem],
    /// None: the cached table for the bars
    pub fall_table: Option<&'a FallResponseTable>,
    /// None: the trained model (when usable)
    pub premium_model: Option<&'a dyn PremiumModelTrait>,
    /// the order's own SL and target in rupees (the order gateway), judged over `holding`
    pub levels: Option<(f64, f64)>,
}

/// Step 11 verdict for the selected strategy.
#[allow(clippy::too_many_arguments)]
fn evaluation_view(
    priced: &PricedChain,
    on: BuildOn,
    ctx: Option<&EvaluationContext>,
    templates: Option<&Templates>,
    custom: Option<&Value>,
    cfg: &Settings,
    events: &[Event],
    regime: Option<&str>,
) -> Result<Option<Value>, String> {
    let Some(ctx) = ctx else { return Ok(None) };
    let Some(key) = ctx.key.filter(|k| !k.is_empty()) else { return Ok(None) };
    if ctx.bars.len() < 12 {
        return Ok(None);
    }
    let holding = ctx.holding.unwrap_or("intraday");
    let b = match build_for(key, priced, on, cfg, templates, custom, holding) {
        Ok(b) => b,
        Err(err) if err.starts_with(KEY_ERROR) => return Err(err),
        Err(err) => return Ok(Some(json!({"key": key, "error": err}))),
    };
    let plan = match ctx.levels {
        Some((sl, target)) => Some((sl, target, HoldPlan::new(&priced.now, holding, b.expiry()?, cfg)?)),
        None => None,
    };
    let holding = if plan.is_some() || side_of(&b) == "buying" { holding } else { "intraday" };
    let cached_table;
    let fall_table = match ctx.fall_table {
        Some(t) => Some(t),
        None => {
            cached_table = fall_table_cached(ctx.bars, 250);
            cached_table.as_deref()
        }
    };
    let trained;
    let premium_model: Option<&dyn PremiumModelTrait> = match ctx.premium_model {
        Some(m) => Some(m),
        None => {
            trained = trained_premium_model(ctx.bars);
            trained.as_deref().map(|m| m as &dyn PremiumModelTrait)
        }
    };
    let settings = EvaluatorSettings::with_paths(ctx.paths.unwrap_or(1000));
    let verdict = evaluate_entry(
        &b,
        priced,
        ctx.bars,
        cfg,
        &EvalInputs {
            now: Some(priced.now),
            holding: Some(holding),
            settings: Some(&settings),
            hard: ctx.hard,
            regime,
            sigma_forecast: None,
            events,
            book: ctx.book,
            costs: None,
            news: ctx.news,
            news_rules: None,
            fall_table,
            fall_rules: None,
            premium_model,
            plan,
        },
    )?;
    let mut out = verdict.summary();
    let m = out.as_object_mut().unwrap();
    m.insert("key".into(), json!(key));
    m.insert("title".into(), json!(b.title));
    m.insert("regime".into(), json!(regime));
    Ok(Some(out))
}

/// The page's strategy-picker inputs (`pick_context`).
#[derive(Clone, Debug, Default)]
pub struct PickContext<'a> {
    pub bars: &'a [Bar],
    pub rank: bool,
    pub book: Option<&'a Book>,
    pub news: &'a [NewsItem],
    pub suggest: bool,
    pub today: Option<&'a TodayBar>,
}

/// Step 12 candidates for both sides (ranked by the evaluator when asked), and the best three of the whole
/// library now when the page asks for suggestions.
fn picks_view(
    priced: &PricedChain,
    ctx: Option<&PickContext>,
    cfg: &Settings,
    events: &[Event],
    templates: Option<&Templates>,
) -> Result<Option<Value>, String> {
    let Some(ctx) = ctx else { return Ok(None) };
    if ctx.bars.is_empty() {
        return Ok(None);
    }
    let mut out = Map::new();
    out.insert("rank".into(), json!(ctx.rank));
    let mut any = false;
    for side in ["selling", "buying"] {
        let v = pick_view(priced, ctx.bars, side, Some(priced.now), events, ctx.rank, cfg, ctx.book, ctx.news)?;
        any |= v.as_ref().map(truthy).unwrap_or(false);
        out.insert(side.into(), v.unwrap_or(Value::Null));
    }
    if ctx.suggest {
        let s = suggest_view(priced, ctx.bars, events, cfg, templates, ctx.book, ctx.news, ctx.today);
        any |= truthy(&s);
        out.insert("suggest".into(), s);
    }
    Ok(if any { Some(Value::Object(out)) } else { None })
}

/// The best three strategies of the whole library now (`optionselling.suggest`).
#[allow(clippy::too_many_arguments)]
pub fn suggest_view(
    priced: &PricedChain,
    bars: &[Bar],
    events: &[Event],
    cfg: &Settings,
    templates: Option<&Templates>,
    book: Option<&Book>,
    news: &[NewsItem],
    today: Option<&TodayBar>,
) -> Value {
    if bars.len() < 10 {
        return json!({"error": "needs at least 10 days of history"});
    }
    let rules = PickerRules::default();
    let forecast = fit_cached(&rules.forecaster, bars)
        .ok()
        .map(|f| f.forecast(sessions_to_expiry(priced).max(0) as usize));
    let o = SuggestOptions {
        now: Some(priced.now),
        events,
        news,
        templates,
        book,
        forecast,
        rules: Some(&rules),
        today,
        ..Default::default()
    };
    match suggest(priced, bars, cfg, &o) {
        Ok(v) => v,
        Err(err) => json!({"error": format!("ValueError: {err}")}),
    }
}

/// Step 15 panel: recent headlines with their scores, news features, the calendar and any pause (Python
/// default limit 20).
pub fn news_view(items: &[NewsItem], events: &[Event], now: &Dt, cfg: &Settings, sl: Option<&NewsSL>, limit: usize) -> Value {
    let default_rules = NewsRules::default();
    let rules = sl.map(|s| &s.rules).unwrap_or(&default_rules);
    let mut recent: Vec<&NewsItem> = items.iter().filter(|i| i.ts <= *now).collect();
    recent.sort_by(|a, b| b.ts.cmp(&a.ts));
    recent.truncate(limit);
    let rows: Vec<Value> = recent
        .iter()
        .map(|i| {
            let mut d = i.to_dict();
            d.as_object_mut().unwrap().insert("major".into(), json!(is_major(i, Some(rules))));
            d
        })
        .collect();
    let paused_until = match sl {
        Some(s) if s.paused(now) => s.paused_until.map(|t| json!(dt_iso(&t))).unwrap_or(Value::Null),
        _ => Value::Null,
    };
    let alerts: Vec<Value> = match sl {
        Some(s) => s.alerts.iter().rev().take(5).cloned().collect(),
        None => vec![],
    };
    json!({
        "items": rows,
        "features": news_features(items, now, Some(rules)),
        "calendar": calendar_features(events, now, cfg, &Holidays::new(), 24.0, 3),
        "paused_until": paused_until,
        "alerts": alerts,
        "rules": {
            "min_importance": rules.min_importance,
            "min_sentiment": fnum(rules.min_sentiment),
            "window_hours": fnum(rules.window_hours),
            "sl_keep": fnum(rules.sl_keep),
            "exit_open_risk": rules.exit_open_risk,
            "pause_hours": fnum(rules.pause_hours),
            "restore_after": rules.restore_after,
        },
    })
}

/// The page's inputs to `desk_view` (Python keyword defaults).
#[derive(Clone)]
pub struct DeskOptions<'a> {
    pub prev: Option<&'a ChainFrame>,
    pub now: Option<Dt>,
    pub templates: Option<&'a Templates>,
    /// the custom strategy spec (`{"legs": [...], "exit": {...}}`)
    pub custom: Option<&'a Value>,
    pub strikes_each_side: i64,
    /// raw page value (default 1.0)
    pub after_days: Value,
    pub volatility_bars: Option<&'a [Bar]>,
    /// raw page value (default 1.0)
    pub edge_window_days: Value,
    pub events: &'a [Event],
    pub carry_context: Option<&'a CarryContext<'a>>,
    pub evaluation_context: Option<&'a EvaluationContext<'a>>,
    pub pick_context: Option<&'a PickContext<'a>>,
    pub chain_expiry: Option<NaiveDate>,
    /// the expiry the strategy library, the custom legs and the entry evaluator are built on (default: the
    /// nearest, as before)
    pub strategy_expiry: Option<NaiveDate>,
    /// strikes of that expiry outside the frame. A later expiry moves further, so its strategies reach past the
    /// strikes around the money that the frame holds (an iron condor two months out). Not used on the nearest one.
    pub strategy_far: &'a [ChainRow],
}

impl Default for DeskOptions<'_> {
    fn default() -> Self {
        DeskOptions {
            prev: None,
            now: None,
            templates: None,
            custom: None,
            strikes_each_side: 12,
            after_days: json!(1.0),
            volatility_bars: None,
            edge_window_days: json!(1.0),
            events: &[],
            carry_context: None,
            evaluation_context: None,
            pick_context: None,
            chain_expiry: None,
            strategy_expiry: None,
            strategy_far: &[],
        }
    }
}

fn base(frame: &ChainFrame, cfg: &Settings, o: &DeskOptions, key: u128) -> Result<Base, String> {
    BASE_CACHE.get_or(key, || {
        let priced = price_chain(frame, cfg, o.now, "black-76")?;
        let expiry = priced.nearest_expiry().ok_or("frame has no live expiry")?;
        let feats = analyze(frame, Some(expiry), o.prev, Some(&priced), &AnalyzeOptions::default(), cfg)?;
        Ok((Arc::new(priced), Arc::new(feats)))
    })
}

fn near_strikes(frame: &ChainFrame, expiry: NaiveDate, center: f64, each_side: i64, step: f64) -> Vec<f64> {
    frame.strikes(expiry).into_iter().filter(|n| (n - center).abs() <= each_side as f64 * step + 1e-9).collect()
}

/// The option chain's strikes beyond the ones in `view["chain"]`, for the page to show above and below them: the
/// frame's other strikes and `far`, the strikes the broker sent outside the frame. Their IV and Greeks are worked out
/// here, on a copy: the features, the models and the IV curve never see the far strikes.
pub fn far_chain(frame: &ChainFrame, far: &[ChainRow], view: &Value, cfg: &Settings) -> Vec<Value> {
    let Some(expiry) = view.get("chain_expiry").and_then(Value::as_str).and_then(dcore::clock::parse_date) else { return vec![] };
    let shown: Vec<f64> =
        view.get("chain").and_then(Value::as_array).into_iter().flatten().filter_map(|r| r.get("strike").and_then(Value::as_f64)).collect();
    let mut rows: Vec<ChainRow> = frame.rows.iter().filter(|r| r.expiry == expiry).cloned().collect();
    rows.extend(far.iter().filter(|r| r.expiry == expiry && frame.lookup(expiry, r.strike, r.kind).is_none()).cloned());
    let wide = ChainFrame { ts: frame.ts, spot: frame.spot, rows, futures: frame.futures, vix: frame.vix, source: frame.source.clone() };
    let strikes: Vec<f64> = wide.strikes(expiry).into_iter().filter(|k| !shown.contains(k)).collect();
    if strikes.is_empty() {
        return vec![];
    }
    let Ok(priced) = price_chain(&wide, cfg, Some(frame.ts), "black-76") else { return vec![] };
    strikes
        .into_iter()
        .map(|k| {
            json!({"strike": fnum(k), "upper": option_cell(&priced, expiry, k, Kind::Upper, None),
                   "lower": option_cell(&priced, expiry, k, Kind::Lower, None)})
        })
        .collect()
}

/// Everything the desk page shows for one snapshot, with the page's inputs applied. `chain_expiry` picks the
/// option chain's expiry (default: the nearest, as the rest of the page).
pub fn desk_view(frame: &ChainFrame, cfg: &Settings, o: &DeskOptions) -> Result<Value, String> {
    let mut fp = Fingerprint::new("frame");
    fp.frame(frame).add(cfg).add(&o.now);
    let frame_key = fp.finish();
    match o.prev {
        Some(p) => fp.u64(1).frame(p),
        None => fp.u64(0),
    };
    let (priced, feats) = base(frame, cfg, o, fp.finish())?;
    let priced: &PricedChain = &priced;
    let expiry = priced.nearest_expiry().ok_or("frame has no live expiry")?;
    let step = feats.strike_step;
    let center = priced.central_strike(expiry);
    let empty_templates = Templates::new();
    let templates = o.templates.unwrap_or(&empty_templates);
    let custom = o.custom.filter(|c| truthy(c));

    let strikes = near_strikes(frame, expiry, center, o.strikes_each_side, step);
    let alternate;
    let (chain_expiry, chain_feats, chain_center, chain_strikes): (NaiveDate, &ChainFeatures, f64, Vec<f64>) =
        match o.chain_expiry {
            Some(h) if h != expiry && priced.rows.contains_key(&h) => {
                alternate = analyze(frame, Some(h), o.prev, Some(priced), &AnalyzeOptions::default(), cfg)?;
                let c = priced.central_strike(h);
                let s = near_strikes(frame, h, c, o.strikes_each_side, alternate.strike_step);
                (h, &alternate, c, s)
            }
            _ => (expiry, &feats, center, strikes.clone()),
        };
    let activity = |strike: f64| chain_feats.activity.iter().rev().find(|a| a.strike == strike);
    let chain: Vec<Value> = chain_strikes
        .iter()
        .map(|&strike| {
            let a = activity(strike);
            json!({
                "strike": fnum(strike),
                "upper": option_cell(priced, chain_expiry, strike, Kind::Upper, a),
                "lower": option_cell(priced, chain_expiry, strike, Kind::Lower, a),
            })
        })
        .collect();

    let curve_view = match priced.curves.get(&expiry) {
        Some(curve) if !strikes.is_empty() => {
            let dense = np_linspace(strikes[0], strikes[strikes.len() - 1], 81);
            json!({
                "degree": curve.degree,
                "points_used": curve.points,
                "rmse": fnum(curve.rmse),
                "line": dense.iter().map(|&n| json!({"strike": fnum(n), "iv": fnum(curve.iv_at(n))})).collect::<Vec<_>>(),
            })
        }
        _ => Value::Null,
    };

    // The strategies are built on the chosen strategy expiry (the nearest unless the page picks another). The page
    // compares `strategy_expiry` with its pick: the nearest here for a pick the chain has not got is not that pick.
    let picked = o.strategy_expiry.filter(|h| priced.rows.contains_key(h) && priced.taus.get(h).is_some_and(|t| *t > 0.0));
    let sexp = picked.unwrap_or(expiry);
    let on = BuildOn { expiry: sexp, picked: picked.is_some() };
    // On a later expiry the strategies, their checks, the picker and the suggestions see the chain from that expiry on,
    // with its far strikes.
    let later;
    let (built_on, built_key): (&PricedChain, u128) = if sexp > expiry {
        let far: Vec<&ChainRow> = o.strategy_far.iter().filter(|r| r.expiry == sexp && frame.lookup(sexp, r.strike, r.kind).is_none()).collect();
        let mut f = Fingerprint::new("later");
        f.add(&frame_key).add(&date_iso(sexp)).add(&far);
        let key = f.finish();
        later = LATER_CACHE.get_or(key, || {
            if far.is_empty() {
                return Ok(Arc::new(priced.from_expiry(sexp)));
            }
            let mut rows: Vec<ChainRow> = frame.rows.iter().filter(|r| r.expiry >= sexp).cloned().collect();
            rows.extend(far.iter().map(|r| (*r).clone()));
            price_chain(&ChainFrame { rows, ..frame.clone() }, cfg, o.now, "black-76").map(Arc::new)
        })?;
        (&later, key)
    } else {
        (priced, frame_key)
    };
    let after_days = bounded_f("after days", &o.after_days, 0.0, 60.0)?;
    let mut lib_fp = Fingerprint::new("library");
    lib_fp.add(&built_key).add(templates).add(&after_days.to_bits());
    if on.picked {
        lib_fp.add(&date_iso(sexp));
    }
    let library = LIBRARY_CACHE.get_or(lib_fp.finish(), || -> Result<_, String> {
        let (grid, table_grid) = view_grids(priced.frame.spot, 0.04, 121);
        let mut memo = (LegCurves::new(grid), LegCurves::new(table_grid));
        Ok(Arc::new(
            FULL_LIBRARY
                .iter()
                .map(|(key, default)| {
                    let (template, units) = match templates.get(key) {
                        Some((t, u)) => (t, *u),
                        None => (default, 1),
                    };
                    library_view(key, template, units, built_on, on, cfg, templates.contains_key(key), after_days, &mut memo)
                })
                .collect(),
        ))
    })?;
    let mut strategies: Vec<Value> = (*library).clone();
    if let Some(c) = custom {
        strategies.push(custom_view(c, built_on, sexp, cfg, after_days));
    }

    let bars = o.volatility_bars.filter(|b| !b.is_empty());
    let mut bar_keys = BarKeys::default();
    let bars_key = bars.map(|b| bar_keys.of(b));
    let events_key = Fingerprint::new("events").add(o.events).finish();

    let volatility = match bars {
        Some(b) if b.len() >= 60 => {
            let key = Fingerprint::new("volatility")
                .add(&frame_key)
                .add(&bars_key)
                .add(&o.edge_window_days)
                .add(&events_key)
                .finish();
            Some(cached_view(key, || {
                volatility_view(priced, expiry, Some(b), &o.edge_window_days, cfg, o.events).map(|v| v.unwrap_or(Value::Null))
            })?)
        }
        _ => None,
    };

    // the edge check beside the strategies is on their expiry (the rest of the page keeps the nearest one's forecast)
    let strategy_volatility = match bars {
        Some(b) if b.len() >= 60 && sexp != expiry => {
            let key = Fingerprint::new("volatility").add(&built_key).add(&bars_key).add(&o.edge_window_days).add(&events_key).finish();
            Some(cached_view(key, || volatility_view(built_on, sexp, Some(b), &o.edge_window_days, cfg, o.events).map(|v| v.unwrap_or(Value::Null)))?)
        }
        _ => None,
    };

    let carry = match o.carry_context {
        Some(ctx) if ctx.today.is_some() && ctx.bars.len() >= 30 => {
            let key = Fingerprint::new("carry")
                .add(&frame_key)
                .add(&bar_keys.of(ctx.bars))
                .add(&ctx.today)
                .add(&ctx.sessions)
                .add(&ctx.holidays)
                .add(&events_key)
                .finish();
            Some(cached_view(key, || carry_view(priced, Some(ctx), cfg, o.events).map(|v| v.unwrap_or(Value::Null)))?)
        }
        _ => None,
    };

    // The regime depends on the daily bars only (the model fit itself is cached in quant::regime).
    let regime = match (bars, bars_key) {
        (Some(b), Some(k)) => REGIME_CACHE.get_or(k, || regime_view(b).map(Arc::new))?,
        _ => Arc::new(None),
    };
    let regime_name = regime.as_ref().as_ref().map(|r| r.regime);

    let evaluation = match o.evaluation_context {
        Some(ctx) if ctx.fall_table.is_none() && ctx.premium_model.is_none() => {
            let mut f = Fingerprint::new("evaluation");
            f.add(&built_key)
                .add(&ctx.key)
                .add(&bar_keys.of(ctx.bars))
                .add(&ctx.holding)
                .add(&ctx.levels)
                .add(&ctx.paths)
                .add(&ctx.hard)
                .add(&ctx.book)
                .news(ctx.news)
                .add(templates)
                .add(&custom)
                .add(&events_key)
                .add(&regime_name);
            if on.picked {
                f.add(&date_iso(sexp));
            }
            let key = f.finish();
            let v = cached_view(key, || {
                evaluation_view(built_on, on, Some(ctx), Some(templates), custom, cfg, o.events, regime_name)
                    .map(|v| v.unwrap_or(Value::Null))
            })?;
            (!v.is_null()).then_some(v)
        }
        ctx => evaluation_view(built_on, on, ctx, Some(templates), custom, cfg, o.events, regime_name)?,
    };

    let picks = match o.pick_context {
        Some(ctx) => {
            let key = Fingerprint::new("picks")
                .add(&built_key)
                .add(&bar_keys.of(ctx.bars))
                .add(&ctx.rank)
                .add(&ctx.book)
                .news(ctx.news)
                .add(&ctx.suggest)
                .add(&ctx.today)
                .add(&events_key)
                .add(templates)
                .finish();
            let v = cached_view(key, || {
                picks_view(built_on, Some(ctx), cfg, o.events, Some(templates)).map(|v| v.unwrap_or(Value::Null))
            })?;
            (!v.is_null()).then_some(v)
        }
        None => None,
    };

    let mut m = Map::new();
    m.insert("volatility".into(), volatility.unwrap_or(Value::Null));
    if let Some(v) = strategy_volatility {
        m.insert("strategy_volatility".into(), v);
    }
    m.insert("carry".into(), carry.unwrap_or(Value::Null));
    m.insert("regime".into(), regime.as_ref().as_ref().map(|r| r.to_json()).unwrap_or(Value::Null));
    m.insert("evaluation".into(), evaluation.unwrap_or(Value::Null));
    m.insert("picks".into(), picks.unwrap_or(Value::Null));
    m.insert("ts".into(), json!(dt_iso(&frame.ts)));
    m.insert("source".into(), json!(frame.source));
    m.insert("spot".into(), fnum(frame.spot));
    m.insert("prev_spot".into(), o.prev.map(|p| fnum(p.spot)).unwrap_or(Value::Null));
    m.insert("vix".into(), fnum(frame.vix));
    m.insert("prev_vix".into(), o.prev.map(|p| fnum(p.vix)).unwrap_or(Value::Null));
    m.insert("futures".into(), fnum(priced.futures[&expiry]));
    m.insert("expiry".into(), json!(date_iso(expiry)));
    m.insert("expiries".into(), Value::Array(priced.expiries().into_iter().map(|d| json!(date_iso(d))).collect()));
    m.insert("days_to_expiry".into(), fnum(feats.days_to_expiry));
    m.insert("strike_step".into(), fnum(step));
    m.insert("central_strike".into(), fnum(center));
    m.insert("quoted_strikes".into(), nums(&frame.strikes(expiry)));
    m.insert("features".into(), feats.as_dict_json());
    m.insert("top_walls".into(), Value::Array(feats.top_walls.iter().map(|w| w.to_json()).collect()));
    m.insert("top_troughs".into(), Value::Array(feats.top_troughs.iter().map(|w| w.to_json()).collect()));
    let mut counts = Map::new();
    for (k, v) in &feats.buildup_counts {
        counts.insert((*k).into(), json!(v));
    }
    m.insert("buildup_counts".into(), Value::Object(counts));
    m.insert("has_prev".into(), json!(o.prev.is_some()));
    m.insert("summary".into(), json!(summary_text(&feats)));
    m.insert("caution".into(), json!(CAUTION));
    m.insert("chain".into(), Value::Array(chain));
    m.insert("strategy_expiry".into(), json!(date_iso(sexp)));
    m.insert("strategy_days_to_expiry".into(), fnum(priced.taus[&sexp] * cfg.year_days));
    m.insert("chain_expiry".into(), json!(date_iso(chain_expiry)));
    m.insert("chain_days_to_expiry".into(), fnum(chain_feats.days_to_expiry));
    m.insert("chain_central_strike".into(), fnum(chain_center));
    m.insert("chain_futures".into(), fnum(priced.futures[&chain_expiry]));
    m.insert(
        "chain_walls".into(),
        json!({"call_wall": chain_feats.call_wall.map(|w| fnum(w.strike)), "put_wall": chain_feats.put_wall.map(|w| fnum(w.strike))}),
    );
    m.insert("curve".into(), curve_view);
    m.insert("strategies".into(), Value::Array(strategies));
    m.insert("templates".into(), TEMPLATE_DICTS.clone());
    m.insert("implied_move".into(), implied_move(priced, expiry, None).to_json());
    m.insert("implied_move_day".into(), implied_move(priced, expiry, Some(1.0)).to_json());
    m.insert("after_days".into(), fnum(after_days));
    m.insert("settings".into(), settings_json(cfg));
    m.insert("unit_multiple".into(), json!(cfg.unit_multiple));
    Ok(Value::Object(m))
}
