//! The Models page: every trained model, what it says now, and what it says about each open SimLab position
//! (models_view.py). Read-only: nothing here changes a position.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::SystemTime;

use chrono::{Datelike, Duration, NaiveDate, NaiveTime, Weekday};
use dcore::calibration::scale;
use dcore::clock::{combine, date_iso, next_operating_day, session_bounds, tau_years, total_seconds, Dt, Holidays};
use dcore::config::Settings;
use dcore::model::{finite, Event, Kind};
use dcore::num::{np_interp, np_linspace, np_median, np_quantiles, np_sum, py_max, py_round, py_sum};
use dcore::pyjson::{fnum, py_float_repr, truthy, Get};
use dcore::trained::{load_model_json, model_path};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use quant::fall_response::{fall_table_cached, session_move_pct, FallRules};
use quant::pricing::{black_76_value, intrinsic};
use quant::regime::{probs_json, regime_view};
use quant::util::{fmt_f, Bar};
use quant::volatility::{forecast_report, TRADING_DAYS_PER_YEAR};
use serde_json::{json, Map, Value};
use strat::carry::{bar_strength, gap_exposed_opens, gap_model_cached, strength_bin, GapCond};

/// What each model answers, where the desk uses it.
pub const MODELS: [(&str, &str, &str, &[&str]); 6] = [
    (
        "volatility",
        "Volatility forecast",
        "How much is Nifty likely to move from now to expiry?",
        &[
            "Strategies: IV vs forecast and the buying edge table",
            "Trade evaluator: expected move behind every check",
            "Picker",
            "Models page: expiry odds of each SimLab position",
        ],
    ),
    (
        "regime",
        "Market regime",
        "Is the market calm, trending or stressed today?",
        &["Market tiles", "Picker and trade generator: which strategies fit", "Overnight planner", "Exit manager's fall rule", "Models page"],
    ),
    (
        "fall",
        "Fall response",
        "After a fall like today's, what usually happens to volatility and VIX next?",
        &[
            "Trade evaluator: fall check (also in the paper trade generator)",
            "Exit manager: tighten or exit after a fall",
            "Models page: warning on SimLab selling positions",
        ],
    ),
    (
        "gap",
        "Overnight gap",
        "How far could Nifty open from tonight's close?",
        &["Carry decision (Strategies)", "Overnight planner (Positions)", "Models page: overnight risk of each SimLab position"],
    ),
    ("premium", "Premium (IV change)", "Where will an option's IV and premium be at the next close?", &[]),
    ("move", "Next-day move", "Will Nifty's next close be up or down beyond the costs?", &[]),
];

// ---- trained files, parsed once per file version --------------------------------------------------------------

type FileStamp = (Option<SystemTime>, u64);
type TrainedCache = HashMap<String, (FileStamp, Option<Arc<Value>>)>;
static TRAINED: Lazy<Mutex<TrainedCache>> = Lazy::new(|| Mutex::new(HashMap::new()));

/// `load_model_json(name)`, parsed again only when the file changes (Python reads the file on every call).
pub fn trained_json(name: &str) -> Option<Arc<Value>> {
    let stamp: FileStamp = model_path(name)
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| (m.modified().ok(), m.len()))
        .unwrap_or((None, u64::MAX));
    if let Some((s, v)) = TRAINED.lock().get(name) {
        if *s == stamp {
            return v.clone();
        }
    }
    let v = load_model_json(name).map(Arc::new);
    TRAINED.lock().insert(name.to_string(), (stamp, v.clone()));
    v
}

/// Python's `str(value)` for JSON scalars.
pub fn py_str(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(b) => if *b { "True" } else { "False" }.into(),
        Value::String(s) => s.clone(),
        Value::Number(n) => match n.as_i64() {
            Some(i) => i.to_string(),
            None => n.as_f64().map(py_float_repr).unwrap_or_else(|| n.to_string()),
        },
        other => dcore::pyjson::py_dumps(other, None),
    }
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

fn path<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    let mut cur = v;
    for k in keys {
        cur = cur.as_object()?.get(*k)?;
    }
    Some(cur)
}

