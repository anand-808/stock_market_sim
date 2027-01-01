//! Live paper simulators for the saved profiles (Algo page; algo_live.py). Nothing is ever sent to a broker.
//!
//! Once a minute in the session (called from the algo loop with the bars and the live chain it already fetched):
//!
//! 1. the trained models (`misc::live_models`) look for trades, as their backtests did: the intraday trade model
//!    (the six intraday rules' signals 09:30-14:30, and at 15:20 the four daily rules and an iron condor /
//!    butterfly), the BTST model at 15:20, BTST v2 at 15:00, 15:15 and 15:25, and the multi-day model at 09:20,
//!    11:00, 13:00 and 15:28 (the 61 registered strategies built on the live chain for the weekly expiry);
//! 2. each profile takes from those what its saved rules allow (`algo_profiles::PROFILES[n]["live"]`);
//! 3. every open position is managed with its backtest's exits, filled at the live mid with the backtests'
//!    slippage and charges; halfway through each minute a quick check closes what crossed a level.
//!
//! Rust shape: trades stay in the same SQLite tables of the desk database (rows are JSON maps of the table's
//! columns, as the Python dicts). The ranker and suggest helpers the multi-day model reads (they live in a crate
//! that depends on this one) come through the [`RankKit`] trait; without a kit the multi-day model offers no
//! candidates.

use crate::algo_auto::{utc_of_minute, Quote, QuoteFn, Row};
use crate::algo_profiles::PROFILES;
use crate::btst_v2 as v2;
use crate::option_estimator::{StrikePicker, TauClock};
use crate::util::{fmt, json_sql, row_map, PyErr, PyResult};
use chrono::{Duration, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use dcore::charges::{DEFAULT_CHARGES, DEFAULT_SLIPPAGE};
use dcore::clock::{combine, date_iso, dt_iso_seconds, is_operating_day, localize, Dt, Holidays};
use dcore::config::Settings;
use dcore::costs::CostModel;
use dcore::model::{ChainFrame, Event, Kind};
use dcore::num::{np_cumsum, np_std, py_floordiv, py_max, py_min, py_round, py_round_int, py_sum};
use dcore::pyjson::{fnum, py_dumps, truthy};
use dcore::trained::HistoryBar;
use indexmap::IndexMap;
use misc::algo_risk::{choose, AlgoRiskBook, ClosedTrade, EventTime, RiskLimits, TradePlan};
use misc::live_models::{self, LiveModel};
use misc::npcore::{from_minutes, indicator_set, model_inputs, rolling_quantile, shared_feature_panel, to_days, Bars, Panel, Resampled, OPEN_MIN};
use misc::util::{format_g, py_repr_str};
use parking_lot::Mutex;
use quant::pricing::{price_chain_arc, PricedChain};
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use strat::strategies::{build, extremes, StrategyBuild, FULL_LIBRARY};

/// `LOT`: the underlying's lot (Nifty 65, Bank Nifty 30), which the models were trained with. A trade is sized with the
/// lot of its own expiry ([`Ctx::lot_of`]).
pub fn lot() -> i64 {
    dcore::underlyings::active().lot
}
pub const CAPITAL: f64 = dcore::underlyings::DEFAULT_ALGO_CAPITAL;

/// The capital the books trade within: this process's index's own (`--algo-capital`, default `CAPITAL`).
pub fn capital() -> f64 {
    dcore::underlyings::algo_capital()
}
pub const IST: i64 = 19_800;
/// `width()`: the spread width, 100 Nifty points in the underlying's points (Bank Nifty 200).
pub fn width() -> f64 {
    dcore::underlyings::active().points(100.0, true)
}
pub const TARGETS: [f64; 3] = [2.0, 3.0, 4.0];
pub const TRAIL_AFTER: f64 = 1.5;
pub const TRAIL_ATR: f64 = 1.0;
pub const INSTRUMENTS: [&str; 4] = ["buy", "sell", "debit_spread", "credit_spread"];
/// `NEUTRALS`: condor and butterfly wings, 150 and 200 Nifty points in the underlying's points.
pub fn neutrals() -> [(&'static str, f64); 2] {
    let u = dcore::underlyings::active();
    [("iron_condor", u.points(150.0, true)), ("iron_butterfly", u.points(200.0, true))]
}
pub const NEUTRAL_EXITS: [(f64, f64); 4] = [(0.5, 2.0), (0.5, 3.0), (0.8, 2.0), (0.8, 3.0)];
pub const EOD_STOPS: [(&str, f64); 2] = [("btst", 0.5), ("swing", 1.0)];
pub const SELL_MARGIN_SHARE: f64 = 0.08;
pub const EXPOSURE_MARGIN: f64 = 0.02;
pub const DEDUPE_MIN: i64 = 30;
pub const INTRADAY_RULES: [&str; 6] = ["rsi_reversal_5m", "ema_cross_5m", "vwap_pullback", "supertrend_15m", "orb_15m", "bb_squeeze_15m"];
pub const DAILY_RULES: [&str; 4] = ["rsi_reversal_d", "ema_cross_d", "supertrend_d", "bb_squeeze_d"];
pub const CAT_RULES: [&str; 11] = [
    "rsi_reversal_5m", "ema_cross_5m", "vwap_pullback", "supertrend_15m", "orb_15m", "bb_squeeze_15m", "rsi_reversal_d",
    "ema_cross_d", "supertrend_d", "bb_squeeze_d", "neutral",
];
pub const STYLES: [&str; 4] = ["intraday", "btst", "swing", "neutral"];
pub const ALL_INST: [&str; 6] = ["buy", "sell", "debit_spread", "credit_spread", "iron_condor", "iron_butterfly"];
/// multi-day: stop to cost after a close at +1.5R
pub const MD_BE: f64 = 1.5;
/// BTST v2: entry 15:00-15:30, out by 09:30 the next session
pub const V2_STYLE: &str = "btst_am";
pub const V2_SLOTS: [&str; 3] = ["15:00", "15:15", "15:25"];
/// the smallest multi-day stop, in Nifty points a lot (25); see `min_risk_points`
pub const MIN_RISK_POINTS: f64 = 25.0;
/// The smallest multi-day stop for the process's index, as multiday_lab.py tested it: 25 points on Nifty, 50 on
/// Bank Nifty (algo_live.py on the Bank Nifty branch still used 25 there; the lab's floor is the one the models saw).
pub fn min_risk_points() -> f64 {
    dcore::underlyings::active().points(MIN_RISK_POINTS, false)
}
/// the 15:20 bar: daily rules, BTST, condor / butterfly
pub const EOD_BAR: &str = "15:20";
/// the multi-day "close" entry and its closing checks
pub fn close_step() -> NaiveTime {
    // 15:28 in the recorded Python sessions; a minute earlier live, so a missing price is tried again by 15:28
    NaiveTime::from_hms_opt(15, if python_rules() { 28 } else { 27 }, 0).expect("time")
}
/// the multi-day slots inside the day
pub const MD_SLOTS: [(&str, &str); 3] = [("0920", "09:20"), ("1100", "11:00"), ("1300", "13:00")];

pub const REPORT_COLUMNS: [(&str, &str); 11] = [
    ("mfe", "REAL"), ("mae", "REAL"), ("why_in", "TEXT"), ("why_out", "TEXT"), ("choices", "INTEGER"),
    ("vix_in", "REAL"), ("gross_at_best", "REAL"), ("advice", "TEXT"),
    // Profile 6 only: what the trade manager did (JSON), and on a copy run by today's exits the id of the real trade
    ("manager", "TEXT"), ("twin", "INTEGER"),
    // when every option of an open trade last had a price: its P and L is as old as this
    ("priced_ts", "INTEGER"),
];

/// A copy of a managed trade belongs to its book's id with this ending: no book lists it.
pub const TWIN: &str = "~plain";
/// The rows that are trades of a book, not copies.
pub const REAL: &str = "sim NOT LIKE '%~plain'";

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS live_trades (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    sim TEXT NOT NULL, piece TEXT NOT NULL, style TEXT, kind TEXT, side INTEGER, name TEXT, signal TEXT,
    legs TEXT NOT NULL, lots INTEGER, entry_ts INTEGER, spot_in REAL, risk REAL, margin REAL, pred REAL,
    target_r REAL, trail INTEGER, tshare REAL, stop REAL, target REAL, best REAL, moved INTEGER DEFAULT 0, atr REAL,
    stop_dist REAL, prem_stop REAL, pnl_stop REAL, pnl_target REAL, armed INTEGER DEFAULT 0, costs_in REAL,
    last_ts INTEGER, checked_ts INTEGER, mark REAL, expiry TEXT,
    exit_ts INTEGER, spot_out REAL, reason TEXT, gross REAL, costs REAL, net REAL, r REAL,
    status TEXT NOT NULL DEFAULT 'open'
);
CREATE INDEX IF NOT EXISTS live_trades_sim ON live_trades (sim, status);
CREATE TABLE IF NOT EXISTS live_days (day TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS live_decisions (ts INTEGER NOT NULL, sim TEXT, piece TEXT, text TEXT);
CREATE TABLE IF NOT EXISTS live_state (key TEXT PRIMARY KEY, value TEXT);
CREATE TABLE IF NOT EXISTS live_advice (
    id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL, sim TEXT, profile INTEGER, piece TEXT, trade_id INTEGER,
    label TEXT, side INTEGER, inst TEXT, verdict TEXT, rule TEXT, score REAL, threshold REAL, as_of TEXT, acted TEXT,
    text TEXT
);
CREATE INDEX IF NOT EXISTS live_advice_sim ON live_advice (sim, ts);
";

/// Every signal the models scored, taken or not, with the best way of each kind to trade it (`rank` 0: the best of
/// all), for one lot. Written after the books have decided and read by nothing in the desk: the prediction log
/// (`recorder::harvest`) follows them to see how far the models' expected R were off.
pub const CANDIDATES_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS live_candidates (
    id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL, piece TEXT NOT NULL, rule TEXT, side INTEGER, style TEXT,
    inst TEXT, rank INTEGER NOT NULL, legs TEXT NOT NULL, spot REAL, vix REAL, atr REAL, stop_dist REAL, target_r REAL,
    trail INTEGER, risk REAL, costs REAL, pnl_target REAL, pred REAL NOT NULL, last_ts INTEGER, expiry TEXT
);
";
/// The prediction log has copied them long before.
const CANDIDATES_KEPT_DAYS: i64 = 45;
/// The ways to trade one signal that are kept at most.
const CANDIDATES_PER_SIGNAL: usize = 6;

fn hm(h: u32, m: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, 0).expect("time")
}

pub(crate) fn rule_window(rule: &str) -> (NaiveTime, NaiveTime) {
    (hm(9, 30), if rule == "orb_15m" { hm(11, 30) } else { hm(14, 30) })
}

fn rule_atr(rule: &str) -> &'static str {
    match rule {
        "supertrend_15m" | "bb_squeeze_15m" => "atr14_15m",
        _ => "atr14_5m",
    }
}

fn min_days(style: &str) -> f64 {
    match style {
        "intraday" => 1.0,
        "btst" => 2.0,
        "swing" => 3.0,
        _ => 2.0,
    }
}

/// `NAMES.get(name, name.replace("_", " "))`.
pub fn inst_name(name: &str) -> String {
    match name {
        "buy" => "Buy option".into(),
        "sell" => "Sell option".into(),
        "debit_spread" => "Debit spread".into(),
        "credit_spread" => "Credit spread".into(),
        "iron_condor" => "Iron condor".into(),
        "iron_butterfly" => "Iron butterfly".into(),
        other => other.replace('_', " "),
    }
}

pub fn piece_name(piece: &str) -> &'static str {
    match piece {
        "intraday" => "Intraday model",
        "btst" => "BTST model",
        "multiday" => "Multi-day model",
        "btst2" => "BTST v2 model",
        _ => "",
    }
}

fn over_risk(risk: f64, share: f64) -> String {
    format!("one lot would risk Rs {}, over the Rs {} ({}%) limit", fmt(risk, ",.0f"), fmt(share * capital(), ",.0f"), format_g(share * 100.0))
}

/// `MODES[mode]`: the instruments a mode allows (None: all). Err for an unknown mode (Python's KeyError).
pub fn mode_allows(mode: &str) -> Result<Option<&'static [&'static str]>, PyErr> {
    Ok(match mode {
        "all" => None,
        "hedged" => Some(&["buy", "debit_spread", "credit_spread", "iron_condor", "iron_butterfly"]),
        "buying" => Some(&["buy", "debit_spread"]),
        "naked_sell" => Some(&["sell"]),
        "naked_buy" => Some(&["buy"]),
        other => return Err(PyErr::key(py_repr_str(other))),
    })
}

// ---- the profiles' live rules ------------------------------------------------------------------------------

/// One live simulator (a profile's book).
#[derive(Clone, Debug, PartialEq)]
pub struct Sim {
    pub id: String,
    pub profile: i64,
    pub name: String,
    /// piece -> its rules ({"mode", "bar", "styles"})
    pub pieces: IndexMap<String, Value>,
    pub per_day: Option<i64>,
    pub md_open: Option<i64>,
    pub user_limits: bool,
}

impl Sim {
    pub fn to_json(&self) -> Value {
        json!({"id": self.id, "profile": self.profile, "name": self.name,
               "pieces": self.pieces.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<Map<String, Value>>(),
               "per_day": self.per_day, "md_open": self.md_open, "user_limits": self.user_limits})
    }
}

const PIECES: [&str; 3] = ["intraday", "btst", "multiday"];

/// The golden tests replay sessions recorded from the Python desk, which sized Profile 5 like the other
/// profiles (margin and capital checks within its own Rs 2.5 lakh), held a BTST to 2% risk, looked at a multi-day
/// position's profit target only at the close and let options go to zero: they switch this on to compare like for like.
pub static PYTHON_SIZING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The user's rule of 15 Dec 2026: nothing is bought or sold after the 15:28 minute.
fn after_last_minute(now: &Dt) -> bool {
    if python_rules() {
        return false;
    }
    let last = NaiveTime::from_hms_opt(15, 29, 0).expect("time");
    // a short special session (Muhurat) has its own last minute, counted from its own close
    let last = match dcore::calendar::day(now.date_naive()).filter(|d| d.short()).map(|d| d.kind) {
        Some(dcore::calendar::Kind::Special { close, .. }) => close - Duration::minutes(1),
        _ => last,
    };
    now.time() >= last
}

/// A 1-minute bar after 15:27, on which no stop, target or trail decides an exit (the reviewer's last fill time).
fn late_bar(minute: i64) -> bool {
    !python_rules() && from_minutes(minute).time() > NaiveTime::from_hms_opt(15, 27, 0).expect("time")
}

fn python_rules() -> bool {
    PYTHON_SIZING.load(std::sync::atomic::Ordering::Relaxed)
}

/// A BTST is sized at 2% of capital like every overnight trade, but one lot may risk up to this share (the user's
/// choice of 15 Dec 2026: in a wide market one lot never fits 2%).
pub const BTST_ONE_LOT_RISK: f64 = 0.03;

/// The multi-day model the books run since 15 Dec 2026 (run_multiday_tune.py); the first one is kept as "multiday".
pub const MULTIDAY_MODEL: &str = "multiday_v2";

/// The second multi-day model's bar that trades as often as the first one did above 0.25R.
pub const MULTIDAY_BAR: f64 = 0.31;

/// Whether the books run the second multi-day model and its rules (bar 0.31, strategies whose lot fits 2% first).
/// Nifty only: Bank Nifty keeps its own first multi-day model and the 0.25R bar it was tested with, as the second
/// model was built and tested on Nifty alone.
fn multiday_v2() -> bool {
    !python_rules() && dcore::underlyings::active().is_nifty()
}

/// No exit waits for an option to go below this price, and no bought-back option is booked below it.
pub const MIN_EXIT_PRICE: f64 = 1.0;

const ONE_RUPEE_WHY: &str = "Every option in the position was worth Rs 1 or less: nothing left to wait for.";

/// What an open trade keeps of a look at its prices: each option's price and the time.
fn seen(legs: &[Map<String, Value>], now: i64) -> Vec<(&'static str, Value)> {
    if python_rules() {
        return vec![]; // the recorded sessions kept neither
    }
    let legs: Vec<Value> = legs.iter().cloned().map(Value::Object).collect();
    vec![("legs", json!(py_dumps(&Value::Array(legs), None))), ("priced_ts", json!(now))]
}

/// An open trade counts as without a price when its last one is this much older than the newest any trade has.
const STALE_SECONDS: i64 = 600;

/// Since when an open trade has had no price, for the page (None: it is being priced).
fn stale_since(r: &Row, newest: i64) -> Option<i64> {
    ri(r, "priced_ts").filter(|t| rs(r, "status") == "open" && newest - t > STALE_SECONDS)
}

fn newest_price<'a>(rows: impl Iterator<Item = &'a Row>) -> i64 {
    rows.filter(|r| rs(r, "status") == "open").filter_map(|r| ri(r, "priced_ts")).max().unwrap_or(0)
}

/// The position has nothing left to wait for: every option in it is worth Rs 1 or less.
fn all_at_one_rupee(legs: &[Map<String, Value>]) -> bool {
    !python_rules() && !legs.is_empty() && legs.iter().all(|g| gf(g, "now") <= MIN_EXIT_PRICE)
}

/// Whether this book belongs to a profile whose books are independent (Profile 5): each book has its own
/// Rs 2.5 lakh, sizes every trade at the risk per trade with at least one lot, and is never held back by margin,
/// by its capital in use or by any other book (another model's open positions included).
pub fn is_independent(s: &Sim) -> bool {
    !python_rules()
        && !s.user_limits
        && s.per_day.is_none()
        && PROFILES
            .get(&s.profile)
            .and_then(|p| p.get("live"))
            .and_then(|l| l.get("independent"))
            .map(truthy)
            .unwrap_or(false)
}

/// Whether a profile trades with the chart model's filter (Profile 6, the user's choice of 21 Dec 2026).
/// Whether the shared day rules (daily and monthly loss limits, profit stop) size a profile's trades. Not for
/// Profiles 1 to 5: they trade by their own saved rules only, as backtested (Anand, 21 Dec 2026). Profile 6 and any
/// other book still follow them.
pub fn day_rules_apply(profile: i64) -> bool {
    !(1..=5).contains(&profile)
}

pub fn chart_filter_profile(n: i64) -> bool {
    PROFILES.get(&n).and_then(|p| p.get("live")).and_then(|l| l.get("chart_filter")).map(truthy).unwrap_or(false)
}

/// Whether this book skips the trades the chart model rates worst.
pub fn has_chart_filter(s: &Sim) -> bool {
    chart_filter_profile(s.profile)
}

/// Whether the trade manager acts on this profile's multi-day trades (Profile 6, the user's choice of 22 Dec 2026). On
/// every other profile it only writes down what it would do.
pub fn manager_profile(n: i64) -> bool {
    PROFILES.get(&n).and_then(|p| p.get("live")).and_then(|l| l.get("manager")).map(truthy).unwrap_or(false)
}

/// The profile of a book id ("p6v2": 6).
pub fn profile_of(sim: &str) -> i64 {
    sim.trim_start_matches('p').chars().take_while(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0)
}

/// A chart-filter profile runs only where the index has a chart model (Nifty and Bank Nifty), and never in the
/// recorded Python sessions the golden tests replay.
fn profile_runs_here(n: i64) -> bool {
    !chart_filter_profile(n) || (!python_rules() && crate::chart_live::cached().is_some())
}

/// The intraday trade model's same-day book of Profile 5, and the book of what the same model holds past the day.
pub const SAME_DAY_BOOK: &str = "p5i";
pub const HELD_BOOK: &str = "p5d";

/// Whether a trade of the intraday trade model is held past its day: the daily rules' next-day and multi-day holds
/// and the condor / butterfly, all taken at 15:20.
pub fn held_style(style: &str) -> bool {
    STYLES.contains(&style) && style != "intraday"
}

/// Until 28 Dec 2026 Profile 5's intraday book also took the trades its model holds past the day. They have a book
/// of their own since (the user's choice), and the older ones move there with their decisions, advice and fills. Only
/// the book's name changes: stops, targets, exit times and results stay. Finds nothing to move from the second time on.
fn move_held_trades(c: &mut Connection) -> PyResult<()> {
    if python_rules() {
        return Ok(());
    }
    let held = "piece = 'intraday' AND style IN ('btst', 'swing', 'neutral')";
    // takes its turn with the exit guard, which writes to the same file
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let any: i64 = tx.query_row(&format!("SELECT COUNT(*) FROM live_trades WHERE sim = ? AND {held}"), [SAME_DAY_BOOK], |r| r.get(0))?;
    if any > 0 {
        let mine = format!("(SELECT id FROM live_trades WHERE sim = ?2 AND {held})");
        let args = [HELD_BOOK, SAME_DAY_BOOK];
        tx.execute(&format!("UPDATE live_advice SET sim = ?1 WHERE sim = ?2 AND trade_id IN {mine}"), args)?;
        tx.execute(&format!("UPDATE fills SET book = ?1 WHERE book = ?2 AND CAST(trade AS INTEGER) IN {mine}"), args)?;
        tx.execute(&format!("UPDATE live_trades SET sim = ?1 WHERE sim = ?2 AND {held}"), args)?;
    }
    // a decision names its hold; the condor / butterfly's one starts with its rule
    tx.execute(
        "UPDATE live_decisions SET sim = ?1 WHERE sim = ?2 AND piece = 'intraday' \
         AND (text LIKE '%(next-day hold):%' OR text LIKE '%(multi-day hold):%' OR text LIKE 'neutral%')",
        [HELD_BOOK, SAME_DAY_BOOK],
    )?;
    tx.commit()?;
    Ok(())
}

