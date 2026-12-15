//! The index a desk process trades: Nifty 50 (the default) or Nifty Bank (underlyings.py).
//!
//! One process works on one underlying, chosen by the `OPTIONSELLING_UNDERLYING` environment variable
//! (`nifty`, the default, or `banknifty`; also `bank`, `niftybank`, `nifty50`) or by the binary's
//! `--underlying` flag, which calls [`set_active`] before anything reads the choice. Everything that used to be
//! fixed to Nifty (lot, strike step, the trained-model folder, the daily history, the minute series, the broker's
//! index code, point-sized settings such as spread widths) reads it from [`active`], so with nothing set every
//! Nifty number stays as it was.
//!
//! Bank Nifty differences worth knowing:
//! * weekly options ended with the 13 Nov 2024 expiry; since then only the monthly (last Wednesday until
//!   Aug 2025, last Tuesday from Sep 2025, moved earlier when that day is a holiday). Real expiries come from
//!   the NSE F&O bhavcopy (`trained/banknifty/expiries.csv`), the rule only beyond it.
//! * no volatility index of its own: India VIX is used as the market's fear gauge.
//! * the lot changed many times (25, 15, 30, 35, 30); the desk uses today's lot (30).

use crate::clock::parse_date;
use crate::num::py_round0;
use chrono::{Datelike, Duration, NaiveDate};
use once_cell::sync::{Lazy, OnceCell};
use std::collections::BTreeSet;

/// One index the desk can trade.
#[derive(Debug, PartialEq)]
pub struct Underlying {
    /// "nifty" / "banknifty"
    pub key: &'static str,
    /// index name as brokers print it ("NIFTY 50", "NIFTY BANK")
    pub name: &'static str,
    /// short name for the page ("Nifty 50", "Bank Nifty")
    pub label: &'static str,
    /// symbol in the F&O bhavcopy and broker option symbols ("NIFTY", "BANKNIFTY")
    pub fo_symbol: &'static str,
    pub kite_token: i64,
    /// INDstocks NIDX scrip id of the index ("40000001", "40000003")
    pub indstocks_id: &'static str,
    pub strike_step: f64,
    /// today's lot, used for every live and backtest trade
    pub lot: i64,
    /// point-sized settings (spread wings, smallest stop) relative to Nifty
    pub points_scale: f64,
    /// sub-folder of the trained folder with this index's model files (None: the trained folder itself)
    pub trained_subdir: Option<&'static str>,
    /// daily history csv inside the model folder
    pub history_name: &'static str,
    /// 1-minute series in the minute store
    pub minute_series: &'static str,
    /// last weekly expiry (None: still weekly)
    pub weekly_until: Option<NaiveDate>,
}

impl Underlying {
    pub fn is_nifty(&self) -> bool {
        self.key == "nifty"
    }

    /// The broker's REST code of the index ("NIDX_40000001").
    pub fn index_code(&self) -> String {
        format!("NIDX_{}", self.indstocks_id)
    }

    /// The desk's default unit multiple: Nifty keeps its desk default 75, other indices today's lot.
    pub fn unit_multiple(&self) -> i64 {
        if self.is_nifty() {
            75
        } else {
            self.lot
        }
    }

    /// A Nifty point setting (spread width, stop floor) in this index's points; on its strike grid unless
    /// `grid` is false.
    pub fn points(&self, nifty_points: f64, grid: bool) -> f64 {
        if self.points_scale == 1.0 {
            return nifty_points;
        }
        let x = nifty_points * self.points_scale;
        if grid {
            let on_grid = py_round0(x / self.strike_step) * self.strike_step;
            if self.strike_step > on_grid {
                self.strike_step
            } else {
                on_grid
            }
        } else {
            x
        }
    }

    /// A price rounded to this index's strike grid (Python `round(x / step) * step`).
    pub fn round_strike(&self, x: f64) -> f64 {
        py_round0(x / self.strike_step) * self.strike_step
    }
}

pub static NIFTY: Underlying = Underlying {
    key: "nifty",
    name: "NIFTY 50",
    label: "Nifty 50",
    fo_symbol: "NIFTY",
    kite_token: 256265,
    indstocks_id: "40000001",
    strike_step: 50.0,
    lot: 65,
    points_scale: 1.0,
    trained_subdir: None,
    history_name: "nifty_vix_daily.csv",
    minute_series: "nifty_1m",
    weekly_until: None,
};

static BANKNIFTY_WEEKLY_UNTIL: Lazy<NaiveDate> = Lazy::new(|| NaiveDate::from_ymd_opt(2024, 11, 13).unwrap());

pub static BANKNIFTY: Lazy<Underlying> = Lazy::new(|| Underlying {
    key: "banknifty",
    name: "NIFTY BANK",
    label: "Bank Nifty",
    fo_symbol: "BANKNIFTY",
    kite_token: 260105,
    indstocks_id: "40000003",
    strike_step: 100.0,
    lot: 30,
    points_scale: 2.0,
    trained_subdir: Some("banknifty"),
    history_name: "banknifty_vix_daily.csv",
    minute_series: "banknifty_1m",
    weekly_until: Some(*BANKNIFTY_WEEKLY_UNTIL),
});

