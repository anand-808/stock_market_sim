//! The live movers: which liquid NSE stocks are up 4% or more right now, whether they keep going, and what became of
//! the earlier ones.
//!
//! The breakout plan (`plan.rs`) only knows the F&O stocks and only what a model says the evening before. Most stocks
//! that rise 5% or 10% in a day are not among them (10 to 23 Dec 2026: 18 of 266), and none of those 18 stood out the
//! evening before. So this looks during the day instead, at every liquid stock (LIVE_MOVERS.md).
//!
//! * `round`: every two and a half minutes the job `movers` reads the price of each liquid stock (about 1,200, three
//!   or four calls). One that is up `FLAG` percent gets a row for the day and is followed to the close.
//! * `close`: after the close it reads every NSE equity once, writes how the day's rows ended, and brings each stock's
//!   usual day's trade (rupees, 20 days) up to date, which decides tomorrow's list.
//!
//! **Information only.** Nothing here opens a trade in any book and no order can come from it: in tests, buying such a
//! stock when it shows up made about nothing.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use chrono::{NaiveDate, Timelike};
use dcore::clock::{date_iso, dt_iso_seconds, Dt};
use dcore::pyjson::fnum;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::master::Equity;
use crate::net::Fetch;
use crate::quotes::{self, Quote, Refused, BATCH, PACE};
use crate::{db, fin, rnd, text, views, Res};

/// Up this many percent on the day: on the list.
pub const FLAG: f64 = 4.0;
/// Up this many percent at the close: a real mover, as Anand counts them; `BIG` the bigger ones.
pub const REAL: f64 = 5.0;
pub const BIG: f64 = 10.0;
/// A stock is liquid when this much is usually traded in a day (Rs 5 crore), and costs at least `CHEAP`.
pub const LIQUID: f64 = 5e7;
pub const CHEAP: f64 = 10.0;
/// Days in the usual day's trade.
const USUAL: i64 = 20;
/// An open this far (percent) above the last close is a changed share, not a move.
const ODD: f64 = 30.0;
/// Seconds between rounds, and when they start after the five-minute mark: clear of the desk's chain capture (at the
/// mark), the stock algo's looks (20 seconds past each minute) and the option quotes (from 40 seconds past the mark).
pub const EVERY: i64 = 150;
pub const OFFSET: i64 = 90;
/// The tested time of day: a stock up `FLAG` percent an hour after the open.
const HOUR: (u32, u32) = (10, 15);

/// Usual day's trade of the liquid NSE stocks on 23 Dec 2026 (rupees lakh), for the first day; the job keeps its own after.
const SEED: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/trained/stocks/liquid.csv"));
const SECTORS: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/trained/stocks/sectors.csv"));

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS usual (
    symbol TEXT PRIMARY KEY,
    value REAL NOT NULL,        -- rupees traded in a usual day
    days INTEGER NOT NULL,      -- how many days that is made of, 20 at most
    day TEXT);                  -- the last one
CREATE TABLE IF NOT EXISTS days (
    day TEXT PRIMARY KEY,
    first_at TEXT NOT NULL, read_at TEXT NOT NULL,  -- the first and the latest round
    rounds INTEGER NOT NULL, stocks INTEGER NOT NULL,
    closed INTEGER NOT NULL DEFAULT 0,              -- 1: the closing prices are in
    up5 INTEGER, up10 INTEGER);                     -- liquid stocks that closed up 5% and 10%
CREATE TABLE IF NOT EXISTS moves (
    day TEXT NOT NULL, symbol TEXT NOT NULL, name TEXT NOT NULL,
    fno INTEGER NOT NULL, usual REAL NOT NULL,
    prev REAL NOT NULL, open REAL,
    at TEXT NOT NULL, price REAL NOT NULL,          -- when it was first seen up 4%, and its price then
    hour REAL,                                      -- its price at 10:15
    high REAL NOT NULL, last REAL NOT NULL, value REAL,
    top REAL,                                       -- the day's price limit
    locked INTEGER NOT NULL DEFAULT 0,              -- 1: at the limit with no seller
    PRIMARY KEY (day, symbol));