/// Every live simulator: one per profile, Profile 5 split into one per model (each on its own capital; the intraday
/// model's same-day trades apart from the ones it holds), and BTST v2 beside each profile's own book.
pub fn sims() -> Vec<Sim> {
    let mut out = vec![];
    let mut nums: Vec<&i64> = PROFILES.keys().collect();
    nums.sort();
    for &n in &nums {
        if !profile_runs_here(*n) {
            continue;
        }
        let prof = &PROFILES[n];
        let name = prof["name"].as_str().unwrap_or("").to_string();
        let live = match prof.get("live") {
            Some(Value::Object(m)) if !m.is_empty() => m,
            _ => continue,
        };
        let int_of = |k: &str| live.get(k).and_then(|v| v.as_i64());
        if live.get("independent").map(truthy).unwrap_or(false) {
            let mut held = None;
            for piece in PIECES {
                if let Some(conf) = live.get(piece) {
                    let tag = &piece[..1];
                    let mut conf = conf.clone();
                    if piece == "intraday" && !python_rules() {
                        let styles: Vec<String> =
                            conf.get("styles").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
                        let later: Vec<&String> = styles.iter().filter(|x| held_style(x)).collect();
                        if !later.is_empty() {
                            let mut c = conf.clone();
                            c["styles"] = json!(later);
                            held = Some(c);
                            conf["styles"] = json!(["intraday"]);
                        }
                    }
                    out.push(Sim {
                        id: format!("p{n}{tag}"),
                        profile: *n,
                        name: format!("{name} · {}", piece_name(piece)),
                        pieces: IndexMap::from([(piece.to_string(), conf)]),
                        per_day: None,
                        md_open: None,
                        user_limits: false,
                    });
                }
            }
            if let Some(conf) = held {
                out.push(Sim {
                    id: format!("p{n}d"),
                    profile: *n,
                    name: format!("{name} · Multi-day (daily signals)"),
                    pieces: IndexMap::from([("intraday".to_string(), conf)]),
                    per_day: None,
                    md_open: None,
                    user_limits: false,
                });
            }
            if let Some(conf) = live.get("btst") {
                out.push(Sim {
                    id: format!("p{n}v"),
                    profile: *n,
                    name: format!("{name} · {}", piece_name("btst2")),
                    pieces: IndexMap::from([("btst2".to_string(), conf.clone())]),
                    per_day: None,
                    md_open: None,
                    user_limits: false,
                });
            }
            if let Some(Value::Array(modes)) = live.get("naked") {
                for mode in modes.iter().filter_map(|m| m.as_str()) {
                    let (tag, label) = match mode {
                        "naked_sell" => ("s", "Naked selling"),
                        "naked_buy" => ("n", "Naked buying"),
                        _ => continue,
                    };
                    let mut pieces = IndexMap::new();
                    pieces.insert("intraday".to_string(), json!({"mode": mode, "bar": 0.0, "styles": STYLES}));
                    pieces.insert("btst".to_string(), json!({"mode": mode, "bar": 0.0}));
                    pieces.insert("multiday".to_string(), json!({"mode": mode, "bar": 0.0}));
                    out.push(Sim {
                        id: format!("p{n}{tag}"),
                        profile: *n,
                        name: format!("{name} · {label}"),
                        pieces,
                        per_day: None,
                        md_open: None,
                        user_limits: false,
                    });
                }
            }
        } else {
            out.push(Sim {
                id: format!("p{n}"),
                profile: *n,
                name: name.clone(),
                pieces: PIECES.iter().filter_map(|k| live.get(*k).map(|c| (k.to_string(), c.clone()))).collect(),
                per_day: int_of("per_day"),
                md_open: int_of("md_open"),
                user_limits: live.get("user_limits").map(truthy).unwrap_or(false),
            });
        }
    }
    for &n in &nums {
        if !profile_runs_here(*n) {
            continue;
        }
        let prof = &PROFILES[n];
        let empty = Map::new();
        let live = match prof.get("live") {
            Some(Value::Object(m)) => m,
            _ => &empty,
        };
        if live.get("independent").map(truthy).unwrap_or(false) || !live.contains_key("btst") {
            continue;
        }
        let pieces = PIECES
            .iter()
            .filter_map(|k| live.get(*k).map(|c| ((if *k == "btst" { "btst2" } else { k }).to_string(), c.clone())))
            .collect();
        out.push(Sim {
            id: format!("p{n}v2"),
            profile: *n,
            name: format!("{} · BTST v2", prof["name"].as_str().unwrap_or("")),
            pieces,
            per_day: live.get("per_day").and_then(|v| v.as_i64()),
            md_open: live.get("md_open").and_then(|v| v.as_i64()),
            user_limits: live.get("user_limits").map(truthy).unwrap_or(false),
        });
    }
    if multiday_v2() {
        for c in out.iter_mut().filter_map(|s| s.pieces.get_mut("multiday")) {
            if conf_bar(c) == 0.25 {
                c["bar"] = json!(MULTIDAY_BAR);
            }
        }
    }
    out
}

fn conf_mode(c: &Value) -> String {
    c.get("mode").and_then(|v| v.as_str()).unwrap_or("all").to_string()
}

fn conf_bar(c: &Value) -> f64 {
    c.get("bar").and_then(|v| v.as_f64()).unwrap_or(0.0)
}

fn plural(n: i64) -> &'static str {
    if n > 1 {
        "s"
    } else {
        ""
    }
}

pub fn rules_text(s: &Sim) -> String {
    let mut parts = vec![];
    for (piece, c) in &s.pieces {
        let what = match conf_mode(c).as_str() {
            "all" => "every instrument",
            "hedged" => "hedged only",
            "buying" => "buying only",
            "naked_sell" => "single sold options only",
            "naked_buy" => "single bought options only",
            _ => "None",
        };
        let extra = if piece != "intraday" {
            ""
        } else if c.get("styles") == Some(&json!(["intraday"])) {
            if python_rules() { " · intraday signals only" } else { " · intraday signals only, out the same day" }
        } else if c.get("styles").and_then(|v| v.as_array()).is_some_and(|a| !a.is_empty() && !a.contains(&json!("intraday"))) {
            " · daily signals and condors / butterflies at 15:20 only, held to the next day, up to 5 sessions or to expiry"
        } else {
            " · every signal"
        };
        let extra = if piece == "multiday" && multiday_v2() { " · new model (15 Dec 2026), strategies whose lot fits 2% first" } else { extra };
        parts.push(format!("{} above {}R · {what}{extra}", piece_name(piece), format_g(conf_bar(c))));
    }
    if s.user_limits {
        parts.push("your risk limits (3 trades a day, 1 BTST, 1 multi-day and 1 intraday open, loss limits)".into());
    } else if let Some(per_day) = s.per_day {
        parts.push(format!(
            "at most {per_day} new trade{} a day · {} multi-day open · 1 intraday open · 1 BTST a day · margin within capital",
            plural(per_day),
            s.md_open.map(|m| m.to_string()).unwrap_or_else(|| "None".into())
        ));
        if !python_rules() {
            parts.push(format!("risk per trade 2%, one BTST lot up to {}%", format_g(BTST_ONE_LOT_RISK * 100.0)));
        }
    } else if is_independent(s) {
        parts.push(
            format!("independent book: its own {}, sized at 2% risk per trade (at least 1 lot), no margin or capital checks, not affected by any other book", dcore::underlyings::lakh_text(capital())),
        );
    } else {
        parts.push(format!("no trade-count limits: only the risk per trade and margin within its own {}", dcore::underlyings::lakh_text(capital())));
    }
    if has_chart_filter(s) {
        let lines = crate::chart_live::cached()
            .map(|m| format!(" (stop chance above {:.0}%, or a widest 5-day move above {:.2} sigma)", m.thr_trend * 100.0, m.thr_short_vol))
            .unwrap_or_default();
        parts.push(format!("the chart model skips the trades it rates worst{lines}; the reviewer failed this filter, kept on by your choice"));
    }
    if manager_profile(s.profile) && s.pieces.contains_key("multiday") && dcore::underlyings::active().is_nifty() {
        parts.push("the trade manager can close a multi-day trade early, raise its stop or let it run past its target; a copy of each trade keeps today's exits to compare; the reviewer failed the manager, tested here by your choice".into());
    }
    parts.join("; ")
}

// ---- numpy versions of the labs' daily inputs ---------------------------------------------------------------

/// pandas `ewm(alpha, adjust=False).mean()`, starting at the first finite value.
pub fn ewm(x: &[f64], alpha: f64) -> Vec<f64> {
    let mut out = vec![f64::NAN; x.len()];
    let mut prev = f64::NAN;
    for (k, &v) in x.iter().enumerate() {
        if !v.is_finite() {
            out[k] = prev;
            continue;
        }
        prev = if !prev.is_finite() { v } else { (1.0 - alpha) * prev + alpha * v };
        out[k] = prev;
    }
    out
}

fn roll(x: &[f64], n: usize, f: impl Fn(&[f64]) -> f64) -> Vec<f64> {
    let mut out = vec![f64::NAN; x.len()];
    if n == 0 {
        return out;
    }
    for k in n.saturating_sub(1)..x.len() {
        let w = &x[k + 1 - n..=k];
        if w.iter().all(|v| v.is_finite()) {
            out[k] = f(w);
        }
    }
    out
}

fn np_sign(x: f64) -> f64 {
    if x > 0.0 {
        1.0
    } else if x < 0.0 {
        -1.0
    } else if x == 0.0 {
        0.0
    } else {
        f64::NAN
    }
}

/// The daily bar fields `daily_signals_np` reads.
#[derive(Clone, Copy, Debug)]
pub struct DayHlc {
    pub high: f64,
    pub low: f64,
    pub close: f64,
}

/// `daily_signals_np`: multiday_lab.daily_signals' last row, in numpy (keys in the Python order).
pub fn daily_signals_np(bars: &[DayHlc]) -> Vec<(&'static str, f64)> {
    let n = bars.len();
    let c: Vec<f64> = bars.iter().map(|b| b.close).collect();
    let h: Vec<f64> = bars.iter().map(|b| b.high).collect();
    let lo: Vec<f64> = bars.iter().map(|b| b.low).collect();
    let d: Vec<f64> = (0..n).map(|k| if k == 0 { f64::NAN } else { c[k] - c[k - 1] }).collect();
    let pos: Vec<f64> = d.iter().map(|&x| if x.is_finite() { x.max(0.0) } else { f64::NAN }).collect();
    let neg: Vec<f64> = d.iter().map(|&x| if x.is_finite() { (-x).max(0.0) } else { f64::NAN }).collect();
    let (up, dn) = (ewm(&pos, 1.0 / 14.0), ewm(&neg, 1.0 / 14.0));
    let rsi: Vec<f64> = (0..n).map(|k| 100.0 - 100.0 / (1.0 + up[k] / if dn[k] == 0.0 { f64::NAN } else { dn[k] })).collect();
    let tr: Vec<f64> = (0..n)
        .map(|k| {
            let pc = if k == 0 { f64::NAN } else { c[k - 1] };
            // np.nanmax over the three
            [h[k] - lo[k], (h[k] - pc).abs(), (lo[k] - pc).abs()].iter().copied().filter(|v| !v.is_nan()).reduce(f64::max).unwrap_or(f64::NAN)
        })
        .collect();
    let atr = ewm(&tr, 1.0 / 14.0);
    let e9 = ewm(&c, 2.0 / 10.0);
    let e21 = ewm(&c, 2.0 / 22.0);
    let e50 = ewm(&c, 2.0 / 51.0);
    let sd = roll(&c, 20, |w| np_std(w, 1));
    let width: Vec<f64> = (0..n).map(|k| 4.0 * sd[k] / c[k]).collect();
    let rank = roll(&width, 120, |w| {
        let v = w[w.len() - 1];
        let lt = w.iter().filter(|x| **x < v).count() as f64;
        let eq = w.iter().filter(|x| **x == v).count() as f64;
        (lt + (eq + 1.0) / 2.0) / w.len() as f64
    });
    let mx = |w: &[f64]| w.iter().copied().reduce(dcore::num::np_maximum).unwrap_or(f64::NAN);
    let mn = |w: &[f64]| w.iter().copied().reduce(dcore::num::np_minimum).unwrap_or(f64::NAN);
    let (hi20, lo20) = (roll(&h, 20, mx), roll(&lo, 20, mn));
    let side: Vec<f64> = (0..n).map(|k| np_sign(e9[k] - e21[k])).collect();
    let mut age = vec![1.0; n];
    for k in 1..n {
        age[k] = if side[k] == side[k - 1] { age[k - 1] + 1.0 } else { 1.0 };
    }
    let k = n - 1;
    let rng = hi20[k] - lo20[k];
    vec![
        ("d_rsi14", rsi[k]),
        ("d_ema_gap", (e9[k] - e21[k]) / atr[k]),
        ("d_ma50_gap", c[k] / e50[k] - 1.0),
        ("d_bb_width", width[k]),
        ("d_bb_rank", rank[k]),
        ("d_donchian", if rng != 0.0 { (c[k] - lo20[k]) / rng } else { f64::NAN }),
        ("d_cross_age", side[k] * py_min(age[k], 30.0)),
        ("d_atr", atr[k] / c[k]),
    ]
}

/// The four daily rules on the last bar of `daily` (today up to 15:20): [(rule, +1 / -1)] and the daily ATR.
pub fn eod_daily_rules(daily: &Resampled) -> (Vec<(&'static str, i64)>, f64) {
    let ind: HashMap<String, Vec<f64>> = indicator_set(daily, "d").into_iter().collect();
    if daily.c.len() < 3 {
        return (vec![], f64::NAN);
    }
    let t = daily.c.len() - 1;
    let x = |k: &str, j: usize| ind[k][j];
    enum B<'a> {
        S(&'a str),
        L(f64),
    }
    let bv = |b: &B, j: usize| match b {
        B::S(s) => x(s, j),
        B::L(v) => *v,
    };
    let cross_up = |a: &str, b: B| x(a, t) > bv(&b, t) && x(a, t - 1) <= bv(&b, t - 1);
    let cross_down = |a: &str, b: B| x(a, t) < bv(&b, t) && x(a, t - 1) >= bv(&b, t - 1);
    let w = &ind["bb_width_d"];
    let q = rolling_quantile(w, 100, 50, 0.2);
    let q_prev = q[t - 1];
    let squeeze = q_prev.is_finite() && w[t] <= q_prev * 1.15;
    let sig = [
        (
            "rsi_reversal_d",
            cross_up("rsi14_d", B::L(40.0)) && x("ema21_d", t) > x("ema50_d", t),
            cross_down("rsi14_d", B::L(60.0)) && x("ema21_d", t) < x("ema50_d", t),
        ),
        ("ema_cross_d", cross_up("ema9_d", B::S("ema21_d")), cross_down("ema9_d", B::S("ema21_d"))),
        (
            "supertrend_d",
            x("st_dir_d", t) > 0.0 && x("st_dir_d", t - 1) < 0.0 && x("adx_d", t) > 20.0,
            x("st_dir_d", t) < 0.0 && x("st_dir_d", t - 1) > 0.0 && x("adx_d", t) > 20.0,
        ),
        (
            "bb_squeeze_d",
            cross_up("close_d", B::S("bb_up_d")) && squeeze,
            cross_down("close_d", B::S("bb_lo_d")) && squeeze,
        ),
    ];
    let out = sig.iter().filter(|(_, lw, sw)| lw != sw).map(|(r, lw, _)| (*r, if *lw { 1 } else { -1 })).collect();
    (out, x("atr14_d", t))
}

// ---- the ranker's helpers (they live in the rank crate, which depends on this one) ----------------------------

/// The ranker and suggest helpers the multi-day model reads (ranker.expiry_index, live_features, _features_at,
/// strategy_features, capital_of; suggest.holding_view and profile). The desk passes the real ones.
pub trait RankKit: Send + Sync {
    /// `ranker.expiry_index(days, t)`.
    fn expiry_index(&self, days: &[NaiveDate], t: usize) -> Option<usize>;
    /// `ranker.live_features(bars, spot, vix, now, expiry, sessions_left, events, today)`: DAY_FEATURES by name.
    #[allow(clippy::too_many_arguments)]
    fn live_features(
        &self,
        bars: &[HistoryBar],
        spot: f64,
        vix: f64,
        now: &Dt,
        expiry: NaiveDate,
        sessions_left: i64,
        events: &[Event],
        today: (f64, f64, f64),
    ) -> Option<Vec<(String, f64)>>;
    /// `_features_at(rows, _series(rows), len(rows) - 1, sessions_left, rule_regime(rows).get(last day, "calm"),
    /// event_ahead)`.
    fn features_at_last(&self, rows: &[HistoryBar], sessions_left: i64, event_ahead: bool) -> Option<Vec<(String, f64)>>;
    /// `profile(b, priced, *holding_view("selling", sessions_left, rv20))`, then `capital_of(b, spot, tau, rate,
    /// cfg)` and `strategy_features(b, p, capital, family, spot)`: (capital, STRATEGY_FEATURES by name). Err:
    /// Python's ValueError.
    #[allow(clippy::too_many_arguments)]
    fn strategy_inputs(
        &self,
        b: &StrategyBuild,
        priced: &PricedChain,
        sessions_left: i64,
        rv20: f64,
        family: &str,
        spot: f64,
        tau: f64,
        cfg: &Settings,
    ) -> Result<(f64, Vec<(String, f64)>), String>;
}

// ---- the market at one minute --------------------------------------------------------------------------------

/// What a step knows: bars and panel up to the bar that just closed, the live chain, the estimator.
pub struct Ctx<'a> {
    pub now: Dt,
    pub m1: Option<&'a Bars>,
    pub p: Option<&'a Panel>,
    pub i: usize,
    pub spot: f64,
    pub quote: QuoteFn<'a>,
    pub expiries: Vec<NaiveDate>,
    pub frame: Option<Arc<ChainFrame>>,
    pub est: Option<&'a dyn StrikePicker>,
    pub clock: Option<&'a dyn TauClock>,
    pub daily: Option<&'a Resampled>,
    pub daily_rows: &'a [HistoryBar],
    pub events: &'a [EventTime],
    pub holidays: &'a Holidays,
    pub cfg: &'a Settings,
    pub cal_events: &'a [Event],
    pub today: NaiveDate,
    pub naive: NaiveDateTime,
    pub vix: f64,
    /// units in one lot by expiry, from the exchange's contract list
    pub lots: HashMap<NaiveDate, i64>,
    inputs: std::cell::OnceCell<HashMap<String, f64>>,
}

impl<'a> Ctx<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        now: Dt,
        m1: Option<&'a Bars>,
        p: Option<&'a Panel>,
        i: usize,
        spot: f64,
        quote: QuoteFn<'a>,
        expiries: Option<&[NaiveDate]>,
        frame: Option<Arc<ChainFrame>>,
        est: Option<&'a dyn StrikePicker>,
        clock: Option<&'a dyn TauClock>,
        daily: Option<&'a Resampled>,
        daily_rows: &'a [HistoryBar],
        events: &'a [EventTime],
        holidays: &'a Holidays,
        cfg: &'a Settings,
        cal_events: &'a [Event],
    ) -> Ctx<'a> {
        let vix = p.and_then(|p| p.get("vix")).map(|v| v[i]).filter(|v| v.is_finite()).unwrap_or(15.0);
        Ctx {
            today: now.date_naive(),
            naive: now.naive_local(),
            now,
            m1,
            p,
            i,
            spot,
            quote,
            expiries: expiries.map(|e| e.to_vec()).unwrap_or_default(),
            frame,
            est,
            clock,
            daily,
            daily_rows,
            events,
            holidays,
            cfg,
            cal_events,
            vix,
            lots: HashMap::new(),
            inputs: std::cell::OnceCell::new(),
        }
    }

    /// Units in one lot of an expiry's options: the contract list's, or [`lot`] when it does not say.
    pub fn lot_of(&self, expiry: NaiveDate) -> i64 {
        self.lots.get(&expiry).copied().unwrap_or(lot())
    }

    fn m1(&self) -> &'a Bars {
        self.m1.expect("a step's context has its bars")
    }

    /// The model inputs at the bar that just closed (computed once).
    pub fn inputs(&self) -> &HashMap<String, f64> {
        self.inputs.get_or_init(|| match (self.p, self.m1) {
            (Some(p), Some(m1)) => model_inputs(p, m1, None).into_iter().map(|(k, v)| (k, v[self.i] as f64)).collect(),
            _ => HashMap::new(),
        })
    }

    /// The first of the next six expiries with at least `min_days` sessions to go: (expiry, tau).
    pub fn expiry(&self, min_days: f64) -> Option<(NaiveDate, f64)> {
        let clock = self.clock?;
        let mut es: Vec<NaiveDate> = self.expiries.iter().copied().filter(|e| *e >= self.today).collect();
        es.sort();
        for e in es.into_iter().take(6) {
            let tau = clock.tau(self.naive, e);
            if tau * 252.0 >= min_days {
                return Some((e, tau));
            }
        }
        None
    }

    pub fn session_after(&self, day: NaiveDate, n: usize) -> NaiveDate {
        let (mut d, mut k) = (day, 0);
        while k < n {
            d += Duration::days(1);
            k += is_operating_day(d, self.holidays) as usize;
        }
        d
    }

    pub fn at(&self, day: NaiveDate, t: NaiveTime) -> i64 {
        combine(day, t, self.cfg).timestamp()
    }
}

// ---- candidates and their scores -------------------------------------------------------------------------------

/// One leg of a candidate: quantity (lots x multiplier at open), kind, strike, expiry, the mid and the fill.
#[derive(Clone, Debug, PartialEq)]
pub struct Leg {
    pub q: i64,
    pub k: &'static str,
    pub x: f64,
    pub e: NaiveDate,
    pub mid0: f64,
    pub fill: f64,
    pub delta: Option<f64>,
    /// the strategy's own multiplier (multi-day legs)
    pub mult: Option<i64>,
}

impl Leg {
    /// The leg as stored (the Python dict's keys in order), its quantity times `lots` and the multiplier (`lot` for a
    /// leg without its own).
    fn stored(&self, lots: i64, lot: i64) -> Value {
        let q = self.q * lots * self.mult.filter(|m| *m != 0).unwrap_or(lot);
        let mut m = Map::new();
        m.insert("q".into(), json!(q));
        m.insert("k".into(), json!(self.k));
        m.insert("x".into(), fnum(self.x));
        m.insert("e".into(), json!(date_iso(self.e)));
        if let Some(mult) = self.mult {
            m.insert("in".into(), fnum(self.fill));
            m.insert("mid0".into(), fnum(self.mid0));
            m.insert("mult".into(), json!(mult));
        } else {
            m.insert("mid0".into(), fnum(self.mid0));
            m.insert("in".into(), fnum(self.fill));
            m.insert("delta".into(), fnum(self.delta.unwrap_or(f64::NAN)));
        }
        Value::Object(m)
    }
}

