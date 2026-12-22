//! Fills the prediction log from what the desk already saves, and scores it. One index a run; the desk's database
//! is only read.
//!
//! | model                            | where its predictions are                | scored against                       |
//! |----------------------------------|------------------------------------------|--------------------------------------|
//! | volatility, regime, fall, gap    | `model_forecasts` (saved at each close)  | the daily bars                       |
//! | opening                          | `opening_predictions`, one a contract    | the contract's first price           |
//! | chart                            | worked out here from the daily bars      | the daily bars of the next 5 days    |
//! | chart (its word on trades)       | `live_advice`                            | the trade's result                   |
//! | intraday, btst, btst_v2, multiday| `live_candidates` (every signal, taken or not) and `live_trades` | the signal followed to its stop, target or time on the index's minutes and the recorded chain; the trade's own result |
//! | ranker                           | `algo_credit`, its six trades a day      | each trade's result at its stop, target or expiry, valued by the desk at each close |

use std::collections::BTreeMap;

use chrono::NaiveDate;
use dcore::charges::{DEFAULT_CHARGES, DEFAULT_SLIPPAGE};
use dcore::clock::{date_iso, dt_iso_seconds, from_timestamp, next_operating_day, parse_date, session_bounds, tau_years, Dt};
use dcore::config::Settings;
use dcore::model::Kind;
use dcore::Holidays;
use decide::track_record;
use opening::chart_live::{self, ChartModel, DayBar, NQ, PROB0, PROBS, QUANTS};
use quant::pricing::{black_76_value, solve_iv};
use quant::util::Bar;
use rusqlite::{params, Connection};
use serde_json::{json, Value};

use crate::db::has_table;
use crate::predlog::{self, days_text, log, lose, open_ones, save_work, score, Is, Open, Prediction};
use crate::{fin, median, rnd, text, Res};

/// A signal or a contract still without a price this many days after it was due is given up.
pub const GIVE_UP_DAYS: i64 = 6;
/// Days of history the chart model's simple rule is taken from, and the fewest.
const BASE_DAYS: usize = 500;
const BASE_MIN: usize = 60;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub logged: usize,
    pub scored: usize,
    pub lost: usize,
}

impl Tally {
    pub fn add(&mut self, o: Tally) {
        self.logged += o.logged;
        self.scored += o.scored;
        self.lost += o.lost;
    }
}

/// What one harvest works from.
pub struct Desk<'a> {
    pub conn: &'a Connection,
    pub cfg: &'a Settings,
    /// `NIFTY`, `BANKNIFTY`, ...: the underlying's F&O symbol, the log's `instrument`
    pub instrument: &'a str,
    pub now: Dt,
    pub holidays: Holidays,
    /// daily bars, oldest first, finished days only
    pub bars: Vec<Bar>,
}