fn pct_dec(x: f64, d: usize) -> String {
    fmt_f(x, d, false, false)
}

/// (plain one-line validation result, used by the desk); None for Python's caught KeyError / TypeError.
fn score_of(key: &str, raw: &Value) -> Option<(String, bool)> {
    let empty = Value::Object(Map::new());
    let v = raw.get("validation").filter(|x| truthy(x)).unwrap_or(&empty);
    let f = |keys: &[&str]| path(v, keys).and_then(num);
    match key {
        "volatility" => {
            let g = path(v, &["gjr_garch", "overall"])?;
            let imp = path(g, &["improvement_pct"]).and_then(num)?;
            let days = path(g, &["days"]).and_then(num)?;
            Some((
                format!(
                    "Next-day volatility {}% better than the 20-day average (QLIKE) over {} days of walk-forward tests",
                    fmt_f(imp, 1, true, false),
                    fmt_f(days, 0, false, true)
                ),
                true,
            ))
        }
        "regime" => {
            let m = f(&["model", "explained_share"])?;
            let r = f(&["rules", "explained_share"])?;
            let s = f(&["model", "stressed_before_wildest_tenth"])?;
            Some((
                format!(
                    "Explains {}% of the variation in volatility against {}% for simple rules; flagged 'stressed' before {}% of the wildest days",
                    pct_dec(m * 100.0, 0),
                    pct_dec(r * 100.0, 0),
                    pct_dec(s * 100.0, 0)
                ),
                v.get("beats_rules").map(truthy).unwrap_or(false),
            ))
        }
        "fall" => {
            let o = path(v, &["out_of_sample", "vol_multiple_1"])?;
            let falls = py_str(o.get("falls")?);
            let imp = path(o, &["improvement_pct"]).and_then(num)?;
            let inside = path(o, &["inside_10_90"]).and_then(num)?;
            Some((
                format!(
                    "Next-session volatility after {falls} falls since 2019: {}% better than ignoring the fall; {}% inside its 10-90% range",
                    fmt_f(imp, 0, true, false),
                    pct_dec(inside * 100.0, 0)
                ),
                true,
            ))
        }
        "gap" => {
            let o = path(v, &["out_of_sample", "recent_conditioned_vix_scaled"])?;
            let nights = path(o, &["nights"]).and_then(num)?;
            let imp = path(o, &["improvement_pct"]).and_then(num)?;
            let inside = path(o, &["inside_10_90"]).and_then(num)?;
            let used = raw.get("conditions_used").filter(|x| truthy(x)).unwrap_or(&empty);
            let used_any = used.get("event").map(truthy).unwrap_or(false) || used.get("cue").map(truthy).unwrap_or(false);
            let extra = if raw.get("conditions_validation").map(truthy).unwrap_or(false) && !used_any {
                "; events and the US cue tried, no gain, not used"
            } else {
                ""
            };
            Some((
                format!(
                    "{} nights since 2021: {}% better than all past gaps, {}% inside its 10-90% range{extra}",
                    fmt_f(nights, 0, false, true),
                    fmt_f(imp, 1, true, false),
                    pct_dec(inside * 100.0, 0)
                ),
                true,
            ))
        }
        "premium" => {
            let imp = f(&["premium", "improvement_pct"])?;
            Some((
                format!("Better IV change, but premiums {}% further off than 'IV unchanged': not used", fmt_f(imp, 0, true, false)),
                raw.get("used_by_desk").map(truthy).unwrap_or(false),
            ))
        }
        "move" => {
            let m = path(v, &["overall", "model"])?;
            let calls = py_str(m.get("calls")?);
            let hit = path(m, &["hit_rate"]).and_then(num)?;
            let avg = path(m, &["avg_move_after_costs"]).and_then(num)?;
            let won = match v.get("folds_won") {
                None => 0,
                Some(x) => num(x)? as i64,
            };
            Some((
                format!(
                    "{calls} calls, {}% right, {} points after costs; the rule beat it in {} of 4 periods: not used",
                    pct_dec(hit * 100.0, 0),
                    fmt_f(avg, 0, true, false),
                    4 - won
                ),
                false,
            ))
        }
        _ => None,
    }
}

