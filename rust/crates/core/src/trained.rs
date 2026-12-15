//! Trained models and the real history shipped with the code (optionselling/trained/__init__.py).
//!
//! Files are read from the trained folder on disk when there is one (so `python -m optionselling.cli train`
//! still updates the Rust desk), else from copies built into the binary.
//! Folder: `$OPTIONSELLING_TRAINED_DIR`, else `optionselling/trained` under the working directory, else next
//! to the executable.

use crate::model::Event;
use serde_json::Value;
use std::path::PathBuf;

pub const HISTORY_SOURCE: &str = "kite";

macro_rules! embedded {
    ($($name:literal),* $(,)?) => {
        fn embedded(name: &str) -> Option<&'static str> {
            match name {
                $($name => Some(include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/trained/", $name))),)*
                _ => None,
            }
        }
    };
}

embedded!(
    "algo_backtest_trades.json",
    "algo_playbook.json",
    "events_history.csv",
    "fall.json",
    "gap.json",
    "global_daily.csv",
    "move.json",
    "nifty_vix_daily.csv",
    "option_estimator.json",
    "premium.json",
    "ranker.json",
    "regime.json",
    "volatility.json",
);

pub fn trained_dir() -> Option<PathBuf> {
    if let Ok(d) = std::env::var("OPTIONSELLING_TRAINED_DIR") {
        if !d.is_empty() {
            return Some(PathBuf::from(d));
        }
    }
    // the server's working directory has optionselling/trained; a checkout of the repository has it under python/
    for rel in ["optionselling/trained", "python/optionselling/trained"] {
        let cwd = PathBuf::from(rel);
        if cwd.is_dir() {
            return Some(cwd);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let p = dir.join("trained");
            if p.is_dir() {
                return Some(p);
            }
        }
    }
    None
}

/// The text of a shipped file, from disk when present, else the built-in copy.
pub fn read_file(name: &str) -> Option<String> {
    if let Some(dir) = trained_dir() {
        let p = dir.join(name);
        if p.exists() {
            return std::fs::read_to_string(p).ok();
        }
        // A folder on disk without the file means "not trained" for model files.
        if name.ends_with(".json") {
            return None;
        }
    }
    embedded(name).map(str::to_string)
}

pub fn model_path(name: &str) -> Option<PathBuf> {
    trained_dir().map(|d| d.join(format!("{name}.json")))
}

/// The stored file of a trained model, or None when it has not been trained.
pub fn load_model_json(name: &str) -> Option<Value> {
    read_file(&format!("{name}.json")).and_then(|t| serde_json::from_str(&t).ok())
}

/// Writes a trained model's file (indent 1, like the Python desk).
pub fn save_model_json(name: &str, payload: &Value) -> std::io::Result<PathBuf> {
    let dir = trained_dir().unwrap_or_else(|| PathBuf::from("optionselling/trained"));
    std::fs::create_dir_all(&dir)?;
    let p = dir.join(format!("{name}.json"));
    std::fs::write(&p, crate::pyjson::py_dumps(payload, Some(1)) + "\n")?;
    Ok(p)
}

fn csv_rows(text: &str) -> Vec<Vec<(String, String)>> {
    let mut lines = text.lines();
    let header: Vec<String> = match lines.next() {
        Some(h) => split_csv(h),
        None => return vec![],
    };
    lines
        .filter(|l| !l.is_empty())
        .map(|l| header.iter().cloned().zip(split_csv(l)).collect())
        .collect()
}

/// Splits one CSV line (handles double-quoted fields).
pub fn split_csv(line: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.trim_end_matches('\r').chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

fn get<'a>(r: &'a [(String, String)], k: &str) -> &'a str {
    r.iter().find(|(h, _)| h == k).map(|(_, v)| v.as_str()).unwrap_or("")
}

/// One shipped daily bar.
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryBar {
    pub day: String,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub vix_close: Option<f64>,
    pub source: String,
}

/// The shipped history as daily bars (vix_close None where the day has no VIX close).
pub fn history_bars() -> Vec<HistoryBar> {
    let Some(text) = read_file("nifty_vix_daily.csv") else { return vec![] };
    csv_rows(&text)
        .iter()
        .map(|r| HistoryBar {
            day: get(r, "day").to_string(),
            open: get(r, "open").parse().unwrap_or(f64::NAN),
            high: get(r, "high").parse().unwrap_or(f64::NAN),
            low: get(r, "low").parse().unwrap_or(f64::NAN),
            close: get(r, "close").parse().unwrap_or(f64::NAN),
            vix_close: match get(r, "vix_close") {
                "" => None,
                v => v.parse().ok(),
            },
            source: HISTORY_SOURCE.to_string(),
        })
        .collect()
}

/// Overseas closes by the exchange's own date: column -> value (None where missing), plus "day".
pub fn global_daily() -> Vec<(String, Vec<(String, Option<f64>)>)> {
    let Some(text) = read_file("global_daily.csv") else { return vec![] };
    csv_rows(&text)
        .into_iter()
        .map(|r| {
            let day = get(&r, "day").to_string();
            let vals = r
                .into_iter()
                .filter(|(k, _)| k != "day")
                .map(|(k, v)| (k, if v.is_empty() { None } else { v.parse().ok() }))
                .collect();
            (day, vals)
        })
        .collect()
}

/// {indian_day: us_close}: the S&P 500 close of the last US session dated before that Indian day.
pub fn history_cues(days: &[String]) -> Vec<(String, f64)> {
    let us: Vec<(String, f64)> = global_daily()
        .into_iter()
        .filter_map(|(d, vals)| {
            vals.iter().find(|(k, _)| k == "spx").and_then(|(_, v)| *v).filter(|v| *v != 0.0).map(|v| (d, v))
        })
        .collect();
    let us_days: Vec<&str> = us.iter().map(|(d, _)| d.as_str()).collect();
    let mut out: Vec<(String, f64)> = vec![];
    for day in days {
        let key = &day[..day.len().min(10)];
        let i = us_days.partition_point(|d| *d < key) as isize - 1;
        if i >= 0 {
            let k = key.to_string();
            if let Some(slot) = out.iter_mut().find(|(d, _)| *d == k) {
                slot.1 = us[i as usize].1;
            } else {
                out.push((k, us[i as usize].1));
            }
        }
    }
    out
}

/// The shipped calendar of scheduled market events.
pub fn history_events() -> Vec<Event> {
    let Some(text) = read_file("events_history.csv") else { return vec![] };
    csv_rows(&text)
        .iter()
        .filter_map(|r| {
            let day = crate::clock::parse_date(get(r, "day"))?;
            let at = match get(r, "at") {
                "" => None,
                t => crate::clock::parse_time(t),
            };
            Event::new(day, get(r, "category"), get(r, "title"), get(r, "importance").parse().unwrap_or(1), at, get(r, "source"))
                .ok()
        })
        .collect()
}
