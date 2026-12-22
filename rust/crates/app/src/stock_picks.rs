//! The stock options picker on the Market page (plan Part 2b): the scan over every F&O stock, an option trade
//! (or none) for each pick, its size, and room in the stock options book. Trades go into the simulator only, as
//! trades on other instruments (`outright_execute`); nothing reaches the broker.
//!
//! Data: the F&O stock list and their daily candles come from the live broker (INDstocks), the candles in groups
//! of codes per call, kept for 5 minutes in market hours and until the next session otherwise. Each pick's chain
//! is the live one for the chosen expiry; when the broker cannot give it, a simulated chain at the stock's own
//! volatility stands in (its prices then move only with time, as on the stock chain card).
//!
//! Not checked yet, and said so on the page: the F&O ban list and results dates (no live source wired), and
//! cash-only stocks (breakout suggestions come later).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use chrono::{Duration, NaiveDate};
use dcore::clock::{date_iso, dt_iso, localize, market_zone, session_bounds, tau_years, weekday, Dt};
use dcore::model::Kind;
use feeds::stock_chain::{self as sc, FnoStock, SimChainArgs};
use quant::stock_picker::{self as sp, DailyBar, OpenPick, OptQuote, PickerSettings, StockChain};
use serde_json::{json, Map, Value};
use server::DeskError;

use crate::state::DeskState;

/// Codes per history call.
pub const CODES_PER_CALL: usize = 25;
/// Calendar days of daily candles asked for (about 85 sessions: 60 are needed).
pub const HISTORY_DAYS: i64 = 125;
/// Strikes each side of the money in a pick's chain.
pub const PICK_CHAIN_EACH_SIDE: i64 = 12;
/// Simulator trades opened by the picker carry this title prefix ("Picker · SYMBOL · Sector · trade").
pub const TITLE_PREFIX: &str = "Picker · ";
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