pub fn model_cards() -> Vec<Value> {
    let mut out = vec![];
    for (key, name, question, uses) in MODELS {
        let Some(raw) = trained_json(key) else {
            out.push(json!({"key": key, "name": name, "question": question, "trained": false, "used": false,
                            "score": "not trained", "uses": []}));
            continue;
        };
        let (score, used) = score_of(key, &raw).unwrap_or_else(|| ("no validation stored".into(), false));
        let empty = Value::Object(Map::new());
        let hist = raw.get("history").filter(|x| truthy(x)).unwrap_or(&empty);
        let note = match raw.get("use") {
            Some(u) if truthy(u) => py_str(u),
            _ => String::new(),
        };
        let get = |v: &Value, k: &str| v.get(k).cloned().unwrap_or(Value::Null);
        out.push(json!({"key": key, "name": name, "question": question, "trained": true, "used": used,
                        "trained_at": get(&raw, "trained_at"), "data_from": get(hist, "first_day"),
                        "data_to": get(hist, "last_day"), "days": get(hist, "days"), "score": score,
                        "uses": if used { uses.to_vec() } else { vec![] }, "note": note}));
    }
    out
}

// ---- what the models say now ------------------------------------------------------------------------------

fn event_at(e: &Event, cfg: &Settings) -> Dt {
    combine(e.day, e.at.unwrap_or(cfg.market_open), cfg)
}

fn important_ahead<'a>(events: &'a [Event], now: &Dt, until: &Dt, cfg: &Settings) -> Vec<&'a Event> {
    let mut out: Vec<&Event> = events
        .iter()
        .filter(|e| {
            let at = event_at(e, cfg);
            e.importance >= 3 && *now < at && at <= *until
        })
        .collect();
    out.sort_by_key(|e| (e.day, e.at.unwrap_or(cfg.market_open)));
    out
}

fn hhmm(t: NaiveTime) -> String {
    t.format("%H:%M").to_string()
}

/// `now.isoformat(timespec="minutes")`.
pub fn iso_minutes(now: &Dt) -> String {
    now.format("%Y-%m-%dT%H:%M%:z").to_string()
}

fn onum(x: Option<f64>) -> Value {
    x.map(fnum).unwrap_or(Value::Null)
}

