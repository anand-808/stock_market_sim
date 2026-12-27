//! The stock algo's open trades after a stretch without prices (`dcore::gaps`): the minutes of the stocks and of their
//! options are read back, and a trade that reached its stop or target in them is closed at the quotes of now.
//!
//! Nothing has to be done for entries: a signal of the gap that still stands is decided on at the next look, on fresh
//! quotes; one that is over is no trade any more.

use std::collections::HashMap;

use chrono::{Duration, NaiveDate, Timelike};
use dcore::clock::{date_iso, parse_date, session_bounds, Dt};
use dcore::gaps::{self, Gap, Late, Leg, Minutes, Report};
use rusqlite::Connection;

use super::book::{self, Trade, PLAIN};
use super::{hm, Morning, Style, EVENING};
use crate::Res;

pub const KEY: &str = "stock_algo";
/// It looks every five minutes when it holds nothing, so a gap starts later here than elsewhere.
const LEAST: i64 = 2 * super::EVERY / 60;

/// Codes and days, their minutes back.
pub type Read<'a> = &'a dyn Fn(&[String], &[NaiveDate]) -> Res<HashMap<String, Minutes>>;

/// What one trade reached in the gap.
#[derive(Clone, Debug, PartialEq)]
pub struct Reached {
    pub why: &'static str,
    pub at: i64,
    pub then: f64,
    /// options that expired meanwhile: what each leg was worth at its stock's close
    pub fills: Option<Vec<f64>>,
}

pub struct Found {
    pub gap: Gap,
    pub report: Report,
    pub reached: HashMap<i64, Reached>,
    /// best and worst result seen in the gap, and whether a missed 15:20 look moves the stop to cost
    pub marks: HashMap<i64, (f64, f64, bool)>,
}

/// Goes through the gap before this look, if there was one.
pub fn look_back(db: &Connection, m: &Morning, now: &Dt, cfg: &dcore::Settings, read: Read) -> Res<Option<Found>> {
    let text = |e: rusqlite::Error| e.to_string();
    let Some(gap) = Gap::since(gaps::marked(db, KEY).map_err(text)?, now, cfg, &m.holidays).filter(|g| g.minutes >= LEAST) else { return Ok(None) };
    let mut report = Report::new(KEY, gap, gaps::was_off(db, &gap));
    let mut out = Found { gap, report: report.clone(), reached: HashMap::new(), marks: HashMap::new() };
    let open = book::trades(db, "status = 'open'")?;
    report.checked = open.iter().filter(|t| !t.sim.ends_with(PLAIN)).count();
    let today = date_iso(m.day);
    let mut codes: Vec<String> = open.iter().flat_map(|t| t.legs.iter().filter(|g| g.expiry >= today).map(|g| g.code.clone()).chain([t.code.clone()])).collect();
    codes.sort_unstable();
    codes.dedup();
    let got = if codes.is_empty() {
        HashMap::new()
    } else {
        match read(&codes, &gap.days(&m.holidays)) {
            Ok(g) => g,
            Err(e) => {
                report.unsure.push(format!("the stock trades were held to their stops and targets at the prices of now only (their minutes were not read: {e})"));
                HashMap::new()
            }
        }
    };
    if !got.is_empty() {
        for t in &open {
            match through(t, &got, &gap, &today, cfg) {
                Some((hit, marks)) => {
                    out.marks.insert(t.id, marks);
                    if let Some(h) = hit {
                        out.reached.insert(t.id, h);
                    }
                }
                None if t.sim.ends_with(PLAIN) => {}
                None => report.unsure.push(format!("{}: held to its stop and target at the prices of now only (it did not trade in those minutes)", name(t))),
            }
        }
    }
    out.report = report;
    Ok(Some(out))
}

fn name(t: &Trade) -> String {
    format!("{} {}", t.symbol, book::inst_name(&t.inst).to_lowercase())
}

