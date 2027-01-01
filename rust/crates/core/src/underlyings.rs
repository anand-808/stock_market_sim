//! The index a desk process trades: Nifty 50 (the default), Nifty Bank, Sensex, Fin Nifty, Nifty Midcap Select or
//! Nifty Next 50 (underlyings.py).
//!
//! One process works on one underlying, chosen by the `OPTIONSELLING_UNDERLYING` environment variable
//! (`nifty`, the default, `banknifty`, `sensex`, `finnifty`, `midcpnifty` or `niftynxt50`; also `bank`, `niftybank`,
//! `nifty50`, `midcap`, `next50`) or by the binary's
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
//!
//! The indices of the index selector (one desk, one address; see `app::indices`):
//! * Sensex trades on BSE: index code `BIDX_…`, options `BFO_…`. Weekly options, Thursday since Sep 2025
//!   (Tuesday Jan-Aug 2025, Friday before). Lot 20, strikes 100 apart.
//! * Fin Nifty (lot 60, step 50), Nifty Midcap Select (lot 120, step 25) and Nifty Next 50 (lot 25, step 100):
//!   NSE, monthly only since Nov 2024 (last Tuesday since Sep 2025, the session before on a holiday).
//!   Their INDstocks index codes are from the INDstocks index list of 21 Dec 2026, where they are named "Nifty
//!   Financial" (40000100), "Nifty Midcap Sel" (40000093) and "Nifty Next 50" (40000040). The minute history and
//!   the opening catch-up need the code; with none they asked for "NIDX_" and got nothing. A feed given no id
//!   still finds one in the instrument master by [`Underlying::master_symbols`].
//! Lots, steps and expiry days are as the brokers' chains showed them on 17 Dec 2026.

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
    /// the lot the models were trained and tested with. New profile trades use their expiry's own, from the exchange's
    /// contract list, and this one only where the list does not say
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
    /// "NSE" or "BSE": where the index and its options trade
    pub exchange: &'static str,
    /// the practice (synthetic) market's starting level
    pub practice_spot: f64,
    /// TradingView symbol of the index ("NSE:NIFTY")
    pub tradingview: &'static str,
    /// the index's page name on Groww ("nifty" in groww.in/charts/indices/nifty)
    pub groww_slug: &'static str,
    /// names the index can carry in a broker's instrument master (to find its code there)
    pub master_symbols: &'static [&'static str],
    /// how its options expire after the recorded expiries end (see [`expiry_calendar`])
    pub expiry_rule: &'static [ExpiryEra],
}

/// When an index's options expire, from a date on: weekly or the month's last such weekday.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpirySchedule {
    /// every week on this weekday (0 Monday .. 4 Friday)
    Weekly(u32),
    /// the month's last such weekday
    Monthly(u32),
}

/// One era of an index's expiry rule: `schedule` applies to expiries on or after `from` (YYYY-MM-DD).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExpiryEra {
    pub from: &'static str,
    pub schedule: ExpirySchedule,
}

const fn era(from: &'static str, schedule: ExpirySchedule) -> ExpiryEra {
    ExpiryEra { from, schedule }
}

// Nifty: weekly Thursday, Tuesday from Sep 2025 (kept for completeness; Nifty's own code has its rule).
static NIFTY_RULE: [ExpiryEra; 2] = [era("2000-01-01", ExpirySchedule::Weekly(3)), era("2025-09-01", ExpirySchedule::Weekly(1))];
// Bank Nifty: monthly last Tuesday after its records (banknifty_expiry_calendar keeps its own code).
static BANKNIFTY_RULE: [ExpiryEra; 1] = [era("2000-01-01", ExpirySchedule::Monthly(1))];
// Sensex: weekly Friday, Tuesday from Jan 2025, Thursday from Sep 2025.
static SENSEX_RULE: [ExpiryEra; 3] =
    [era("2000-01-01", ExpirySchedule::Weekly(4)), era("2025-01-01", ExpirySchedule::Weekly(1)), era("2025-09-01", ExpirySchedule::Weekly(3))];
// NSE monthly-only indices: last Thursday Jan-Aug 2025, last Tuesday from Sep 2025 (earlier eras come from the
// recorded expiries; the rule only fills months after them).
static NSE_MONTHLY_RULE: [ExpiryEra; 2] = [era("2000-01-01", ExpirySchedule::Monthly(3)), era("2025-09-01", ExpirySchedule::Monthly(1))];