/// Regime, volatility forecast, fall response and tonight's gap distribution, from the trained models. With
/// `calibrated` (Python default True) the gap and fall ranges are widened as the track record says. The
/// private keys `_gap_sample` and `_sigma` are kept, as in Python, for `position_insights`.
#[allow(clippy::too_many_arguments)]
pub fn market_now(
    bars: &[Bar],
    spot: f64,
    vix: f64,
    now: &Dt,
    events: &[Event],
    iv: Option<f64>,
    expiry: Option<NaiveDate>,
    cfg: &Settings,
    holidays: &Holidays,
    calibrated: bool,
) -> Value {
    let mut out = Map::new();
    out.insert("spot".into(), fnum(spot));
    out.insert("vix".into(), fnum(vix));
    out.insert("at".into(), json!(iso_minutes(now)));
    out.insert("bars".into(), json!(bars.len()));
    if bars.len() < 60 || !finite(spot) {
        out.insert("error".into(), json!("not enough daily history for the models"));
        return Value::Object(out);
    }
    let reg = match regime_view(bars) {
        Ok(r) => r,
        Err(err) => {
            out.insert("regime_error".into(), json!(err));
            None
        }
    };
    let regime = reg.as_ref().map(|r| r.regime).unwrap_or("calm");
    if let Some(r) = &reg {
        out.insert(
            "regime".into(),
            json!({"regime": regime, "probability": fnum(r.probability), "probabilities": probs_json(&r.probabilities),
                   "rules": r.rules, "day": r.day}),
        );
    }

    let days = match expiry {
        Some(h) => py_max(tau_years(now, h, cfg) * cfg.year_days, 0.25),
        None => 5.0,
    };
    let rep = forecast_report(bars, iv, days, "gjr_garch", None);
    let sessions = rep.sessions_to_expiry;
    let sigma = rep.to_expiry;
    let move_1sd = spot * sigma * (sessions as f64 / TRADING_DAYS_PER_YEAR).sqrt();
    let next_day = match rep.forecast(&rep.model) {
        Some(Ok((a, _))) => fnum(*a),
        _ => Value::Null,
    };
    out.insert(
        "volatility".into(),
        json!({"model": rep.model, "next_day": next_day, "to_expiry": fnum(sigma), "sessions": sessions,
               "expiry": expiry.map(date_iso), "move_1sd_points": fnum(move_1sd),
               "range_1sd": [fnum(spot - move_1sd), fnum(spot + move_1sd)], "realized_20": fnum(rep.realized[2].1),
               "iv": onum(iv), "gap": rep.gap.as_ref().map(|g| g.to_json())}),
    );

    let today = now.date_naive();
    let mv = session_move_pct(bars, spot, &date_iso(today));
    let table = fall_table_cached(bars, 250);
    if let (Some(table), true) = (&table, finite(mv)) {
        let resp = table.lookup(mv, Some(regime));
        let is_fall = resp.is_fall();
        let mut fall = Map::new();
        fall.insert("move_pct".into(), fnum(mv));
        fall.insert("is_fall".into(), json!(is_fall));
        fall.insert("text".into(), json!(resp.text(1)));
        fall.insert("vol_next_session".into(), if is_fall { fnum(resp.vol_median(1)) } else { Value::Null });
        fall.insert("vix_next_session".into(), if is_fall { fnum(resp.vix_median()) } else { Value::Null });
        fall.insert("band".into(), json!(resp.band));
        fall.insert("count".into(), json!(resp.count));
        if is_fall {
            let one = resp.vol_multiple.iter().find(|(k, _)| *k == 1).map(|(_, q)| q.clone()).unwrap_or_default();
            let mut band = [one.get("q10").copied(), one.get("q90").copied()];
            let s = if calibrated { scale("fall") } else { 1.0 };
            let mid = one.get("q50").copied();
            if s != 1.0 && band.iter().chain([&mid]).all(|x| matches!(x, Some(v) if *v > 0.0)) {
                let m = mid.expect("checked");
                band = band.map(|x| x.map(|x| (m.ln() + s * (x.ln() - m.ln())).exp()));
                fall.insert("range_scale".into(), fnum(s));
            }
            fall.insert("vol_band_1".into(), json!([onum(band[0]), onum(band[1])]));
            fall.insert(
                "vix_band".into(),
                json!([onum(resp.vix_change.get("q10").copied()), onum(resp.vix_change.get("q90").copied())]),
            );
        }
        out.insert("fall".into(), Value::Object(fall));
    } else if finite(mv) {
        out.insert(
            "fall".into(),
            json!({"move_pct": fnum(mv), "is_fall": false, "text": format!("move {}% (no fall table)", fmt_f(mv, 2, true, false))}),
        );
    }

    // Tonight's gap: the model's conditions as the carry decision reads them.
    let nxt = next_operating_day(today, holidays);
    let last = &bars[bars.len() - 1];
    let after_close = quant::util::day10(&last.day) == date_iso(today);
    let strength = if after_close { bar_strength(last) } else { 0.5 };
    let tonight = important_ahead(events, now, &session_bounds(nxt, cfg).0, cfg);
    let tonight_owned: Vec<Event> = tonight.iter().map(|e| (*e).clone()).collect();
    let cond = GapCond {
        regime: regime.to_string(),
        strength: strength_bin(strength).to_string(),
        event: gap_exposed_opens(&tonight_owned, &[today, nxt]).contains(&nxt),
        long_break: (nxt - today).num_days() > 1,
        cue: None,
    };
    let gm = gap_model_cached(bars, None);
    let (sample, basis) = gm.scaled_sample(if finite(vix) { Some(vix) } else { None }, calibrated, &cond, true);
    if !sample.is_empty() {
        let q = np_quantiles(&sample, &[0.05, 0.25, 0.5, 0.75, 0.95]);
        let share = |lim: f64| sample.iter().filter(|g| g.abs() >= lim).count() as f64 / sample.len() as f64;
        let mut qp = Map::new();
        for (k, v) in ["q05", "q25", "q50", "q75", "q95"].iter().zip(&q) {
            qp.insert((*k).into(), fnum(v * 100.0));
        }
        let events_tonight: Vec<String> = tonight
            .iter()
            .map(|e| format!("{} ({} {})", e.title, date_iso(e.day), e.at.map(hhmm).unwrap_or_default()))
            .collect();
        out.insert(
            "gap".into(),
            json!({"next_open": date_iso(nxt), "nights": sample.len(), "basis": basis,
                   "conditions": {"regime": cond.regime, "strength": cond.strength, "event": cond.event,
                                  "long_break": cond.long_break},
                   "range_scale": fnum(if calibrated { scale("gap") } else { 1.0 }),
                   "close_strength_known": after_close, "quantiles_pct": qp,
                   "beyond_half_pct": fnum(share(0.005)), "beyond_one_pct": fnum(share(0.01)),
                   "points_q05_q95": [fnum(spot * (q[0].exp() - 1.0)), fnum(spot * (q[4].exp() - 1.0))],
                   "events_tonight": events_tonight}),
        );
        out.insert("_gap_sample".into(), Value::Array(sample.iter().map(|x| fnum(*x)).collect()));
    }
    let ahead: Vec<Value> = important_ahead(events, now, &(*now + Duration::days(21)), cfg)
        .into_iter()
        .take(6)
        .map(|e| json!({"day": date_iso(e.day), "at": e.at.map(hhmm), "category": e.category, "title": e.title}))
        .collect();
    out.insert("events_ahead".into(), Value::Array(ahead));
    out.insert("_sigma".into(), fnum(sigma));
    Value::Object(out)
}

