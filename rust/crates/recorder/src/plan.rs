//! The breakout plan: for each stock the forecaster is most sure of, the price to buy above, the stop, the target and
//! the last day, written down the evening before and followed on paper from then on.
//!
//! The rules are the ones `python/tools/run_breakout_plan.py` chose on 2014-24 and tested on 2025-26
//! (BREAKOUT_PLAN.md): a stock on the up list's top 10 with a chance of 25% or more, bought when it goes through the
//! list day's high within 3 sessions, but not when it opens more than half an average day past it; stop 1.5 and target
//! 3 average days (ATR 14) from the price paid; out at the close of the 10th session. **It has not passed the strategy
//! reviewer.** This is information: nothing here opens a trade in any book, and no order can come from it.
//!
//! When each part happens:
//! * `make`, in the evening job `stocks` once the forecasts are logged (`ensure` builds it from the logs when that
//!   evening ran without it, and is tried again at 8:10 AM and before the first quotes). Never after the open.
//! * `follow`, after each round of the `quotes` job, on the stock prices that round has read anyway: no call of its own.
//! * `settle`, in the evening job, on the day's finished candle: it catches what the rounds missed, closes what has
//!   reached its last session, and marks the orders that were never reached.
//!
//! A plan's prices are never changed once written; only its state is.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use chrono::NaiveDate;
use dcore::clock::{date_iso, next_operating_day, parse_date, session_bounds, Dt};
use dcore::config::Settings;
use dcore::pyjson::fnum;
use dcore::Holidays;
use quant::stock_picker::DailyBar;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::stocks::{ByCode, Evening, FORECASTER};
use crate::{db, rnd, text, Res};

/// The least chance of a big move up that gets a plan. Below it the tested plans made about nothing.
pub const STRONG: f64 = 0.25;
/// Only the up list's first ones.
pub const TOP: usize = 10;
/// Sessions the order waits, the first morning included.
pub const VALID: usize = 3;
/// Average days past the buy price that are still an entry when the stock opens there.
pub const CHASE: f64 = 0.5;
pub const STOP: f64 = 1.5;
pub const TARGET: f64 = 3.0;
/// Sessions held at most, the one it was bought in included.
pub const HOLD: usize = 10;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS mornings (
    list_day TEXT PRIMARY KEY,  -- the close the list was made from
    day TEXT NOT NULL,          -- the session it is for
    made_at TEXT NOT NULL, plans INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS plans (
    id INTEGER PRIMARY KEY, day TEXT NOT NULL, symbol TEXT NOT NULL,
    body TEXT NOT NULL,         -- as written before the open; never changed
    state TEXT NOT NULL, live TEXT NOT NULL, UNIQUE (day, symbol));
CREATE INDEX IF NOT EXISTS plans_state ON plans (state);
CREATE TABLE IF NOT EXISTS facts (key TEXT PRIMARY KEY, value TEXT NOT NULL);
";

pub fn path(dir: &Path) -> PathBuf {
    dir.join("breakout_plan.db")
}

pub fn open(dir: &Path) -> Res<Connection> {
    std::fs::create_dir_all(dir).map_err(text)?;
    let c = dcore::backends::open_sqlite(&path(dir).to_string_lossy()).map_err(text)?;
    c.execute_batch(SCHEMA).map_err(text)?;
    Ok(c)
}

/// The plan as it was written.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub symbol: String,
    pub sector: String,
    pub rank: usize,
    /// "breakout" (at its 20-day high), "near" (close under it) or "bounce" (well below it)
    pub kind: String,
    pub chance: f64,
    pub usual: f64,
    /// the best close expected within 5 sessions, in %
    pub move_pct: f64,
    pub close: f64,
    pub atr: f64,
    pub buy: f64,
    /// opening above this is too late
    pub late: f64,
    pub stop: f64,
    pub target: f64,
    pub why: String,
    pub list_day: String,
    pub day: String,
    pub buy_by: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    #[default]
    Waiting,
    Bought,
    Target,
    Stop,
    /// held to its last session
    Time,
    /// opened too far past the price
    Late,
    /// the price was not reached in time
    Missed,
    /// listed again before it was bought: the newer plan stands
    Renewed,
    /// a split or demerger changed its prices
    Void,
}