/// Every underlying, Nifty first.
pub fn all() -> [&'static Underlying; 2] {
    [&NIFTY, &BANKNIFTY]
}

/// The underlying named `key` (case and spaces ignored; aliases bank, niftybank, nifty50).
pub fn get(key: &str) -> Result<&'static Underlying, String> {
    let k: String = key.trim().to_lowercase().chars().filter(|c| *c != ' ').collect();
    let k = match k.as_str() {
        "bank" | "niftybank" => "banknifty",
        "nifty50" | "" => "nifty",
        other => other,
    };
    all().into_iter().find(|u| u.key == k).ok_or_else(|| format!("unknown underlying '{k}': use one of nifty, banknifty"))
}

/// The choice from `OPTIONSELLING_UNDERLYING` (Nifty when unset).
pub fn from_env() -> Result<&'static Underlying, String> {
    get(&std::env::var("OPTIONSELLING_UNDERLYING").unwrap_or_default())
}

static ACTIVE: OnceCell<&'static Underlying> = OnceCell::new();

/// `ACTIVE`: the underlying of this process. Read once, from [`set_active`] or else the environment; an
/// unknown name in the environment stops the process (the Python module raises at import).
pub fn active() -> &'static Underlying {
    ACTIVE.get_or_init(|| match from_env() {
        Ok(u) => u,
        Err(e) => panic!("OPTIONSELLING_UNDERLYING: {e}"),
    })
}

/// Fixes the process's underlying before anything reads it. Calling it again with the same index is fine;
/// another index after the first read is an error (the desk's caches would mix the two).
pub fn set_active(key: &str) -> Result<&'static Underlying, String> {
    let u = get(key)?;
    let got = ACTIVE.get_or_init(|| u);
    if std::ptr::eq(*got, u) {
        Ok(u)
    } else {
        Err(format!("the desk already runs on {}; start another process for {}", got.key, u.key))
    }
}

// ---- the algo's capital (each index's own) ----------------------------------------------------------------

/// The algo books' capital when nothing sets it: Rs 2.5 lakh (the user's limit of 12 Dec 2026).
pub const DEFAULT_ALGO_CAPITAL: f64 = 250_000.0;
static ALGO_CAPITAL: OnceCell<f64> = OnceCell::new();

/// Sets this process's algo capital (`--algo-capital`) before anything reads it.
pub fn set_algo_capital(v: f64) -> Result<f64, String> {
    if !(v.is_finite() && v >= 10_000.0) {
        return Err(format!("algo capital must be a number of rupees, at least 10000 (got {v})"));
    }
    let got = *ALGO_CAPITAL.get_or_init(|| v);
    if got == v {
        Ok(v)
    } else {
        Err(format!("the algo capital is already Rs {got}"))
    }
}

/// The capital (margin) the algo books of this process trade within: `--algo-capital`, else
/// `OPTIONSELLING_ALGO_CAPITAL`, else Rs 2.5 lakh. One process runs one index, so each index has its own.
pub fn algo_capital() -> f64 {
    *ALGO_CAPITAL.get_or_init(|| {
        std::env::var("OPTIONSELLING_ALGO_CAPITAL")
            .ok()
            .and_then(|v| v.trim().replace(',', "").parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 10_000.0)
            .unwrap_or(DEFAULT_ALGO_CAPITAL)
    })
}

/// "Rs 2.5 lakh" style text for an amount of rupees.
pub fn lakh_text(v: f64) -> String {
    let l = v / 100_000.0;
    let t = format!("{:.2}", l);
    let t = t.trim_end_matches('0').trim_end_matches('.');
    format!("Rs {t} lakh")
}

// ---- Bank Nifty expiries ---------------------------------------------------------------------------------

static RECORDED: Lazy<Vec<NaiveDate>> = Lazy::new(|| {
    let Some(text) = crate::trained::read_file_of(&BANKNIFTY, "expiries.csv") else { return vec![] };
    let mut lines = text.lines();
    let header = lines.next().map(crate::trained::split_csv).unwrap_or_default();
    let Some(col) = header.iter().position(|h| h == "expiry") else { return vec![] };
    let mut out: Vec<NaiveDate> = lines
        .filter(|l| !l.is_empty())
        .filter_map(|l| crate::trained::split_csv(l).get(col).and_then(|v| parse_date(v)))
        .collect();
    out.sort();
    out
});

/// Real Bank Nifty option expiries from the bhavcopy (expiries.csv in its trained folder), oldest first.
pub fn recorded_expiries() -> &'static [NaiveDate] {
    &RECORDED
}