// ---- what they say about each SimLab position ---------------------------------------------------------------

/// One leg of a SimLab position (the fields the page reads).
#[derive(Clone, Debug, PartialEq)]
pub struct LabLeg {
    pub kind: Kind,
    pub strike: f64,
    pub expiry: NaiveDate,
    pub side: i64,
    pub units: i64,
    pub entry: f64,
    pub entry_iv: f64,
    /// "open" or closed
    pub status: String,
    pub exit_price: Option<f64>,
}

/// A SimLab position (the fields the page reads).
#[derive(Clone, Debug, PartialEq)]
pub struct LabPosition {
    pub trade_id: String,
    pub title: String,
    pub status: String,
    pub multiple: i64,
    pub sl_gd: f64,
    pub target_gd: f64,
    pub legs: Vec<LabLeg>,
}

/// What the page needs from the SimLab session.
pub trait LabView {
    /// the lab's own spot (NaN when it has none)
    fn sim_spot(&self) -> f64;
    fn positions(&self) -> Vec<LabPosition>;
    /// `lab._position_pnl(pos)`
    fn position_pnl(&self, pos: &LabPosition) -> f64;
}

fn leg_value(leg: &LabLeg, spot: f64, tau: f64, iv: f64, cfg: &Settings) -> f64 {
    if tau <= 0.0 {
        return intrinsic(leg.kind, spot, leg.strike);
    }
    black_76_value(spot, leg.strike, tau, py_max(iv, cfg.iv_floor), cfg.carry_rate, leg.kind)
}

fn position_pnl_at(pos: &LabPosition, spot: f64, now: &Dt, nights: f64, cfg: &Settings) -> f64 {
    let mut total = 0.0;
    for leg in &pos.legs {
        let qty = (leg.side * leg.units * pos.multiple) as f64;
        if leg.status != "open" {
            total += qty * (leg.exit_price.unwrap_or(leg.entry) - leg.entry);
            continue;
        }
        let tau = py_max(tau_years(now, leg.expiry, cfg) - nights / cfg.year_days, 0.0);
        let iv = if finite(leg.entry_iv) && leg.entry_iv > 0.0 { leg.entry_iv } else { 0.15 };
        total += qty * (leg_value(leg, spot, tau, iv, cfg) - leg.entry);
    }
    total
}

