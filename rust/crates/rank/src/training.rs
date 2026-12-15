//! Daily Nifty option chains from the combined NSE F&O bhavcopy file (training.chain_history). The training
//! functions of training.py (sklearn, lightgbm, torch) stay in Python.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use dcore::clock::{parse_date, session_bounds, Dt};
use dcore::config::Settings;
use dcore::model::{ChainFrame, ChainRow, Kind};
use quant::util::Bar;
use store::util::{dict_reader, DictRow};

/// Python's `float(text)` (surrounding blanks allowed); None for text that is not a number.
pub fn py_float(text: &str) -> Option<f64> {
    let t = text.trim();
    t.parse::<f64>().ok().or_else(|| t.replace('_', "").parse::<f64>().ok())
}

fn field<'a>(r: &'a DictRow, k: &str) -> &'a str {
    r.get(k).and_then(|v| v.as_deref()).unwrap_or("")
}

/// `float(r[k] or 0)`.
fn num_or0(r: &DictRow, k: &str) -> Result<f64, String> {
    let s = field(r, k);
    if s.is_empty() {
        return Ok(0.0);
    }
    py_float(s).ok_or_else(|| format!("could not convert string to float: '{s}'"))
}

fn num(r: &DictRow, k: &str) -> Result<f64, String> {
    let s = field(r, k);
    py_float(s).ok_or_else(|| format!("could not convert string to float: '{s}'"))
}

/// [(close time, ChainFrame)] per day from the combined Nifty F&O file text: options that traded that day
/// (`min_contracts`) on the nearest `expiries` expiries, the near futures close, the day's close as spot and the
/// VIX close (Python defaults: expiries 4, min_contracts 1.0). An Err is Python's ValueError on a bad field.
pub fn chain_history_text(text: &str, bars: &[Bar], expiries: usize, min_contracts: f64, cfg: &Settings) -> Result<Vec<(Dt, ChainFrame)>, String> {
    let by_bar: HashMap<&str, &Bar> = bars.iter().map(|b| (b.day.as_str(), b)).collect();
    let mut out = vec![];
    let flush = |day: &str, opts: &[DictRow], futs: &[DictRow], out: &mut Vec<(Dt, ChainFrame)>| -> Result<(), String> {
        let Some(bar) = by_bar.get(day) else { return Ok(()) };
        if opts.is_empty() {
            return Ok(());
        }
        let d = parse_date(day).ok_or_else(|| format!("Invalid isoformat string: '{day}'"))?;
        let live: Vec<&str> = opts
            .iter()
            .map(|r| field(r, "expiry"))
            .filter(|e| *e >= day)
            .collect::<BTreeSet<&str>>()
            .into_iter()
            .take(expiries)
            .collect();
        let mut rows = vec![];
        for r in opts {
            let e = field(r, "expiry");
            if !live.contains(&e) {
                continue;
            }
            let expiry = parse_date(e).ok_or_else(|| format!("Invalid isoformat string: '{e}'"))?;
            let kind = if field(r, "kind") == "CE" { Kind::Upper } else { Kind::Lower };
            let mut row = ChainRow::new(expiry, num(r, "strike")?, kind);
            row.ltp = num(r, "close")?;
            row.volume = num_or0(r, "contracts")?;
            row.oi = num_or0(r, "oi")?;
            rows.push(row.normalized());
        }
        let mut fut: Vec<&DictRow> = futs.iter().filter(|r| field(r, "expiry") >= day).collect();
        fut.sort_by(|a, b| field(a, "expiry").cmp(field(b, "expiry")));
        let ts = session_bounds(d, cfg).1;
        let mut frame = ChainFrame::new(ts, bar.close);
        frame.rows = rows;
        frame.futures = match fut.first() {
            Some(f) => num(f, "close")?,
            None => f64::NAN,
        };
        frame.vix = match bar.vix_close {
            Some(v) if v != 0.0 => v,
            _ => f64::NAN,
        };
        frame.source = "nse_bhavcopy".into();
        out.push((ts, frame));
        Ok(())
    };
    let (_, records) = dict_reader(text);
    let mut day: Option<String> = None;
    let (mut opts, mut futs): (Vec<DictRow>, Vec<DictRow>) = (vec![], vec![]);
    for r in records {
        let rd = field(&r, "day").to_string();
        if day.as_deref() != Some(rd.as_str()) {
            if let Some(d) = &day {
                flush(d, &opts, &futs, &mut out)?;
            }
            day = Some(rd);
            opts = vec![];
            futs = vec![];
        }
        if field(&r, "instrument") == "FUT" {
            futs.push(r);
        } else if num_or0(&r, "contracts")? >= min_contracts && num_or0(&r, "close")? > 0.0 {
            opts.push(r);
        }
    }
    if let Some(d) = &day {
        flush(d, &opts, &futs, &mut out)?;
    }
    Ok(out)
}

/// `chain_history(chain_csv, bars, expiries, min_contracts, cfg)` reading the file.
pub fn chain_history(chain_csv: &Path, bars: &[Bar], expiries: usize, min_contracts: f64, cfg: &Settings) -> Result<Vec<(Dt, ChainFrame)>, String> {
    let text = std::fs::read_to_string(chain_csv).map_err(|e| e.to_string())?;
    chain_history_text(&text, bars, expiries, min_contracts, cfg)
}
