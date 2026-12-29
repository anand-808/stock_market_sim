//! Interactive what-if simulation lab for basket execution, spot/IV scenario testing, exits, and undo (simlab.py).
//!
//! Unlike the step-5 telemetry Simulator (which writes permanent paper trades to SQLite on a clock grid),
//! `SimulationSession` is an interactive sandbox seeded from the live or synthetic option chain where the trader
//! can execute multi-leg baskets, move the simulated spot, VIX or days forward and watch every leg's premium, P and
//! L and Greeks update via Black-76, exit legs or positions, and undo exits.

use crate::util::{as_day_v, now_from, py_float_v, py_int_v, py_str_v, Clock};
use chrono::NaiveDate;
use dcore::clock::{dt_iso, localize, parse_dt, tau_years, Dt};
use dcore::config::Settings;
use dcore::model::{finite, ChainFrame, Kind};
use dcore::num::{np_linspace, py_max, py_min, py_round, py_sum};
use dcore::pyjson::{fnum, onum};
use quant::pricing::{black_76_greeks, black_76_value, intrinsic, price_chain_arc, solve_iv_bounded, Greeks, PricedChain};
use quant::util::fmt_f;
use serde_json::{json, Map, Value};
use std::sync::{Arc, OnceLock};
use strat::strategies::{extremes, is_plain_buy, margin_estimate, ExitRules, Leg, StrategyBuild, DIRECT, INVERSE};

/// A ValueError or KeyError of the lab (the web layer shows the message).
#[derive(Clone, Debug, PartialEq)]
pub enum LabError {
    Value(String),
    Key(String),
}

impl std::fmt::Display for LabError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LabError::Value(m) => f.write_str(m),
            LabError::Key(m) => write!(f, "{}", misc::util::py_repr_str(m)),
        }
    }
}

impl std::error::Error for LabError {}

impl From<String> for LabError {
    fn from(m: String) -> Self {
        LabError::Value(m)
    }
}

pub type LabResult<T> = Result<T, LabError>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum LegStatus {
    #[default]
    Open,
    Exited,
}

impl LegStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            LegStatus::Open => "open",
            LegStatus::Exited => "exited",
        }
    }
}

/// The part of a leg an exit changes (what undo restores).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LegSnapshot {
    pub status: LegStatus,
    pub exit_price: Option<f64>,
    pub exit_spot: Option<f64>,
    pub exit_ts: Option<Dt>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SimLeg {
    pub leg_id: String,
    #[serde(with = "strat::persist::KindDef")]
    pub kind: Kind,
    /// +1 DIRECT (buy), -1 INVERSE (sell)
    pub side: i64,
    pub strike: f64,
    pub expiry: NaiveDate,
    pub units: i64,
    pub entry: f64,
    pub entry_iv: f64,
    pub base_mark: f64,
    #[serde(default)]
    pub live_mark: Option<f64>,
    #[serde(default)]
    pub status: LegStatus,
    #[serde(default)]
    pub exit_price: Option<f64>,
    #[serde(default)]
    pub exit_spot: Option<f64>,
    #[serde(default)]
    pub exit_ts: Option<Dt>,
}

impl SimLeg {
    #[allow(clippy::too_many_arguments)]
    pub fn new(leg_id: &str, kind: Kind, side: i64, strike: f64, expiry: NaiveDate, units: i64, entry: f64, entry_iv: f64, base_mark: f64) -> SimLeg {
        SimLeg {
            leg_id: leg_id.to_string(),
            kind,
            side,
            strike,
            expiry,
            units,
            entry,
            entry_iv,
            base_mark,
            live_mark: None,
            status: LegStatus::Open,
            exit_price: None,
            exit_spot: None,
            exit_ts: None,
        }
    }

    pub fn snapshot(&self) -> LegSnapshot {
        LegSnapshot { status: self.status, exit_price: self.exit_price, exit_spot: self.exit_spot, exit_ts: self.exit_ts }
    }

    pub fn restore(&mut self, snap: &LegSnapshot) {
        self.status = snap.status;
        self.exit_price = snap.exit_price;
        self.exit_spot = snap.exit_spot;
        self.exit_ts = snap.exit_ts;
    }

    fn reopen(&mut self) {
        self.status = LegStatus::Open;
        self.exit_price = None;
        self.exit_spot = None;
        self.exit_ts = None;
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SimPosition {
    pub trade_id: String,
    pub title: String,
    pub source_mode: String,
    pub opened_at: Dt,
    pub spot_at_entry: f64,
    pub multiple: i64,
    #[serde(default)]
    pub legs: Vec<SimLeg>,
    #[serde(default)]
    pub sl_gd: f64,
    #[serde(default)]
    pub original_sl_gd: f64,
    #[serde(default)]
    pub target_gd: f64,
    #[serde(default)]
    pub peak_gd: f64,
    #[serde(default = "yes")]
    pub trailing_sl: bool,
    #[serde(default = "initial_note")]
    pub sl_note: String,
    /// "ok" | "sl_hit" | "target_hit"
    #[serde(default = "ok_status")]
    pub level_status: String,
    #[serde(default)]
    pub max_profit: Option<f64>,
    #[serde(default)]
    pub max_loss: Option<f64>,
    #[serde(default)]
    pub margin_required: f64,
    #[serde(default = "yes")]
    pub auto_exit_armed: bool,
    /// bumped by every change the trader makes (levels, exits, reopen): the exit guard's decisions apply only
    /// to the version they were made on (exit_guard.rs)
    #[serde(default)]
    pub levels_version: i64,
    /// What the order gateway advised when the trade was placed (take or avoid, its numbers, the suggested
    /// levels) and why the trader took it: the trade journal reads it.
    #[serde(default)]
    pub advice: Option<Value>,
    /// The peak P and L the trailing SL counts from since the trader last set the SL by hand (None: since the
    /// trade opened, `peak_gd`). Without it a trailed SL could not be moved back down: the next check trailed it up
    /// again from the old peak.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trail_peak: Option<f64>,
}

impl SimPosition {
    pub fn status(&self) -> &'static str {
        if self.legs.iter().any(|l| l.status == LegStatus::Open) {
            "open"
        } else {
            "exited"
        }
    }

    pub fn is_open(&self) -> bool {
        self.legs.iter().any(|l| l.status == LegStatus::Open)
    }
}

/// The trailing SL rule, shared by SimLab and the exit guard: returns (peak, sl, note of the change or None).
/// The SL only tightens: to half its distance at a quarter of the target, to cost at half, to half the target
/// at three quarters.
pub fn trail_levels(pnl: f64, peak: f64, sl: f64, original_sl: f64, target: f64, trailing: bool) -> (f64, f64, Option<&'static str>) {
    let peak = py_max(peak, pnl);
    let mut sl = sl;
    let mut note = None;
    if trailing && target > 0.0 {
        if peak >= 0.75 * target {
            let lock = py_round(0.50 * target, 0);
            if lock > sl {
                sl = lock;
                note = Some("locked 50% of target");
            }
        } else if peak >= 0.50 * target {
            if 0.0 > sl {
                sl = 0.0;
                note = Some("trailed SL to cost");
            }
        } else if peak >= 0.25 * target && original_sl < 0.0 {
            let half = py_round(0.5 * original_sl, 0);
            if half > sl {
                sl = half;
                note = Some("tightened SL 50%");
            }
        }
    }
    (peak, sl, note)
}

/// How far the trailing SL has stepped for a peak: 0 none, 1 tightened, 2 at cost, 3 half the target locked.
pub fn trail_step(peak: f64, target: f64) -> u8 {
    if !(target > 0.0) {
        0
    } else if peak >= 0.75 * target {
        3
    } else if peak >= 0.50 * target {
        2
    } else if peak >= 0.25 * target {
        1
    } else {
        0
    }
}

/// `trail_levels`, for a position whose SL the trader set by hand (`edited`): the trail moves that SL again only
/// when the P and L climbs to a step it had not reached when the SL was set, so a widened SL stays where they put it.
pub fn trail_levels_since(pnl: f64, peak: f64, sl: f64, original_sl: f64, target: f64, trailing: bool, edited: bool) -> (f64, f64, Option<&'static str>) {
    let (new_peak, new_sl, note) = trail_levels(pnl, peak, sl, original_sl, target, trailing);
    if edited && trail_step(new_peak, target) <= trail_step(peak, target) {
        return (new_peak, sl, None);
    }
    (new_peak, new_sl, note)
}

/// "sl_hit", "target_hit" or None for a position's P and L against its levels.
pub fn level_hit(pnl: f64, sl: f64, target: f64) -> Option<&'static str> {
    if pnl <= sl {
        return Some("sl_hit");
    }
    if target > 0.0 && pnl >= target {
        return Some("target_hit");
    }
    None
}

pub fn hit_note(hit: &str, sl: f64, target: f64) -> String {
    if hit == "sl_hit" {
        format!("SL hit ({})", fmt_f(sl, 0, false, true))
    } else {
        format!("Target hit ({})", fmt_f(target, 0, false, true))
    }
}

pub const GTT_TRIGGERS: [&str; 4] = ["spot_above", "spot_below", "ltp_above", "ltp_below"];

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GttOrder {
    pub gtt_id: String,
    pub title: String,
    pub trigger_type: String,
    pub trigger_value: f64,
    /// the raw leg dicts, as given
    pub legs: Vec<Value>,
    #[serde(default)]
    pub sl_gd: Option<f64>,
    #[serde(default)]
    pub target_gd: Option<f64>,
    #[serde(default)]
    pub sl_multiple: Option<f64>,
    #[serde(default)]
    pub target_fraction: Option<f64>,
    #[serde(default = "yes")]
    pub trailing_sl: bool,
    #[serde(default = "lot_75")]
    pub unit_multiple: i64,
    /// "pending" | "triggered" | "cancelled"
    #[serde(default = "pending_status")]
    pub status: String,
    #[serde(default)]
    pub created_at: Option<Dt>,
    #[serde(default)]
    pub triggered_at: Option<Dt>,
    #[serde(default)]
    pub triggered_spot: Option<f64>,
    #[serde(default)]
    pub trade_id: Option<String>,
    /// why a triggered GTT did not trade (the day rules stopped it)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// What an exit GTT can watch: Nifty spot, the leg's premium, or the position's P and L (rupees).
pub const EXIT_GTT_TRIGGERS: [&str; 6] = ["spot_above", "spot_below", "ltp_above", "ltp_below", "pnl_above", "pnl_below"];

/// A good-till-triggered exit on a trade already in the lab: when the trigger is met, the leg (or every open
/// leg of the trade) is exited at the simulated price. Two exits placed together form a one-cancels-other pair
/// (a stop and a target): when one fires, the other is cancelled. Pending exits of a trade that closed another
/// way are cancelled.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ExitGtt {
    pub gtt_id: String,
    pub trade_id: String,
    /// one leg, or the whole trade when None
    #[serde(default)]
    pub leg_id: Option<String>,
    pub trigger_type: String,
    pub trigger_value: f64,
    /// "pending" | "triggered" | "cancelled"
    #[serde(default = "pending_status")]
    pub status: String,
    /// the one-cancels-other group (the GTTs placed together)
    #[serde(default)]
    pub oco: Option<String>,
    #[serde(default)]
    pub created_at: Option<Dt>,
    #[serde(default)]
    pub triggered_at: Option<Dt>,
    #[serde(default)]
    pub triggered_spot: Option<f64>,
    #[serde(default)]
    pub note: String,
}

/// (max_profit, max_loss, net_premium, default_sl, default_target, margin_required) of a basket.
type RiskAndLevels = (Option<f64>, Option<f64>, f64, f64, f64, f64);

/// A simulator trade on any other instrument (a stock, a stock option, another index's option or a future), held
/// as a quantity at a price: it is valued at that instrument's own last price (from the live feed when there is
/// one, else the price typed in), not from the desk's option chain. Stop and target are prices of the instrument.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct OutrightPos {
    pub trade_id: String,
    pub title: String,
    /// the search result it came from (name, symbol, codes, expiry, strike, option type)
    pub instrument: Value,
    /// "stock" | "option" | "future" | "index"
    pub kind: String,
    /// "buy" | "sell"
    pub side: String,
    pub qty: f64,
    pub entry: f64,
    pub last: f64,
    #[serde(default)]
    pub last_ts: Option<Dt>,
    /// "live" | "manual"
    #[serde(default)]
    pub price_source: String,
    #[serde(default)]
    pub sl_price: Option<f64>,
    #[serde(default)]
    pub target_price: Option<f64>,
    /// "open" | "closed"
    #[serde(default = "open_status")]
    pub status: String,
    #[serde(default)]
    pub exit_price: Option<f64>,
    pub opened_at: Dt,
    #[serde(default)]
    pub closed_at: Option<Dt>,
    #[serde(default)]
    pub exit_reason: String,
    #[serde(default)]
    pub advice: Value,
    /// a stock trade's basket: the id of its first leg (`stocklab`)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub basket: String,
    /// the stock's price when an option on it was opened and closed
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spot_at_entry: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_spot: Option<f64>,
}

impl OutrightPos {
    /// An open trade as it would be right after opening, for a preview.
    pub(crate) fn quick(instrument: &Value, kind: &str, side: &str, qty: f64, price: f64, now: Dt) -> OutrightPos {
        OutrightPos {
            trade_id: String::new(),
            title: String::new(),
            instrument: instrument.clone(),
            kind: kind.into(),
            side: side.into(),
            qty,
            entry: price,
            last: price,
            last_ts: Some(now),
            price_source: String::new(),
            sl_price: None,
            target_price: None,
            status: "open".into(),
            exit_price: None,
            opened_at: now,
            closed_at: None,
            exit_reason: String::new(),
            advice: Value::Null,
            basket: String::new(),
            spot_at_entry: None,
            exit_spot: None,
        }
    }
    fn sign(&self) -> f64 {
        if self.side == "sell" { -1.0 } else { 1.0 }
    }
    pub fn pnl(&self) -> f64 {
        let px = if self.status == "open" { self.last } else { self.exit_price.unwrap_or(self.last) };
        (px - self.entry) * self.qty * self.sign()
    }
    /// The level the price has crossed, if any: ("stop", price) or ("target", price).
    pub(crate) fn hit(&self, px: f64) -> Option<(&'static str, f64)> {
        let up = self.side != "sell";
        if let Some(sl) = self.sl_price {
            if (up && px <= sl) || (!up && px >= sl) {
                return Some(("stop", sl));
            }
        }
        if let Some(tg) = self.target_price {
            if (up && px >= tg) || (!up && px <= tg) {
                return Some(("target", tg));
            }
        }
        None
    }
}

