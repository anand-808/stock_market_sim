//! Module-level helpers of optionselling/webui.py: limits of the page's inputs (`market_params`,
//! `risk_limits_with`), the synthetic clock start, the away card's journal lines, and small Python coercions.

use chrono::{Duration, NaiveDate, Timelike};
use dcore::clock::{is_operating_day, localize, session_bounds};
use dcore::{Dt, Holidays, Settings};
use misc::util::{format_g, py_float, py_repr_str, py_str};
use serde_json::{json, Map, Value};
use server::DeskError;
use strat::buyer::RiskLimits;

pub const LIVE_CHAIN_TTL_SECONDS: f64 = 15.0;
pub const INDEX_TTL_SECONDS: f64 = 3.0;
/// Wall-clock seconds between the server's own synthetic steps.
pub const AUTORUN_PACES: [(&str, f64); 2] = [("fast", 4.0), ("realtime", 180.0)];
pub const AWAY_LOG_LIMIT: usize = 500;

pub fn autorun_interval(pace: &str) -> Option<f64> {
    AUTORUN_PACES.iter().find(|(p, _)| *p == pace).map(|(_, s)| *s)
}

/// (name, is_int, lowest, highest), in DEFAULT_MARKET's order.
pub const MARKET_LIMITS: [(&str, bool, f64, f64); 8] = [
    ("spot", false, 100.0, 1e7),
    ("vix", false, 1.0, 150.0),
    ("strike_step", false, 0.5, 1e5),
    ("strikes_each_side", true, 5.0, 60.0),
    ("expiry_days", true, 0.0, 60.0),
    ("second_expiry_days", true, 1.0, 120.0),
    ("slope", false, -5.0, 5.0),
    ("curvature", false, 0.0, 50.0),
];

pub fn default_market() -> Map<String, Value> {
    // the practice market starts near the desk's index (Bank Nifty: its level and 100-point strikes)
    let und = dcore::underlyings::active();
    let (spot, step) = if und.is_nifty() { (24000.0, 50.0) } else { (55000.0, und.strike_step) };
    let v = json!({
        "spot": spot,
        "vix": 13.0,
        "strike_step": step,
        "strikes_each_side": 20,
        "expiry_days": 2,
        "second_expiry_days": 9,
        "slope": -0.6,
        "curvature": 3.0,
    });
    match v {
        Value::Object(m) => m,
        _ => unreachable!(),
    }
}

/// `RISK_LIMIT_FIELDS`: (name, is_int, lowest, highest).
pub const RISK_LIMIT_FIELDS: [(&str, bool, f64, f64); 6] = [
    ("capital", false, 1_000.0, 1e10),
    ("risk_per_trade_pct", false, 0.0001, 0.1),
    ("max_premium_per_trade", false, 0.0, 1e9),
    ("daily_loss_limit", false, 0.0, 1e9),
    ("weekly_loss_limit", false, 0.0, 1e9),
    ("max_open_carry_trades", true, 0.0, 50.0),
];

/// `value is None or value == ""`
pub fn blank(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        _ => false,
    }
}

/// Python's `float(value)` with its ValueError/TypeError text.
pub fn float_of(v: &Value) -> Result<f64, DeskError> {
    match py_float(v) {
        Some(x) => Ok(x),
        None => match v {
            Value::String(s) => Err(DeskError::bad(format!("could not convert string to float: {}", py_repr_str(s)))),
            other => Err(DeskError::internal(
                "TypeError",
                format!("float() argument must be a string or a real number, not '{}'", py_type(other)),
            )),
        },
    }
}

/// `int(float(value))` with Python's OverflowError/ValueError on non-finite numbers.
pub fn int_of_float(x: f64) -> Result<i64, DeskError> {
    if x.is_nan() {
        return Err(DeskError::bad("cannot convert float NaN to integer"));
    }
    if x.is_infinite() {
        return Err(DeskError::internal("OverflowError", "cannot convert float infinity to integer"));
    }
    Ok(x.trunc() as i64)
}

