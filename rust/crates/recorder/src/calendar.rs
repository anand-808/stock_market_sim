//! The F&O ban list and the companies' results dates.
//!
//! * **Ban list** (NSE's daily file): in a stock on it, F&O positions may only be closed. The file names the trading
//!   day it is for; the evening's file is for the next session.
//! * **Results dates**: BSE's list of forthcoming results, NSE's event calendar, and the board meetings in NSE's daily
//!   archive. Each source is asked every time and each date keeps the source that named it, so one source failing or
//!   being late costs little.

use std::collections::{BTreeSet, HashMap};
use std::io::Read;

use chrono::{Duration, NaiveDate};
use dcore::clock::{date_iso, Dt};
use rusqlite::{params, Connection};
use serde_json::Value;

use crate::master::Master;
use crate::net::{nse_json, page, unpack, zip_members, Fetch};
use crate::{text, Res};

pub const BAN_URL: &str = "https://nsearchives.nseindia.com/content/fo/fo_secban.csv";
pub const BSE_RESULTS_URL: &str = "https://api.bseindia.com/BseIndiaAPI/api/Corpforthresults/w";
pub const PR_ZIP_URL: &str = "https://nsearchives.nseindia.com/archives/equities/bhavcopy/pr/PR{dmy}.zip";

/// A date as the exchanges write it: 22-DEC-2026, 22 Dec 2026, 22-Dec-26, 22/12/2026, 2026-12-22.
pub fn any_date(t: &str) -> Option<NaiveDate> {
    let t = t.trim().trim_matches(':').trim();
    ["%d-%b-%Y", "%d %b %Y", "%d-%b-%y", "%d/%m/%Y", "%d-%m-%Y", "%Y-%m-%d", "%d-%B-%Y", "%d %B %Y"]
        .iter()
        .find_map(|f| NaiveDate::parse_from_str(t, f).ok())
        .filter(|d| *d > NaiveDate::from_ymd_opt(2000, 1, 1).expect("a date"))
}

// ---- the ban list ----------------------------------------------------------------------------------------------

/// "Securities in Ban For Trade Date 22-DEC-2026:" and then "1,AMBUJACEM" lines (none on a day with no ban).
pub fn parse_ban(csv: &str) -> Res<(NaiveDate, Vec<String>)> {
    let mut lines = csv.lines().map(str::trim).filter(|l| !l.is_empty());
    let title = lines.next().unwrap_or("");
    let day = title
        .split("Trade Date")
        .nth(1)
        .and_then(|t| any_date(t.trim().split([',', ' ']).next().unwrap_or("")))
        .ok_or_else(|| format!("no trade date in the ban file: {}", crate::net::short(title)))?;
    let mut out = vec![];
    for l in lines {
        let f: Vec<&str> = l.split(',').map(str::trim).collect();
        if f.len() >= 2 && f[0].parse::<u32>().is_ok() && !f[1].is_empty() {
            out.push(f[1].to_uppercase());
        }
    }
    Ok((day, out))
}

pub fn fetch_ban(f: &dyn Fetch, db: &mut Connection, now: &Dt) -> Res<(NaiveDate, usize)> {
    let raw = page(f, BAN_URL, Some("https://www.nseindia.com/"), 20.0)?;
    let (day, list) = parse_ban(&String::from_utf8_lossy(&raw))?;
    save_ban(db, day, &list, now)?;
    Ok((day, list.len()))
}

pub fn save_ban(db: &mut Connection, day: NaiveDate, list: &[String], now: &Dt) -> Res<()> {
    let tx = db.transaction().map_err(text)?;
    let d = date_iso(day);
    tx.execute("DELETE FROM ban_list WHERE day = ?", [&d]).map_err(text)?;
    for s in list {
        tx.execute("INSERT OR IGNORE INTO ban_list (day, symbol) VALUES (?, ?)", params![d, s]).map_err(text)?;
    }
    tx.execute(
        "INSERT OR REPLACE INTO ban_days (day, stocks, fetched_at, source) VALUES (?, ?, ?, 'nse')",
        params![d, list.len() as i64, dcore::clock::dt_iso_seconds(now)],
    )
    .map_err(text)?;
    tx.commit().map_err(text)
}