/// In-memory interactive scenario simulator with leg-level exit and full undo support.
///
/// Serializes (for the desk's saved session) everything but the clock and the priced chain, which
/// [`SimulationSession::reprice_base`] rebuilds from the base frame.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct SimulationSession {
    #[serde(with = "strat::persist::SettingsDef")]
    pub cfg: Settings,
    trade_seq: i64,
    leg_seq: i64,
    gtt_seq: i64,
    /// The chain the scenario counts from: its time, index and VIX. The practice chain the lab was seeded with, or the
    /// newest live chain (`count_from`), so a simulator left open for days never counts from the day it was seeded.
    #[serde(with = "strat::persist::opt_arc_frame")]
    pub base_frame: Option<Arc<ChainFrame>>,
    #[serde(with = "strat::persist::opt_arc_frame")]
    pub last_live_frame: Option<Arc<ChainFrame>>,
    /// The base chain priced, worked out when it is first needed (`priced`): on live prices the base changes with every tick.
    #[serde(skip)]
    priced_base: OnceLock<Option<PricedChain>>,
    pub source_mode: String,
    pub base_spot: f64,
    pub sim_spot: f64,
    pub base_vix: f64,
    pub sim_vix: f64,
    pub days_forward: f64,
    pub unit_multiple: i64,
    pub positions: Vec<SimPosition>,
    pub gtts: Vec<GttOrder>,
    /// exit GTTs on trades already open (a session saved before they existed reads back with none)
    #[serde(default)]
    pub exit_gtts: Vec<ExitGtt>,
    #[serde(default)]
    exit_gtt_seq: i64,
    /// batches of (leg id, the leg before the exit)
    undo_stack: Vec<Vec<(String, LegSnapshot)>>,
    pub live_mode: bool,
    #[serde(default = "yes")]
    pub auto_exit_on_levels: bool,
    pub last_live_ts: Option<Dt>,
    /// {trade_id: levels_version} the exit guard process is watching right now: their SL and target exits come
    /// from it (apply_guard_exit), not from evaluate_levels. Set by the desk on every beat.
    pub guarded: indexmap::IndexMap<String, i64>,
    /// trades on other instruments (stocks, their options, other indices' options): see [`OutrightPos`]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outrights: Vec<OutrightPos>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub outright_seq: i64,
    /// the Stocks side's simulator: the baskets around the stock trades in `outrights` (`stocklab`)
    #[serde(default, skip_serializing_if = "crate::stocklab::StockLab::is_new")]
    pub stocks: crate::stocklab::StockLab,
    /// the last price of what each waiting stock GTT would trade. Not saved: a trigger needs a price read lately.
    #[serde(skip)]
    pub gtt_prices: std::collections::HashMap<String, (f64, Dt)>,
    /// `now_local` (tests and golden runs pin it).
    #[serde(skip)]
    pub clock: Option<Clock>,
    /// Fill tracking (`dcore::fills`): every leg filled, exited or reopened since the desk last took them
    /// (`take_fills`). Not saved with the session.
    #[serde(skip)]
    fill_log: Vec<dcore::fills::Fill>,
    /// The day rules the desk applies to new trades (`misc::day_rules`): set by the desk before every action and
    /// beat; None (tests, golden runs) checks nothing. Not saved with the session.
    #[serde(skip)]
    pub day_rules: Option<misc::day_rules::DayRules>,
    /// Whether the next trade is held overnight (the page's holding choice): its loss at the stop then counts with
    /// the gap allowance. Set by the desk with the action.
    #[serde(skip)]
    pub day_rules_overnight: bool,
    /// The desk's orders have ended for the day and prices went on after them (`dcore::clock::orders_ended`): trades on
    /// live prices take those over, and nothing opens or closes on them until the next session. Set by the desk.
    #[serde(skip)]
    pub orders_ended: bool,
    /// What the day rules did to the last trade (sized down), for the page.
    #[serde(skip)]
    pub day_rules_note: Option<String>,
}

impl SimulationSession {
    /// After the session was read back from a save: price the base chain, and on the live market count from the last live
    /// chain it had. A session saved by a desk that kept the chain it was seeded with comes right here, before the first price.
    pub fn reprice_base(&mut self) -> LabResult<()> {
        if self.live_mode {
            if let Some(live) = self.last_live_frame.clone() {
                self.count_from(live);
            }
        }
        self.priced_base = OnceLock::new();
        if let Some(frame) = &self.base_frame {
            let _ = self.priced_base.set(Some(price_chain_arc(frame.clone(), &self.cfg, Some(frame.ts), "black-76")?));
        }
        Ok(())
    }

    fn priced(&self) -> Option<&PricedChain> {
        self.priced_base.get_or_init(|| self.base_frame.as_ref().and_then(|f| price_chain_arc(f.clone(), &self.cfg, Some(f.ts), "black-76").ok())).as_ref()
    }

    /// Makes a live chain the one the scenario counts from, at the index and VIX the lab has now, so that the time to
    /// expiry, the Greeks, the P and L at other prices and a later What-if all start at the prices on the page. Each open
    /// leg takes the IV its price has at that moment, so its value at the price now is the price itself. A leg the chain has
    /// no price of keeps its IV, moved by the VIX as before. No entry, stop, target or price of an open leg changes.
    fn count_from(&mut self, frame: Arc<ChainFrame>) {
        let moved = (self.sim_vix - self.base_vix) / 100.0;
        self.base_spot = self.sim_spot;
        self.base_vix = self.sim_vix;
        self.source_mode = "live".into();
        let (spot, rate) = (self.sim_spot, self.cfg.carry_rate);
        for leg in self.positions.iter_mut().flat_map(|p| p.legs.iter_mut()) {
            if leg.status != LegStatus::Open {
                // worked out from its IV if it is opened again, until the next chain brings its price
                leg.entry_iv += moved;
                leg.base_mark = 0.0;
                continue;
            }
            let row = frame.lookup(leg.expiry, leg.strike, leg.kind);
            let mid = row.map(|r| r.mid()).filter(|m| finite(*m) && *m > 0.0);
            match (mid, leg.live_mark) {
                (Some(mid), _) => {
                    leg.base_mark = mid;
                    let tau = tau_years(&frame.ts, leg.expiry, &self.cfg);
                    let own = solve_iv_bounded(mid, spot * (rate * tau).exp(), leg.strike, tau, rate, leg.kind, self.cfg.iv_floor, self.cfg.iv_ceiling);
                    let given = row.map(|r| r.iv).filter(|v| finite(*v) && *v > 0.0);
                    leg.entry_iv = if finite(own) && own > 0.0 { own } else { given.unwrap_or(leg.entry_iv) };
                }
                // no price in this chain, but one from before (an expired option keeps its last)
                (None, Some(last)) => leg.base_mark = last,
                (None, None) => {
                    leg.entry_iv += moved;
                    leg.base_mark = 0.0;
                }
            }
        }
        self.base_frame = Some(frame);
        self.priced_base = OnceLock::new();
    }

    pub fn new(cfg: &Settings) -> SimulationSession {
        SimulationSession {
            cfg: cfg.clone(),
            trade_seq: 0,
            leg_seq: 0,
            gtt_seq: 0,
            base_frame: None,
            last_live_frame: None,
            priced_base: OnceLock::new(),
            source_mode: "synthetic".into(),
            base_spot: 24000.0,
            sim_spot: 24000.0,
            base_vix: 13.0,
            sim_vix: 13.0,
            days_forward: 0.0,
            unit_multiple: cfg.unit_multiple,
            positions: vec![],
            gtts: vec![],
            exit_gtts: vec![],
            exit_gtt_seq: 0,
            undo_stack: vec![],
            live_mode: false,
            auto_exit_on_levels: true,
            last_live_ts: None,
            guarded: indexmap::IndexMap::new(),
            outrights: vec![],
            outright_seq: 0,
            stocks: Default::default(),
            gtt_prices: Default::default(),
            clock: None,
            fill_log: vec![],
            day_rules: None,
            day_rules_overnight: false,
            orders_ended: false,
            day_rules_note: None,
        }
    }

    /// The lab's P and L today and this month for the day rules: each leg closed today (this month) at its booked
    /// exit, the open legs of a trade opened today (this month) at their prices now, and only the open losses of
    /// trades opened earlier.
    pub fn day_pnl(&self) -> misc::day_rules::BookPnl {
        let today = self.now().date_naive();
        let mut trades = vec![];
        for pos in &self.positions {
            let opened = pos.opened_at.date_naive();
            // the open legs of a trade count together, so a hedge's gain offsets its other leg's loss
            let mut open_pnl = None;
            for leg in &pos.legs {
                let signed_qty = (leg.side * leg.units * pos.multiple) as f64;
                if leg.status == LegStatus::Open {
                    let (px, _, _) = self.leg_price_and_greeks(leg, None, None, None);
                    *open_pnl.get_or_insert(0.0) += signed_qty * (px - leg.entry);
                } else if let (Some(px), Some(ts)) = (leg.exit_price, leg.exit_ts) {
                    trades.push(misc::day_rules::TradePnl { opened, closed: Some(ts.date_naive()), pnl: signed_qty * (px - leg.entry) });
                }
            }
            if let Some(pnl) = open_pnl {
                trades.push(misc::day_rules::TradePnl { opened, closed: None, pnl });
            }
        }
        misc::day_rules::book_pnl(&trades, today)
    }

    /// The F&O side's positions and P and L, as the page adds them up with its archive. Stock trades are not in it.
    pub fn fno_totals(&self) -> misc::portfolio_risk::FnoTotals {
        let today = self.now().date_naive();
        let mut t = misc::portfolio_risk::FnoTotals::default();
        for pos in &self.positions {
            if !pos.is_open() {
                t.close(self.position_pnl(pos), self.closed_on(pos) == Some(today));
                continue;
            }
            t.open += 1;
            // legs already exited are booked, the rest is open
            let booked: f64 = pos.legs.iter().filter(|l| l.status != LegStatus::Open).map(|l| (l.side * l.units * pos.multiple) as f64 * (l.exit_price.unwrap_or(l.entry) - l.entry)).sum();
            t.booked_pnl += booked;
            t.open_pnl += self.position_pnl(pos) - booked;
        }
        for p in self.outrights.iter().filter(|p| !crate::stocklab::is_stock_trade(p)) {
            match p.status.as_str() {
                "open" => {
                    t.open += 1;
                    t.open_pnl += p.pnl();
                }
                "closed" => t.close(p.pnl(), p.closed_at.is_some_and(|c| localize(c, &self.cfg).date_naive() == today)),
                _ => {}
            }
        }
        t
    }

    /// Greeks and margin of the open trades, for the risk view across desks: delta and gamma in units of the
    /// underlying, theta in rupees a day, vega in rupees for one point of IV.
    pub fn risk_exposure(&self) -> misc::portfolio_risk::Exposure {
        let mut e = misc::portfolio_risk::Exposure::default();
        for pos in self.positions.iter().filter(|p| p.is_open()) {
            e.positions += 1;
            e.margin += pos.margin_required;
            for leg in pos.legs.iter().filter(|l| l.status == LegStatus::Open) {
                let (_, g, _) = self.leg_price_and_greeks(leg, None, None, None);
                let q = (leg.side * leg.units * pos.multiple) as f64;
                e.delta += g.delta * q;
                e.gamma += g.gamma * q;
                e.theta += g.theta * q;
                e.vega += g.vega * q;
            }
        }
        e
    }

    /// The fills recorded since the last call, for the desk to store (`dcore::fills::record`).
    pub fn take_fills(&mut self) -> Vec<dcore::fills::Fill> {
        std::mem::take(&mut self.fill_log)
    }

    /// One leg's fill record: `side` +1 bought, -1 sold; `expected` the price shown, `filled` the price booked; the
    /// bid and ask from the newest chain the lab has (live frame, else its base frame).
    #[allow(clippy::too_many_arguments)]
    fn note_fill(&mut self, pi: usize, li: usize, phase: &str, reason: &str, side: i64, expected: f64, filled: f64, at: Dt) {
        let pos = &self.positions[pi];
        let leg = &pos.legs[li];
        let (mut mid, mut bid, mut ask) = (f64::NAN, f64::NAN, f64::NAN);
        if let Some(row) = self.last_live_frame.as_ref().or(self.base_frame.as_ref()).and_then(|f| f.lookup(leg.expiry, leg.strike, leg.kind)) {
            let m = row.mid();
            if finite(m) && m > 0.0 {
                mid = m;
            }
            if row.bid > 0.0 && row.ask > 0.0 && row.ask >= row.bid {
                bid = row.bid;
                ask = row.ask;
            }
        }
        let live = pos.source_mode == "live" || self.live_mode;
        let fill = dcore::fills::Fill {
            ts: dcore::clock::timestamp(&at) as i64,
            underlying: dcore::underlyings::active().key.to_string(),
            book: "simlab".into(),
            source: if live { dcore::fills::PAPER } else { dcore::fills::PRACTICE }.into(),
            trade: format!("{}/{}", pos.trade_id, leg.leg_id),
            phase: phase.into(),
            reason: reason.into(),
            kind: if leg.kind == Kind::Upper { "CE" } else { "PE" }.into(),
            strike: leg.strike,
            expiry: leg.expiry.format("%Y-%m-%d").to_string(),
            side,
            qty: leg.units * pos.multiple,
            expected,
            mid,
            bid,
            ask,
            filled,
            model_slip: 0.0,
            stop: false,
        };
        self.fill_log.push(fill);
    }