/// Daily candles from an INDstocks `/market/historical/1day` answer: {code: [DailyBar]}, oldest first.
pub fn parse_daily_candles(body: &Value, codes: &[String], cfg: &dcore::Settings) -> BTreeMap<String, Vec<DailyBar>> {
    let tz = market_zone(cfg);
    let mut out = BTreeMap::new();
    for code in codes {
        let Some(Value::Array(candles)) = body.get("data").and_then(|d| d.get(code)).and_then(|c| c.get("candles")) else { continue };
        let f = |c: &Value, k: &[&str]| k.iter().find_map(|k| c.get(*k).and_then(Value::as_f64)).unwrap_or(f64::NAN);
        let mut bars: Vec<DailyBar> = candles
            .iter()
            .filter_map(|c| {
                let ts = c.get("ts").and_then(Value::as_f64)?;
                let secs = if ts > 1e11 { (ts / 1000.0) as i64 } else { ts as i64 };
                let day = chrono::DateTime::from_timestamp(secs, 0)?.with_timezone(&tz).date_naive();
                let b = DailyBar { day, open: f(c, &["o", "open"]), high: f(c, &["h", "high"]), low: f(c, &["l", "low"]), close: f(c, &["c", "close"]), volume: f(c, &["v", "volume"]) };
                [b.open, b.high, b.low, b.close, b.volume].iter().all(|x| x.is_finite()).then_some(b).filter(|b| b.close > 0.0)
            })
            .collect();
        bars.sort_by_key(|b| b.day);
        bars.dedup_by_key(|b| b.day);
        out.insert(code.clone(), bars);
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
pub fn open_picks(outrights: &Value) -> Vec<OpenPick> {
    let mut by: BTreeMap<String, OpenPick> = BTreeMap::new();
    for p in outrights.get("positions").and_then(Value::as_array).into_iter().flatten() {
        if p.get("status").and_then(Value::as_str) != Some("open") {
            continue;
        }
        let title = p.get("title").and_then(Value::as_str).unwrap_or("");
        let Some(rest) = title.strip_prefix(TITLE_PREFIX) else { continue };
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
        let in_session = weekday(today) < 5 && now >= open && now <= close;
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

    /// GET /data/stock_picks?refresh=1: the scan, an option trade per pick, its size and room in the book.
    pub fn stock_picks_impl(&self, refresh: bool) -> Result<Value, DeskError> {
        let s = self.stock_picker_settings();
        let settings = serde_json::to_value(&s).unwrap_or(Value::Null);
        let not_checked = ["the F&O ban list", "results dates", "cash-only stocks (breakout suggestions come later)"];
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
        let open = open_picks(&self.inner.lock().simlab.outrights_view());
        let mut picks = vec![];
        let mut stored = BTreeMap::new();
        for (rank, row) in res.picks.iter().enumerate() {
            let m = &row.measures;
            let sig = row.signal.clone().expect("picks carry a signal");
            let sector = sp::sector_of(&row.symbol);
            let mut p = Map::new();
            p.insert("rank".into(), json!(rank + 1));
            p.insert("symbol".into(), json!(row.symbol));
            p.insert("sector".into(), json!(sector));
            p.insert("direction".into(), json!(if sig.direction > 0 { "up" } else { "down" }));
            p.insert("score".into(), num(sig.score));
            p.insert("expected_move_atr".into(), num(sig.expected_move_atr));
            p.insert("confidence".into(), num(sig.confidence));
            p.insert("why".into(), json!(sp::why(m, &sig)));
            p.insert("moving".into(), json!(row.moving));
            p.insert("close".into(), num(m.close));
            p.insert("atr".into(), num(m.atr));
            p.insert("day".into(), json!(date_iso(m.day)));
            p.insert("stock_stop".into(), num(m.close - sig.direction as f64 * s.stop_atr * m.atr));
            p.insert("stock_target".into(), num(m.close + sig.direction as f64 * s.target_atr * m.atr));
            let Some(stock) = by_symbol.get(row.symbol.as_str()) else { continue };
            p.insert("lot_size".into(), json!(stock.lot_size));
            let expiries: Vec<NaiveDate> = stock.expiries.iter().copied().collect();
            let Some(expiry) = sp::choose_expiry(&expiries, today, &s) else {
                p.insert("choice".into(), json!({"trade": "none", "reason": "no expiry far enough out to close before expiry week"}));
                p.insert("can_trade".into(), json!(false));
                picks.push(Value::Object(p));
                continue;
            };
            p.insert("expiry".into(), json!(date_iso(expiry)));
            let (chain, chain_from) = self.pick_chain(Some(&feed), stock, expiry, m.close, m.atr, &now);
            p.insert("chain".into(), json!(chain_from));
            let choice = match &chain {
                Some(ch) => sp::choose_option(ch, sig.direction, m.atr, sig.confidence, self.cfg.carry_rate, &s),
                None => sp::choose_option(&StockChain::default(), 0, m.atr, 0.0, self.cfg.carry_rate, &s),
            };
            let size = sp::size(&choice, &s);
            let blocks = if choice.trade == "none" { vec![] } else { sp::book_blocks(&open, &row.symbol, sector, size.outlay, &s) };
            let mut reasons: Vec<String> = blocks.clone();
            if choice.trade != "none" && size.lots == 0 {
                reasons.push(format!("one lot risks {:.2}% of the bucket, above the {:.2}% per trade", size.needs_pct.unwrap_or(0.0), s.risk_pct));
            }
            p.insert("can_trade".into(), json!(choice.trade != "none" && reasons.is_empty()));
            p.insert("blocked".into(), json!(reasons));
            p.insert("size".into(), serde_json::to_value(&size).unwrap_or(Value::Null));
            p.insert("choice".into(), serde_json::to_value(&choice).unwrap_or(Value::Null));
            let v = Value::Object(p);
            stored.insert(row.symbol.clone(), v.clone());
            picks.push(v);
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
            "book": {"open": open, "used": num(used), "bucket": s.bucket, "max_open": s.max_open},
            "settings": settings,
            "not_checked": not_checked,
        }))
    }

    /// POST /data/stock_picks: {"action": "trade", "symbol"} opens the pick's option trade in the simulator (after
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
        let pick = self.stock_picks_cache.lock().as_ref().and_then(|c| c.picks.get(&symbol).cloned());
        let Some(pick) = pick else {
            return Err(DeskError::bad(format!("{symbol} is not in the latest picks; scan again first")));
        };
        let s = self.stock_picker_settings();
        let choice = &pick["choice"];
        let trade = choice["trade"].as_str().unwrap_or("none");
        let lots = pick["size"]["lots"].as_i64().unwrap_or(0);
        if trade == "none" || lots <= 0 {
            return Err(DeskError::bad(format!("{symbol} has no option trade that fits the settings")));
        }
        let sector = pick["sector"].as_str().unwrap_or(sp::UNKNOWN_SECTOR).to_string();
        // the book again: a trade may have opened since the scan
        let open = open_picks(&self.inner.lock().simlab.outrights_view());
        let blocks = sp::book_blocks(&open, &symbol, &sector, pick["size"]["outlay"].as_f64().unwrap_or(0.0), &s);
        if !blocks.is_empty() {
            return Err(DeskError::bad(format!("No room in the stock options book: {}.", blocks.join("; "))));
        }
        let lot = pick["lot_size"].as_f64().unwrap_or(1.0).max(1.0);
        let qty = lots as f64 * lot;
        let title = format!("{TITLE_PREFIX}{symbol} · {sector} · {}", trade.replace('_', " "));
        let legs = choice["legs"].as_array().cloned().unwrap_or_default();
        let single = legs.len() == 1;
        let mut opened: Vec<String> = vec![];
        let mut notes: Vec<String> = vec![];
        for leg in &legs {
            let before: Vec<String> = self.inner.lock().simlab.outrights.iter().map(|p| p.trade_id.clone()).collect();
            let mut req = json!({
                "action": "outright_execute", "title": title, "instrument": leg["instrument"], "side": leg["side"],
                "qty": qty, "price": leg["price"],
                "advice": {"via": "picker", "why": pick["why"], "side": pick["direction"]},
            });
            // a single bought option carries the option's prices at the stock's stop and target
            if single {
                req["sl_price"] = num((leg["at_stop"].as_f64().unwrap_or(0.0) * 20.0).round() / 20.0);
                req["target_price"] = num((leg["at_target"].as_f64().unwrap_or(0.0) * 20.0).round() / 20.0);
            }
            let mut res = self.simlab_action_impl(&req);
            if res.is_err() && single {
                // the live price moved past a level since the scan: open it without levels and say so
                if let Some(m) = req.as_object_mut() {
                    m.remove("sl_price");
                    m.remove("target_price");
                }
                res = self.simlab_action_impl(&req);
                if res.is_ok() {
                    notes.push("The price moved since the scan, so the trade opened without its stop and target; set them on the trade.".into());
                }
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
        if !single {
            notes.push("A spread's legs carry no stop or target in the simulator yet: close both legs together.".into());
        }
        let now = self.now();
        self.inner.lock().note(&now, "info", &format!("Stock picker: {title}, {lots} lot(s) in the simulator"), vec![]);
        Ok(json!({"opened": opened, "title": title, "lots": lots, "qty": qty, "notes": notes,
                  "outrights": self.inner.lock().simlab.outrights_view()}))
    }
}