fn last_weekday(year: i32, month: u32, weekday: u32) -> NaiveDate {
    let first_next = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)
    }
    .unwrap();
    let mut d = first_next - Duration::days(1);
    while d.weekday().num_days_from_monday() != weekday {
        d -= Duration::days(1);
    }
    d
}

/// Bank Nifty expiries between `start` and `end`: the recorded ones, then the monthly rule (last Tuesday, the
/// trading day before when it is a holiday) for months after the last recorded expiry. `today` stands in for
/// Python's `date.today()` when there are no trading days.
pub fn banknifty_expiry_calendar_with(
    recorded: &[NaiveDate],
    trading_days: &[NaiveDate],
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
    today: NaiveDate,
) -> Vec<NaiveDate> {
    let mut days: Vec<NaiveDate> = trading_days.to_vec();
    days.sort();
    let known: BTreeSet<NaiveDate> = days.iter().copied().collect();
    // recorded expiries up to ~2 months past the data (the near months are listed); the rule after that,
    // since only quarterly long-dated contracts are listed further out
    let horizon = days.last().copied().unwrap_or(today) + Duration::days(75);
    let rec: Vec<NaiveDate> = recorded.iter().copied().filter(|e| *e <= horizon).collect();
    let mut out: Vec<NaiveDate> = rec
        .iter()
        .copied()
        .filter(|e| start.map(|s| *e >= s).unwrap_or(true) && end.map(|x| *e <= x).unwrap_or(true))
        .collect();
    let last = rec.last().copied().unwrap_or_else(|| NaiveDate::from_ymd_opt(2025, 8, 31).unwrap());
    let (mut y, mut m) = (last.year(), last.month());
    let stop = end.unwrap_or_else(|| match days.last() {
        Some(d) => *d + Duration::days(200),
        None => last + Duration::days(200),
    });
    loop {
        m += 1;
        if m > 12 {
            y += 1;
            m = 1;
        }
        let mut e = last_weekday(y, m, 1);
        if e > stop {
            break;
        }
        if !days.is_empty() && e <= days[days.len() - 1] {
            while !known.contains(&e) && e > days[0] {
                e -= Duration::days(1);
            }
        } else {
            let wd = e.weekday().num_days_from_monday();
            if wd >= 5 {
                e -= Duration::days(wd as i64 - 4);
            }
        }
        if e > last && start.map(|s| e >= s).unwrap_or(true) {
            out.push(e);
        }
    }
    let set: BTreeSet<NaiveDate> = out.into_iter().collect();
    set.into_iter().collect()
}

/// [`banknifty_expiry_calendar_with`] on the recorded expiries and the computer's date.
pub fn banknifty_expiry_calendar(trading_days: &[NaiveDate], start: Option<NaiveDate>, end: Option<NaiveDate>) -> Vec<NaiveDate> {
    banknifty_expiry_calendar_with(recorded_expiries(), trading_days, start, end, chrono::Local::now().date_naive())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        parse_date(s).unwrap()
    }

    #[test]
    fn registry() {
        assert_eq!(get("").unwrap().key, "nifty");
        assert_eq!(get("Bank Nifty").unwrap().key, "banknifty");
        assert_eq!(get("NIFTY50").unwrap().key, "nifty");
        assert!(get("sensex").is_err());
        assert_eq!(NIFTY.points(100.0, true), 100.0);
        assert_eq!(BANKNIFTY.points(100.0, true), 200.0);
        assert_eq!(BANKNIFTY.points(150.0, true), 300.0);
        assert_eq!(BANKNIFTY.points(25.0, false), 50.0);
        assert_eq!(BANKNIFTY.points(10.0, true), 100.0);
        assert_eq!(NIFTY.unit_multiple(), 75);
        assert_eq!(BANKNIFTY.unit_multiple(), 30);
        assert_eq!(BANKNIFTY.index_code(), "NIDX_40000003");
        assert_eq!(BANKNIFTY.round_strike(55_049.0), 55_000.0);
        assert_eq!(BANKNIFTY.round_strike(55_050.0), 55_000.0);
        assert_eq!(BANKNIFTY.round_strike(55_150.0), 55_200.0);
    }

    #[test]
    fn recorded_bank_nifty_expiries() {
        let rec = recorded_expiries();
        assert!(rec.len() > 400, "expiries.csv not read");
        assert!(rec.windows(2).all(|w| w[0] < w[1]));
        assert!(rec.contains(&d("2024-11-13")));
    }

    #[test]
    fn monthly_rule_after_the_records() {
        let rec = [d("2026-11-24")];
        let days: Vec<NaiveDate> = vec![d("2026-12-01"), d("2026-12-28"), d("2026-12-30")];
        let cal = banknifty_expiry_calendar_with(&rec, &days, None, Some(d("2027-03-31")), d("2026-12-15"));
        // 29 Dec 2026 is not a session in `days`: the session before (28 Dec) stands in
        assert_eq!(cal, vec![d("2026-11-24"), d("2026-12-28"), d("2027-01-26"), d("2027-02-23"), d("2027-03-30")]);
    }
}