impl Underlying {
    pub fn is_nifty(&self) -> bool {
        self.key == "nifty"
    }

    /// Its name inside a sentence: "Nifty", or the label ("Bank Nifty").
    pub fn spoken(&self) -> &'static str {
        if self.is_nifty() {
            "Nifty"
        } else {
            self.label
        }
    }

    /// Trades on BSE (Sensex): index codes BIDX, options BFO.
    pub fn is_bse(&self) -> bool {
        self.exchange == "BSE"
    }

    /// The broker's code prefix of the index: "NIDX" (NSE) or "BIDX" (BSE).
    pub fn index_prefix(&self) -> &'static str {
        if self.is_bse() {
            "BIDX"
        } else {
            "NIDX"
        }
    }

    /// The broker's code prefix of the index's options and futures: "NFO" or "BFO".
    pub fn fo_prefix(&self) -> &'static str {
        if self.is_bse() {
            "BFO"
        } else {
            "NFO"
        }
    }

    /// The broker's REST code of the index ("NIDX_40000001", "BIDX_40000006"); empty id when not known.
    pub fn index_code(&self) -> String {
        format!("{}_{}", self.index_prefix(), self.indstocks_id)
    }

    /// The short name the page uses: "Nifty" for Nifty 50, else the label.
    pub fn short_label(&self) -> &'static str {
        if self.is_nifty() {
            "Nifty"
        } else {
            self.label
        }
    }

    /// The SQLite file of this index's desk: data/telemetry.db for Nifty, data/telemetry_<key>.db otherwise.
    pub fn default_db(&self) -> String {
        if self.is_nifty() {
            "data/telemetry.db".into()
        } else {
            format!("data/telemetry_{}.db", self.key)
        }
    }

    /// The first day of the expiry era that `day` is in.
    fn era_start_on(&self, day: NaiveDate) -> NaiveDate {
        let mut out = NaiveDate::MIN;
        for e in self.expiry_rule {
            if let Some(f) = parse_date(e.from).filter(|f| day >= *f) {
                out = f;
            }
        }
        out
    }

    /// The day the expiry rule names in that era (`day` is the era's first or any later date).
    fn schedule_on(&self, day: NaiveDate) -> ExpirySchedule {
        let mut out = self.expiry_rule.first().map(|e| e.schedule).unwrap_or(ExpirySchedule::Weekly(3));
        for e in self.expiry_rule {
            if parse_date(e.from).is_some_and(|f| day >= f) {
                out = e.schedule;
            }
        }
        out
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
    exchange: "NSE",
    practice_spot: 24000.0,
    tradingview: "NSE:NIFTY",
    groww_slug: "nifty",
    master_symbols: &["NIFTY", "NIFTY 50"],
    expiry_rule: &NIFTY_RULE,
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
    exchange: "NSE",
    practice_spot: 55000.0,
    tradingview: "NSE:BANKNIFTY",
    groww_slug: "nifty-bank",
    master_symbols: &["BANKNIFTY", "NIFTY BANK"],
    expiry_rule: &BANKNIFTY_RULE,
});

static MONTHLY_FROM_NOV_2024: Lazy<NaiveDate> = Lazy::new(|| NaiveDate::from_ymd_opt(2024, 11, 19).unwrap());

/// Sensex (BSE): weekly Thursday options, strikes 100 apart. Lot 20 until the 31 Dec 2026 expiry and 25 from January 2027;
/// 20 stays here because its models were trained with it.
pub static SENSEX: Lazy<Underlying> = Lazy::new(|| Underlying {
    key: "sensex",
    name: "SENSEX",
    label: "Sensex",
    fo_symbol: "SENSEX",
    kite_token: 265,
    indstocks_id: "40000006",
    strike_step: 100.0,
    lot: 20,
    points_scale: 3.0,
    trained_subdir: Some("sensex"),
    history_name: "sensex_vix_daily.csv",
    minute_series: "sensex_1m",
    weekly_until: None,
    exchange: "BSE",
    practice_spot: 80000.0,
    tradingview: "BSE:SENSEX",
    groww_slug: "sp-bse-sensex",
    master_symbols: &["SENSEX", "S&P BSE SENSEX", "BSE SENSEX"],
    expiry_rule: &SENSEX_RULE,
});

