//! The desk's recorders and its prediction log.
//!
//! What is collected here cannot be fetched again later (live bid and ask of stock options, the overnight cues at
//! 8:45, which stocks were in the F&O ban), so it runs from the day it is deployed. Every recorder is a short job
//! of the desk's binary (`optionselling-rs record <job>`) started by a systemd timer, in a process of its own:
//!
//! * a fault in a recorder cannot stop the desk (the release build aborts a process that panics);
//! * outside its own minutes a job uses no memory;
//! * each job can be switched on on either server (deploy/recorders).
//!
//! | job           | when (IST)                    | what                                                          |
//! |---------------|-------------------------------|---------------------------------------------------------------|
//! | `quotes`      | 09:14 to 15:31, every 5 min   | bid, ask, volume, OI of F&O stocks' near-the-money options    |
//! | `flow`        | 15:40, again 19:45            | OI change, PCR, IV rank, skew per underlying; FII and DII     |
//! | `cues`        | 08:00 to 09:07, and 15:31     | GIFT Nifty, US close, crude, USD/INR                          |
//! | `closes`      | 07:45, 08:50, 12:20, 14:30    | US and Tokyo closes, for BTST v2 ([`closes`])                 |
//! | `calendar`    | 08:10 and 20:00               | F&O ban list, results dates                                   |
//! | `predictions` | 16:10                         | every model's predictions, scored against what happened       |
//! | `stocks`      | 16:25, again 18:40            | the stock models' forecasts and both pickers, scored later    |
//! | `stock_algo`  | 08:50 to 15:31                | the stock algo's paper books ([`stock_algo`])                 |
//! | `movers`      | 09:14 to 15:33, every 2.5 min | every liquid NSE stock that is up 4% or more ([`movers`])     |
//! | `benchmarks`  | Saturday 07:30                | how good every model is now, and whether it has drifted       |
//! | `plan`        | by hand; else inside others   | the breakout plan for the next morning, if it has none ([`plan`]) |
//! | `check`       | by hand                       | which sources answer from this machine                        |
//!
//! **Nothing here changes a trade of the desk's.** The stock algo keeps paper books of its own; the jobs write only their own files in `<database folder>/recorder/` and open
//! the desk's database read-only. In particular the cues do not go into the desk's `global_cues` table: the
//! overnight module reads that one, so filling it would change its lean. The one file meant for the desk is
//! `world_closes.csv` in the folder the desks share: BTST v2 reads the overseas closes since its training from it.

pub mod bench;
pub mod calendar;
pub mod closes;
pub mod cues;
pub mod db;
pub mod flow;
pub mod harvest;
pub mod jobs;
pub mod master;
pub mod models;
pub mod movers;
pub mod net;
pub mod plan;
pub mod predlog;
pub mod quotes;
pub mod stock_algo;
pub mod stocks;
pub mod views;

/// Errors are plain text: each ends up in the job's row (`job_runs`) and in the journal.
pub type Res<T> = Result<T, String>;

pub(crate) fn text<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

/// A finite number, else None (for SQLite and JSON).
pub(crate) fn fin(x: f64) -> Option<f64> {
    x.is_finite().then_some(x)
}

/// `x` rounded to `d` decimals.
pub(crate) fn rnd(x: f64, d: i32) -> f64 {
    let p = 10f64.powi(d);
    (x * p).round() / p
}

/// Median of the finite values (NaN when there are none). Sorts `v`.
pub(crate) fn median(v: &mut Vec<f64>) -> f64 {
    quantile(v, 0.5)
}

/// Linear-interpolated quantile of the finite values (NaN when there are none). Sorts `v`.
pub(crate) fn quantile(v: &mut Vec<f64>, q: f64) -> f64 {
    v.retain(|x| x.is_finite());
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_by(f64::total_cmp);
    let pos = q.clamp(0.0, 1.0) * (v.len() - 1) as f64;
    let (lo, hi) = (pos.floor() as usize, pos.ceil() as usize);
    v[lo] + (v[hi] - v[lo]) * (pos - lo as f64)
}

#[cfg(test)]
mod unit {
    #[test]
    fn quantiles() {
        let mut v = vec![4.0, 1.0, f64::NAN, 3.0, 2.0];
        assert_eq!(super::median(&mut v), 2.5);
        assert_eq!(super::quantile(&mut v, 1.0), 4.0);
        assert!(super::median(&mut vec![]).is_nan());
    }
}
