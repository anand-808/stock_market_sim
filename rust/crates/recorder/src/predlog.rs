//! The prediction log: every model's every prediction in one place, scored once what it was about has happened.
//!
//! `<recorder folder>/predictions.db`, table `predictions`, one row a prediction. Three kinds:
//!
//! * `number`: a value (and often a range) for something measured later. `error` = predicted less actual.
//! * `chance`: a probability of a yes/no. `actual` is 1 or 0, `error` = the chance less that.
//! * `class`: a label (a regime, "take" or "skip"). `actual` is what followed, so the labels can be compared;
//!   there is no error.
//!
//! `baseline` is what a simple rule would have said (yesterday's price, the last 20 days' volatility, how often it
//! usually happens): a model that is no closer than its baseline adds nothing. `source` is `live` when the
//! prediction was made before what it is about, and `replay` when a model was run on past days.
//!
//! The first prediction for a reference stands: logging it again changes nothing, so a score is never of a
//! prediction improved after the fact. Nothing in the desk reads a trade decision from here.

use std::path::{Path, PathBuf};

use dcore::clock::{date_iso, parse_date, trading_days};
use dcore::pyjson::fnum;
use dcore::Holidays;
use rusqlite::types::ToSql;
use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};

use crate::{fin, rnd, text, Res};

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS predictions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    day TEXT NOT NULL,            -- the trading day it was made on (its data runs to here)
    made_at TEXT NOT NULL,
    source TEXT NOT NULL DEFAULT 'live',  -- live or replay
    model TEXT NOT NULL,
    version TEXT NOT NULL DEFAULT '',     -- when the model was trained, or its own version
    instrument TEXT NOT NULL,     -- NIFTY, BANKNIFTY, ..., or a stock
    ref TEXT NOT NULL,            -- tells apart several of one day (a contract, a signal, a horizon)
    target TEXT NOT NULL,         -- what is predicted, see `target_text`
    horizon TEXT,                 -- in words
    sessions INTEGER,             -- trading days it looks ahead, when that is what it does
    due TEXT,                     -- the day it can be scored, when known
    kind TEXT NOT NULL,           -- number, chance or class
    value REAL, lo REAL, hi REAL,
    band REAL,                    -- the share of outcomes lo..hi should hold (0.9)
    level REAL,                   -- the threshold a chance is about, in the target's unit
    label TEXT,
    confidence REAL,              -- 0 to 1, where the model gives one
    unit TEXT,
    baseline REAL,
    extra TEXT,                   -- JSON: what went in, for fine-tuning
    status TEXT NOT NULL DEFAULT 'open',  -- open, scored, or lost (what it needs was never recorded)
    actual REAL, error REAL, inside INTEGER, baseline_error REAL,
    scored_at TEXT, note TEXT,
    work TEXT,                    -- how far the scoring of an open one has got
    UNIQUE (model, instrument, target, ref, version)
);
CREATE INDEX IF NOT EXISTS predictions_open ON predictions (status, instrument, model) WHERE status = 'open';
CREATE INDEX IF NOT EXISTS predictions_day ON predictions (model, instrument, day);
";

pub fn path(dir: &Path) -> PathBuf {
    dir.join("predictions.db")
}

pub fn open(dir: &Path) -> Res<Connection> {
    std::fs::create_dir_all(dir).map_err(text)?;
    let c = dcore::backends::open_sqlite(&path(dir).to_string_lossy()).map_err(text)?;
    c.execute_batch(SCHEMA).map_err(text)?;
    Ok(c)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Is {
    #[default]
    Number,
    Chance,
    Class,
}

impl Is {
    pub fn word(self) -> &'static str {
        match self {
            Is::Number => "number",
            Is::Chance => "chance",
            Is::Class => "class",
        }
    }
    fn parse(t: &str) -> Option<Is> {
        [Is::Number, Is::Chance, Is::Class].into_iter().find(|k| k.word() == t)
    }
}