/// Fin Nifty (Nifty Financial Services, NSE): monthly options, lot 60, strikes 50 apart.
pub static FINNIFTY: Lazy<Underlying> = Lazy::new(|| Underlying {
    key: "finnifty",
    name: "NIFTY FIN SERVICE",
    label: "Fin Nifty",
    fo_symbol: "FINNIFTY",
    kite_token: 257801,
    indstocks_id: "40000100",
    strike_step: 50.0,
    lot: 60,
    points_scale: 1.0,
    trained_subdir: Some("finnifty"),
    history_name: "finnifty_vix_daily.csv",
    minute_series: "finnifty_1m",
    weekly_until: Some(*MONTHLY_FROM_NOV_2024),
    exchange: "NSE",
    practice_spot: 27000.0,
    tradingview: "NSE:CNXFINANCE",
    groww_slug: "nifty-financial-services",
    master_symbols: &["FINNIFTY", "NIFTY FIN SERVICE", "NIFTY FINANCIAL SERVICES", "NIFTYFIN", "NIFTY FINANCIAL"],
    expiry_rule: &NSE_MONTHLY_RULE,
});

/// Nifty Midcap Select (NSE): monthly options, lot 120, strikes 25 apart.
pub static MIDCPNIFTY: Lazy<Underlying> = Lazy::new(|| Underlying {
    key: "midcpnifty",
    name: "NIFTY MID SELECT",
    label: "Midcap Select",
    fo_symbol: "MIDCPNIFTY",
    kite_token: 288009,
    indstocks_id: "40000093",
    strike_step: 25.0,
    lot: 120,
    points_scale: 0.5,
    trained_subdir: Some("midcpnifty"),
    history_name: "midcpnifty_vix_daily.csv",
    minute_series: "midcpnifty_1m",
    weekly_until: Some(*MONTHLY_FROM_NOV_2024),
    exchange: "NSE",
    practice_spot: 13500.0,
    tradingview: "NSE:NIFTY_MID_SELECT",
    groww_slug: "nifty-midcap-select",
    master_symbols: &["MIDCPNIFTY", "NIFTY MID SELECT", "NIFTY MIDCAP SELECT", "NIFTY MIDCAP SEL"],
    expiry_rule: &NSE_MONTHLY_RULE,
});

/// Nifty Next 50 (NSE): monthly options, lot 25, strikes 100 apart (thin open interest in Dec 2026).
pub static NIFTYNXT50: Lazy<Underlying> = Lazy::new(|| Underlying {
    key: "niftynxt50",
    name: "NIFTY NEXT 50",
    label: "Next 50",
    fo_symbol: "NIFTYNXT50",
    kite_token: 270857,
    indstocks_id: "40000040",
    strike_step: 100.0,
    lot: 25,
    points_scale: 3.0,
    trained_subdir: Some("niftynxt50"),
    history_name: "niftynxt50_vix_daily.csv",
    minute_series: "niftynxt50_1m",
    weekly_until: Some(*MONTHLY_FROM_NOV_2024),
    exchange: "NSE",
    practice_spot: 68000.0,
    tradingview: "NSE:NIFTYJR",
    groww_slug: "nifty-next-50",
    master_symbols: &["NIFTYNXT50", "NIFTY NEXT 50", "NIFTYJR"],
    expiry_rule: &NSE_MONTHLY_RULE,
});

/// Every underlying, Nifty first, then Bank Nifty, then the selector's indices in the plan's order.
pub fn all() -> [&'static Underlying; 6] {
    [&NIFTY, &BANKNIFTY, &SENSEX, &FINNIFTY, &MIDCPNIFTY, &NIFTYNXT50]
}

/// Indices the desk leaves out (since 27 Dec 2026): no engine, no page, no place in the
/// drop-down, no models. The search still finds their options, which trade in the simulator at their own quote, and
/// what was recorded about them stays.
pub fn search_only(key: &str) -> bool {
    key == "niftynxt50"
}

/// Every underlying the desk has a page for: [`all`] without the [`search_only`] ones.
pub fn offered() -> impl Iterator<Item = &'static Underlying> {
    all().into_iter().filter(|u| !search_only(u.key))
}