impl State {
    pub fn word(self) -> &'static str {
        match self {
            State::Waiting => "waiting",
            State::Bought => "bought",
            State::Target => "target",
            State::Stop => "stop",
            State::Time => "time",
            State::Late => "late",
            State::Missed => "missed",
            State::Renewed => "renewed",
            State::Void => "void",
        }
    }
    pub fn over(self) -> bool {
        !matches!(self, State::Waiting | State::Bought)
    }
}

/// What has happened to it since.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Live {
    pub state: State,
    pub entry: Option<f64>,
    pub entry_day: Option<String>,
    /// when the desk saw it, to the round; empty when only the day's candle shows it
    pub entry_at: Option<String>,
    pub stop: Option<f64>,
    pub target: Option<f64>,
    pub sell_by: Option<String>,
    pub exit: Option<f64>,
    pub exit_day: Option<String>,
    pub exit_at: Option<String>,
    /// the opening price that was too late
    pub opened: Option<f64>,
    pub last: Option<f64>,
    pub prev_close: Option<f64>,
    pub seen_day: Option<String>,
    pub seen_at: Option<String>,
    pub hi: Option<f64>,
    pub lo: Option<f64>,
}

/// One look at a stock: the day's open, high and low so far and the price now, or a finished candle.
#[derive(Clone, Copy, Debug)]
pub struct Look {
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub last: f64,
}

impl Look {
    fn sane(&self) -> bool {
        [self.open, self.high, self.low, self.last].iter().all(|x| x.is_finite() && *x > 0.0) && self.high >= self.low
    }
}

/// `n` sessions on from `day`, which counts as the first.
pub fn session(day: NaiveDate, n: usize, h: &Holidays) -> NaiveDate {
    (1..n).fold(day, |d, _| next_operating_day(d, h))
}

/// Moves a plan on by one look. `at`: the round's time, None for a finished candle. What a look cannot tell apart
/// counts as the worse one, as in the test: a stop before a target, also in the round that bought it.
pub fn look(p: &Plan, s: &mut Live, day: NaiveDate, q: &Look, at: Option<&str>, h: &Holidays) {
    let (today, done) = (date_iso(day), at.is_none());
    if s.state.over() || !q.sane() || today < p.day || s.seen_day.as_ref().is_some_and(|d| *d > today) {
        return;
    }
    let first = s.seen_day.as_deref() != Some(today.as_str());
    // just after the open the broker can still give the session before: its high is the very price to buy above
    if first && !done && Some(q.last) == s.last.or(Some(p.close)) && q.high == s.hi.unwrap_or(p.buy) {
        return;
    }
    // a price a third away from the last one known is a split or a wrong quote
    if (q.last / s.last.unwrap_or(p.close)).ln().abs() > 0.4 {
        if done {
            s.state = State::Void;
        }
        return;
    }
    let was = s.last;
    if first {
        s.prev_close = Some(s.last.unwrap_or(p.close));
    }
    // the highest and lowest since the look before
    let near = |f: fn(f64, f64) -> f64| was.map_or(q.last, |w| f(w, q.last));
    let hi = if first || s.hi.is_none_or(|x| q.high > x) { q.high } else { near(f64::max) };
    let lo = if first || s.lo.is_none_or(|x| q.low < x) { q.low } else { near(f64::min) };
    let mut bought_now = false;
    if s.state == State::Waiting {
        if today > p.buy_by {
            s.state = State::Missed;
            return;
        }
        if first && q.open > p.late {
            s.state = State::Late;
            s.opened = Some(q.open);
        } else if hi > p.buy {
            let paid = if first && q.open > p.buy { q.open } else { p.buy };
            bought_now = true;
            s.state = State::Bought;
            s.entry = Some(paid);
            s.entry_day = Some(today.clone());
            s.entry_at = at.map(str::to_string);
            s.stop = Some(round(paid - STOP * p.atr));
            s.target = Some(round(paid + TARGET * p.atr));
            s.sell_by = Some(date_iso(session(day, HOLD, h)));
        }
    }
    if let (State::Bought, Some(stop), Some(target)) = (s.state, s.stop, s.target) {
        let late_day = s.sell_by.as_ref().is_some_and(|d| today > *d);
        let out = if first && !bought_now && (q.open <= stop || late_day) {
            Some((if q.open <= stop { State::Stop } else { State::Time }, q.open))
        } else if first && !bought_now && q.open >= target {
            Some((State::Target, q.open))
        } else if lo <= stop {
            Some((State::Stop, stop))
        } else if hi >= target {
            Some((State::Target, target))
        } else if done && s.sell_by.as_ref().is_some_and(|d| today >= *d) {
            Some((State::Time, q.last))
        } else {
            None
        };
        if let Some((state, price)) = out {
            s.state = state;
            s.exit = Some(price);
            s.exit_day = Some(today.clone());
            s.exit_at = at.map(str::to_string);
        }
    }
    if done && s.state == State::Waiting && today >= p.buy_by {
        s.state = State::Missed;
    }
    s.last = Some(q.last);
    s.hi = Some(if first { q.high } else { s.hi.map_or(q.high, |x| x.max(q.high)) });
    s.lo = Some(if first { q.low } else { s.lo.map_or(q.low, |x| x.min(q.low)) });
    s.seen_day = Some(today);
    if at.is_some() {
        s.seen_at = at.map(str::to_string);
    }
}

