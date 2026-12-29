//! The stock options picker on the Market page (plan Part 2b): the scan over every F&O stock, an option trade
//! (or none) for each pick, its size, and room in the stock options book. Trades go into the simulator only, as
//! trades on other instruments (`outright_execute`); nothing reaches the broker.
//!
//! Data: the F&O stock list and their daily candles come from the live broker (INDstocks), the candles in groups
//! of codes per call, kept for 5 minutes in market hours and until the next session otherwise. Each pick's chain
//! is the live one for the chosen expiry; when the broker cannot give it, a simulated chain at the stock's own
//! volatility stands in (its prices then move only with time, as on the stock chain card).
//!
//! The F&O ban list and results dates come from the recorders' calendar; until it has a reading the page says they
//! were not checked. With `every_pick` (the default) both books open one lot of each pick at 9:20 and close it after its
//! sessions, with no limit on how many ([`DeskState::picker_beat`]).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use chrono::{Duration, NaiveDate, Timelike};
use dcore::clock::{date_iso, dt_iso, localize, session_bounds, tau_years, Dt};
use dcore::model::Kind;
use feeds::stock_chain::{self as sc, FnoStock, SimChainArgs};
use quant::stock_picker::{self as sp, DailyBar, OpenPick, OptQuote, PickerSettings, StockChain};
use serde_json::{json, Map, Value};
use server::DeskError;

use crate::state::DeskState;

/// Codes per history call: the most INDstocks takes.
pub const CODES_PER_CALL: usize = recorder::stocks::CODES_PER_CALL;
/// Calendar days of daily candles asked for (about 85 sessions: 60 are needed).
pub const HISTORY_DAYS: i64 = 125;
/// Strikes each side of the money in a pick's chain.
pub const PICK_CHAIN_EACH_SIDE: i64 = 12;
/// Simulator trades opened by the picker carry this title prefix ("Picker · SYMBOL · Sector · trade").
pub const TITLE_PREFIX: &str = "Picker · ";
/// The same for the learned ranking's picks: a book of its own beside the rule's, so that neither takes the other's room.
pub const LEARNED_PREFIX: &str = "Learned picker · ";
/// Marks the learned ranking's picks among the cached ones.
const LEARNED_KEY: &str = "learned:";
/// The minute of the day both books open their picks, and the one old trades close.
pub(crate) const OPEN_AT: i64 = 9 * 60 + 20;
const CLOSE_AT: i64 = 15 * 60 + 20;
pub const SETTINGS_FILE: &str = "stock_picker.json";

/// Candles by symbol, the stocks with none, and whether they came from the cache.
type FetchedBars = (BTreeMap<String, Vec<DailyBar>>, Vec<String>, bool);

/// Daily candles of the F&O stocks and the last answer, kept between page loads.
pub struct PicksCache {
    pub fetched: Instant,
    pub session_day: NaiveDate,
    pub bars: BTreeMap<String, Vec<DailyBar>>,
    pub missing: Vec<String>,
    /// the last view's picks by symbol (what a trade request executes)
    pub picks: BTreeMap<String, Value>,
}

fn settings_path(dir: &std::path::Path) -> PathBuf {
    dir.join(SETTINGS_FILE)
}

