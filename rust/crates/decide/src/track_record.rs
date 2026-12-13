//! Track record: what the models said after each close, and what happened next (track_record.py).
//!
//! After every close the desk saves the models' forecasts (SQLite table model_forecasts, source "live"). A
//! replay of the past year (source "replay") gives a record from the start. Scores are not stored: they are
//! worked out from the saved forecasts and the daily bars when the page asks.

use std::collections::HashMap;

use chrono::Duration;
use dcore::clock::{date_iso, parse_date, session_bounds};
use dcore::config::Settings;
use dcore::num::{np_mean, np_median, np_quantile, py_max, py_min};
use dcore::pyjson::{fnum, py_dumps, truthy};
use quant::fall_response::fall_events_default;
use quant::util::{day10, Bar};
use quant::volatility::is_real_history;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};

use crate::evaluator::bar_of;
use crate::models_view::{iso_minutes, market_now, trained_json};

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS model_forecasts (
    day TEXT NOT NULL,
    source TEXT NOT NULL,
    made_at TEXT NOT NULL,
    models TEXT NOT NULL,
    payload TEXT NOT NULL,
    PRIMARY KEY (day, source)
);
";
/// about two years of trading days: one to calibrate on, one to test
pub const REPLAY_DAYS: usize = 500;
/// nights behind the gap calibration (most recent first), and the least
pub const GAP_WINDOW: usize = 250;
pub const GAP_MIN: usize = 60;
/// falls behind the fall calibration
pub const FALL_WINDOW: usize = 120;
pub const FALL_MIN: usize = 30;
pub const TRACKED: [&str; 4] = ["volatility", "regime", "fall", "gap"];
pub const YEAR: f64 = 252.0;
pub const RECENT: usize = 15;

pub fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(SCHEMA)
}