// ---- the index selector ----------------------------------------------------------------------------------------

static SELECTOR_EXTRA: OnceCell<Vec<&'static Underlying>> = OnceCell::new();

/// The selector's indices besides Nifty from a list such as "banknifty,sensex,finnifty" (Nifty in the list is left
/// out: it is the desk itself, and so is a [`search_only`] index, which an older setting may still name).
pub fn parse_indices(list: &str) -> Result<Vec<&'static Underlying>, String> {
    let mut out: Vec<&'static Underlying> = vec![];
    for part in list.split([',', ' ']).map(str::trim).filter(|p| !p.is_empty()) {
        let u = get(part)?;
        if u.key != "nifty" && !search_only(u.key) && !out.iter().any(|o| o.key == u.key) {
            out.push(u);
        }
    }
    Ok(out)
}

/// One desk: Bank Nifty is always in the selector (first after Nifty), then the listed indices.
fn with_bank_nifty(listed: Vec<&'static Underlying>) -> Vec<&'static Underlying> {
    let mut out: Vec<&'static Underlying> = vec![&BANKNIFTY];
    out.extend(listed.into_iter().filter(|u| u.key != "banknifty"));
    out
}

/// Sets the selector's extra indices (`--indices`); the first call wins.
pub fn set_selector_indices(list: &str) -> Result<(), String> {
    let v = parse_indices(list)?;
    let _ = SELECTOR_EXTRA.set(with_bank_nifty(v));
    Ok(())
}

/// The selector's indices besides Nifty, each served behind the Nifty desk by an engine of its own: Bank Nifty
/// always, then `--indices`, else `$OPTIONSELLING_INDICES` (an unknown name in the variable is skipped with a
/// warning).
pub fn selector_extra() -> &'static [&'static Underlying] {
    SELECTOR_EXTRA.get_or_init(|| {
        let raw = std::env::var("OPTIONSELLING_INDICES").unwrap_or_default();
        let mut out: Vec<&'static Underlying> = vec![];
        for part in raw.split([',', ' ']).map(str::trim).filter(|p| !p.is_empty()) {
            match parse_indices(part) {
                Ok(v) => out.extend(v.into_iter().filter(|u| !out.iter().any(|o| o.key == u.key)).collect::<Vec<_>>()),
                Err(e) => log::warn!("OPTIONSELLING_INDICES: {e}"),
            }
        }
        with_bank_nifty(out)
    })
}

/// Every index the page's selector lists: Nifty, Bank Nifty, then the extra ones.
pub fn selector() -> Vec<&'static Underlying> {
    let mut v: Vec<&'static Underlying> = vec![&NIFTY];
    v.extend(selector_extra().iter().copied());
    v
}

/// The underlying named `key` (case, spaces and dashes ignored; aliases bank, niftybank, nifty50, bsesensex,
/// finnifty's niftyfin, midcap, midcapselect, next50, niftynext50).
pub fn get(key: &str) -> Result<&'static Underlying, String> {
    let k: String = key.trim().to_lowercase().chars().filter(|c| *c != ' ' && *c != '-' && *c != '_').collect();
    let k = match k.as_str() {
        "bank" | "niftybank" => "banknifty",
        "nifty50" | "" => "nifty",
        "bsesensex" | "spbsesensex" => "sensex",
        "niftyfin" | "niftyfinservice" | "niftyfinancialservices" | "fin" => "finnifty",
        "midcap" | "midcapselect" | "niftymidcapselect" | "niftymidselect" | "midcpnifty" => "midcpnifty",
        "next50" | "niftynext50" | "niftynxt50" | "niftyjr" => "niftynxt50",
        other => other,
    };
    let names: Vec<&str> = all().iter().map(|u| u.key).collect();
    all().into_iter().find(|u| u.key == k).ok_or_else(|| format!("unknown underlying '{k}': use one of {}", names.join(", ")))
}

/// Why no trade model is made for an index the algos leave alone (Python's `underlyings.NOT_TRADED`, decided 22 Dec
/// 2026). Only words for the page: what decides whether the books can trade is the model files.
pub fn not_traded(key: &str) -> Option<&'static str> {
    (key == "niftynxt50").then_some("most strikes near the money had no buyer or seller on 22 Dec 2026")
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