/// One trade through the minutes: what it reached, if anything, and (best, worst, stop to cost). None without prices.
#[allow(clippy::type_complexity)]
fn through(t: &Trade, got: &HashMap<String, Minutes>, gap: &Gap, today: &str, cfg: &dcore::Settings) -> Option<(Option<Reached>, (f64, f64, bool))> {
    let from = gap.from.timestamp().max(t.entry_ts).div_euclid(60) * 60 + 60;
    let to = gap.to.timestamp();
    let stock = got.get(&t.code);
    let qty = t.qty();
    // its options expired before today: they settled at the stock's price of that day (`gaps::settled`)
    if let Some(e) = t.legs.iter().map(|g| g.expiry.as_str()).filter(|e| *e < today).min() {
        let day = parse_date(e)?;
        let close = session_bounds(day, cfg).1.timestamp();
        let px = gaps::settled(stock?, day, cfg)?;
        let fills: Vec<f64> = t.legs.iter().map(|g| (if g.call { px - g.strike } else { g.strike - px }).max(0.0)).collect();
        let then = t.legs.iter().zip(&fills).map(|(g, x)| g.q * (x - g.entry)).sum::<f64>() * qty;
        return Some((Some(Reached { why: "time", at: close, then, fills: Some(fills) }), (t.best.max(then), t.worst.min(then), false)));
    }
    let legs: Vec<Leg> = t.legs.iter().map(|g| Some(Leg { qty: g.q * qty, entry: g.entry, minutes: got.get(&g.code)? })).collect::<Option<_>>().unwrap_or_default();
    let worth = if legs.is_empty() { vec![] } else { gaps::worth(&legs, from, to) };
    let near = |at: i64| worth.iter().filter(|x| x.0 <= at).next_back().or(worth.first()).map_or(f64::NAN, |x| x.1);
    let (mut best, mut worst, mut cost) = (t.best, t.worst, false);
    let mut hit: Option<Reached> = None;
    if matches!(t.style(), Style::Intraday | Style::Btst) {
        // the stop and the target are prices of the stock
        for (ts, c) in stock?.range(from..to) {
            let (against, along) = if t.side > 0.0 { (c.low, c.high) } else { (c.high, c.low) };
            let at = ts + 60;
            if t.stop.is_some_and(|x| t.side * (against - x) <= 0.0) {
                hit = Some(Reached { why: "stop", at, then: near(at), fills: None });
            } else if t.target.is_some_and(|x| t.side * (along - x) >= 0.0) {
                hit = Some(Reached { why: "target", at, then: near(at), fills: None });
            }
            if hit.is_some() {
                break;
            }
        }
    } else {
        if worth.is_empty() {
            return None;
        }
        let mut stop = t.pnl_stop;
        let tz = gap.to.timezone();
        for &(at, v) in &worth {
            (best, worst) = (best.max(v), worst.min(v));
            if stop.is_some_and(|x| v <= x) {
                hit = Some(Reached { why: if stop.is_some_and(|x| x >= 0.0) { "breakeven" } else { "stop" }, at, then: v, fills: None });
            } else if t.pnl_target.is_some_and(|x| v >= x) {
                hit = Some(Reached { why: "target", at, then: v, fills: None });
            } else if !cost {
                // the 15:20 look of a day that was missed: 1.5R ahead, the stop goes to cost
                let wall = chrono::DateTime::from_timestamp(at, 0)?.with_timezone(&tz);
                let late = wall.time() >= hm(EVENING) && wall.time().hour() < 16;
                if late && t.looked.as_deref() != Some(date_iso(wall.date_naive()).as_str()) && v >= 1.5 * t.risk && stop.is_some_and(|x| x < 0.0) {
                    (stop, cost) = (Some(0.0), true);
                }
            }
            if hit.is_some() {
                break;
            }
        }
    }
    if worth.is_empty() && hit.is_none() && legs.is_empty() && stock.is_none() {
        return None;
    }
    Some((hit, (best, worst, cost)))
}

impl Found {
    /// Before the look at a trade: what the gap did to it.
    pub fn apply(&self, t: &mut Trade) {
        if let Some((best, worst, cost)) = self.marks.get(&t.id) {
            (t.best, t.worst) = (*best, *worst);
            if *cost {
                t.pnl_stop = Some(0.0);
            }
        }
    }

    /// A trade closed at this look goes into the report.
    pub fn closed(&mut self, t: &Trade, now: i64) {
        if t.sim.ends_with(PLAIN) {
            return;
        }
        let r = self.reached.get(&t.id);
        self.report.late.push(Late {
            book: book::sim(&t.sim).map_or(t.sim.clone(), |s| format!("Stock {}", s.name)),
            trade: name(t),
            reason: t.reason.clone().unwrap_or_default(),
            at: r.map_or(now, |r| r.at),
            then: r.map(|r| r.then).filter(|x| x.is_finite()),
            now: t.net.unwrap_or(f64::NAN),
        });
    }
}

/// The look is over: the report is saved and the mark set.
pub fn done(db: &Connection, found: Option<Found>, now: &Dt) -> Res<()> {
    let text = |e: rusqlite::Error| e.to_string();
    if let Some(f) = found {
        if f.report.checked > 0 {
            gaps::save(db, &f.report).map_err(text)?;
        }
    }
    gaps::mark(db, KEY, now.timestamp()).map_err(text)
}

/// Minutes read through the broker, a few codes and one day at a time.
pub fn minutes(get: &dyn Fn(&str) -> Res<Vec<u8>>, codes: &[String], days: &[NaiveDate], cfg: &dcore::Settings) -> Res<HashMap<String, Minutes>> {
    let mut out: HashMap<String, Minutes> = HashMap::new();
    for day in days {
        let (o, c) = session_bounds(*day, cfg);
        for part in codes.chunks(crate::stocks::CODES_PER_CALL) {
            let path = format!(
                "/market/historical/1minute?scrip-codes={}&start_time={}&end_time={}",
                part.join(","),
                o.timestamp_millis(),
                (c + Duration::minutes(1)).timestamp_millis()
            );
            let body: serde_json::Value = serde_json::from_slice(&get(&path)?).map_err(|e| e.to_string())?;
            for code in part {
                let Some(rows) = body["data"][code]["candles"].as_array() else { continue };
                let m = out.entry(code.clone()).or_default();
                for r in rows {
                    let f = |k: &str| r[k].as_f64().filter(|x| x.is_finite() && *x > 0.0);
                    let (Some(ts), Some(close)) = (r["ts"].as_f64(), f("c")) else { continue };
                    let ts = if ts > 1e11 { ts / 1000.0 } else { ts } as i64;
                    m.insert(ts.div_euclid(60) * 60, gaps::Candle { high: f("h").unwrap_or(close), low: f("l").unwrap_or(close), close });
                }
            }
        }
    }
    Ok(out)
}