/// The stocks banned on `day`; None when that day's list was never fetched (which is not "none banned").
pub fn banned(db: &Connection, day: NaiveDate) -> Option<Vec<String>> {
    let d = date_iso(day);
    db.query_row("SELECT 1 FROM ban_days WHERE day = ?", [&d], |_| Ok(())).ok()?;
    let mut st = db.prepare("SELECT symbol FROM ban_list WHERE day = ? ORDER BY symbol").ok()?;
    let v = st.query_map([&d], |r| r.get(0)).ok()?.collect::<rusqlite::Result<_>>().ok();
    v
}

// ---- results dates -----------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Meeting {
    pub symbol: String,
    pub day: NaiveDate,
    pub purpose: String,
}

fn is_results(purpose: &str) -> bool {
    purpose.to_ascii_lowercase().contains("result")
}

/// BSE's list: `[{"scrip_Code", "short_name", "Long_Name", "meeting_date", ...}]`. The scrip code gives the NSE symbol
/// through `bse`; without it BSE's short name is used when it is one of `known` (most large companies' is).
pub fn parse_bse_results(body: &[u8], bse: &HashMap<String, String>, known: &BTreeSet<String>) -> Res<Vec<Meeting>> {
    let v: Value = serde_json::from_slice(body).map_err(|_| "BSE's results list is not JSON (a block page?)")?;
    let rows = v.as_array().or_else(|| v.get("Table").and_then(Value::as_array)).ok_or("BSE's results list has another layout")?;
    let t = |r: &Value, k: &str| match r.get(k) {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    Ok(rows
        .iter()
        .filter_map(|r| {
            let short = t(r, "short_name").to_uppercase();
            let symbol = bse.get(&t(r, "scrip_Code")).cloned().or_else(|| known.contains(&short).then_some(short))?;
            Some(Meeting { symbol, day: any_date(&t(r, "meeting_date"))?, purpose: "Results".into() })
        })
        .collect())
}

/// NSE's event calendar: `[{"symbol", "company", "purpose", "bm_desc", "date"}]`.
pub fn parse_nse_events(v: &Value, known: &BTreeSet<String>) -> Res<Vec<Meeting>> {
    let rows = v.as_array().or_else(|| v.get("data").and_then(Value::as_array)).ok_or("NSE's event calendar has another layout")?;
    let t = |r: &Value, k: &str| r.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
    Ok(rows
        .iter()
        .filter_map(|r| {
            let (symbol, purpose) = (t(r, "symbol").to_uppercase(), t(r, "purpose"));
            if !known.contains(&symbol) || !is_results(&purpose) {
                return None;
            }
            Some(Meeting { symbol, day: any_date(&t(r, "date"))?, purpose: purpose.chars().take(80).collect() })
        })
        .collect())
}

/// The board meetings file in NSE's daily archive: company, symbol, date and purpose on a line. NSE does not say what
/// separates them, so a line counts when one of its fields is a known symbol, another a date, and it speaks of results.
pub fn parse_board_meetings(txt: &str, known: &BTreeSet<String>) -> Vec<Meeting> {
    let mut out = vec![];
    for line in txt.lines().filter(|l| is_results(l)) {
        for sep in ['|', ';', '\t', ',', ':', '~'] {
            let f: Vec<&str> = line.split(sep).map(|x| x.trim().trim_matches('"').trim()).collect();
            let sym = f.iter().find(|x| known.contains(&x.to_uppercase()));
            let day = f.iter().find_map(|x| any_date(x));
            if let (Some(s), Some(day)) = (sym, day) {
                out.push(Meeting { symbol: s.to_uppercase(), day, purpose: "Results".into() });
                break;
            }
        }
    }
    out
}

/// Asks every source; (what each found, why others found nothing).
pub fn fetch_results(f: &dyn Fetch, m: Option<&Master>, known: &BTreeSet<String>, last_session: NaiveDate) -> (Vec<(&'static str, Vec<Meeting>)>, Vec<String>) {
    let none = HashMap::new();
    let bse = m.map(|m| &m.bse).unwrap_or(&none);
    let (mut got, mut why) = (vec![], vec![]);
    let mut add = |name: &'static str, r: Res<Vec<Meeting>>| match r {
        Ok(v) => got.push((name, v)),
        Err(e) => why.push(format!("results dates from {name}: {e}")),
    };
    add("bse", page(f, BSE_RESULTS_URL, Some("https://www.bseindia.com/"), 25.0).and_then(|b| parse_bse_results(&b, bse, known)));
    add("nse", nse_json(f, "/api/event-calendar?index=equities").and_then(|v| parse_nse_events(&v, known)));
    let url = PR_ZIP_URL.replace("{dmy}", &last_session.format("%d%m%y").to_string());
    add(
        "nse archive",
        page(f, &url, Some("https://www.nseindia.com/"), 40.0).and_then(|raw| {
            let files = zip_members(&raw)?;
            let (_, method, data) = files
                .iter()
                .find(|(n, _, _)| {
                    let n = n.rsplit('/').next().unwrap_or(n).to_ascii_lowercase();
                    n.starts_with("bm") && n.as_bytes().get(2).is_some_and(u8::is_ascii_digit)
                })
                .ok_or("no board meetings file in NSE's archive")?;
            let mut b = vec![];
            unpack(*method, data)?.read_to_end(&mut b).map_err(text)?;
            Ok(parse_board_meetings(&String::from_utf8_lossy(&b), known))
        }),
    );
    (got, why)
}

/// Saves the dates. When a source still answers but no longer names a future date it named before, the company moved
/// it, and that source's row goes.
pub fn save_results(db: &mut Connection, source: &str, found: &[Meeting], now: &Dt, whole: bool) -> Res<usize> {
    let today = date_iso(now.date_naive());
    let tx = db.transaction().map_err(text)?;
    for m in found {
        tx.execute(
            "INSERT INTO results_dates (symbol, day, source, purpose, first_seen, last_seen) VALUES (?1, ?2, ?3, ?4, ?5, ?5) \
             ON CONFLICT (symbol, day, source) DO UPDATE SET last_seen = excluded.last_seen, purpose = excluded.purpose",
            params![m.symbol, date_iso(m.day), source, m.purpose, today],
        )
        .map_err(text)?;
    }
    if whole && !found.is_empty() {
        tx.execute("DELETE FROM results_dates WHERE source = ? AND day > ? AND last_seen < ?", params![source, today, today]).map_err(text)?;
    }
    tx.commit().map_err(text)?;
    Ok(found.len())
}

/// The next results date of each stock from `from` to `to`, with the sources that name it, soonest first.
pub fn upcoming(db: &Connection, from: NaiveDate, to: NaiveDate) -> Vec<(String, NaiveDate, Vec<String>)> {
    let run = || -> rusqlite::Result<Vec<(String, String, String)>> {
        let mut st = db.prepare("SELECT symbol, day, source FROM results_dates WHERE day >= ? AND day <= ? ORDER BY day, symbol, source")?;
        let v = st.query_map([date_iso(from), date_iso(to)], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect();
        v
    };
    let mut out: Vec<(String, NaiveDate, Vec<String>)> = vec![];
    for (symbol, day, source) in run().unwrap_or_default() {
        let Some(day) = any_date(&day) else { continue };
        match out.iter_mut().find(|x| x.0 == symbol) {
            Some(x) if x.1 == day => x.2.push(source),
            // sources that disagree: the earlier date stands, the careful reading
            Some(_) => {}
            None => out.push((symbol, day, vec![source])),
        }
    }
    out
}

/// The stocks reporting within `days` calendar days of `day` (that day included), for the stock options picker.
pub fn results_soon(db: &Connection, day: NaiveDate, days: i64) -> Vec<String> {
    upcoming(db, day, day + Duration::days(days)).into_iter().map(|x| x.0).collect()
}
