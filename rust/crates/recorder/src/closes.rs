//! The finished closes of the S&P 500, the Nasdaq 100, the US VIX and the Nikkei 225, day by day, for BTST v2.
//!
//! The model learned from the closes in global_daily.csv, which end on the day it was trained. This job keeps the days
//! after that in `world_closes.csv` in the folder the desks share (`dcore::trained::WORLD_CLOSES`), in the same columns
//! and by the same rule as the training file: a day is the exchange's own date, and only a finished session counts.
//! BTST v2 looks at 15:00, when Tokyo has closed (12:00 IST) and New York's last close is the night before.

use std::collections::BTreeMap;
use std::path::Path;

use dcore::trained::{closes_rows, CLOSES_COLUMNS, WORLD_CLOSES};
use serde_json::Value;

use crate::cues::{escape, WORLD};
use crate::net::{page, Fetch};
use crate::{rnd, text, Res};

/// A close is taken this long after the session's end, when the source has settled it.
const SETTLED_S: i64 = 15 * 60;
/// Days kept: far more than the model reads (six sessions).
const KEEP: usize = 400;

/// date -> close, in the order of [`CLOSES_COLUMNS`]
pub type Days = BTreeMap<String, [Option<f64>; 4]>;

/// The closes of the finished sessions in Yahoo's daily bars, at `now` (epoch seconds).
pub fn parse(body: &[u8], now: i64) -> Res<Vec<(String, f64)>> {
    let v: Value = serde_json::from_slice(body).map_err(|_| "not JSON")?;
    let r = v.pointer("/chart/result/0").ok_or("no chart in the answer")?;
    let meta = &r["meta"];
    let shift = meta["gmtoffset"].as_i64().ok_or("no time zone in the answer")?;
    let day_of = |t: i64| (t + shift).div_euclid(86_400);
    // a session counts once it has ended; before that its bar holds the price so far. After the close the source may
    // already name the next session, and then every day before that one has ended
    let regular = &meta["currentTradingPeriod"]["regular"];
    let ended = match (regular["start"].as_i64(), regular["end"].as_i64()) {
        (Some(from), Some(to)) => (day_of(from) + (now >= to + SETTLED_S) as i64).min(day_of(now) + 1),
        _ => day_of(now),
    };
    let times = r["timestamp"].as_array().ok_or("no days in the answer")?;
    let closes = r.pointer("/indicators/quote/0/close").and_then(Value::as_array).ok_or("no closes in the answer")?;
    let mut out: BTreeMap<i64, f64> = BTreeMap::new();
    for (t, c) in times.iter().zip(closes) {
        if let (Some(t), Some(c)) = (t.as_i64(), c.as_f64().filter(|c| c.is_finite() && *c > 0.0)) {
            if day_of(t) < ended {
                out.insert(day_of(t), rnd(c, 4));
            }
        }
    }
    if out.is_empty() {
        return Err("no finished day in the answer".into());
    }
    let epoch = chrono::NaiveDate::from_ymd_opt(1970, 1, 1).expect("a date");
    Ok(out.into_iter().map(|(d, c)| ((epoch + chrono::Duration::days(d)).format("%Y-%m-%d").to_string(), c)).collect())
}

fn fetch_one(f: &dyn Fetch, symbol: &str, now: i64) -> Res<Vec<(String, f64)>> {
    let mut why = vec![];
    for host in ["query1", "query2"] {
        // three months, so a server that was off for weeks still gets every day since the last training
        let url = format!("https://{host}.finance.yahoo.com/v8/finance/chart/{}?range=3mo&interval=1d", escape(symbol));
        match page(f, &url, None, 12.0).and_then(|b| parse(&b, now)) {
            Ok(x) => return Ok(x),
            Err(e) => why.push(e),
        }
    }
    why.dedup();
    Err(why.join(", "))
}

pub fn read(dir: &Path) -> Days {
    let mut out = Days::new();
    let Ok(t) = std::fs::read_to_string(dir.join(WORLD_CLOSES)) else { return out };
    for (day, vals) in closes_rows(&t) {
        if dcore::clock::parse_date(&day).is_some() {
            out.insert(day, CLOSES_COLUMNS.map(|k| vals.iter().find(|x| x.0 == k).and_then(|x| x.1)));
        }
    }
    out
}

pub fn write(dir: &Path, days: &Days) -> Res<()> {
    let mut t = format!("day,{}\n", CLOSES_COLUMNS.join(","));
    for (day, vals) in days.iter().skip(days.len().saturating_sub(KEEP)) {
        t += &format!("{day},{}\n", vals.map(|v| v.map(|x| x.to_string()).unwrap_or_default()).join(","));
    }
    misc::day_rules::write_atomic(&dir.join(WORLD_CLOSES), &t).map_err(text)
}

/// Fetches the four markets and adds their finished days to the file: the last day of each that answered, and why the
/// others did not. What was kept before stays when a market does not answer.
pub fn update(f: &dyn Fetch, dir: &Path, now: i64) -> Res<(Vec<String>, Vec<String>)> {
    let mut days = read(dir);
    let before = days.clone();
    let (mut said, mut bad) = (vec![], vec![]);
    for (i, name) in CLOSES_COLUMNS.iter().enumerate() {
        let src = WORLD.iter().find(|s| s.name == *name).ok_or("a market without a source")?;
        match fetch_one(f, src.yahoo, now) {
            Ok(got) => {
                said.push(format!("{} to {}", src.label, got.last().map(|x| x.0.as_str()).unwrap_or("")));
                for (day, c) in got {
                    days.entry(day).or_default()[i] = Some(c);
                }
            }
            Err(e) => bad.push(format!("{}: Yahoo {e}", src.label)),
        }
    }
    if days != before {
        write(dir, &days)?;
    }
    Ok((said, bad))
}