/// `np.busday_count(a, b)` with the default Monday-to-Friday week and no holidays.
pub fn busday_count(a: NaiveDate, b: NaiveDate) -> i64 {
    let (lo, hi, sign) = if a <= b { (a, b, 1) } else { (b, a, -1) };
    let mut n = 0;
    let mut d = lo;
    while d < hi {
        if !matches!(d.weekday(), Weekday::Sat | Weekday::Sun) {
            n += 1;
        }
        d += Duration::days(1);
    }
    sign * n
}

fn sign(x: f64) -> f64 {
    if x.is_nan() {
        f64::NAN
    } else if x > 0.0 {
        1.0
    } else if x < 0.0 {
        -1.0
    } else {
        0.0
    }
}

/// P and L at the nearest expiry of the open legs (later legs at their model value then) over a lognormal Nifty
/// with the forecast volatility: chance of a profit, breakevens.
fn expiry_odds(pos: &LabPosition, spot: f64, sigma: f64, now: &Dt, cfg: &Settings) -> Option<Value> {
    let legs: Vec<&LabLeg> = pos.legs.iter().filter(|l| l.status == "open").collect();
    if legs.is_empty() || !(finite(sigma) && sigma > 0.0) {
        return None;
    }
    let first = legs.iter().map(|l| l.expiry).min().expect("open legs");
    let sessions = (busday_count(now.date_naive(), first) + 1).max(1);
    let sd = sigma * (sessions as f64 / TRADING_DAYS_PER_YEAR).sqrt();
    let z = np_linspace(-4.0, 4.0, 161);
    let grid: Vec<f64> = z.iter().map(|z| spot * (sd * z - 0.5 * sd * sd).exp()).collect();
    let mut weight: Vec<f64> = z.iter().map(|z| (-0.5 * z * z).exp()).collect();
    let total = np_sum(&weight);
    for w in weight.iter_mut() {
        *w /= total;
    }
    let at = combine(first, cfg.market_close, cfg);
    let pnl: Vec<f64> = grid.iter().map(|s| position_pnl_at(pos, *s, &at, 0.0, cfg)).collect();
    let signs: Vec<f64> = pnl.iter().map(|x| sign(*x)).collect();
    let mut crossings = vec![];
    for i in 0..grid.len() - 1 {
        let differ = signs[i] != signs[i + 1];
        if differ && pnl[i + 1] != pnl[i] {
            crossings.push(grid[i] + (grid[i + 1] - grid[i]) * (-pnl[i]) / (pnl[i + 1] - pnl[i]));
        }
    }
    let wins: Vec<f64> = weight.iter().zip(&pnl).filter(|(_, p)| **p > 0.0).map(|(w, _)| *w).collect();
    let weighted: Vec<f64> = weight.iter().zip(&pnl).map(|(w, p)| w * p).collect();
    Some(json!({"expiry": date_iso(first), "sessions": sessions, "chance_profit": fnum(np_sum(&wins)),
                "expected_pnl": fnum(np_sum(&weighted)),
                "breakevens": crossings.iter().map(|c| fnum(py_round(*c, 0))).collect::<Vec<_>>(),
                "range_1sd": [fnum(spot * (-sd).exp()), fnum(spot * sd.exp())]}))
}