/// One prediction to log. Unknown numbers are NaN.
#[derive(Clone, Debug)]
pub struct Prediction {
    pub day: String,
    pub made_at: String,
    pub live: bool,
    pub model: String,
    pub version: String,
    pub instrument: String,
    pub reference: String,
    pub target: String,
    pub horizon: String,
    pub sessions: Option<i64>,
    pub due: Option<String>,
    pub is: Is,
    pub value: f64,
    pub lo: f64,
    pub hi: f64,
    pub band: f64,
    pub level: f64,
    pub label: Option<String>,
    pub confidence: f64,
    pub unit: String,
    pub baseline: f64,
    pub extra: Value,
}

impl Prediction {
    pub fn new(day: &str, model: &str, instrument: &str, target: &str, is: Is, value: f64) -> Prediction {
        Prediction {
            day: day.into(),
            made_at: day.into(),
            live: true,
            model: model.into(),
            version: String::new(),
            instrument: instrument.into(),
            reference: day.into(),
            target: target.into(),
            horizon: String::new(),
            sessions: None,
            due: None,
            is,
            value,
            lo: f64::NAN,
            hi: f64::NAN,
            band: f64::NAN,
            level: f64::NAN,
            label: None,
            confidence: f64::NAN,
            unit: String::new(),
            baseline: f64::NAN,
            extra: Value::Null,
        }
    }

    /// From one JSON object, for models that run outside the desk (the stock forecaster, a notebook). Needed: day,
    /// model, instrument, target, and value (or label for a class). A chance must be 0 to 1.
    pub fn from_json(v: &Value) -> Res<Prediction> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::trim).filter(|x| !x.is_empty());
        let n = |k: &str| v.get(k).and_then(Value::as_f64).unwrap_or(f64::NAN);
        let need = |k: &str| s(k).ok_or_else(|| format!("no {k}"));
        let day = need("day")?;
        parse_date(day).filter(|_| day.len() == 10).ok_or_else(|| format!("day {day:?} is not YYYY-MM-DD"))?;
        let is = match s("kind") {
            Some(k) => Is::parse(k).ok_or_else(|| format!("kind {k:?} is not number, chance or class"))?,
            None => Is::Number,
        };
        let value = n("value");
        let mut p = Prediction::new(day, need("model")?, need("instrument")?, need("target")?, is, value);
        match is {
            Is::Class => {
                need("label")?;
            }
            Is::Chance if !(0.0..=1.0).contains(&value) => return Err(format!("a chance of {value} is not between 0 and 1")),
            _ if !value.is_finite() => return Err("no value".into()),
            _ => {}
        }
        p.made_at = need("made_at")?.into();
        p.live = match s("source").unwrap_or("live") {
            "live" => true,
            "replay" => false,
            o => return Err(format!("source {o:?} is not live or replay")),
        };
        p.version = s("version").unwrap_or("").into();
        p.sessions = v.get("sessions").and_then(Value::as_i64).filter(|x| *x > 0);
        p.reference = match (s("ref"), p.sessions) {
            (Some(r), _) => r.into(),
            (None, Some(k)) => format!("{day} +{k}"),
            (None, None) => day.into(),
        };
        p.horizon = s("horizon").map(str::to_string).unwrap_or_else(|| p.sessions.map(|k| days_text(k as usize)).unwrap_or_default());
        p.due = s("due").map(str::to_string);
        (p.lo, p.hi, p.band, p.level) = (n("lo"), n("hi"), n("band"), n("level"));
        if p.lo > p.hi {
            return Err("lo is above hi".into());
        }
        p.label = s("label").map(str::to_string);
        p.confidence = n("confidence");
        p.unit = s("unit").unwrap_or("").into();
        p.baseline = n("baseline");
        p.extra = v.get("extra").cloned().unwrap_or(Value::Null);
        Ok(p)
    }
}

pub fn days_text(k: usize) -> String {
    if k == 1 { "1 trading day".into() } else { format!("{k} trading days") }
}