/// One way to trade a candidate (instrument x target x trailing, or one registered strategy).
#[derive(Clone, Debug, PartialEq)]
pub struct Variant {
    pub inst: String,
    pub legs: Arc<Vec<Leg>>,
    /// units in one lot of its expiry; every amount in rupees below is for one such lot
    pub lot: i64,
    pub target_r: f64,
    /// None for the multi-day strategies (no such key in the Python dict)
    pub trail: Option<bool>,
    pub tshare: Option<f64>,
    pub risk: f64,
    /// the risk the multi-day model was trained with ([`trained_levels`]); `risk` for every other variant
    pub model_risk: f64,
    pub rr: f64,
    pub margin: f64,
    pub max_profit: f64,
    pub days_left: f64,
    pub prem_pct: f64,
    pub expiry: NaiveDate,
    pub pnl_target: f64,
    pub pred: f64,
    pub side: Option<i64>,
    pub family: String,
    pub costs: f64,
    pub hedged: bool,
}

impl Variant {
    /// A rupee amount of this lot on the lot the models were trained with: what they are asked about must not move when
    /// the exchange changes the lot.
    fn on_trained_lot(&self, rupees: f64) -> f64 {
        if self.lot == lot() {
            rupees
        } else {
            rupees * lot() as f64 / self.lot as f64
        }
    }
}

/// A candidate: a signal (rule, side, style, stop in ATRs) and its variants, scored.
#[derive(Clone, Debug, PartialEq)]
pub struct Cand {
    pub rule: String,
    pub side: i64,
    pub style: String,
    pub stop_atr: f64,
    pub atr: f64,
    pub piece: &'static str,
    pub variants: Vec<Variant>,
    pub last_ts: i64,
    pub slot: Option<String>,
}

fn leg(ctx: &Ctx, sign: i64, strike: f64, call: bool, expiry: NaiveDate, tau: f64) -> Option<Leg> {
    let q = (ctx.quote)(expiry, strike, call)?;
    if !q.mid.is_finite() || q.mid < 0.5 {
        return None;
    }
    let delta = match ctx.est {
        Some(est) => est.delta(ctx.spot, strike, tau, ctx.vix, call),
        None => {
            if call {
                0.5
            } else {
                -0.5
            }
        }
    };
    Some(Leg {
        q: sign,
        k: if call { "CE" } else { "PE" },
        x: strike,
        e: expiry,
        mid0: q.mid,
        fill: DEFAULT_SLIPPAGE.fill(q.mid, sign > 0, false),
        delta: Some(delta),
        mult: None,
    })
}

fn strike_at(ctx: &Ctx, tau: f64, call: bool, target: f64) -> f64 {
    match ctx.est {
        None => dcore::underlyings::active().round_strike(ctx.spot),
        Some(est) => est.strike_for_delta(ctx.spot, tau, ctx.vix, call, target, dcore::underlyings::active().strike_step),
    }
}

fn legs_of(ctx: &Ctx, spec: &[(i64, f64, bool)], expiry: NaiveDate, tau: f64) -> Option<Vec<Leg>> {
    spec.iter().map(|&(s, k, c)| leg(ctx, s, k, c, expiry, tau)).collect()
}

/// trade_lab.sim_directional's choices (instrument x target x trailing) priced on the live chain.
pub fn directional_variants(ctx: &Ctx, side: i64, dist: f64, expiry: NaiveDate, tau: f64) -> Vec<Variant> {
    let u = ctx.spot;
    let lot = ctx.lot_of(expiry);
    let (kc, kp) = (strike_at(ctx, tau, true, 0.5), strike_at(ctx, tau, false, 0.5));
    let mut out = vec![];
    let up = side > 0;
    for inst in INSTRUMENTS {
        let spec: Vec<(i64, f64, bool)> = match (inst, up) {
            ("buy", true) => vec![(1, kc, true)],
            ("buy", false) => vec![(1, kp, false)],
            ("sell", true) => vec![(-1, kp, false)],
            ("sell", false) => vec![(-1, kc, true)],
            ("debit_spread", true) => vec![(1, kc, true), (-1, kc + width(), true)],
            ("debit_spread", false) => vec![(1, kp, false), (-1, kp - width(), false)],
            ("credit_spread", true) => vec![(-1, kp, false), (1, kp - width(), false)],
            _ => vec![(-1, kc, true), (1, kc + width(), true)],
        };
        let Some(legs) = legs_of(ctx, &spec, expiry, tau) else { continue };
        let net_delta = py_sum(legs.iter().map(|g| g.q as f64 * g.delta.unwrap_or(0.0))).abs();
        let mut risk = net_delta * dist * lot as f64;
        let prem = py_sum(legs.iter().map(|g| g.q as f64 * g.fill));
        let (max_profit, margin);
        match inst {
            "buy" => {
                max_profit = f64::INFINITY;
                margin = prem * lot as f64;
            }
            "sell" => {
                max_profit = -prem * lot as f64;
                margin = SELL_MARGIN_SHARE * u * lot as f64;
            }
            "debit_spread" => {
                max_profit = (width() - prem) * lot as f64;
                margin = prem * lot as f64;
                risk = py_min(risk, prem * lot as f64);
            }
            _ => {
                let max_loss = (width() + prem) * lot as f64;
                max_profit = -prem * lot as f64;
                margin = max_loss + EXPOSURE_MARGIN * u * lot as f64;
                risk = py_min(risk, max_loss);
            }
        }
        if risk <= 0.0 || max_profit <= 0.0 {
            continue;
        }
        let legs = Arc::new(legs);
        for r in TARGETS {
            let rr = py_min(r * net_delta * dist * lot as f64, max_profit) / risk;
            for trail in [false, true] {
                out.push(Variant {
                    inst: inst.to_string(),
                    legs: legs.clone(),
                    lot,
                    target_r: r,
                    trail: Some(trail),
                    tshare: Some(0.0),
                    risk,
                    model_risk: risk,
                    rr,
                    margin,
                    max_profit,
                    days_left: tau * 252.0,
                    prem_pct: 100.0 * legs[0].fill / u,
                    expiry,
                    pnl_target: f64::NAN,
                    pred: f64::NAN,
                    side: None,
                    family: String::new(),
                    costs: 0.0,
                    hedged: false,
                });
            }
        }
    }
    out
}

pub fn neutral_variants(ctx: &Ctx, expiry: NaiveDate, tau: f64) -> Vec<Variant> {
    let u = ctx.spot;
    let lot = ctx.lot_of(expiry);
    let mut out = vec![];
    for (name, wing) in neutrals() {
        let (kc, kp) = if name == "iron_butterfly" {
            let k = dcore::underlyings::active().round_strike(u);
            (k, k)
        } else {
            (strike_at(ctx, tau, true, 0.2), strike_at(ctx, tau, false, 0.2))
        };
        let spec = [(-1, kc, true), (-1, kp, false), (1, kc + wing, true), (1, kp - wing, false)];
        let Some(legs) = legs_of(ctx, &spec, expiry, tau) else { continue };
        let credit = -py_sum(legs.iter().map(|g| g.q as f64 * g.fill));
        if credit <= 0.5 {
            continue;
        }
        let (max_profit, max_loss) = (credit * lot as f64, (wing - credit) * lot as f64);
        let margin = max_loss + EXPOSURE_MARGIN * u * lot as f64;
        let legs = Arc::new(legs);
        for (share, r) in NEUTRAL_EXITS {
            let tgt = share * max_profit;
            out.push(Variant {
                inst: name.to_string(),
                legs: legs.clone(),
                lot,
                target_r: r,
                trail: Some(false),
                tshare: Some(share),
                risk: tgt / r,
                model_risk: tgt / r,
                rr: r,
                margin,
                max_profit,
                days_left: tau * 252.0,
                prem_pct: 100.0 * legs[0].fill / u,
                expiry,
                pnl_target: tgt,
                pred: f64::NAN,
                side: None,
                family: String::new(),
                costs: 0.0,
                hedged: false,
            });
        }
    }
    out
}

/// trade_lab.design's columns for each variant, in the model's order (row-major).
pub fn design_rows(ctx: &Ctx, cand: &Cand, variants: &[Variant], features: &[String], extra: &[(String, f64)]) -> Vec<f64> {
    let mut base: HashMap<&str, f64> = ctx.inputs().iter().map(|(k, v)| (k.as_str(), *v)).collect();
    for (k, v) in extra {
        base.insert(k.as_str(), *v);
    }
    let fixed: HashMap<String, f64> = {
        let mut m = HashMap::new();
        m.insert("side".to_string(), cand.side as f64);
        for r in CAT_RULES {
            m.insert(format!("rule_{r}"), (cand.rule == r) as i64 as f64);
        }
        for s in STYLES {
            m.insert(format!("style_{s}"), (cand.style == s) as i64 as f64);
        }
        m.insert("stop_atr".to_string(), cand.stop_atr);
        m
    };
    let mut rows = Vec::with_capacity(variants.len() * features.len());
    for v in variants {
        for f in features {
            let own = match f.as_str() {
                "target_r" => Some(v.target_r),
                "trail" => Some(v.trail.unwrap_or(false) as i64 as f64),
                "tshare" => Some(v.tshare.unwrap_or(f64::NAN)),
                "days_left" => Some(v.days_left),
                "risk_pct" => Some(100.0 * v.on_trained_lot(v.risk) / capital()),
                "planned_rr" => Some(v.rr),
                "prem_pct" => Some(v.prem_pct),
                s if s.starts_with("inst_") && ALL_INST.contains(&&s[5..]) => Some((v.inst == s[5..]) as i64 as f64),
                _ => None,
            };
            let x = own.or_else(|| fixed.get(f.as_str()).copied()).or_else(|| base.get(f.as_str()).copied()).unwrap_or(f64::NAN);
            rows.push(x);
        }
    }
    rows
}

/// BTST v2's bars (btst_v2::Bars) from the live 1-minute bars, and the position of the bar that just closed.
pub fn v2_bars(ctx: &Ctx) -> (v2::Bars, usize) {
    let m1 = ctx.m1();
    let upto = ctx.i + 1;
    let mut uniq: Vec<i64> = m1.day[..upto].to_vec();
    uniq.dedup();
    let day_id: Vec<usize> = m1.day_id[..upto].to_vec();
    let n = uniq.len();
    let starts: Vec<usize> = (0..n).map(|k| day_id.partition_point(|d| *d < k)).collect();
    let ends: Vec<usize> = (0..n).map(|k| day_id.partition_point(|d| *d <= k)).collect();
    let days: Vec<NaiveDate> = uniq.iter().map(|d| from_minutes(d * 1440).date()).collect();
    let b = v2::Bars::new(
        m1.o[..upto].to_vec(),
        m1.h[..upto].to_vec(),
        m1.l[..upto].to_vec(),
        m1.c[..upto].to_vec(),
        m1.minute[..upto].to_vec(),
        day_id,
        days,
        starts,
        ends,
    );
    (b, upto - 1)
}

/// Yesterday's daily ATR (Wilder, 14) from the long daily history, as BTST v2's lab reads it.
pub fn daily_atr(ctx: &Ctx) -> f64 {
    let Some(d) = ctx.daily else { return f64::NAN };
    let today = to_days(ctx.today);
    let keep: Vec<usize> = (0..d.c.len()).filter(|&k| d.label[k].div_euclid(1440) < today).collect();
    if keep.len() < 15 {
        return f64::NAN;
    }
    let mut a = 0.0;
    for (j, &k) in keep.iter().enumerate() {
        let pc = if j == 0 { f64::NAN } else { d.c[keep[j - 1]] };
        let tr = v2::fmax(d.h[k] - d.l[k], v2::fmax((d.h[k] - pc).abs(), (d.l[k] - pc).abs()));
        a = if j == 0 { tr } else { a + (tr - a) / 14.0 };
    }
    a
}

fn last_ts_of(ctx: &Ctx, style: &str, expiry: NaiveDate) -> i64 {
    let t = hm(15, 15);
    match style {
        "intraday" => ctx.at(ctx.today, t),
        "btst" => ctx.at(ctx.session_after(ctx.today, 1), t),
        _ => {
            let last = if style == "neutral" { expiry } else { expiry.min(ctx.session_after(ctx.today, 5)) };
            ctx.at(last, t)
        }
    }
}

/// A model the simulators score with: its features by name and its predictions on rows of them.
pub trait Scorer: Send + Sync {
    fn features(&self) -> &[String];
    /// `predict(X)`: X row-major, rows x len(features).
    fn predict(&self, x: &[f64]) -> Vec<f64>;
    fn meta(&self) -> Value {
        Value::Null
    }
}

impl Scorer for LiveModel {
    fn features(&self) -> &[String] {
        LiveModel::features(self)
    }
    fn predict(&self, x: &[f64]) -> Vec<f64> {
        LiveModel::predict(self, x)
    }
    fn meta(&self) -> Value {
        LiveModel::meta(self).clone()
    }
}

/// An exported model, shared.
pub struct Shared(pub Arc<LiveModel>);

impl Scorer for Shared {
    fn features(&self) -> &[String] {
        self.0.features()
    }
    fn predict(&self, x: &[f64]) -> Vec<f64> {
        self.0.predict(x)
    }
    fn meta(&self) -> Value {
        self.0.meta().clone()
    }
}

/// Two exported models' predictions averaged (each reads its own columns by name).
pub struct Averaged {
    pub parts: Vec<Arc<dyn Scorer>>,
    pub features: Vec<String>,
    meta: Value,
}

impl Averaged {
    pub fn new(a: Arc<dyn Scorer>, b: Option<Arc<dyn Scorer>>) -> Averaged {
        let meta = a.meta();
        let parts: Vec<Arc<dyn Scorer>> = std::iter::once(a).chain(b).collect();
        let mut features: Vec<String> = vec![];
        for m in &parts {
            for f in m.features() {
                if !features.contains(f) {
                    features.push(f.clone());
                }
            }
        }
        Averaged { parts, features, meta }
    }
}

impl Scorer for Averaged {
    fn features(&self) -> &[String] {
        &self.features
    }
    fn predict(&self, x: &[f64]) -> Vec<f64> {
        let w = self.features.len().max(1);
        let rows = x.len() / w;
        let mut total = vec![0.0; rows];
        for m in &self.parts {
            let idx: Vec<usize> = m.features().iter().map(|f| self.features.iter().position(|g| g == f).expect("a feature")).collect();
            let mut sub = Vec::with_capacity(rows * idx.len());
            for r in 0..rows {
                sub.extend(idx.iter().map(|&j| x[r * w + j]));
            }
            for (t, p) in total.iter_mut().zip(m.predict(&sub)) {
                *t += p;
            }
        }
        total.iter().map(|t| t / self.parts.len() as f64).collect()
    }
    fn meta(&self) -> Value {
        self.meta.clone()
    }
}

/// `np.nan_to_num`.
pub fn nan_to_num(x: f64) -> f64 {
    if x.is_nan() {
        0.0
    } else if x == f64::INFINITY {
        f64::MAX
    } else if x == f64::NEG_INFINITY {
        f64::MIN
    } else {
        x
    }
}

/// The 15:20 reading: the daily rules that fired, the daily ATR and the day's move.
#[derive(Clone, Debug, PartialEq)]
pub struct Eod {
    pub rules: Vec<(&'static str, i64)>,
    pub atr: f64,
    pub day_move: f64,
}

/// The models and their candidates at one minute.
pub struct Models {
    pub intraday: Option<Arc<dyn Scorer>>,
    pub btst: Option<Arc<dyn Scorer>>,
    pub multiday: Option<Arc<dyn Scorer>>,
    pub btst2: Option<Arc<dyn Scorer>>,
    /// the overseas closes and events, by the day and the age of the recorder's file they were read from
    world: Option<((NaiveDate, Option<std::time::SystemTime>), Arc<v2::World>)>,
    /// where the recorder keeps the overseas closes since the last training (None: the packaged ones alone)
    pub closes_dir: Option<std::path::PathBuf>,
    /// BTST v2 last decided without last night's US close
    pub no_overnight: bool,
    pub stops: Value,
    /// (rule, side) -> the minute of its last signal
    pub last_signal: HashMap<(String, i64), i64>,
    pub kit: Option<Arc<dyn RankKit>>,
}

/// Whether this index has a model file for a piece of the books (the same files `Models::new` reads).
pub fn has_model(piece: &str) -> bool {
    match piece {
        "btst2" => live_models::present("btst_v2"),
        "multiday" if multiday_v2() => live_models::present(MULTIDAY_MODEL) || live_models::present("multiday"),
        other => live_models::present(other),
    }
}

/// What to say of a book whose models are not there for this index: (it cannot trade at all, the words). None when
/// every model it uses is there.
pub fn model_gap(s: &Sim, index: &str, has: &dyn Fn(&str) -> bool) -> Option<(bool, String)> {
    let gone: Vec<String> = s.pieces.keys().filter(|p| !has(p.as_str())).map(|p| piece_name(p).trim_end_matches(" model").to_string()).collect();
    if gone.is_empty() {
        return None;
    }
    let stuck = gone.len() == s.pieces.len();
    let what = gone.iter().map(|g| if g.starts_with("BTST") { g.clone() } else { g.to_lowercase() }).collect::<Vec<_>>().join(" or ");
    let then = if stuck { "so this book can't decide or trade here" } else { "so this book trades with its other models" };
    Some((stuck, format!("{index} has no {what} model, {then}.")))
}

/// Puts the gaps into the page's view: `gap` on each book, `missing` (pieces without a file), and `no_model` when no
/// book can trade. All of it comes from the files, so it goes away by itself when a model is added.
pub fn mark_gaps(view: &mut Value, sims: &[Sim], u: &dcore::underlyings::Underlying, has: &dyn Fn(&str) -> bool) {
    let gaps: Vec<_> = sims.iter().map(|s| model_gap(s, u.label, has)).collect();
    let pieces = ["intraday", "btst", "multiday", "btst2"];
    view["missing"] = json!(pieces.iter().filter(|p| !has(p)).collect::<Vec<_>>());
    if let Some(rows) = view["sims"].as_array_mut() {
        for (row, g) in rows.iter_mut().zip(&gaps) {
            row["gap"] = g.as_ref().map(|(stuck, text)| json!({"stuck": stuck, "text": text})).unwrap_or(Value::Null);
        }
    }
    let none = !gaps.is_empty() && gaps.iter().all(|g| matches!(g, Some((true, _))));
    view["no_model"] = if !none {
        Value::Null
    } else {
        let why = match dcore::underlyings::not_traded(u.key) {
            Some(why) => format!("It is left out of trading by choice: {why}."),
            None => "None of the models tried on it has passed the strategy reviewer.".to_string(),
        };
        json!({"title": format!("{} has no trade model", u.label), "text": format!("The profiles can't decide or trade here, so their books stay empty. {why}")})
    };
}

fn load_model(name: &str) -> Option<Arc<dyn Scorer>> {
    live_models::cached(name).map(|m| Arc::new(Shared(m)) as Arc<dyn Scorer>)
}

impl Models {
    pub fn new(kit: Option<Arc<dyn RankKit>>) -> Models {
        let intraday = load_model("intraday");
        let mut btst2 = load_model("btst_v2");
        if let Some(b2) = btst2.clone() {
            if let Some(other) = b2.meta().get("average_with").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                btst2 = Some(Arc::new(Averaged::new(b2, load_model(other))));
            }
        }
        let stops = match &intraday {
            Some(m) => match m.meta().get("stops") {
                Some(v) if truthy(v) => v.clone(),
                _ => json!({}),
            },
            None => json!({}),
        };
        Models {
            intraday,
            btst: load_model("btst"),
            multiday: if multiday_v2() { load_model(MULTIDAY_MODEL).or_else(|| load_model("multiday")) } else { load_model("multiday") },
            btst2,
            world: None,
            closes_dir: None,
            no_overnight: false,
            stops,
            last_signal: HashMap::new(),
            kit,
        }
    }

    fn scored(model: &dyn Scorer, ctx: &Ctx, c: &Cand, vs: &mut [Variant], extra: &[(String, f64)], side: Option<i64>) {
        let pred = model.predict(&design_rows(ctx, c, vs, model.features(), extra));
        for (v, pv) in vs.iter_mut().zip(pred) {
            v.pred = pv;
            if side.is_some() {
                v.side = side;
            }
        }
    }

    pub fn intraday_cands(&mut self, ctx: &Ctx, eod: Option<&Eod>) -> PyResult<Vec<Cand>> {
        let Some(model) = self.intraday.clone() else { return Ok(vec![]) };
        let (m1, p, i) = (ctx.m1(), ctx.p.expect("a panel"), ctx.i);
        let minute = m1.minute[i];
        let mut cands: Vec<Cand> = vec![];
        let mk = |rule: &str, side: i64, style: &str, stop_atr: f64, atr: f64| Cand {
            rule: rule.into(),
            side,
            style: style.into(),
            stop_atr,
            atr,
            piece: "intraday",
            variants: vec![],
            last_ts: 0,
            slot: None,
        };
        for rule in INTRADAY_RULES {
            let (lo, hi) = rule_window(rule);
            let lo_m = lo.hour() as i64 * 60 + lo.minute() as i64 - OPEN_MIN - 1;
            let hi_m = hi.hour() as i64 * 60 + hi.minute() as i64 - OPEN_MIN - 1;
            if !(lo_m <= minute && minute <= hi_m) {
                continue;
            }
            let (long_, short_) = misc::nprules::signal(rule, p, m1).ok_or_else(|| PyErr::key(py_repr_str(rule)))?;
            if long_[i] == short_[i] {
                continue;
            }
            let side = if long_[i] { 1 } else { -1 };
            let key = (rule.to_string(), side);
            if let Some(&last) = self.last_signal.get(&key) {
                if m1.ts[i] - last <= DEDUPE_MIN && last.div_euclid(1440) == m1.ts[i].div_euclid(1440) {
                    continue;
                }
            }
            self.last_signal.insert(key, m1.ts[i]);
            let atr = p.col(rule_atr(rule))[i];
            if atr.is_finite() && atr > 0.0 {
                let stop = self.stops.get(rule).and_then(|v| v.as_f64()).unwrap_or(1.0);
                cands.push(mk(rule, side, "intraday", stop, atr));
            }
        }
        if let Some(eod) = eod {
            for &(rule, side) in &eod.rules {
                for (style, st) in EOD_STOPS {
                    cands.push(mk(rule, side, style, st, eod.atr));
                }
            }
            cands.push(mk("neutral", 0, "neutral", 0.0, eod.atr));
        }
        let mut out = vec![];
        for mut c in cands {
            let Some((expiry, tau)) = ctx.expiry(min_days(&c.style)) else { continue };
            let mut vs = if c.style == "neutral" {
                neutral_variants(ctx, expiry, tau)
            } else {
                directional_variants(ctx, c.side, c.stop_atr * c.atr, expiry, tau)
            };
            if vs.is_empty() {
                continue;
            }
            Self::scored(&*model, ctx, &c, &mut vs, &[], None);
            c.last_ts = last_ts_of(ctx, &c.style, vs[0].expiry);
            c.variants = vs;
            out.push(c);
        }
        Ok(out)
    }