/// Per open SimLab position: overnight risk from the gap model, expiry odds from the volatility forecast, the
/// fall-response warning, the regime and the events before expiry. `market` is `market_now`'s output.
pub fn position_insights<L: LabView + ?Sized>(lab: &L, market: &Value, now: &Dt, cfg: &Settings) -> Vec<Value> {
    let spot = if finite(lab.sim_spot()) { lab.sim_spot() } else { market.f("spot").unwrap_or(f64::NAN) };
    let sample: Option<Vec<f64>> = market
        .get("_gap_sample")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|x| x.as_f64().unwrap_or(f64::NAN)).collect());
    let sigma = market.get("_sigma").and_then(Value::as_f64);
    let empty = Value::Object(Map::new());
    let fall = market.get("fall").filter(|x| truthy(x)).unwrap_or(&empty);
    let regime = market.get("regime").filter(|x| truthy(x)).and_then(|r| r.s("regime"));
    let rules = FallRules::default();
    let mut out = vec![];
    for pos in lab.positions() {
        if pos.status != "open" || !finite(spot) {
            continue;
        }
        let open_legs: Vec<&LabLeg> = pos.legs.iter().filter(|l| l.status == "open").collect();
        let credit = py_sum(open_legs.iter().map(|l| ((-l.side * l.units * pos.multiple) as f64) * l.entry));
        let seller = credit > 0.0;
        let pnl_now = lab.position_pnl(&pos);
        let mut item = Map::new();
        item.insert("trade_id".into(), json!(pos.trade_id));
        item.insert("title".into(), json!(pos.title));
        item.insert("pnl".into(), fnum(pnl_now));
        item.insert("sl_gd".into(), fnum(pos.sl_gd));
        item.insert("target_gd".into(), fnum(pos.target_gd));
        item.insert("side".into(), json!(if seller { "net seller" } else { "net buyer" }));
        let mut notes: Vec<String> = vec![];
        if let Some(sample) = sample.as_ref().filter(|s| !s.is_empty()) {
            let gap = &market["gap"];
            let nxt = dcore::clock::parse_date(gap.s("next_open").unwrap_or("")).unwrap_or_else(|| now.date_naive());
            let open_dt = session_bounds(nxt, cfg).0;
            let nights = py_max(total_seconds(open_dt - *now) / 86400.0, 0.0);
            let probs = np_linspace(0.01, 0.99, 41);
            let qs = np_quantiles(sample, &probs);
            let base = position_pnl_at(&pos, spot, now, 0.0, cfg);
            let pnls: Vec<f64> = qs.iter().map(|g| pnl_now + position_pnl_at(&pos, spot * g.exp(), now, nights, cfg) - base).collect();
            let mut sorted = pnls.clone();
            sorted.sort_by(|a, b| a.total_cmp(b));
            let worst = if pnls.iter().any(|x| x.is_nan()) { f64::NAN } else { sorted[0] };
            let below = pnls.iter().filter(|p| **p <= pos.sl_gd).count() as f64 / pnls.len() as f64;
            let nights_seen = gap.get("nights").cloned().unwrap_or(Value::Null);
            item.insert(
                "overnight".into(),
                json!({"next_open": date_iso(nxt), "pnl_q05": fnum(np_interp(0.05, &probs, &sorted)),
                       "pnl_median": fnum(np_median(&pnls)), "pnl_worst_1pct": fnum(worst),
                       "chance_below_sl": fnum(below), "basis": gap.get("basis").cloned().unwrap_or(Value::Null),
                       "nights": nights_seen}),
            );
            if below >= 0.05 {
                notes.push(format!(
                    "{}% chance the next open is already beyond the SL (from {} past nights like tonight)",
                    fmt_f(below * 100.0, 0, false, false),
                    py_str(&nights_seen)
                ));
            }
        }
        let odds = match sigma {
            Some(s) if s != 0.0 => expiry_odds(&pos, spot, s, now, cfg),
            _ => None,
        };
        if let Some(o) = odds {
            item.insert("expiry_odds".into(), o);
        }
        if fall.get("is_fall").map(truthy).unwrap_or(false) && seller {
            let mult = fall.get("vol_next_session").and_then(Value::as_f64).unwrap_or(f64::NAN);
            if finite(mult) && mult >= rules.exit_multiple {
                notes.push(format!(
                    "Fall response: after such a fall the next session's volatility is usually x{}: the exit manager's rule would exit a selling position",
                    fmt_f(mult, 2, false, false)
                ));
            } else if finite(mult) && mult >= rules.tighten_multiple {
                notes.push(format!(
                    "Fall response: next session's volatility usually x{}: the exit manager's rule would tighten the SL",
                    fmt_f(mult, 2, false, false)
                ));
            }
        }
        if regime == Some("stressed") && seller {
            notes.push("Regime is stressed: selling risk is higher than usual".into());
        }
        let mut before_expiry = None;
        if !open_legs.is_empty() {
            let first = open_legs.iter().map(|l| l.expiry).min().expect("open legs");
            let until = session_bounds(first, cfg).1;
            let ahead: Vec<Value> = market
                .get("events_ahead")
                .and_then(Value::as_array)
                .map(|a| a.as_slice())
                .unwrap_or(&[])
                .iter()
                .filter(|e| {
                    let day = dcore::clock::parse_date(e.s("day").unwrap_or("")).unwrap_or(first);
                    let at = e.s("at").and_then(|t| NaiveTime::parse_from_str(t, "%H:%M").ok()).unwrap_or(cfg.market_open);
                    combine(day, at, cfg) <= until
                })
                .cloned()
                .collect();
            if !ahead.is_empty() {
                notes.push(format!(
                    "Before expiry: {} on {}{}",
                    ahead[0].s("title").unwrap_or(""),
                    ahead[0].s("day").unwrap_or(""),
                    if ahead.len() > 1 { format!(" and {} more", ahead.len() - 1) } else { String::new() }
                ));
                before_expiry = Some(ahead);
            }
        }
        // Python inserts "notes" with the item and "events_before_expiry" after "expiry_odds".
        let mut ordered = Map::new();
        for (k, v) in item {
            ordered.insert(k.clone(), v);
            if k == "side" {
                ordered.insert("notes".into(), Value::Null);
            }
        }
        if let Some(a) = before_expiry {
            ordered.insert("events_before_expiry".into(), Value::Array(a));
        }
        ordered.insert("notes".into(), json!(notes));
        out.push(Value::Object(ordered));
    }
    out
}