fn round(x: f64) -> f64 {
    rnd((x * 20.0).round() / 20.0, 2)
}

// ---- writing a morning's plans --------------------------------------------------------------------------------------------

/// What a plan is made from. The ones that are None are not known when it is built from the logs.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub symbol: String,
    pub sector: String,
    pub rank: usize,
    pub chance: f64,
    pub usual: f64,
    pub move_pct: f64,
    pub close: f64,
    pub high: f64,
    pub low: f64,
    pub atr: f64,
    pub volume_x: f64,
    /// the 20-session high before the list's day
    pub high20: f64,
    /// the close before the list's day
    pub before: Option<f64>,
    /// the move of the last 20 sessions, in %
    pub ret20: Option<f64>,
    /// the average 5-session move of the sector's other stocks, in %
    pub sector5: Option<f64>,
    /// Nifty's move over 60 sessions, in %
    pub nifty60: Option<f64>,
}

/// Where the stock stands against its 20-day high. A "normal day" is about 0.8 of the average day's range.
fn kind(f: &Facts) -> &'static str {
    let away = (f.high20 - f.close) / (0.8 * f.atr);
    if away < 1.0 {
        "breakout"
    } else if away < 3.0 {
        "near"
    } else {
        "bounce"
    }
}

fn pct(x: f64) -> String {
    let a = x.abs();
    if a < 10.0 {
        format!("{a:.1}%")
    } else {
        format!("{a:.0}%")
    }
}

/// Two short sentences from the numbers, and nothing that is not in them.
pub fn why(f: &Facts) -> String {
    let under = (1.0 - f.close / f.high20) * 100.0;
    let day = f.before.map(|b| (f.close / b - 1.0) * 100.0);
    let mut one = match (kind(f), f.ret20) {
        ("bounce", Some(r)) if r <= -4.0 => format!("Down {} in 20 sessions", pct(r)),
        _ if under <= 0.0 => "Closed above its 20-day high".to_string(),
        _ => format!("Closed {} under its 20-day high", pct(under)),
    };
    if let Some(d) = day.filter(|d| d.abs() >= 1.0) {
        one += &format!("{} {} {} on the day", if one.starts_with("Down") { ", then" } else { "," }, if d > 0.0 { "up" } else { "down" }, pct(d));
    }
    if f.volume_x >= 1.3 {
        one += &format!("{} {:.1} times its usual volume", if day.is_some_and(|d| d.abs() >= 1.0) { " with" } else { " on" }, f.volume_x);
    }
    one.push('.');
    let mut two = vec![];
    if let Some(s) = f.sector5.filter(|s| s.abs() >= 1.0) {
        two.push(format!("other {} stocks are {} {} in 5 sessions", f.sector, if s > 0.0 { "up" } else { "down" }, pct(s)));
    }
    if let Some(n) = f.nifty60.filter(|n| n.abs() >= 4.0) {
        two.push(format!("Nifty is {} {} in 60", if n > 0.0 { "up" } else { "down" }, pct(n)));
    }
    if let Some(t) = (!two.is_empty()).then(|| two.join(", ")) {
        let mut c = t.chars();
        one += &format!(" {}{}.", c.next().map(|x| x.to_uppercase().to_string()).unwrap_or_default(), c.as_str());
    }
    one
}