impl<'a> Desk<'a> {
    pub fn read(conn: &'a Connection, cfg: &'a Settings, instrument: &'a str, now: Dt) -> Res<Desk<'a>> {
        let today = now.date_naive();
        let x = |r: &rusqlite::Row, i: usize| -> rusqlite::Result<Option<f64>> { r.get(i) };
        // today's bar is final once the desk's evening capture is done
        let done = now >= session_bounds(today, cfg).1 + chrono::Duration::minutes(cfg.eod_capture_delay_minutes);
        let last = date_iso(if done { today } else { today - chrono::Duration::days(1) });
        let mut bars: Vec<Bar> = vec![];
        if has_table(conn, "daily_bars") {
            let mut st = conn
                .prepare("SELECT day, open, high, low, close, vix_close, source FROM daily_bars WHERE day <= ? AND close > 0 ORDER BY day")
                .map_err(text)?;
            let rows = st
                .query_map([&last], |r| {
                    let n = |i| x(r, i).map(|v| v.unwrap_or(f64::NAN));
                    Ok(Bar {
                        day: r.get(0)?,
                        open: n(1)?,
                        high: n(2)?,
                        low: n(3)?,
                        close: n(4)?,
                        vix_close: x(r, 5)?,
                        source: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
                    })
                })
                .map_err(text)?;
            bars = rows.collect::<rusqlite::Result<_>>().map_err(text)?;
        }
        let mut holidays = Holidays::new();
        if has_table(conn, "events") {
            let mut st = conn.prepare("SELECT day FROM events WHERE category = 'holiday'").map_err(text)?;
            let days = st.query_map([], |r| r.get::<_, String>(0)).map_err(text)?;
            holidays.extend(days.flatten().filter_map(|d| parse_date(&d)));
        }
        Ok(Desk { conn, cfg, instrument, now, holidays, bars })
    }
    fn at(&self) -> String {
        dt_iso_seconds(&self.now)
    }
    fn new(&self, day: &str, model: &str, target: &str, is: Is, value: f64) -> Prediction {
        Prediction::new(day, model, self.instrument, target, is, value)
    }
}

fn f(v: &Value, k: &str) -> f64 {
    v.get(k).and_then(Value::as_f64).unwrap_or(f64::NAN)
}

/// Runs everything for one index; a part that fails is reported and does not stop the others.
pub fn all(d: &Desk, logdb: &mut Connection, chart: Option<&ChartModel>, chart_replay: usize) -> (Tally, Vec<String>) {
    let mut t = Tally::default();
    let mut why = vec![];
    let mut part = |name: &str, r: Res<Tally>| match r {
        Ok(x) => t.add(x),
        Err(e) => why.push(format!("{name}: {e}")),
    };
    // one transaction a part: thousands of rows on a slow disk
    let mut run = |job: &dyn Fn(&Connection) -> Res<Tally>| -> Res<Tally> {
        let tx = logdb.transaction().map_err(text)?;
        let got = job(&tx)?;
        tx.commit().map_err(text)?;
        Ok(got)
    };
    part("daily models", run(&|c| daily_models(d, c)));
    part("opening", run(&|c| opening_model(d, c)));
    if let Some(m) = chart {
        part("chart", run(&|c| chart_model(d, c, m, chart_replay)));
    }
    part("chart filter", run(&|c| filter(d, c)));
    part("trades", run(&|c| trades(d, c)));
    part("signals", run(&|c| signals(d, c)));
    part("ranker", run(&|c| credit(d, c)));
    part("moves", run(&|c| index_moves(d, c)));
    (t, why)
}

// ---- volatility, regime, fall, gap ----------------------------------------------------------------------------------

/// "gap:2026-06-01;..." -> the model's own training time.
fn version_of(models: &str, model: &str) -> String {
    models.split(';').find_map(|p| p.strip_prefix(&format!("{model}:"))).unwrap_or("").to_string()
}

pub fn daily_models(d: &Desk, c: &Connection) -> Res<Tally> {
    let mut t = Tally::default();
    if !has_table(d.conn, "model_forecasts") {
        return Ok(t);
    }
    let rows = track_record::load(d.conn).map_err(text)?;
    // what "usually happens" for the gap chances: the past 500 nights before each forecast
    let gaps: Vec<f64> = d.bars.windows(2).map(|w| (w[1].open / w[0].close).ln() * 100.0).collect();
    let index: BTreeMap<&str, usize> = d.bars.iter().enumerate().map(|(i, b)| (b.day.as_str(), i)).collect();
    let usual = |day: &str, size: f64| -> f64 {
        let Some(&i) = index.get(day) else { return f64::NAN };
        let past: Vec<f64> = gaps[i.saturating_sub(BASE_DAYS)..i.min(gaps.len())].iter().copied().filter(|x| x.is_finite()).collect();
        if past.len() < BASE_MIN { f64::NAN } else { past.iter().filter(|g| g.abs() >= size).count() as f64 / past.len() as f64 }
    };
    for r in &rows {
        let (day, p) = (r["day"].as_str().unwrap_or(""), &r["payload"]);
        let live = r["source"] == "live";
        let models = r["models"].as_str().unwrap_or("");
        let vix = f(p, "vix");
        let mut put = |mut x: Prediction, model: &str| -> Res<()> {
            x.version = version_of(models, model);
            x.made_at = r["made_at"].as_str().unwrap_or(day).to_string();
            x.live = live;
            // a replayed day and the forecast made on it are two predictions
            x.reference = if live { day.to_string() } else { format!("{day} replay") };
            t.logged += log(c, &x)? as usize;
            Ok(())
        };
        if let Some(v) = p.get("volatility").filter(|v| f(v, "sigma") > 0.0) {
            let k = (f(v, "sessions").max(1.0)) as i64;
            let mut x = d.new(day, "volatility", "vol_to_expiry", Is::Number, f(v, "sigma") * 100.0);
            (x.sessions, x.unit, x.baseline) = (Some(k), "% a year".into(), f(v, "realized_20") * 100.0);
            x.horizon = days_text(k as usize);
            x.extra = json!({"next_day": v["next_day"], "vix": fin(vix), "model": v["model"]});
            put(x, "volatility")?;
        }
        if let Some(g) = p.get("regime").filter(|g| g["regime"].is_string()) {
            let mut x = d.new(day, "regime", "regime", Is::Class, f(g, "probability"));
            (x.label, x.confidence) = (g["regime"].as_str().map(str::to_string), f(g, "probability"));
            (x.sessions, x.horizon) = (Some(1), days_text(1));
            put(x, "regime")?;
        }
        if let Some(g) = p.get("gap").filter(|g| f(&g["q"], "q50").is_finite()) {
            let q = &g["q"];
            let mut x = d.new(day, "gap", "gap_pct", Is::Number, f(q, "q50"));
            (x.lo, x.hi, x.band, x.baseline) = (f(q, "q05"), f(q, "q95"), 0.9, 0.0);
            (x.unit, x.horizon, x.sessions) = ("%".into(), "the next open".into(), Some(1));
            x.extra = json!({"q25": q["q25"], "q75": q["q75"], "nights": g["nights"], "vix": fin(vix)});
            put(x, "gap")?;
            for (target, key, level) in [("gap_half_chance", "beyond_half", 0.5), ("gap_one_chance", "beyond_one", 1.0)] {
                let v = f(g, key);
                if !v.is_finite() {
                    continue;
                }
                let mut x = d.new(day, "gap", target, Is::Chance, v.clamp(0.0, 1.0));
                (x.level, x.horizon, x.sessions, x.baseline) = (level, "the next open".into(), Some(1), usual(day, level));
                put(x, "gap")?;
            }
        }
        if let Some(q) = p.get("fall").filter(|q| q.is_object()) {
            let pair = |k: &str| (q[k][0].as_f64().unwrap_or(f64::NAN), q[k][1].as_f64().unwrap_or(f64::NAN));
            for (target, mid, band, unit, base) in [("fall_vol", "vol_median", "vol_band", "times", 1.0), ("fall_vix", "vix_median", "vix_band", "points", 0.0)] {
                if !f(q, mid).is_finite() {
                    continue;
                }
                let mut x = d.new(day, "fall", target, Is::Number, f(q, mid));
                (x.lo, x.hi) = pair(band);
                (x.band, x.unit, x.baseline) = (0.8, unit.into(), base);
                (x.horizon, x.sessions) = (days_text(1), Some(1));
                x.extra = json!({"move_pct": q["move_pct"], "size": q["band"], "vix": fin(vix)});
                put(x, "fall")?;
            }
        }
    }
    // the outcomes, exactly as the desk's track record works them out
    let open = open_ones(c, "instrument = ? AND model IN ('volatility','regime','gap','fall')", &[&d.instrument])?;
    if open.is_empty() {
        return Ok(t);
    }
    let days: std::collections::HashSet<&str> = open.iter().map(|o| o.day.as_str()).collect();
    let mine: Vec<Value> = rows.into_iter().filter(|r| days.contains(r["day"].as_str().unwrap_or(""))).collect();
    let mut outcome: BTreeMap<(String, bool), Value> = BTreeMap::new();
    for s in track_record::score_rows(&mine, &d.bars) {
        outcome.insert((s["day"].as_str().unwrap_or("").to_string(), s["source"] == "live"), s);
    }
    for o in &open {
        let Some(s) = outcome.get(&(o.day.clone(), !o.reference.ends_with("replay"))) else { continue };
        let i = index.get(o.day.as_str()).copied().unwrap_or(usize::MAX - 1);
        let actual = match o.target.as_str() {
            "vol_to_expiry" => f(&s["volatility"], "realized") * 100.0,
            "regime" => d.bars.get(i + 1).map(|b| ((b.close / d.bars[i].close).ln() * 100.0).abs()).unwrap_or(f64::NAN),
            "gap_pct" => f(&s["gap"], "actual"),
            "gap_half_chance" | "gap_one_chance" => {
                let g = f(&s["gap"], "actual");
                if g.is_finite() { (g.abs() >= o.level) as i64 as f64 } else { f64::NAN }
            }
            "fall_vol" => f(&s["fall"], "actual"),
            "fall_vix" => f(&s["fall"], "vix_actual"),
            _ => f64::NAN,
        };
        if actual.is_finite() {
            score(c, o, actual, None, &d.at())?;
            t.scored += 1;
        } else if i.saturating_add(10) < d.bars.len() && o.target != "vol_to_expiry" {
            lose(c, o.id, "the next day's prices or VIX are missing", &d.at())?;
            t.lost += 1;
        }
    }
    Ok(t)
}

// ---- the opening model ---------------------------------------------------------------------------------------------

pub fn opening_model(d: &Desk, c: &Connection) -> Res<Tally> {
    let mut t = Tally::default();
    if !has_table(d.conn, "opening_predictions") || !has_table(d.conn, "opening_batches") {
        return Ok(t);
    }
    let last: i64 = c
        .query_row("SELECT COALESCE(MAX(CAST(json_extract(extra, '$.run') AS INTEGER)), 0) FROM predictions WHERE model = 'opening' AND instrument = ?", [d.instrument], |r| r.get(0))
        .map_err(text)?;
    let mut st = d
        .conn
        .prepare(&format!(
            "SELECT r.run_id, r.made_at, r.open_time, r.model_version, r.expiry, b.source, p.contract, p.point, p.p10, p.p90, p.prev_close, \
             p.iv, p.base_delta FROM opening_predictions p JOIN opening_runs r ON r.run_id = p.run_id \
             LEFT JOIN opening_batches b ON b.batch_id = r.batch_id WHERE r.run_id > ? AND NOT COALESCE({}, 0) ORDER BY r.run_id, p.contract",
            opening::opening_auto::REPLACED
        ))
        .map_err(text)?;
    let mut rows = st.query([last]).map_err(text)?;
    while let Some(r) = rows.next().map_err(text)? {
        let s = |i: usize| -> String { r.get::<_, Option<String>>(i).ok().flatten().unwrap_or_default() };
        let x = |i: usize| -> f64 { r.get::<_, Option<f64>>(i).ok().flatten().unwrap_or(f64::NAN) };
        let run: i64 = r.get(0).map_err(text)?;
        let (open, value) = (s(2), x(7));
        if open.len() < 10 || !value.is_finite() {
            continue;
        }
        let mut p = d.new(&open[..10], "opening", "open_price", Is::Number, value);
        (p.made_at, p.version, p.label) = (s(1), s(3), Some(s(5)).filter(|x| !x.is_empty()));
        p.live = s(1).get(..16) <= open.get(..16);
        p.reference = format!("{} {} run {run}", s(4), s(6));
        (p.lo, p.hi, p.band, p.baseline) = (x(8), x(9), 0.8, x(10));
        (p.unit, p.horizon, p.due) = ("Rs".into(), "the open".into(), Some(open[..10].to_string()));
        p.extra = json!({"run": run, "contract": s(6), "expiry": s(4), "iv": fin(x(11)), "delta_rule": fin(x(12))});
        t.logged += log(c, &p)? as usize;
    }
    let mut actual = d.conn.prepare("SELECT actual, actual_source FROM opening_predictions WHERE run_id = ? AND contract = ?").map_err(text)?;
    for o in open_ones(c, "model = 'opening' AND instrument = ?", &[&d.instrument])? {
        let (run, contract) = (o.extra["run"].as_i64().unwrap_or(-1), o.extra["contract"].as_str().unwrap_or(""));
        let got: Option<(Option<f64>, Option<String>)> = actual.query_row(params![run, contract], |r| Ok((r.get(0)?, r.get(1)?))).ok();
        if let Some((Some(a), src)) = got {
            if a > 0.0 {
                score(c, &o, a, src.as_deref(), &d.at())?;
                t.scored += 1;
                continue;
            }
        }
        if o.day < date_iso(d.now.date_naive() - chrono::Duration::days(GIVE_UP_DAYS)) {
            lose(c, o.id, "no first price was recorded", &d.at())?;
            t.lost += 1;
        }
    }
    Ok(t)
}

// ---- the chart model -----------------------------------------------------------------------------------------------

const CHART_NUMBERS: [&str; 8] = ["ret1_pct", "dn5_pct", "up5_pct", "gap_pct", "lo1_pct", "hi1_pct", "lo5_pct", "hi5_pct"];
const HORIZON: usize = 5;

/// What the chart model's 15 outputs became after bar `t`, in its own units (the day's sigma), NaN while unknown.
/// The definitions are those it was trained with (chart_model.py `market_frame` and `trade_paths`).
pub fn chart_outcomes(bars: &[Bar], sig: f64, t: usize) -> [f64; 15] {
    let mut out = [f64::NAN; 15];
    if t + 1 >= bars.len() || !(sig > 0.0) {
        return out;
    }
    let base = bars[t].close.ln();
    let ok = |x: f64| x.is_finite() && x > 0.0;
    let m = |x: f64| if ok(x) { (x.ln() - base) / sig } else { f64::NAN };
    let n = &bars[t + 1];
    out[0] = m(n.close);
    out[3] = m(n.open);
    if ok(n.high) && ok(n.low) {
        (out[4], out[5]) = (m(n.low), m(n.high));
    }
    out[8] = (out[0].abs() > 2.0) as i64 as f64;
    if t + HORIZON >= bars.len() {
        return out;
    }
    let next = &bars[t + 1..=t + HORIZON];
    let c: Vec<f64> = next.iter().map(|b| m(b.close)).collect();
    out[1] = c.iter().copied().fold(f64::INFINITY, f64::min);
    out[2] = c.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if !next.iter().all(|b| ok(b.high) && ok(b.low)) {
        return out;
    }
    out[6] = next.iter().map(|b| m(b.low)).fold(f64::INFINITY, f64::min);
    out[7] = next.iter().map(|b| m(b.high)).fold(f64::NEG_INFINITY, f64::max);
    if !next.iter().all(|b| ok(b.open)) {
        return out;
    }
    for (at, side) in [(9, 1.0), (12, -1.0)] {
        // the standard trade: stop 1 and target 2 sigmas away, out at the fifth close; a gap through the stop
        // costs what it costs
        let (mut r, mut stop, mut target) = (side * c[HORIZON - 1], 0.0, 0.0);
        for b in next {
            let (o, best, worst) = (side * m(b.open), side * m(if side > 0.0 { b.high } else { b.low }), side * m(if side > 0.0 { b.low } else { b.high }));
            if o <= -1.0 {
                (r, stop) = (o, 1.0);
            } else if o >= 2.0 {
                (r, target) = (o, 1.0);
            } else if worst <= -1.0 {
                (r, stop) = (-1.0, 1.0);
            } else if best >= 2.0 {
                (r, target) = (2.0, 1.0);
            } else {
                continue;
            }
            break;
        }
        (out[at], out[at + 1], out[at + 2]) = (stop, target, (r < -2.0) as i64 as f64);
    }
    out
}

/// Logs the chart model's prediction at the last close, and over the past `replay` closes that have none.
pub fn chart_model(d: &Desk, c: &Connection, m: &ChartModel, replay: usize) -> Res<Tally> {
    let mut t = Tally::default();
    let n = d.bars.len();
    if n < chart_live::SEQ_LEN + 21 {
        return Ok(t);
    }
    let close: Vec<f64> = d.bars.iter().map(|b| b.close).collect();
    let sig = chart_live::sigma(&close, 20);
    let version = m.meta.get("made_from").and_then(Value::as_str).unwrap_or("").to_string();
    let outcomes: Vec<[f64; 15]> = (0..n).map(|i| chart_outcomes(&d.bars, sig[i], i)).collect();
    let days: Vec<Option<DayBar>> = d
        .bars
        .iter()
        .map(|b| Some(DayBar { day: parse_date(&b.day)?, open: b.open, high: b.high, low: b.low, close: b.close, vix: b.vix_close }))
        .collect();
    let have: std::collections::HashSet<String> = {
        let mut st = c.prepare("SELECT DISTINCT day FROM predictions WHERE model = 'chart' AND target = 'ret1_pct' AND instrument = ? AND version = ?").map_err(text)?;
        let v = st.query_map([d.instrument, &version], |r| r.get(0)).map_err(text)?.collect::<rusqlite::Result<_>>().map_err(text)?;
        v
    };
    for i in n.saturating_sub(replay + 1).max(chart_live::SEQ_LEN + 21)..n {
        if have.contains(&d.bars[i].day) {
            continue;
        }
        // the network reads 252 days at most of its longest window; twice that settles the averages
        let Some(window) = days[i.saturating_sub(600)..=i].iter().cloned().collect::<Option<Vec<DayBar>>>() else { continue };
        let day = window[window.len() - 1].day;
        let next = days.get(i + 1).cloned().flatten().map(|b| b.day).unwrap_or_else(|| next_operating_day(day, &d.holidays));
        let Some((out, inputs)) = chart_live::predict_bars(m, &window, next) else { continue };
        // made before the next session opens, it is a real prediction; otherwise a look back
        let live = i + 1 == n && d.now < session_bounds(next, d.cfg).0;
        let pct = sig[i] * 100.0;
        // the simple rule: the middle outcome of the past, in the day's own volatility
        let usual = |k: usize, chance: bool| -> f64 {
            let hi = i.saturating_sub(HORIZON) + 1;
            let mut v: Vec<f64> = outcomes[hi.saturating_sub(BASE_DAYS)..hi].iter().map(|o| o[k]).filter(|x| x.is_finite()).collect();
            if v.len() < BASE_MIN {
                f64::NAN
            } else if chance {
                v.iter().sum::<f64>() / v.len() as f64
            } else {
                median(&mut v)
            }
        };
        let mut put = |mut x: Prediction, k: usize| -> Res<()> {
            let far = !matches!(k, 0 | 3 | 4 | 5 | 8);
            x.sessions = Some(if far { HORIZON as i64 } else { 1 });
            x.horizon = if k == 3 { "the next open".into() } else { days_text(if far { HORIZON } else { 1 }) };
            x.made_at = dt_iso_seconds(&d.now);
            (x.live, x.version) = (live, version.clone());
            t.logged += log(c, &x)? as usize;
            Ok(())
        };
        for (k, target) in CHART_NUMBERS.iter().enumerate() {
            debug_assert_eq!(QUANTS.len(), CHART_NUMBERS.len());
            let mut x = d.new(&d.bars[i].day, "chart", target, Is::Number, out[k * NQ + 1] * pct);
            (x.lo, x.hi, x.band, x.unit) = (out[k * NQ] * pct, out[k * NQ + 2] * pct, 0.9, "%".into());
            x.baseline = usual(k, false) * pct;
            // enough to rescore or refit it: its inputs once a day, its sigma on every row
            x.extra = if k == 0 { json!({"sigma_pct": rnd(pct, 5), "inputs": inputs.iter().map(|v| fin(rnd(*v, 5))).collect::<Vec<_>>()}) } else { json!({"sigma_pct": rnd(pct, 5)}) };
            put(x, k)?;
        }
        for (j, name) in PROBS.iter().enumerate() {
            let mut x = d.new(&d.bars[i].day, "chart", &format!("{name}_chance"), Is::Chance, out[PROB0 + j].clamp(0.0, 1.0));
            x.baseline = usual(8 + j, true);
            put(x, 8 + j)?;
        }
    }
    let index: BTreeMap<&str, usize> = d.bars.iter().enumerate().map(|(i, b)| (b.day.as_str(), i)).collect();
    for o in open_ones(c, "model = 'chart' AND target != 'filter' AND instrument = ?", &[&d.instrument])? {
        let Some(&i) = index.get(o.day.as_str()) else { continue };
        let number = CHART_NUMBERS.iter().position(|x| *x == o.target);
        let k = number.or_else(|| PROBS.iter().position(|p| o.target == format!("{p}_chance")).map(|j| 8 + j));
        let Some(k) = k else { continue };
        let a = if number.is_some() { outcomes[i][k] * sig[i] * 100.0 } else { outcomes[i][k] };
        if a.is_finite() {
            score(c, &o, a, None, &d.at())?;
            t.scored += 1;
        } else if i + HORIZON + 3 < n {
            lose(c, o.id, "a day's open, high or low is missing", &d.at())?;
            t.lost += 1;
        }
    }
    Ok(t)
}

// ---- the trades the books took, and the chart filter's word on them ----------------------------------------------------

/// The trade models' names in the log.
pub fn model_of(piece: &str) -> &str {
    if piece == "btst2" { "btst_v2" } else { piece }
}

fn day_of(ts: i64, cfg: &Settings) -> String {
    date_iso(from_timestamp(ts as f64, cfg).date_naive())
}

fn when(ts: i64, cfg: &Settings) -> String {
    dt_iso_seconds(&from_timestamp(ts as f64, cfg))
}

fn next_id(c: &Connection, d: &Desk, target: &str) -> Res<i64> {
    c.query_row(
        "SELECT COALESCE(MAX(CAST(json_extract(extra, '$.id') AS INTEGER)), 0) FROM predictions WHERE target = ? AND instrument = ?",
        params![target, d.instrument],
        |r| r.get(0),
    )
    .map_err(text)
}

pub fn trades(d: &Desk, c: &Connection) -> Res<Tally> {
    let mut t = Tally::default();
    if !has_table(d.conn, "live_trades") {
        return Ok(t);
    }
    let last = next_id(c, d, "trade_r")?;
    let mut st = d
        .conn
        .prepare("SELECT id, sim, piece, style, side, name, signal, entry_ts, pred, lots, spot_in, vix_in FROM live_trades WHERE id > ? AND sim NOT LIKE '%~plain' ORDER BY id")
        .map_err(text)?;
    let mut rows = st.query([last]).map_err(text)?;
    while let Some(r) = rows.next().map_err(text)? {
        let s = |i: usize| -> String { r.get::<_, Option<String>>(i).ok().flatten().unwrap_or_default() };
        let x = |i: usize| -> f64 { r.get::<_, Option<f64>>(i).ok().flatten().unwrap_or(f64::NAN) };
        let id: i64 = r.get(0).map_err(text)?;
        let ts: i64 = r.get::<_, Option<i64>>(7).map_err(text)?.unwrap_or(0);
        if !x(8).is_finite() || ts == 0 {
            continue;
        }
        let mut p = d.new(&day_of(ts, d.cfg), model_of(&s(2)), "trade_r", Is::Number, x(8));
        (p.made_at, p.reference, p.label) = (when(ts, d.cfg), format!("trade {id}"), Some(s(5)));
        (p.unit, p.horizon, p.baseline) = ("R".into(), "the trade".into(), 0.0);
        p.extra = json!({"id": id, "book": s(1), "signal": s(6), "side": r.get::<_, Option<i64>>(4).ok().flatten(), "style": s(3),
                         "lots": r.get::<_, Option<i64>>(9).ok().flatten(), "spot": fin(x(10)), "vix": fin(x(11))});
        t.logged += log(c, &p)? as usize;
    }
    let mut done = d.conn.prepare("SELECT r, reason FROM live_trades WHERE id = ? AND status = 'closed'").map_err(text)?;
    for o in open_ones(c, "target = 'trade_r' AND instrument = ?", &[&d.instrument])? {
        let got: Option<(Option<f64>, Option<String>)> = done.query_row([o.extra["id"].as_i64().unwrap_or(-1)], |r| Ok((r.get(0)?, r.get(1)?))).ok();
        match got {
            Some((Some(r), why)) => {
                score(c, &o, r, why.as_deref(), &d.at())?;
                t.scored += 1;
            }
            Some((None, _)) => {
                lose(c, o.id, "the trade closed with no result in R", &d.at())?;
                t.lost += 1;
            }
            None => {}
        }
    }
    Ok(t)
}

/// What the strategy ranker expected of each of its six credit trades, against what the desk's shadow book made of it.
/// Both are in percent of the capital the trade ties up. The desk keeps those trades itself; nothing is placed.
pub fn credit(d: &Desk, c: &Connection) -> Res<Tally> {
    let mut t = Tally::default();
    if !has_table(d.conn, "algo_credit") {
        return Ok(t);
    }
    let last = next_id(c, d, "credit_pct")?.max(next_id(c, d, "credit_pick_pct")?);
    let trained = crate::models::trained_day("ranker", d.instrument).unwrap_or_default();
    let mut st = d
        .conn
        .prepare("SELECT id, day, key, pick, expected, expiry FROM algo_credit WHERE id > ? AND expected IS NOT NULL AND capital > 0 ORDER BY id")
        .map_err(text)?;
    let mut rows = st.query([last]).map_err(text)?;
    while let Some(r) = rows.next().map_err(text)? {
        let (id, day, key): (i64, String, String) = (r.get(0).map_err(text)?, r.get(1).map_err(text)?, r.get(2).map_err(text)?);
        let pick = r.get::<_, i64>(3).map_err(text)? != 0;
        let mut p = d.new(&day, "ranker", if pick { "credit_pick_pct" } else { "credit_pct" }, Is::Number, 100.0 * r.get::<_, f64>(4).map_err(text)?);
        // trades from before the model was last trained were another version's
        p.version = if day >= trained { trained.clone() } else { format!("before {trained}") };
        (p.reference, p.label, p.unit) = (format!("{key} {day}"), Some(key), "%".into());
        (p.horizon, p.due) = ("to its stop, target or expiry".into(), Some(r.get(5).map_err(text)?));
        p.extra = json!({"id": id});
        t.logged += log(c, &p)? as usize;
    }
    let mut done = d.conn.prepare("SELECT 100.0 * pnl / capital, reason FROM algo_credit WHERE id = ? AND status = 'closed'").map_err(text)?;
    for o in open_ones(c, "target IN ('credit_pct', 'credit_pick_pct') AND instrument = ?", &[&d.instrument])? {
        let got: Option<(Option<f64>, Option<String>)> = done.query_row([o.extra["id"].as_i64().unwrap_or(-1)], |r| Ok((r.get(0)?, r.get(1)?))).ok();
        if let Some((Some(pct), why)) = got {
            score(c, &o, pct, why.as_deref(), &d.at())?;
            t.scored += 1;
        }
    }
    Ok(t)
}

pub fn filter(d: &Desk, c: &Connection) -> Res<Tally> {
    let mut t = Tally::default();
    if !has_table(d.conn, "live_advice") {
        return Ok(t);
    }
    let last = next_id(c, d, "filter")?;
    let mut st = d
        .conn
        .prepare(
            "SELECT id, ts, sim, piece, trade_id, label, side, inst, verdict, rule, score, threshold, acted FROM live_advice \
             WHERE id > ? AND verdict IN ('take', 'skip') AND trade_id IS NOT NULL ORDER BY id",
        )
        .map_err(text)?;
    let mut rows = st.query([last]).map_err(text)?;
    while let Some(r) = rows.next().map_err(text)? {
        let s = |i: usize| -> String { r.get::<_, Option<String>>(i).ok().flatten().unwrap_or_default() };
        let x = |i: usize| -> f64 { r.get::<_, Option<f64>>(i).ok().flatten().unwrap_or(f64::NAN) };
        let (id, ts): (i64, i64) = (r.get(0).map_err(text)?, r.get(1).map_err(text)?);
        let trade: i64 = r.get(4).map_err(text)?;
        let mut p = d.new(&day_of(ts, d.cfg), "chart", "filter", Is::Class, x(10));
        (p.made_at, p.reference, p.label) = (when(ts, d.cfg), format!("trade {trade}"), Some(s(8)));
        (p.level, p.horizon) = (x(11), "the trade".into());
        p.extra = json!({"id": id, "trade": trade, "book": s(2), "piece": s(3), "signal": s(5), "side": r.get::<_, Option<i64>>(6).ok().flatten(),
                         "inst": s(7), "rule": s(9), "acted": s(12)});
        t.logged += log(c, &p)? as usize;
    }
    let mut done = d.conn.prepare("SELECT r FROM live_trades WHERE id = ? AND status = 'closed'").map_err(text)?;
    for o in open_ones(c, "model = 'chart' AND target = 'filter' AND instrument = ?", &[&d.instrument])? {
        let got: Option<Option<f64>> = done.query_row([o.extra["trade"].as_i64().unwrap_or(-1)], |r| r.get(0)).ok();
        if let Some(Some(r)) = got {
            score(c, &o, r, None, &d.at())?;
            t.scored += 1;
        }
    }
    Ok(t)
}

// ---- every signal, taken or not ----------------------------------------------------------------------------------------

/// Reads the desk's `live_candidates` (each signal with the best way of each kind to trade it) into the log.
pub fn log_signals(d: &Desk, c: &Connection) -> Res<usize> {
    if !has_table(d.conn, "live_candidates") {
        return Ok(0);
    }
    let last = next_id(c, d, "signal_r")?.max(next_id(c, d, "choice_r")?);
    let mut st = d
        .conn
        .prepare(
            "SELECT id, ts, piece, rule, side, style, inst, rank, legs, spot, vix, atr, stop_dist, target_r, trail, risk, costs, pnl_target, \
             pred, last_ts, expiry FROM live_candidates WHERE id > ? ORDER BY id",
        )
        .map_err(text)?;
    let mut rows = st.query([last]).map_err(text)?;
    let mut n = 0;
    while let Some(r) = rows.next().map_err(text)? {
        let s = |i: usize| -> String { r.get::<_, Option<String>>(i).ok().flatten().unwrap_or_default() };
        let x = |i: usize| -> Option<f64> { r.get::<_, Option<f64>>(i).ok().flatten() };
        let k = |i: usize| -> i64 { r.get::<_, Option<i64>>(i).ok().flatten().unwrap_or(0) };
        let (id, ts, rank) = (k(0), k(1), k(7));
        let Some(pred) = x(18) else { continue };
        let mut p = d.new(&day_of(ts, d.cfg), model_of(&s(2)), if rank == 0 { "signal_r" } else { "choice_r" }, Is::Number, pred);
        (p.made_at, p.reference, p.label) = (when(ts, d.cfg), format!("signal {id}"), Some(s(6)));
        (p.unit, p.horizon, p.baseline) = ("R".into(), "the trade".into(), 0.0);
        p.due = Some(day_of(k(19), d.cfg));
        p.extra = json!({"id": id, "ts": ts, "piece": s(2), "signal": s(3), "side": k(4), "style": s(5), "legs": serde_json::from_str::<Value>(&s(8)).unwrap_or(Value::Null),
                         "spot": x(9), "vix": x(10), "atr": x(11), "stop_dist": x(12), "target_r": x(13), "trail": k(14) != 0, "risk": x(15),
                         "costs": x(16), "pnl_target": x(17), "last_ts": k(19), "expiry": s(20)});
        n += log(c, &p)? as usize;
    }
    Ok(n)
}

/// A reading of a signal's options: when, the index then, and each leg's middle price.
#[derive(Clone, Debug)]
struct Mark {
    ts: i64,
    spot: f64,
    mids: Vec<f64>,
}

#[derive(Clone, Debug)]
struct Leg {
    q: f64,
    call: bool,
    strike: f64,
    expiry: String,
    paid: f64,
    mid0: f64,
    delta: f64,
}

fn legs_of(v: &Value) -> Option<Vec<Leg>> {
    v.as_array()?
        .iter()
        .map(|g| {
            Some(Leg {
                q: g["q"].as_f64()?,
                call: g["k"].as_str()? == "CE",
                strike: g["x"].as_f64()?,
                expiry: g["e"].as_str()?.to_string(),
                paid: g["in"].as_f64()?,
                mid0: f(g, "mid0"),
                delta: f(g, "delta"),
            })
        })
        .collect()
}

/// The recorded chains of the legs after `from`, up to `to`.
fn marks(d: &Desk, legs: &[Leg], from: i64, to: i64) -> Res<Vec<Mark>> {
    let mut shots = d.conn.prepare_cached("SELECT capture_id, ts, spot FROM snapshots WHERE ts > ? AND ts <= ? ORDER BY ts").map_err(text)?;
    let list: Vec<(i64, i64, Option<f64>)> =
        shots.query_map([from, to], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(text)?.collect::<rusqlite::Result<_>>().map_err(text)?;
    let mut row = d.conn.prepare_cached("SELECT bid, ask, ltp FROM chain_rows WHERE capture_id = ? AND expiry = ? AND strike = ? AND kind = ?").map_err(text)?;
    let mut out = vec![];
    'shots: for (id, ts, spot) in list {
        let mut mids = vec![];
        for g in legs {
            let q: Option<[Option<f64>; 3]> =
                row.query_row(params![id, g.expiry, g.strike, if g.call { "U" } else { "L" }], |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?])).ok();
            let Some([bid, ask, ltp]) = q else { continue 'shots };
            let mid = match (bid, ask) {
                (Some(b), Some(a)) if b > 0.0 && a >= b => (a + b) / 2.0,
                _ => match ltp {
                    Some(l) if l > 0.0 => l,
                    _ => continue 'shots,
                },
            };
            mids.push(mid);
        }
        out.push(Mark { ts, spot: spot.unwrap_or(f64::NAN), mids });
    }
    Ok(out)
}