";

pub fn path(dir: &Path) -> PathBuf {
    dir.join("movers.db")
}

pub fn open(dir: &Path) -> Res<Connection> {
    std::fs::create_dir_all(dir).map_err(text)?;
    let c = dcore::backends::open_sqlite(&path(dir).to_string_lossy()).map_err(text)?;
    c.execute_batch(SCHEMA).map_err(text)?;
    if c.query_row("SELECT 1 FROM usual LIMIT 1", [], |_| Ok(())).optional().map_err(text)?.is_none() {
        let tx = c.unchecked_transaction().map_err(text)?;
        for l in SEED.lines().skip(1) {
            let mut p = l.split(',');
            let (Some(s), Some(v), Some(n)) = (p.next(), p.next().and_then(|x| x.parse::<f64>().ok()), p.next().and_then(|x| x.parse::<i64>().ok())) else { continue };
            tx.execute("INSERT OR IGNORE INTO usual (symbol, value, days) VALUES (?, ?, ?)", params![s, v * 1e5, n]).map_err(text)?;
        }
        tx.commit().map_err(text)?;
    }
    Ok(c)
}

/// One stock to look at.
#[derive(Clone, Debug, PartialEq)]
pub struct Watch {
    pub symbol: String,
    pub code: String,
    pub name: String,
    pub fno: bool,
    pub usual: f64,
}

/// The day's liquid stocks, out of all that are listed.
pub fn liquid(c: &Connection, listed: &[Equity], fno: &dyn Fn(&str) -> bool) -> Res<Vec<Watch>> {
    let mut st = c.prepare("SELECT symbol, value FROM usual WHERE value >= ?").map_err(text)?;
    let usual: HashMap<String, f64> = st.query_map([LIQUID], |r| Ok((r.get(0)?, r.get(1)?))).map_err(text)?.collect::<rusqlite::Result<_>>().map_err(text)?;
    Ok(listed
        .iter()
        .filter_map(|e| {
            let u = *usual.get(&e.symbol)?;
            Some(Watch { symbol: e.symbol.clone(), code: e.code.clone(), name: e.name.clone(), fno: fno(&e.symbol), usual: u })
        })
        .collect())
}

/// The F&O stocks: those the option quotes last recorded here, or the stock models' list.
pub fn fno_stocks(recorder: &Connection) -> std::collections::HashSet<String> {
    let read = || -> rusqlite::Result<std::collections::HashSet<String>> {
        recorder.prepare("SELECT symbol FROM stock_days WHERE day = (SELECT MAX(day) FROM stock_days)")?.query_map([], |r| r.get(0))?.collect()
    };
    match read() {
        Ok(s) if s.len() > 100 => s,
        _ => SECTORS.lines().skip(1).filter_map(|l| l.split(',').next()).map(str::to_string).collect(),
    }
}

/// What a quote says of a stock's day; None when it cannot be right or there is none yet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seen {
    pub prev: f64,
    pub open: f64,
    pub high: f64,
    pub last: f64,
    pub value: f64,
    pub top: f64,
    pub locked: bool,
}

impl Seen {
    pub fn of(q: &Quote) -> Option<Seen> {
        let (prev, last) = (q.prev_close.0, q.live_price.0);
        if !(prev > 0.0 && last > 0.0) {
            return None;
        }
        let open = q.day_open.0;
        if open > 0.0 && (open / prev - 1.0) * 100.0 > ODD {
            return None;
        }
        let high = if q.day_high.0 >= last { q.day_high.0 } else { last };
        let (bid, ask, _, _) = q.best();
        let top = q.upper_circuit.0;
        let at_top = if top > 0.0 { last >= top - 0.001 } else { last >= high };
        Some(Seen { prev, open, high, last, value: q.volume.0 * last, top, locked: at_top && bid.is_finite() && !ask.is_finite() })
    }
    pub fn pct(&self) -> f64 {
        (self.last / self.prev - 1.0) * 100.0
    }
}