pub fn plan(f: &Facts, list_day: NaiveDate, h: &Holidays) -> Option<Plan> {
    if ![f.close, f.high, f.atr, f.high20].iter().all(|x| x.is_finite() && *x > 0.0) || f.high < f.close * 0.999 || f.atr > f.close * 0.3 {
        return None;
    }
    let day = next_operating_day(list_day, h);
    let buy = rnd(f.high, 2);
    Some(Plan {
        symbol: f.symbol.clone(),
        sector: f.sector.clone(),
        rank: f.rank,
        kind: kind(f).into(),
        chance: rnd(f.chance, 4),
        usual: rnd(f.usual, 4),
        move_pct: rnd(f.move_pct, 1),
        close: rnd(f.close, 2),
        atr: rnd(f.atr, 4),
        buy,
        late: round(buy + CHASE * f.atr),
        stop: round(buy - STOP * f.atr),
        target: round(buy + TARGET * f.atr),
        why: why(f),
        list_day: date_iso(list_day),
        day: date_iso(day),
        buy_by: date_iso(session(day, VALID, h)),
    })
}

/// The strong stocks of an evening, with everything known about them.
pub fn facts(e: &Evening, bars: &BTreeMap<String, Vec<DailyBar>>, nifty: &[DailyBar], m: &opening::stock_forecaster::Models) -> Vec<Facts> {
    let over = |b: &[DailyBar], n: usize| (b.len() > n).then(|| (b[b.len() - 1].close / b[b.len() - 1 - n].close - 1.0) * 100.0);
    let (up, _) = opening::stock_forecaster::lists(&e.all, m, |_| true);
    let nifty60 = over(nifty, 60);
    let sector_of: HashMap<&str, &str> = e.all.iter().map(|x| (x.row.symbol.as_str(), x.row.sector.as_str())).collect();
    up.iter()
        .take(TOP)
        .filter(|x| x.confidence >= STRONG)
        .filter_map(|x| {
            let b = opening::stock_forecaster::join_breaks(bars.get(&x.symbol)?);
            let last = b.last().filter(|l| l.day == e.day)?;
            let peers: Vec<f64> = bars.iter().filter(|(s, _)| **s != x.symbol && x.sector != "Unmapped" && sector_of.get(s.as_str()) == Some(&x.sector.as_str())).filter_map(|(_, b)| over(b, 5)).collect();
            Some(Facts {
                symbol: x.symbol.clone(),
                sector: x.sector.clone(),
                rank: x.rank,
                chance: x.confidence,
                usual: m.base_up,
                move_pct: x.expected_move_pct,
                close: x.close,
                high: last.high,
                low: last.low,
                atr: x.atr,
                volume_x: x.volume_x,
                high20: x.breakout_level,
                before: (b.len() > 1).then(|| b[b.len() - 2].close),
                ret20: over(&b, 20),
                sector5: (peers.len() >= 3).then(|| peers.iter().sum::<f64>() / peers.len() as f64),
                nifty60,
            })
        })
        .collect()
}