/// The legs' prices at `ts` with the index at `spot`, from the readings just before and after it (10 minutes away at
/// most). Each option keeps the implied volatility it had at the reading and is priced again at the index's level;
/// the two answers are weighted by how close the readings are.
fn price_at(d: &Desk, m: &[Mark], legs: &[Leg], ts: i64, spot: f64) -> Option<Vec<f64>> {
    let near = |x: &&Mark| (x.ts - ts).abs() <= 600;
    let before = m.iter().rev().find(|x| x.ts <= ts).filter(near);
    let after = m.iter().find(|x| x.ts > ts).filter(near);
    let moved = |x: &Mark, k: usize| -> f64 {
        let (g, p) = (&legs[k], x.mids[k]);
        if !(spot > 0.0 && x.spot > 0.0) {
            return p;
        }
        let shifted = p + if g.delta.is_finite() { g.delta * (spot - x.spot) } else { 0.0 };
        let Some(e) = parse_date(&g.expiry) else { return shifted };
        let (tau, rate) = (tau_years(&from_timestamp(x.ts as f64, d.cfg), e, d.cfg), d.cfg.carry_rate);
        let kind = if g.call { Kind::Upper } else { Kind::Lower };
        let grow = (rate * tau).exp();
        let iv = solve_iv(p, x.spot * grow, g.strike, tau, rate, kind);
        if !(iv.is_finite() && iv > 0.0) {
            return shifted;
        }
        // the change the formula gives, on top of the price that was read
        p + black_76_value(spot * grow, g.strike, tau, iv, rate, kind) - black_76_value(x.spot * grow, g.strike, tau, iv, rate, kind)
    };
    let all = (0..legs.len())
        .map(|k| {
            match (before, after) {
                (Some(a), Some(b)) => {
                    let w = (ts - a.ts) as f64 / (b.ts - a.ts) as f64;
                    moved(a, k) * (1.0 - w) + moved(b, k) * w
                }
                (Some(x), None) | (None, Some(x)) => moved(x, k),
                (None, None) => f64::NAN,
            }
            .max(0.05)
        })
        .collect();
    (before.is_some() || after.is_some()).then_some(all)
}