/// Writes one round's prices: a new row for a stock that is up enough, the latest price for the rows there are.
pub fn write(c: &Connection, now: &Dt, w: &[Watch], seen: &HashMap<String, Seen>) -> Res<usize> {
    let (day, hm) = (date_iso(now.date_naive()), now.format("%H:%M").to_string());
    let hour = now.time().hour() == HOUR.0 && (HOUR.1..HOUR.1 + 10).contains(&now.time().minute());
    let tx = c.unchecked_transaction().map_err(text)?;
    let mut have: HashMap<String, f64> = HashMap::new();
    {
        let mut st = tx.prepare("SELECT symbol, prev FROM moves WHERE day = ?").map_err(text)?;
        for r in st.query_map([&day], |r| Ok((r.get(0)?, r.get(1)?))).map_err(text)? {
            let (s, p) = r.map_err(text)?;
            have.insert(s, p);
        }
    }
    for x in w {
        let Some(s) = seen.get(&x.code) else { continue };
        // just after the open the broker can still give the day before: its close was another one, so start again
        let mut there = have.get(&x.symbol).copied();
        if there.is_some_and(|p| (p / s.prev - 1.0).abs() > 1e-4) {
            tx.execute("DELETE FROM moves WHERE day = ? AND symbol = ?", params![day, x.symbol]).map_err(text)?;
            there = None;
        }
        if there.is_none() {
            if s.pct() < FLAG || s.prev < CHEAP {
                continue;
            }
            tx.execute(
                "INSERT INTO moves (day, symbol, name, fno, usual, prev, open, at, price, high, last) VALUES (?,?,?,?,?,?,?,?,?,?,?)",
                params![day, x.symbol, x.name, x.fno, x.usual, s.prev, fin(s.open), hm, s.last, s.high, s.last],
            )
            .map_err(text)?;
        }
        tx.execute(
            "UPDATE moves SET open = COALESCE(?, open), high = MAX(high, ?), last = ?, value = COALESCE(?, value), top = COALESCE(?, top), locked = ?, hour = CASE WHEN ? THEN COALESCE(hour, ?) ELSE hour END WHERE day = ? AND symbol = ?",
            params![fin(s.open), s.high, s.last, fin(s.value), fin(s.top).filter(|t| *t > 0.0), s.locked, hour, s.last, day, x.symbol],
        )
        .map_err(text)?;
    }
    let at = dt_iso_seconds(now);
    tx.execute(
        "INSERT INTO days (day, first_at, read_at, rounds, stocks) VALUES (?1, ?2, ?2, 1, ?3)
         ON CONFLICT (day) DO UPDATE SET read_at = ?2, rounds = rounds + 1, stocks = MAX(stocks, ?3)",
        params![day, at, seen.len() as i64],
    )
    .map_err(text)?;
    let n: i64 = tx.query_row("SELECT COUNT(*) FROM moves WHERE day = ?", [&day], |r| r.get(0)).map_err(text)?;
    tx.commit().map_err(text)?;
    Ok(n as usize)
}

/// Each code's day, a call at a time, so that only one answer is in memory.
fn read(f: &dyn Fetch, token: &str, codes: &[&str], sleep: &dyn Fn(f64)) -> Result<HashMap<String, Seen>, Refused> {
    let mut out = HashMap::with_capacity(codes.len());
    for (i, part) in codes.chunks(BATCH).enumerate() {
        if i > 0 {
            sleep(PACE);
        }
        out.extend(quotes::fetch(f, token, "full", part)?.into_iter().filter_map(|(k, q)| Some((k, Seen::of(&q)?))));
    }
    if out.is_empty() {
        return Err(Refused::Other("the broker gave no price for any stock".into()));
    }
    Ok(out)
}

/// One round: (stocks with a price, rows today).
pub fn round(f: &dyn Fetch, token: &str, c: &Connection, w: &[Watch], now: &Dt, sleep: &dyn Fn(f64)) -> Result<(usize, usize), Refused> {
    let codes: Vec<&str> = w.iter().map(|x| x.code.as_str()).collect();
    let seen = read(f, token, &codes, sleep)?;
    let n = write(c, now, w, &seen).map_err(Refused::Other)?;
    Ok((seen.len(), n))
}