// ---- every index: recorded expiries, then the index's rule ---------------------------------------------------

static RECORDED_BY_KEY: Lazy<parking_lot::Mutex<std::collections::HashMap<&'static str, std::sync::Arc<Vec<NaiveDate>>>>> =
    Lazy::new(|| parking_lot::Mutex::new(std::collections::HashMap::new()));

/// Real option expiries of `u` from its expiries.csv (oldest first; empty when it has none).
pub fn recorded_expiries_of(u: &'static Underlying) -> std::sync::Arc<Vec<NaiveDate>> {
    if std::ptr::eq(u, &*BANKNIFTY) {
        return std::sync::Arc::new(RECORDED.clone());
    }
    let mut map = RECORDED_BY_KEY.lock();
    map.entry(u.key)
        .or_insert_with(|| {
            let Some(text) = crate::trained::read_file_of(u, "expiries.csv") else { return std::sync::Arc::new(vec![]) };
            let mut lines = text.lines();
            let header = lines.next().map(crate::trained::split_csv).unwrap_or_default();
            let Some(col) = header.iter().position(|h| h == "expiry") else { return std::sync::Arc::new(vec![]) };
            let mut out: Vec<NaiveDate> = lines
                .filter(|l| !l.is_empty())
                .filter_map(|l| crate::trained::split_csv(l).get(col).and_then(|v| parse_date(v)))
                .collect();
            out.sort();
            out.dedup();
            std::sync::Arc::new(out)
        })
        .clone()
}

/// The nominal expiry day of `schedule` in the week of / month of `d` (Weekly: on or after d; Monthly: in d's month).
fn nominal_after(schedule: ExpirySchedule, d: NaiveDate) -> NaiveDate {
    match schedule {
        ExpirySchedule::Weekly(wd) => {
            let ahead = (wd as i64 - d.weekday().num_days_from_monday() as i64).rem_euclid(7);
            d + Duration::days(ahead)
        }
        ExpirySchedule::Monthly(wd) => last_weekday(d.year(), d.month(), wd),
    }
}

/// Moves a nominal expiry onto a session: the session before when it is a holiday (inside the known sessions),
/// beyond them the trading day before (weekends, and the holidays the market calendar has).
fn onto_session(e: NaiveDate, days: &[NaiveDate], known: &BTreeSet<NaiveDate>) -> NaiveDate {
    let mut e = e;
    if !days.is_empty() && e <= days[days.len() - 1] {
        while !known.contains(&e) && e > days[0] {
            e -= Duration::days(1);
        }
    } else {
        // beyond the known sessions: the weekend, and the holidays the market calendar has
        while !crate::clock::is_operating_day(e, &crate::clock::Holidays::new()) {
            e -= Duration::days(1);
        }
    }
    e
}

/// `u`'s option expiries between `start` and `end` from `recorded` (its bhavcopy record) and then its rule
/// ([`Underlying::expiry_rule`]) for the time after the last recorded expiry (or from `start` when there is no
/// record). A nominal day that is a holiday moves to the session before. Bank Nifty keeps its own
/// [`banknifty_expiry_calendar_with`].
pub fn expiry_calendar_with(
    u: &Underlying,
    recorded: &[NaiveDate],
    trading_days: &[NaiveDate],
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
    today: NaiveDate,
) -> Vec<NaiveDate> {
    let mut days: Vec<NaiveDate> = trading_days.to_vec();
    days.sort();
    let known: BTreeSet<NaiveDate> = days.iter().copied().collect();
    let horizon = days.last().copied().unwrap_or(today) + Duration::days(75);
    let rec: Vec<NaiveDate> = recorded.iter().copied().filter(|e| *e <= horizon).collect();
    let mut out: BTreeSet<NaiveDate> = rec
        .iter()
        .copied()
        .filter(|e| start.map(|s| *e >= s).unwrap_or(true) && end.map(|x| *e <= x).unwrap_or(true))
        .collect();
    let begin = match rec.last() {
        Some(l) => *l + Duration::days(1),
        None => start.or(days.first().copied()).unwrap_or(today),
    };
    let stop = end.unwrap_or_else(|| days.last().copied().unwrap_or(begin) + Duration::days(200));
    let mut d = begin;
    while d <= stop {
        let schedule = u.schedule_on(d);
        let nominal = nominal_after(schedule, d);
        // a later era may start before this nominal day: the era of the nominal day decides
        let nominal = if u.schedule_on(nominal) != schedule {
            let from = u.era_start_on(nominal).max(d);
            nominal_after(u.schedule_on(nominal), from)
        } else {
            nominal
        };
        let next = match schedule {
            ExpirySchedule::Weekly(_) => nominal + Duration::days(1),
            ExpirySchedule::Monthly(_) => {
                let (y, m) = if nominal.month() == 12 { (nominal.year() + 1, 1) } else { (nominal.year(), nominal.month() + 1) };
                NaiveDate::from_ymd_opt(y, m, 1).unwrap()
            }
        };
        if nominal > stop {
            break;
        }
        let e = onto_session(nominal, &days, &known);
        // a month whose expiry is recorded (one that came early, say) has no second monthly expiry
        let month_recorded = matches!(schedule, ExpirySchedule::Monthly(_))
            && rec.last().is_some_and(|l| (l.year(), l.month()) == (e.year(), e.month()));
        if e >= begin && !month_recorded && start.map(|s| e >= s).unwrap_or(true) {
            out.insert(e);
        }
        d = next;
    }
    out.into_iter().collect()
}