/// Logs one prediction; false when it was there already (the first one stands).
pub fn log(c: &Connection, p: &Prediction) -> Res<bool> {
    let extra = if p.extra.is_null() { None } else { Some(p.extra.to_string()) };
    let none = |t: &str| if t.is_empty() { None } else { Some(t.to_string()) };
    let r6 = |x: f64| fin(rnd(x, 6));
    let n = c
        .prepare_cached(
            "INSERT OR IGNORE INTO predictions (day, made_at, source, model, version, instrument, ref, target, horizon, sessions, due, \
             kind, value, lo, hi, band, level, label, confidence, unit, baseline, extra) \
             VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        )
        .and_then(|mut st| {
            st.execute(params![
                p.day,
                p.made_at,
                if p.live { "live" } else { "replay" },
                p.model,
                p.version,
                p.instrument,
                p.reference,
                p.target,
                none(&p.horizon),
                p.sessions,
                p.due,
                p.is.word(),
                r6(p.value),
                r6(p.lo),
                r6(p.hi),
                fin(p.band),
                fin(p.level),
                p.label,
                r6(p.confidence),
                none(&p.unit),
                r6(p.baseline),
                extra
            ])
        })
        .map_err(text)?;
    Ok(n > 0)
}

/// A prediction still waiting for its outcome.
#[derive(Clone, Debug)]
pub struct Open {
    pub id: i64,
    pub day: String,
    pub reference: String,
    pub target: String,
    pub is: Is,
    pub value: f64,
    pub lo: f64,
    pub hi: f64,
    pub level: f64,
    pub baseline: f64,
    pub sessions: Option<i64>,
    pub extra: Value,
    pub work: Value,
}

/// The open ones that match `where_` (SQL on the table's columns), oldest first.
pub fn open_ones(c: &Connection, where_: &str, args: &[&dyn ToSql]) -> Res<Vec<Open>> {
    let sql = format!(
        "SELECT id, day, ref, target, kind, value, lo, hi, level, baseline, sessions, extra, work FROM predictions \
         WHERE status = 'open' AND {where_} ORDER BY id"
    );
    let mut st = c.prepare(&sql).map_err(text)?;
    let js = |t: Option<String>| t.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    let rows = st
        .query_map(args, |r| {
            let x = |i: usize| -> rusqlite::Result<f64> { Ok(r.get::<_, Option<f64>>(i)?.unwrap_or(f64::NAN)) };
            Ok(Open {
                id: r.get(0)?,
                day: r.get(1)?,
                reference: r.get(2)?,
                target: r.get(3)?,
                is: Is::parse(&r.get::<_, String>(4)?).unwrap_or_default(),
                value: x(5)?,
                lo: x(6)?,
                hi: x(7)?,
                level: x(8)?,
                baseline: x(9)?,
                sessions: r.get(10)?,
                extra: js(r.get(11)?),
                work: js(r.get(12)?),
            })
        })
        .map_err(text)?;
    rows.collect::<rusqlite::Result<_>>().map_err(text)
}

/// Writes the outcome of an open prediction and its error.
pub fn score(c: &Connection, o: &Open, actual: f64, note: Option<&str>, at: &str) -> Res<()> {
    let err = |x: f64| if o.is == Is::Class { None } else { fin(rnd(x - actual, 6)) };
    let inside = (o.lo.is_finite() && o.hi.is_finite()).then_some(o.lo <= actual && actual <= o.hi);
    c.prepare_cached(
        "UPDATE predictions SET status = 'scored', actual = ?, error = ?, inside = ?, baseline_error = ?, note = ?, scored_at = ?, \
         work = NULL WHERE id = ? AND status = 'open'",
    )
    .and_then(|mut st| st.execute(params![fin(rnd(actual, 6)), err(o.value), inside, err(o.baseline), note, at, o.id]))
    .map_err(text)?;
    Ok(())
}

/// What it needs was never recorded: it stays in the log and out of the scores.
pub fn lose(c: &Connection, id: i64, why: &str, at: &str) -> Res<()> {
    c.execute("UPDATE predictions SET status = 'lost', note = ?, scored_at = ?, work = NULL WHERE id = ? AND status = 'open'", params![why, at, id])
        .map_err(text)?;
    Ok(())
}

pub fn save_work(c: &Connection, id: i64, work: &Value) -> Res<()> {
    c.execute("UPDATE predictions SET work = ? WHERE id = ?", params![work.to_string(), id]).map_err(text)?;
    Ok(())
}

// ---- targets any model can use -----------------------------------------------------------------------------------

/// One day of an instrument, as moves in percent from the close before it.
#[derive(Clone, Debug, PartialEq)]
pub struct Move {
    pub day: String,
    pub high: f64,
    pub low: f64,
    pub close: f64,
}

/// The targets scored from an instrument's daily prices, for any model that names `sessions`:
/// `move_pct` (close to close), `max_up_pct` and `max_down_pct` (the best and worst price on the way),
/// and the chances `up_chance` (the move ends at `level` percent or more), `down_chance` (at `level` or less),
/// `touch_up_chance`, `touch_down_chance` (it gets there on the way).
pub const MOVE_TARGETS: [&str; 7] =
    ["move_pct", "max_up_pct", "max_down_pct", "up_chance", "down_chance", "touch_up_chance", "touch_down_chance"];

/// The outcome of `target` from the close of day `from` over the days in `next`. The day's moves are chained, so
/// a split or bonus (which changes the previous close the exchange gives) does not look like a fall.
pub fn move_outcome(target: &str, level: f64, next: &[Move]) -> Option<f64> {
    let (mut base, mut up, mut down) = (1.0, f64::NEG_INFINITY, f64::INFINITY);
    for m in next {
        if ![m.high, m.low, m.close].iter().all(|x| x.is_finite()) {
            return None;
        }
        up = f64::max(up, base * (1.0 + m.high / 100.0));
        down = f64::min(down, base * (1.0 + m.low / 100.0));
        base *= 1.0 + m.close / 100.0;
    }
    let pct = |x: f64| (x - 1.0) * 100.0;
    let yes = |b: bool| level.is_finite().then_some(b as i64 as f64);
    match target {
        "move_pct" => Some(pct(base)),
        "max_up_pct" => Some(pct(up)),
        "max_down_pct" => Some(pct(down)),
        "up_chance" => yes(pct(base) >= level),
        "down_chance" => yes(pct(base) <= level),
        "touch_up_chance" => yes(pct(up) >= level),
        "touch_down_chance" => yes(pct(down) <= level),
        _ => None,
    }
}

/// Scores one instrument's open predictions of [`MOVE_TARGETS`] from its days (oldest first). `sure` is the last
/// day whose prices are final. With `holidays`, a prediction whose days are not all there is given up rather than
/// scored on the wrong ones. Returns (scored, lost).
pub fn score_moves(c: &Connection, instrument: &str, days: &[Move], sure: &str, holidays: Option<&Holidays>, at: &str) -> Res<(usize, usize)> {
    let (mut scored, mut lost) = (0, 0);
    let list = MOVE_TARGETS.map(|t| format!("'{t}'")).join(",");
    for o in open_ones(c, &format!("instrument = ? AND sessions IS NOT NULL AND target IN ({list})"), &[&instrument])? {
        let k = o.sessions.unwrap_or(1).max(1) as usize;
        let next: Vec<Move> = days.iter().filter(|m| m.day > o.day && m.day.as_str() <= sure).take(k).cloned().collect();
        let whole = |h: &Holidays| match (parse_date(&o.day), next.last().and_then(|m| parse_date(&m.day))) {
            (Some(a), Some(b)) => trading_days(a.succ_opt().unwrap_or(a), b, h).len() <= next.len(),
            _ => true,
        };
        if !holidays.is_none_or(whole) {
            lose(c, o.id, "a day's prices were not recorded", at)?;
            lost += 1;
        } else if next.len() == k {
            match move_outcome(&o.target, o.level, &next) {
                Some(x) => {
                    score(c, &o, x, None, at)?;
                    scored += 1;
                }
                None => {
                    lose(c, o.id, "a day's prices are missing", at)?;
                    lost += 1;
                }
            }
        }
    }
    Ok((scored, lost))
}

/// What a target is, for people.
pub fn target_text(target: &str) -> &'static str {
    match target {
        "vol_to_expiry" => "volatility until the expiry, % a year",
        "regime" => "the market's regime; followed by the next day's move, % either way",
        "fall_vol" => "volatility of the day after a fall, as a multiple of before",
        "fall_vix" => "VIX change on the day after a fall, points",
        "gap_pct" => "the next open against the close, %",
        "gap_half_chance" => "chance that the next open is 0.5% or more away",
        "gap_one_chance" => "chance that the next open is 1% or more away",
        "open_price" => "an option's first price of the day, Rs",
        "ret1_pct" => "the next close, %",
        "lo1_pct" => "the next day's low, %",
        "hi1_pct" => "the next day's high, %",
        "dn5_pct" => "the lowest close in 5 days, %",
        "up5_pct" => "the highest close in 5 days, %",
        "lo5_pct" => "the lowest price in 5 days, %",
        "hi5_pct" => "the highest price in 5 days, %",
        "big1_chance" => "chance of a next day beyond 2 usual days' moves",
        "long_stop_chance" => "chance that the standard bought trade hits its stop in 5 days",
        "long_target_chance" => "chance that the standard bought trade hits its target in 5 days",
        "long_tail_chance" => "chance that the standard bought trade loses over twice its stop",
        "short_stop_chance" => "chance that the standard sold trade hits its stop in 5 days",
        "short_target_chance" => "chance that the standard sold trade hits its target in 5 days",
        "short_tail_chance" => "chance that the standard sold trade loses over twice its stop",
        "filter" => "the chart filter's word on a trade; followed by the trade's result in R",
        "signal_r" => "a signal's result in R, the model's best way to trade it",
        "choice_r" => "a signal's result in R, the other ways to trade it",
        "credit_pick_pct" => "the ranker's pick, its result in % of the capital tied up",
        "credit_pct" => "a credit trade the ranker passed over, its result in % of the capital tied up",
        "trade_r" => "a trade the desk's books took, its result in R",
        "move_pct" => "the move over the days ahead, close to close, %",
        "max_up_pct" => "the highest price over the days ahead, %",
        "max_down_pct" => "the lowest price over the days ahead, %",
        "up_chance" => "chance that the move ends at the level or above",
        "down_chance" => "chance that the move ends at the level or below",
        "touch_up_chance" => "chance that the price reaches the level above on the way",
        "touch_down_chance" => "chance that the price reaches the level below on the way",
        "close_up_chance" => "chance that a close in the days ahead is at the level or above",
        "close_down_chance" => "chance that a close in the days ahead is at the level or below",
        "pick_r" => "a picked stock; followed by the standard trade's result in R, on the stock's price",
        _ => "",
    }
}