/// Which trained files made a forecast: the replay is redone when a model is retrained.
pub fn models_signature() -> String {
    TRACKED
        .iter()
        .map(|k| {
            let at = match trained_json(k) {
                Some(raw) => match raw.get("trained_at") {
                    Some(v) => crate::models_view::py_str(v),
                    None => "none".into(),
                },
                None => "none".into(),
            };
            format!("{k}:{at}")
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// The last day any tracked model was trained on: replayed days after it are a true test.
pub fn training_cutoff() -> Option<String> {
    let mut days = vec![];
    for k in TRACKED {
        let Some(raw) = trained_json(k) else { continue };
        let Some(hist) = raw.get("history").filter(|h| truthy(h)) else { continue };
        if let Some(d) = hist.get("last_day").filter(|d| truthy(d)) {
            let text = crate::models_view::py_str(d);
            days.push(text.chars().take(10).collect::<String>());
        }
    }
    days.into_iter().max()
}

/// Python's `_num`: a finite float, or None.
pub fn num(x: &Value) -> Option<f64> {
    let v = match x {
        Value::Number(n) => n.as_f64()?,
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    if v.is_finite() {
        Some(v)
    } else {
        None
    }
}

fn num_at(v: &Value, key: &str) -> Value {
    v.get(key).and_then(num).map(fnum).unwrap_or(Value::Null)
}

fn get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.get(key).filter(|x| truthy(x))
}

/// The parts of the Models page reading that can be scored later.
pub fn forecast_payload(market: &Value) -> Option<Value> {
    if get(market, "error").is_some() {
        return None;
    }
    let mut out = Map::new();
    out.insert("close".into(), num_at(market, "spot"));
    out.insert("vix".into(), num_at(market, "vix"));
    if let Some(r) = get(market, "regime") {
        out.insert("regime".into(), json!({"regime": r["regime"], "probability": num_at(r, "probability")}));
    }
    if let Some(v) = get(market, "volatility") {
        out.insert(
            "volatility".into(),
            json!({"sigma": num_at(v, "to_expiry"), "sessions": v["sessions"].as_f64().map(|x| x as i64),
                   "next_day": num_at(v, "next_day"), "realized_20": num_at(v, "realized_20"),
                   "model": v.get("model").cloned().unwrap_or(Value::Null)}),
        );
    }
    if let Some(f) = get(market, "fall") {
        if f.get("is_fall").map(truthy).unwrap_or(false) {
            let pair = |k: &str| -> Value {
                match get(f, k).and_then(Value::as_array) {
                    Some(a) => Value::Array(a.iter().map(|x| num(x).map(fnum).unwrap_or(Value::Null)).collect()),
                    None => json!([null, null]),
                }
            };
            out.insert(
                "fall".into(),
                json!({"move_pct": num_at(f, "move_pct"), "band": f.get("band").cloned().unwrap_or(Value::Null),
                       "vol_median": num_at(f, "vol_next_session"), "vol_band": pair("vol_band_1"),
                       "vix_median": num_at(f, "vix_next_session"), "vix_band": pair("vix_band")}),
            );
        }
    }
    if let Some(g) = get(market, "gap") {
        let q: Map<String, Value> = g["quantiles_pct"]
            .as_object()
            .map(|m| m.iter().map(|(k, x)| (k.clone(), num(x).map(fnum).unwrap_or(Value::Null))).collect())
            .unwrap_or_default();
        out.insert(
            "gap".into(),
            json!({"next_open": g["next_open"], "nights": g["nights"].as_f64().map(|x| x as i64), "q": q,
                   "beyond_half": num_at(g, "beyond_half_pct"), "beyond_one": num_at(g, "beyond_one_pct")}),
        );
    }
    Some(Value::Object(out))
}

/// The models' raw reading after the close of the last bar's day (ranges not calibrated, so the record
/// measures the models themselves): (payload, made_at).
pub fn forecast_after_close(bars: &[Bar], cfg: &Settings, events: &[dcore::model::Event], holidays: &dcore::Holidays) -> (Option<Value>, String) {
    let last = &bars[bars.len() - 1];
    let day = parse_date(day10(&last.day)).expect("bar day");
    let now = session_bounds(day, cfg).1 + Duration::minutes(cfg.eod_capture_delay_minutes);
    let vix = last.vix_close.filter(|v| v.is_finite()).filter(|v| *v != 0.0).unwrap_or(f64::NAN);
    let market = market_now(bars, last.close, vix, &now, events, None, None, cfg, holidays, false);
    (forecast_payload(&market), iso_minutes(&now))
}

pub fn record(conn: &Connection, day: &str, source: &str, made_at: &str, payload: &Value, models: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO model_forecasts (day, source, made_at, models, payload) VALUES (?,?,?,?,?)",
        params![day, source, made_at, models, py_dumps(payload, None)],
    )?;
    Ok(())
}

pub fn has_forecast(conn: &Connection, day: &str, source: &str) -> rusqlite::Result<bool> {
    Ok(conn
        .query_row("SELECT 1 FROM model_forecasts WHERE day = ? AND source = ?", params![day, source], |_| Ok(()))
        .optional()?
        .is_some())
}

/// Every stored forecast, by day: `{"day", "source", "made_at", "models", "payload"}`.
pub fn load(conn: &Connection) -> rusqlite::Result<Vec<Value>> {
    let mut st = conn.prepare("SELECT day, source, made_at, models, payload FROM model_forecasts ORDER BY day")?;
    let rows = st
        .query_map([], |r| {
            let payload: String = r.get(4)?;
            Ok(json!({"day": r.get::<_, String>(0)?, "source": r.get::<_, String>(1)?, "made_at": r.get::<_, String>(2)?,
                      "models": r.get::<_, String>(3)?,
                      "payload": serde_json::from_str::<Value>(&payload).unwrap_or(Value::Null)}))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Forecasts for the last `days` stored days that have none from these trained models yet. Returns how many
/// were written. Replayed forecasts from older trained models are dropped first. `stop` ends the replay early;
/// `progress(done, total)` is called after each day.
pub fn replay(
    store: &store::telemetry::TelemetryStore,
    cfg: &Settings,
    days: usize,
    pause: f64,
    stop: Option<&dyn Fn() -> bool>,
    progress: Option<&dyn Fn(usize, usize)>,
) -> Result<usize, String> {
    replay_as(store, cfg, days, pause, stop, progress, &models_signature())
}

/// `replay` with the trained models' signature given (`models_signature()` in `replay`).
pub fn replay_as(
    store: &store::telemetry::TelemetryStore,
    cfg: &Settings,
    days: usize,
    pause: f64,
    stop: Option<&dyn Fn() -> bool>,
    progress: Option<&dyn Fn(usize, usize)>,
    signature: &str,
) -> Result<usize, String> {
    let sig = signature.to_string();
    {
        let conn = store.conn();
        ensure_schema(&conn).map_err(|e| e.to_string())?;
        conn.execute("DELETE FROM model_forecasts WHERE source = 'replay' AND models != ?", params![sig])
            .map_err(|e| e.to_string())?;
    }
    let bars: Vec<Bar> = store.daily_bars(None, None).map_err(|e| e.to_string())?.iter().map(bar_of).collect();
    if bars.len() < 300 || !is_real_history(&bars) {
        return Ok(0);
    }
    let have: std::collections::HashSet<String> = {
        let conn = store.conn();
        let mut st = conn.prepare("SELECT day FROM model_forecasts WHERE source = 'replay'").map_err(|e| e.to_string())?;
        let out = st
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        out
    };
    let holidays = store.holidays().map_err(|e| e.to_string())?;
    let todo: Vec<usize> =
        (260.max(bars.len().saturating_sub(days))..bars.len()).filter(|&i| !have.contains(day10(&bars[i].day))).collect();
    let mut written = 0;
    for (n, &i) in todo.iter().enumerate() {
        if stop.map(|f| f()).unwrap_or(false) {
            break;
        }
        let sub = &bars[..i + 1];
        let Some(day) = parse_date(day10(&sub[i].day)) else { continue };
        let events = store.events_between(day - Duration::days(1), day + Duration::days(30), None).map_err(|e| e.to_string())?;
        let (payload, made_at) = forecast_after_close(sub, cfg, &events, &holidays);
        if let Some(p) = payload.filter(truthy) {
            record(&store.conn(), &date_iso(day), "replay", &made_at, &p, &sig).map_err(|e| e.to_string())?;
            written += 1;
        }
        if let Some(f) = progress {
            f(n + 1, todo.len());
        }
        if pause > 0.0 {
            std::thread::sleep(std::time::Duration::from_secs_f64(pause));
        }
    }
    Ok(written)
}

// ---- scoring ------------------------------------------------------------------------------------------------

/// {fall day: (volatility multiple, VIX change)} of the sessions after each fall.
type FallActuals = HashMap<String, (Option<f64>, Option<f64>)>;

/// {fall day: (volatility multiple over the next session, VIX change next session)}, measured exactly as the
/// fall model was trained.
fn fall_actuals(bars: &[Bar]) -> FallActuals {
    let Ok(ev) = fall_events_default(bars) else { return HashMap::new() };
    let (vx, vm) = (&ev.payoffs[0], &ev.payoffs[1]);
    let fin = |x: f64| if x.is_finite() { Some(x) } else { None };
    ev.days.iter().enumerate().map(|(k, d)| (d.clone(), (fin(vm[k]), fin(vx[k])))).collect()
}

fn f(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64)
}

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

/// Where x falls against a range around mid: 0 at mid, 1 at the range's edge on its side, >1 outside.
pub fn position(x: f64, mid: Option<f64>, lo: Option<f64>, hi: Option<f64>) -> Option<f64> {
    let (mid, lo, hi) = (mid?, lo?, hi?);
    let span = if x >= mid { hi - mid } else { mid - lo };
    if span > 0.0 {
        Some((x - mid).abs() / span)
    } else {
        None
    }
}

pub fn log_position(x: Option<f64>, mid: Option<f64>, lo: Option<f64>, hi: Option<f64>) -> Option<f64> {
    let (x, mid, lo, hi) = (x?, mid?, lo?, hi?);
    let m = py_min(py_min(py_min(x, mid), lo), hi);
    if m <= 0.0 {
        return None;
    }
    position(x.ln(), Some(mid.ln()), Some(lo.ln()), Some(hi.ln()))
}

fn opt(x: Option<f64>) -> Value {
    x.map(fnum).unwrap_or(Value::Null)
}

/// Each forecast with what happened (None while the bars it needs are not in yet).
pub fn score_rows(rows: &[Value], bars: &[Bar]) -> Vec<Value> {
    let idx: HashMap<&str, usize> = bars.iter().enumerate().map(|(i, b)| (day10(&b.day), i)).collect();
    let closes: Vec<f64> = bars.iter().map(|b| b.close).collect();
    let mut falls: Option<FallActuals> = None;
    let mut out = vec![];
    for row in rows {
        let p = &row["payload"];
        let day = row["day"].as_str().unwrap_or("");
        let Some(&i) = idx.get(day) else { continue };
        let mut s = Map::new();
        s.insert("day".into(), row["day"].clone());
        s.insert("source".into(), row["source"].clone());
        if let Some(g) = get(p, "gap") {
            let q = &g["q"];
            if q.get("q05").map(|x| !x.is_null()).unwrap_or(false) {
                let mut item = obj(json!({"lo": q["q05"], "hi": q["q95"], "lo50": q["q25"], "hi50": q["q75"], "mid": q["q50"],
                                          "p_half": g["beyond_half"], "p_one": g["beyond_one"], "actual": null}));
                let next_open = bars.get(i + 1).map(|b| b.open).filter(|o| o.is_finite() && *o != 0.0);
                if let (Some(open), true) = (next_open, closes[i] > 0.0) {
                    let gap = (open / closes[i]).ln() * 100.0;
                    let qv = |k: &str| f(q, k);
                    let between = |lo: Option<f64>, hi: Option<f64>| -> Value {
                        match (lo, hi) {
                            (Some(lo), Some(hi)) => json!(lo <= gap && gap <= hi),
                            _ => Value::Null,
                        }
                    };
                    item.insert("actual".into(), fnum(gap));
                    item.insert("open_day".into(), json!(day10(&bars[i + 1].day)));
                    item.insert("in90".into(), between(qv("q05"), qv("q95")));
                    item.insert("in50".into(), between(qv("q25"), qv("q75")));
                    item.insert("half".into(), json!(gap.abs() >= 0.5));
                    item.insert("one".into(), json!(gap.abs() >= 1.0));
                    item.insert("r90".into(), opt(position(gap, qv("q50"), qv("q05"), qv("q95"))));
                    item.insert("r50".into(), opt(position(gap, qv("q50"), qv("q25"), qv("q75"))));
                }
                s.insert("gap".into(), Value::Object(item));
            }
        }
        if let Some(v) = get(p, "volatility") {
            if v.get("sigma").map(truthy).unwrap_or(false) {
                let sigma = f(v, "sigma").unwrap_or(f64::NAN);
                let k = (v["sessions"].as_f64().unwrap_or(0.0) as i64).max(1) as usize;
                let band_pct = sigma * (k as f64 / YEAR).sqrt() * 100.0;
                let mut item = obj(json!({"sessions": k, "forecast": v["sigma"], "band_pct": fnum(band_pct),
                                          "base": v.get("realized_20").cloned().unwrap_or(Value::Null), "realized": null}));
                if i + k < bars.len() {
                    let seg = &closes[i..i + k + 1];
                    let r: Vec<f64> = seg.windows(2).map(|w| w[1].ln() - w[0].ln()).collect();
                    let sq: Vec<f64> = r.iter().map(|x| x * x).collect();
                    let realized = (np_mean(&sq) * YEAR).sqrt();
                    let mv = (seg[seg.len() - 1] / seg[0]).ln() * 100.0;
                    let base = v.get("realized_20").filter(|b| truthy(b)).and_then(Value::as_f64);
                    let rv = py_max(realized, 1e-4);
                    let iv = p.get("vix").filter(|x| truthy(x)).and_then(Value::as_f64).map(|x| x / 100.0);
                    item.insert("realized".into(), fnum(realized));
                    item.insert("move_pct".into(), fnum(mv));
                    item.insert("inside".into(), json!(mv.abs() <= band_pct));
                    item.insert(
                        "model_closer".into(),
                        match base {
                            Some(b) => json!((rv / sigma).ln().abs() < (rv / b).ln().abs()),
                            None => Value::Null,
                        },
                    );
                    item.insert("vix".into(), opt(iv));
                    item.insert("vix_above".into(), iv.filter(|x| *x != 0.0).map(|x| json!(x > realized)).unwrap_or(Value::Null));
                    item.insert("priced_above".into(), iv.filter(|x| *x != 0.0).map(|x| json!(x > sigma)).unwrap_or(Value::Null));
                    item.insert("big_next".into(), json!(r[0].abs() >= 0.01));
                }
                s.insert("volatility".into(), Value::Object(item));
            }
        }
        if let Some(r) = get(p, "regime") {
            s.insert("regime".into(), r["regime"].clone());
        }
        if let Some(fall) = get(p, "fall") {
            let falls = falls.get_or_insert_with(|| fall_actuals(bars));
            let band = get(fall, "vol_band").and_then(Value::as_array);
            let lo = band.and_then(|b| b.first()).and_then(Value::as_f64);
            let hi = band.and_then(|b| b.get(1)).and_then(Value::as_f64);
            let mut item = obj(json!({"move_pct": fall["move_pct"], "band": fall.get("band").cloned().unwrap_or(Value::Null),
                                      "median": fall.get("vol_median").cloned().unwrap_or(Value::Null),
                                      "lo": opt(lo), "hi": opt(hi), "actual": null}));
            if let Some((Some(actual), vix_actual)) = falls.get(day) {
                if i + 1 < bars.len() {
                    item.insert("actual".into(), fnum(*actual));
                    item.insert("inside".into(), json!(matches!((lo, hi), (Some(lo), Some(hi)) if lo <= *actual && *actual <= hi)));
                    item.insert("vix_actual".into(), opt(*vix_actual));
                    item.insert("r80".into(), opt(log_position(Some(*actual), f(fall, "vol_median"), lo, hi)));
                }
            }
            s.insert("fall".into(), Value::Object(item));
        }
        out.push(Value::Object(s));
    }
    out
}

/// The widening that would have made the range hold `target` of the last `window` results.
fn scale_from(positions: &[f64], target: f64, window: usize, least: usize) -> Option<f64> {
    let xs = &positions[positions.len().saturating_sub(window)..];
    if xs.len() < least {
        return None;
    }
    Some(py_min(py_max(np_quantile(xs, target), 0.8), 2.0))
}

fn day_of(s: &Value) -> &str {
    s["day"].as_str().unwrap_or("")
}

/// One scored result per day, live first: day -> index into `scored`, in sorted day order.
fn by_day(scored: &[Value]) -> std::collections::BTreeMap<String, usize> {
    let mut out = std::collections::BTreeMap::new();
    for (i, s) in scored.iter().enumerate() {
        let d = day_of(s).to_string();
        if !out.contains_key(&d) || s["source"] == "live" {
            out.insert(d, i);
        }
    }
    out
}

/// For each day, the gap and fall scales from the results known before it (one row per day, live first), and
/// the scales to use now. Adds in90_cal / in50_cal / inside_cal to each scored result with a scale.
pub fn walk_forward(scored: &mut [Value]) -> Value {
    walk_forward_with(scored, GAP_MIN, FALL_MIN)
}

/// `walk_forward` with other least counts of nights (GAP_MIN) and falls (FALL_MIN) before a scale is used.
pub fn walk_forward_with(scored: &mut [Value], gap_min: usize, fall_min: usize) -> Value {
    let days = by_day(scored);
    let (mut gap_pos, mut fall_pos) = (vec![], vec![]);
    let mut scales: HashMap<String, (Option<f64>, Option<f64>)> = HashMap::new();
    for (d, &i) in &days {
        scales.insert(d.clone(), (scale_from(&gap_pos, 0.9, GAP_WINDOW, gap_min), scale_from(&fall_pos, 0.8, FALL_WINDOW, fall_min)));
        let s = &scored[i];
        if let Some(r) = s.get("gap").filter(|g| truthy(g)).and_then(|g| f(g, "r90")) {
            gap_pos.push(r);
        }
        if let Some(r) = s.get("fall").filter(|x| truthy(x)).and_then(|x| f(x, "r80")) {
            fall_pos.push(r);
        }
    }
    for s in scored.iter_mut() {
        let (gs, fs) = scales.get(day_of(s)).copied().unwrap_or((None, None));
        if let (Some(gs), Some(g)) = (gs, s.get_mut("gap").and_then(Value::as_object_mut)) {
            if let Some(r90) = g.get("r90").and_then(Value::as_f64) {
                let in50 = g.get("r50").and_then(Value::as_f64).map(|r| r <= gs).unwrap_or(false);
                g.insert("scale".into(), fnum(gs));
                g.insert("in90_cal".into(), json!(r90 <= gs));
                g.insert("in50_cal".into(), json!(in50));
            }
        }
        if let (Some(fs), Some(fl)) = (fs, s.get_mut("fall").and_then(Value::as_object_mut)) {
            if let Some(r80) = fl.get("r80").and_then(Value::as_f64) {
                fl.insert("scale".into(), fnum(fs));
                fl.insert("inside_cal".into(), json!(r80 <= fs));
            }
        }
    }
    let gap_now = scale_from(&gap_pos, 0.9, GAP_WINDOW, gap_min);
    let fall_now = scale_from(&fall_pos, 0.8, FALL_WINDOW, fall_min);
    json!({"gap": {"scale": opt(gap_now), "nights": gap_pos.len().min(GAP_WINDOW), "through": days.keys().last()},
           "fall": {"scale": opt(fall_now), "falls": fall_pos.len().min(FALL_WINDOW)}})
}

fn qlike(h: &[Option<f64>], r: &[f64]) -> Option<f64> {
    let mut x = vec![];
    for (h, r) in h.iter().zip(r) {
        let h = h.unwrap_or(f64::NAN);
        if h.is_finite() && h > 0.0 {
            let r = if r.is_nan() { f64::NAN } else { r.max(1e-3) };
            x.push(r * r / (h * h));
        }
    }
    if x.is_empty() {
        return None;
    }
    let terms: Vec<f64> = x.iter().map(|x| x - x.ln() - 1.0).collect();
    Some(np_mean(&terms))
}

/// Python truthiness of a scored field, None when absent or null.
fn flag(v: &Value, key: &str) -> Option<bool> {
    match v.get(key) {
        None | Some(Value::Null) => None,
        Some(x) => Some(truthy(x)),
    }
}

fn share<I: IntoIterator<Item = Option<bool>>>(xs: I) -> Option<f64> {
    let v: Vec<bool> = xs.into_iter().flatten().collect();
    if v.is_empty() {
        None
    } else {
        Some(v.iter().filter(|b| **b).count() as f64 / v.len() as f64)
    }
}

fn mean<I: IntoIterator<Item = Option<f64>>>(xs: I) -> Option<f64> {
    let v: Vec<f64> = xs.into_iter().flatten().collect();
    if v.is_empty() {
        None
    } else {
        Some(np_mean(&v))
    }
}

fn calibration(share: Option<f64>, target: f64, n_eff: f64, wide: &str, narrow: &str) -> String {
    let Some(share) = share else { return "too few results yet".into() };
    if n_eff < 15.0 {
        return "too few results yet".into();
    }
    let tol = 2.0 * (target * (1.0 - target) / n_eff).sqrt();
    if share < target - tol {
        return narrow.into();
    }
    if share > target + tol {
        return wide.into();
    }
    "about right".into()
}

fn nf(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64)
}

pub fn summarize(scored: &[Value]) -> Value {
    let mut out = Map::new();
    let gaps: Vec<&Value> = scored
        .iter()
        .filter_map(|s| s.get("gap").filter(|g| truthy(g)))
        .filter(|g| !g["actual"].is_null())
        .collect();
    if !gaps.is_empty() {
        let in90 = share(gaps.iter().map(|g| flag(g, "in90")));
        let cal: Vec<&&Value> = gaps.iter().filter(|g| g.get("in90_cal").is_some()).collect();
        let in90c = share(cal.iter().map(|g| flag(g, "in90_cal")));
        let calibrated = if cal.is_empty() {
            Value::Null
        } else {
            json!({"n": cal.len(), "in90": opt(in90c), "in50": opt(share(cal.iter().map(|g| flag(g, "in50_cal")))),
                   "scale_avg": opt(mean(cal.iter().map(|g| nf(g, "scale")))),
                   "in90_raw_same_nights": opt(share(cal.iter().map(|g| flag(g, "in90")))),
                   "verdict": calibration(in90c, 0.9, cal.len() as f64, "range too wide", "range still too narrow")})
        };
        out.insert(
            "gap".into(),
            json!({"n": gaps.len(), "in90": opt(in90), "in50": opt(share(gaps.iter().map(|g| flag(g, "in50")))),
                   "calibrated": calibrated,
                   "p_half": opt(mean(gaps.iter().map(|g| nf(g, "p_half")))), "half": opt(share(gaps.iter().map(|g| flag(g, "half")))),
                   "p_one": opt(mean(gaps.iter().map(|g| nf(g, "p_one")))), "one": opt(share(gaps.iter().map(|g| flag(g, "one")))),
                   "verdict": calibration(in90, 0.9, gaps.len() as f64, "range too wide: gaps were smaller than it said",
                                          "range too narrow: more big gaps than it said")}),
        );
    }
    let vols: Vec<&Value> = scored
        .iter()
        .filter_map(|s| s.get("volatility").filter(|v| truthy(v)))
        .filter(|v| !v["realized"].is_null())
        .collect();
    if !vols.is_empty() {
        let k = (vols[vols.len() - 1]["sessions"].as_i64().unwrap_or(1)).max(1);
        let inside = share(vols.iter().map(|v| flag(v, "inside")));
        let ratios: Vec<f64> = vols
            .iter()
            .filter(|v| v.get("forecast").map(truthy).unwrap_or(false))
            .map(|v| nf(v, "realized").unwrap_or(f64::NAN) / nf(v, "forecast").unwrap_or(f64::NAN))
            .collect();
        let priced: Vec<&&Value> = vols.iter().filter(|v| v.get("priced_above").map(truthy).unwrap_or(false)).collect();
        let realized: Vec<f64> = vols.iter().map(|v| nf(v, "realized").unwrap_or(f64::NAN)).collect();
        let q_model = qlike(&vols.iter().map(|v| nf(v, "forecast")).collect::<Vec<_>>(), &realized);
        let q_base = qlike(&vols.iter().map(|v| nf(v, "base")).collect::<Vec<_>>(), &realized);
        let q_vix = qlike(&vols.iter().map(|v| nf(v, "vix")).collect::<Vec<_>>(), &realized);
        let better = |q: Option<f64>| -> Value {
            match (q_model, q) {
                (Some(m), Some(b)) if b != 0.0 => fnum(1.0 - m / b),
                _ => Value::Null,
            }
        };
        let sq: Vec<f64> = realized.iter().map(|x| x * x).collect();
        out.insert(
            "volatility".into(),
            json!({"n": vols.len(), "sessions": k, "inside": opt(inside),
                   "ratio_median": if ratios.is_empty() { Value::Null } else { fnum(np_median(&ratios)) },
                   "model_closer": opt(share(vols.iter().map(|v| flag(v, "model_closer")))),
                   "qlike_model": opt(q_model), "qlike_20d": opt(q_base), "qlike_vix": opt(q_vix),
                   "better_than_20d": better(q_base), "better_than_vix": better(q_vix),
                   "forecast_avg": opt(mean(vols.iter().map(|v| nf(v, "forecast")))),
                   "realized_rms": fnum(np_mean(&sq).sqrt()),
                   "vix_above": opt(share(vols.iter().map(|v| flag(v, "vix_above")))),
                   "priced_above_n": priced.len(), "priced_above_held": opt(share(priced.iter().map(|v| flag(v, "vix_above")))),
                   "verdict": calibration(inside, 0.6827, vols.len() as f64 / k as f64, "too cautious: Nifty moved less than it said",
                                          "too low: Nifty moved more than it said")}),
        );
    }
    let mut regimes: Vec<(String, Vec<&Value>)> = vec![];
    for s in scored {
        let Some(v) = s.get("volatility").filter(|v| truthy(v)) else { continue };
        let Some(name) = s.get("regime").filter(|r| truthy(r)) else { continue };
        if v["realized"].is_null() {
            continue;
        }
        let name = crate::models_view::py_str(name);
        match regimes.iter_mut().find(|(n, _)| *n == name) {
            Some((_, vs)) => vs.push(v),
            None => regimes.push((name, vec![v])),
        }
    }
    if !regimes.is_empty() {
        let mut rows: Vec<(String, usize, Option<f64>, Option<f64>)> = regimes
            .iter()
            .map(|(name, vs)| {
                (
                    name.clone(),
                    vs.len(),
                    mean(vs.iter().map(|v| nf(v, "realized"))),
                    share(vs.iter().map(|v| flag(v, "big_next"))),
                )
            })
            .collect();
        let order = |n: &str| match n {
            "calm" => 0,
            "trending" => 1,
            "stressed" => 2,
            _ => 9,
        };
        rows.sort_by_key(|r| order(&r.0));
        let calm = rows.iter().find(|r| r.0 == "calm");
        let hot = rows.iter().find(|r| r.0 == "stressed");
        let verdict = match (calm, hot) {
            (Some(c), Some(h)) if c.1.min(h.1) >= 5 => {
                if h.2.unwrap_or(f64::NAN) > c.2.unwrap_or(f64::NAN) {
                    "stressed days were followed by bigger moves than calm days"
                } else {
                    "stressed days were NOT followed by bigger moves"
                }
            }
            _ => "not enough stressed and calm days to compare yet",
        };
        let rows_json: Vec<Value> = rows
            .iter()
            .map(|r| json!({"regime": r.0, "n": r.1, "realized": opt(r.2), "big_next": opt(r.3)}))
            .collect();
        out.insert("regime".into(), json!({"rows": rows_json, "verdict": verdict}));
    }
    let falls: Vec<&Value> = scored
        .iter()
        .filter_map(|s| s.get("fall").filter(|x| truthy(x)))
        .filter(|x| !x["actual"].is_null())
        .collect();
    if !falls.is_empty() {
        let inside = share(falls.iter().map(|x| flag(x, "inside")));
        let cal: Vec<&&Value> = falls.iter().filter(|x| x.get("inside_cal").is_some()).collect();
        let insc = share(cal.iter().map(|x| flag(x, "inside_cal")));
        let calibrated = if cal.is_empty() {
            Value::Null
        } else {
            json!({"n": cal.len(), "inside": opt(insc), "scale_avg": opt(mean(cal.iter().map(|x| nf(x, "scale")))),
                   "inside_raw_same_falls": opt(share(cal.iter().map(|x| flag(x, "inside")))),
                   "verdict": calibration(insc, 0.8, cal.len() as f64, "range too wide", "range still too narrow")})
        };
        let actuals: Vec<f64> = falls.iter().map(|x| nf(x, "actual").unwrap_or(f64::NAN)).collect();
        out.insert(
            "fall".into(),
            json!({"n": falls.len(), "inside": opt(inside), "median_said": opt(mean(falls.iter().map(|x| nf(x, "median")))),
                   "calibrated": calibrated, "median_actual": fnum(np_median(&actuals)),
                   "verdict": calibration(inside, 0.8, falls.len() as f64, "range too wide", "range too narrow")}),
        );
    }
    Value::Object(out)
}

/// Summaries for the live record, the replayed days after training (a true test) and the replayed days inside
/// the training period, plus the latest days one by one (live preferred).
pub fn scorecard(rows: &[Value], bars: &[Bar], cutoff: Option<&str>) -> Value {
    let mut scored = score_rows(rows, bars);
    let calibration = walk_forward(&mut scored);
    let mut groups = vec![];
    let test_note = format!("days after {}, which the models were not trained on", cutoff.unwrap_or("None"));
    type Keep<'a> = Box<dyn Fn(&Value) -> bool + 'a>;
    let spec: [(&str, &str, String, Keep); 3] = [
        ("live", "Recorded live", "saved by the desk after each close: the real test".to_string(), Box::new(|s: &Value| s["source"] == "live")),
        (
            "test",
            "Replayed after training",
            test_note,
            Box::new(move |s: &Value| s["source"] == "replay" && cutoff.map(|c| day_of(s) > c).unwrap_or(false)),
        ),
        (
            "replay",
            "Replayed past year",
            "each day sees only the bars up to it, but the models' settings were trained on the full history, so this flatters them".to_string(),
            Box::new(move |s: &Value| s["source"] == "replay" && cutoff.map(|c| day_of(s) <= c).unwrap_or(true)),
        ),
    ];
    for (key, label, note, keep) in spec.iter() {
        let part: Vec<Value> = scored.iter().filter(|s| keep(s)).cloned().collect();
        if !part.is_empty() {
            groups.push(json!({"key": key, "label": label, "note": note, "days": part.len(),
                               "first": part[0]["day"], "last": part[part.len() - 1]["day"], "summary": summarize(&part)}));
        }
    }
    let days = by_day(&scored);
    let recent: Vec<Value> = days.iter().rev().take(RECENT).map(|(_, &i)| scored[i].clone()).collect();
    json!({"groups": groups, "recent": recent, "cutoff": cutoff, "forecasts": rows.len(), "calibration": calibration})
}
