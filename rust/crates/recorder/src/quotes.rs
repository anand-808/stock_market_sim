//! Live quotes of the F&O stocks' near-the-money options, every few minutes in the session, and what they cost.
//!
//! Each round reads every stock's price and day's range (one call; the breakout plan follows them, `plan.rs`), then the best bid and ask, volume and open interest of the
//! strikes nearest to it (`strikes` each side, calls and puts, the nearest expiry; the next month's too in the
//! nearest one's last week). Readings go to one CSV a day (`quotes/quotes-YYYY-MM-DD.csv`, gzipped after the
//! close). After the last round each stock gets one row in `quote_days`: the spread in percent and rupees, the
//! cost of a lot, and how often there was a price on both sides at all.
//!
//! The calls share the desk's INDstocks login, so they are kept few and slow: at most one every 1.5 seconds, and
//! a "too many requests" answer ends the round rather than trying again.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use chrono::{NaiveDate, Timelike};
use dcore::clock::{date_iso, Dt};
use dcore::model::Kind;
use rusqlite::{params, Connection};
use serde::de::{Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;

use crate::master::{Contract, Master, Stock};
use crate::net::Fetch;
use crate::plan::Look;
use crate::{fin, median, quantile, rnd, text, Res};

/// Codes in one call. INDstocks takes 1,000, but they travel in the address, and servers commonly cut an address
/// off at 8 KB: 400 codes make about 5 KB.
pub const BATCH: usize = 400;
/// Seconds between calls (INDstocks allows 5 a second for everything on this login, the desk included).
pub const PACE: f64 = 1.5;
/// In the nearest expiry's last days the next one is recorded as well.
pub const ROLL_DAYS: i64 = 7;
pub const HEADER: &str = "time,symbol,expiry,strike,kind,spot,ltp,bid,ask,bid_qty,ask_qty,volume,oi";

// ---- the broker's answer ---------------------------------------------------------------------------------------

/// A number that may come as a number, a text or nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Num(pub f64);

impl Default for Num {
    fn default() -> Self {
        Num(f64::NAN)
    }
}

impl<'de> Deserialize<'de> for Num {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Num;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a number")
            }
            fn visit_f64<E>(self, v: f64) -> Result<Num, E> {
                Ok(Num(v))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Num, E> {
                Ok(Num(v as f64))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Num, E> {
                Ok(Num(v as f64))
            }
            fn visit_str<E>(self, v: &str) -> Result<Num, E> {
                Ok(Num(v.trim().replace(',', "").parse().unwrap_or(f64::NAN)))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Num, E> {
                Ok(Num::default())
            }
            fn visit_unit<E>(self) -> Result<Num, E> {
                Ok(Num::default())
            }
            fn visit_none<E>(self) -> Result<Num, E> {
                Ok(Num::default())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Num, A::Error> {
                while a.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Num::default())
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Num, A::Error> {
                while a.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(Num::default())
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Side {
    #[serde(default)]
    price: Num,
    #[serde(default)]
    quantity: Num,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Level {
    #[serde(default)]
    buy: Option<Side>,
    #[serde(default)]
    sell: Option<Side>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Book {
    #[serde(default)]
    depth: Option<Vec<Level>>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Quote {
    #[serde(default)]
    pub live_price: Num,
    #[serde(default)]
    pub day_open: Num,
    #[serde(default)]
    pub day_high: Num,
    #[serde(default)]
    pub day_low: Num,
    #[serde(default)]
    pub prev_close: Num,
    #[serde(default)]
    pub volume: Num,
    #[serde(default)]
    pub open_interest: Num,
    /// the day's highest allowed price
    #[serde(default)]
    pub upper_circuit: Num,
    #[serde(default)]
    market_depth: Option<HashMap<String, Book>>,
}

impl Quote {
    /// (bid, ask, bid quantity, ask quantity) at the best prices; NaN where that side is empty.
    pub fn best(&self) -> (f64, f64, f64, f64) {
        let top = self.market_depth.as_ref().and_then(|m| m.values().next()).and_then(|b| b.depth.as_ref()).and_then(|d| d.first());
        let side = |s: Option<&Side>| match s {
            Some(s) if s.price.0 > 0.0 => (s.price.0, s.quantity.0),
            _ => (f64::NAN, f64::NAN),
        };
        let (b, bq) = side(top.and_then(|t| t.buy.as_ref()));
        let (a, aq) = side(top.and_then(|t| t.sell.as_ref()));
        (b, a, bq, aq)
    }
}

#[derive(Deserialize)]
struct Answer {
    #[serde(default)]
    data: Option<HashMap<String, Option<Quote>>>,
}

pub fn parse_quotes(body: &[u8]) -> Res<HashMap<String, Quote>> {
    let a: Answer = serde_json::from_slice(body).map_err(|e| format!("quotes answer not understood: {e}"))?;
    Ok(a.data.unwrap_or_default().into_iter().filter_map(|(k, v)| Some((k, v?))).collect())
}

/// Why a call to the broker got no quotes.
#[derive(Clone, Debug, PartialEq)]
pub enum Refused {
    /// the token is not valid (any more)
    Token,
    /// 429: the login's limit is used up
    Busy(f64),
    Other(String),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::Token => f.write_str("the broker did not accept today's token"),
            Refused::Busy(_) => f.write_str("the broker said too many requests"),
            Refused::Other(e) => f.write_str(e),
        }
    }
}

/// A GET to INDstocks with the desk's token.
pub fn broker(f: &dyn Fetch, token: &str, path: &str, timeout: f64) -> Result<Vec<u8>, Refused> {
    let url = format!("{}{path}", feeds::feeds::IndstocksFeed::BASE_URL);
    let r = f.get(&url, &[("Authorization", token), ("Accept", "application/json")], timeout).map_err(Refused::Other)?;
    match r.status {
        200 => Ok(r.body),
        401 | 403 => Err(Refused::Token),
        429 => Err(Refused::Busy(r.retry_after.unwrap_or(30.0).clamp(5.0, 120.0))),
        s => Err(Refused::Other(format!("INDstocks answered HTTP {s}: {}", crate::net::short(&r.text())))),
    }
}

/// `mode`: "full" (depth, OI, day's range) or "ltp".
pub fn fetch(f: &dyn Fetch, token: &str, mode: &str, codes: &[&str]) -> Result<HashMap<String, Quote>, Refused> {
    let body = broker(f, token, &format!("/market/quotes/{mode}?scrip-codes={}", codes.join(",")), 20.0)?;
    parse_quotes(&body).map_err(Refused::Other)
}

// ---- one round ---------------------------------------------------------------------------------------------------

/// The contracts of one stock to read at price `spot`: `each_side` strikes below and above the nearest one.
pub fn pick<'a>(s: &'a Stock, spot: f64, each_side: usize, today: NaiveDate) -> Vec<&'a Contract> {
    let ex = s.expiries();
    let take = match ex.first() {
        Some(e) if (*e - today).num_days() < ROLL_DAYS => 2,
        Some(_) => 1,
        None => return vec![],
    };
    let mut out = vec![];
    for e in ex.into_iter().take(take) {
        let mut strikes: Vec<f64> = s.contracts.iter().filter(|c| c.expiry == e).map(|c| c.strike).collect();
        strikes.dedup();
        let Some(mid) = (0..strikes.len()).min_by(|&a, &b| (strikes[a] - spot).abs().total_cmp(&(strikes[b] - spot).abs())) else { continue };
        let (lo, hi) = (strikes[mid.saturating_sub(each_side)], strikes[(mid + each_side).min(strikes.len() - 1)]);
        out.extend(s.contracts.iter().filter(|c| c.expiry == e && c.strike >= lo && c.strike <= hi));
    }
    out
}

fn cell(x: f64) -> String {
    if !x.is_finite() {
        return String::new();
    }
    let s = format!("{:.2}", x);
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Round {
    pub stocks: usize,
    pub asked: usize,
    pub written: usize,
}

/// The stocks' prices in one call: with the day's open, high and low, or the last price alone if that is refused.
fn stock_prices(f: &dyn Fetch, token: &str, codes: &[&str], sleep: &dyn Fn(f64)) -> Result<HashMap<String, Quote>, Refused> {
    match fetch(f, token, "full", codes) {
        Ok(got) if got.values().any(|q| q.live_price.0 > 0.0) => Ok(got),
        Err(e @ (Refused::Token | Refused::Busy(_))) => Err(e),
        _ => {
            sleep(PACE);
            fetch(f, token, "ltp", codes)
        }
    }
}

/// Reads and writes one round. What came before a refusal is kept. `own` gets each stock's own prices, by symbol.
#[allow(clippy::too_many_arguments)]
pub fn round(f: &dyn Fetch, token: &str, m: &Master, now: &Dt, each_side: usize, out: &mut dyn Write, own: &mut HashMap<String, Look>, sleep: &dyn Fn(f64)) -> Result<Round, Refused> {
    let mut spots: HashMap<String, f64> = HashMap::new();
    let mut full: HashMap<String, Quote> = HashMap::new();
    let codes: Vec<&str> = m.stocks.values().map(|s| s.code.as_str()).collect();
    for (i, part) in codes.chunks(BATCH).enumerate() {
        if i > 0 {
            sleep(PACE);
        }
        full.extend(stock_prices(f, token, part, sleep)?);
    }
    for s in m.stocks.values() {
        if let Some(q) = full.get(&s.code) {
            spots.insert(s.code.clone(), q.live_price.0);
            own.insert(s.symbol.clone(), Look { open: q.day_open.0, high: q.day_high.0, low: q.day_low.0, last: q.live_price.0 });
        }
    }
    drop(full);
    let today = now.date_naive();
    let mut wanted: Vec<(&Stock, f64, &Contract)> = vec![];
    let mut r = Round::default();
    for s in m.stocks.values() {
        let Some(&spot) = spots.get(&s.code).filter(|x| x.is_finite() && **x > 0.0) else { continue };
        r.stocks += 1;
        wanted.extend(pick(s, spot, each_side, today).into_iter().map(|c| (s, spot, c)));
    }
    r.asked = wanted.len();
    let time = now.format("%H:%M").to_string();
    for part in wanted.chunks(BATCH) {
        sleep(PACE);
        let codes: Vec<&str> = part.iter().map(|w| w.2.code.as_str()).collect();
        let got = fetch(f, token, "full", &codes)?;
        let mut lines = String::with_capacity(part.len() * 70);
        for (s, spot, c) in part {
            let Some(q) = got.get(&c.code) else { continue };
            let (bid, ask, bq, aq) = q.best();
            let kind = if c.kind == Kind::Upper { "CE" } else { "PE" };
            lines.push_str(&format!(
                "{time},{},{},{},{kind},{},{},{},{},{},{},{},{}\n",
                s.symbol,
                date_iso(c.expiry),
                cell(c.strike),
                cell(*spot),
                cell(q.live_price.0),
                cell(bid),
                cell(ask),
                cell(bq),
                cell(aq),
                cell(q.volume.0),
                cell(q.open_interest.0)
            ));
            r.written += 1;
        }
        out.write_all(lines.as_bytes()).map_err(|e| Refused::Other(format!("could not write the quotes: {e}")))?;
    }
    Ok(r)
}

/// Each stock's own open, high, low, close and volume, for `stock_days`.
pub fn save_stock_days(f: &dyn Fetch, token: &str, m: &Master, day: NaiveDate, db: &mut Connection, sleep: &dyn Fn(f64)) -> Result<usize, Refused> {
    let codes: Vec<&str> = m.stocks.values().map(|s| s.code.as_str()).collect();
    let other = |e: rusqlite::Error| Refused::Other(e.to_string());
    let mut n = 0;
    for part in codes.chunks(BATCH) {
        sleep(PACE);
        let got = fetch(f, token, "full", part)?;
        let tx = db.transaction().map_err(other)?;
        for s in m.stocks.values() {
            let Some(q) = got.get(&s.code).filter(|q| q.live_price.0 > 0.0) else { continue };
            tx.execute(
                "INSERT OR REPLACE INTO stock_days (day, symbol, open, high, low, close, prev_close, volume, source) VALUES (?,?,?,?,?,?,?,?,'broker')",
                params![date_iso(day), s.symbol, fin(q.day_open.0), fin(q.day_high.0), fin(q.day_low.0), q.live_price.0, fin(q.prev_close.0), fin(q.volume.0)],
            )
            .map_err(other)?;
            n += 1;
        }
        tx.commit().map_err(other)?;
    }
    Ok(n)
}

// ---- the day's file ------------------------------------------------------------------------------------------------

pub fn day_file(dir: &Path, day: NaiveDate) -> PathBuf {
    dir.join("quotes").join(format!("quotes-{}.csv", date_iso(day)))
}

/// Opens the day's file to add to it (a restart in the session goes on where it stopped).
pub fn open_day(dir: &Path, day: NaiveDate) -> Res<File> {
    let p = day_file(dir, day);
    std::fs::create_dir_all(p.parent().expect("a folder")).map_err(text)?;
    let new = !p.exists();
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&p).map_err(text)?;
    if new {
        writeln!(f, "{HEADER}").map_err(text)?;
    }
    Ok(f)
}

/// Gzips the finished day files, all but `today`'s.
pub fn pack(dir: &Path, today: Option<NaiveDate>) -> Res<usize> {
    let skip = today.map(|d| day_file(dir, d));
    let mut n = 0;
    let Ok(list) = std::fs::read_dir(dir.join("quotes")) else { return Ok(0) };
    for e in list.flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "csv") || Some(&p) == skip.as_ref() {
            continue;
        }
        let gz = p.with_extension("csv.gz");
        let part = p.with_extension("csv.gz.part");
        let mut enc = flate2::write::GzEncoder::new(File::create(&part).map_err(text)?, flate2::Compression::new(6));
        std::io::copy(&mut File::open(&p).map_err(text)?, &mut enc).map_err(text)?;
        enc.finish().and_then(|f| f.sync_all()).map_err(text)?;
        std::fs::rename(&part, &gz).map_err(text)?;
        std::fs::remove_file(&p).map_err(text)?;
        n += 1;
    }
    Ok(n)
}

/// Free space on the disk the folder is on, in MB (None where that cannot be told).
#[cfg(unix)]
pub fn free_mb(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: statvfs fills the zeroed struct for a NUL-terminated path.
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(c.as_ptr(), &mut s) == 0).then(|| (s.f_bavail as u64).saturating_mul(s.f_frsize as u64) / (1024 * 1024))
    }
}

#[cfg(not(unix))]
pub fn free_mb(_dir: &Path) -> Option<u64> {
    None
}

/// One stock and expiry's readings of the day.
#[derive(Default)]
struct Day {
    rounds: std::collections::BTreeSet<String>,
    n: usize,
    quoted: usize,
    atm: Vec<f64>,
    atm_rs: Vec<f64>,
    otm: Vec<f64>,
    all: Vec<f64>,
    open: Vec<f64>,
    bid_qty: Vec<f64>,
    ask_qty: Vec<f64>,
    /// contract -> its last volume and OI
    last: BTreeMap<(i64, bool), (f64, f64)>,
}

fn reader(p: &Path) -> Res<Box<dyn BufRead>> {
    let gz = p.with_extension("csv.gz");
    if p.is_file() {
        return Ok(Box::new(BufReader::new(File::open(p).map_err(text)?)));
    }
    Ok(Box::new(BufReader::new(flate2::read::GzDecoder::new(File::open(gz).map_err(text)?))))
}

/// Works out each stock's cost row from the day's file (plain or gzipped) and saves it. Returns the rows written.
pub fn summarize(dir: &Path, day: NaiveDate, lots: &HashMap<String, f64>, db: &mut Connection) -> Res<usize> {
    let mut days: BTreeMap<(String, String), Day> = BTreeMap::new();
    let mut lines = reader(&day_file(dir, day))?.lines();
    lines.next();
    // a round's lines of one stock and expiry sit together: the strike nearest the price is known once they are read
    let mut group: Vec<[f64; 9]> = vec![]; // strike, call?, spot, bid, ask, bid qty, ask qty, volume, oi
    let mut key: Option<(String, String, String)> = None;
    let flush = |key: &Option<(String, String, String)>, group: &mut Vec<[f64; 9]>, days: &mut BTreeMap<(String, String), Day>| {
        let Some((time, sym, exp)) = key else { return };
        let near = group.iter().map(|g| (g[0] - g[2]).abs()).fold(f64::INFINITY, f64::min);
        let d = days.entry((sym.clone(), exp.clone())).or_default();
        d.rounds.insert(time.clone());
        for g in group.iter() {
            let [strike, call, spot, bid, ask, bq, aq, vol, oi] = *g;
            d.n += 1;
            d.last.insert((dcore::model::strike_key(strike), call > 0.0), (vol, oi));
            if !(bid > 0.0 && ask >= bid) {
                continue;
            }
            d.quoted += 1;
            let pct = (ask - bid) / ((ask + bid) / 2.0) * 100.0;
            d.all.push(pct);
            if (strike - spot).abs() <= near + 1e-9 {
                d.atm.push(pct);
                d.atm_rs.push(ask - bid);
                d.bid_qty.push(bq);
                d.ask_qty.push(aq);
                if time.as_str() < "10:00" {
                    d.open.push(pct);
                }
            } else if (call > 0.0) == (strike > spot) {
                d.otm.push(pct);
            }
        }
        group.clear();
    };
    for line in lines {
        let line = line.map_err(text)?;
        let c: Vec<&str> = line.split(',').collect();
        if c.len() != 13 {
            continue; // a line cut off by a crash
        }
        let k = Some((c[0].to_string(), c[1].to_string(), c[2].to_string()));
        if k != key {
            flush(&key, &mut group, &mut days);
            key = k;
        }
        let x = |i: usize| c[i].parse::<f64>().unwrap_or(f64::NAN);
        group.push([x(3), (c[4] == "CE") as i64 as f64, x(5), x(7), x(8), x(9), x(10), x(11), x(12)]);
    }
    flush(&key, &mut group, &mut days);
    let tx = db.transaction().map_err(text)?;
    let n = days.len();
    for ((sym, exp), mut d) in days {
        let lot = lots.get(&sym).copied().unwrap_or(f64::NAN);
        let rs = median(&mut d.atm_rs);
        let sum = |i: usize| d.last.values().map(|v| if i == 0 { v.0 } else { v.1 }).filter(|x| x.is_finite()).sum::<f64>();
        let (vol, oi) = (sum(0), sum(1));
        let f = |x: f64| fin(rnd(x, 3));
        tx.execute(
            "INSERT OR REPLACE INTO quote_days (day, symbol, expiry, rounds, contracts, quoted_pct, atm_spread_pct, atm_spread_rs, \
             otm_spread_pct, p90_spread_pct, open_spread_pct, lot, cost_per_lot, bid_lots, ask_lots, volume, oi) \
             VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![
                date_iso(day),
                sym,
                exp,
                d.rounds.len() as i64,
                d.last.len() as i64,
                f(d.quoted as f64 / d.n.max(1) as f64 * 100.0),
                f(median(&mut d.atm)),
                f(rs),
                f(median(&mut d.otm)),
                f(quantile(&mut d.all, 0.9)),
                f(median(&mut d.open)),
                fin(lot),
                f(rs * lot),
                f(median(&mut d.bid_qty) / lot),
                f(median(&mut d.ask_qty) / lot),
                vol,
                oi
            ],
        )
        .map_err(text)?;
    }
    tx.commit().map_err(text)?;
    Ok(n)
}

/// The next round's start: `every` seconds apart on the clock (09:15, 09:20, ...).
pub fn next_round(now: &Dt, every: i64) -> i64 {
    let s = now.time().num_seconds_from_midnight() as i64;
    let every = every.max(30);
    every - s.rem_euclid(every)
}