// ---- how good the models are ---------------------------------------------------------------------------------------

#[derive(Default)]
struct Acc {
    n: usize,
    abs: f64,
    sum: f64,
    sq: f64,
    banded: usize,
    inside: usize,
    band: f64,
    base_n: usize,
    base_abs: f64,
    base_sq: f64,
    /// the model's own errors on the rows that have a baseline, for a fair comparison
    with_abs: f64,
    with_sq: f64,
    said: f64,
    came: f64,
}

struct Scored {
    day: String,
    value: f64,
    actual: f64,
    error: f64,
    inside: Option<bool>,
    band: f64,
    base: f64,
}

impl Acc {
    fn add(&mut self, r: &Scored) {
        self.n += 1;
        self.abs += r.error.abs();
        self.sum += r.error;
        self.sq += r.error * r.error;
        self.said += r.value;
        self.came += r.actual;
        if let Some(i) = r.inside {
            self.banded += 1;
            self.inside += i as usize;
            self.band += if r.band.is_finite() { r.band } else { 0.0 };
        }
        if r.base.is_finite() {
            self.base_n += 1;
            self.base_abs += r.base.abs();
            self.base_sq += r.base * r.base;
            self.with_abs += r.error.abs();
            self.with_sq += r.error * r.error;
        }
    }
    fn json(&self, is: Is) -> Map<String, Value> {
        let mut m = Map::new();
        let n = self.n.max(1) as f64;
        let r = |x: f64| fnum(rnd(x, 4));
        m.insert("n".into(), json!(self.n));
        if self.n == 0 {
            return m;
        }
        m.insert("mean_predicted".into(), r(self.said / n));
        m.insert("mean_actual".into(), r(self.came / n));
        m.insert("bias".into(), r(self.sum / n));
        let (own, base) = if is == Is::Chance {
            m.insert("brier".into(), r(self.sq / n));
            (self.with_sq, self.base_sq)
        } else {
            m.insert("mae".into(), r(self.abs / n));
            m.insert("rmse".into(), r((self.sq / n).sqrt()));
            (self.with_abs, self.base_abs)
        };
        if self.base_n > 0 {
            m.insert("baseline_n".into(), json!(self.base_n));
            m.insert(if is == Is::Chance { "baseline_brier" } else { "baseline_mae" }.into(), r(base / self.base_n as f64));
            // above 0: closer than the simple rule
            m.insert("skill".into(), if base > 0.0 { r(1.0 - own / base) } else { Value::Null });
        }
        if self.banded > 0 {
            m.insert("in_range".into(), r(self.inside as f64 / self.banded as f64));
            m.insert("range_should_hold".into(), if self.band > 0.0 { r(self.band / self.banded as f64) } else { Value::Null });
        }
        m
    }
}