    fn exited_leg_ids(&self) -> Vec<String> {
        self.positions.iter().flat_map(|p| p.legs.iter().filter(|l| l.status == LegStatus::Exited).map(|l| l.leg_id.clone())).collect()
    }

    /// Record an "undo" fill for every leg exited before (`before`) and open now.
    fn note_reopened(&mut self, before: &[String]) {
        let now = self.now();
        for id in before {
            if let Some((pi, li)) = self.locate_leg(id) {
                let leg = &self.positions[pi].legs[li];
                if leg.status == LegStatus::Open {
                    let px = leg.entry;
                    self.note_fill(pi, li, "undo", "reopened", leg.side, px, px, now);
                }
            }
        }
    }

    pub(crate) fn now(&self) -> Dt {
        localize(now_from(&self.clock, &self.cfg), &self.cfg)
    }

    fn base_ts(&self) -> Dt {
        match &self.base_frame {
            Some(f) => f.ts,
            None => now_from(&self.clock, &self.cfg),
        }
    }

    /// The moment the days of a payoff start at: now, once the lab has live prices. The practice market has its own day.
    fn day_from(&self) -> Dt {
        let base = self.base_ts();
        if self.source_mode == "live" && self.now() > base {
            self.now()
        } else {
            base
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn seed(&mut self, frame: Arc<ChainFrame>, source_mode: &str, cfg: Option<&Settings>, reset_scenario: bool) -> LabResult<()> {
        if let Some(c) = cfg {
            self.cfg = c.clone();
        }
        let priced = price_chain_arc(frame.clone(), &self.cfg, Some(frame.ts), "black-76")?;
        self.priced_base = OnceLock::from(Some(priced));
        self.source_mode = source_mode.to_string();
        self.base_spot = frame.spot;
        self.base_vix = if finite(frame.vix) && frame.vix > 0.0 { frame.vix } else { 15.0 };
        self.unit_multiple = self.cfg.unit_multiple;
        self.base_frame = Some(frame);
        if reset_scenario {
            self.sim_spot = self.base_spot;
            self.sim_vix = self.base_vix;
            self.days_forward = 0.0;
        }
        Ok(())
    }

    pub fn ensure_seeded(&mut self, frame: Arc<ChainFrame>, source_mode: &str, cfg: Option<&Settings>) -> LabResult<()> {
        if self.base_frame.is_none() {
            self.seed(frame, source_mode, cfg, true)?;
        }
        Ok(())
    }

    fn resolve_iv_and_mark(&self, expiry: NaiveDate, strike: f64, kind: Kind) -> (f64, f64) {
        if let Some(pb) = self.priced() {
            let mut iv = pb.current_iv(expiry, strike, kind);
            let row = pb.row(expiry, strike, kind);
            if !finite(iv) {
                if let Some(curve) = pb.curves.get(&expiry) {
                    iv = curve.iv_at(strike);
                }
            }
            if !finite(iv) || iv <= 0.0 {
                iv = self.base_vix / 100.0;
            }
            if let Some(r) = row {
                if finite(r.market_value) && r.market_value > 0.0 {
                    return (iv, r.market_value);
                }
            }
            let tau = match pb.taus.get(&expiry) {
                Some(t) => *t,
                None => tau_years(&self.base_frame.as_ref().expect("seeded").ts, expiry, &self.cfg),
            };
            let fwd = pb.futures.get(&expiry).copied().unwrap_or_else(|| self.base_spot * (self.cfg.carry_rate * tau).exp());
            let fair = black_76_value(fwd, strike, tau, iv, self.cfg.carry_rate, kind);
            return (iv, fair);
        }
        (self.base_vix / 100.0, 0.0)
    }

    /// Exact (max_profit, max_loss, net_premium, default_sl, default_target, margin) using extremes().
    fn structure_risk_and_levels(&self, legs: &[SimLeg], multiple: i64, sl_multiple: Option<f64>, target_fraction: Option<f64>) -> RiskAndLevels {
        let mut by_exp: Vec<(NaiveDate, Vec<Leg>)> = vec![];
        for l in legs {
            let leg = Leg::new(l.kind, l.strike, l.expiry, l.side, l.units, l.entry, l.entry_iv);
            match by_exp.iter_mut().find(|(e, _)| *e == l.expiry) {
                Some((_, v)) => v.push(leg),
                None => by_exp.push((l.expiry, vec![leg])),
            }
        }
        let (mut total_mp, mut total_ml, mut total_margin) = (0.0, 0.0, 0.0);
        let base_ts = self.base_ts();
        for (exp, exp_legs) in by_exp {
            let b = StrategyBuild {
                key: "basket".into(),
                title: "Basket".into(),
                legs: exp_legs,
                multiple,
                exit: ExitRules::new(0.5, 0.5, 30),
                defined_risk: false,
                spot_at_build: self.base_spot,
                futures_at_build: self.base_spot,
                built_at: None,
            };
            let (mp, ml) = extremes(&b).expect("one expiry");
            total_mp += mp;
            total_ml += ml;
            let tau = tau_years(&base_ts, exp, &self.cfg);
            if is_plain_buy(&b) {
                total_margin += py_max(-b.net_premium(), 0.0);
            } else {
                let m = margin_estimate(&b, self.base_spot, tau, self.cfg.carry_rate, &self.cfg, None);
                total_margin += m.broker_total;
            }
        }
        let net_prem = py_sum(legs.iter().map(|l| ((-l.side * l.units * multiple) as f64) * l.entry));
        let premium = net_prem.abs();
        let sl_mult = sl_multiple.unwrap_or(if finite(total_ml) { 1.0 } else { 0.5 });
        let tgt_frac = target_fraction.unwrap_or(0.5);
        let mut default_sl = if premium > 0.0 { -sl_mult * premium } else { -1000.0 };
        if finite(total_ml) {
            default_sl = py_max(default_sl, total_ml);
        }
        let target_base = if finite(total_mp) { total_mp } else { py_max(premium, 100.0) };
        let default_target = tgt_frac * target_base;
        (
            if finite(total_mp) { Some(py_round(total_mp, 2)) } else { None },
            if finite(total_ml) { Some(py_round(total_ml, 2)) } else { None },
            py_round(net_prem, 2),
            py_round(default_sl, 2),
            py_round(default_target, 2),
            py_round(total_margin, 2),
        )
    }

    /// kind, side, strike, expiry and units of one raw leg dict.
    fn parse_raw(raw: &Value) -> LabResult<(Kind, i64, f64, NaiveDate, i64)> {
        let kind = kind_of(raw)?;
        let side_v = raw.get("side").cloned().unwrap_or_else(|| json!("inverse"));
        let side_raw = misc::util::py_strip(&py_str_v(&side_v)).to_lowercase();
        let side = if ["inverse", "sell", "-1"].contains(&side_raw.as_str()) { INVERSE } else { DIRECT };
        let strike = py_float_v(raw.get("strike").ok_or_else(|| LabError::Key("strike".into()))?)?;
        let expiry = as_day_v(raw.get("expiry").ok_or_else(|| LabError::Key("expiry".into()))?)?;
        let units = match raw.get("units") {
            Some(v) => py_int_v(v)?.max(1),
            None => 1,
        };
        Ok((kind, side, strike, expiry, units))
    }

    /// `raw.get(key)` as a float when it is neither missing, None nor ""; with `positive` also > 0.
    fn raw_number(raw: &Value, key: &str, positive: bool) -> LabResult<Option<f64>> {
        match raw.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if s.is_empty() => Ok(None),
            Some(v) => {
                let x = py_float_v(v)?;
                // `finite(float(x))`: a float always counts as a number here
                Ok(if finite(x) && (!positive || x > 0.0) { Some(x) } else { None })
            }
        }
    }

    fn build_sim_legs(&mut self, raw_legs: &[Value], use_current_mark: bool) -> LabResult<Vec<SimLeg>> {
        let mut legs = vec![];
        for raw in raw_legs {
            let (kind, side, strike, expiry, units) = Self::parse_raw(raw)?;
            let (mut iv, base_mark) = self.resolve_iv_and_mark(expiry, strike, kind);
            if let Some(x) = Self::raw_number(raw, "entry_iv", true)? {
                iv = x;
            }
            self.leg_seq += 1;
            let mut leg = SimLeg::new(&format!("L{:04}", self.leg_seq), kind, side, strike, expiry, units, base_mark, iv, base_mark);
            if use_current_mark {
                let (px, _, _) = self.leg_price_and_greeks(&leg, None, None, None);
                leg.entry = py_round(px, 2);
                leg.base_mark = leg.entry;
            } else {
                if let Some(x) = Self::raw_number(raw, "entry", true)? {
                    leg.entry = x;
                }
                if leg.base_mark <= 0.0 {
                    leg.base_mark = leg.entry;
                }
            }
            legs.push(leg);
        }
        Ok(legs)
    }

    fn pick_multiple(&self, unit_multiple: Option<i64>) -> i64 {
        [unit_multiple.unwrap_or(0), self.unit_multiple, self.cfg.unit_multiple].into_iter().find(|m| *m != 0).unwrap_or(0)
    }

    pub fn preview_basket(&self, raw_legs: &[Value], unit_multiple: Option<i64>, sl_multiple: Option<f64>, target_fraction: Option<f64>) -> LabResult<Value> {
        if raw_legs.is_empty() {
            return Ok(json!({"max_profit": null, "max_loss": null, "net_premium": 0.0, "sl_gd": 0.0, "target_gd": 0.0}));
        }
        let mult = self.pick_multiple(unit_multiple);
        let mut legs = vec![];
        for (i, raw) in raw_legs.iter().enumerate() {
            let (kind, side, strike, expiry, units) = Self::parse_raw(raw)?;
            let (iv, base_mark) = self.resolve_iv_and_mark(expiry, strike, kind);
            let entry = Self::raw_number(raw, "entry", false)?.unwrap_or(base_mark);
            legs.push(SimLeg::new(&format!("P{i}"), kind, side, strike, expiry, units, entry, iv, base_mark));
        }
        let (mp, ml, net_prem, sl_gd, target_gd, margin_req) = self.structure_risk_and_levels(&legs, mult, sl_multiple, target_fraction);
        Ok(json!({
            "max_profit": onum(mp),
            "max_loss": onum(ml),
            "net_premium": fnum(net_prem),
            "sl_gd": fnum(sl_gd),
            "target_gd": fnum(target_gd),
            "margin_required": fnum(margin_req),
            "unit_multiple": mult,
        }))
    }

    /// Open a basket as a new lab position; returns its trade id.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_basket(
        &mut self,
        title: &str,
        raw_legs: &[Value],
        frame: Option<Arc<ChainFrame>>,
        source_mode: &str,
        unit_multiple: Option<i64>,
        cfg: Option<&Settings>,
        sl_gd: Option<f64>,
        target_gd: Option<f64>,
        sl_multiple: Option<f64>,
        target_fraction: Option<f64>,
        trailing_sl: bool,
        use_current_mark: bool,
    ) -> LabResult<String> {
        if raw_legs.is_empty() {
            return Err(LabError::Value("Basket is empty — add at least one leg first.".into()));
        }
        if let Some(c) = cfg {
            self.cfg = c.clone();
        }
        if let Some(f) = frame {
            if self.base_frame.is_none() {
                let c = self.cfg.clone();
                self.seed(f, source_mode, Some(&c), true)?;
            } else if source_mode == "live" {
                self.take_live(f);
            }
        }
        let mult = self.pick_multiple(unit_multiple);
        self.unit_multiple = mult;
        // a trade on the live market opens now; one on the practice market at that market's time
        let now = if source_mode == "live" { self.now() } else { self.base_ts() };
        let mut legs = self.build_sim_legs(raw_legs, use_current_mark)?;
        let (mut mp, mut ml, _, mut def_sl, mut def_tgt, mut margin_req) = self.structure_risk_and_levels(&legs, mult, sl_multiple, target_fraction);
        let (mut sl_gd, mut target_gd) = (sl_gd, target_gd);
        self.day_rules_note = None;
        if let Some(rules) = self.day_rules.clone() {
            // the basket is n whole copies of its smallest shape; the day rules may allow fewer copies
            let n = legs.iter().fold(0i64, |g, l| gcd(g, l.units.abs())).max(1);
            let stop = sl_gd.filter(|x| finite(*x)).unwrap_or(def_sl);
            let loss = if finite(stop) && stop != 0.0 { stop.abs() } else { ml.filter(|x| finite(*x)).map(f64::abs).unwrap_or(0.0) };
            let verdict = rules.check(self.day_pnl(), n, loss / n as f64, self.day_rules_overnight);
            if verdict.lots < 1 {
                self.leg_seq -= legs.len() as i64;
                return Err(LabError::Value(verdict.why.unwrap_or_else(|| "day rules: no new trades".into())));
            }
            if verdict.lots < n {
                let k = verdict.lots;
                for l in legs.iter_mut() {
                    l.units = l.units / n * k;
                }
                let scale = k as f64 / n as f64;
                sl_gd = sl_gd.map(|x| x * scale);
                target_gd = target_gd.map(|x| x * scale);
                (mp, ml, _, def_sl, def_tgt, margin_req) = self.structure_risk_and_levels(&legs, mult, sl_multiple, target_fraction);
            }
            self.day_rules_note = verdict.why;
        }
        let chosen_sl = sl_gd.filter(|x| finite(*x)).unwrap_or(def_sl);
        let chosen_tgt = target_gd.filter(|x| finite(*x)).unwrap_or(def_tgt);
        let note = if sl_gd.is_some() || target_gd.is_some() { "custom GTT SL/Target" } else { "from max profit / max loss" };
        self.trade_seq += 1;
        let trade_id = format!("S{:04}", self.trade_seq);
        let pos = SimPosition {
            trade_id: trade_id.clone(),
            title: if title.is_empty() { "Basket trade".into() } else { title.to_string() },
            source_mode: source_mode.to_string(),
            opened_at: now,
            spot_at_entry: if use_current_mark { self.sim_spot } else { self.base_spot },
            multiple: mult,
            legs,
            sl_gd: chosen_sl,
            original_sl_gd: chosen_sl,
            target_gd: chosen_tgt,
            peak_gd: 0.0,
            trailing_sl,
            sl_note: note.into(),
            level_status: "ok".into(),
            max_profit: mp,
            max_loss: ml,
            margin_required: margin_req,
            auto_exit_armed: true,
            levels_version: 0,
            advice: None,
            trail_peak: None,
        };
        self.positions.push(pos);
        let pi = self.positions.len() - 1;
        for li in 0..self.positions[pi].legs.len() {
            let leg = &self.positions[pi].legs[li];
            let (side, px) = (leg.side, leg.entry);
            self.note_fill(pi, li, "entry", "basket", side, px, px, now);
        }
        self.evaluate_levels();
        Ok(trade_id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn place_gtt(
        &mut self,
        title: &str,
        trigger_type: &str,
        trigger_value: f64,
        raw_legs: &[Value],
        sl_gd: Option<f64>,
        target_gd: Option<f64>,
        sl_multiple: Option<f64>,
        target_fraction: Option<f64>,
        trailing_sl: bool,
        unit_multiple: Option<i64>,
    ) -> LabResult<GttOrder> {
        if !GTT_TRIGGERS.contains(&trigger_type) {
            return Err(LabError::Value("trigger_type must be one of ('spot_above', 'spot_below', 'ltp_above', 'ltp_below')".into()));
        }
        if !trigger_value.is_finite() || trigger_value <= 0.0 {
            return Err(LabError::Value("GTT trigger price must be positive".into()));
        }
        if raw_legs.is_empty() {
            return Err(LabError::Value("GTT order needs at least one option leg".into()));
        }
        let mult = self.pick_multiple(unit_multiple);
        self.gtt_seq += 1;
        let gtt = GttOrder {
            gtt_id: format!("G{:04}", self.gtt_seq),
            title: if title.is_empty() { "GTT Order".into() } else { title.to_string() },
            trigger_type: trigger_type.to_string(),
            trigger_value,
            legs: raw_legs.to_vec(),
            sl_gd: sl_gd.filter(|x| finite(*x)),
            target_gd: target_gd.filter(|x| finite(*x)),
            sl_multiple,
            target_fraction,
            trailing_sl,
            unit_multiple: mult,
            status: "pending".into(),
            created_at: Some(self.now()),
            note: None,
            triggered_at: None,
            triggered_spot: None,
            trade_id: None,
        };
        self.gtts.push(gtt.clone());
        Ok(gtt)
    }

    pub fn cancel_gtt(&mut self, gtt_id: &str) -> LabResult<GttOrder> {
        for g in self.gtts.iter_mut() {
            if g.gtt_id == gtt_id {
                if g.status == "pending" {
                    g.status = "cancelled".into();
                }
                return Ok(g.clone());
            }
        }
        Err(LabError::Key(format!("unknown GTT {}", misc::util::py_repr_str(gtt_id))))
    }

    pub fn rearm_gtt(&mut self, gtt_id: &str) -> LabResult<GttOrder> {
        for g in self.gtts.iter_mut() {
            if g.gtt_id == gtt_id {
                if g.status == "cancelled" {
                    g.status = "pending".into();
                }
                return Ok(g.clone());
            }
        }
        Err(LabError::Key(format!("unknown GTT {}", misc::util::py_repr_str(gtt_id))))
    }

    fn gtt_leg_ltp(&self, raw_leg: &Value) -> LabResult<f64> {
        let kind = kind_of(raw_leg)?;
        let strike = py_float_v(raw_leg.get("strike").ok_or_else(|| LabError::Key("strike".into()))?)?;
        let expiry = as_day_v(raw_leg.get("expiry").ok_or_else(|| LabError::Key("expiry".into()))?)?;
        if self.live_mode {
            if let Some(src) = self.last_live_frame.as_ref().or(self.base_frame.as_ref()) {
                if let Some(row) = src.lookup(expiry, strike, kind) {
                    let mid = row.mid();
                    if finite(mid) && mid > 0.0 {
                        return Ok(mid);
                    }
                }
            }
        }
        let (iv, base_mark) = self.resolve_iv_and_mark(expiry, strike, kind);
        let tmp = SimLeg::new("G", kind, DIRECT, strike, expiry, 1, base_mark, iv, base_mark);
        Ok(self.leg_price_and_greeks(&tmp, None, None, None).0)
    }

    fn evaluate_gtts(&mut self) -> LabResult<()> {
        if self.live_mode && self.orders_ended {
            return Ok(());
        }
        let now = self.now();
        for i in 0..self.gtts.len() {
            if self.gtts[i].status != "pending" {
                continue;
            }
            let g = &self.gtts[i];
            let hit = match g.trigger_type.as_str() {
                "spot_above" => self.sim_spot >= g.trigger_value,
                "spot_below" => self.sim_spot <= g.trigger_value,
                "ltp_above" => self.gtt_leg_ltp(&g.legs[0])? >= g.trigger_value,
                "ltp_below" => self.gtt_leg_ltp(&g.legs[0])? <= g.trigger_value,
                _ => false,
            };
            if hit {
                let g = self.gtts[i].clone();
                let mode = if self.live_mode { "live".to_string() } else { self.source_mode.clone() };
                let overnight = std::mem::replace(&mut self.day_rules_overnight, false);
                let done = self.execute_basket(
                    &format!("GTT: {}", g.title),
                    &g.legs,
                    None,
                    &mode,
                    Some(g.unit_multiple),
                    None,
                    g.sl_gd,
                    g.target_gd,
                    g.sl_multiple,
                    g.target_fraction,
                    g.trailing_sl,
                    true,
                );
                self.day_rules_overnight = overnight;
                let trade_id = match done {
                    Err(LabError::Value(why)) if why.starts_with("day rules") => {
                        let g = &mut self.gtts[i];
                        g.status = "cancelled".into();
                        g.triggered_at = Some(now);
                        g.note = Some(why);
                        continue;
                    }
                    other => other?,
                };
                let sim_spot = self.sim_spot;
                let g = &mut self.gtts[i];
                g.status = "triggered".into();
                g.triggered_at = Some(now);
                g.triggered_spot = Some(sim_spot);
                g.trade_id = Some(trade_id);
            }
        }
        self.evaluate_exit_gtts();
        Ok(())
    }

    // ---- exit GTTs ------------------------------------------------------------------------------------------

    /// Place exit GTTs on an open trade (or one open leg of it). One trigger is a plain GTT; two placed together
    /// (a stop and a target) cancel each other when one fires.
    pub fn place_exit_gtt(&mut self, trade_id: &str, leg_id: Option<&str>, triggers: &[(String, f64)]) -> LabResult<Vec<ExitGtt>> {
        let pi = self.find_pos(trade_id)?;
        if !self.positions[pi].is_open() {
            return Err(LabError::Value("this trade is closed: an exit GTT needs an open trade".into()));
        }
        if let Some(lid) = leg_id {
            let (_, li) = self.find_leg(trade_id, lid)?;
            if self.positions[pi].legs[li].status != LegStatus::Open {
                return Err(LabError::Value(format!("leg {} is already exited", misc::util::py_repr_str(lid))));
            }
        }
        if triggers.is_empty() || triggers.len() > 2 {
            return Err(LabError::Value("give one trigger, or two (a stop and a target)".into()));
        }
        for (t, v) in triggers {
            if !EXIT_GTT_TRIGGERS.contains(&t.as_str()) {
                return Err(LabError::Value(format!("trigger_type must be one of {}", EXIT_GTT_TRIGGERS.join(", "))));
            }
            if !v.is_finite() {
                return Err(LabError::Value("trigger price must be a number".into()));
            }
            if !t.starts_with("pnl") && *v <= 0.0 {
                return Err(LabError::Value("spot and premium triggers must be positive".into()));
            }
        }
        let now = self.now();
        let oco = (triggers.len() == 2).then(|| format!("O{:04}", self.exit_gtt_seq + 1));
        let mut placed = vec![];
        for (t, v) in triggers {
            self.exit_gtt_seq += 1;
            let g = ExitGtt {
                gtt_id: format!("X{:04}", self.exit_gtt_seq),
                trade_id: trade_id.to_string(),
                leg_id: leg_id.map(|l| l.to_string()),
                trigger_type: t.clone(),
                trigger_value: *v,
                status: "pending".into(),
                oco: oco.clone(),
                created_at: Some(now),
                triggered_at: None,
                triggered_spot: None,
                note: String::new(),
            };
            self.exit_gtts.push(g.clone());
            placed.push(g);
        }
        // a trigger already met fires at once, as a broker GTT would
        self.evaluate_exit_gtts();
        Ok(placed)
    }

    pub fn cancel_exit_gtt(&mut self, gtt_id: &str) -> LabResult<ExitGtt> {
        for g in self.exit_gtts.iter_mut() {
            if g.gtt_id == gtt_id {
                if g.status == "pending" {
                    g.status = "cancelled".into();
                    g.note = "cancelled by you".into();
                }
                return Ok(g.clone());
            }
        }
        Err(LabError::Key(format!("unknown exit GTT {}", misc::util::py_repr_str(gtt_id))))
    }

    /// The value an exit GTT watches, now: Nifty spot, the leg's premium (the trade's first open leg when the
    /// GTT is on the whole trade) or the trade's P and L.
    fn exit_gtt_watch(&self, g: &ExitGtt, pi: usize) -> Option<f64> {
        let pos = &self.positions[pi];
        match g.trigger_type.as_str() {
            "spot_above" | "spot_below" => Some(self.sim_spot),
            "ltp_above" | "ltp_below" => {
                let leg = match &g.leg_id {
                    Some(id) => pos.legs.iter().find(|l| &l.leg_id == id),
                    None => pos.legs.iter().find(|l| l.status == LegStatus::Open),
                }?;
                Some(self.leg_price_and_greeks(leg, None, None, None).0)
            }
            "pnl_above" | "pnl_below" => Some(self.position_pnl(pos)),
            _ => None,
        }
    }

    /// Fire the pending exit GTTs whose trigger is met, and cancel those whose trade or leg closed another way.
    pub fn evaluate_exit_gtts(&mut self) {
        let now = self.now();
        for i in 0..self.exit_gtts.len() {
            if self.exit_gtts[i].status != "pending" {
                continue;
            }
            let g = self.exit_gtts[i].clone();
            let Some(pi) = self.positions.iter().position(|p| p.trade_id == g.trade_id) else {
                let x = &mut self.exit_gtts[i];
                x.status = "cancelled".into();
                x.note = "trade removed".into();
                continue;
            };
            let targets: Vec<(usize, usize)> = self.positions[pi]
                .legs
                .iter()
                .enumerate()
                .filter(|(_, l)| l.status == LegStatus::Open && g.leg_id.as_ref().map(|id| id == &l.leg_id).unwrap_or(true))
                .map(|(li, _)| (pi, li))
                .collect();
            if targets.is_empty() {
                let x = &mut self.exit_gtts[i];
                x.status = "cancelled".into();
                x.note = "already exited another way".into();
                continue;
            }
            let Some(value) = self.exit_gtt_watch(&g, pi) else { continue };
            let hit = match g.trigger_type.as_str() {
                "spot_above" | "ltp_above" | "pnl_above" => value >= g.trigger_value,
                "spot_below" | "ltp_below" | "pnl_below" => value <= g.trigger_value,
                _ => false,
            };
            if !hit {
                continue;
            }
            self.exit_legs(&targets, true, None, None, None);
            let spot = self.sim_spot;
            let what = match g.trigger_type.as_str() {
                "spot_above" => format!("{} at or above {}", dcore::underlyings::active().spoken(), format!("{:.2}", g.trigger_value)),
                "spot_below" => format!("{} at or below {}", dcore::underlyings::active().spoken(), format!("{:.2}", g.trigger_value)),
                "ltp_above" => format!("premium at or above {}", format!("{:.2}", g.trigger_value)),
                "ltp_below" => format!("premium at or below {}", format!("{:.2}", g.trigger_value)),
                "pnl_above" => format!("P&L at or above {}", format!("{:.0}", g.trigger_value)),
                _ => format!("P&L at or below {}", format!("{:.0}", g.trigger_value)),
            };
            {
                let x = &mut self.exit_gtts[i];
                x.status = "triggered".into();
                x.triggered_at = Some(now);
                x.triggered_spot = Some(spot);
                x.note = format!("exited: {what}");
            }
            self.positions[pi].sl_note = format!("exit GTT {} triggered: {what}", g.gtt_id);
            if let Some(group) = &g.oco {
                for j in 0..self.exit_gtts.len() {
                    let y = &mut self.exit_gtts[j];
                    if j != i && y.status == "pending" && y.oco.as_ref() == Some(group) {
                        y.status = "cancelled".into();
                        y.note = format!("the other side {} fired", g.gtt_id);
                    }
                }
            }
        }
    }

    pub fn set_live_mode(&mut self, enabled: bool) {
        self.live_mode = enabled;
        if self.live_mode {
            for pos in self.positions.iter_mut() {
                if pos.is_open() {
                    pos.auto_exit_armed = true;
                }
            }
        } else {
            for pos in self.positions.iter_mut() {
                for leg in pos.legs.iter_mut() {
                    leg.live_mark = None;
                }
            }
        }
    }

    pub fn set_position_levels(&mut self, trade_id: &str, sl_gd: Option<f64>, target_gd: Option<f64>, trailing_sl: Option<bool>) -> LabResult<()> {
        let pi = self.find_pos(trade_id)?;
        let pnl = self.position_pnl(&self.positions[pi]);
        let pos = &mut self.positions[pi];
        if let Some(val) = sl_gd {
            if !val.is_finite() {
                return Err(LabError::Value("SL must be a finite number".into()));
            }
            if val != pos.sl_gd {
                // the trailing SL counts on from here, so a trailed SL the trader moves back down stays there
                pos.trail_peak = Some(if pnl.is_finite() { pnl } else { pos.peak_gd });
            }
            pos.sl_gd = val;
            pos.original_sl_gd = py_min(pos.original_sl_gd, val);
            pos.sl_note = "manual SL".into();
        }
        if let Some(val) = target_gd {
            if !val.is_finite() || val <= 0.0 {
                return Err(LabError::Value("Target must be positive".into()));
            }
            pos.target_gd = val;
        }
        if let Some(t) = trailing_sl {
            pos.trailing_sl = t;
        }
        pos.auto_exit_armed = true;
        pos.levels_version += 1;
        if pos.sl_note.starts_with("auto-exit paused") {
            pos.sl_note = "re-armed SL/Target".into();
        }
        self.evaluate_levels();
        Ok(())
    }

    pub fn sync_live_frame(&mut self, frame: Arc<ChainFrame>, cfg: Option<&Settings>) -> LabResult<()> {
        if let Some(c) = cfg {
            self.cfg = c.clone();
        }
        if self.base_frame.is_none() {
            let c = self.cfg.clone();
            self.seed(frame.clone(), "live", Some(&c), true)?;
        }
        self.take_live(frame);
        self.evaluate_gtts()?;
        self.evaluate_levels();
        Ok(())
    }

    /// The prices of a live chain, on every open leg it has, and the chain as the one the lab counts from.
    fn take_live(&mut self, frame: Arc<ChainFrame>) {
        if finite(frame.spot) && frame.spot > 0.0 {
            self.sim_spot = frame.spot;
        }
        if finite(frame.vix) && frame.vix > 0.0 {
            self.sim_vix = frame.vix;
        }
        self.days_forward = 0.0;
        self.last_live_ts = Some(frame.ts);
        for leg in self.positions.iter_mut().flat_map(|p| p.legs.iter_mut()).filter(|l| l.status == LegStatus::Open) {
            if let Some(mid) = frame.lookup(leg.expiry, leg.strike, leg.kind).map(|r| r.mid()).filter(|m| finite(*m) && *m > 0.0) {
                leg.live_mark = Some(mid);
            }
        }
        self.last_live_frame = Some(frame.clone());
        self.count_from(frame);
    }

    /// P and L of one position at the current scenario (open legs marked, exited legs at their exit price).
    pub fn position_pnl(&self, pos: &SimPosition) -> f64 {
        let mut total = 0.0;
        for leg in &pos.legs {
            let qty = (leg.side * leg.units * pos.multiple) as f64;
            if leg.status == LegStatus::Open {
                let (px, _, _) = self.leg_price_and_greeks(leg, None, None, None);
                total += qty * (px - leg.entry);
            } else {
                let exit_px = leg.exit_price.unwrap_or(leg.entry);
                total += qty * (exit_px - leg.entry);
            }
        }
        total
    }

    pub fn evaluate_levels(&mut self) {
        if self.live_mode && self.orders_ended {
            return;
        }
        for pi in 0..self.positions.len() {
            if !self.positions[pi].is_open() {
                continue;
            }
            let pnl = self.position_pnl(&self.positions[pi]);
            let live_mode = self.live_mode;
            let auto = self.auto_exit_on_levels;
            let pos = &mut self.positions[pi];
            let (peak, sl, note) = trail_levels_since(pnl, pos.trail_peak.unwrap_or(pos.peak_gd), pos.sl_gd, pos.original_sl_gd,
                pos.target_gd, pos.trailing_sl, pos.trail_peak.is_some());
            if pos.trail_peak.is_some() {
                pos.trail_peak = Some(peak);
                pos.peak_gd = py_max(pos.peak_gd, peak);
            } else {
                pos.peak_gd = peak;
            }
            pos.sl_gd = sl;
            if let Some(n) = note {
                pos.sl_note = n.into();
            }
            // A live position the exit guard watches (at this version) is exited by the guard, not here.
            let guarded = live_mode && self.guarded.get(&pos.trade_id) == Some(&pos.levels_version);
            let mut exit_all = false;
            match level_hit(pnl, pos.sl_gd, pos.target_gd) {
                Some(hit) => {
                    pos.level_status = hit.into();
                    if auto && pos.auto_exit_armed && !guarded {
                        pos.sl_note = hit_note(hit, pos.sl_gd, pos.target_gd);
                        exit_all = true;
                    }
                }
                None => {
                    pos.level_status = "ok".into();
                    if !pos.auto_exit_armed {
                        pos.auto_exit_armed = true;
                        if pos.sl_note.starts_with("auto-exit paused") {
                            pos.sl_note = "re-armed SL/Target".into();
                        }
                    }
                }
            }
            if exit_all {
                let targets: Vec<(usize, usize)> = (0..self.positions[pi].legs.len()).map(|li| (pi, li)).collect();
                self.exit_legs(&targets, false, None, None, None);
            }
        }
        self.cancel_stale_exit_gtts();
    }

    /// Cancel the pending exit GTTs whose trade or leg is no longer open (exited by hand, by its SL or target, or
    /// removed).
    fn cancel_stale_exit_gtts(&mut self) {
        for i in 0..self.exit_gtts.len() {
            if self.exit_gtts[i].status != "pending" {
                continue;
            }
            let g = &self.exit_gtts[i];
            let open = self.positions.iter().find(|p| p.trade_id == g.trade_id).map(|p| {
                p.legs.iter().any(|l| l.status == LegStatus::Open && g.leg_id.as_ref().map(|id| id == &l.leg_id).unwrap_or(true))
            });
            if open != Some(true) {
                let x = &mut self.exit_gtts[i];
                x.status = "cancelled".into();
                x.note = if open.is_none() { "trade removed".into() } else { "already exited another way".into() };
            }
        }
    }

    pub fn set_market(&mut self, spot: Option<f64>, vix: Option<f64>, days_forward: Option<f64>) -> LabResult<()> {
        if self.live_mode {
            return Err(LabError::Value("Live market monitoring is checked — uncheck Live market to edit Nifty price manually.".into()));
        }
        if let Some(val) = spot {
            if !val.is_finite() || val <= 0.0 {
                return Err(LabError::Value("Nifty spot price must be positive".into()));
            }
            self.sim_spot = val;
        }
        if let Some(val) = vix {
            if !val.is_finite() || !(1.0..=150.0).contains(&val) {
                return Err(LabError::Value("VIX must be between 1 and 150".into()));
            }
            self.sim_vix = val;
        }
        if let Some(val) = days_forward {
            if !val.is_finite() || !(0.0..=180.0).contains(&val) {
                return Err(LabError::Value("Days forward must be between 0 and 180".into()));
            }
            self.days_forward = val;
        }
        self.evaluate_gtts()?;
        self.evaluate_levels();
        Ok(())
    }

    pub fn reset_market(&mut self) {
        self.sim_spot = self.base_spot;
        self.sim_vix = self.base_vix;
        self.days_forward = 0.0;
        self.evaluate_levels();
    }

    /// (price, Greeks, IV) of one leg at the scenario (or at the given spot, VIX or days forward).
    pub fn leg_price_and_greeks(&self, leg: &SimLeg, spot: Option<f64>, vix: Option<f64>, days_forward: Option<f64>) -> (f64, Greeks, f64) {
        let use_live = self.live_mode
            && spot.is_none()
            && vix.is_none()
            && days_forward.is_none()
            && leg.live_mark.map(finite).unwrap_or(false);
        let spot = spot.unwrap_or(self.sim_spot);
        let vix = vix.unwrap_or(self.sim_vix);
        let days_forward = days_forward.unwrap_or(self.days_forward);
        let base_ts = self.base_ts();
        let base_tau = tau_years(&base_ts, leg.expiry, &self.cfg);
        let tau = py_max(base_tau - days_forward / self.cfg.year_days, 0.0);
        let iv_shift = (vix - self.base_vix) / 100.0;
        let iv = py_max(leg.entry_iv + iv_shift, self.cfg.iv_floor);

        if tau <= 0.0 {
            // an option past its expiry keeps its last live price: the index of a later day has no say in it
            let px = if use_live { leg.live_mark.unwrap() } else { intrinsic(leg.kind, spot, leg.strike) };
            return (px, Greeks::default(), iv);
        }
        let unchanged = (spot - self.base_spot).abs() < 1e-9 && (vix - self.base_vix).abs() < 1e-9 && days_forward.abs() < 1e-9;
        let fwd = spot * (self.cfg.carry_rate * tau).exp();
        let greeks = black_76_greeks(fwd, leg.strike, tau, iv, self.cfg.carry_rate, leg.kind, self.cfg.year_days);
        if use_live {
            return (leg.live_mark.unwrap(), greeks, iv);
        }
        if unchanged && finite(leg.base_mark) && leg.base_mark > 0.0 {
            return (leg.base_mark, greeks, iv);
        }
        let px = black_76_value(fwd, leg.strike, tau, iv, self.cfg.carry_rate, leg.kind);
        (px, greeks, iv)
    }

    fn find_pos(&self, trade_id: &str) -> LabResult<usize> {
        self.positions
            .iter()
            .position(|p| p.trade_id == trade_id)
            .ok_or_else(|| LabError::Key(format!("unknown simulation position {}", misc::util::py_repr_str(trade_id))))
    }

    /// The position with this trade id.
    pub fn position(&self, trade_id: &str) -> Option<&SimPosition> {
        self.positions.iter().find(|p| p.trade_id == trade_id)
    }

    fn find_leg(&self, trade_id: &str, leg_id: &str) -> LabResult<(usize, usize)> {
        let pi = self.find_pos(trade_id)?;
        match self.positions[pi].legs.iter().position(|l| l.leg_id == leg_id) {
            Some(li) => Ok((pi, li)),
            None => Err(LabError::Key(format!(
                "unknown leg {} in {}",
                misc::util::py_repr_str(leg_id),
                misc::util::py_repr_str(trade_id)
            ))),
        }
    }

    /// Exit the open legs among `targets` (position index, leg index) at their current price (or `prices` by
    /// leg id, from the exit guard). A trader's exit bumps the position's levels_version, so a guard decision
    /// made before it lapses.
    pub(crate) fn exit_legs(
        &mut self,
        targets: &[(usize, usize)],
        by_trader: bool,
        prices: Option<&indexmap::IndexMap<String, f64>>,
        spot: Option<f64>,
        at: Option<Dt>,
    ) -> usize {
        let mut batch: Vec<(String, LegSnapshot)> = vec![];
        let mut touched: Vec<usize> = vec![];
        let now = at.unwrap_or_else(|| self.now());
        for &(pi, li) in targets {
            if self.positions[pi].legs[li].status != LegStatus::Open {
                continue;
            }
            let leg = &self.positions[pi].legs[li];
            batch.push((leg.leg_id.clone(), leg.snapshot()));
            let px = match prices.and_then(|p| p.get(&leg.leg_id)) {
                Some(px) => *px,
                None => self.leg_price_and_greeks(leg, None, None, None).0,
            };
            let exit_spot = spot.unwrap_or(self.sim_spot);
            let leg = &mut self.positions[pi].legs[li];
            leg.status = LegStatus::Exited;
            leg.exit_price = Some(py_round(px, 2));
            leg.exit_spot = Some(exit_spot);
            leg.exit_ts = Some(now);
            let side = -leg.side;
            let why = if prices.is_some() { "guard" } else if by_trader { "trader" } else { "levels" };
            self.note_fill(pi, li, "exit", why, side, px, py_round(px, 2), now);
            if !touched.contains(&pi) {
                touched.push(pi);
            }
        }
        let n = batch.len();
        if !batch.is_empty() {
            self.undo_stack.push(batch);
            if by_trader {
                touched.sort_unstable();
                for pi in touched {
                    self.positions[pi].levels_version += 1;
                }
            }
        }
        n
    }

    // ---- the exit guard process (exit_guard.rs) ---------------------------------------------------------------

    /// What the exit guard needs for each open live position: legs, levels, and the version they belong to.
    /// Empty unless the lab is in live mode (synthetic what-ifs have no market to watch).
    pub fn guard_book(&self) -> Vec<Value> {
        if !self.live_mode {
            return vec![];
        }
        let mut out = vec![];
        for pos in &self.positions {
            if !pos.is_open() {
                continue;
            }
            let realized = py_sum(
                pos.legs
                    .iter()
                    .filter(|l| l.status != LegStatus::Open)
                    .map(|l| ((l.side * l.units * pos.multiple) as f64) * (or_entry(l.exit_price, l.entry) - l.entry)),
            );
            let legs: Vec<Value> = pos
                .legs
                .iter()
                .filter(|l| l.status == LegStatus::Open)
                .map(|l| {
                    json!({"leg_id": l.leg_id, "kind": l.kind.value(), "strike": fnum(l.strike), "expiry": dcore::clock::date_iso(l.expiry),
                           "side": l.side, "units": l.units, "entry": fnum(l.entry)})
                })
                .collect();
            let mut m = Map::new();
            m.insert("trade_id".into(), json!(pos.trade_id));
            m.insert("title".into(), json!(pos.title));
            m.insert("version".into(), json!(pos.levels_version));
            m.insert("multiple".into(), json!(pos.multiple));
            m.insert("realized_gd".into(), fnum(py_round(realized, 2)));
            m.insert("sl_gd".into(), fnum(pos.sl_gd));
            m.insert("original_sl_gd".into(), fnum(pos.original_sl_gd));
            m.insert("target_gd".into(), fnum(pos.target_gd));
            // the peak the trail counts from (since the last SL set by hand)
            m.insert("peak_gd".into(), fnum(pos.trail_peak.unwrap_or(pos.peak_gd)));
            if pos.trail_peak.is_some() {
                m.insert("trail_edited".into(), json!(true));
            }
            m.insert("trailing_sl".into(), json!(pos.trailing_sl));
            m.insert("armed".into(), json!(self.auto_exit_on_levels && pos.auto_exit_armed));
            m.insert("legs".into(), Value::Array(legs));
            out.push(Value::Object(m));
        }
        out
    }

    /// Apply an exit the guard recorded. Returns "applied" or why not: a position the trader changed since (a
    /// newer levels_version), closed already, or paused, keeps the trader's decision.
    pub fn apply_guard_exit(&mut self, event: &Value) -> String {
        let trade_id = py_str_v(&event["trade_id"]);
        let Ok(pi) = self.find_pos(&trade_id) else { return "skipped: no such position".into() };
        let pos = &self.positions[pi];
        if !pos.is_open() {
            return "skipped: already closed".into();
        }
        let version = event.get("version").map(|v| py_int_v(v).unwrap_or(i64::MAX)).unwrap_or(i64::MAX);
        if version < pos.levels_version {
            return "skipped: SL/target or legs changed after the guard's check".into();
        }
        if !(self.auto_exit_on_levels && pos.auto_exit_armed) {
            return "skipped: auto-exit is paused for this position".into();
        }
        let mut prices: indexmap::IndexMap<String, f64> = indexmap::IndexMap::new();
        if let Some(Value::Object(m)) = event.get("prices") {
            for (k, v) in m {
                prices.insert(k.clone(), misc::util::py_float(v).unwrap_or(f64::NAN));
            }
        }
        let targets: Vec<(usize, usize)> = pos
            .legs
            .iter()
            .enumerate()
            .filter(|(_, l)| l.status == LegStatus::Open && prices.contains_key(&l.leg_id))
            .map(|(li, _)| (pi, li))
            .collect();
        if targets.is_empty() {
            return "skipped: no open leg the guard priced".into();
        }
        let at = match event.get("at") {
            Some(Value::String(s)) => parse_dt(s, &self.cfg),
            _ => None,
        };
        let get_f = |k: &str, d: f64| event.get(k).and_then(misc::util::py_float).unwrap_or(d);
        let pos = &mut self.positions[pi];
        pos.sl_gd = py_max(pos.sl_gd, get_f("sl_gd", pos.sl_gd));
        let guard_peak = get_f("peak_gd", pos.peak_gd);
        pos.peak_gd = py_max(pos.peak_gd, guard_peak);
        if let Some(tp) = pos.trail_peak {
            pos.trail_peak = Some(py_max(tp, guard_peak));
        }
        let spot = event.get("spot").and_then(|v| v.as_f64());
        self.exit_legs(&targets, false, Some(&prices), spot, at);
        let hit = match event.get("hit") {
            Some(v) if dcore::pyjson::truthy(v) => py_str_v(v),
            _ => "sl_hit".into(),
        };
        let pos = &mut self.positions[pi];
        pos.level_status = hit;
        let note = match event.get("note") {
            Some(v) if dcore::pyjson::truthy(v) => py_str_v(v),
            _ => hit_note(&pos.level_status, pos.sl_gd, pos.target_gd),
        };
        pos.sl_note = format!("{note} (exit guard)");
        self.cancel_stale_exit_gtts();
        "applied".into()
    }

    pub fn exit_leg(&mut self, trade_id: &str, leg_id: &str) -> LabResult<usize> {
        let target = self.find_leg(trade_id, leg_id)?;
        let n = self.exit_legs(&[target], true, None, None, None);
        self.cancel_stale_exit_gtts();
        Ok(n)
    }

    pub fn exit_position(&mut self, trade_id: &str) -> LabResult<usize> {
        let pi = self.find_pos(trade_id)?;
        let targets: Vec<(usize, usize)> = (0..self.positions[pi].legs.len()).map(|li| (pi, li)).collect();
        let n = self.exit_legs(&targets, true, None, None, None);
        self.cancel_stale_exit_gtts();
        Ok(n)
    }

    pub fn exit_all(&mut self) -> usize {
        let targets: Vec<(usize, usize)> =
            self.positions.iter().enumerate().flat_map(|(pi, p)| (0..p.legs.len()).map(move |li| (pi, li))).collect();
        let n = self.exit_legs(&targets, true, None, None, None);
        self.cancel_stale_exit_gtts();
        n
    }

    /// Pause auto-exit if reopened while SL/Target is breached so ticks or nudges don't re-exit immediately.
    fn after_reopen(&mut self, pi: usize) {
        let pnl = self.position_pnl(&self.positions[pi]);
        let pos = &mut self.positions[pi];
        let breached = pos.level_status == "sl_hit"
            || pos.level_status == "target_hit"
            || pnl <= pos.sl_gd
            || (pos.target_gd > 0.0 && pnl >= pos.target_gd);
        pos.levels_version += 1;
        if breached {
            pos.auto_exit_armed = false;
            pos.sl_note = "auto-exit paused after reopen (Update SL/Target to re-arm)".into();
        } else {
            pos.level_status = "ok".into();
        }
    }

    pub fn reopen_leg(&mut self, trade_id: &str, leg_id: &str) -> LabResult<usize> {
        let before = self.exited_leg_ids();
        let out = self.reopen_leg_inner(trade_id, leg_id);
        self.note_reopened(&before);
        out
    }

    fn reopen_leg_inner(&mut self, trade_id: &str, leg_id: &str) -> LabResult<usize> {
        let (pi, li) = self.find_leg(trade_id, leg_id)?;
        let leg = &mut self.positions[pi].legs[li];
        if leg.status != LegStatus::Exited {
            return Ok(0);
        }
        leg.reopen();
        self.after_reopen(pi);
        Ok(1)
    }

    pub fn reopen_position(&mut self, trade_id: &str) -> LabResult<usize> {
        let before = self.exited_leg_ids();
        let out = self.reopen_position_inner(trade_id);
        self.note_reopened(&before);
        out
    }

    fn reopen_position_inner(&mut self, trade_id: &str) -> LabResult<usize> {
        let pi = self.find_pos(trade_id)?;
        let mut count = 0;
        for leg in self.positions[pi].legs.iter_mut() {
            if leg.status == LegStatus::Exited {
                leg.reopen();
                count += 1;
            }
        }
        if count > 0 {
            self.after_reopen(pi);
        }
        Ok(count)
    }

    fn locate_leg(&self, leg_id: &str) -> Option<(usize, usize)> {
        for (pi, p) in self.positions.iter().enumerate() {
            if let Some(li) = p.legs.iter().position(|l| l.leg_id == leg_id) {
                return Some((pi, li));
            }
        }
        None
    }

    pub fn undo_exit(&mut self) -> usize {
        let before = self.exited_leg_ids();
        let out = self.undo_exit_inner();
        self.note_reopened(&before);
        out
    }

    fn undo_exit_inner(&mut self) -> usize {
        let archived: Vec<bool> = self.positions.iter().map(|p| self.is_archived(p)).collect();
        while let Some(batch) = self.undo_stack.pop() {
            let mut restored = 0;
            let mut affected: Vec<usize> = vec![];
            for (leg_id, snap) in &batch {
                let Some((pi, li)) = self.locate_leg(leg_id) else { continue };
                if archived[pi] {
                    continue;
                }
                let leg = &mut self.positions[pi].legs[li];
                if leg.status == LegStatus::Exited {
                    leg.restore(snap);
                    restored += 1;
                    if !affected.contains(&pi) {
                        affected.push(pi);
                    }
                }
            }
            if restored > 0 {
                for pi in affected {
                    self.after_reopen(pi);
                }
                return restored;
            }
        }
        // Fallback if the undo stack was empty while exited legs still remain: reopen the latest exit timestamp
        // batch (single leg or multi-leg exit).
        let exited: Vec<(usize, usize)> = self
            .positions
            .iter()
            .enumerate()
            .filter(|(pi, _)| !archived[*pi])
            .flat_map(|(pi, p)| p.legs.iter().enumerate().filter(|(_, l)| l.status == LegStatus::Exited).map(move |(li, _)| (pi, li)))
            .collect();
        if exited.is_empty() {
            return 0;
        }
        let stamp = |l: &SimLeg| l.exit_ts.map(|t| dcore::clock::timestamp(&t)).unwrap_or(0.0);
        let latest = exited.iter().map(|&(pi, li)| stamp(&self.positions[pi].legs[li])).fold(f64::NAN, |m, x| if m.is_nan() { x } else { py_max(m, x) });
        let mut restored = 0;
        let mut affected: Vec<usize> = vec![];
        for (pi, li) in exited {
            let leg = &mut self.positions[pi].legs[li];
            if (latest - stamp(leg)).abs() <= 0.1 {
                leg.reopen();
                restored += 1;
                if !affected.contains(&pi) {
                    affected.push(pi);
                }
            }
        }
        for pi in affected {
            self.after_reopen(pi);
        }
        restored
    }

    pub fn undo_all_exits(&mut self) -> usize {
        let before = self.exited_leg_ids();
        let out = self.undo_all_exits_inner();
        self.note_reopened(&before);
        out
    }

    fn undo_all_exits_inner(&mut self) -> usize {
        let mut count = 0;
        let mut affected: Vec<usize> = vec![];
        // the archive (baskets closed on an earlier day) is history: Undo never reopens it
        let archived: Vec<bool> = self.positions.iter().map(|p| self.is_archived(p)).collect();
        for (pi, pos) in self.positions.iter_mut().enumerate() {
            if archived[pi] {
                continue;
            }
            let mut pos_restored = 0;
            for leg in pos.legs.iter_mut() {
                if leg.status == LegStatus::Exited {
                    leg.reopen();
                    count += 1;
                    pos_restored += 1;
                }
            }
            if pos_restored > 0 {
                affected.push(pi);
            }
        }
        self.undo_stack.clear();
        for pi in affected {
            self.after_reopen(pi);
        }
        count
    }

    /// Delete one position from the lab, open or not, without an exit (its P and L is not kept). Its legs leave the
    /// undo history too, so Undo cannot bring them back.
    pub fn remove_position(&mut self, trade_id: &str) -> LabResult<SimPosition> {
        let pi = self.find_pos(trade_id)?;
        let pos = self.positions.remove(pi);
        let ids: Vec<&str> = pos.legs.iter().map(|l| l.leg_id.as_str()).collect();
        let stack = std::mem::take(&mut self.undo_stack);
        self.undo_stack = stack
            .into_iter()
            .map(|batch| batch.into_iter().filter(|(id, _)| !ids.contains(&id.as_str())).collect::<Vec<_>>())
            .filter(|b| !b.is_empty())
            .collect();
        self.guarded.shift_remove(trade_id);
        self.cancel_stale_exit_gtts();
        Ok(pos)
    }

    /// Whether a position sits in the archive: every leg closed, the last one on a day before today.
    pub fn is_archived(&self, pos: &SimPosition) -> bool {
        let today = self.now().date_naive();
        matches!(self.closed_on(pos), Some(d) if d < today)
    }

    /// Clear the current book: the open baskets and those closed today, every GTT entry and exit, the undo history
    /// and today's trades on other indices. The archive (baskets closed on an earlier day) stays, and so does every
    /// stock trade: those are the Stocks side's own book (`clear_stocks`).
    pub fn clear(&mut self) {
        let keep: Vec<bool> = self.positions.iter().map(|p| self.is_archived(p)).collect();
        let mut it = keep.into_iter();
        self.positions.retain(|_| it.next().unwrap_or(false));
        self.gtts.clear();
        self.exit_gtts.clear();
        self.undo_stack.clear();
        let today = self.now().date_naive();
        let cfg = self.cfg.clone();
        self.outrights.retain(|o| crate::stocklab::is_stock_trade(o) || o.status != "open" && matches!(o.closed_at, Some(t) if localize(t, &cfg).date_naive() < today));
        self.guarded.retain(|id, _| self.positions.iter().any(|p| &p.trade_id == id));
    }

    /// Delete the archive: every basket closed on an earlier day. The current book is left as it is.
    pub fn clear_archive(&mut self) -> usize {
        let keep: Vec<bool> = self.positions.iter().map(|p| !self.is_archived(p)).collect();
        let before = self.positions.len();
        let mut it = keep.into_iter();
        self.positions.retain(|_| it.next().unwrap_or(true));
        let ids: Vec<String> = self.positions.iter().flat_map(|p| p.legs.iter().map(|l| l.leg_id.clone())).collect();
        let stack = std::mem::take(&mut self.undo_stack);
        self.undo_stack = stack
            .into_iter()
            .map(|batch| batch.into_iter().filter(|(id, _)| ids.contains(id)).collect::<Vec<_>>())
            .filter(|b| !b.is_empty())
            .collect();
        self.guarded.retain(|id, _| self.positions.iter().any(|p| &p.trade_id == id));
        before - self.positions.len()
    }

    /// The lab's view for the page.
    pub fn state(&self) -> Value {
        // Trades closed on an earlier day than today move to the archive: the page shows them in their own panel,
        // and the main P and L counts only the active trades and those closed today.
        let today = self.now().date_naive();
        let mut archive_days: std::collections::BTreeMap<NaiveDate, (f64, i64)> = std::collections::BTreeMap::new();
        let (mut active_open_gd, mut active_real_gd, mut archived_gd, mut archived_n) = (0.0, 0.0, 0.0, 0i64);
        let (mut open_gd, mut realized_gd) = (0.0, 0.0);
        let (mut net_delta, mut net_gamma, mut net_theta, mut net_vega) = (0.0, 0.0, 0.0, 0.0);
        let mut open_legs: Vec<(&SimPosition, &SimLeg)> = vec![];
        let mut pos_views: Vec<Value> = Vec::with_capacity(self.positions.len());

        for pos in &self.positions {
            let (mut p_open_gd, mut p_real_gd) = (0.0, 0.0);
            let (mut p_delta, mut p_gamma, mut p_theta, mut p_vega) = (0.0, 0.0, 0.0, 0.0);
            let mut leg_views: Vec<Value> = Vec::with_capacity(pos.legs.len());
            for leg in &pos.legs {
                let (sim_px, greeks, iv_eff) = self.leg_price_and_greeks(leg, None, None, None);
                let qty = leg.units * pos.multiple;
                let signed_qty = (leg.side * qty) as f64;
                let pnl;
                if leg.status == LegStatus::Open {
                    pnl = signed_qty * (sim_px - leg.entry);
                    p_open_gd += pnl;
                    p_delta += greeks.delta * signed_qty;
                    p_gamma += greeks.gamma * signed_qty;
                    p_theta += greeks.theta * signed_qty;
                    p_vega += greeks.vega * signed_qty;
                    open_legs.push((pos, leg));
                } else {
                    let exit_px = leg.exit_price.unwrap_or(sim_px);
                    pnl = signed_qty * (exit_px - leg.entry);
                    p_real_gd += pnl;
                }
                let mut m = Map::new();
                m.insert("leg_id".into(), json!(leg.leg_id));
                m.insert("action".into(), json!(if leg.side == DIRECT { "BUY" } else { "SELL" }));
                m.insert("side".into(), json!(if leg.side == DIRECT { "direct" } else { "inverse" }));
                m.insert("kind".into(), json!(leg.kind.value()));
                m.insert("option_type".into(), json!(if leg.kind == Kind::Upper { "CE" } else { "PE" }));
                m.insert("expiry".into(), json!(dcore::clock::date_iso(leg.expiry)));
                m.insert("strike".into(), fnum(leg.strike));
                m.insert("units".into(), json!(leg.units));
                m.insert("qty".into(), json!(qty));
                m.insert("entry".into(), fnum(leg.entry));
                m.insert("mark".into(), fnum(sim_px));
                m.insert("iv".into(), fnum(iv_eff));
                m.insert("pnl".into(), fnum(pnl));
                m.insert("status".into(), json!(leg.status.as_str()));
                m.insert("exit_price".into(), onum(leg.exit_price));
                m.insert("exit_spot".into(), onum(leg.exit_spot));
                m.insert("exit_ts".into(), leg.exit_ts.map(|t| json!(dt_iso(&t))).unwrap_or(Value::Null));
                leg_views.push(Value::Object(m));
            }
            open_gd += p_open_gd;
            realized_gd += p_real_gd;
            let closed_on = self.closed_on(pos);
            let archived = matches!(closed_on, Some(d) if d < today);
            if archived {
                let d = closed_on.unwrap();
                let e = archive_days.entry(d).or_insert((0.0, 0));
                e.0 += p_real_gd;
                e.1 += 1;
                archived_gd += p_real_gd;
                archived_n += 1;
            } else {
                active_open_gd += p_open_gd;
                active_real_gd += p_real_gd;
            }
            net_delta += p_delta;
            net_gamma += p_gamma;
            net_theta += p_theta;
            net_vega += p_vega;
            let mut m = Map::new();
            m.insert("trade_id".into(), json!(pos.trade_id));
            m.insert("title".into(), json!(pos.title));
            m.insert("source_mode".into(), json!(pos.source_mode));
            m.insert("opened_at".into(), json!(dt_iso(&pos.opened_at)));
            m.insert("spot_at_entry".into(), fnum(pos.spot_at_entry));
            m.insert("multiple".into(), json!(pos.multiple));
            m.insert("status".into(), json!(pos.status()));
            m.insert("open_pnl".into(), fnum(p_open_gd));
            m.insert("realized_pnl".into(), fnum(p_real_gd));
            m.insert("total_pnl".into(), fnum(p_open_gd + p_real_gd));
            m.insert("sl_gd".into(), fnum(pos.sl_gd));
            m.insert("original_sl_gd".into(), fnum(pos.original_sl_gd));
            m.insert("target_gd".into(), fnum(pos.target_gd));
            m.insert("peak_gd".into(), fnum(pos.peak_gd));
            m.insert("trailing_sl".into(), json!(pos.trailing_sl));
            m.insert("sl_note".into(), json!(pos.sl_note));
            m.insert("level_status".into(), json!(pos.level_status));
            m.insert("auto_exit_armed".into(), json!(pos.auto_exit_armed));
            m.insert("max_profit".into(), onum(pos.max_profit));
            m.insert("max_loss".into(), onum(pos.max_loss));
            m.insert("margin_required".into(), fnum(pos.margin_required));
            m.insert(
                "net_greeks".into(),
                json!({"delta": fnum(p_delta), "gamma": fnum(p_gamma), "theta": fnum(p_theta), "vega": fnum(p_vega)}),
            );
            m.insert("legs".into(), Value::Array(leg_views));
            m.insert("archived".into(), json!(archived));
            m.insert("archived_on".into(), closed_on.map(|d| json!(dcore::clock::date_iso(d))).unwrap_or(Value::Null));
            if let Some(a) = &pos.advice {
                m.insert("advice".into(), a.clone());
            }
            pos_views.push(Value::Object(m));
        }

        // Payoff curve across +/- 5% around current simulated spot (or base spot).
        let center = [self.base_spot, self.sim_spot, 24000.0].into_iter().find(|x| *x != 0.0).unwrap_or(24000.0);
        let lo = py_min(center, self.sim_spot) * 0.96;
        let hi = py_max(center, self.sim_spot) * 1.04;
        let grid = np_linspace(lo, hi, 81);
        let mut curve_now = vec![realized_gd; grid.len()];
        let mut curve_exp = vec![realized_gd; grid.len()];
        // each open trade's own curve on the same grid (its realized part included), for the page's trade picker
        let mut per_pos: indexmap::IndexMap<&str, (Vec<f64>, Vec<f64>)> = indexmap::IndexMap::new();
        for pos in self.positions.iter().filter(|p| p.is_open()) {
            let real = py_sum(
                pos.legs
                    .iter()
                    .filter(|l| l.status != LegStatus::Open)
                    .map(|l| ((l.side * l.units * pos.multiple) as f64) * (l.exit_price.unwrap_or(l.entry) - l.entry)),
            );
            per_pos.insert(pos.trade_id.as_str(), (vec![real; grid.len()], vec![real; grid.len()]));
        }
        for (pos, leg) in &open_legs {
            let qty = (leg.side * leg.units * pos.multiple) as f64;
            let mut mine = per_pos.get_mut(pos.trade_id.as_str());
            for (idx, &sp) in grid.iter().enumerate() {
                let (px_now, _, _) = self.leg_price_and_greeks(leg, Some(sp), None, None);
                let px_exp = intrinsic(leg.kind, sp, leg.strike);
                curve_now[idx] += qty * (px_now - leg.entry);
                curve_exp[idx] += qty * (px_exp - leg.entry);
                if let Some((n, e)) = mine.as_deref_mut() {
                    n[idx] += qty * (px_now - leg.entry);
                    e[idx] += qty * (px_exp - leg.entry);
                }
            }
        }

        // Undo and the counts work on the current book: the archive is history
        let has_exited = self.positions.iter().any(|p| !self.is_archived(p) && p.legs.iter().any(|l| l.status == LegStatus::Exited));
        let open_count = self.positions.iter().filter(|p| p.is_open()).count();
        let closed_today_count = self.positions.iter().filter(|p| !p.is_open() && !self.is_archived(p)).count();
        let mut max_days = 10.0;
        if !self.positions.is_empty() {
            if let Some(base) = &self.base_frame {
                let taus: Vec<f64> = self
                    .positions
                    .iter()
                    .flat_map(|p| p.legs.iter())
                    .map(|l| tau_years(&base.ts, l.expiry, &self.cfg) * self.cfg.year_days)
                    .collect();
                if !taus.is_empty() {
                    let top = taus.iter().copied().fold(f64::NAN, |m, x| if m.is_nan() { x } else { py_max(m, x) });
                    max_days = py_max(0.5, py_round(top, 2));
                }
            }
        }

        let gtts: Vec<Value> = self
            .gtts
            .iter()
            .map(|g| {
                let mut m = Map::new();
                m.insert("gtt_id".into(), json!(g.gtt_id));
                m.insert("title".into(), json!(g.title));
                m.insert("trigger_type".into(), json!(g.trigger_type));
                m.insert("trigger_value".into(), fnum(g.trigger_value));
                m.insert("legs".into(), Value::Array(g.legs.clone()));
                m.insert("sl_gd".into(), onum(g.sl_gd));
                m.insert("target_gd".into(), onum(g.target_gd));
                m.insert("trailing_sl".into(), json!(g.trailing_sl));
                m.insert("unit_multiple".into(), json!(g.unit_multiple));
                m.insert("status".into(), json!(g.status));
                m.insert("created_at".into(), g.created_at.map(|t| json!(dt_iso(&t))).unwrap_or(Value::Null));
                m.insert("triggered_at".into(), g.triggered_at.map(|t| json!(dt_iso(&t))).unwrap_or(Value::Null));
                m.insert("triggered_spot".into(), onum(g.triggered_spot));
                m.insert("trade_id".into(), g.trade_id.as_ref().map(|t| json!(t)).unwrap_or(Value::Null));
                if let Some(note) = &g.note {
                    m.insert("note".into(), json!(note));
                }
                Value::Object(m)
            })
            .collect();

        let margin = py_round(py_sum(self.positions.iter().filter(|p| p.is_open()).map(|p| p.margin_required)), 2);
        let mut m = Map::new();
        m.insert("seeded".into(), json!(self.base_frame.is_some()));
        m.insert("live_mode".into(), json!(self.live_mode));
        m.insert("auto_exit_on_levels".into(), json!(self.auto_exit_on_levels));
        m.insert("last_live_ts".into(), self.last_live_ts.map(|t| json!(dt_iso(&t))).unwrap_or(Value::Null));
        m.insert("source_mode".into(), json!(self.source_mode));
        m.insert("base_ts".into(), self.base_frame.as_ref().map(|f| json!(dt_iso(&f.ts))).unwrap_or(Value::Null));
        m.insert("day_from".into(), json!(dt_iso(&self.day_from())));
        m.insert("base_spot".into(), fnum(self.base_spot));
        m.insert("sim_spot".into(), fnum(self.sim_spot));
        m.insert("spot_change".into(), fnum(self.sim_spot - self.base_spot));
        m.insert(
            "spot_change_pct".into(),
            fnum(if self.base_spot != 0.0 { (self.sim_spot - self.base_spot) / self.base_spot * 100.0 } else { 0.0 }),
        );
        m.insert("base_vix".into(), fnum(self.base_vix));
        m.insert("sim_vix".into(), fnum(self.sim_vix));
        m.insert("days_forward".into(), fnum(self.days_forward));
        m.insert("max_days_forward".into(), fnum(max_days));
        m.insert("unit_multiple".into(), json!(self.unit_multiple));
        m.insert("open_pnl".into(), fnum(open_gd));
        m.insert("realized_pnl".into(), fnum(realized_gd));
        m.insert("total_pnl".into(), fnum(open_gd + realized_gd));
        m.insert("margin_required".into(), fnum(margin));
        m.insert(
            "net_greeks".into(),
            json!({"delta": fnum(net_delta), "gamma": fnum(net_gamma), "theta": fnum(net_theta), "vega": fnum(net_vega)}),
        );
        m.insert("positions".into(), Value::Array(pos_views));
        m.insert("gtts".into(), Value::Array(gtts));
        m.insert("can_undo".into(), json!(has_exited));
        m.insert("has_open".into(), json!(!open_legs.is_empty()));
        m.insert("has_exited".into(), json!(has_exited));
        m.insert(
            "curve".into(),
            json!({
                "prices": grid.iter().map(|x| fnum(*x)).collect::<Vec<_>>(),
                "now": curve_now.iter().map(|x| fnum(*x)).collect::<Vec<_>>(),
                "at_expiry": curve_exp.iter().map(|x| fnum(*x)).collect::<Vec<_>>(),
            }),
        );
        let mut curves = Map::new();
        for (id, (n, e)) in &per_pos {
            curves.insert(
                id.to_string(),
                json!({"now": n.iter().map(|x| fnum(*x)).collect::<Vec<_>>(), "at_expiry": e.iter().map(|x| fnum(*x)).collect::<Vec<_>>()}),
            );
        }
        m.insert("position_curves".into(), Value::Object(curves));
        m.insert("exit_gtts".into(), Value::Array(self.exit_gtts.iter().map(|g| self.exit_gtt_view(g)).collect()));
        m.insert(
            "archive".into(),
            json!({
                "today": dcore::clock::date_iso(today),
                "count": archived_n,
                // the current book's baskets (the archive's are `count`): open now, closed today, both
                "open_count": open_count,
                "closed_today_count": closed_today_count,
                "active_count": open_count + closed_today_count,
                "realized_pnl": fnum(py_round(archived_gd, 2)),
                "active_open_pnl": fnum(active_open_gd),
                "active_realized_pnl": fnum(active_real_gd),
                "active_total_pnl": fnum(active_open_gd + active_real_gd),
                "days": archive_days.iter().rev().map(|(d, (pnl, n))| json!({"date": dcore::clock::date_iso(*d), "pnl": fnum(py_round(*pnl, 2)), "count": n})).collect::<Vec<_>>(),
            }),
        );
        if !self.outrights.is_empty() {
            m.insert("outrights".into(), self.outrights_view());
        }
        Value::Object(m)
    }

    // ---------------------------------------------------------------- trades on other instruments

    /// Open a simulator trade on another instrument at `price` (the live price, or the one typed in).
    #[allow(clippy::too_many_arguments)]
    pub fn execute_outright(
        &mut self,
        title: &str,
        instrument: &Value,
        side: &str,
        qty: f64,
        price: f64,
        price_source: &str,
        sl_price: Option<f64>,
        target_price: Option<f64>,
        advice: Option<Value>,
    ) -> LabResult<String> {
        if !instrument.is_object() {
            return Err(LabError::Value("instrument must be an object".into()));
        }
        let side = match side.trim().to_lowercase().as_str() {
            "buy" | "direct" | "long" => "buy",
            "sell" | "inverse" | "short" => "sell",
            other => return Err(LabError::Value(format!("side must be buy or sell, not {other:?}"))),
        };
        if !(qty.is_finite() && qty > 0.0 && qty <= 10_000_000.0) {
            return Err(LabError::Value("quantity must be a positive number".into()));
        }
        if !(price.is_finite() && price > 0.0) {
            return Err(LabError::Value("price must be above zero (no live price: type one in)".into()));
        }
        let level = |v: Option<f64>, what: &str| -> LabResult<Option<f64>> {
            match v {
                Some(x) if !(x.is_finite() && x > 0.0) => Err(LabError::Value(format!("{what} must be a price above zero"))),
                other => Ok(other),
            }
        };
        let sl_price = level(sl_price, "stop")?;
        let target_price = level(target_price, "target")?;
        let up = side == "buy";
        if let Some(sl) = sl_price {
            if (up && sl >= price) || (!up && sl <= price) {
                return Err(LabError::Value(format!("the stop must be {} the entry price for a {side}", if up { "below" } else { "above" })));
            }
        }
        if let Some(tg) = target_price {
            if (up && tg <= price) || (!up && tg >= price) {
                return Err(LabError::Value(format!("the target must be {} the entry price for a {side}", if up { "above" } else { "below" })));
            }
        }
        let keep = ["id", "symbol", "name", "underlying", "segment", "exchange", "instrument_type", "expiry", "strike", "option_type", "ws_code", "rest_code", "lot_size"];
        let mut inst = Map::new();
        if let Value::Object(o) = instrument {
            for k in keep {
                if let Some(v) = o.get(k) {
                    inst.insert(k.into(), v.clone());
                }
            }
        }
        let kind = outright_kind(instrument);
        self.outright_seq += 1;
        let trade_id = format!("X{}", self.outright_seq);
        let now = self.now();
        let name = py_str_v(inst.get("name").or_else(|| inst.get("symbol")).unwrap_or(&Value::Null));
        let title = if title.trim().is_empty() { format!("{} {name}", if up { "Buy" } else { "Sell" }) } else { title.trim().chars().take(120).collect() };
        self.outrights.push(OutrightPos {
            trade_id: trade_id.clone(),
            title,
            instrument: Value::Object(inst),
            kind,
            side: side.into(),
            qty,
            entry: price,
            last: price,
            last_ts: Some(now),
            price_source: if price_source == "live" || price_source == "sim" { price_source.into() } else { "manual".into() },
            sl_price,
            target_price,
            status: "open".into(),
            exit_price: None,
            opened_at: now,
            closed_at: None,
            exit_reason: String::new(),
            advice: advice.unwrap_or(Value::Null),
            basket: String::new(),
            spot_at_entry: None,
            exit_spot: None,
        });
        let i = self.outrights.len() - 1;
        if crate::stocklab::is_stock_trade(&self.outrights[i]) {
            self.outrights[i].basket = trade_id.clone();
            self.outrights[i].spot_at_entry = if self.outrights[i].kind == "option" { self.spot_for(&self.outrights[i].instrument) } else { None };
        }
        Ok(trade_id)
    }

    fn find_outright(&self, trade_id: &str) -> LabResult<usize> {
        self.outrights.iter().position(|p| p.trade_id == trade_id).ok_or_else(|| LabError::Key(trade_id.to_string()))
    }

    /// A new last price for every open trade on the instrument with this code (ws_code, rest_code or id); closes
    /// a trade whose stop or target it crosses when auto exit is on. Returns how many trades it priced.
    pub fn mark_outright(&mut self, code: &str, price: f64, source: &str) -> usize {
        if !(price.is_finite() && price > 0.0) || code.is_empty() {
            return 0;
        }
        let now = self.now();
        let auto = self.auto_exit_on_levels && !(self.orders_ended && source == "live");
        let (mut n, mut stocks) = (0, false);
        for p in self.outrights.iter_mut().filter(|p| p.status == "open") {
            if outright_codes(&p.instrument).iter().any(|c| c == code) {
                let mine = crate::stocklab::is_stock_trade(p);
                stocks |= mine;
                p.last = price;
                p.last_ts = Some(now);
                p.price_source = source.to_string();
                n += 1;
                // a stock trade's stop and target are its basket's, checked below
                if auto && !mine {
                    if let Some((why, _lvl)) = p.hit(price) {
                        p.status = "closed".into();
                        p.exit_price = Some(price);
                        p.closed_at = Some(now);
                        p.exit_reason = why.into();
                    }
                }
            }
        }
        if stocks {
            self.check_stocks();
        }
        n
    }

    /// Type in a price for one open trade (when there is no live feed for it).
    pub fn set_outright_price(&mut self, trade_id: &str, price: f64) -> LabResult<()> {
        let i = self.find_outright(trade_id)?;
        if self.outrights[i].status != "open" {
            return Err(LabError::Value(format!("{trade_id} is closed")));
        }
        let code = outright_codes(&self.outrights[i].instrument).into_iter().next();
        match code {
            Some(c) => {
                self.mark_outright(&c, price, "manual");
            }
            None => {
                if !(price.is_finite() && price > 0.0) {
                    return Err(LabError::Value("price must be above zero".into()));
                }
                let now = self.now();
                let p = &mut self.outrights[i];
                p.last = price;
                p.last_ts = Some(now);
                p.price_source = "manual".into();
            }
        }
        Ok(())
    }

    pub fn set_outright_levels(&mut self, trade_id: &str, sl_price: Option<f64>, target_price: Option<f64>) -> LabResult<()> {
        let i = self.find_outright(trade_id)?;
        let p = &mut self.outrights[i];
        p.sl_price = sl_price.filter(|x| x.is_finite() && *x > 0.0);
        p.target_price = target_price.filter(|x| x.is_finite() && *x > 0.0);
        if crate::stocklab::is_stock_trade(p) {
            let id = p.basket.clone();
            if let Some(b) = self.stocks.baskets.get_mut(&id) {
                b.armed = true;
                b.level_status = "ok".into();
            }
        }
        Ok(())
    }

    /// Close an open trade at `price`, or at its last price.
    pub fn exit_outright(&mut self, trade_id: &str, price: Option<f64>) -> LabResult<()> {
        let i = self.find_outright(trade_id)?;
        let now = self.now();
        let p = &mut self.outrights[i];
        if p.status != "open" {
            return Err(LabError::Value(format!("{trade_id} is already closed")));
        }
        let px = price.filter(|x| x.is_finite() && *x > 0.0).unwrap_or(p.last);
        p.last = px;
        p.status = "closed".into();
        p.exit_price = Some(px);
        p.closed_at = Some(now);
        p.exit_reason = "manual".into();
        if crate::stocklab::is_stock_trade(p) {
            self.stocks.undo.push(vec![trade_id.to_string()]);
            let spot = self.spot_for(&self.outrights[i].instrument);
            self.outrights[i].exit_spot = if self.outrights[i].kind == "option" { spot } else { Some(px) };
        }
        Ok(())
    }

    pub fn remove_outright(&mut self, trade_id: &str) -> LabResult<OutrightPos> {
        let i = self.find_outright(trade_id)?;
        Ok(self.outrights.remove(i))
    }

    /// The instruments of the open trades (for the live feed to watch and price).
    pub fn open_outright_instruments(&self) -> Vec<Value> {
        let mut out: Vec<Value> = vec![];
        // the ones priced longest ago first, so a check that reads only a few gets round to all of them
        let mut open: Vec<&OutrightPos> = self.outrights.iter().filter(|p| p.status == "open").collect();
        open.sort_by_key(|p| p.last_ts);
        for p in open {
            if !out.iter().any(|v| v == &p.instrument) {
                out.push(p.instrument.clone());
            }
        }
        out
    }

    pub fn outrights_view(&self) -> Value {
        let (mut open_pnl, mut real_pnl, mut n_open) = (0.0, 0.0, 0i64);
        let rows: Vec<Value> = self
            .outrights
            .iter()
            .filter(|p| p.status != "moved")
            .map(|p| {
                let pnl = py_round(p.pnl(), 2);
                if p.status == "open" {
                    open_pnl += pnl;
                    n_open += 1;
                } else {
                    real_pnl += pnl;
                }
                json!({
                    "trade_id": p.trade_id, "title": p.title, "instrument": p.instrument, "kind": p.kind, "side": p.side,
                    "qty": fnum(p.qty), "entry": fnum(p.entry), "last": fnum(p.last), "price_source": p.price_source,
                    "last_ts": p.last_ts.as_ref().map(|t| json!(dt_iso(t))).unwrap_or(Value::Null),
                    "sl_price": onum(p.sl_price), "target_price": onum(p.target_price), "status": p.status,
                    "exit_price": onum(p.exit_price), "exit_reason": p.exit_reason,
                    "opened_at": dt_iso(&p.opened_at), "closed_at": p.closed_at.as_ref().map(|t| json!(dt_iso(t))).unwrap_or(Value::Null),
                    "pnl": fnum(pnl), "value": fnum(py_round(p.last * p.qty, 2)), "advice": p.advice,
                    "book": if crate::stocklab::is_stock_trade(p) { "stocks" } else { "fno" }, "basket": p.basket,
                })
            })
            .collect();
        json!({
            "positions": rows, "open_count": n_open, "open_pnl": fnum(py_round(open_pnl, 2)),
            "realized_pnl": fnum(py_round(real_pnl, 2)), "total_pnl": fnum(py_round(open_pnl + real_pnl, 2)),
        })
    }

    /// The day a closed trade's last leg was exited (None while any leg is open, or with no exit time).
    /// Keep the gateway's advice and the trader's reason with a trade (merged into what is there).
    pub fn set_advice(&mut self, trade_id: &str, advice: Value) -> LabResult<()> {
        let Value::Object(new) = advice else {
            return Err(LabError::Value("advice must be an object".into()));
        };
        let pos = self
            .positions
            .iter_mut()
            .find(|p| p.trade_id == trade_id)
            .ok_or_else(|| LabError::Value(format!("Unknown trade {trade_id}")))?;
        let mut m = match pos.advice.take() {
            Some(Value::Object(m)) => m,
            _ => Map::new(),
        };
        m.extend(new);
        pos.advice = Some(Value::Object(m));
        Ok(())
    }

    /// When the trade's last leg was exited.
    pub fn closed_at(&self, pos: &SimPosition) -> Option<Dt> {
        if pos.is_open() {
            return None;
        }
        pos.legs.iter().filter_map(|l| l.exit_ts).max().map(|t| localize(t, &self.cfg))
    }

    pub fn closed_on(&self, pos: &SimPosition) -> Option<NaiveDate> {
        if pos.is_open() || pos.legs.is_empty() {
            return None;
        }
        pos.legs.iter().filter_map(|l| l.exit_ts).max().map(|t| localize(t, &self.cfg).date_naive())
    }

    fn exit_gtt_view(&self, g: &ExitGtt) -> Value {
        let pos = self.positions.iter().find(|p| p.trade_id == g.trade_id);
        let leg = g.leg_id.as_ref().and_then(|id| pos.and_then(|p| p.legs.iter().find(|l| &l.leg_id == id)));
        let what = match leg {
            Some(l) => format!(
                "{} {} {}",
                if l.side == DIRECT { "BUY" } else { "SELL" },
                format!("{:.0}", l.strike),
                if l.kind == Kind::Upper { "CE" } else { "PE" }
            ),
            None => "whole trade".into(),
        };
        let mut m = Map::new();
        m.insert("gtt_id".into(), json!(g.gtt_id));
        m.insert("trade_id".into(), json!(g.trade_id));
        m.insert("title".into(), json!(pos.map(|p| p.title.clone()).unwrap_or_default()));
        m.insert("leg_id".into(), g.leg_id.as_ref().map(|l| json!(l)).unwrap_or(Value::Null));
        m.insert("applies_to".into(), json!(what));
        m.insert("trigger_type".into(), json!(g.trigger_type));
        m.insert("trigger_value".into(), fnum(g.trigger_value));
        m.insert("status".into(), json!(g.status));
        m.insert("oco".into(), g.oco.as_ref().map(|o| json!(o)).unwrap_or(Value::Null));
        m.insert("created_at".into(), g.created_at.map(|t| json!(dt_iso(&t))).unwrap_or(Value::Null));
        m.insert("triggered_at".into(), g.triggered_at.map(|t| json!(dt_iso(&t))).unwrap_or(Value::Null));
        m.insert("triggered_spot".into(), onum(g.triggered_spot));
        m.insert("note".into(), json!(g.note));
        Value::Object(m)
    }
}

/// `(exit_price or entry)`: Python's `or` treats an exit price of 0.0 as missing.
fn or_entry(exit_price: Option<f64>, entry: f64) -> f64 {
    match exit_price {
        Some(x) if x != 0.0 => x,
        _ => entry,
    }
}

/// The contract a raw leg dict names (None when it doesn't read as one).
pub fn leg_contract(raw: &Value) -> Option<(NaiveDate, f64, Kind)> {
    Some((as_day_v(raw.get("expiry")?).ok()?, py_float_v(raw.get("strike")?).ok()?, kind_of(raw).ok()?))
}

/// `Kind.parse(raw.get("kind", "U"))`.
fn kind_of(raw: &Value) -> LabResult<Kind> {
    match raw.get("kind") {
        None => Ok(Kind::Upper),
        Some(Value::String(s)) => Kind::parse(s).map_err(LabError::Value),
        Some(v) => Kind::parse(&py_str_v(v)).map_err(LabError::Value),
    }
}

// Python's dataclass defaults: a session saved before a field existed reads back with them.
fn yes() -> bool {
    true
}
fn initial_note() -> String {
    "initial".into()
}
fn ok_status() -> String {
    "ok".into()
}
fn lot_75() -> i64 {
    75
}
fn open_status() -> String {
    "open".into()
}
fn is_zero(v: &i64) -> bool {
    *v == 0
}

/// "stock" | "option" | "future" | "index", from a search result.
pub fn outright_kind(r: &Value) -> String {
    let g = |k: &str| r.get(k).map(py_str_v).unwrap_or_default().to_uppercase();
    let (seg, typ, ot) = (g("segment"), g("instrument_type"), g("option_type"));
    if ot == "CE" || ot == "PE" || seg.contains("OPT") || typ.contains("OPT") {
        "option".into()
    } else if seg.contains("FUT") || typ.contains("FUT") {
        "future".into()
    } else if seg.contains("IND") || typ.contains("INDEX") {
        "index".into()
    } else {
        "stock".into()
    }
}

/// The codes a tick or quote for this instrument can carry: ws_code, rest_code, id.
pub fn outright_codes(inst: &Value) -> Vec<String> {
    ["ws_code", "rest_code", "id"]
        .iter()
        .filter_map(|k| inst.get(*k))
        .map(py_str_v)
        .filter(|s| !s.is_empty() && s != "None" && s != "null")
        .collect()
}

fn pending_status() -> String {
    "pending".into()
}

fn gcd(a: i64, b: i64) -> i64 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}