/// `u`'s expiries between `start` and `end` on its recorded expiries and the computer's date (Bank Nifty:
/// [`banknifty_expiry_calendar`]).
pub fn expiry_calendar(u: &'static Underlying, trading_days: &[NaiveDate], start: Option<NaiveDate>, end: Option<NaiveDate>) -> Vec<NaiveDate> {
    if std::ptr::eq(u, &*BANKNIFTY) {
        return banknifty_expiry_calendar(trading_days, start, end);
    }
    let rec = recorded_expiries_of(u);
    expiry_calendar_with(u, &rec, trading_days, start, end, chrono::Local::now().date_naive())
}

/// The upcoming expiries of the process's index after `today` (inclusive), at most `n` of them, on the rule alone
/// beyond the recorded ones: for the practice market of an index without a broker.
pub fn upcoming_expiries(u: &'static Underlying, today: NaiveDate, n: usize) -> Vec<NaiveDate> {
    let cal = expiry_calendar(u, &[], Some(today), Some(today + Duration::days(130)));
    cal.into_iter().filter(|e| *e >= today).take(n).collect()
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
        assert!(get("bitcoin").is_err());
        assert_eq!(get("Sensex").unwrap().key, "sensex");
        assert_eq!(get("NIFTY FIN SERVICE").unwrap().key, "finnifty");
        assert_eq!(get("midcap-select").unwrap().key, "midcpnifty");
        assert_eq!(get("next50").unwrap().key, "niftynxt50");
        assert_eq!(SENSEX.index_code(), "BIDX_40000006");
        // the INDstocks index list of 21 Dec 2026: an empty code got no minutes and no option chain
        assert_eq!(FINNIFTY.index_code(), "NIDX_40000100");
        assert_eq!(MIDCPNIFTY.index_code(), "NIDX_40000093");
        assert_eq!(NIFTYNXT50.index_code(), "NIDX_40000040");
        assert_eq!(SENSEX.fo_prefix(), "BFO");
        assert_eq!(FINNIFTY.fo_prefix(), "NFO");
        assert_eq!(SENSEX.points(100.0, true), 300.0);
        assert_eq!(MIDCPNIFTY.points(100.0, true), 50.0);
        assert_eq!(MIDCPNIFTY.points(10.0, true), 25.0);
        assert_eq!(MIDCPNIFTY.round_strike(14_437.0), 14_425.0);
        assert_eq!(SENSEX.default_db(), "data/telemetry_sensex.db");
        assert_eq!(NIFTY.default_db(), "data/telemetry.db");
        let picked: Vec<&str> = parse_indices("nifty, Sensex,fin nifty,banknifty,sensex,next50").unwrap().iter().map(|u| u.key).collect();
        assert_eq!(picked, ["sensex", "finnifty", "banknifty"]); // Next 50 is in the search only
        assert!(parse_indices("niftynxt50").unwrap().is_empty() && !offered().any(|u| u.key == "niftynxt50"));
        let one_desk: Vec<&str> = with_bank_nifty(parse_indices("sensex,banknifty").unwrap()).iter().map(|u| u.key).collect();
        assert_eq!(one_desk, ["banknifty", "sensex"]);
        assert_eq!(with_bank_nifty(vec![]).len(), 1);
        assert!(parse_indices("sensex,dow").is_err());
        let keys: Vec<&str> = all().iter().map(|u| u.key).collect();
        assert_eq!(keys, ["nifty", "banknifty", "sensex", "finnifty", "midcpnifty", "niftynxt50"]);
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

    fn sessions(from: &str, to: &str, holidays: &[&str]) -> Vec<NaiveDate> {
        let (mut x, end) = (d(from), d(to));
        let hol: Vec<NaiveDate> = holidays.iter().map(|h| d(h)).collect();
        let mut out = vec![];
        while x <= end {
            if x.weekday().num_days_from_monday() < 5 && !hol.contains(&x) {
                out.push(x);
            }
            x += Duration::days(1);
        }
        out
    }

    #[test]
    fn sensex_weekly_thursday_and_its_eras() {
        // the chain of 17 Dec 2026: 17, 24, 31 Dec, 7, 14, 21, 28 Jan (Thursdays)
        let days = sessions("2026-12-01", "2027-01-29", &["2026-12-25"]);
        let cal = expiry_calendar_with(&SENSEX, &[], &days, Some(d("2026-12-17")), Some(d("2027-01-28")), d("2026-12-17"));
        assert_eq!(cal[..7], [d("2026-12-17"), d("2026-12-24"), d("2026-12-31"), d("2027-01-07"), d("2027-01-14"), d("2027-01-21"), d("2027-01-28")]);
        // Friday weeklies in 2024, Tuesday Jan-Aug 2025, Thursday from Sep 2025
        let days = sessions("2024-12-01", "2025-09-12", &[]);
        let cal = expiry_calendar_with(&SENSEX, &[], &days, Some(d("2024-12-20")), Some(d("2025-01-08")), d("2025-09-12"));
        // (the switch week itself is not modelled: a recorded expiries.csv from BSE's bhavcopy overrides the rule)
        assert_eq!(cal, vec![d("2024-12-20"), d("2024-12-27"), d("2025-01-07")]);
        let cal = expiry_calendar_with(&SENSEX, &[], &days, Some(d("2025-08-20")), Some(d("2025-09-12")), d("2025-09-12"));
        assert_eq!(cal, vec![d("2025-08-26"), d("2025-09-04"), d("2025-09-11")]);
    }

    #[test]
    fn nse_monthly_last_tuesday_with_holidays() {
        // the chain of 17 Dec 2026: 29 Dec, 25 Jan (26 Jan is Republic Day), 23 Feb
        let days = sessions("2026-12-01", "2027-02-26", &["2026-12-25", "2027-01-26"]);
        let cal = expiry_calendar_with(&FINNIFTY, &[], &days, Some(d("2026-12-17")), Some(d("2027-02-28")), d("2026-12-17"));
        assert_eq!(cal, vec![d("2026-12-29"), d("2027-01-25"), d("2027-02-23")]);
        // recorded expiries first, the rule only after the last one
        let rec = [d("2026-10-27"), d("2026-11-24")];
        let cal = expiry_calendar_with(&MIDCPNIFTY, &rec, &days, None, Some(d("2027-01-31")), d("2026-12-17"));
        assert_eq!(cal, vec![d("2026-10-27"), d("2026-11-24"), d("2026-12-29"), d("2027-01-25")]);
        // an early expiry that is recorded leaves its month with no second one
        let rec = [d("2026-12-28")];
        let cal = expiry_calendar_with(&MIDCPNIFTY, &rec, &days, Some(d("2026-12-01")), Some(d("2027-01-31")), d("2026-12-17"));
        assert_eq!(cal, vec![d("2026-12-28"), d("2027-01-25")]);
        // beyond the known sessions a weekend day moves to Friday; Tuesdays never fall there
        assert_eq!(upcoming_expiries(&NIFTYNXT50, d("2027-03-01"), 2), vec![d("2027-03-30"), d("2027-04-27")]);
    }
}