/// `int(value)` of a JSON value.
pub fn int_of(v: &Value) -> Result<i64, DeskError> {
    match v {
        Value::Number(n) => match n.as_i64() {
            Some(i) => Ok(i),
            None => int_of_float(n.as_f64().unwrap_or(f64::NAN)),
        },
        Value::Bool(b) => Ok(*b as i64),
        Value::String(s) => misc::util::py_int_str(s)
            .ok_or_else(|| DeskError::bad(format!("invalid literal for int() with base 10: {}", py_repr_str(s)))),
        other => Err(DeskError::internal(
            "TypeError",
            format!("int() argument must be a string, a bytes-like object or a real number, not '{}'", py_type(other)),
        )),
    }
}

pub fn py_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// An optional float from the page (None/"" stay None).
pub fn opt_float(v: Option<&Value>) -> Result<Option<f64>, DeskError> {
    match v {
        None => Ok(None),
        Some(x) if x.is_null() => Ok(None),
        Some(x) => float_of(x).map(Some),
    }
}

/// An optional int from the page (`int(value)` when given).
pub fn opt_int(v: Option<&Value>) -> Result<Option<i64>, DeskError> {
    match v {
        None => Ok(None),
        Some(x) if x.is_null() => Ok(None),
        Some(x) => int_of(x).map(Some),
    }
}

/// `str(body.get(name) or default)`
pub fn str_or(body: &Value, name: &str, default: &str) -> String {
    match body.get(name) {
        Some(v) if dcore::pyjson::truthy(v) => py_str(v),
        _ => default.to_string(),
    }
}

/// `str(body.get(name, default))`
pub fn str_get(body: &Value, name: &str, default: &str) -> String {
    match body.get(name) {
        Some(v) => py_str(v),
        None => default.to_string(),
    }
}

/// `bool(body.get(name, default))`
pub fn bool_get(body: &Value, name: &str, default: bool) -> bool {
    match body.get(name) {
        Some(v) => dcore::pyjson::truthy(v),
        None => default,
    }
}

fn range_text(name: &str, lo: f64, hi: f64) -> String {
    format!("{} must be between {} and {}", name.replace('_', " "), format_g(lo), format_g(hi))
}

/// Defaults merged with range-checked market inputs.
pub fn market_params(raw: Option<&Value>) -> Result<Map<String, Value>, DeskError> {
    let mut params = default_market();
    if let Some(raw) = raw {
        let items: Vec<(&String, &Value)> = match raw {
            Value::Object(m) => m.iter().collect(),
            Value::Null => vec![],
            other if !dcore::pyjson::truthy(other) => vec![],
            other => return Err(DeskError::internal("AttributeError", format!("'{}' object has no attribute 'items'", py_type(other)))),
        };
        for (name, value) in items {
            if blank(value) {
                continue;
            }
            let Some(&(_, is_int, lo, hi)) = MARKET_LIMITS.iter().find(|(n, ..)| n == name) else {
                return Err(DeskError::bad(format!("unknown market input {name}")));
            };
            let x = py_float(value).ok_or_else(|| DeskError::bad(format!("{name} must be a number")))?;
            let number = if is_int {
                if !x.is_finite() {
                    return Err(DeskError::bad(format!("{name} must be a number")));
                }
                json!(x.trunc() as i64)
            } else {
                json!(x)
            };
            let n = number.as_f64().unwrap_or(f64::NAN);
            if !(lo <= n && n <= hi) {
                return Err(DeskError::bad(range_text(name, lo, hi)));
            }
            params.insert(name.clone(), number);
        }
    }
    let f = |k: &str| params.get(k).and_then(Value::as_f64).unwrap_or(f64::NAN);
    if f("second_expiry_days") <= f("expiry_days") {
        return Err(DeskError::bad("second expiry must be later than the first"));
    }
    Ok(params)
}