    pub fn btst_cands(&mut self, ctx: &Ctx, eod: &Eod) -> PyResult<Vec<Cand>> {
        let Some(model) = self.btst.clone() else { return Ok(vec![]) };
        if !eod.atr.is_finite() || eod.atr <= 0.0 {
            return Ok(vec![]);
        }
        let Some((expiry, tau)) = ctx.expiry(min_days("btst")) else { return Ok(vec![]) };
        let mut every = vec![];
        let stop = EOD_STOPS[0].1;
        for side in [1, -1] {
            let c = Cand {
                rule: "btst_daily".into(),
                side,
                style: "btst".into(),
                stop_atr: stop,
                atr: eod.atr,
                piece: "btst",
                variants: vec![],
                last_ts: 0,
                slot: None,
            };
            let mut vs = directional_variants(ctx, side, c.stop_atr * c.atr, expiry, tau);
            if vs.is_empty() {
                continue;
            }
            Self::scored(&*model, ctx, &c, &mut vs, &[("day_move".to_string(), eod.day_move)], Some(side));
            every.extend(vs);
        }
        if every.is_empty() {
            return Ok(vec![]);
        }
        Ok(vec![Cand {
            rule: "btst".into(),
            side: 0,
            style: "btst".into(),
            stop_atr: stop,
            atr: eod.atr,
            piece: "btst",
            variants: every,
            last_ts: last_ts_of(ctx, "btst", expiry),
            slot: None,
        }])
    }

    /// BTST v2 at 15:00, 15:15 and 15:25: both directions, every instrument and exit, out by 09:30 next session.
    pub fn btst2_cands(&mut self, ctx: &Ctx) -> PyResult<Vec<Cand>> {
        let Some(model) = self.btst2.clone() else { return Ok(vec![]) };
        let (mut b, i) = v2_bars(ctx);
        let k = b.day_id[i];
        let atr = daily_atr(ctx);
        if !(atr.is_finite() && atr > 0.0) {
            return Ok(vec![]);
        }
        b.atr_prev[k] = atr; // yesterday's ATR from the long daily history
        // the closes since the last training come from a file that changes in the day (Tokyo ends at 12:00)
        let file = self.closes_dir.as_ref().map(|d| d.join(dcore::trained::WORLD_CLOSES));
        let key = (ctx.today, file.and_then(|f| std::fs::metadata(f).ok()?.modified().ok()));
        let world = match &self.world {
            Some((k, w)) if *k == key => w.clone(),
            _ => {
                let mut evs = dcore::trained::history_events();
                evs.extend(ctx.cal_events.iter().filter(|e| e.importance >= 3).cloned());
                let closes = match &self.closes_dir {
                    Some(d) => dcore::trained::global_daily_with(d),
                    None => dcore::trained::global_daily(),
                };
                let w = Arc::new(v2::World::new(&closes, &evs));
                self.world = Some((key, w.clone()));
                w
            }
        };
        let nd = ctx.session_after(ctx.today, 1);
        let f = v2::features_at(&b, i, nd, &world, ctx.vix, None).map_err(PyErr::value)?;
        self.no_overnight = f.get("has_global").is_some_and(|x| *x == 0.0);
        let Some((expiry, tau)) = ctx.expiry(min_days("btst")) else { return Ok(vec![]) };
        let m1 = ctx.m1();
        let hm_ = from_minutes(m1.ts[ctx.i]).format("%H:%M").to_string();
        let mut extra: Vec<(String, f64)> = vec![("day_move".into(), b.c[i] / b.o[b.starts[k]] - 1.0)];
        extra.extend(v2::FEATURES.iter().map(|x| (format!("v2_{x}"), nan_to_num(f[*x]))));
        extra.extend(v2::slots().iter().map(|s| (format!("slot_{}", s.format("%H%M")), (s.format("%H:%M").to_string() == hm_) as i64 as f64)));
        let mut every = vec![];
        for side in [1, -1] {
            let c = Cand {
                rule: "btst_v2".into(),
                side,
                style: V2_STYLE.into(),
                stop_atr: v2::STOP_ATR,
                atr,
                piece: "btst2",
                variants: vec![],
                last_ts: 0,
                slot: None,
            };
            let mut vs = directional_variants(ctx, side, c.stop_atr * atr, expiry, tau);
            if vs.is_empty() {
                continue;
            }
            let mut all = extra.clone();
            for (x, y) in v2::sided(&f, side) {
                let key = format!("v2_{x}");
                match all.iter_mut().find(|(k, _)| *k == key) {
                    Some(slot) => slot.1 = nan_to_num(y),
                    None => all.push((key, nan_to_num(y))),
                }
            }
            Self::scored(&*model, ctx, &c, &mut vs, &all, Some(side));
            every.extend(vs);
        }
        if every.is_empty() {
            return Ok(vec![]);
        }
        Ok(vec![Cand {
            rule: format!("btst_v2 {hm_}"),
            side: 0,
            style: V2_STYLE.into(),
            stop_atr: v2::STOP_ATR,
            atr,
            piece: "btst2",
            variants: every,
            last_ts: ctx.at(nd, v2::exit_by()),
            slot: None,
        }])
    }

    /// The 61 strategies for the weekly expiry, scored. One candidate (side 0) holding them all as variants.
    pub fn multiday_cands(&mut self, ctx: &Ctx, slot: &str) -> PyResult<Vec<Cand>> {
        let (Some(model), Some(frame)) = (self.multiday.clone(), ctx.frame.clone()) else { return Ok(vec![]) };
        let Some(kit) = self.kit.clone() else { return Ok(vec![]) };
        let keys: Vec<String> = match model.meta().get("keys") {
            Some(Value::Array(a)) if !a.is_empty() => a.iter().filter_map(|k| k.as_str().map(str::to_string)).collect(),
            _ => FULL_LIBRARY.keys().cloned().collect(),
        };
        let features = model.features().to_vec();
        let today_iso = date_iso(ctx.today);
        let before: Vec<&HistoryBar> = ctx.daily_rows.iter().filter(|b| quant::util::day10(&b.day) < today_iso.as_str()).collect();
        if before.len() < 262 {
            return Ok(vec![]);
        }
        let mut days: Vec<NaiveDate> = before
            .iter()
            .map(|b| dcore::clock::parse_date(quant::util::day10(&b.day)).ok_or_else(|| PyErr::value(format!("Invalid isoformat string: {}", py_repr_str(&b.day)))))
            .collect::<PyResult<_>>()?;
        days.extend((0..30).map(|k| ctx.today + Duration::days(k)).filter(|d| is_operating_day(*d, ctx.holidays)));
        let t = before.len();
        let Some(e) = kit.expiry_index(&days, t) else { return Ok(vec![]) };
        let (expiry, sessions) = (days[e], e as i64 - t as i64);
        let (m1, i) = (ctx.m1(), ctx.i);
        let day_lo = m1.day.iter().position(|d| *d == m1.day[i]).expect("the bar's day");
        let op = m1.o[day_lo];
        let t_hi = m1.h[day_lo..=i].iter().copied().reduce(dcore::num::np_maximum).expect("bars");
        let t_lo = m1.l[day_lo..=i].iter().copied().reduce(dcore::num::np_minimum).expect("bars");
        let Some(now_feats) = kit.live_features(ctx.daily_rows, ctx.spot, ctx.vix, &ctx.now, expiry, sessions, ctx.cal_events, (op, t_hi, t_lo))
        else {
            return Ok(vec![]);
        };
        let get = |v: &[(String, f64)], k: &str| v.iter().find(|(n, _)| n == k).map(|x| x.1).unwrap_or(f64::NAN);
        let prev = before[before.len() - 1];
        let pc = prev.close;
        let pv = match prev.vix_close {
            Some(v) if v != 0.0 => v,
            _ => f64::NAN,
        };
        let hlc = |b: &HistoryBar| DayHlc { high: b.high, low: b.low, close: b.close };
        let tail = |n: usize| -> Vec<DayHlc> { before[before.len().saturating_sub(n)..].iter().map(|b| hlc(b)).collect() };
        let (feats, sig, slot_min) = if slot == "close" {
            let mut rows = tail(300);
            rows.push(DayHlc { high: t_hi, low: t_lo, close: ctx.spot });
            (now_feats.clone(), daily_signals_np(&rows), 375.0)
        } else {
            let rows_y: Vec<HistoryBar> = before[before.len().saturating_sub(301)..].iter().map(|b| (*b).clone()).collect();
            let Some(ey) = kit.expiry_index(&days, t - 1) else { return Ok(vec![]) };
            let mut major: Vec<NaiveDate> = ctx.cal_events.iter().filter(|e| e.importance >= 3).map(|e| e.day).collect();
            major.sort();
            let ahead = major.iter().any(|x| days[t - 1] < *x && *x <= days[ey]);
            let Some(mut fy) = kit.features_at_last(&rows_y, ey as i64 - (t as i64 - 1), ahead) else { return Ok(vec![]) };
            for k in ["sessions_left", "weekday", "event_ahead"] {
                let v = get(&now_feats, k);
                match fy.iter_mut().find(|(n, _)| n == k) {
                    Some(slot) => slot.1 = v,
                    None => fy.push((k.to_string(), v)),
                }
            }
            (fy, daily_signals_np(&tail(300)), m1.minute[i] as f64)
        };
        let sf = [
            ("slot_min", slot_min),
            ("gap_now", op / pc - 1.0),
            ("move_now", ctx.spot / op - 1.0),
            ("range_now", (t_hi - t_lo) / pc),
            ("vix_now_chg", if pv > 0.0 { ctx.vix / pv - 1.0 } else { 0.0 }),
        ];
        let priced = price_chain_arc(frame.clone(), ctx.cfg, Some(frame.ts), "black-76").map_err(PyErr::value)?;
        if !priced.rows.contains_key(&expiry) {
            return Ok(vec![]);
        }
        let costs = CostModel::from_settings(ctx.cfg);
        let tau0 = ((expiry - ctx.today).num_days().max(0)) as f64 / 365.0;
        let rv20 = get(&feats, "rv20");
        let mut rows: Vec<f64> = vec![];
        let mut variants: Vec<Variant> = vec![];
        for (k, key) in keys.iter().enumerate() {
            let Some(tpl) = FULL_LIBRARY.get(key) else { continue };
            let b = match build(tpl, &priced, Some(expiry), 1, Some(ctx.lot_of(expiry)), "mid", ctx.cfg) {
                Ok(b) => b,
                Err(_) => continue,
            };
            let Some((trained, _)) = trained_levels(&b, 2.0).map_err(PyErr::value)? else { continue };
            let Some((loss, tgt)) = rr_exit(&b, 2.0).map_err(PyErr::value)? else { continue };
            let (cap, strat_feats) = kit
                .strategy_inputs(&b, &priced, sessions, rv20, &tpl.family, ctx.spot, tau0, ctx.cfg)
                .map_err(PyErr::value)?;
            let (_, ml_) = extremes(&b).map_err(PyErr::value)?;
            let mut row: HashMap<&str, f64> = HashMap::new();
            for (n, v) in feats.iter().chain(strat_feats.iter()) {
                row.insert(n.as_str(), *v);
            }
            for (n, v) in sig.iter().chain(sf.iter()) {
                row.insert(n, *v);
            }
            row.insert("key_code", k as f64);
            row.insert("risk_share", trained / py_max(cap, 1.0));
            row.insert("prem_risk", b.net_premium() / trained);
            rows.extend(features.iter().map(|f| row.get(f.as_str()).copied().unwrap_or(f64::NAN)));
            let legs: Vec<Leg> = b
                .legs
                .iter()
                .map(|c| Leg {
                    q: c.side * c.units,
                    k: if c.kind == Kind::Upper { "CE" } else { "PE" },
                    x: c.strike,
                    e: c.expiry,
                    mid0: c.entry,
                    fill: c.entry,
                    delta: None,
                    mult: Some(b.multiple),
                })
                .collect();
            variants.push(Variant {
                inst: key.clone(),
                legs: Arc::new(legs),
                lot: b.multiple,
                target_r: 2.0,
                trail: None,
                tshare: None,
                risk: loss,
                model_risk: trained,
                rr: tgt / loss,
                margin: cap,
                max_profit: f64::NAN,
                days_left: f64::NAN,
                prem_pct: f64::NAN,
                expiry,
                pnl_target: tgt,
                pred: f64::NAN,
                side: None,
                family: tpl.family.clone(),
                costs: costs.round_trip(&b.legs, b.multiple),
                hedged: ml_.is_finite(),
            });
        }
        if variants.is_empty() {
            return Ok(vec![]);
        }
        let pred = model.predict(&rows);
        for (v, pv) in variants.iter_mut().zip(pred) {
            v.pred = pv;
        }
        Ok(vec![Cand {
            rule: format!("multi-day {slot}"),
            side: 0,
            style: "multiday".into(),
            stop_atr: 0.0,
            atr: 0.0,
            piece: "multiday",
            variants,
            last_ts: ctx.at(expiry, close_step()),
            slot: Some(slot.to_string()),
        }])
    }
}

/// The most a position can make in practice (Anand, 28 Dec 2026): its most at the expiry `mp`, less the Rs 1 each sold option
/// costs at least to buy back. An option sold at 162 can make 161, so no target may ask for more.
fn most_reachable(b: &StrategyBuild, mp: f64) -> f64 {
    if python_rules() {
        return mp;
    }
    let sold: i64 = b.legs.iter().filter(|g| g.side < 0).map(|g| g.units).sum();
    mp - MIN_EXIT_PRICE * (sold * b.multiple) as f64
}

/// Whether the position holds more bought puts than sold ones: it earns more the further the index falls.
fn gains_all_the_way_down(b: &StrategyBuild) -> bool {
    b.legs.iter().filter(|g| g.kind == Kind::Lower).map(|g| g.side * g.units).sum::<i64>() > 0
}

/// The levels a multi-day trade is opened with: (risk, target) in rupees, or None. As [`trained_levels`], except that a
/// position which takes in premium and earns more the further the index falls (a bull put ladder, a put backspread, a
/// synthetic short, a risk reversal) is open-ended: its target is half the credit, as for one that earns more the further
/// the index rises. Its "most" at the expiry is with the index at zero, and half of that is out of reach.
pub fn rr_exit(b: &StrategyBuild, reward_risk: f64) -> Result<Option<(f64, f64)>, String> {
    let (mp, _) = extremes(b)?;
    let open_ended = !python_rules() && b.net_premium() > 0.0 && gains_all_the_way_down(b);
    Ok(levels(b, if open_ended { f64::INFINITY } else { mp }, reward_risk))
}

/// multiday_lab.rr_exit: (risk, target) in rupees as the multi-day models were trained with, or None. Which strategies a
/// look offers and the models' own inputs come from these; a trade's stop, target and lots from [`rr_exit`].
/// Err: Python's ValueError (from `extremes`).
pub fn trained_levels(b: &StrategyBuild, reward_risk: f64) -> Result<Option<(f64, f64)>, String> {
    Ok(levels(b, extremes(b)?.0, reward_risk))
}

/// (risk, target) in rupees for a position that makes at most `mp`.
fn levels(b: &StrategyBuild, mp: f64, reward_risk: f64) -> Option<(f64, f64)> {
    let prem = b.net_premium();
    let mult = b.multiple as f64;
    if prem.abs() < 1.0 * mult {
        return None;
    }
    let (mut loss, mut tgt);
    if prem < 0.0 {
        loss = 0.5 * -prem;
        tgt = reward_risk * loss;
    } else {
        tgt = 0.5 * if mp.is_finite() && mp > 0.0 { mp } else { prem };
        loss = tgt / reward_risk;
    }
    let floor = min_risk_points() * mult;
    if loss < floor {
        loss = floor;
        tgt = reward_risk * floor;
    }
    if most_reachable(b, mp) < tgt {
        return None;
    }
    Some((loss, tgt))
}

// ---- rows ----------------------------------------------------------------------------------------------------

pub(crate) fn rf(r: &Row, k: &str) -> Option<f64> {
    r.get(k).and_then(|v| v.as_f64())
}
/// `float(r[k] or 0)`
pub(crate) fn rf0(r: &Row, k: &str) -> f64 {
    match r.get(k) {
        Some(v) if truthy(v) => v.as_f64().unwrap_or(0.0),
        _ => 0.0,
    }
}
pub(crate) fn ri(r: &Row, k: &str) -> Option<i64> {
    r.get(k).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|x| x as i64)))
}
pub(crate) fn rs<'a>(r: &'a Row, k: &str) -> &'a str {
    r.get(k).and_then(|v| v.as_str()).unwrap_or("")
}
pub(crate) fn rt(r: &Row, k: &str) -> bool {
    r.get(k).map(truthy).unwrap_or(false)
}

/// A copy of a managed trade, run by today's exits to compare.
pub(crate) fn is_twin(r: &Row) -> bool {
    rs(r, "sim").ends_with(TWIN)
}

/// The P and L a multi-day trade is closed at or under: its stop, or its cost once it has closed at +1.5R. The trade
/// manager can put a stop above cost.
pub(crate) fn floor_of(r: &Row) -> f64 {
    let stop = rf(r, "pnl_stop").unwrap_or(f64::NAN);
    if !rt(r, "armed") {
        stop
    } else if stop > 0.0 {
        stop
    } else {
        0.0
    }
}

/// Whether the trade manager has moved this trade's stop.
fn floor_words(r: &Row, floor: f64) -> String {
    if rt(r, "moved") && floor != 0.0 {
        format!("stop of Rs {}, where the trade manager had moved it", fmt(floor, ",.0f"))
    } else if rt(r, "armed") {
        "stop at cost (moved there after a close at +1.5R)".to_string()
    } else {
        format!("stop of Rs {}", fmt(floor, ",.0f"))
    }
}

fn leave_words(r: &Row, reason: &str, v: f64) -> String {
    let said = managed(r).and_then(|m| Some(m["acts"].as_array()?.last()?["text"].as_str()?.to_string())).unwrap_or_default();
    format!(
        "The trade manager closed it{} at a P and L of Rs {}. It said: {said}",
        if reason == "manager_night" { " before the night" } else { "" },
        fmt(v, ",.0f")
    )
}

/// The trade manager's record on a row: {"acts": [{"at", "text"}], "leave": {"reason", "ts"}}.
fn managed(r: &Row) -> Option<Value> {
    serde_json::from_str::<Value>(rs(r, "manager")).ok().filter(Value::is_object)
}

/// The manager asked to close this trade today: the reason to book. A request the desk could not fill on its own day
/// (no prices until the close) is dropped.
fn leave_of(r: &Row, today: NaiveDate) -> Option<&'static str> {
    let m = managed(r)?;
    let l = m.get("leave")?;
    if ist(l.get("ts")?.as_i64()?).date() != today {
        return None;
    }
    Some(if l.get("reason")?.as_str()? == "manager_night" { "manager_night" } else { "manager" })
}

/// Naive India time of an epoch, whatever the computer's own time zone.
pub fn ist(epoch: i64) -> NaiveDateTime {
    from_minutes(0) + Duration::seconds(epoch + IST)
}

pub(crate) fn gf(g: &Map<String, Value>, k: &str) -> f64 {
    g.get(k).and_then(|v| v.as_f64()).unwrap_or(f64::NAN)
}

// ---- the simulators ------------------------------------------------------------------------------------------

/// What one step did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveStepOut {
    pub opened: Vec<Row>,
    pub closed: Vec<Row>,
    pub skipped: Option<String>,
}

/// All profiles' paper books in the desk database (tables live_trades, live_decisions, live_state).
pub struct LiveSims {
    pub conn: Arc<Mutex<Connection>>,
    pub cfg: Settings,
    pub holidays: Holidays,
    pub models: Option<Models>,
    pub sims: Vec<Sim>,
    pub status: Value,
    /// what the multi-day model reads from the ranker (passed to the models when they are made)
    pub kit: Option<Arc<dyn RankKit>>,
    /// the folder the desks share, with the day rules (`misc::day_rules::shared_dir` of the desk's database; when
    /// None, of the settings' database path)
    pub shared_dir: Option<std::path::PathBuf>,
    /// the chart model's prediction for the day (key: the day and whether today's bar so far is in it)
    chart_pred: Mutex<Option<(String, Option<(Vec<f64>, NaiveDate)>)>>,
    /// a chart model to use instead of the index's own (tests)
    pub chart_model: Option<Arc<crate::chart_live::ChartModel>>,
    /// the trade manager acts on the profiles that have it (Nifty, when the desk switched the manager on)
    pub manager: bool,
    /// a stretch without prices the next step goes through (`catch_up`)
    pub gap: Option<crate::catch_up::Pending>,
    /// what the last step found in it
    pub caught: Option<dcore::gaps::Report>,
    /// prices of options the open trades hold whose strikes the models' chain does not reach (`AlgoAuto::hold`)
    pub held: HashMap<crate::catch_up::Contract, Quote>,
    /// units in one lot by expiry, from the exchange's contract list (`AlgoAuto::know_lots`); only new trades use them
    pub lots: HashMap<NaiveDate, i64>,
}

