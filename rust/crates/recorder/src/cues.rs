//! Overnight cues before the open: GIFT Nifty, the US close, crude, the rupee, and the markets already trading.
//!
//! Read a few times each morning and once at 15:31, so the overnight move of GIFT Nifty is measured against its own
//! price at the last close (it is a future: set against the index it would carry the futures premium).
//!
//! Sources: NSE's market status page for GIFT Nifty, Yahoo's chart data for the rest with Stooq behind it. None
//! needs an account. A cue whose source does not answer is left out of that reading; nothing is made up for it.

use chrono::{DateTime, NaiveDateTime, Utc};
use dcore::clock::{date_iso, dt_iso_seconds, Dt};
use dcore::config::Settings;
use rusqlite::{params, Connection};
use serde_json::Value;

use crate::net::{nse_json, page, Fetch};
use crate::{rnd, text, Res};

pub struct Source {
    pub name: &'static str,
    pub label: &'static str,
    pub yahoo: &'static str,
    pub stooq: &'static str,
}

const fn s(name: &'static str, label: &'static str, yahoo: &'static str, stooq: &'static str) -> Source {
    Source { name, label, yahoo, stooq }
}

pub const GIFT: &str = "gift_nifty";
pub const WORLD: [Source; 10] = [
    s("spx", "S&P 500", "^GSPC", "^spx"),
    s("ndx", "Nasdaq 100", "^NDX", "^ndx"),
    s("dow", "Dow Jones", "^DJI", "^dji"),
    s("us_vix", "US VIX", "^VIX", "vi.c"),
    s("es", "S&P 500 future", "ES=F", "es.f"),
    s("brent", "Brent crude", "BZ=F", "cb.f"),
    s("wti", "WTI crude", "CL=F", "cl.f"),
    s("usdinr", "USD/INR", "INR=X", "usdinr"),
    s("nikkei", "Nikkei 225", "^N225", "^nkx"),
    s("hangseng", "Hang Seng", "^HSI", "^hsi"),
];

pub fn label(name: &str) -> &'static str {
    if name == GIFT {
        return "GIFT Nifty";
    }
    WORLD.iter().find(|x| x.name == name).map(|x| x.label).unwrap_or("")
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cue {
    pub name: String,
    pub value: f64,
    /// percent from its last close, as the source has it
    pub change_pct: Option<f64>,
    /// when the source says this price is from
    pub as_of: Option<String>,
    pub source: &'static str,
}

/// GIFT Nifty out of NSE's market status answer. Its numbers come as numbers or as padded text.
pub fn parse_gift(v: &Value) -> Res<Cue> {
    let g = v.get("giftnifty").filter(|g| g.is_object()).ok_or("no GIFT Nifty in NSE's market status")?;
    let num = |k: &str| match g.get(k) {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().replace(',', "").parse().ok(),
        _ => None,
    };
    let value = num("LASTPRICE").filter(|x| *x > 1000.0).ok_or("GIFT Nifty has no price")?;
    let as_of = g
        .get("TIMESTMP")
        .and_then(Value::as_str)
        .and_then(|t| NaiveDateTime::parse_from_str(t.trim(), "%d-%b-%Y %H:%M").ok())
        .map(|t| t.format("%Y-%m-%dT%H:%M+05:30").to_string());
    Ok(Cue { name: GIFT.into(), value, change_pct: num("PERCHANGE"), as_of, source: "nse" })
}

/// A price out of Yahoo's chart answer (daily bars of the last days). The change is from the last finished session's
/// close before the price's own day.
pub fn parse_yahoo(name: &str, body: &[u8]) -> Res<Cue> {
    let v: Value = serde_json::from_slice(body).map_err(|_| "not JSON")?;
    let r = v.pointer("/chart/result/0").ok_or("no chart in the answer")?;
    let meta = &r["meta"];
    let value = meta["regularMarketPrice"].as_f64().filter(|x| *x > 0.0).ok_or("no price in the answer")?;
    let at = meta["regularMarketTime"].as_i64();
    let shift = meta["gmtoffset"].as_i64().unwrap_or(0);
    let day_of = |t: i64| (t + shift).div_euclid(86_400);
    let times: Vec<i64> = r["timestamp"].as_array().map(|a| a.iter().filter_map(Value::as_i64).collect()).unwrap_or_default();
    let closes = r.pointer("/indicators/quote/0/close").and_then(Value::as_array).cloned().unwrap_or_default();
    let before = at.and_then(|at| {
        times.iter().zip(&closes).filter(|(t, _)| day_of(**t) < day_of(at)).filter_map(|(_, c)| c.as_f64()).next_back()
    });
    Ok(Cue {
        name: name.into(),
        value,
        change_pct: before.filter(|b| *b > 0.0).map(|b| rnd((value / b - 1.0) * 100.0, 3)),
        as_of: at.and_then(|t| DateTime::<Utc>::from_timestamp(t, 0)).map(|t| t.format("%Y-%m-%dT%H:%MZ").to_string()),
        source: "yahoo",
    })
}