/// Which predictions a page asks for.
#[derive(Clone, Debug, Default)]
pub struct Filter {
    pub model: Option<String>,
    pub instrument: Option<String>,
    pub target: Option<String>,
    pub source: Option<String>,
    pub status: Option<String>,
    /// the first and last day
    pub from: Option<String>,
    pub to: Option<String>,
}

impl Filter {
    fn sql(&self) -> (String, Vec<String>) {
        let (mut w, mut a) = (vec!["1".to_string()], vec![]);
        for (col, op, v) in [
            ("model", "=", &self.model),
            ("instrument", "=", &self.instrument),
            ("target", "=", &self.target),
            ("source", "=", &self.source),
            ("status", "=", &self.status),
            ("day", ">=", &self.from),
            ("day", "<=", &self.to),
        ] {
            if let Some(v) = v {
                w.push(format!("{col} {op} ?"));
                a.push(v.clone());
            }
        }
        (w.join(" AND "), a)
    }
}

/// The last this many days with scores are "recent"; what came before them is what they are held against.
pub const RECENT_DAYS: usize = 20;

/// One row per model, version, instrument, target and source: how many, how far off, against the simple rule, how
/// often inside its range; the same for the last [`RECENT_DAYS`] days, and how much worse or better those are.
pub fn summary(c: &Connection, f: &Filter) -> Res<Vec<Value>> {
    let (w, args) = f.sql();
    let mut st = c
        .prepare(&format!(
            "SELECT model, instrument, target, source, version, kind, unit, COUNT(*), SUM(status = 'open'), SUM(status = 'lost'), \
             MIN(day), MAX(day), MAX(made_at) FROM predictions WHERE {w} \
             GROUP BY model, instrument, target, source, version ORDER BY model, instrument, target, source, MIN(day)"
        ))
        .map_err(text)?;
    type Group = ([String; 5], String, Option<String>, i64, i64, i64, String, String, String);
    let groups: Vec<Group> = st
        .query_map(rusqlite::params_from_iter(&args), |r| {
            Ok(([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?], r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?, r.get(11)?, r.get(12)?))
        })
        .map_err(text)?
        .collect::<rusqlite::Result<_>>()
        .map_err(text)?;
    let mut rows = c
        .prepare(&format!(
            "SELECT day, value, actual, error, inside, band, baseline_error, label FROM predictions WHERE {w} AND status = 'scored' \
             AND model = ? AND instrument = ? AND target = ? AND source = ? AND version = ? ORDER BY day"
        ))
        .map_err(text)?;
    let mut out = vec![];
    for (key, kind, unit, n, open, lost, first, last, made) in groups {
        let is = Is::parse(&kind).unwrap_or_default();
        let all: Vec<&String> = args.iter().chain(key.iter()).collect();
        let got: Vec<(Scored, Option<String>)> = rows
            .query_map(rusqlite::params_from_iter(all), |r| {
                let x = |i: usize| -> rusqlite::Result<f64> { Ok(r.get::<_, Option<f64>>(i)?.unwrap_or(f64::NAN)) };
                Ok((
                    Scored { day: r.get(0)?, value: x(1)?, actual: x(2)?, error: x(3)?, inside: r.get(4)?, band: x(5)?, base: x(6)? },
                    r.get(7)?,
                ))
            })
            .map_err(text)?
            .collect::<rusqlite::Result<_>>()
            .map_err(text)?;
        let mut m = Map::new();
        for (k, v) in ["model", "instrument", "target", "source", "version"].iter().zip(&key) {
            m.insert((*k).into(), json!(v));
        }
        m.insert("about".into(), json!(target_text(&key[2])));
        m.insert("kind".into(), json!(kind));
        m.insert("unit".into(), json!(unit));
        m.insert("predictions".into(), json!(n));
        m.insert("open".into(), json!(open));
        m.insert("not_scored".into(), json!(lost));
        m.insert("first_day".into(), json!(first));
        m.insert("last_day".into(), json!(last));
        m.insert("last_made_at".into(), json!(made));
        if is == Is::Class {
            let mut labels: std::collections::BTreeMap<String, (usize, f64)> = Default::default();
            for (r, l) in &got {
                let e = labels.entry(l.clone().unwrap_or_default()).or_default();
                e.0 += 1;
                e.1 += r.actual;
            }
            m.insert("scored".into(), json!({"n": got.len()}));
            m.insert(
                "labels".into(),
                Value::Array(labels.iter().map(|(l, (n, s))| json!({"label": l, "n": n, "mean_actual": fnum(rnd(s / *n as f64, 4))})).collect()),
            );
        } else {
            let mut days: Vec<&str> = got.iter().map(|g| g.0.day.as_str()).collect();
            days.dedup();
            let cut = days.len().checked_sub(RECENT_DAYS).map(|i| days[i].to_string());
            let (mut whole, mut recent, mut before) = (Acc::default(), Acc::default(), Acc::default());
            for (r, _) in &got {
                whole.add(r);
                if cut.as_ref().is_none_or(|c| r.day >= *c) { recent.add(r) } else { before.add(r) }
            }
            m.insert("scored".into(), Value::Object(whole.json(is)));
            m.insert("recent".into(), Value::Object(recent.json(is)));
            m.insert("before".into(), Value::Object(before.json(is)));
            let loss = |a: &Acc| if is == Is::Chance { a.sq / a.n as f64 } else { a.abs / a.n as f64 };
            // 1.0: the recent errors are the size of the earlier ones; 1.3: 30% larger
            let ratio = if before.n >= RECENT_DAYS && recent.n > 0 && loss(&before) > 0.0 { fnum(rnd(loss(&recent) / loss(&before), 3)) } else { Value::Null };
            m.insert("recent_error_ratio".into(), ratio);
        }
        out.push(Value::Object(m));
    }
    Ok(out)
}