/// Writes a morning's plans down, once. A stock whose trade is still open gets no second plan; one that is still waiting
/// gets the new one in place of the old. Returns how many, or None when that morning is written already.
pub fn write(c: &Connection, list_day: NaiveDate, all: &[Facts], h: &Holidays, at: &str) -> Res<Option<usize>> {
    let day = date_iso(next_operating_day(list_day, h));
    let known: Option<String> = c.query_row("SELECT list_day FROM mornings WHERE list_day = ? OR day = ?", [&date_iso(list_day), &day], |r| r.get(0)).optional().map_err(text)?;
    if known.is_some() {
        return Ok(None);
    }
    let mut n = 0;
    for f in all {
        let Some(p) = plan(f, list_day, h) else {
            log::warn!("breakout plan: no usable prices for {}", f.symbol);
            continue;
        };
        let mut st = c.prepare_cached("SELECT id, state, live FROM plans WHERE symbol = ? AND state IN ('waiting', 'bought')").map_err(text)?;
        let open: Vec<(i64, String, String)> = st.query_map([&p.symbol], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(text)?.collect::<rusqlite::Result<_>>().map_err(text)?;
        if open.iter().any(|x| x.1 == "bought") {
            continue;
        }
        for (id, _, live) in open {
            let mut s: Live = serde_json::from_str(&live).unwrap_or_default();
            s.state = State::Renewed;
            save(c, id, &s)?;
        }
        c.execute(
            "INSERT INTO plans (day, symbol, body, state, live) VALUES (?, ?, ?, 'waiting', ?)",
            params![p.day, p.symbol, serde_json::to_string(&p).map_err(text)?, serde_json::to_string(&Live::default()).map_err(text)?],
        )
        .map_err(text)?;
        n += 1;
    }
    c.execute("INSERT INTO mornings (list_day, day, made_at, plans) VALUES (?, ?, ?, ?)", params![date_iso(list_day), day, at, n as i64]).map_err(text)?;
    Ok(Some(n))
}

fn save(c: &Connection, id: i64, s: &Live) -> Res<()> {
    c.execute("UPDATE plans SET state = ?, live = ? WHERE id = ?", params![s.state.word(), serde_json::to_string(s).map_err(text)?, id]).map_err(text)?;
    Ok(())
}

fn running(c: &Connection) -> Res<Vec<(i64, Plan, Live)>> {
    let mut st = c.prepare("SELECT id, body, live FROM plans WHERE state IN ('waiting', 'bought') ORDER BY id").map_err(text)?;
    let rows: Vec<(i64, String, String)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(text)?.collect::<rusqlite::Result<_>>().map_err(text)?;
    rows.into_iter().map(|(id, p, s)| Ok((id, serde_json::from_str(&p).map_err(text)?, serde_json::from_str(&s).map_err(text)?))).collect()
}

/// The morning after the last logged evening, when it has no plans yet: from the prediction log and the stocks' own day
/// (`stock_days`), both on this machine, so nothing is asked of the broker. Before its open only.
pub fn ensure(dir: &Path, h: &Holidays, now: &Dt, cfg: &Settings) -> Res<Option<String>> {
    let Some(l) = db::open_read_only(&crate::predlog::path(dir)) else { return Ok(None) };
    let last: Option<String> = l.query_row("SELECT MAX(day) FROM predictions WHERE model = ?", [FORECASTER], |r| r.get(0)).map_err(text)?;
    let Some(list_day) = last.as_deref().and_then(parse_date) else { return Ok(None) };
    let day = next_operating_day(list_day, h);
    if *now >= session_bounds(day, cfg).0 {
        return Ok(None); // a plan made after its open proves nothing
    }
    let c = open(dir)?;
    let written: Option<String> = c.query_row("SELECT day FROM mornings WHERE list_day = ?", [&date_iso(list_day)], |r| r.get(0)).optional().map_err(text)?;
    if let Some(was) = written {
        return redate(c, list_day, &was, day, h);
    }
    let d = db::open(dir)?;
    let mut st = l
        .prepare("SELECT instrument, value, baseline, extra FROM predictions WHERE model = ? AND target = 'close_up_chance' AND day = ? AND value >= ? ORDER BY value DESC, instrument")
        .map_err(text)?;
    let rows: Vec<(String, f64, Option<f64>, Option<String>)> = st
        .query_map(params![FORECASTER, date_iso(list_day), STRONG], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(text)?
        .collect::<rusqlite::Result<_>>()
        .map_err(text)?;
    let (mut all, mut without) = (vec![], vec![]);
    for (symbol, chance, usual, extra) in rows.into_iter().take(TOP) {
        let x: Value = extra.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
        let n = |k: &str| x[k].as_f64().unwrap_or(f64::NAN);
        let own: Option<(f64, f64, f64)> = d
            .query_row("SELECT high, low, prev_close FROM stock_days WHERE symbol = ? AND day = ?", [&symbol, &date_iso(list_day)], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()
            .unwrap_or(None);
        let Some((high, low, before)) = own.filter(|o| o.0 >= n("close") * 0.999) else {
            without.push(symbol);
            continue;
        };
        all.push(Facts {
            symbol,
            sector: x["sector"].as_str().unwrap_or("").into(),
            rank: x["rank"].as_u64().unwrap_or(0) as usize,
            chance,
            usual: usual.unwrap_or(f64::NAN),
            move_pct: n("move_pct"),
            close: n("close"),
            high,
            low,
            atr: n("atr"),
            volume_x: n("volume_x"),
            high20: n("breakout"),
            before: Some(before),
            ..Default::default()
        });
    }
    if !without.is_empty() && all.is_empty() {
        return Err(format!("the breakout plan for {day} needs the day's highs of {}, which are not saved", without.join(", ")));
    }
    let n = write(&c, list_day, &all, h, &dcore::clock::dt_iso_seconds(now))?.unwrap_or(0);
    let left = if without.is_empty() { String::new() } else { format!(" (no day's high for {})", without.join(", ")) };
    Ok(Some(format!("breakout plan for {day}: {n} stocks{left}")))
}

/// A morning written for a day that turned out closed (Christmas 2026, before the desk knew the holidays) moves to the
/// session it is really for. The prices stand: they come from the same close.
fn redate(mut c: Connection, list_day: NaiveDate, was: &str, day: NaiveDate, h: &Holidays) -> Res<Option<String>> {
    let to = date_iso(day);
    if was >= to.as_str() {
        return Ok(None);
    }
    let tx = c.transaction().map_err(text)?;
    for (id, mut p, _) in running(&tx)?.into_iter().filter(|(_, p, s)| p.day == was && s.state == State::Waiting) {
        (p.day, p.buy_by) = (to.clone(), date_iso(session(day, VALID, h)));
        tx.execute("UPDATE plans SET day = ?, body = ? WHERE id = ?", params![to, serde_json::to_string(&p).map_err(text)?, id]).map_err(text)?;
    }
    tx.execute("UPDATE mornings SET day = ? WHERE list_day = ?", params![to, date_iso(list_day)]).map_err(text)?;
    tx.commit().map_err(text)?;
    Ok(Some(format!("the breakout plan written for {was}, a closed day, is now for {to}")))
}

// ---- following them ----------------------------------------------------------------------------------------------------------

/// After a round of quotes: every plan that waits or is held moves on. Returns how many changed their state.
pub fn follow(dir: &Path, day: NaiveDate, at: &str, prices: &HashMap<String, Look>, h: &Holidays) -> Res<usize> {
    if !path(dir).is_file() || prices.is_empty() {
        return Ok(0);
    }
    let mut c = open(dir)?;
    let tx = c.transaction().map_err(text)?;
    let mut n = 0;
    for (id, p, mut s) in running(&tx)? {
        let Some(q) = prices.get(&p.symbol) else { continue };
        let before = s.state;
        look(&p, &mut s, day, q, Some(at), h);
        n += usize::from(s.state != before);
        save(&tx, id, &s)?;
    }
    tx.execute("INSERT OR REPLACE INTO facts (key, value) VALUES ('read_at', ?)", [format!("{}T{at}", date_iso(day))]).map_err(text)?;
    tx.commit().map_err(text)?;
    Ok(n)
}

/// After the close, on finished candles up to `day`: the sessions the rounds missed, and what ends with the day.
pub fn settle(c: &Connection, bars: &ByCode, day: NaiveDate, h: &Holidays) -> Res<usize> {
    let mut n = 0;
    for (id, p, mut s) in running(c)? {
        let Some(b) = bars.get(&p.symbol) else { continue };
        let from = s.seen_day.clone().unwrap_or_else(|| p.day.clone());
        let before = s.clone();
        // the list day's close again: another one means the prices were restated since (a split, a bonus, a demerger)
        if let Some(x) = b.iter().find(|x| date_iso(x.day) == p.list_day) {
            if (x.close / p.close - 1.0).abs() > 0.02 {
                s.state = State::Void;
            }
        }
        for x in b.iter().filter(|x| date_iso(x.day) >= from && x.day <= day) {
            look(&p, &mut s, x.day, &Look { open: x.open, high: x.high, low: x.low, last: x.close }, None, h);
        }
        if s != before {
            n += usize::from(s.state != before.state);
            save(c, id, &s)?;
        }
    }
    Ok(n)
}

// ---- for the desk --------------------------------------------------------------------------------------------------------------

fn row(p: &Plan, s: &Live) -> Value {
    let mut v = serde_json::to_value(p).unwrap_or(Value::Null);
    let x = |o: Option<f64>| o.map(|x| fnum(rnd(x, 2))).unwrap_or(Value::Null);
    v["state"] = json!(s.state.word());
    v["now"] = x(s.last);
    v["day_pct"] = x(s.last.zip(s.prev_close).map(|(a, b)| (a / b - 1.0) * 100.0));
    for (k, o) in [("entry", s.entry), ("exit", s.exit), ("opened", s.opened)] {
        v[k] = x(o);
    }
    // once bought, the stop and the target count from the price paid
    if let (Some(a), Some(b)) = (s.stop, s.target) {
        (v["stop"], v["target"]) = (json!(a), json!(b));
    }
    for (k, o) in [("entry_day", &s.entry_day), ("entry_at", &s.entry_at), ("exit_day", &s.exit_day), ("exit_at", &s.exit_at), ("sell_by", &s.sell_by), ("seen_day", &s.seen_day)] {
        v[k] = json!(o);
    }
    // after the project's usual cost, 0.1% of the price for both sides
    v["result_pct"] = x(s.entry.zip(if s.state == State::Bought { s.last } else { s.exit }).map(|(a, b)| (b / a - 1.0) * 100.0 - 0.1));
    v
}

/// The newest morning's plans, the older ones still running, and the last `days` mornings with how each plan ended.
pub fn view(dir: &Path, days: usize) -> Res<Value> {
    let c = db::open_read_only(&path(dir)).ok_or("no breakout plan has been written on this machine yet")?;
    let mut st = c.prepare("SELECT list_day, day, made_at FROM mornings ORDER BY day DESC LIMIT ?").map_err(text)?;
    let mornings: Vec<(String, String, String)> = st.query_map([days.clamp(1, 400) as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(text)?.collect::<rusqlite::Result<_>>().map_err(text)?;
    let Some((list_day, day, made_at)) = mornings.first().cloned() else { return Err("no breakout plan has been written yet".into()) };
    let from = mornings.last().map(|m| m.1.clone()).unwrap_or_default();
    let mut st = c.prepare("SELECT body, live FROM plans WHERE day >= ? OR state IN ('waiting', 'bought') ORDER BY day DESC, id").map_err(text)?;
    let all: Vec<(String, String)> = st.query_map([&from], |r| Ok((r.get(0)?, r.get(1)?))).map_err(text)?.collect::<rusqlite::Result<_>>().map_err(text)?;
    let mut by: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut still = vec![];
    let (mut plans, mut bought, mut won, mut sum) = (0, 0, 0, 0.0);
    for (p, s) in all {
        let (Ok(p), Ok(s)) = (serde_json::from_str::<Plan>(&p), serde_json::from_str::<Live>(&s)) else { continue };
        let v = row(&p, &s);
        if p.day != day && !s.state.over() {
            still.push(v.clone());
        }
        if !matches!(s.state, State::Renewed | State::Void) {
            plans += 1;
            if let Some(r) = v["result_pct"].as_f64() {
                bought += 1;
                won += i32::from(r > 0.0);
                sum += r;
            }
        }
        by.entry(p.day.clone()).or_default().push(v);
    }
    let read: Option<String> = c.query_row("SELECT value FROM facts WHERE key = 'read_at'", [], |r| r.get(0)).optional().map_err(text)?;
    let mean = if bought > 0 { fnum(rnd(sum / bought as f64, 2)) } else { Value::Null };
    Ok(json!({
        "ready": true, "day": day, "list_day": list_day, "made_at": made_at, "read_at": read,
        "plans": by.get(&day).cloned().unwrap_or_default(), "running": still,
        "days": mornings.iter().map(|(l, d, _)| json!({"day": d, "list_day": l, "plans": by.get(d).cloned().unwrap_or_default()})).collect::<Vec<_>>(),
        "totals": {"mornings": mornings.len(), "with_a_plan": mornings.iter().filter(|m| by.contains_key(&m.1)).count(), "plans": plans, "bought": bought, "won": won, "mean_pct": mean},
        "rules": {"least_chance": STRONG, "valid_sessions": VALID, "hold_sessions": HOLD, "stop_atr": STOP, "target_atr": TARGET, "late_atr": CHASE},
    }))
}