/// A price out of Stooq's one-line CSV: Symbol,Date,Time,Open,High,Low,Close,Volume.
pub fn parse_stooq(name: &str, body: &str) -> Res<Cue> {
    let mut l = body.lines();
    let head: Vec<&str> = l.next().unwrap_or("").split(',').map(str::trim).collect();
    let row: Vec<&str> = l.next().unwrap_or("").split(',').map(str::trim).collect();
    let get = |n: &str| head.iter().position(|h| h.eq_ignore_ascii_case(n)).and_then(|i| row.get(i)).copied();
    let value = get("Close").and_then(|c| c.parse::<f64>().ok()).filter(|x| *x > 0.0).ok_or("no price in the answer")?;
    Ok(Cue { name: name.into(), value, change_pct: None, as_of: get("Date").map(str::to_string), source: "stooq" })
}

pub(crate) fn escape(sym: &str) -> String {
    sym.replace('^', "%5E").replace('=', "%3D")
}

pub fn fetch_world(f: &dyn Fetch, x: &Source) -> Res<Cue> {
    let mut why = vec![];
    for host in ["query1", "query2"] {
        let url = format!("https://{host}.finance.yahoo.com/v8/finance/chart/{}?range=10d&interval=1d", escape(x.yahoo));
        match page(f, &url, None, 12.0).and_then(|b| parse_yahoo(x.name, &b)) {
            Ok(c) => return Ok(c),
            Err(e) => why.push(format!("Yahoo {e}")),
        }
    }
    let url = format!("https://stooq.com/q/l/?s={}&f=sd2t2ohlcv&h&e=csv", escape(x.stooq));
    match page(f, &url, None, 12.0).and_then(|b| parse_stooq(x.name, &String::from_utf8_lossy(&b))) {
        Ok(c) => Ok(c),
        Err(e) => {
            why.push(format!("Stooq {e}"));
            why.dedup();
            Err(why.join(", "))
        }
    }
}

/// Reads every cue once: what answered, and why the others did not.
pub fn fetch_all(f: &dyn Fetch) -> (Vec<Cue>, Vec<String>) {
    let (mut got, mut why) = (vec![], vec![]);
    match nse_json(f, "/api/marketStatus").and_then(|v| parse_gift(&v)) {
        Ok(c) => got.push(c),
        Err(e) => why.push(format!("GIFT Nifty: {e}")),
    }
    for x in &WORLD {
        match fetch_world(f, x) {
            Ok(c) => got.push(c),
            Err(e) => why.push(format!("{}: {e}", x.label)),
        }
    }
    (got, why)
}

pub fn save(db: &Connection, now: &Dt, got: &[Cue]) -> Res<()> {
    for c in got {
        db.execute(
            "INSERT OR REPLACE INTO cues (day, at, name, value, change_pct, as_of, source) VALUES (?,?,?,?,?,?,?)",
            params![date_iso(now.date_naive()), dt_iso_seconds(now), c.name, c.value, c.change_pct, c.as_of, c.source],
        )
        .map_err(text)?;
    }
    Ok(())
}

/// GIFT Nifty's move since its last reading at or after 15:30 on an earlier day: (percent, that reading, its time).
pub fn gift_overnight(db: &Connection, day: &str, now_value: f64, _cfg: &Settings) -> Option<(f64, f64, String)> {
    let (v, at): (f64, String) = db
        .query_row(
            "SELECT value, at FROM cues WHERE name = ? AND day < ? AND substr(at, 12, 5) >= '15:30' ORDER BY at DESC LIMIT 1",
            params![GIFT, day],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()?;
    (v > 0.0).then(|| (rnd((now_value / v - 1.0) * 100.0, 3), v, at))
}