// ---- where each part of the desk runs and keeps its state -----------------------------------------------------

/// `guard_status` is `guard_info.get("status")` (Python default "not running").
pub fn runtime_map(guard_status: Option<&str>) -> Vec<Value> {
    let g = guard_status.unwrap_or("not running");
    vec![
        json!({"part": "Desk (web server)", "runs": "process optionselling-desk",
               "keeps": "memory, saved to desk.session.pickle every few seconds and at stop",
               "what": "pages, SimLab positions and GTTs, paper trades, the market clock"}),
        json!({"part": "Exit guard", "runs": "process optionselling-exits (its own)",
               "keeps": "SQLite: exit_book, exit_events, process_heartbeats; highest P and L per position in memory",
               "what": format!("SL and target exits of live SimLab positions every 15 s \u{2014} now: {g}")}),
        json!({"part": "Trained models", "runs": "inside the desk process, loaded once and cached in memory",
               "keeps": "files optionselling/trained/*.json (read-only, shipped with the code)",
               "what": "volatility, regime, fall, gap (premium and move trained but not used)"}),
        json!({"part": "Daily history, events, US closes", "runs": "desk",
               "keeps": "SQLite tables daily_bars, events, global_cues (seeded from trained/*.csv at start)",
               "what": "what the models read"}),
        json!({"part": "Track record", "runs": "desk: saves after each close; the past-year replay runs once in a low-priority background thread (again only after a retrain)",
               "keeps": "SQLite model_forecasts (what the models said); scores worked out from daily_bars when asked",
               "what": "did the gap, volatility, regime and fall models get it right"}),
        json!({"part": "Paper trades and journal", "runs": "desk", "keeps": "SQLite sim_trades, sim_journal",
               "what": "every trade and change, kept for good"}),
        json!({"part": "Broker token and secrets", "runs": "\u{2014}",
               "keeps": "private files in ~/.config/optionselling (never in git or the database)",
               "what": "read by the desk and the exit guard"}),
    ]
}