/// After the close: every NSE equity once. Writes the rows' closing prices, how many liquid stocks really moved, and
/// each stock's usual day. Does nothing for a day that has been closed. Returns how many stocks had a price.
pub fn close(f: &dyn Fetch, token: &str, c: &Connection, listed: &[Equity], w: &[Watch], day: NaiveDate, sleep: &dyn Fn(f64)) -> Result<usize, Refused> {
    let bad = |e: rusqlite::Error| Refused::Other(e.to_string());
    let d = date_iso(day);
    if closed(c, day) {
        return Ok(0);
    }
    let codes: Vec<&str> = listed.iter().map(|e| e.code.as_str()).collect();
    let seen = read(f, token, &codes, sleep)?;
    let tx = c.unchecked_transaction().map_err(bad)?;
    let (mut up5, mut up10) = (0, 0);
    for x in w {
        let Some(s) = seen.get(&x.code).filter(|s| s.prev >= CHEAP) else { continue };
        up5 += i64::from(s.pct() >= REAL);
        up10 += i64::from(s.pct() >= BIG);
        tx.execute(
            "UPDATE moves SET high = MAX(high, ?), last = ?, value = COALESCE(?, value) WHERE day = ? AND symbol = ?",
            params![s.high, s.last, fin(s.value), d, x.symbol],
        )
        .map_err(bad)?;
    }
    for e in listed {
        let Some(v) = seen.get(&e.code).map(|s| s.value).filter(|v| v.is_finite()) else { continue };
        tx.execute(
            "INSERT INTO usual (symbol, value, days, day) VALUES (?1, ?2, 1, ?3)
             ON CONFLICT (symbol) DO UPDATE SET days = MIN(days + 1, ?4), value = value + (?2 - value) / MIN(days + 1, ?4), day = ?3",
            params![e.symbol, v, d, USUAL],
        )
        .map_err(bad)?;
    }
    tx.execute("UPDATE days SET closed = 1, up5 = ?, up10 = ? WHERE day = ?", params![up5, up10, d]).map_err(bad)?;
    tx.commit().map_err(bad)?;
    Ok(seen.len())
}

/// Whether the day's closing prices are in.
pub fn closed(c: &Connection, day: NaiveDate) -> bool {
    c.query_row("SELECT closed FROM days WHERE day = ?", [date_iso(day)], |r| r.get::<_, i64>(0)).optional().ok().flatten() == Some(1)
}

/// Whether the day had a round.
pub fn began(c: &Connection, day: NaiveDate) -> bool {
    c.query_row("SELECT 1 FROM days WHERE day = ?", [date_iso(day)], |_| Ok(())).is_ok()
}

// ---- what the page gets ---------------------------------------------------------------------------------------------

/// "locked": at its limit with nobody selling; "high": within half a percent of the day's high; "faded": it gave back
/// half of its best rise or more, or is under `FLAG` again; "holding": between those.
fn state(prev: f64, high: f64, last: f64, locked: bool) -> &'static str {
    let (up, best) = ((last / prev - 1.0) * 100.0, (high / prev - 1.0) * 100.0);
    if locked {
        "locked"
    } else if up < FLAG || up <= best / 2.0 {
        "faded"
    } else if last >= high * 0.995 {
        "high"
    } else {
        "holding"
    }
}