enum Followed {
    /// (result in R, how it ended)
    Ended(f64, &'static str),
    Lost(&'static str),
    /// nothing yet; what to remember
    Waiting(Value),
}

/// Follows a signal as the desk would have run it as a trade: directional ones on the index's minutes (stop,
/// target, trailing stop, half-premium stop, time), the others on their profit and loss at each recorded chain.
fn follow(d: &Desk, o: &Open) -> Res<Followed> {
    let e = &o.extra;
    let (ts, last_ts) = (e["ts"].as_i64().unwrap_or(0), e["last_ts"].as_i64().unwrap_or(0));
    let (Some(legs), risk) = (legs_of(&e["legs"]), f(e, "risk")) else { return Ok(Followed::Lost("its options were not saved")) };
    if legs.is_empty() || !(risk > 0.0) || ts == 0 {
        return Ok(Followed::Lost("its options were not saved"));
    }
    let now = d.now.timestamp();
    let strategy = e["piece"] == "multiday";
    let result = |mids: &[f64], stopped: bool| -> f64 {
        let (mut gross, mut costs) = (0.0, if strategy { f(e, "costs") } else { 0.0 });
        for (g, mid) in legs.iter().zip(mids) {
            let least = if g.q < 0.0 { 1.0 } else { 0.05 };
            let mid = mid.max(least);
            let out = if strategy { mid } else { DEFAULT_SLIPPAGE.fill(mid, g.q < 0.0, stopped) };
            gross += g.q * (out - g.paid);
            if !strategy {
                costs += DEFAULT_CHARGES.round_trip(g.paid, out, g.q.abs(), g.q > 0.0);
            }
        }
        (gross - costs) / risk
    };
    let gone = now - last_ts > GIVE_UP_DAYS * 86_400;
    let ended = |r: f64, why| if r.is_finite() { Followed::Ended(r, why) } else { Followed::Lost("a price is missing") };
    if o.extra["side"].as_i64().unwrap_or(0) != 0 && !strategy {
        let side = e["side"].as_i64().unwrap_or(0) as f64;
        let (spot, dist) = (f(e, "spot"), f(e, "stop_dist"));
        let (mut stop, target) = (spot - side * dist, spot + side * f(e, "target_r") * dist);
        if ![stop, target].iter().all(|x| x.is_finite()) {
            return Ok(Followed::Lost("its stop was not saved"));
        }
        let mut st = d.conn.prepare_cached("SELECT ts, h, l, c FROM chart_bars WHERE symbol = ? AND ts >= ? AND ts <= ? ORDER BY ts").map_err(text)?;
        let bars: Vec<(i64, f64, f64, f64)> = st
            .query_map(params![d.instrument, ts.div_euclid(60) * 60, now.min(last_ts)], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .map_err(text)?
            .collect::<rusqlite::Result<_>>()
            .map_err(text)?;
        let (mut best, mut moved) = (spot, false);
        // (the minute it ended, the index at that minute's close, how): the books act on a finished minute, so they
        // fill at what the options are worth by then and not at the level itself
        let mut out: Option<(i64, f64, &'static str)> = None;
        for &(t, h, l, c) in &bars {
            if t >= last_ts {
                out = Some((t, c, "time"));
                break;
            }
            if from_timestamp(t as f64, d.cfg).time() > chrono::NaiveTime::from_hms_opt(15, 27, 0).expect("a time") {
                continue;
            }
            let (good, bad) = if side > 0.0 { (h, l) } else { (l, h) };
            if side * (bad - stop) <= 0.0 {
                out = Some((t, c, if moved { "trail" } else { "stop" }));
                break;
            }
            if side * (good - target) >= 0.0 {
                out = Some((t, c, "target"));
                break;
            }
            if e["trail"] == true {
                best = if side > 0.0 { best.max(good) } else { best.min(good) };
                if side * (best - spot) >= opening::algo_live::TRAIL_AFTER * dist {
                    let cand = best - side * opening::algo_live::TRAIL_ATR * f(e, "atr");
                    if side * (cand - stop) > 0.0 {
                        (stop, moved) = (cand, true);
                    }
                }
            }
        }
        if out.is_none() && now >= last_ts {
            out = bars.last().filter(|b| last_ts - b.0 <= 900).map(|b| (b.0, b.3, "time"));
        }
        let m = marks(d, &legs, ts - 60, out.map(|x| x.0 + 660).unwrap_or(now))?;
        // one bought option worth half, or a sold one worth double, is closed as well
        if legs.len() == 1 && legs[0].mid0 > 0.0 {
            let (g, until) = (&legs[0], out.map(|x| x.0).unwrap_or(now));
            let hit = |p: f64| if g.q > 0.0 { p <= g.mid0 * 0.5 } else { p >= g.mid0 * 2.0 };
            if let Some(x) = m.iter().find(|x| x.ts > ts && x.ts < until && hit(x.mids[0])) {
                return Ok(ended(result(&x.mids, true), "premium stop"));
            }
        }
        return Ok(match out {
            Some((t, at, why)) => match price_at(d, &m, &legs, t + 60, at) {
                Some(p) => ended(result(&p, why == "stop" || why == "trail"), why),
                None if now - t > 86_400 => Followed::Lost("no option price was recorded at its end"),
                None => Followed::Waiting(Value::Null),
            },
            None if gone => Followed::Lost("the index's minutes were not recorded"),
            None => Followed::Waiting(Value::Null),
        });
    }
    // condors, butterflies and the multi-day strategies
    let from = o.work["until"].as_i64().unwrap_or(ts);
    let mut armed = o.work["armed"] == true;
    let m = marks(d, &legs, from, now.min(last_ts + 600))?;
    let target = f(e, "pnl_target");
    let value = |mids: &[f64]| -> f64 { legs.iter().zip(mids).map(|(g, p)| g.q * (p - if strategy { g.paid } else { g.mid0 })).sum() };
    let mut until = from;
    let mut last: Option<(&Mark, f64)> = None;
    for x in &m {
        until = x.ts;
        let v = value(&x.mids);
        let floor = if armed { 0.0 } else { -risk };
        // A book looks every half minute, the chain is read every five. Where a level was crossed between two
        // readings, the prices are taken to have moved evenly between them and the exit is half a minute later.
        let crossed = |level: f64| -> Vec<f64> {
            match last.filter(|(p, v0)| x.ts - p.ts <= 900 && (*v0 - level).signum() != (v - level).signum()) {
                Some((p, v0)) => {
                    let w = ((level - v0) / (v - v0) + 30.0 / (x.ts - p.ts).max(1) as f64).clamp(0.0, 1.0);
                    p.mids.iter().zip(&x.mids).map(|(a, b)| a + (b - a) * w).collect()
                }
                None => x.mids.clone(),
            }
        };
        if v <= floor {
            return Ok(ended(result(&crossed(floor), true), if armed { "breakeven" } else { "stop" }));
        }
        if target.is_finite() && v >= target {
            return Ok(ended(result(&crossed(target), false), "target"));
        }
        last = Some((x, v));
        if x.ts >= last_ts - 300 {
            return Ok(ended(result(&x.mids, false), "time"));
        }
        if strategy && v >= opening::algo_live::MD_BE * risk && from_timestamp(x.ts as f64, d.cfg).format("%H:%M").to_string().as_str() >= "15:25" {
            armed = true;
        }
    }
    if gone || (now > last_ts + 86_400 && until >= last_ts - 86_400) {
        return Ok(Followed::Lost("no option price was recorded at its end"));
    }
    Ok(Followed::Waiting(json!({"until": until, "armed": armed})))
}

pub fn signals(d: &Desk, c: &Connection) -> Res<Tally> {
    let mut t = Tally { logged: log_signals(d, c)?, ..Default::default() };
    for o in open_ones(c, "target IN ('signal_r', 'choice_r') AND instrument = ?", &[&d.instrument])? {
        match follow(d, &o)? {
            Followed::Ended(r, why) => {
                score(c, &o, r, Some(why), &d.at())?;
                t.scored += 1;
            }
            Followed::Lost(why) => {
                lose(c, o.id, why, &d.at())?;
                t.lost += 1;
            }
            Followed::Waiting(w) if !w.is_null() && w != o.work => save_work(c, o.id, &w)?,
            Followed::Waiting(_) => {}
        }
    }
    Ok(t)
}

// ---- predictions other models log about the index or a stock ----------------------------------------------------------

/// The index's days as moves from the close before.
pub fn index_moves(d: &Desk, c: &Connection) -> Res<Tally> {
    let pct = |x: f64, b: f64| (x / b - 1.0) * 100.0;
    let days: Vec<predlog::Move> = d
        .bars
        .windows(2)
        .map(|w| predlog::Move { day: w[1].day.clone(), high: pct(w[1].high, w[0].close), low: pct(w[1].low, w[0].close), close: pct(w[1].close, w[0].close) })
        .collect();
    let Some(last) = days.last().map(|m| m.day.clone()) else { return Ok(Tally::default()) };
    let (scored, lost) = predlog::score_moves(c, d.instrument, &days, &last, None, &d.at())?;
    Ok(Tally { logged: 0, scored, lost })
}

/// Scores the stock models' open predictions from the recorder's own daily prices.
pub fn stock_moves(recorder: &Connection, c: &Connection, last_final: NaiveDate, holidays: &Holidays, at: &str) -> Res<Tally> {
    let list = predlog::MOVE_TARGETS.map(|t| format!("'{t}'")).join(",");
    let names: Vec<(String, String)> = {
        let mut st = c
            .prepare(&format!("SELECT instrument, MIN(day) FROM predictions WHERE status = 'open' AND sessions IS NOT NULL AND target IN ({list}) GROUP BY instrument"))
            .map_err(text)?;
        let v = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(text)?.collect::<rusqlite::Result<_>>().map_err(text)?;
        v
    };
    let mut t = Tally::default();
    let mut st = recorder.prepare("SELECT day, high, low, close, prev_close FROM stock_days WHERE symbol = ? AND day > ? ORDER BY day").map_err(text)?;
    for (name, first) in names {
        let days: Vec<predlog::Move> = st
            .query_map([&name, &first], |r| {
                let x = |i: usize| -> rusqlite::Result<f64> { Ok(r.get::<_, Option<f64>>(i)?.unwrap_or(f64::NAN)) };
                let (b, pct) = (x(4)?, |x: f64, b: f64| (x / b - 1.0) * 100.0);
                Ok(predlog::Move { day: r.get(0)?, high: pct(x(1)?, b), low: pct(x(2)?, b), close: pct(x(3)?, b) })
            })
            .map_err(text)?
            .collect::<rusqlite::Result<_>>()
            .map_err(text)?;
        if days.is_empty() {
            continue;
        }
        let (scored, lost) = predlog::score_moves(c, &name, &days, &date_iso(last_final), Some(holidays), at)?;
        t.add(Tally { logged: 0, scored, lost });
    }
    Ok(t)
}