const COLUMNS: [&str; 30] = [
    "id", "day", "made_at", "source", "model", "version", "instrument", "ref", "target", "horizon", "sessions", "due", "kind", "value", "lo",
    "hi", "band", "level", "label", "confidence", "unit", "baseline", "extra", "status", "actual", "error", "inside", "baseline_error",
    "scored_at", "note",
];

/// The predictions themselves, newest first. `before` pages back from an id.
pub fn rows(c: &Connection, f: &Filter, before: Option<i64>, limit: usize) -> Res<Vec<Value>> {
    let (mut w, args) = f.sql();
    if let Some(b) = before {
        w += &format!(" AND id < {b}");
    }
    let mut st = c.prepare(&format!("SELECT {} FROM predictions WHERE {w} ORDER BY id DESC LIMIT {limit}", COLUMNS.join(", "))).map_err(text)?;
    let got = st
        .query_map(rusqlite::params_from_iter(&args), |r| {
            let mut m = Map::new();
            for (i, k) in COLUMNS.iter().enumerate() {
                let v = match r.get_ref(i)? {
                    rusqlite::types::ValueRef::Null | rusqlite::types::ValueRef::Blob(_) => Value::Null,
                    rusqlite::types::ValueRef::Integer(n) if *k == "inside" => json!(n != 0),
                    rusqlite::types::ValueRef::Integer(n) => json!(n),
                    rusqlite::types::ValueRef::Real(x) => fnum(x),
                    rusqlite::types::ValueRef::Text(t) => {
                        let t = String::from_utf8_lossy(t);
                        if *k == "extra" { serde_json::from_str(&t).unwrap_or(Value::Null) } else { json!(t) }
                    }
                };
                m.insert((*k).into(), v);
            }
            Ok(Value::Object(m))
        })
        .map_err(text)?;
    got.collect::<rusqlite::Result<_>>().map_err(text)
}

/// The day `n` calendar days before `day`.
pub fn days_before(day: &str, n: i64) -> String {
    parse_date(day).map(|d| date_iso(d - chrono::Duration::days(n))).unwrap_or_default()
}