/// The day's list and the record of the days before it, for `GET /data/recorder/movers`.
pub fn view(dir: &Path, days: usize) -> Res<Value> {
    let c = db::open_read_only(&path(dir)).ok_or("the live movers list has not run on this machine yet")?;
    let all = views::table(&c, "SELECT * FROM days ORDER BY day DESC LIMIT ?", &[days.clamp(1, 400).to_string()])?;
    let Some(t) = all.first() else { return Err("the live movers list has not run yet".into()) };
    let day = t["day"].as_str().unwrap_or("").to_string();
    let sectors: HashMap<&str, &str> = SECTORS.lines().skip(1).filter_map(|l| l.split_once(',')).collect();
    let pct = |a: f64, b: f64| fnum(rnd((a / b - 1.0) * 100.0, 2));
    let mut moves: Vec<Value> = views::table(&c, "SELECT * FROM moves WHERE day = ?", &[day.clone()])?
        .into_iter()
        .map(|m| {
            let g = |k: &str| m[k].as_f64().unwrap_or(f64::NAN);
            let (prev, last, high, locked) = (g("prev"), g("last"), g("high"), m["locked"] == 1);
            let s = m["symbol"].as_str().unwrap_or("");
            json!({
                "symbol": s, "name": m["name"], "sector": sectors.get(s), "fno": m["fno"] == 1,
                "prev": prev, "open": m["open"], "gap_pct": pct(g("open"), prev), "at": m["at"], "price": m["price"],
                "last": last, "pct": pct(last, prev), "high": high, "high_pct": pct(high, prev), "since_pct": pct(last, g("price")),
                "value": m["value"], "times": fnum(rnd(g("value") / g("usual"), 1)), "top_pct": pct(g("top"), prev),
                "locked": locked, "state": state(prev, high, last, locked),
            })
        })
        .collect();
    moves.sort_by(|a, b| b["pct"].as_f64().unwrap_or(0.0).total_cmp(&a["pct"].as_f64().unwrap_or(0.0)));

    // the finished days: of those up `FLAG` percent at 10:15, how many closed up `REAL`, and what buying them then made
    let from = all.last().and_then(|x| x["day"].as_str()).unwrap_or("").to_string();
    let mut st = c.prepare("SELECT m.day, m.fno, m.prev, m.hour, m.last FROM moves m JOIN days d ON d.day = m.day WHERE d.closed = 1 AND m.day >= ?").map_err(text)?;
    let rows: Vec<(String, bool, f64, Option<f64>, f64)> =
        st.query_map([from], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).map_err(text)?.collect::<rusqlite::Result<_>>().map_err(text)?;
    #[derive(Default, Clone)]
    struct Sum {
        listed: i64,
        early: i64,
        kept: i64,
        after: f64,
    }
    impl Sum {
        fn json(&self) -> Value {
            json!({"listed": self.listed, "early": self.early, "kept": self.kept, "after_pct": if self.early > 0 { fnum(rnd(self.after / self.early as f64, 2)) } else { Value::Null }})
        }
    }
    let (mut by, mut every, mut fno): (BTreeMap<String, Sum>, Sum, Sum) = Default::default();
    for (d, f, prev, hour, last) in rows {
        let mut to = vec![by.entry(d).or_default(), &mut every];
        if f {
            to.push(&mut fno);
        }
        for s in to {
            s.listed += 1;
            if let Some(h) = hour.filter(|h| (h / prev - 1.0) * 100.0 >= FLAG) {
                s.early += 1;
                s.kept += i64::from((last / prev - 1.0) * 100.0 >= REAL);
                s.after += (last / h - 1.0) * 100.0;
            }
        }
    }
    let done: Vec<Value> = all
        .iter()
        .filter(|x| x["closed"] == 1)
        .map(|x| {
            let d = x["day"].as_str().unwrap_or("");
            let mut v = by.get(d).cloned().unwrap_or_default().json();
            (v["day"], v["up5"], v["up10"]) = (json!(d), x["up5"].clone(), x["up10"].clone());
            v
        })
        .collect();
    Ok(json!({
        "ready": true, "day": day, "first_at": t["first_at"], "read_at": t["read_at"], "rounds": t["rounds"], "stocks": t["stocks"], "closed": t["closed"] == 1,
        "moves": moves, "days": done, "totals": {"days": done.len(), "all": every.json(), "fno": fno.json()},
        "rules": {"flag_pct": FLAG, "real_pct": REAL, "big_pct": BIG, "liquid": LIQUID, "every_s": EVERY},
    }))
}