impl LiveSims {
    pub fn new(conn: Arc<Mutex<Connection>>, cfg: &Settings, holidays: Holidays, kit: Option<Arc<dyn RankKit>>) -> PyResult<LiveSims> {
        {
            let mut c = conn.lock();
            c.execute_batch(SCHEMA)?;
            dcore::fills::ensure_schema(&c)?;
            let have: BTreeSet<String> = {
                let mut st = c.prepare("PRAGMA table_info(live_trades)")?;
                let names = st.query_map([], |r| r.get::<_, String>(1))?;
                names.collect::<rusqlite::Result<_>>()?
            };
            for (col, kind) in REPORT_COLUMNS {
                if !have.contains(col) {
                    c.execute(&format!("ALTER TABLE live_trades ADD COLUMN {col} {kind}"), [])?;
                }
            }
            move_held_trades(&mut c)?;
        }
        Ok(LiveSims {
            conn,
            cfg: cfg.clone(),
            holidays,
            models: None,
            sims: sims(),
            status: json!({}),
            kit,
            shared_dir: None,
            chart_pred: Mutex::new(None),
            chart_model: None,
            manager: crate::master_watch::wanted(),
            gap: None,
            caught: None,
            held: HashMap::new(),
            lots: HashMap::new(),
        })
    }

    // -- storage
    pub fn rows(&self, where_: &str, args: &[Value]) -> PyResult<Vec<Row>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare(&format!("SELECT * FROM live_trades WHERE {where_} ORDER BY id"))?;
        let names: Vec<String> = st.column_names().iter().map(|s| s.to_string()).collect();
        let params: Vec<rusqlite::types::Value> = args.iter().map(json_sql).collect();
        let rows = st.query_map(rusqlite::params_from_iter(params), |r| row_map(r, &names))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn state(&self, key: &str, value: Option<&str>) -> PyResult<Option<String>> {
        let conn = self.conn.lock();
        if let Some(v) = value {
            conn.execute("INSERT OR REPLACE INTO live_state (key, value) VALUES (?, ?)", rusqlite::params![key, v])?;
            return Ok(Some(v.to_string()));
        }
        let mut st = conn.prepare("SELECT value FROM live_state WHERE key = ?")?;
        let mut rows = st.query(rusqlite::params![key])?;
        Ok(match rows.next()? {
            Some(r) => r.get::<_, Option<String>>(0)?,
            None => None,
        })
    }

    /// The chart model's prediction for this step: from the daily bars before today, and from 15:15 with today's
    /// bar so far added (as the books enter at the close). Made once per day and mode. None without a chart model,
    /// in the Python replays, or with too little history.
    fn chart_pred(&self, ctx: &Ctx, model: &crate::chart_live::ChartModel) -> Option<(Vec<f64>, NaiveDate)> {
        let partial = ctx.m1.is_some() && ctx.now.time() >= NaiveTime::from_hms_opt(15, 15, 0).expect("time");
        let key = format!("{}|{partial}", date_iso(ctx.today));
        let mut cache = self.chart_pred.lock();
        if let Some((k, p)) = cache.as_ref() {
            if *k == key {
                return p.clone();
            }
        }
        let today_iso = date_iso(ctx.today);
        let mut bars: Vec<crate::chart_live::DayBar> = ctx
            .daily_rows
            .iter()
            .filter(|b| quant::util::day10(&b.day) < today_iso.as_str())
            .filter_map(|b| {
                Some(crate::chart_live::DayBar {
                    day: dcore::clock::parse_date(quant::util::day10(&b.day))?,
                    open: b.open,
                    high: b.high,
                    low: b.low,
                    close: b.close,
                    vix: b.vix_close.filter(|v| *v > 0.0),
                })
            })
            .collect();
        if partial {
            let (m1, i) = (ctx.m1(), ctx.i);
            if let Some(lo) = m1.day.iter().position(|d| *d == m1.day[i]) {
                let hi = m1.h[lo..=i].iter().copied().fold(f64::NEG_INFINITY, f64::max);
                let low = m1.l[lo..=i].iter().copied().fold(f64::INFINITY, f64::min);
                bars.push(crate::chart_live::DayBar { day: ctx.today, open: m1.o[lo], high: hi, low, close: ctx.spot, vix: Some(ctx.vix) });
            }
        }
        let got = bars.last().and_then(|last| {
            let next = ctx.session_after(last.day, 1);
            crate::chart_live::predict_bars(model, &bars, next).map(|(p, _)| (p, last.day))
        });
        *cache = Some((key, got.clone()));
        got
    }

    /// What the chart model says about a trade (None where there is no chart model or in the Python replays).
    pub fn chart_advice(&self, ctx: &Ctx, side: i64, v: &Variant) -> Option<crate::chart_live::Advice> {
        if python_rules() {
            return None;
        }
        let model = self.chart_model.clone().or_else(crate::chart_live::cached)?;
        let Some((pred, as_of)) = self.chart_pred(ctx, &model) else {
            return Some(crate::chart_live::Advice::none("chart model: not enough daily history for a prediction"));
        };
        let selling = side == 0 && v.legs.iter().map(|g| g.q as f64 * g.mid0 * g.mult.unwrap_or(1) as f64).sum::<f64>() < 0.0;
        Some(crate::chart_live::advise(&model, &pred, as_of, side, selling))
    }