pub fn load_settings(dir: &std::path::Path) -> PickerSettings {
    std::fs::read_to_string(settings_path(dir)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Daily candles from an INDstocks answer (`recorder::stocks::parse_candles`), traded days only.
pub fn parse_daily_candles(body: &Value, codes: &[String], cfg: &dcore::Settings) -> BTreeMap<String, Vec<DailyBar>> {
    let mut out = recorder::stocks::parse_candles(body, codes, cfg);
    for bars in out.values_mut() {
        bars.retain(|b| b.volume.is_finite());
    }
    out
}

fn num(x: f64) -> Value {
    if x.is_finite() {
        json!((x * 10_000.0).round() / 10_000.0)
    } else {
        Value::Null
    }
}

/// A chain view (live or simulated, as `/data/stock_chain` gives it) as the chooser reads it.
pub fn chain_from_view(view: &Value, now: &Dt, cfg: &dcore::Settings, simulated: bool) -> Option<StockChain> {
    let spot = view.get("spot").and_then(Value::as_f64)?;
    let expiry = view.get("expiry").and_then(Value::as_str).and_then(|e| NaiveDate::parse_from_str(e, "%Y-%m-%d").ok())?;
    let lot = view.get("lot_size").and_then(Value::as_f64).unwrap_or(1.0);
    let mut ch = StockChain { spot, expiry: Some(expiry), tau: tau_years(now, expiry, cfg), lot, simulated, calls: vec![], puts: vec![] };
    for r in view.get("rows").and_then(Value::as_array).into_iter().flatten() {
        let Some(strike) = r.get("strike").and_then(Value::as_f64) else { continue };
        for (key, kind) in [("ce", Kind::Upper), ("pe", Kind::Lower)] {
            let leg = &r[key];
            let Some(ltp) = leg.get("ltp").and_then(Value::as_f64).filter(|x| *x > 0.0) else { continue };
            let g = |k: &str| leg.get(k).and_then(Value::as_f64).filter(|x| x.is_finite());
            let q = OptQuote { strike, kind: Some(kind), ltp, iv: g("iv"), oi: g("oi"), bid: g("bid"), ask: g("ask"), instrument: leg.get("instrument").cloned().unwrap_or(Value::Null) };
            if kind == Kind::Upper {
                ch.calls.push(q);
            } else {
                ch.puts.push(q);
            }
        }
    }
    Some(ch)
}

/// The stock options book's open trades, from the simulator's trades on other instruments the picker opened.
/// `prefix`: TITLE_PREFIX for the rule's book, LEARNED_PREFIX for the learned ranking's.
pub fn open_picks(outrights: &Value, prefix: &str) -> Vec<OpenPick> {
    let mut by: BTreeMap<String, OpenPick> = BTreeMap::new();
    for p in outrights.get("positions").and_then(Value::as_array).into_iter().flatten() {
        if p.get("status").and_then(Value::as_str) != Some("open") {
            continue;
        }
        let title = p.get("title").and_then(Value::as_str).unwrap_or("");
        let Some(rest) = title.strip_prefix(prefix) else { continue };
        let parts: Vec<&str> = rest.split(" · ").collect();
        let symbol = parts.first().copied().unwrap_or("").to_string();
        if symbol.is_empty() {
            continue;
        }
        let sector = parts.get(1).copied().unwrap_or(sp::UNKNOWN_SECTOR).to_string();
        let qty = p.get("qty").and_then(Value::as_f64).unwrap_or(0.0);
        let entry = p.get("entry").and_then(Value::as_f64).unwrap_or(0.0);
        let sign = if p.get("side").and_then(Value::as_str) == Some("sell") { -1.0 } else { 1.0 };
        let e = by.entry(symbol.clone()).or_insert(OpenPick { symbol, sector, outlay: 0.0 });
        e.outlay += sign * qty * entry;
    }
    by.into_values().collect()
}

/// One lot of every pick, or the size the settings allow.
fn pick_size(choice: &sp::Choice, s: &PickerSettings) -> sp::Size {
    let mut z = sp::size(choice, s);
    if s.every_pick > 0 && choice.trade != "none" {
        (z.lots, z.needs_pct, z.outlay, z.risk) = (1, None, choice.debit_per_lot, choice.risk_per_lot);
    }
    z
}

/// Why a book has no room for this stock (empty: it has). With every pick taken, only a trade already open on it counts.
fn room(open: &[OpenPick], symbol: &str, sector: &str, outlay: f64, s: &PickerSettings) -> Vec<String> {
    if s.every_pick > 0 {
        return if open.iter().any(|o| o.symbol == symbol) { vec![format!("a trade on {symbol} is already open")] } else { vec![] };
    }
    sp::book_blocks(open, symbol, sector, outlay, s)
}

/// A stock one of the rankings picked, and which way.
struct Want<'a> {
    stock: &'a FnoStock,
    direction: i32,
    close: f64,
    atr: f64,
    confidence: f64,
}

impl DeskState {
    pub fn stock_picker_settings(&self) -> PickerSettings {
        load_settings(&self.shared_dir())
    }

    /// Daily candles of every F&O stock, from the cache when it is fresh enough.
    fn picker_bars(&self, stocks: &[FnoStock], refresh: bool) -> Result<FetchedBars, DeskError> {
        let now = self.now();
        let local = localize(now, &self.cfg);
        let today = local.date_naive();
        let (open, close) = session_bounds(today, &self.cfg);
        let in_session = dcore::clock::is_operating_day(today, &self.holidays()) && now >= open && now <= close;
        {
            let g = self.stock_picks_cache.lock();
            if let Some(c) = g.as_ref() {
                let fresh = if in_session { c.fetched.elapsed().as_secs() < 300 } else { c.session_day == today };
                if fresh && !refresh && !c.bars.is_empty() {
                    return Ok((c.bars.clone(), c.missing.clone(), true));
                }
            }
        }
        let Some(feed) = self.history_feed() else {
            return Err(DeskError::bad("The stock picker reads daily candles from INDstocks: set a valid INDstocks token in Settings."));
        };
        let code_of: Vec<(String, String)> = stocks.iter().map(|s| (s.symbol.clone(), s.equity.rest_code().into_owned())).filter(|(_, c)| !c.is_empty()).collect();
        let start = now - Duration::days(HISTORY_DAYS);
        let mut bars = BTreeMap::new();
        let mut missing = vec![];
        let mut errors = 0usize;
        for group in code_of.chunks(CODES_PER_CALL) {
            let codes: Vec<String> = group.iter().map(|(_, c)| c.clone()).collect();
            let params = [
                ("scrip-codes", codes.join(",")),
                ("start_time", (start.timestamp() * 1000).to_string()),
                ("end_time", (now.timestamp() * 1000).to_string()),
            ];
            match feed.get_json("/market/historical/1day", &params, 20.0) {
                Ok(body) => {
                    let got = parse_daily_candles(&body, &codes, &self.cfg);
                    for (sym, code) in group {
                        match got.get(code) {
                            Some(b) if !b.is_empty() => {
                                bars.insert(sym.clone(), b.clone());
                            }
                            _ => missing.push(sym.clone()),
                        }
                    }
                }
                Err(e) => {
                    errors += 1;
                    log::warn!("stock picker: daily candles failed for {} codes: {e}", codes.len());
                    missing.extend(group.iter().map(|(s, _)| s.clone()));
                }
            }
        }
        if bars.is_empty() && errors > 0 {
            return Err(DeskError::bad("INDstocks did not return daily candles for the F&O stocks. Try again in a minute."));
        }
        let mut g = self.stock_picks_cache.lock();
        let picks = g.as_ref().map(|c| c.picks.clone()).unwrap_or_default();
        *g = Some(PicksCache { fetched: Instant::now(), session_day: today, bars: bars.clone(), missing: missing.clone(), picks });
        Ok((bars, missing, false))
    }

    /// The chain the chooser reads for a pick: live for `expiry` when the broker gives it, else simulated at the
    /// stock's own volatility.
    fn pick_chain(&self, feed: Option<&Arc<dyn crate::feed::DeskFeed>>, stock: &FnoStock, expiry: NaiveDate, spot: f64, atr: f64, now: &Dt) -> (Option<StockChain>, &'static str) {
        if let Some(Some(Ok(view))) = feed.map(|f| f.stock_chain(&stock.symbol, Some(expiry), PICK_CHAIN_EACH_SIDE)) {
            if let Some(ch) = chain_from_view(&view, now, &self.cfg, false).filter(|c| !c.calls.is_empty() || !c.puts.is_empty()) {
                return (Some(ch), "live");
            }
        }
        let iv = sp::stock_vol_from_atr(atr, spot).clamp(0.10, 1.5);
        let expiries: Vec<NaiveDate> = stock.expiries.iter().copied().collect();
        let name = stock.equity.name().into_owned();
        let args = SimChainArgs {
            symbol: &stock.symbol,
            name: &name,
            spot,
            iv,
            expiry,
            expiries: &expiries,
            each_side: PICK_CHAIN_EACH_SIDE,
            step: sc::sim_strike_step(spot),
            lot_size: stock.lot_size,
        };
        let view = sc::simulated_chain(&args, now, &self.cfg);
        (chain_from_view(&view, now, &self.cfg, true), "simulated")
    }

    /// Adds to `p` what a pick needs whichever ranking chose it: levels, an option trade, its size, room in the book.
    #[allow(clippy::too_many_arguments)]
    fn pick_view(&self, mut p: Map<String, Value>, w: &Want, feed: &Arc<dyn crate::feed::DeskFeed>, open: &[OpenPick], today: NaiveDate, now: &Dt, s: &PickerSettings) -> Value {
        let d = w.direction as f64;
        let sector = sp::sector_of(&w.stock.symbol);
        p.insert("symbol".into(), json!(w.stock.symbol));
        p.insert("sector".into(), json!(sector));
        p.insert("direction".into(), json!(if w.direction > 0 { "up" } else { "down" }));
        p.insert("confidence".into(), num(w.confidence));
        p.insert("close".into(), num(w.close));
        p.insert("atr".into(), num(w.atr));
        p.insert("stock_stop".into(), num(w.close - d * s.stop_atr * w.atr));
        p.insert("stock_target".into(), num(w.close + d * s.target_atr * w.atr));
        p.insert("lot_size".into(), json!(w.stock.lot_size));
        let expiries: Vec<NaiveDate> = w.stock.expiries.iter().copied().collect();
        let Some(expiry) = sp::choose_expiry(&expiries, today, s) else {
            p.insert("choice".into(), json!({"trade": "none", "reason": "no expiry far enough out to close before expiry week"}));
            p.insert("can_trade".into(), json!(false));
            return Value::Object(p);
        };
        p.insert("expiry".into(), json!(date_iso(expiry)));
        let (chain, chain_from) = self.pick_chain(Some(feed), w.stock, expiry, w.close, w.atr, now);
        p.insert("chain".into(), json!(chain_from));
        // the stock's price the option's stop and target are worked out from
        p.insert("spot".into(), num(chain.as_ref().map_or(f64::NAN, |c| c.spot)));
        let choice = match &chain {
            Some(ch) => sp::choose_option(ch, w.direction, w.atr, w.confidence, self.cfg.carry_rate, s),
            None => sp::choose_option(&StockChain::default(), 0, w.atr, 0.0, self.cfg.carry_rate, s),
        };
        let size = pick_size(&choice, s);
        let mut reasons = if choice.trade == "none" { vec![] } else { room(open, &w.stock.symbol, sector, size.outlay, s) };
        if choice.trade != "none" {
            reasons.extend(self.dates_against(&w.stock.symbol, s));
        }
        if choice.trade != "none" && size.lots == 0 {
            reasons.push(format!("one lot risks {:.2}% of the bucket, above the {:.2}% per trade", size.needs_pct.unwrap_or(0.0), s.risk_pct));
        }
        p.insert("can_trade".into(), json!(choice.trade != "none" && reasons.is_empty()));
        p.insert("blocked".into(), json!(reasons));
        p.insert("size".into(), serde_json::to_value(&size).unwrap_or(Value::Null));
        p.insert("choice".into(), serde_json::to_value(&choice).unwrap_or(Value::Null));
        Value::Object(p)
    }

    /// The learned ranking's picks of the last evening, from the prediction log (`recorder::stocks`, on whichever
    /// server it runs), each with an option trade as the rule's picks get, and how both rankings have done so far.
    #[allow(clippy::too_many_arguments)]
    fn learned_picks(&self, stocks: &BTreeMap<&str, &FnoStock>, bars: &BTreeMap<String, Vec<DailyBar>>, feed: &Arc<dyn crate::feed::DeskFeed>, outrights: &Value, today: NaiveDate, now: &Dt, s: &PickerSettings) -> Value {
        let v = self.recorder_impl("picker", &Default::default()).unwrap_or_else(|e| recorder::views::not_ready(&e.to_string()));
        if v["ready"] != true {
            return json!({"ready": false, "why": v["why"], "picks": []});
        }
        let day = v["day"].as_str().unwrap_or("");
        if NaiveDate::parse_from_str(day, "%Y-%m-%d").is_ok_and(|d| (today - d).num_days() > 5) {
            return json!({"ready": false, "why": format!("the evening job of the stock models last ran on {day}"), "picks": [], "so_far": v["so_far"]});
        }
        // it gives no chance of its own: the option chooser gets the average one of the rule's picks that evening,
        // so that both rankings' picks meet the same bar
        let said: Vec<f64> = v["rule"].as_array().into_iter().flatten().filter_map(|x| x["confidence"].as_f64()).collect();
        let confidence = if said.is_empty() { 0.5 } else { said.iter().sum::<f64>() / said.len() as f64 };
        let open = open_picks(outrights, LEARNED_PREFIX);
        let picks = self.logged_picks(&v, "learned", confidence, &open, stocks, bars, feed, today, now, s);
        let used: f64 = open.iter().map(|o| o.outlay).sum();
        json!({"ready": true, "day": v["day"], "version": "v1 (learned)", "picks": picks, "so_far": v["so_far"], "how": v["how"],
               "book": {"open": open, "used": num(used), "bucket": s.bucket, "max_open": s.max_open}})
    }

    /// The picks one ranking (`list`: "rule" or "learned") logged that evening, each with an option trade at today's prices.
    #[allow(clippy::too_many_arguments)]
    fn logged_picks(&self, v: &Value, list: &str, confidence: f64, open: &[OpenPick], stocks: &BTreeMap<&str, &FnoStock>, bars: &BTreeMap<String, Vec<DailyBar>>, feed: &Arc<dyn crate::feed::DeskFeed>, today: NaiveDate, now: &Dt, s: &PickerSettings) -> Vec<Value> {
        let mut picks = vec![];
        for x in v[list].as_array().into_iter().flatten() {
            let sym = x["symbol"].as_str().unwrap_or("");
            let (Some(stock), Some(direction)) = (stocks.get(sym), x["side"].as_i64()) else { continue };
            let logged = (x["close"].as_f64().unwrap_or(f64::NAN), x["atr"].as_f64().unwrap_or(f64::NAN));
            let (close, atr) = bars.get(sym).and_then(|b| sp::measures(b)).map_or(logged, |m| (m.close, m.atr));
            if !(close > 0.0 && atr > 0.0) {
                continue;
            }
            let mut p = Map::new();
            p.insert("rank".into(), x["rank"].clone());
            p.insert("score".into(), x["score"].clone());
            p.insert("day".into(), v["day"].clone());
            p.insert("why".into(), json!(format!("number {} of {} on {}", x["rank"], if list == "learned" { "the learned ranking" } else { "today's rule" }, v["day"].as_str().unwrap_or(""))));
            let w = Want { stock, direction: direction as i32, close, atr, confidence };
            picks.push(self.pick_view(p, &w, feed, open, today, now, s));
        }
        picks
    }

    /// Reads the ban list and results dates once for all the picks of one answer (they may be on the other server).
    fn read_picker_dates(&self) -> bool {
        let c = self.recorder_impl("calendar", &Default::default()).ok().filter(|c| c["ready"] == true);
        let there = c.is_some();
        *self.picker_dates.lock() = c;
        there
    }

    /// Why a trade on this stock should not open on these dates: the exchange's F&O ban list, and results due while it
    /// would be held. Empty when the recorders have not saved them.
    fn dates_against(&self, symbol: &str, s: &PickerSettings) -> Vec<String> {
        let seen = self.picker_dates.lock();
        let Some(c) = seen.as_ref() else { return vec![] };
        let mut out = vec![];
        if c["banned"].as_array().into_iter().flatten().any(|x| x == symbol) {
            out.push("in the F&O ban list".to_string());
        }
        let most = s.hold_days * 7 / 5;
        if let Some(r) = c["results"].as_array().into_iter().flatten().find(|r| r["symbol"] == symbol && (0..=most).contains(&r["days_away"].as_i64().unwrap_or(-1))) {
            out.push(format!("reports results on {}", NaiveDate::parse_from_str(r["day"].as_str().unwrap_or(""), "%Y-%m-%d").map(|d| d.format("%-d %b").to_string()).unwrap_or_default()));
        }
        out
    }

    /// The two books' day, with no page open: at 9:20 one lot of every pick of the evening before, and at 15:20 the trades
    /// that have had their sessions (or whose expiry week begins) are closed. Simulator only, and only with `every_pick`.
    /// The broker's calls take a while, so it runs on a thread of its own.
    pub(crate) fn picker_beat(&self) {
        use std::sync::atomic::Ordering;
        let now = self.now();
        let local = localize(now, &self.cfg);
        let today = local.date_naive();
        let minute = i64::from(local.hour() * 60 + local.minute());
        let opening = (OPEN_AT..OPEN_AT + 30).contains(&minute);
        let closing = (CLOSE_AT..CLOSE_AT + 9).contains(&minute);
        if !(opening || closing) || !dcore::underlyings::active().is_nifty() || !dcore::clock::is_operating_day(today, &self.holidays()) {
            return;
        }
        // a closed market the calendar does not know: the prices are the last session's
        if self.algo_auto.frozen_on(today) {
            return;
        }
        if self.active_feed().is_none() || self.stock_picker_settings().every_pick == 0 {
            return;
        }
        let part = (today, opening);
        if *self.picker_done.lock() == Some(part) || self.picker_busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = self.arc();
        let run = move || {
            match if opening { me.open_every_pick() } else { Ok(me.close_old_picks()) } {
                Ok(lines) => {
                    *me.picker_done.lock() = Some(part);
                    for t in lines {
                        me.inner.lock().note(&now, "simlab", &t, vec![crate::state::on_stocks()]);
                    }
                    me.mark_dirty();
                }
                // tried again on a later beat of the same half hour
                Err(e) => log::warn!("stock picks at {minute}: {e}"),
            }
            me.picker_busy.store(false, Ordering::SeqCst);
        };
        if std::thread::Builder::new().name("stock-picks".into()).spawn(run).is_err() {
            self.picker_busy.store(false, Ordering::SeqCst);
        }
    }

    /// One lot of every pick both rankings logged the evening before, each in its own book.
    pub fn open_every_pick(&self) -> Result<Vec<String>, DeskError> {
        let v = self.recorder_impl("picker", &Default::default())?;
        let now = self.now();
        let today = localize(now, &self.cfg).date_naive();
        let day = NaiveDate::parse_from_str(v["day"].as_str().unwrap_or(""), "%Y-%m-%d").ok();
        if v["ready"] != true || !day.is_some_and(|d| d < today && (today - d).num_days() <= 5) {
            return Ok(vec!["Stock picks: no lists from the evening before, so nothing was opened.".into()]);
        }
        let feed = self.active_feed().ok_or_else(|| DeskError::bad("no broker connected"))?;
        let stocks = match feed.fno_stocks() {
            Some(Ok(l)) => l,
            Some(Err(e)) => return Err(crate::live::broker_err(e)),
            None => return Err(DeskError::bad(format!("{} cannot list F&O stocks", feed.name()))),
        };
        let by_symbol: BTreeMap<&str, &FnoStock> = stocks.iter().map(|x| (x.symbol.as_str(), x)).collect();
        let s = self.stock_picker_settings();
        self.read_picker_dates();
        let said: Vec<f64> = v["rule"].as_array().into_iter().flatten().filter_map(|x| x["confidence"].as_f64()).collect();
        let confidence = if said.is_empty() { 0.5 } else { said.iter().sum::<f64>() / said.len() as f64 };
        let mut lines = vec![];
        for (list, prefix, name) in [("rule", TITLE_PREFIX, "today's rule"), ("learned", LEARNED_PREFIX, "the learned ranking")] {
            let open = open_picks(&self.inner.lock().simlab.outrights_view(), prefix);
            let picks = self.logged_picks(&v, list, confidence, &open, &by_symbol, &BTreeMap::new(), &feed, today, &now, &s);
            let (mut opened, mut left, mut on_stock, mut bare) = (vec![], vec![], vec![], vec![]);
            for p in &picks {
                let sym = p["symbol"].as_str().unwrap_or("").to_string();
                if p["can_trade"] != true {
                    let why = p["blocked"][0].as_str().or(p["choice"]["reason"].as_str()).unwrap_or("no option trade");
                    left.push(format!("{sym} ({why})"));
                    continue;
                }
                // the stock's price read with the chain a moment ago: the trade keeps it as its price at entry
                if let Some(x) = p["spot"].as_f64().filter(|_| p["chain"] == "live") {
                    self.inner.lock().simlab.set_stock_spot(&sym, x);
                }
                match self.open_pick(p, &sym, prefix, &s) {
                    Ok(r) => {
                        if r["levels_on"] == "stock" {
                            on_stock.push(sym.clone());
                        }
                        if r["levels_on"] == "none" {
                            bare.push(sym.clone());
                        }
                        opened.push(sym);
                    }
                    Err(e) => left.push(format!("{sym} ({e})")),
                }
            }
            let mut t = format!("Stock picks of {name}: {}", if opened.is_empty() { "nothing opened".into() } else { format!("one lot each of {} opened in the simulator", opened.join(", ")) });
            if !on_stock.is_empty() {
                t += &format!(". The stop and target of {} are on the stock's price", on_stock.join(", "));
            }
            if !bare.is_empty() {
                t += &format!(". {} opened with no stop or target", bare.join(", "));
            }
            if !left.is_empty() {
                t += &format!(". Left out: {}", left.join(", "));
            }
            lines.push(t + ".");
        }
        Ok(lines)
    }

    /// Closes the books' trades that have been held for their sessions, or whose expiry week begins.
    pub fn close_old_picks(&self) -> Vec<String> {
        let s = self.stock_picker_settings();
        let today = localize(self.now(), &self.cfg).date_naive();
        let hol = self.holidays();
        let due: Vec<(String, String)> = self.inner.lock().simlab.outrights.iter()
            .filter(|p| p.status == "open" && (p.title.starts_with(TITLE_PREFIX) || p.title.starts_with(LEARNED_PREFIX)))
            .filter(|p| {
                let from = localize(p.opened_at, &self.cfg).date_naive();
                let held = dcore::clock::trading_days(from, today, &hol).len() as i64 - 1;
                let expiry = p.instrument["expiry"].as_str().and_then(|e| NaiveDate::parse_from_str(e.get(..10)?, "%Y-%m-%d").ok());
                held >= s.hold_days || expiry.is_some_and(|e| (e - today).num_days() <= s.exit_before_expiry_days)
            })
            .map(|p| (p.trade_id.clone(), p.title.clone()))
            .collect();
        due.into_iter()
            .map(|(id, title)| match self.simlab_action_impl(&json!({"action": "outright_exit", "trade_id": id})) {
                Ok(_) => format!("{title}: closed after its {} sessions.", s.hold_days),
                Err(e) => format!("{title}: could not be closed: {e}"),
            })
            .collect()
    }

    /// GET /data/stock_picks?refresh=1: the scan, an option trade per pick, its size and room in the book.
    pub fn stock_picks_impl(&self, refresh: bool) -> Result<Value, DeskError> {
        // a guest starts no scan and moves no pick the owner may be about to trade: the last answer the desk gave stands
        if dcore::guest::on() {
            return Ok(self.stock_picks_last.lock().clone().unwrap_or_else(|| {
                let settings = serde_json::to_value(self.stock_picker_settings()).unwrap_or(Value::Null);
                json!({"live": false, "picks": [], "settings": settings, "not_checked": [],
                       "hint": "The desk has not scanned the stocks since it last started. The picks show here after its next scan."})
            }));
        }
        let v = self.stock_picks_scan(refresh)?;
        if v["live"] == true {
            *self.stock_picks_last.lock() = Some(v.clone());
        }
        Ok(v)
    }

    fn stock_picks_scan(&self, refresh: bool) -> Result<Value, DeskError> {
        let s = self.stock_picker_settings();
        let settings = serde_json::to_value(&s).unwrap_or(Value::Null);
        let not_checked: Vec<&str> = if self.read_picker_dates() { vec![] } else { vec!["the F&O ban list", "results dates"] };
        let base = |hint: &str| json!({"live": false, "picks": [], "settings": settings, "hint": hint, "not_checked": not_checked});
        let Some(feed) = self.active_feed() else {
            return Ok(base("Connect INDstocks in Broker settings: the picker scans every F&O stock's daily candles from it. Trades it opens stay in the simulator."));
        };
        let stocks = match feed.fno_stocks() {
            None => return Ok(base(&format!("{} cannot list F&O stocks, so the picker has nothing to scan.", feed.name()))),
            Some(Err(feeds::feeds::BrokerError::TokenExpired(m))) => {
                let mut v = base(&m);
                v["needs_token"] = json!(true);
                return Ok(v);
            }
            Some(Err(e)) => return Err(crate::live::broker_err(e)),
            Some(Ok(l)) => l,
        };
        let (bars, missing, cached) = self.picker_bars(&stocks, refresh)?;
        let now = self.now();
        let today = localize(now, &self.cfg).date_naive();
        let res = sp::scan(&bars, &s, &[], &[]);
        let by_symbol: BTreeMap<&str, &FnoStock> = stocks.iter().map(|x| (x.symbol.as_str(), x)).collect();
        let outrights = self.inner.lock().simlab.outrights_view();
        let open = open_picks(&outrights, TITLE_PREFIX);
        let mut picks = vec![];
        let mut stored = BTreeMap::new();
        for (rank, row) in res.picks.iter().enumerate() {
            let m = &row.measures;
            let sig = row.signal.clone().expect("picks carry a signal");
            let Some(stock) = by_symbol.get(row.symbol.as_str()) else { continue };
            let mut p = Map::new();
            p.insert("rank".into(), json!(rank + 1));
            p.insert("score".into(), num(sig.score));
            p.insert("expected_move_atr".into(), num(sig.expected_move_atr));
            p.insert("why".into(), json!(sp::why(m, &sig)));
            p.insert("moving".into(), json!(row.moving));
            p.insert("day".into(), json!(date_iso(m.day)));
            let w = Want { stock, direction: sig.direction, close: m.close, atr: m.atr, confidence: sig.confidence };
            let v = self.pick_view(p, &w, &feed, &open, today, &now, &s);
            stored.insert(row.symbol.clone(), v.clone());
            picks.push(v);
        }
        let learned = self.learned_picks(&by_symbol, &bars, &feed, &outrights, today, &now, &s);
        for v in learned["picks"].as_array().into_iter().flatten() {
            stored.insert(format!("{LEARNED_KEY}{}", v["symbol"].as_str().unwrap_or("")), v.clone());
        }
        if let Some(c) = self.stock_picks_cache.lock().as_mut() {
            c.picks = stored;
        }
        let used: f64 = open.iter().map(|o| o.outlay).sum();
        Ok(json!({
            "live": true,
            "source": feed.name(),
            "at": dt_iso(&now),
            "cached": cached,
            "version": "v0 (rule)",
            "scanned": res.scanned,
            "listed": stocks.len(),
            "no_candles": missing.len(),
            "short_history": res.short_history.len(),
            "filtered": res.filtered,
            "moving": res.moving,
            "picks": picks,
            "learned": learned,
            "book": {"open": open, "used": num(used), "bucket": s.bucket, "max_open": s.max_open},
            "settings": settings,
            "not_checked": not_checked,
        }))
    }

    /// POST /data/stock_picks: {"action": "trade", "symbol", "ranking": "rule" or "learned"} opens the pick's option trade in the simulator (after
    /// the book is checked again); {"action": "settings", ...} saves the picker's settings.
    pub fn stock_picks_action_impl(&self, body: &Value) -> Result<Value, DeskError> {
        let action = body.get("action").and_then(Value::as_str).unwrap_or("");
        match action {
            "settings" => self.save_picker_settings(body),
            "trade" => self.trade_pick(body),
            other => Err(DeskError::bad(format!("unknown stock picker action {other:?} (trade or settings)"))),
        }
    }

    fn save_picker_settings(&self, body: &Value) -> Result<Value, DeskError> {
        let mut cur = serde_json::to_value(self.stock_picker_settings()).unwrap_or_else(|_| json!({}));
        let Some(obj) = body.as_object() else { return Err(DeskError::bad("request body must be a JSON object")) };
        let defaults = serde_json::to_value(PickerSettings::default()).unwrap_or_else(|_| json!({}));
        for (k, v) in obj {
            if k == "action" {
                continue;
            }
            let Some(old) = defaults.get(k) else {
                return Err(DeskError::bad(format!("{k} is not a stock picker setting")));
            };
            let x = match v {
                Value::Number(n) => n.as_f64(),
                Value::String(t) => t.trim().replace(',', "").parse::<f64>().ok(),
                _ => None,
            }
            .filter(|x| x.is_finite() && *x >= 0.0)
            .ok_or_else(|| DeskError::bad(format!("{k} must be a number, 0 or more")))?;
            if k == "risk_pct" && x > 10.0 {
                return Err(DeskError::bad("risk_pct is a percent of the bucket per trade, at most 10"));
            }
            cur[k] = if old.is_u64() || old.is_i64() { json!(x.round() as i64) } else { json!(x) };
        }
        let s: PickerSettings = serde_json::from_value(cur).map_err(|e| DeskError::bad(format!("settings: {e}")))?;
        let path = settings_path(&self.shared_dir());
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let text = serde_json::to_string_pretty(&s).unwrap_or_default();
        std::fs::write(&path, text).map_err(|e| DeskError::internal("OSError", format!("could not save the picker settings: {e}")))?;
        Ok(json!({"settings": s}))
    }

    fn trade_pick(&self, body: &Value) -> Result<Value, DeskError> {
        let symbol = body.get("symbol").and_then(Value::as_str).unwrap_or("").trim().to_uppercase();
        let (prefix, key) = match body.get("ranking").and_then(Value::as_str).unwrap_or("rule") {
            "rule" => (TITLE_PREFIX, symbol.clone()),
            "learned" => (LEARNED_PREFIX, format!("{LEARNED_KEY}{symbol}")),
            other => return Err(DeskError::bad(format!("ranking {other:?} is not rule or learned"))),
        };
        let pick = self.stock_picks_cache.lock().as_ref().and_then(|c| c.picks.get(&key).cloned());
        let Some(pick) = pick else {
            return Err(DeskError::bad(format!("{symbol} is not in the latest picks; scan again first")));
        };
        let s = self.stock_picker_settings();
        self.open_pick(&pick, &symbol, prefix, &s)
    }

    /// A stop and a target on the stock's own price, one normal day against the pick and two for it (`stop_atr`,
    /// `target_atr`), as a pair of GTT exits. False when the pick has no price or the exits were refused.
    fn levels_on_stock(&self, pick: &Value, trade_id: &str, s: &PickerSettings) -> bool {
        let (Some(spot), Some(atr)) = (pick["spot"].as_f64().filter(|x| *x > 0.0), pick["atr"].as_f64().filter(|x| *x > 0.0)) else { return false };
        let up = pick["direction"] == "up";
        let d = if up { 1.0 } else { -1.0 };
        let paise = |x: f64| (x * 100.0).round() / 100.0;
        let (stop, target) = (paise(spot - d * s.stop_atr * atr), paise(spot + d * s.target_atr * atr));
        let (on_stop, on_target) = if up { ("spot_below", "spot_above") } else { ("spot_above", "spot_below") };
        match self.inner.lock().simlab.place_stock_exit_gtt(trade_id, None, &[(on_stop.into(), stop), (on_target.into(), target)]) {
            Ok(()) => true,
            Err(e) => {
                log::error!("stock picks: {trade_id} has no stop: {e}");
                false
            }
        }
    }

    /// Opens one pick's option trade in the simulator, in the book `prefix` names.
    fn open_pick(&self, pick: &Value, symbol: &str, prefix: &str, s: &PickerSettings) -> Result<Value, DeskError> {
        let choice = &pick["choice"];
        let trade = choice["trade"].as_str().unwrap_or("none");
        let lots = pick["size"]["lots"].as_i64().unwrap_or(0);
        if trade == "none" || lots <= 0 {
            return Err(DeskError::bad(format!("{symbol} has no option trade that fits the settings")));
        }
        let sector = pick["sector"].as_str().unwrap_or(sp::UNKNOWN_SECTOR).to_string();
        // the book again: a trade may have opened since the scan
        let open = open_picks(&self.inner.lock().simlab.outrights_view(), prefix);
        let blocks = room(&open, symbol, &sector, pick["size"]["outlay"].as_f64().unwrap_or(0.0), s);
        if !blocks.is_empty() {
            return Err(DeskError::bad(format!("No room in the stock options book: {}.", blocks.join("; "))));
        }
        let lot = pick["lot_size"].as_f64().unwrap_or(1.0).max(1.0);
        let qty = lots as f64 * lot;
        let title = format!("{prefix}{symbol} · {sector} · {}", trade.replace('_', " "));
        let legs = choice["legs"].as_array().cloned().unwrap_or_default();
        let single = legs.len() == 1;
        let mut opened: Vec<String> = vec![];
        let mut notes: Vec<String> = vec![];
        let mut levels_on = if single { "option" } else { "none" };
        for leg in &legs {
            let before: Vec<String> = self.inner.lock().simlab.outrights.iter().map(|p| p.trade_id.clone()).collect();
            let mut req = json!({
                "action": "outright_execute", "title": title, "instrument": leg["instrument"], "side": leg["side"],
                "qty": qty, "price": leg["price"],
                "advice": {"via": if prefix == LEARNED_PREFIX { "learned picker" } else { "picker" }, "why": pick["why"], "side": pick["direction"]},
            });
            // a single bought option carries the option's prices at the stock's stop and target
            if single {
                req["sl_price"] = num((leg["at_stop"].as_f64().unwrap_or(0.0) * 20.0).round() / 20.0);
                req["target_price"] = num((leg["at_target"].as_f64().unwrap_or(0.0) * 20.0).round() / 20.0);
            }
            if let Some(first) = opened.first() {
                req["basket"] = json!(first);
            }
            let mut res = self.simlab_action_impl(&req);
            if res.is_err() && single {
                // The option costs less than its worth at the stop, or more than at the target: the broker's volatility
                // does not fit the price it trades at. The trade opens without those, and gets them on the stock below.
                if let Some(m) = req.as_object_mut() {
                    m.remove("sl_price");
                    m.remove("target_price");
                }
                res = self.simlab_action_impl(&req);
                levels_on = "none";
            }
            match res {
                Ok(_) => {
                    let new = self.inner.lock().simlab.outrights.iter().map(|p| p.trade_id.clone()).find(|t| !before.contains(t));
                    opened.extend(new);
                }
                Err(e) => {
                    for tid in &opened {
                        let _ = self.simlab_action_impl(&json!({"action": "outright_remove", "trade_id": tid}));
                    }
                    return Err(e);
                }
            }
        }
        if single && levels_on == "none" {
            let first = opened.first().cloned().unwrap_or_default();
            if self.levels_on_stock(pick, &first, s) {
                levels_on = "stock";
                notes.push("The option's price does not fit its stop and target, so they are on the stock's price, as GTT exits.".into());
            } else {
                notes.push("The trade opened without its stop and target; set them on the trade.".into());
            }
        }
        if !single {
            notes.push("A spread opens with no stop or target. Set them on the basket in the simulator.".into());
        }
        let now = self.now();
        self.inner.lock().note(&now, "info", &format!("Stock picker: {title}, {lots} lot(s) in the simulator"), vec![crate::state::on_stocks()]);
        Ok(json!({"opened": opened, "title": title, "lots": lots, "qty": qty, "notes": notes, "levels_on": levels_on,
                  "outrights": self.inner.lock().simlab.outrights_view()}))
    }
}