/// Copy of the step 24 limits with range-checked values from the page.
pub fn risk_limits_with(limits: &RiskLimits, raw: &Value) -> Result<RiskLimits, DeskError> {
    let mut out = limits.clone();
    let items: Vec<(&String, &Value)> = match raw {
        Value::Object(m) => m.iter().collect(),
        other if !dcore::pyjson::truthy(other) => vec![],
        other => return Err(DeskError::internal("AttributeError", format!("'{}' object has no attribute 'items'", py_type(other)))),
    };
    for (name, value) in items {
        if blank(value) {
            continue;
        }
        let Some(&(_, is_int, lo, hi)) = RISK_LIMIT_FIELDS.iter().find(|(n, ..)| n == name) else {
            return Err(DeskError::bad(format!("unknown risk limit {name}")));
        };
        let x = float_of(value)?;
        let number = if is_int { int_of_float(x)? as f64 } else { x };
        if !(lo <= number && number <= hi) {
            return Err(DeskError::bad(range_text(name, lo, hi)));
        }
        match name.as_str() {
            "capital" => out.capital = number,
            "risk_per_trade_pct" => out.risk_per_trade_pct = number,
            "max_premium_per_trade" => out.max_premium_per_trade = number,
            "daily_loss_limit" => out.daily_loss_limit = number,
            "weekly_loss_limit" => out.weekly_loss_limit = number,
            "max_open_carry_trades" => out.max_open_carry_trades = number as i64,
            _ => {}
        }
    }
    Ok(out)
}

/// A sensible synthetic clock start: now if in session, else the next session's first slot.
pub fn session_start(cfg: &Settings, when: Dt) -> Dt {
    let none = Holidays::new();
    let when = localize(when, cfg);
    let mut day: NaiveDate = when.date_naive();
    let (open_dt, close_dt) = session_bounds(day, cfg);
    if is_operating_day(day, &none) && open_dt <= when && when <= close_dt {
        return when.with_second(0).and_then(|w| w.with_nanosecond(0)).unwrap_or(when);
    }
    if is_operating_day(day, &none) && when < open_dt {
        return open_dt + Duration::minutes(15);
    }
    day += Duration::days(1);
    while !is_operating_day(day, &none) {
        day += Duration::days(1);
    }
    session_bounds(day, cfg).0 + Duration::minutes(15)
}

/// Actions on /data/groww that send something to the broker's order endpoints.
pub const ORDER_ACTIONS: [&str; 5] = ["place_order", "place_basket", "modify_order", "cancel_order", "square_off"];

const ACTION_WORDS: [(&str, &str); 16] = [
    ("place", "placed"),
    ("exit", "closed"),
    ("book", "booked part"),
    ("book_skipped", "skipped booking"),
    ("sl", "stop loss moved"),
    ("target", "target moved"),
    ("underlying_sl", "index stop moved"),
    ("milestone", "milestone"),
    ("alert", "alert"),
    ("safe_exit_armed", "safe exit armed"),
    ("abandon", "dropped"),
    ("refused", "refused"),
    ("hedge", "hedged"),
    ("news_alert", "news alert"),
    ("generator", "trade generator"),
    ("", ""),
];

/// Trade generator decisions made at every step that are not worth a line in the away card.
pub const QUIET_GENERATOR: [&str; 2] = ["skip", "no_trade"];

fn is_number(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::Bool(b)) => Some(*b as i64 as f64),
        _ => None,
    }
}

/// `str(x)` of a journal value, where present.
fn s(v: Option<&Value>, default: &str) -> String {
    match v {
        Some(x) => py_str(x),
        None => default.to_string(),
    }
}