    /// One piece of advice in the log (`acted`: "skipped" or "taken" on Profile 6, "logged only" elsewhere).
    #[allow(clippy::too_many_arguments)]
    fn log_advice(
        &self,
        ctx: &Ctx,
        s: &Sim,
        piece: &str,
        trade: Option<i64>,
        label: &str,
        side: i64,
        inst: &str,
        a: &crate::chart_live::Advice,
        acted: &str,
    ) -> PyResult<()> {
        let num = |x: f64| if x.is_finite() { Some(x) } else { None };
        self.conn.lock().execute(
            "INSERT INTO live_advice (ts, sim, profile, piece, trade_id, label, side, inst, verdict, rule, score, threshold, as_of, acted, text) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params![
                ctx.now.timestamp(),
                s.id,
                s.profile,
                piece,
                trade,
                label,
                side,
                inst,
                a.verdict,
                a.rule,
                num(a.score),
                num(a.threshold),
                a.as_of.map(date_iso),
                acted,
                format!("{}; {}", a.text, crate::chart_live::REVIEWER_NOTE)
            ],
        )?;
        Ok(())
    }

    /// The advice log, newest first (for the desk's page and review later).
    pub fn advice_rows(&self, sim: Option<&str>, limit: i64) -> PyResult<Vec<Value>> {
        let conn = self.conn.lock();
        let sql = format!(
            "SELECT ts, sim, profile, piece, trade_id, label, side, inst, verdict, rule, score, threshold, as_of, acted, text \
             FROM live_advice {} ORDER BY id DESC LIMIT ?",
            if sim.is_some() { "WHERE sim = ?" } else { "" }
        );
        let mut st = conn.prepare(&sql)?;
        let map = |r: &rusqlite::Row| -> rusqlite::Result<Value> {
            Ok(json!({
                "time": ist(r.get::<_, i64>(0)?).format("%Y-%m-%d %H:%M").to_string(),
                "sim": r.get::<_, Option<String>>(1)?, "profile": r.get::<_, Option<i64>>(2)?,
                "piece": r.get::<_, Option<String>>(3)?, "trade_id": r.get::<_, Option<i64>>(4)?,
                "label": r.get::<_, Option<String>>(5)?, "side": r.get::<_, Option<i64>>(6)?,
                "inst": r.get::<_, Option<String>>(7)?, "verdict": r.get::<_, Option<String>>(8)?,
                "rule": r.get::<_, Option<String>>(9)?, "score": r.get::<_, Option<f64>>(10)?,
                "threshold": r.get::<_, Option<f64>>(11)?, "as_of": r.get::<_, Option<String>>(12)?,
                "acted": r.get::<_, Option<String>>(13)?, "text": r.get::<_, Option<String>>(14)?,
            }))
        };
        let rows: Vec<Value> = match sim {
            Some(id) => st.query_map(rusqlite::params![id, limit], map)?.collect::<rusqlite::Result<_>>()?,
            None => st.query_map(rusqlite::params![limit], map)?.collect::<rusqlite::Result<_>>()?,
        };
        Ok(rows)
    }

    pub fn decide(&self, ctx: &Ctx, sim: &str, piece: &str, text: &str) -> PyResult<()> {
        self.conn.lock().execute(
            "INSERT INTO live_decisions (ts, sim, piece, text) VALUES (?, ?, ?, ?)",
            rusqlite::params![ctx.now.timestamp(), sim, piece, text],
        )?;
        Ok(())
    }

    fn ensure_models(&mut self) {
        if self.models.is_none() {
            let mut m = Models::new(self.kit.clone());
            m.closes_dir = self.shared_dir.clone();
            self.models = Some(m);
        }
    }

    // -- one step
    pub fn step(&mut self, ctx: &Ctx) -> PyResult<LiveStepOut> {
        self.ensure_models();
        let mut out = LiveStepOut::default();
        let mut late_slot = None;
        if let Some(gap) = self.gap.take() {
            late_slot = self.after_gap(gap, ctx, &mut out)?;
        } else {
            for pos in self.rows("status = 'open'", &[])? {
                if let Some(got) = self.manage(&pos, ctx)?.filter(|r| !is_twin(r)) {
                    out.closed.push(got);
                }
            }
        }
        let m1 = ctx.m1();
        let bar = from_minutes(m1.ts[ctx.i]).format("%Y-%m-%dT%H:%M").to_string();
        if let Some(last) = self.state("last_bar", None)? {
            if bar <= last {
                return Ok(out);
            }
        }
        self.state("last_bar", Some(&bar))?;
        if m1.day[ctx.i] != to_days(ctx.today) {
            return Ok(out);
        }
        self.conn.lock().execute("INSERT OR IGNORE INTO live_days (day) VALUES (?)", rusqlite::params![date_iso(ctx.today)])?;
        if after_last_minute(&ctx.now) {
            return Ok(out); // a late bar opens nothing
        }
        let hm_ = &bar[11..16];
        let mut cands: Vec<Cand> = vec![];
        let mut eod = None;
        if hm_ == EOD_BAR {
            if let Some(d) = ctx.daily {
                let day_lo = m1.day.iter().position(|x| *x == m1.day[ctx.i]).expect("the bar's day");
                let today = to_days(ctx.today);
                let keep: Vec<usize> = (0..d.c.len()).filter(|&k| d.label[k].div_euclid(1440) < today).collect();
                let op = m1.o[day_lo];
                let hi = m1.h[day_lo..=ctx.i].iter().copied().reduce(dcore::num::np_maximum).expect("bars");
                let lo = m1.l[day_lo..=ctx.i].iter().copied().reduce(dcore::num::np_minimum).expect("bars");
                let cl = m1.c[ctx.i];
                let cat = |v: &[f64], x: f64| keep.iter().map(|&k| v[k]).chain(std::iter::once(x)).collect::<Vec<f64>>();
                let lab: Vec<i64> = keep.iter().map(|&k| d.label[k]).chain(std::iter::once(today * 1440)).collect();
                let dd = Resampled { o: cat(&d.o, op), h: cat(&d.h, hi), l: cat(&d.l, lo), c: cat(&d.c, cl), shown_from: lab.clone(), label: lab };
                let (rules, atr) = eod_daily_rules(&dd);
                eod = Some(Eod { rules, atr, day_move: cl / op - 1.0 });
            }
        }
        let models = self.models.as_mut().expect("models made above");
        match models.intraday_cands(ctx, eod.as_ref()) {
            Ok(c) => cands.extend(c),
            Err(err) => log::error!("live sims: intraday model failed: {}", err.described()),
        }
        if let Some(e) = &eod {
            match models.btst_cands(ctx, e) {
                Ok(c) => cands.extend(c),
                Err(err) => log::error!("live sims: BTST model failed: {}", err.described()),
            }
        }
        if V2_SLOTS.contains(&hm_) {
            match models.btst2_cands(ctx) {
                Ok(c) => cands.extend(c),
                Err(err) => log::error!("live sims: BTST v2 model failed: {}", err.described()),
            }
            if models.closes_dir.is_some() && models.no_overnight {
                log::warn!("live sims: no US close for BTST v2; the recorder's `closes` job keeps them");
                let ids: Vec<String> = self.sims.iter().filter(|s| s.pieces.contains_key("btst2")).map(|s| s.id.to_string()).collect();
                for id in ids {
                    self.decide(ctx, &id, "btst2", "last night's US close is missing, so BTST v2 decided without it")?;
                }
            }
        }
        let close_bar = (ctx.today.and_time(close_step()) - Duration::minutes(1)).format("%H:%M").to_string();
        let slot = MD_SLOTS
            .iter()
            .find(|(_, t)| *t == hm_)
            .map(|(s, _)| s.to_string())
            .or_else(|| if hm_ == close_bar { Some("close".to_string()) } else { None })
            .or(late_slot);
        if let Some(slot) = slot {
            let key = format!("md_{}_{slot}", date_iso(ctx.today));
            if self.state(&key, None)?.is_none() {
                self.state(&key, Some("done"))?;
                let models = self.models.as_mut().expect("models made above");
                match models.multiday_cands(ctx, &slot) {
                    Ok(c) => cands.extend(c),
                    Err(err) => log::error!("live sims: multi-day model failed: {}", err.described()),
                }
            }
        }
        if !cands.is_empty() {
            let sims = self.sims.clone();
            for s in &sims {
                out.opened.extend(self.take(s, &cands, ctx)?);
            }
            // after every book has decided; a failure here is only a gap in the prediction log
            if !python_rules() {
                if let Err(err) = self.log_candidates(&cands, ctx) {
                    log::warn!("live sims: the signals were not logged: {}", err.described());
                }
            }
        }
        Ok(out)
    }

    /// The open trades after a stretch without prices, in place of the step's ordinary look at them. The closed ones go
    /// into the report ([`Self::caught`]). With a trade that has to close and no price for it yet, the gap stays for the
    /// next step. Returns the multi-day decision to make again now.
    fn after_gap(&mut self, gap: crate::catch_up::Pending, ctx: &Ctx, out: &mut LiveStepOut) -> PyResult<Option<String>> {
        let mut report = dcore::gaps::Report::new("algo", gap.gap, gap.off);
        let (mut closed, w1) = self.catch_up_positions(&gap, ctx, &mut report)?;
        for pos in self.rows("status = 'open'", &[])? {
            closed.extend(self.manage(&pos, ctx)?);
        }
        let (more, w2) = self.catch_up_premium(&gap, ctx, &mut report)?;
        closed.extend(more);
        if (w1 || w2) && (ctx.now - gap.gap.to).num_minutes() < crate::catch_up::WAIT_MINUTES {
            // closed so far: told as usual; the rest with the report when their prices are there
            out.closed.extend(closed.into_iter().filter(|r| !is_twin(r)));
            self.gap = Some(gap);
            return Ok(None);
        }
        if w1 || w2 {
            report.unsure.push("a trade that reached its stop or target has no price now: it is closed at the next price that would close it".into());
        }
        let slot = self.missed(&gap, ctx, &mut report)?;
        let now = ctx.now.timestamp();
        report.late = closed.iter().filter_map(|r| self.late_of(r, now)).collect();
        self.caught = Some(report);
        Ok(slot)
    }

    /// Saves the scored signals of this minute (`live_candidates`).
    fn log_candidates(&self, cands: &[Cand], ctx: &Ctx) -> PyResult<()> {
        let num = |x: f64| if x.is_finite() { Some(x) } else { None };
        let ts = ctx.now.timestamp();
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute_batch(CANDIDATES_SCHEMA)?;
        tx.execute("DELETE FROM live_candidates WHERE ts < ?", [ts - CANDIDATES_KEPT_DAYS * 86_400])?;
        {
            let mut st = tx.prepare_cached(
                "INSERT INTO live_candidates (ts, piece, rule, side, style, inst, rank, legs, spot, vix, atr, stop_dist, target_r, trail, \
                 risk, costs, pnl_target, pred, last_ts, expiry) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            )?;
            for c in cands {
                let mut vs: Vec<&Variant> = c.variants.iter().filter(|v| v.pred.is_finite()).collect();
                vs.sort_by(|a, b| b.pred.total_cmp(&a.pred));
                let mut seen: Vec<&str> = vec![];
                for v in vs {
                    if seen.contains(&v.inst.as_str()) {
                        continue;
                    }
                    let legs = Value::Array(v.legs.iter().map(|g| g.stored(1, v.lot)).collect());
                    let directional = c.piece != "multiday" && c.style != "neutral";
                    st.execute(rusqlite::params![
                        ts,
                        c.piece,
                        c.rule,
                        v.side.unwrap_or(c.side),
                        c.style,
                        v.inst,
                        seen.len() as i64,
                        py_dumps(&legs, None),
                        num(ctx.spot),
                        num(ctx.vix),
                        num(c.atr),
                        if directional { num(c.stop_atr * c.atr) } else { None },
                        num(v.target_r),
                        v.trail.map(|t| t as i64),
                        num(v.risk),
                        num(v.costs),
                        num(v.pnl_target),
                        v.pred,
                        c.last_ts,
                        date_iso(v.expiry)
                    ])?;
                    seen.push(&v.inst);
                    if seen.len() == CANDIDATES_PER_SIGNAL {
                        break;
                    }
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    // -- entries
    fn book(&self, s: &Sim, ctx: &Ctx, limits: RiskLimits) -> PyResult<AlgoRiskBook> {
        let mut b = AlgoRiskBook::new(limits.clone());
        for r in self.rows("sim = ?", &[json!(s.id)])? {
            let st = rs(&r, "style");
            let style = if st == "neutral" || st == "multiday" {
                "swing"
            } else if st == V2_STYLE {
                "btst"
            } else {
                st
            };
            if rs(&r, "status") == "closed" {
                let day = match ri(&r, "exit_ts") {
                    Some(t) if t != 0 => ist(t).date(),
                    _ => ctx.today,
                };
                b.closed.push(ClosedTrade { day, net: rf0(&r, "net"), style: style.to_string() });
            } else {
                b.open_styles.push(style.to_string());
                b.open_margins.push(rf0(&r, "margin"));
            }
        }
        b.today = Some(ctx.today);
        let lo = ctx.at(ctx.today, NaiveTime::MIN);
        for r in self.rows("sim = ? AND entry_ts >= ?", &[json!(s.id), json!(lo)])? {
            let st = rs(&r, "style");
            let key = if st == "btst" || st == V2_STYLE { "overnight" } else { "intraday" };
            *b.opened_today.entry(key.to_string()).or_insert(0) += 1;
        }
        let nets: Vec<f64> = b.closed.iter().map(|t| t.net).collect();
        let mut peak = limits.capital;
        for x in np_cumsum(&nets) {
            peak = py_max(peak, x + limits.capital);
        }
        b.peak = peak;
        Ok(b)
    }

    fn take(&self, s: &Sim, cands: &[Cand], ctx: &Ctx) -> PyResult<Vec<Row>> {
        let mut opened = vec![];
        let order = |p: &str| match p {
            "btst" | "btst2" => 0,
            "intraday" => 1,
            _ => 2,
        };
        let mut sorted: Vec<&Cand> = cands.iter().collect();
        sorted.sort_by_key(|c| order(c.piece));
        for c in sorted {
            let Some(conf) = s.pieces.get(c.piece) else { continue };
            if c.piece == "intraday" {
                let ok = match conf.get("styles") {
                    Some(Value::Array(a)) => a.iter().any(|x| x.as_str() == Some(c.style.as_str())),
                    _ => STYLES.contains(&c.style.as_str()),
                };
                if !ok {
                    continue;
                }
            }
            let mode = conf_mode(conf);
            let allowed = mode_allows(&mode)?;
            let mut vs: Vec<&Variant> = c.variants.iter().filter(|v| v.pred.is_finite()).collect();
            if c.piece == "multiday" {
                if mode == "naked_sell" || mode == "naked_buy" {
                    vs.retain(|v| v.legs.len() == 1 && (v.legs[0].q < 0) == (mode == "naked_sell"));
                } else {
                    vs.retain(|v| mode == "all" || (v.hedged && (mode == "hedged" || v.family == "buying")));
                }
                // the model is asked for the best strategy it can trade: one whose lot stays within 2% of the capital. An
                // independent book is refused nothing for its size, so it keeps choosing as tested, on the trained lot
                // (the Main algo follows it)
                let fits = |v: &Variant| (if is_independent(s) { v.on_trained_lot(v.model_risk) } else { v.model_risk }) <= 0.02 * capital();
                if multiday_v2() && vs.iter().any(|v| v.pred.is_finite() && fits(v)) {
                    vs.retain(|v| fits(v));
                }
            } else if let Some(allowed) = allowed {
                vs.retain(|v| allowed.contains(&v.inst.as_str()));
            }
            if vs.is_empty() {
                if (mode == "naked_sell" || mode == "naked_buy") && conf.get("mode").is_some() && c.piece == "multiday" {
                    self.decide(
                        ctx,
                        &s.id,
                        c.piece,
                        &format!(
                            "{}: no single {} option qualifies (its premium is too small for the stop and a 2R target)",
                            c.rule,
                            if mode == "naked_sell" { "sold" } else { "bought" }
                        ),
                    )?;
                }
                continue;
            }
            let mut v = vs[0];
            for x in &vs[1..] {
                if x.pred > v.pred {
                    v = x;
                }
            }
            let side = v.side.unwrap_or(c.side);
            let mut label = format!("{} {}", c.rule, if side > 0 { "up" } else if side < 0 { "down" } else { "" }).trim().to_string();
            if c.piece == "intraday" && (c.style == "btst" || c.style == "swing") {
                label += if c.style == "btst" { " (next-day hold)" } else { " (multi-day hold)" };
            }
            let mut what = inst_name(&v.inst);
            if c.piece != "multiday" {
                what += &format!(" {}R{}", format_g(v.target_r), if v.trail == Some(true) { " trailing" } else { "" });
            }
            let bar = conf_bar(conf);
            let pred_text = fmt(v.pred, "+.2f");
            let under = if c.piece == "multiday" { v.pred <= bar } else { v.pred < bar };
            if under {
                self.decide(ctx, &s.id, c.piece, &format!("{label}: best {what} expects {pred_text}R, under the {}R bar", format_g(bar)))?;
                continue;
            }
            let cs = Cand { side, ..(*c).clone() };
            let (lots, why) = self.size(s, &cs, v, ctx)?;
            if lots < 1 {
                self.decide(ctx, &s.id, c.piece, &format!("{label}: {what} expects {pred_text}R, not taken: {why}"))?;
                continue;
            }
            let advice = self.chart_advice(ctx, side, v);
            if let Some(a) = advice.as_ref().filter(|a| a.verdict == "skip" && has_chart_filter(s)) {
                self.log_advice(ctx, s, c.piece, None, &label, side, &v.inst, a, "skipped")?;
                self.decide(ctx, &s.id, c.piece, &format!("{label}: {what} expects {pred_text}R, skipped: {}", a.text))?;
                continue;
            }
            let model = match c.piece {
                "intraday" => "intraday trade model",
                "btst" => "BTST model",
                "multiday" => "multi-day model",
                _ => "BTST v2 model",
            };
            let m1 = ctx.m1();
            let n = vs.len();
            let why = if is_independent(s) {
                format!(
                    "{label} at {}: the {model} compared {n} choice{} this book may take and expected {pred_text}R from {what} \
                     (bar {}R); {lots} lot{}: 2% of this book's own capital at risk (at least one lot), loss at the stop Rs {}, \
                     margin Rs {} (not checked for this independent book). {} {}, VIX {}.",
                    from_minutes(m1.ts[ctx.i]).format("%H:%M"),
                    if n != 1 { "s" } else { "" },
                    format_g(bar),
                    plural(lots),
                    fmt(v.risk * lots as f64, ",.0f"),
                    fmt(v.margin * lots as f64, ",.0f"),
                    dcore::underlyings::active().spoken(),
                    fmt(ctx.spot, ",.1f"),
                    fmt(ctx.vix, ".1f"),
                )
            } else {
                format!(
                "{label} at {}: the {model} compared {n} choice{} this book may take and expected {pred_text}R from {what} \
                 (bar {}R); {lots} lot{} so the loss at the stop, Rs {}, stays within the risk per trade and the margin, Rs \
                 {}, within the capital left. {} {}, VIX {}.",
                from_minutes(m1.ts[ctx.i]).format("%H:%M"),
                if n != 1 { "s" } else { "" },
                format_g(bar),
                plural(lots),
                fmt(v.risk * lots as f64, ",.0f"),
                fmt(v.margin * lots as f64, ",.0f"),
                dcore::underlyings::active().spoken(),
                fmt(ctx.spot, ",.1f"),
                fmt(ctx.vix, ".1f"),
            )
            };
            let mut row = self.open(s, &cs, v, lots, ctx, &why, n as i64)?;
            if let Some(a) = &advice {
                let id = row.get("id").and_then(|v| v.as_i64());
                let acted = if has_chart_filter(s) { "taken" } else { "logged only" };
                self.log_advice(ctx, s, c.piece, id, &label, side, &v.inst, a, acted)?;
                let text = format!("{}; {}", a.text, crate::chart_live::REVIEWER_NOTE);
                if let Some(id) = id {
                    self.conn.lock().execute("UPDATE live_trades SET advice = ? WHERE id = ?", rusqlite::params![text, id])?;
                }
                row.insert("advice".into(), json!(text));
            }
            opened.push(row);
            self.decide(ctx, &s.id, c.piece, &format!("{label}: opened {what}, {lots} lot{}, expects {pred_text}R", plural(lots)))?;
        }
        Ok(opened)
    }

    /// Lots for a trade: the book's own sizing, then the day rules (profit stop, daily and monthly loss limits),
    /// except for Profiles 1 to 5 (see [`day_rules_apply`]).
    pub fn size(&self, s: &Sim, c: &Cand, v: &Variant, ctx: &Ctx) -> PyResult<(i64, String)> {
        let (lots, why) = self.size_by_book(s, c, v, ctx)?;
        if lots < 1 || python_rules() || !day_rules_apply(s.profile) {
            return Ok((lots, why));
        }
        let dir = self.shared_dir.clone().unwrap_or_else(|| misc::day_rules::shared_dir(&self.cfg.sqlite_path));
        let rules = misc::day_rules::cached(&dir);
        if !rules.enabled {
            return Ok((lots, why));
        }
        let pnl = self.book_pnl(&s.id, ctx.today)?;
        let overnight = c.piece != "intraday" || matches!(c.style.as_str(), "btst" | "swing" | "neutral") || c.style == V2_STYLE;
        let verdict = rules.check(pnl, lots, v.risk, overnight);
        Ok(match verdict.why {
            None => (lots, why),
            Some(note) if verdict.lots < 1 => (0, note),
            Some(note) => {
                self.decide(ctx, &s.id, c.piece, &note)?;
                (verdict.lots, why)
            }
        })
    }

    /// A book's P&L today and this month, for the day rules: realised P&L of trades closed today (this month), the
    /// open P&L of trades opened today (this month) and only the open losses of older ones.
    pub fn book_pnl(&self, sim: &str, today: NaiveDate) -> PyResult<misc::day_rules::BookPnl> {
        use chrono::Datelike;
        let month_start = NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today);
        let lo = combine(month_start, NaiveTime::MIN, &self.cfg).timestamp();
        let rows = self.rows("sim = ? AND (status = 'open' OR exit_ts >= ?)", &[json!(sim), json!(lo)])?;
        let day_of = |r: &Row, k: &str| match r.get(k).and_then(|x| x.as_i64()) {
            Some(t) if t != 0 => Some(ist(t).date()),
            _ => None,
        };
        let trades: Vec<misc::day_rules::TradePnl> = rows
            .iter()
            .map(|r| {
                let open = rs(r, "status") == "open";
                misc::day_rules::TradePnl {
                    opened: day_of(r, "entry_ts").unwrap_or(today),
                    closed: if open { None } else { day_of(r, "exit_ts") },
                    pnl: rf0(r, if open { "mark" } else { "net" }),
                }
            })
            .collect();
        Ok(misc::day_rules::book_pnl(&trades, today))
    }

    /// Every profile book's trades added up (`view` gives the same numbers book by book). The copies the trade manager
    /// is compared with belong to no book, so they do not count.
    pub fn fno_totals(&self, today: NaiveDate) -> PyResult<misc::portfolio_risk::FnoTotals> {
        let mut t = misc::portfolio_risk::FnoTotals::default();
        for r in self.rows("1=1", &[])?.iter().filter(|r| self.sims.iter().any(|s| s.id == rs(r, "sim"))) {
            match rs(r, "status") {
                "open" => {
                    t.open += 1;
                    t.open_pnl += rf0(r, "mark");
                }
                "closed" => t.close(rf0(r, "net"), matches!(ri(r, "exit_ts"), Some(x) if x != 0 && ist(x).date() == today)),
                _ => {}
            }
        }
        Ok(t)
    }

    /// Greeks and margin of each book's open trades, for the risk view across desks. Each leg is priced with
    /// Black-76 at `spot`: at the IV the chain shows for it (or the IV of its mid price), else the VIX.
    pub fn risk_books(&self, now: &Dt, spot: f64, frame: Option<&ChainFrame>, vix: f64) -> PyResult<Vec<misc::portfolio_risk::BookRisk>> {
        use misc::portfolio_risk::{BookRisk, Exposure};
        let rows = self.rows("status = 'open'", &[])?;
        let mut out: Vec<BookRisk> = vec![];
        for s in &self.sims {
            let mine: Vec<&Row> = rows.iter().filter(|r| rs(r, "sim") == s.id).collect();
            if mine.is_empty() {
                continue;
            }
            let mut e = Exposure::default();
            for r in mine {
                e.positions += 1;
                e.margin += rf0(r, "margin");
                let legs: Vec<Value> = r.get("legs").and_then(Value::as_str).and_then(|t| serde_json::from_str(t).ok()).unwrap_or_default();
                for g in &legs {
                    let q = g.get("q").and_then(Value::as_i64).unwrap_or(0) as f64;
                    let x = g.get("x").and_then(Value::as_f64).unwrap_or(f64::NAN);
                    let kind = match g.get("k").and_then(Value::as_str) {
                        Some("CE") => Kind::Upper,
                        Some("PE") => Kind::Lower,
                        _ => continue,
                    };
                    let Some(exp) = g.get("e").and_then(Value::as_str).and_then(|t| NaiveDate::parse_from_str(t, "%Y-%m-%d").ok()) else { continue };
                    if q == 0.0 || !x.is_finite() || !(spot > 0.0) {
                        continue;
                    }
                    let tau = dcore::clock::tau_years(now, exp, &self.cfg);
                    let rate = self.cfg.carry_rate;
                    let fwd = spot * (rate * tau.max(0.0)).exp();
                    let row = frame.and_then(|f| f.lookup(exp, x, kind));
                    let mut iv = row.map(|r| r.iv).unwrap_or(f64::NAN);
                    if !(iv.is_finite() && iv > 0.0) && tau > 0.0 {
                        if let Some(mid) = row.map(|r| r.mid()).filter(|m| m.is_finite() && *m > 0.0) {
                            iv = quant::pricing::solve_iv(mid, fwd, x, tau, rate, kind);
                        }
                    }
                    if !(iv.is_finite() && iv > 0.0) {
                        iv = (if vix.is_finite() && vix > 0.0 { vix } else { 15.0 }) / 100.0;
                    }
                    let gr = quant::pricing::black_76_greeks(fwd, x, tau.max(0.0), iv, rate, kind, self.cfg.year_days);
                    e.delta += gr.delta * q;
                    e.gamma += gr.gamma * q;
                    e.theta += gr.theta * q;
                    e.vega += gr.vega * q;
                }
            }
            out.push(BookRisk {
                source: "algo".into(),
                book: format!("{} ({})", s.name, s.id),
                underlying: dcore::underlyings::active().fo_symbol.to_string(),
                spot,
                exposure: e,
            });
        }
        Ok(out)
    }

    fn size_by_book(&self, s: &Sim, c: &Cand, v: &Variant, ctx: &Ctx) -> PyResult<(i64, String)> {
        if is_independent(s) {
            // An independent book (Profile 5) takes every trade its model picks: 2% of its own capital at risk,
            // never less than one lot, and no margin, capital-in-use or risk-book refusals.
            let lots = if v.risk > 0.0 && v.risk.is_finite() { py_floordiv(0.02 * capital(), v.risk) as i64 } else { 1 };
            return Ok((lots.max(1), String::new()));
        }
        let mine = self.rows("sim = ? AND status = 'open'", &[json!(s.id)])?;
        let used = py_sum(mine.iter().map(|r| rf0(r, "margin")));
        let floordiv = |a: f64, b: f64| py_floordiv(a, b) as i64;
        let mut lots;
        if s.user_limits || c.piece == "intraday" {
            let limits = if s.user_limits {
                RiskLimits::default()
            } else {
                RiskLimits {
                    max_intraday_trades: 1_000_000,
                    max_btst_trades: 1_000_000,
                    max_multiday_open: 1_000_000,
                    max_intraday_open: 1_000_000,
                    max_btst_open: 1_000_000,
                    max_daily_loss: 10.0,
                    max_weekly_loss: 10.0,
                    pause_drawdown: 10.0,
                    event_min_importance: 99,
                    ..RiskLimits::default()
                }
            };
            let plan = self.plan(c, v);
            let mut book = self.book(s, ctx, limits)?;
            if !s.user_limits {
                book.open_margins = mine.iter().map(|r| rf0(r, "margin")).collect();
            }
            let plans = [plan];
            let none: [EventTime; 0] = [];
            let (chosen, reasons) = choose(&plans, &mut book, ctx.naive, if s.user_limits { ctx.events } else { &none });
            if chosen.is_none() {
                return Ok((0, reasons.first().map(|r| r.1.clone()).unwrap_or_else(|| "refused by the risk book".into())));
            }
            lots = book.lots(&plans[0]);
        } else if c.piece == "btst" || c.piece == "btst2" {
            lots = if v.risk > 0.0 { floordiv(0.02 * capital(), v.risk) } else { 0 };
            if lots < 1 && !python_rules() && v.risk > 0.0 {
                if v.risk > BTST_ONE_LOT_RISK * capital() {
                    return Ok((0, over_risk(v.risk, BTST_ONE_LOT_RISK)));
                }
                lots = 1;
            }
            lots = lots.min(floordiv(capital(), py_max(v.margin, 1.0)));
        } else {
            lots = if v.risk > 0.0 { floordiv(0.02 * capital(), v.risk) } else { 0 };
            if lots < 1 && !python_rules() && v.risk > 0.0 {
                return Ok((0, over_risk(v.risk, 0.02)));
            }
            if lots as f64 * v.margin + used > capital() && v.margin > 0.0 {
                lots = floordiv(capital() - used, v.margin);
                if lots < 1 && !python_rules() {
                    return Ok((0, format!(
                        "one lot needs Rs {} of margin and Rs {} of the Rs {} is free",
                        fmt(v.margin, ",.0f"), fmt(py_max(capital() - used, 0.0), ",.0f"), fmt(capital(), ",.0f")
                    )));
                }
            }
        }
        if lots < 1 {
            return Ok((0, "one lot would risk more than the risk per trade or the margin is not there".into()));
        }
        if s.user_limits {
            return Ok((lots, String::new()));
        }
        let Some(per_day) = s.per_day else {
            // no count limits: only margin within the book's own capital
            if c.piece != "intraday" && used + lots as f64 * v.margin > capital() {
                lots = if v.margin > 0.0 { floordiv(capital() - used, v.margin) } else { 0 };
            }
            return Ok(if lots >= 1 { (lots, String::new()) } else { (0, "not enough margin left with the open positions".into()) });
        };
        let lo = ctx.at(ctx.today, NaiveTime::MIN);
        let today = self.rows("sim = ? AND entry_ts >= ?", &[json!(s.id), json!(lo)])?;
        if today.len() as i64 >= per_day {
            return Ok((0, format!("already {per_day} trade{} today", plural(per_day))));
        }
        if c.piece == "intraday" && mine.iter().any(|r| rs(r, "piece") == "intraday") {
            return Ok((0, "an intraday-model position is already open".into()));
        }
        if c.piece == "multiday" {
            let md_open = s.md_open.unwrap_or(0);
            if mine.iter().filter(|r| rs(r, "piece") == "multiday").count() as i64 >= md_open {
                return Ok((0, format!("{md_open} multi-day position{} already open", plural(md_open))));
            }
        }
        if (c.piece == "btst" || c.piece == "btst2") && today.iter().any(|r| rs(r, "piece") == c.piece) {
            return Ok((0, "today's BTST is already taken".into()));
        }
        if used + lots as f64 * v.margin > capital() {
            return Ok((0, "not enough margin left with the open positions".into()));
        }
        Ok((lots, String::new()))
    }

    fn plan(&self, c: &Cand, v: &Variant) -> TradePlan {
        let legs = &v.legs;
        let prem = match v.inst.as_str() {
            "buy" => legs[0].fill,
            "debit_spread" => legs[0].fill - legs[1].fill,
            _ => 0.0,
        };
        let style = if c.style == "neutral" {
            "swing"
        } else if c.style == V2_STYLE {
            "btst"
        } else {
            c.style.as_str()
        };
        TradePlan {
            source: c.rule.clone(),
            style: style.to_string(),
            side: c.side,
            buying: v.inst == "buy" || v.inst == "debit_spread",
            premium: prem,
            loss_per_unit: v.risk / v.lot as f64,
            gain_per_unit: v.rr * v.risk / v.lot as f64,
            lot_size: v.lot,
            margin_per_lot: v.margin,
            expected_r: v.pred,
            until: Some(ist(c.last_ts)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open(&self, s: &Sim, c: &Cand, v: &Variant, lots: i64, ctx: &Ctx, why: &str, choices: i64) -> PyResult<Row> {
        let u = ctx.spot;
        let side = c.side;
        let kind = if c.piece == "multiday" {
            "strategy"
        } else if c.style == "neutral" {
            "neutral"
        } else {
            "directional"
        };
        let legs = Value::Array(v.legs.iter().map(|g| g.stored(lots, v.lot)).collect());
        let now_ts = ctx.now.timestamp();
        let lf = lots as f64;
        let mut row = Row::new();
        let mut put = |k: &str, x: Value| {
            row.insert(k.to_string(), x);
        };
        put("sim", json!(s.id));
        put("piece", json!(c.piece));
        put("style", json!(c.style));
        put("kind", json!(kind));
        put("side", json!(side));
        put("name", json!(v.inst));
        put("signal", json!(c.rule));
        put("legs", json!(py_dumps(&legs, None)));
        put("lots", json!(lots));
        put("entry_ts", json!(now_ts));
        put("spot_in", fnum(u));
        put("risk", fnum(v.risk * lf));
        put("margin", fnum(v.margin * lf));
        put("pred", fnum(v.pred));
        put("target_r", fnum(v.target_r));
        put("trail", json!(v.trail.unwrap_or(false) as i64));
        put("tshare", v.tshare.map(fnum).unwrap_or(Value::Null));
        put("expiry", json!(date_iso(v.expiry)));
        put("last_ts", json!(c.last_ts));
        put("checked_ts", json!(now_ts - 60));
        put("mark", json!(0.0));
        put("status", json!("open"));
        put("best", fnum(u));
        put("atr", fnum(c.atr));
        put("mfe", json!(0.0));
        put("mae", json!(0.0));
        put("why_in", json!(why));
        put("choices", json!(choices));
        put("vix_in", fnum(ctx.vix));
        if kind == "directional" {
            let dist = c.stop_atr * c.atr;
            put("stop", fnum(u - side as f64 * dist));
            put("target", fnum(u + side as f64 * v.target_r * dist));
            put("stop_dist", fnum(dist));
            if v.legs.len() == 1 {
                let mid0 = v.legs[0].mid0;
                put("prem_stop", fnum(if v.legs[0].q > 0 { mid0 * 0.5 } else { mid0 * 2.0 }));
            }
        } else if kind == "neutral" {
            put("pnl_target", fnum(v.pnl_target * lf));
            put("pnl_stop", fnum(-v.risk * lf));
        } else {
            put("pnl_target", fnum(v.pnl_target * lf));
            put("pnl_stop", fnum(-v.risk * lf));
            put("costs_in", fnum(v.costs * lf));
        }
        let id = self.insert(&row)?;
        if kind == "strategy" && self.manager && manager_profile(s.profile) {
            let mut twin = row.clone();
            twin.insert("sim".into(), json!(format!("{}{TWIN}", s.id)));
            twin.insert("twin".into(), json!(id));
            self.insert(&twin)?;
        }
        row.insert("id".into(), json!(id));
        let stored: Vec<Map<String, Value>> = v.legs.iter().filter_map(|g| g.stored(lots, v.lot).as_object().cloned()).collect();
        self.record_fills(&s.id, id, "entry", c.piece, &stored, "mid0", "in", false, ctx);
        Ok(row)
    }

    fn insert(&self, row: &Row) -> PyResult<i64> {
        let cols: Vec<&str> = row.keys().map(|k| k.as_str()).collect();
        let sql = format!("INSERT INTO live_trades ({}) VALUES ({})", cols.join(", "), vec!["?"; cols.len()].join(", "));
        let params: Vec<rusqlite::types::Value> = row.values().map(json_sql).collect();
        let conn = self.conn.lock();
        conn.execute(&sql, rusqlite::params_from_iter(params))?;
        Ok(conn.last_insert_rowid())
    }

    /// Carries out what the trade manager decided at a look, on a multi-day trade of a profile that has it. A close is
    /// asked for and filled by the next exit check, at the prices of that moment. A stop only moves up, a target only
    /// moves away when a profit is locked. Returns whether anything changed.
    pub fn act(&self, look: &master::watch::Look, now: &Dt) -> PyResult<bool> {
        use master::Act;
        if !self.manager || look.act == Act::Hold || !manager_profile(profile_of(&look.book)) {
            return Ok(false);
        }
        let rows = self.rows(&format!("id = ? AND status = 'open' AND kind = 'strategy' AND {REAL}"), &[json!(look.trade)])?;
        let Some(r) = rows.first() else { return Ok(false) };
        let (floor, goal, risk) = (floor_of(r), rf(r, "pnl_target").unwrap_or(f64::NAN), rf(r, "risk").unwrap_or(f64::NAN));
        // the row may have moved since the look was taken: the limits are checked against it again
        let act = master::allowed(look.act, floor, goal);
        let mut m = managed(r).unwrap_or_else(|| json!({"acts": []}));
        let mut upd: Vec<(&str, Value)> = vec![];
        match act {
            Act::Hold => return Ok(false),
            Act::Exit | Act::ExitForTheNight => {
                m["leave"] = json!({"reason": if act == Act::Exit { "manager" } else { "manager_night" }, "ts": now.timestamp()});
            }
            Act::Stop(x) => upd.extend([("pnl_stop", fnum(x)), ("moved", json!(1))]),
            Act::Target(x) => upd.push(("pnl_target", fnum(x))),
            Act::Run(x) if risk > 0.0 => upd.extend([("pnl_stop", fnum(x)), ("moved", json!(1)), ("pnl_target", fnum(goal + risk))]),
            Act::Run(_) => return Ok(false),
        }
        let text = master::Advice { act, chances: look.chances }.text();
        if let Some(a) = m["acts"].as_array_mut() {
            a.push(json!({"at": now.format("%Y-%m-%d %H:%M").to_string(), "text": text, "pnl": look.pnl.round()}));
        }
        upd.push(("manager", json!(m.to_string())));
        self.update(&r["id"], &upd)?;
        self.conn.lock().execute(
            "INSERT INTO live_decisions (ts, sim, piece, text) VALUES (?, ?, ?, ?)",
            rusqlite::params![now.timestamp(), look.book, "manager", format!("trade manager, trade {}: {text}", look.trade)],
        )?;
        Ok(true)
    }

    /// Fill tracking (`dcore::fills`): one record per leg, the price the decision used (`expected_key`) against the
    /// price booked (`filled_key`), with the chain's bid and ask now. A leg's order is a buy when it adds to the
    /// leg's quantity (`q` > 0 on entry, `q` < 0 on exit). Never fails the trade.
    #[allow(clippy::too_many_arguments)]
    fn record_fills(
        &self,
        book: &str,
        trade: i64,
        phase: &str,
        reason: &str,
        legs: &[Map<String, Value>],
        expected_key: &str,
        filled_key: &str,
        stop: bool,
        ctx: &Ctx,
    ) {
        if book.ends_with(TWIN) {
            return; // a copy of a trade has no orders of its own
        }
        let underlying = dcore::underlyings::active().key.to_string();
        let mut fills = Vec::with_capacity(legs.len());
        for g in legs {
            let q = gf(g, "q");
            let filled = gf(g, filled_key);
            if !q.is_finite() || q == 0.0 || !filled.is_finite() {
                continue;
            }
            let side: i64 = if (q > 0.0) == (phase == "entry") { 1 } else { -1 };
            let kind = g.get("k").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let expiry = g.get("e").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let strike = gf(g, "x");
            let live = dcore::clock::parse_date(&expiry).filter(|e| *e >= ctx.today);
            let quote = live.and_then(|e| self.price(ctx, e, strike, kind == "CE"));
            let (mid, bid, ask) = match quote {
                Some(q) => (q.mid, q.bid, q.ask),
                None => (f64::NAN, f64::NAN, f64::NAN),
            };
            let expected = gf(g, expected_key);
            fills.push(dcore::fills::Fill {
                ts: ctx.now.timestamp(),
                underlying: underlying.clone(),
                book: book.to_string(),
                source: dcore::fills::PAPER.to_string(),
                trade: trade.to_string(),
                phase: phase.to_string(),
                reason: reason.to_string(),
                kind,
                strike,
                expiry,
                side,
                qty: q.abs().round() as i64,
                expected,
                mid,
                bid,
                ask,
                filled,
                model_slip: (filled - expected) * side as f64,
                stop,
            });
        }
        if !fills.is_empty() {
            dcore::fills::record_or_log(&self.conn.lock(), &fills);
        }
    }

    /// An option's price now: from the chain the models read, or for a trade already open on a strike the index has moved
    /// away from, from [`LiveSims::held`]. Entries see the chain alone.
    pub(crate) fn price(&self, ctx: &Ctx, e: NaiveDate, x: f64, call: bool) -> Option<Quote> {
        (ctx.quote)(e, x, call).filter(|q| q.mid.is_finite()).or_else(|| self.held.get(&crate::catch_up::contract(e, x, call)).copied())
    }

    // -- exits
    pub(crate) fn value(&self, legs: &mut [Map<String, Value>], ctx: &Ctx, at_expiry: bool) -> Option<f64> {
        let mut total = 0.0;
        for g in legs.iter_mut() {
            let e = dcore::clock::parse_date(g.get("e").and_then(|v| v.as_str()).unwrap_or(""))?;
            let (x, call) = (gf(g, "x"), g.get("k").and_then(|v| v.as_str()) == Some("CE"));
            let px = if ctx.today > e || (at_expiry && ctx.today == e) {
                if call {
                    py_max(ctx.spot - x, 0.0)
                } else {
                    py_max(x - ctx.spot, 0.0)
                }
            } else {
                self.price(ctx, e, x, call)?.mid
            };
            g.insert("now".into(), fnum(px));
            total += gf(g, "q") * (px - gf(g, "in"));
        }
        Some(total)
    }

    pub(crate) fn update(&self, id: &Value, upd: &[(&str, Value)]) -> PyResult<()> {
        let sets: Vec<String> = upd.iter().map(|(k, _)| format!("{k} = ?")).collect();
        let mut params: Vec<rusqlite::types::Value> = upd.iter().map(|(_, v)| json_sql(v)).collect();
        params.push(json_sql(id));
        self.conn.lock().execute(&format!("UPDATE live_trades SET {} WHERE id = ?", sets.join(", ")), rusqlite::params_from_iter(params))?;
        Ok(())
    }

    pub(crate) fn parse_legs(pos: &Row) -> PyResult<Vec<Map<String, Value>>> {
        let v: Value = serde_json::from_str(rs(pos, "legs")).map_err(|e| PyErr::new("JSONDecodeError", e.to_string()))?;
        Ok(match v {
            Value::Array(a) => a.into_iter().filter_map(|g| if let Value::Object(m) = g { Some(m) } else { None }).collect(),
            _ => vec![],
        })
    }

    /// After 15:28 an open position waits for the next session; only one whose planned time is over is still closed
    /// (its prices were missing until now).
    fn waits(pos: &Row, ctx: &Ctx) -> bool {
        after_last_minute(&ctx.now) && ctx.now.timestamp() < ri(pos, "last_ts").unwrap_or(0)
    }

    pub fn manage(&self, pos: &Row, ctx: &Ctx) -> PyResult<Option<Row>> {
        if Self::waits(pos, ctx) {
            return Ok(None);
        }
        let mut legs = Self::parse_legs(pos)?;
        let kind = rs(pos, "kind").to_string();
        let now_ts = ctx.now.timestamp();
        let v = self.value(&mut legs, ctx, false);
        let (mut reason, mut why): (Option<&str>, String) = (None, String::new());
        let mut crossed: Option<i64> = None;
        let mark0 = pos.get("mark").cloned().unwrap_or(Value::Null);
        let mut upd: Vec<(&str, Value)> = vec![("mark", v.map(fnum).unwrap_or(mark0.clone()))];
        if let Some(v) = v {
            upd.push(("mfe", fnum(py_max(rf0(pos, "mfe"), v))));
            upd.push(("mae", fnum(py_min(rf0(pos, "mae"), v))));
            upd.extend(seen(&legs, now_ts));
        }
        let fmt1 = |x: f64| fmt(x, ",.1f");
        let fmt0 = |x: f64| fmt(x, ",.0f");
        if kind == "directional" {
            let side = ri(pos, "side").unwrap_or(0);
            let sf = side as f64;
            let (mut stop, target) = (rf(pos, "stop").unwrap_or(f64::NAN), rf(pos, "target").unwrap_or(f64::NAN));
            let (mut best, mut moved) = (rf(pos, "best").unwrap_or(f64::NAN), rt(pos, "moved"));
            let m1 = ctx.m1();
            let checked = ri(pos, "checked_ts").unwrap_or(0);
            let entry_min = ri(pos, "entry_ts").unwrap_or(0).div_euclid(60) * 60;
            let last_ts = ri(pos, "last_ts").unwrap_or(0);
            for k in 0..m1.len() {
                let utc = utc_of_minute(m1.ts[k]);
                if !(utc > checked && utc >= entry_min) {
                    continue;
                }
                let hm_ = from_minutes(m1.ts[k]).format("%d %b %H:%M").to_string();
                crossed = Some(utc);
                if utc >= last_ts {
                    reason = Some("time");
                    why = format!("Time exit at {hm_}: the planned holding time ended.");
                    break;
                }
                if late_bar(m1.ts[k]) {
                    // a stop or target first crossed in the 15:28 or 15:29 minute is not filled there: the
                    // position waits for the next session (the strategy reviewer's last fill is 15:27)
                    continue;
                }
                if if side > 0 { m1.l[k] <= stop } else { m1.h[k] >= stop } {
                    reason = Some(if moved { "trail" } else { "stop" });
                    let lvl = if side > 0 { m1.l[k] } else { m1.h[k] };
                    why = format!(
                        "{}'s {} {} in the {hm_} minute crossed the {}stop {}.",
                        dcore::underlyings::active().spoken(),
                        if side > 0 { "low" } else { "high" },
                        fmt1(lvl),
                        if moved { "trailing " } else { "" },
                        fmt1(stop)
                    );
                    break;
                }
                if if side > 0 { m1.h[k] >= target } else { m1.l[k] <= target } {
                    reason = Some("target");
                    let lvl = if side > 0 { m1.h[k] } else { m1.l[k] };
                    why = format!(
                        "{}'s {} {} in the {hm_} minute reached the target {}.",
                        dcore::underlyings::active().spoken(),
                        if side > 0 { "high" } else { "low" },
                        fmt1(lvl),
                        fmt1(target)
                    );
                    break;
                }
                if rt(pos, "trail") {
                    // trail from the next bar on, as the backtest's previous-bar stop
                    best = if side > 0 { py_max(best, m1.h[k]) } else { py_min(best, m1.l[k]) };
                    if sf * (best - rf(pos, "spot_in").unwrap_or(f64::NAN)) >= TRAIL_AFTER * rf(pos, "stop_dist").unwrap_or(f64::NAN) {
                        let cand = best - sf * TRAIL_ATR * rf(pos, "atr").unwrap_or(f64::NAN);
                        if (side > 0 && cand > stop) || (side < 0 && cand < stop) {
                            stop = cand;
                            moved = true;
                        }
                    }
                }
            }
            if reason.is_none() {
                crossed = None;
            }
            upd.push(("stop", fnum(stop)));
            upd.push(("best", fnum(best)));
            upd.push(("moved", json!(moved as i64)));
            upd.push((
                "checked_ts",
                if m1.is_empty() { pos.get("checked_ts").cloned().unwrap_or(Value::Null) } else { json!(utc_of_minute(m1.ts[m1.len() - 1])) },
            ));
            if reason.is_none() && v.is_some() && rf(pos, "prem_stop").is_some() && legs.len() == 1 {
                let (px, q, ps) = (gf(&legs[0], "now"), gf(&legs[0], "q"), rf(pos, "prem_stop").unwrap_or(f64::NAN));
                if (q > 0.0 && px <= ps) || (q < 0.0 && px >= ps) {
                    reason = Some("premium_stop");
                    why = format!(
                        "The option's mid {} reached the premium stop {} ({} its entry mid).",
                        fmt(px, ".2f"),
                        fmt(ps, ".2f"),
                        if q > 0.0 { "half" } else { "twice" }
                    );
                }
            }
        } else if kind == "neutral" {
            if let Some(v) = v {
                let (ps, pt) = (rf(pos, "pnl_stop").unwrap_or(f64::NAN), rf(pos, "pnl_target").unwrap_or(f64::NAN));
                reason = if v <= ps {
                    Some("stop")
                } else if v >= pt {
                    Some("target")
                } else {
                    None
                };
                if let Some(r) = reason {
                    let lvl = if r == "stop" { ps } else { pt };
                    why = format!("The position's P and L at the mid, Rs {}, reached its {r} of Rs {}.", fmt0(v), fmt0(lvl));
                }
            }
        } else if kind == "strategy" {
            if let Some(v) = v {
                let armed = rt(pos, "armed");
                let floor = floor_of(pos);
                if v <= floor {
                    reason = Some(if armed && floor == 0.0 { "breakeven" } else { "stop" });
                    why = format!("The position's P and L at the mid, Rs {}, fell to its {}.", fmt0(v), floor_words(pos, floor));
                } else if !python_rules() && v >= rf(pos, "pnl_target").unwrap_or(f64::NAN) {
                    reason = Some("target");
                    why = format!(
                        "The position's P and L at the mid, Rs {}, reached its target of Rs {}.",
                        fmt0(v),
                        fmt0(rf(pos, "pnl_target").unwrap_or(f64::NAN))
                    );
                } else if let Some(l) = leave_of(pos, ctx.today) {
                    reason = Some(l);
                    why = leave_words(pos, l, v);
                } else if ctx.now.time() >= close_step() && ri(pos, "entry_ts").unwrap_or(0) < ctx.at(ctx.today, close_step()) {
                    let expiry = dcore::clock::parse_date(rs(pos, "expiry")).ok_or_else(|| PyErr::value(format!("Invalid isoformat string: {}", py_repr_str(rs(pos, "expiry")))))?;
                    let pt = rf(pos, "pnl_target").unwrap_or(f64::NAN);
                    if ctx.today >= expiry {
                        reason = Some("expiry");
                        why = if python_rules() {
                            "Expiry day: closed at the close.".into()
                        } else {
                            "Time exit on expiry day: neither the target nor the stop was reached.".into()
                        };
                    } else if v >= pt {
                        reason = Some("target");
                        why = format!("At the close the P and L, Rs {}, was at or above the target of Rs {}.", fmt0(v), fmt0(pt));
                    } else if v >= MD_BE * rf(pos, "risk").unwrap_or(f64::NAN) {
                        upd.push(("armed", json!(1)));
                    }
                }
            }
        }
        if reason.is_none() && v.is_some() && all_at_one_rupee(&legs) {
            reason = Some("one_rupee");
            why = ONE_RUPEE_WHY.into();
        }
        if reason.is_none() && now_ts >= ri(pos, "last_ts").unwrap_or(0) {
            reason = Some(if kind == "strategy" { "expiry" } else { "time" });
            why = if kind != "strategy" { "The planned holding time ended.".into() } else { "Expiry: closed at the close.".into() };
        }
        if reason.is_some() && v.is_none() {
            upd = vec![("mark", mark0)]; // no price for a leg: try the same bars again next minute
        }
        match (reason, v) {
            (Some(r), Some(v)) => {
                let mut row = self.close(pos, legs, v, r, &why, ctx)?;
                if let Some(at) = crossed {
                    row.insert("late_at".into(), json!(at)); // for the report of a catch-up; not a column
                }
                Ok(Some(row))
            }
            _ => {
                self.update(&pos["id"], &upd)?;
                Ok(None)
            }
        }
    }

    pub(crate) fn close(&self, pos: &Row, mut legs: Vec<Map<String, Value>>, v: f64, reason: &str, why: &str, ctx: &Ctx) -> PyResult<Row> {
        let kind = rs(pos, "kind");
        let now_ts = ctx.now.timestamp();
        let stop_fill = matches!(reason, "stop" | "trail" | "premium_stop" | "breakeven");
        let (gross, costs);
        if kind == "strategy" {
            costs = rf0(pos, "costs_in");
            if python_rules() {
                let v_exit = self.value(&mut legs, ctx, reason == "expiry");
                gross = match v_exit {
                    Some(x) if x != 0.0 => x,
                    _ => v,
                };
                for g in legs.iter_mut() {
                    let now = g.get("now").cloned().unwrap_or(Value::Null);
                    g.insert("out".into(), now);
                }
            } else {
                // the mids `v` was read at; a sold option is never bought back below Rs 1
                let mut gr = 0.0;
                for g in legs.iter_mut() {
                    let q = gf(g, "q");
                    let out = if q < 0.0 { py_max(gf(g, "now"), MIN_EXIT_PRICE) } else { gf(g, "now") };
                    g.insert("out".into(), fnum(out));
                    gr += q * (out - gf(g, "in"));
                }
                gross = gr;
            }
        } else {
            let (mut gr, mut co) = (0.0, 0.0);
            for g in legs.iter_mut() {
                let q = gf(g, "q");
                let least = if q < 0.0 && !python_rules() { MIN_EXIT_PRICE } else { 0.05 };
                let out = DEFAULT_SLIPPAGE.fill(py_max(gf(g, "now"), least), q < 0.0, stop_fill);
                g.insert("out".into(), fnum(out));
                gr += q * (out - gf(g, "in"));
                co += DEFAULT_CHARGES.round_trip(gf(g, "in"), out, q.abs(), q > 0.0);
            }
            gross = gr;
            costs = co;
        }
        let net = gross - costs;
        let risk = rf(pos, "risk");
        let r = match risk {
            Some(x) if x != 0.0 => Some(net / x),
            _ => None,
        };
        let why = format!(
            "{why} Filled at the {} mid{}; {} {}.",
            ctx.now.format("%H:%M:%S"),
            if stop_fill { " with stop slippage" } else { "" },
            dcore::underlyings::active().spoken(),
            fmt(ctx.spot, ",.1f")
        );
        let trade = pos.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
        self.record_fills(rs(pos, "sim"), trade, "exit", reason, &legs, "now", "out", stop_fill, ctx);
        let legs_json = py_dumps(&Value::Array(legs.into_iter().map(Value::Object).collect()), None);
        let mfe = py_max(rf0(pos, "mfe"), gross);
        let mae = py_min(rf0(pos, "mae"), gross);
        let params: Vec<rusqlite::types::Value> = [
            json!(now_ts),
            fnum(ctx.spot),
            json!(reason),
            fnum(gross),
            fnum(costs),
            fnum(net),
            r.map(fnum).unwrap_or(Value::Null),
            fnum(gross),
            json!(legs_json),
            json!(why.trim()),
            fnum(mfe),
            fnum(mae),
            pos["id"].clone(),
        ]
        .iter()
        .map(json_sql)
        .collect();
        self.conn.lock().execute(
            "UPDATE live_trades SET status = 'closed', exit_ts = ?, spot_out = ?, reason = ?, gross = ?, costs = ?, net = ?, \
             r = ?, mark = ?, legs = ?, why_out = ?, mfe = ?, mae = ? WHERE id = ?",
            rusqlite::params_from_iter(params),
        )?;
        let mut out = pos.clone();
        out.insert("status".into(), json!("closed"));
        out.insert("reason".into(), json!(reason));
        out.insert("net".into(), fnum(net));
        out.insert("r".into(), r.map(fnum).unwrap_or(Value::Null));
        Ok(out)
    }

    /// What the open trades are worth on prices that go on after the last order (15:30 to 15:45): the mark alone. No stop,
    /// target or trail is looked at, and a trade whose option expired today keeps its value of the close.
    pub fn revalue(&self, ctx: &Ctx) -> PyResult<usize> {
        let mut n = 0;
        for pos in self.rows("status = 'open'", &[])? {
            let mut legs = Self::parse_legs(&pos)?;
            let ends = |g: &Map<String, Value>| g.get("e").and_then(Value::as_str).and_then(dcore::clock::parse_date).is_none_or(|e| e <= ctx.today);
            if legs.is_empty() || legs.iter().any(ends) {
                continue;
            }
            if let Some(v) = self.value(&mut legs, ctx, false).filter(|v| v.is_finite()) {
                let mut upd = vec![("mark", fnum(v))];
                upd.extend(seen(&legs, ctx.now.timestamp()));
                self.update(&pos["id"], &upd)?;
                n += 1;
            }
        }
        Ok(n)
    }

    // -- the exit check halfway through each minute (live Nifty price and live chain; no new candle, no entries)
    pub fn check_exits(&self, ctx: &Ctx) -> PyResult<Vec<Row>> {
        let mut closed = vec![];
        for pos in self.rows("status = 'open'", &[])? {
            match self.quick(&pos, ctx) {
                Ok(Some(got)) if !is_twin(&got) => closed.push(got),
                Ok(_) => {}
                Err(err) => log::error!("live sims: half-minute exit check failed for trade {}: {}", pos["id"], err.described()),
            }
        }
        Ok(closed)
    }

    fn quick(&self, pos: &Row, ctx: &Ctx) -> PyResult<Option<Row>> {
        if Self::waits(pos, ctx) {
            return Ok(None);
        }
        let mut legs = Self::parse_legs(pos)?;
        let kind = rs(pos, "kind").to_string();
        // options that expired while the desk was off are settled by the step, at that day's close
        let gone = |g: &Map<String, Value>| g.get("e").and_then(Value::as_str).and_then(dcore::clock::parse_date).is_some_and(|e| e < ctx.today);
        if !python_rules() && legs.iter().any(gone) {
            return Ok(None);
        }
        let Some(v) = self.value(&mut legs, ctx, false) else { return Ok(None) };
        let hms = ctx.now.format("%H:%M:%S").to_string();
        let (mut reason, mut why): (Option<&str>, String) = (None, String::new());
        let fmt0 = |x: f64| fmt(x, ",.0f");
        if kind == "directional" {
            let side = ri(pos, "side").unwrap_or(0);
            let (stop, target, u) = (rf(pos, "stop").unwrap_or(f64::NAN), rf(pos, "target").unwrap_or(f64::NAN), ctx.spot);
            let moved = rt(pos, "moved");
            if if side > 0 { u <= stop } else { u >= stop } {
                reason = Some(if moved { "trail" } else { "stop" });
                why = format!("{} {} at {hms} crossed the {}stop {}.", dcore::underlyings::active().spoken(), fmt(u, ",.1f"), if moved { "trailing " } else { "" }, fmt(stop, ",.1f"));
            } else if if side > 0 { u >= target } else { u <= target } {
                reason = Some("target");
                why = format!("{} {} at {hms} reached the target {}.", dcore::underlyings::active().spoken(), fmt(u, ",.1f"), fmt(target, ",.1f"));
            } else if let (Some(ps), 1) = (rf(pos, "prem_stop"), legs.len()) {
                let (px, q) = (gf(&legs[0], "now"), gf(&legs[0], "q"));
                if (q > 0.0 && px <= ps) || (q < 0.0 && px >= ps) {
                    reason = Some("premium_stop");
                    why = format!("The option's mid {} at {hms} reached the premium stop {}.", fmt(px, ".2f"), fmt(ps, ".2f"));
                }
            }
        } else if kind == "neutral" {
            let (ps, pt) = (rf(pos, "pnl_stop").unwrap_or(f64::NAN), rf(pos, "pnl_target").unwrap_or(f64::NAN));
            if v <= ps || v >= pt {
                let r = if v <= ps { "stop" } else { "target" };
                reason = Some(r);
                let lvl = if r == "stop" { ps } else { pt };
                why = format!("The position's P and L at the mid, Rs {}, at {hms} reached its {r} of Rs {}.", fmt0(v), fmt0(lvl));
            }
        } else if kind == "strategy" {
            // the stop and the target; the time exit and the move to cost wait for the close
            let armed = rt(pos, "armed");
            let floor = floor_of(pos);
            if v <= floor {
                reason = Some(if armed && floor == 0.0 { "breakeven" } else { "stop" });
                why = format!("The position's P and L at the mid, Rs {}, at {hms} fell to its stop of Rs {}.", fmt0(v), fmt0(floor));
            } else if !python_rules() && v >= rf(pos, "pnl_target").unwrap_or(f64::NAN) {
                reason = Some("target");
                let pt = rf(pos, "pnl_target").unwrap_or(f64::NAN);
                why = format!("The position's P and L at the mid, Rs {}, at {hms} reached its target of Rs {}.", fmt0(v), fmt0(pt));
            } else if let Some(l) = leave_of(pos, ctx.today) {
                reason = Some(l);
                why = leave_words(pos, l, v);
            }
        }
        if reason.is_none() && all_at_one_rupee(&legs) {
            reason = Some("one_rupee");
            why = ONE_RUPEE_WHY.into();
        }
        let (mfe, mae) = (py_max(rf0(pos, "mfe"), v), py_min(rf0(pos, "mae"), v));
        let Some(r) = reason else {
            let mut upd = vec![("mark", fnum(v)), ("mfe", fnum(mfe)), ("mae", fnum(mae))];
            upd.extend(seen(&legs, ctx.now.timestamp()));
            self.update(&pos["id"], &upd)?;
            return Ok(None);
        };
        let mut pos = pos.clone();
        pos.insert("mfe".into(), fnum(mfe));
        pos.insert("mae".into(), fnum(mae));
        self.close(&pos, legs, v, r, &format!("{why} (half-minute check)"), ctx).map(Some)
    }

    fn sim(&self, sim_id: &str) -> Option<&Sim> {
        self.sims.iter().find(|x| x.id == sim_id)
    }

    // -- the book's full report (the Algo page's report view)
    pub fn report(&self, sim_id: &str, events: &Map<String, Value>, today: NaiveDate) -> PyResult<Value> {
        let s = self.sim(sim_id).ok_or_else(|| PyErr::value(format!("no simulator {}", py_repr_str(sim_id))))?;
        let copies = self.rows("sim = ?", &[json!(format!("{sim_id}{TWIN}"))])?;
        let twins: HashMap<i64, &Row> = copies.iter().filter_map(|r| Some((ri(r, "twin")?, r))).collect();
        let newest = newest_price(self.rows("status = 'open'", &[])?.iter());
        let mine = self.rows("sim = ?", &[json!(sim_id)])?;
        let repeats = crate::repeats::mark(mine.iter().filter(|_| !python_rules()));
        let trades: Vec<Value> = mine
            .iter()
            .map(|r| {
                let mut t = report_trade(r)?;
                crate::repeats::put(&mut t, ri(r, "id").and_then(|id| repeats.get(&id)));
                if let Some(at) = stale_since(r, newest) {
                    t["stale"] = json!(ist(at).format("%Y-%m-%d %H:%M").to_string());
                }
                if let Some(p) = ri(r, "id").and_then(|id| twins.get(&id)) {
                    t["plain"] = plain_json(p);
                }
                Ok(t)
            })
            .collect::<PyResult<_>>()?;
        let (days, dec) = {
            let conn = self.conn.lock();
            let mut st = conn.prepare("SELECT day FROM live_days ORDER BY day")?;
            let days: Vec<String> = st.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<_>>()?;
            let mut st = conn.prepare("SELECT ts, piece, text FROM live_decisions WHERE sim = ? ORDER BY ts DESC LIMIT 4000")?;
            let dec: Vec<(i64, Option<String>, Option<String>)> = st
                .query_map(rusqlite::params![sim_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?;
            (days, dec)
        };
        let mut sessions: BTreeSet<String> = days.into_iter().collect();
        for t in &trades {
            if let Some(d) = t["day"].as_str() {
                sessions.insert(d.to_string());
            }
        }
        let mut by_day = Map::new();
        for (ts, piece, text) in dec.iter().rev() {
            let when = ist(*ts);
            let entry = by_day.entry(date_iso(when.date())).or_insert_with(|| json!([]));
            if let Value::Array(a) = entry {
                a.push(json!({"time": when.format("%H:%M").to_string(), "piece": piece, "text": text}));
            }
        }
        let prof = PROFILES.get(&s.profile);
        let summary = prof.and_then(|p| p.get("summary")).cloned().unwrap_or_else(|| json!(""));
        let evs: Map<String, Value> = events.iter().filter(|(d, _)| sessions.contains(*d)).map(|(d, v)| (d.clone(), v.clone())).collect();
        Ok(json!({"id": s.id, "name": s.name, "profile": s.profile, "summary": summary,
                  "rules": rules_text(s), "pieces": s.pieces.keys().collect::<Vec<_>>(), "capital": capital(),
                  "today": date_iso(today), "sessions": sessions.into_iter().collect::<Vec<_>>(), "events": evs,
                  "trades": trades, "decisions": by_day,
                  "books": self.sims.iter().map(|x| json!({"id": x.id, "name": x.name})).collect::<Vec<_>>()}))
        .and_then(|mut v| {
            // the chart model's advice on this book's trades (logged since 21 Dec 2026; acted on only by Profile 6)
            let advice = self.advice_rows(Some(&s.id), 2000)?;
            if !advice.is_empty() {
                v["advice"] = json!(advice);
            }
            Ok(v)
        })
    }

    // -- page
    pub fn view(&self, today: NaiveDate) -> PyResult<Value> {
        let all_rows = self.rows("1=1", &[])?;
        type Decision = (i64, Option<String>, Option<String>, Option<String>);
        let dec: Vec<Decision> = {
            let conn = self.conn.lock();
            let mut st = conn.prepare("SELECT ts, sim, piece, text FROM live_decisions ORDER BY ts DESC LIMIT 400")?;
            let got = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?;
            got
        };
        let twins: HashMap<i64, &Row> = all_rows.iter().filter_map(|r| Some((ri(r, "twin")?, r))).collect();
        let newest = newest_price(all_rows.iter());
        let repeats = crate::repeats::mark(all_rows.iter().filter(|_| !python_rules()));
        let mut out = vec![];
        for s in &self.sims {
            let mine: Vec<&Row> = all_rows.iter().filter(|r| rs(r, "sim") == s.id).collect();
            let closed: Vec<&Row> = mine.iter().copied().filter(|r| rs(r, "status") == "closed").collect();
            let open_: Vec<&Row> = mine.iter().copied().filter(|r| rs(r, "status") == "open").collect();
            let nets: Vec<f64> = closed.iter().map(|r| rf0(r, "net")).collect();
            let dd = if nets.is_empty() {
                0.0
            } else {
                let eq = np_cumsum(&nets);
                let mut peak = 0.0f64;
                let mut worst = f64::INFINITY;
                for &e in &eq {
                    peak = dcore::num::np_maximum(peak, e);
                    let d = e - peak;
                    worst = dcore::num::np_minimum(worst, d);
                }
                worst
            };
            let day_net = py_sum(closed.iter().filter(|r| matches!(ri(r, "exit_ts"), Some(t) if t != 0 && ist(t).date() == today)).map(|r| rf0(r, "net")));
            let won = if nets.is_empty() {
                Value::Null
            } else {
                fnum(py_round(100.0 * nets.iter().filter(|n| **n > 0.0).count() as f64 / nets.len() as f64, 1))
            };
            let start = closed.len().saturating_sub(60);
            let mut card_of = |r: &&Row| -> PyResult<Value> {
                let mut c = card(r)?;
                crate::repeats::put(&mut c, ri(r, "id").and_then(|id| repeats.get(&id)));
                if let Some(at) = stale_since(r, newest) {
                    c["stale"] = json!(at);
                }
                if let Some(t) = r.get("id").and_then(Value::as_i64).and_then(|id| twins.get(&id)) {
                    c["plain"] = plain_json(t);
                }
                Ok(c)
            };
            let mut book = json!({
                "id": s.id, "profile": s.profile, "name": s.name, "rules": rules_text(s),
                "capital": capital(), "net": py_round_int(py_sum(nets.iter().copied())),
                "open_pnl": py_round_int(py_sum(open_.iter().map(|r| rf0(r, "mark")))),
                "today": py_round_int(day_net), "trades": closed.len(), "open": open_.len(),
                "won": won, "dd": py_round_int(dd),
                "positions": open_.iter().map(&mut card_of).collect::<PyResult<Vec<_>>>()?,
                "closed": closed[start..].iter().rev().map(&mut card_of).collect::<PyResult<Vec<_>>>()?,
                "decisions": dec.iter().filter(|d| d.1.as_deref() == Some(s.id.as_str())).take(40)
                    .map(|d| json!({"ts": d.0, "piece": d.2, "text": d.3})).collect::<Vec<_>>(),
            });
            if self.manager && manager_profile(s.profile) {
                book["manager"] = compare(&closed, &twins);
            }
            if let Some(v) = crate::repeats::split(&mine, &repeats) {
                book["repeats"] = v;
            }
            out.push(book);
        }
        let models = match &self.models {
            Some(m) => json!({"intraday": m.intraday.is_some(), "btst": m.btst.is_some(), "multiday": m.multiday.is_some(),
                              "btst2": m.btst2.is_some()}),
            None => Value::Null,
        };
        Ok(json!({"sims": out, "status": self.status, "models": models}))
    }
}

fn rnd(v: Option<&Value>, d: i32) -> Value {
    match v.and_then(|x| x.as_f64()) {
        Some(x) => fnum(py_round(x, d)),
        None => Value::Null,
    }
}

/// How the copy of a managed trade stands with today's exits.
fn plain_json(t: &Row) -> Value {
    let closed = rs(t, "status") == "closed";
    json!({"status": t.get("status"), "net": rnd(t.get(if closed { "net" } else { "mark" }), 0), "reason": t.get("reason"), "exit_ts": t.get("exit_ts")})
}

/// The book's managed trades that are over both ways: their total with the trade manager and with today's exits.
fn compare(closed: &[&Row], twins: &HashMap<i64, &Row>) -> Value {
    let (mut n, mut with, mut without, mut changed) = (0, 0.0, 0.0, 0);
    for r in closed {
        let Some(t) = ri(r, "id").and_then(|id| twins.get(&id)).filter(|t| rs(t, "status") == "closed") else { continue };
        n += 1;
        with += rf0(r, "net");
        without += rf0(t, "net");
        changed += i64::from(managed(r).is_some());
    }
    json!({"trades": n, "changed": changed, "with": py_round_int(with), "without": py_round_int(without)})
}

fn report_trade(r: &Row) -> PyResult<Value> {
    let legs = LiveSims::parse_legs(r)?;
    let buying = legs.iter().all(|g| gf(g, "q") > 0.0);
    let round2 = |g: &Map<String, Value>, k: &str| match g.get(k) {
        Some(v) if !v.is_null() => fnum(py_round(v.as_f64().unwrap_or(f64::NAN), 2)),
        _ => Value::Null,
    };
    let out_legs: Vec<Value> = legs
        .iter()
        .map(|g| {
            let q = gf(g, "q");
            json!({"side": if q > 0.0 { 1 } else { -1 }, "qty": (q as i64).abs(), "strike": g.get("x"), "kind": g.get("k"),
                   "expiry": g.get("e"), "in": fnum(py_round(gf(g, "in"), 2)), "out": round2(g, "out"), "now": round2(g, "now")})
        })
        .collect();
    let closed = rs(r, "status") == "closed";
    let stamp = |k: &str| match ri(r, k) {
        Some(t) if t != 0 => json!(ist(t).format("%Y-%m-%d %H:%M").to_string()),
        _ => Value::Null,
    };
    let entry = ist(ri(r, "entry_ts").unwrap_or(0));
    Ok(json!({"id": r.get("id"), "piece": r.get("piece"), "style": r.get("style"), "kind": r.get("kind"), "inst": r.get("name"),
              "name": inst_name(rs(r, "name")), "signal": r.get("signal"), "side": r.get("side"),
              "buying": buying, "status": r.get("status"), "day": date_iso(entry.date()),
              "entry": entry.format("%Y-%m-%d %H:%M").to_string(),
              "exit": stamp("exit_ts"), "out_by": stamp("last_ts"),
              "expiry": r.get("expiry"), "lots": r.get("lots"), "legs": out_legs, "spot_in": rnd(r.get("spot_in"), 1),
              "spot_out": rnd(r.get("spot_out"), 1), "stop": rnd(r.get("stop"), 1), "target": rnd(r.get("target"), 1),
              "moved": rt(r, "moved"), "pnl_stop": rnd(r.get("pnl_stop"), 0), "pnl_target": rnd(r.get("pnl_target"), 0),
              "armed": rt(r, "armed"), "target_r": r.get("target_r"), "trail": rt(r, "trail"), "tshare": r.get("tshare"),
              "risk": rnd(r.get("risk"), 0), "margin": rnd(r.get("margin"), 0), "pred": rnd(r.get("pred"), 3), "choices": r.get("choices"),
              "vix": rnd(r.get("vix_in"), 1), "reason": r.get("reason"),
              "why_in": r.get("why_in").filter(|v| truthy(v)).cloned().unwrap_or_else(|| json!("")),
              "why_out": r.get("why_out").filter(|v| truthy(v)).cloned().unwrap_or_else(|| json!("")),
              "gross": rnd(r.get("gross"), 0), "costs": rnd(r.get("costs"), 0),
              "net": if closed { rnd(r.get("net"), 0) } else { rnd(r.get("mark"), 0) }, "r": rnd(r.get("r"), 2),
              "mark": rnd(r.get("mark"), 0), "mfe": rnd(r.get("mfe"), 0), "mae": rnd(r.get("mae"), 0)}))
    .map(|mut v| {
        // the chart model's advice, logged on every profile since 21 Dec 2026 (absent on older trades)
        if let Some(a) = r.get("advice").filter(|a| truthy(a)) {
            v["advice"] = a.clone();
        }
        if let Some(m) = managed(r) {
            v["manager"] = m["acts"].clone();
        }
        v
    })
}

/// A stored leg's lots, by the lot its own trade was opened with (the exchange may have changed it since).
fn leg_lots(r: &Row, g: &Map<String, Value>) -> i64 {
    match g.get("mult").and_then(Value::as_i64).filter(|m| *m > 0) {
        Some(m) => (gf(g, "q").abs() / m as f64).round() as i64,
        // the other models' legs are one option a lot
        None => ri(r, "lots").unwrap_or(1),
    }
    .max(1)
}

fn card(r: &Row) -> PyResult<Value> {
    let legs = LiveSims::parse_legs(r)?;
    let legs: Vec<Value> = legs
        .iter()
        .map(|g| {
            let q = gf(g, "q");
            let e = g.get("e").and_then(|v| v.as_str()).unwrap_or("");
            json!({"leg": format!("{}{} {}{} {}", if q > 0.0 { "+" } else { "-" }, (q as i64).abs(), gf(g, "x") as i64,
                                   g.get("k").and_then(|v| v.as_str()).unwrap_or(""), e.get(5..).unwrap_or("")),
                   "in": fnum(py_round(gf(g, "in"), 2)),
                   "now": match g.get("now") { Some(v) if !v.is_null() => fnum(py_round(v.as_f64().unwrap_or(f64::NAN), 2)), _ => Value::Null },
                   // the leg as the order gateway takes it, to copy the trade to Groww or the simulator
                   "leg_spec": {"kind": if g.get("k").and_then(|v| v.as_str()) == Some("CE") { "U" } else { "L" },
                                "side": if q > 0.0 { "direct" } else { "inverse" }, "strike": g.get("x"), "expiry": e,
                                "qty": (q as i64).abs(), "lots": leg_lots(r, g)}})
        })
        .collect();
    let round_int = |k: &str| json!(py_round_int(rf0(r, k)));
    Ok(json!({"id": r.get("id"), "piece": r.get("piece"), "style": r.get("style"), "name": inst_name(rs(r, "name")),
              "signal": r.get("signal"), "side": r.get("side"), "lots": r.get("lots"), "entry_ts": r.get("entry_ts"),
              "spot_in": r.get("spot_in"), "legs": legs,
              "risk": round_int("risk"), "margin": round_int("margin"), "pred": r.get("pred"),
              "stop": r.get("stop"), "target": r.get("target"), "pnl_stop": r.get("pnl_stop"), "pnl_target": r.get("pnl_target"),
              "target_r": r.get("target_r"), "trail": r.get("trail"), "expiry": r.get("expiry"), "last_ts": r.get("last_ts"),
              "mark": round_int("mark"), "status": r.get("status"), "exit_ts": r.get("exit_ts"), "spot_out": r.get("spot_out"),
              "reason": r.get("reason"), "net": rf(r, "net").map(|x| json!(py_round_int(x))).unwrap_or(Value::Null),
              "r": rf(r, "r").map(|x| fnum(py_round(x, 2))).unwrap_or(Value::Null)}))
    .map(|mut v: Value| {
        if let Some(m) = managed(r) {
            v["manager"] = m["acts"].clone();
        }
        v
    })
}

/// One minute: bars cut to the last complete one (as AlgoEngine.step), the panel, then the simulators.
#[allow(clippy::too_many_arguments)]
pub fn live_step(
    sims_: &mut LiveSims,
    now: &Dt,
    m1: &Bars,
    vix: Option<&Bars>,
    daily: Option<&Resampled>,
    frame: Option<Arc<ChainFrame>>,
    quote: QuoteFn<'_>,
    expiries: Option<&[NaiveDate]>,
    est: Option<&dyn StrikePicker>,
    clock: Option<&dyn TauClock>,
    daily_rows: &[HistoryBar],
    risk_events: &[EventTime],
    cal_events: &[Event],
    holidays: &Holidays,
    cfg: &Settings,
) -> PyResult<LiveStepOut> {
    let now = localize(*now, cfg);
    let wall = now.naive_local();
    let minute_now = misc::npcore::to_minutes(&wall);
    let cut = m1.ts.partition_point(|t| *t < minute_now);
    if cut == 0 {
        return Ok(LiveStepOut { skipped: Some("no complete bar yet".into()), ..Default::default() });
    }
    let mut spot = m1.c[cut - 1];
    if cut < m1.len() && m1.ts[cut] == minute_now && m1.o[cut].is_finite() {
        spot = m1.o[cut]; // entries fill at the open of the minute in progress
    }
    let cut_bars;
    let m1: &Bars = if cut == m1.len() {
        m1
    } else {
        cut_bars = Bars::new(m1.ts[..cut].to_vec(), m1.o[..cut].to_vec(), m1.h[..cut].to_vec(), m1.l[..cut].to_vec(), m1.c[..cut].to_vec());
        &cut_bars
    };
    let vix_cut = vix.and_then(|v| {
        let keep: Vec<usize> = (0..v.len()).filter(|&k| v.ts[k] + 4 < minute_now).collect();
        if keep.is_empty() {
            None
        } else if keep.len() == v.len() {
            Some(std::borrow::Cow::Borrowed(v))
        } else {
            let pick = |x: &[f64]| keep.iter().map(|&k| x[k]).collect::<Vec<f64>>();
            Some(std::borrow::Cow::Owned(Bars::new(keep.iter().map(|&k| v.ts[k]).collect(), pick(&v.o), pick(&v.h), pick(&v.l), pick(&v.c))))
        }
    });
    let p = shared_feature_panel(m1, vix_cut.as_deref(), daily);
    let mut ctx = Ctx::new(
        now, Some(m1), Some(&p), m1.len() - 1, spot, quote, expiries, frame, est, clock, daily, daily_rows, risk_events, holidays, cfg,
        cal_events,
    );
    ctx.lots = sims_.lots.clone();
    let out = sims_.step(&ctx)?;
    sims_.status = json!({"at": dt_iso_seconds(&now), "bar": from_minutes(m1.ts[m1.len() - 1]).format("%Y-%m-%dT%H:%M").to_string(),
                          "opened": out.opened.len(), "closed": out.closed.len()});
    Ok(out)
}

/// The half-minute exit check: open trades against the live Nifty price and the live chain.
#[allow(clippy::too_many_arguments)]
pub fn exit_check(
    sims_: &LiveSims,
    now: &Dt,
    spot: f64,
    frame: Option<Arc<ChainFrame>>,
    quote: QuoteFn<'_>,
    est: Option<&dyn StrikePicker>,
    clock: Option<&dyn TauClock>,
    holidays: &Holidays,
    cfg: &Settings,
) -> PyResult<Vec<Row>> {
    let now = localize(*now, cfg);
    if sims_.rows("status = 'open'", &[])?.is_empty() || !(spot != 0.0 && spot.is_finite()) {
        return Ok(vec![]);
    }
    let ctx = Ctx::new(now, None, None, 0, spot, quote, None, frame, est, clock, None, &[], &[], holidays, cfg, &[]);
    sims_.check_exits(&ctx)
}

// ---- Telegram alerts of the profile books -------------------------------------------------------------------

/// A profile trade in a few words for its alert: (what it is, its legs), e.g. ("Credit spread",
/// "Sell 2 × 24500 CE @ ₹112.50 · Buy 2 × 24700 CE @ ₹61.00"), with the index's option symbol.
pub fn alert_trade(r: &Row) -> (String, String) {
    let name = inst_name(rs(r, "name"));
    let sym = dcore::underlyings::active().fo_symbol;
    let legs = LiveSims::parse_legs(r).unwrap_or_default();
    let parts: Vec<String> = legs
        .iter()
        .map(|g| {
            let q = gf(g, "q");
            let lots = leg_lots(r, g);
            let px = gf(g, "in");
            let at = if px.is_finite() { format!(" @ {}", dcore::tgfmt::price(px)) } else { String::new() };
            format!(
                "{} {lots} × {sym} {} {}{at}",
                if q > 0.0 { "Buy" } else { "Sell" },
                gf(g, "x") as i64,
                g.get("k").and_then(|v| v.as_str()).unwrap_or("")
            )
        })
        .collect();
    (name, parts.join(" · "))
}

impl LiveSims {
    /// Which entry of the same trade this one is in its book (1: the first).
    pub fn nth(&self, r: &Row) -> Option<i64> {
        if python_rules() {
            return None;
        }
        let book = self.rows("sim = ?", &[json!(rs(r, "sim"))]).ok()?;
        crate::repeats::mark(book.iter()).get(&ri(r, "id")?).map(|m| m.nth)
    }

    /// A profile's name from its id ("Profile 2"); the id itself when unknown.
    pub fn sim_name(&self, id: &str) -> String {
        self.sims.iter().find(|s| s.id == id).map(|s| s.name.clone()).unwrap_or_else(|| id.to_string())
    }
}