/// One line for a paper-trade journal entry, e.g. "T3 closed: stop_loss, P&L -1,240".
pub fn describe_sim_action(record: &Value) -> String {
    let empty = Map::new();
    let action = s(record.get("action"), "");
    let detail = match record.get("detail") {
        Some(Value::Object(m)) => m,
        _ => &empty,
    };
    let truthy = |v: Option<&Value>| v.map(dcore::pyjson::truthy).unwrap_or(false);
    let who = if truthy(record.get("trade_id")) {
        py_str(&record["trade_id"])
    } else if truthy(detail.get("strategy")) {
        py_str(&detail["strategy"])
    } else {
        "Paper trade".to_string()
    };
    let word = ACTION_WORDS.iter().find(|(a, _)| *a == action).map(|(_, w)| w.to_string()).unwrap_or_else(|| action.clone());
    let mut text = format!("{who} {word}");
    if action == "generator" {
        let prop = match detail.get("proposal") {
            Some(Value::Object(m)) => m.clone(),
            _ => Map::new(),
        };
        text = format!("Trade generator {}", s(detail.get("payoff"), "").replace('_', " "));
        if truthy(record.get("trade_id")) {
            text += &format!(" {}", py_str(&record["trade_id"]));
        }
        if truthy(prop.get("label")) {
            text += &format!(": {}", py_str(&prop["label"]));
        }
        if truthy(detail.get("reasons")) {
            let reasons: Vec<String> = match &detail["reasons"] {
                Value::Array(a) => a.iter().take(2).map(py_str).collect(),
                Value::String(s) => s.chars().take(2).map(|c| c.to_string()).collect(),
                other => vec![py_str(other)],
            };
            text += &format!(" ({})", reasons.join("; "));
        }
        return text;
    }
    if action == "news_alert" {
        return format!("News alert: {} (new trades paused)", s(detail.get("headline"), ""));
    }
    if action == "place" {
        text += &format!(": {} ({}, {})", s(detail.get("strategy"), ""), s(detail.get("family"), ""), s(detail.get("holding"), ""));
    } else if matches!(action.as_str(), "sl" | "target" | "underlying_sl") {
        if let (Some(old), Some(new)) = (is_number(detail.get("old")), is_number(detail.get("new"))) {
            text += &format!(" {} → {}", misc::util::format_fixed(old, ",.0f"), misc::util::format_fixed(new, ",.0f"));
        }
        if truthy(detail.get("reason")) {
            text += &format!(" ({})", py_str(&detail["reason"]));
        }
    } else if action == "refused" {
        let reasons: Vec<String> = match detail.get("reasons") {
            Some(Value::Array(a)) => a.iter().map(py_str).collect(),
            _ => vec![],
        };
        text += &format!(": {}", reasons.join("; "));
    } else {
        let reason = if truthy(detail.get("reason")) { detail.get("reason") } else { detail.get("milestone") };
        if truthy(reason) {
            text += &format!(": {}", py_str(reason.unwrap()));
        }
    }
    if action == "exit" {
        if let Some(gd) = is_number(detail.get("gd")) {
            text += &format!(", P&L {}", misc::util::format_fixed(gd, "+,.0f"));
        }
    }
    text
}

/// `isinstance(x, (int, float))` (bools count, as in Python).
pub fn num(v: Option<&Value>) -> Option<f64> {
    is_number(v)
}

/// `isinstance(x, (int, float)) and math.isfinite(x)`
pub fn finite_num(v: Option<&Value>) -> Option<f64> {
    is_number(v).filter(|x| x.is_finite())
}

/// A string error from a finished crate as Python's ValueError.
pub fn bad<E: std::fmt::Display>(e: E) -> DeskError {
    let text = e.to_string();
    match text.strip_prefix(rank::desk::KEY_ERROR) {
        Some(rest) => DeskError::internal("KeyError", rest),
        None => DeskError::BadRequest(text),
    }
}

/// A store (SQLite) failure as Python's sqlite3 error.
pub fn db_err<E: std::fmt::Display>(e: E) -> DeskError {
    DeskError::internal("OperationalError", e.to_string())
}
