//! SimLab on the desk: which chain seeds it, live monitoring, and `simlab_action`.

use std::collections::BTreeSet;
use std::sync::Arc;

use chrono::NaiveDate;
use dcore::pyjson::fnum;
use dcore::{ChainFrame, Settings};
use decide::levels::swing_levels;
use quant::pricing::price_chain_arc;
use rank::desk::settings_with;
use serde_json::{json, Map, Value};
use server::DeskError;
use sim::simlab::{leg_contract, LabError, SimulationSession};
use strat::strategies::Leg;

use crate::helpers::{bad, float_of, opt_float, opt_int, str_get, str_or};
use crate::live::{broker_err, open_legs, overlay_live_ticks, watch_simlab_open_legs, with_far_legs, TickSnap};
use crate::state::DeskState;

pub fn lab_err(e: LabError) -> DeskError {
    match e {
        LabError::Value(m) => DeskError::BadRequest(m),
        k @ LabError::Key(_) => DeskError::internal("KeyError", k.to_string()),
    }
}

fn opt_bool(v: Option<&Value>) -> Option<bool> {
    match v {
        None | Some(Value::Null) => None,
        Some(x) => Some(dcore::pyjson::truthy(x)),
    }
}

fn legs_of(body: &Value) -> Vec<Value> {
    match body.get("legs") {
        Some(Value::Array(a)) => a.clone(),
        _ => vec![],
    }
}

/// The order gateway's SL and target from Nifty's normal swing over the hold, in place of a share of the premium. An
/// order the chain cannot price keeps the old ones (no `levels` in the answer).
fn put_swing_levels(out: &mut Value, raw: &[Value], frame: &Arc<ChainFrame>, holding: &str, cfg: &Settings) {
    let num = |v: &Value, k: &str| v.get(k).and_then(Value::as_f64);
    let mut legs = vec![];
    for r in raw {
        let Some((expiry, strike, kind)) = leg_contract(r) else { return };
        let side = if ["inverse", "sell", "-1"].contains(&str_or(r, "side", "inverse").trim().to_lowercase().as_str()) { -1 } else { 1 };
        legs.push(Leg::new(kind, strike, expiry, side, num(r, "units").unwrap_or(1.0).max(1.0) as i64, num(r, "entry").unwrap_or(0.0), num(r, "entry_iv").unwrap_or(f64::NAN)));
    }
    let Ok(priced) = price_chain_arc(frame.clone(), cfg, Some(frame.ts), "black-76") else { return };
    let mult = num(out, "unit_multiple").unwrap_or(1.0) as i64;
    match swing_levels(&legs, mult, &priced, holding, num(out, "max_profit"), num(out, "max_loss"), &frame.ts, cfg) {
        Ok(l) => {
            let Some(m) = out.as_object_mut() else { return };
            m.insert("sl_gd".into(), fnum(l.sl_gd));
            m.insert("target_gd".into(), fnum(l.target_gd));
            m.insert("levels".into(), l.to_json(holding));
        }
        Err(e) => log::debug!("order levels: {e}"),
    }
}

impl DeskState {
    /// The chain SimLab should use: the live one (with ticks) when there is one, else the practice market's.
    pub(crate) fn active_chain_for_simlab(&self, prefer_mode: Option<&str>) -> (Arc<ChainFrame>, &'static str) {
        let (lf, feed, frame) = {
            let g = self.inner.lock();
            (g.live_frame.clone(), g.live_feed.clone(), g.frame.clone())
        };
        let snap = feed.as_ref().map(|f| TickSnap::of(&**f));
        let now = self.now();
        if let Some(lf) = lf {
            if prefer_mode == Some("live") {
                return match &snap {
                    Some(s) => (overlay_live_ticks(&lf, s, now), "live"),
                    None => (lf, "live"),
                };
            }
            if prefer_mode.is_none() {
                if let Some(s) = &snap {
                    return (overlay_live_ticks(&lf, s, now), "live");
                }
            }
        }
        (frame, "synthetic")
    }

    pub(crate) fn ensure_live_frame_for_simlab(&self) -> Result<Arc<ChainFrame>, DeskError> {
        self.live_frame_with(&BTreeSet::new())
    }

    /// The live chain for the simulator, with `expiries` in it (an order's own).
    fn live_frame_with(&self, expiries: &BTreeSet<NaiveDate>) -> Result<Arc<ChainFrame>, DeskError> {
        let feed = self.inner.lock().live_feed.clone();
        let Some(feed) = feed else {
            return Err(DeskError::bad("No live broker connected. Connect your data broker in Settings first."));
        };
        let now = self.now();
        let force = self.want_expiries(&*feed, &now, expiries);
        self.refresh_live_chain(&*feed, &now, force).map_err(broker_err)?;
        let snap = TickSnap::of(&*feed);
        let lf = {
            let g = self.inner.lock();
            with_far_legs(g.live_frame.as_ref().expect("set above"), &*feed, &g.simlab, &[])
        };
        Ok(overlay_live_ticks(&lf, &snap, self.now()))
    }

    /// The price of each leg of an order now, for the order gateway: on the live market from a chain no older than
    /// the live view's (fetched again when it is) with the stream's ticks laid over it, else from the practice market.
    /// A leg's price is its mid, or its last trade when there is no quote; null for a contract the chain has not got.
    pub(crate) fn quote_legs(&self, raw: &[Value], source_mode: Option<&str>) -> Result<Value, DeskError> {
        let (frame, mode) = if source_mode == Some("live") {
            let lf = self.live_frame_with(&raw.iter().filter_map(leg_contract).map(|c| c.0).collect())?;
            let feed = self.inner.lock().live_feed.clone();
            let lf = match &feed {
                Some(f) => {
                    let with_far = {
                        let g = self.inner.lock();
                        with_far_legs(&lf, &**f, &g.simlab, raw)
                    };
                    overlay_live_ticks(&with_far, &TickSnap::of(&**f), self.now())
                }
                None => lf,
            };
            (lf, "live")
        } else {
            self.active_chain_for_simlab(Some("synthetic"))
        };
        let legs: Vec<Value> = raw
            .iter()
            .map(|r| {
                let row = leg_contract(r).and_then(|(e, k, kind)| frame.lookup(e, k, kind));
                let good = |x: Option<f64>| x.filter(|p| p.is_finite() && *p > 0.0).map(|p| (p * 100.0).round() / 100.0);
                let iv = row.map(|x| x.iv).filter(|v| v.is_finite() && *v > 0.0);
                json!({"price": good(row.map(|x| x.mid())), "iv": iv, "bid": good(row.map(|x| x.bid)), "ask": good(row.map(|x| x.ask)),
                       "last": good(row.map(|x| x.ltp))})
            })
            .collect();
        let now = self.now();
        Ok(json!({"legs": legs, "mode": mode, "spot": fnum(frame.spot), "ts": dcore::clock::dt_iso_seconds(&frame.ts),
                  "now": dcore::clock::dt_iso_seconds(&now), "market_open": self.market_open_at(&now),
                  "prices_open": self.prices_open_at(&now)}))
    }

    // The simulator (SimLab) follows no day rules (Anand, 21 Dec 2026): no daily or monthly loss limit, no profit
    // stop, nothing that sizes down, blocks or closes a practice trade. `simlab.day_rules` stays None. The shared
    // day rules (`misc::day_rules`) still apply to the algo books.

    /// The folder the desks share (day-rule settings, risk snapshots).
    pub(crate) fn shared_dir(&self) -> std::path::PathBuf {
        if self.memory_db() {
            // an in-memory desk (tests) has no folder of its own: one per process in the temp folder
            return std::env::temp_dir().join(format!("optiondesk_shared_memory_{}", std::process::id()));
        }
        misc::day_rules::shared_dir(&self.db_path)
    }

    pub fn simlab_state_impl(&self, prefer_mode: Option<&str>) -> Result<Value, DeskError> {
        // a guest sees the simulator as it stands. Moving it on (which may close a trade at its stop) and giving it its first
        // chain are the desk's own
        if dcore::guest::on() {
            let g = self.inner.lock();
            if g.simlab.base_frame.is_some() {
                return Ok(g.simlab.state());
            }
            let frame = g.live_frame.clone().unwrap_or_else(|| g.frame.clone());
            drop(g);
            let mut empty = SimulationSession::new(&self.cfg);
            empty.seed(frame, "synthetic", Some(&self.cfg), true).map_err(lab_err)?;
            return Ok(empty.state());
        }
        self.take_hours();
        if self.inner.lock().simlab.live_mode {
            if let Ok(live) = self.ensure_live_frame_for_simlab() {
                let mut g = self.inner.lock();
                let feed = g.live_feed.clone();
                if let Some(f) = &feed {
                    watch_simlab_open_legs(&g, &**f);
                }
                if g.simlab.sync_live_frame(live, Some(&self.cfg)).is_ok() {
                    return Ok(g.simlab.state());
                }
            }
        }
        let (frame, mode) = self.active_chain_for_simlab(prefer_mode);
        let mut g = self.inner.lock();
        g.simlab.ensure_seeded(frame, mode, Some(&self.cfg)).map_err(lab_err)?;
        Ok(g.simlab.state())
    }

    pub fn simlab_action_impl(&self, body: &Value) -> Result<Value, DeskError> {
        if !body.is_object() {
            return Err(DeskError::bad("request body must be a JSON object"));
        }
        self.take_hours();
        let action = str_or(body, "action", "state").trim().to_lowercase();
        if action.starts_with("outright_") {
            return self.outright_action(&action, body);
        }
        if body.get("book").and_then(Value::as_str) == Some("stocks") {
            return self.stock_action(&action, body);
        }
        let cfg = settings_with(&self.cfg, body.get("settings")).map_err(bad)?;
        let source_mode = body.get("source_mode").and_then(Value::as_str).map(str::to_string);
        if action == "set_live_mode" {
            let enabled = body.get("live_mode").map(dcore::pyjson::truthy).unwrap_or(false);
            if enabled {
                let live = self.ensure_live_frame_for_simlab()?;
                let mut g = self.inner.lock();
                g.simlab.set_live_mode(true);
                if let Some(f) = g.live_feed.clone() {
                    watch_simlab_open_legs(&g, &*f);
                }
                g.simlab.sync_live_frame(live, Some(&cfg)).map_err(lab_err)?;
                return Ok(g.simlab.state());
            }
            let mut g = self.inner.lock();
            g.simlab.set_live_mode(false);
            return Ok(g.simlab.state());
        }
        if action == "quote_legs" {
            return self.quote_legs(&legs_of(body), source_mode.as_deref());
        }
        let (frame, mode) = self.active_chain_for_simlab(source_mode.as_deref());
        // ticks for a live re-sync after an execute, read before the desk's lock
        let exec_snap = if action == "execute" && body.get("live_mode") == Some(&Value::Bool(true)) {
            self.inner.lock().live_feed.clone().map(|f| TickSnap::of(&*f))
        } else {
            None
        };
        let now = self.now();
        let mut g = self.inner.lock();
        let st = &mut *g;
        let frame = match &st.live_feed {
            Some(f) if mode == "live" => with_far_legs(&frame, &**f, &st.simlab, &legs_of(body)),
            _ => frame,
        };
        let lab = &mut st.simlab;
        let tid = || str_get(body, "trade_id", "");
        let rewatch = |st: &crate::state::Inner| {
            if st.simlab.live_mode {
                if let Some(f) = &st.live_feed {
                    watch_simlab_open_legs(st, &**f);
                }
            }
        };
        match action.as_str() {
            "seed" => lab.seed(frame, mode, Some(&cfg), true).map_err(lab_err)?,
            "preview_basket" => {
                lab.ensure_seeded(frame.clone(), mode, Some(&cfg)).map_err(lab_err)?;
                // an order on the live market is worked out at the index and the time now, whatever the simulator itself is on
                let now_lab = (mode == "live" && !lab.live_mode).then(|| {
                    let mut l = SimulationSession::new(&cfg);
                    l.unit_multiple = lab.unit_multiple;
                    l.seed(frame.clone(), mode, Some(&cfg), true).map(|_| l)
                });
                let out = match &now_lab {
                    Some(l) => l.as_ref().map_err(|e| lab_err(e.clone()))?,
                    None => &*lab,
                };
                let mut out = out
                    .preview_basket(&legs_of(body), opt_int(body.get("unit_multiple"))?, opt_float(body.get("sl_multiple"))?, opt_float(body.get("target_fraction"))?)
                    .map_err(lab_err)?;
                if let Some(holding) = body.get("holding").and_then(Value::as_str) {
                    put_swing_levels(&mut out, &legs_of(body), &frame, holding, &cfg);
                }
                return Ok(out);
            }
            "execute" => {
                let reseed = body.get("reseed").map(dcore::pyjson::truthy).unwrap_or(false);
                if reseed || lab.positions.is_empty() {
                    lab.seed(frame.clone(), mode, Some(&cfg), true).map_err(lab_err)?;
                }
                let trade_id = lab.execute_basket(
                    &str_or(body, "title", "Basket"),
                    &legs_of(body),
                    Some(frame),
                    mode,
                    opt_int(body.get("unit_multiple"))?,
                    Some(&cfg),
                    opt_float(body.get("sl_gd"))?,
                    opt_float(body.get("target_gd"))?,
                    opt_float(body.get("sl_multiple"))?,
                    opt_float(body.get("target_fraction"))?,
                    body.get("trailing_sl").map(dcore::pyjson::truthy).unwrap_or(true),
                    false,
                )
                .map_err(lab_err)?;
                if let Some(a) = body.get("advice").filter(|v| v.is_object()) {
                    lab.set_advice(&trade_id, clean_advice(a)).map_err(lab_err)?;
                }
                if let (Some(snap), Some(lf)) = (exec_snap, st.live_frame.clone()) {
                    st.simlab.set_live_mode(true);
                    rewatch(st);
                    let lf = match &st.live_feed {
                        Some(f) => with_far_legs(&lf, &**f, &st.simlab, &[]),
                        None => lf,
                    };
                    st.simlab.sync_live_frame(overlay_live_ticks(&lf, &snap, now), Some(&cfg)).map_err(lab_err)?;
                }
            }
            "place_gtt" => {
                lab.ensure_seeded(frame, mode, Some(&cfg)).map_err(lab_err)?;
                let tv = match body.get("trigger_value") {
                    Some(v) if dcore::pyjson::truthy(v) => float_of(v)?,
                    _ => 0.0,
                };
                lab.place_gtt(
                    &str_or(body, "title", "GTT Order"),
                    &str_or(body, "trigger_type", "spot_above"),
                    tv,
                    &legs_of(body),
                    opt_float(body.get("sl_gd"))?,
                    opt_float(body.get("target_gd"))?,
                    opt_float(body.get("sl_multiple"))?,
                    opt_float(body.get("target_fraction"))?,
                    body.get("trailing_sl").map(dcore::pyjson::truthy).unwrap_or(true),
                    opt_int(body.get("unit_multiple"))?,
                )
                .map_err(lab_err)?;
            }
            "cancel_gtt" => {
                lab.cancel_gtt(&str_get(body, "gtt_id", "")).map_err(lab_err)?;
            }
            "rearm_gtt" => {
                lab.rearm_gtt(&str_get(body, "gtt_id", "")).map_err(lab_err)?;
            }
            "place_exit_gtt" => {
                // {"trade_id", "leg_id" (optional: the whole trade when missing), "triggers": [{"trigger_type",
                // "trigger_value"}, ...]} (two triggers cancel each other when one fires)
                let leg = body.get("leg_id").filter(|v| dcore::pyjson::truthy(v)).map(misc::util::py_str);
                let mut triggers = vec![];
                if let Some(Value::Array(a)) = body.get("triggers") {
                    for t in a {
                        let kind = str_get(t, "trigger_type", "");
                        let value = match t.get("trigger_value") {
                            Some(v) if !v.is_null() && v.as_str() != Some("") => float_of(v)?,
                            _ => return Err(DeskError::bad("each trigger needs a trigger_value")),
                        };
                        triggers.push((kind, value));
                    }
                }
                lab.place_exit_gtt(&tid(), leg.as_deref(), &triggers).map_err(lab_err)?;
            }
            "cancel_exit_gtt" => {
                lab.cancel_exit_gtt(&str_get(body, "gtt_id", "")).map_err(lab_err)?;
            }
            "set_market" => {
                lab.ensure_seeded(frame, mode, Some(&cfg)).map_err(lab_err)?;
                lab.set_market(opt_float(body.get("spot"))?, opt_float(body.get("vix"))?, opt_float(body.get("days_forward"))?).map_err(lab_err)?;
            }
            "reset_market" => {
                lab.ensure_seeded(frame, mode, Some(&cfg)).map_err(lab_err)?;
                lab.reset_market();
            }
            "set_levels" => lab
                .set_position_levels(&tid(), opt_float(body.get("sl_gd"))?, opt_float(body.get("target_gd"))?, opt_bool(body.get("trailing_sl")))
                .map_err(lab_err)?,
            "journal_note" => {
                // the trader's own note on a trade, kept with the gateway's advice for the journal
                let note: String = str_get(body, "note", "").chars().take(500).collect();
                lab.set_advice(&tid(), json!({"note": note.trim()})).map_err(lab_err)?;
            }
            "set_auto_exit" => {
                let enabled = body.get("auto_exit").map(dcore::pyjson::truthy).unwrap_or(true);
                lab.auto_exit_on_levels = enabled;
                if enabled {
                    for p in lab.positions.iter_mut() {
                        p.auto_exit_armed = true;
                    }
                }
                lab.evaluate_levels();
            }
            "exit_leg" => {
                lab.exit_leg(&tid(), &str_get(body, "leg_id", "")).map_err(lab_err)?;
            }
            "exit_position" => {
                lab.exit_position(&tid()).map_err(lab_err)?;
            }
            "exit_all" => {
                lab.exit_all();
            }
            "remove_position" => {
                let removed = lab.remove_position(&tid()).map_err(lab_err)?;
                let tail = if removed.status() == "open" { " while open" } else { "" };
                let text = format!("SimLab {} ({}) removed{tail}.", removed.trade_id, removed.title);
                st.note(&now, "simlab", &text, vec![]);
            }
            "reopen_leg" => {
                lab.reopen_leg(&tid(), &str_get(body, "leg_id", "")).map_err(lab_err)?;
                rewatch(st);
            }
            "reopen_position" => {
                lab.reopen_position(&tid()).map_err(lab_err)?;
                rewatch(st);
            }
            "undo_exit" => {
                lab.undo_exit();
                rewatch(st);
            }
            "undo_all_exits" => {
                lab.undo_all_exits();
                rewatch(st);
            }
            "clear" => {
                // the current book only: the archive stays (Clear archive deletes that, on its own)
                lab.clear();
                lab.seed(frame, mode, Some(&cfg), true).map_err(lab_err)?;
            }
            "clear_archive" => {
                let n = lab.clear_archive();
                st.note(&now, "simlab", &format!("SimLab archive cleared ({n} baskets)."), vec![]);
            }
            "state" => lab.ensure_seeded(frame, mode, Some(&cfg)).map_err(lab_err)?,
            other => return Err(DeskError::bad(format!("unknown simlab action {}", misc::util::py_repr_str(other)))),
        }
        let _ = open_legs;
        Ok(st.simlab.state())
    }
}

/// The price a quote trades at: the middle of the best buying and selling price, as the order gateway prices the
/// desk's own legs, or the last trade when there is no such pair. The flag is false for a price that is only the
/// previous close (nothing traded today), which may show but closes no trade.
pub fn quote_price(q: &Value) -> Option<(f64, bool)> {
    let get = |k: &str| q.get(k).and_then(Value::as_f64).filter(|x| x.is_finite() && *x > 0.0);
    let fresh = q.get("stream").and_then(Value::as_str) != Some("close");
    if let (true, Some(b), Some(a)) = (fresh, get("bid"), get("ask")) {
        if a >= b {
            return Some((((a + b) * 50.0).round() / 100.0, true));
        }
    }
    get("ltp").or_else(|| get("last_price")).map(|x| (x, fresh)).or_else(|| get("close").map(|x| (x, false)))
}

/// The price of the instrument at which `qty` of it has lost (or made) `rupees`; None when the price would have to
/// go to zero or below.
fn level_from_rupees(entry: f64, qty: f64, buy: bool, rupees: Option<f64>, loss: bool) -> Option<f64> {
    let r = rupees.map(f64::abs).filter(|x| x.is_finite() && *x > 0.0)?;
    if !(qty.is_finite() && qty > 0.0) {
        return None;
    }
    let away = r / qty;
    let x = if buy == loss { entry - away } else { entry + away };
    (x > 0.0).then_some((x * 100.0).round() / 100.0)
}

/// How often the server itself prices the open trades on other instruments, in seconds.
pub const OUTRIGHT_CHECK_SECONDS: f64 = 15.0;
/// How many instruments one check asks a broker for that takes them one by one; the ones not read for the longest go
/// first. INDstocks takes them all in one call.
const OUTRIGHT_CHECK_MOST: usize = 8;

impl DeskState {
    pub(crate) fn market_open_at(&self, now: &dcore::clock::Dt) -> bool {
        dcore::clock::in_session(now, &self.cfg, &self.store.holidays().unwrap_or_default())
    }

    /// Whether option prices move now: a quarter of an hour longer than the desk takes orders.
    pub(crate) fn prices_open_at(&self, now: &dcore::clock::Dt) -> bool {
        dcore::clock::prices_moving(now, &self.cfg, &self.store.holidays().unwrap_or_default())
    }

    /// Tells the simulator whether orders have ended while prices went on (`dcore::clock::orders_ended`): run before
    /// live prices or an action reach it.
    pub(crate) fn take_hours(&self) {
        let ended = dcore::clock::orders_ended(&self.now(), &self.cfg, &self.store.holidays().unwrap_or_default());
        self.inner.lock().simlab.orders_ended = ended;
    }

    /// A quote for the order box: the broker's answer with the server's time and whether the market is open, so the
    /// page can say how old the price is without trusting the viewer's clock.
    pub fn order_quote(&self, code: &str) -> Result<Value, DeskError> {
        let mut q = self.lookup_quote_impl(&Value::String(code.to_string()))?;
        let now = self.now();
        if let Some(m) = q.as_object_mut() {
            m.insert("now".into(), json!(dcore::clock::dt_iso_seconds(&now)));
            m.insert("market_open".into(), json!(self.market_open_at(&now)));
            m.insert("prices_open".into(), json!(self.prices_open_at(&now)));
        }
        Ok(q)
    }

    /// A price now for a search result, and whether it is today's (None with no broker feed or no price).
    pub(crate) fn outright_quote(&self, instrument: &Value) -> Option<(f64, bool)> {
        quote_price(&self.lookup_quote_impl(instrument).ok()?)
    }

    /// Prices the open trades on other instruments and closes those whose stop or target is crossed. Quotes are read
    /// without the desk's lock held. Returns a line for each trade it closed, with its result.
    pub(crate) fn refresh_outrights(&self, most: usize) -> Vec<(String, Option<f64>, bool)> {
        let (mut insts, open_before, waiting_before, gtts, names) = {
            let g = self.inner.lock();
            let open: Vec<String> = g.simlab.outrights.iter().filter(|p| p.status == "open").map(|p| p.trade_id.clone()).collect();
            let waiting: Vec<String> = g.simlab.stocks.gtts.iter().filter(|x| x.status == "pending").map(|x| x.gtt_id.clone()).collect();
            (g.simlab.open_outright_instruments(), open, waiting, g.simlab.stock_gtt_instruments(), g.simlab.stock_underlyings())
        };
        // beside the trades: what the waiting stock GTTs would open, and the shares behind the stock options
        let trades = insts.len();
        for i in gtts {
            if !insts.contains(&i) {
                insts.push(i);
            }
        }
        let shares = self.stock_equities(&names);
        insts.extend(shares.iter().map(|x| x.1.clone()));
        // the broker's own instruments all at once where its feed can; the rest one by one, the oldest prices first
        let real: Vec<Value> = insts.iter().filter(|i| outright_source(i) == "live").cloned().collect();
        let feed = self.inner.lock().live_feed.clone();
        let at_once = if real.len() > 1 { feed.and_then(|f| match f.fetch_quotes(&real) {
            Ok(q) => q,
            // asking for them one by one would only add to it: they are read at the next check, seconds from now
            Err(e) if e.is_rate_limited() => Some(vec![None; real.len()]),
            Err(e) => {
                log::debug!("quotes of the open trades: {e}");
                None
            }
        }) } else { None };
        let one = |i: &Value| self.outright_quote(i);
        let priced: Vec<(&Value, Option<(f64, bool)>)> = match &at_once {
            Some(all) => {
                let sim = insts.iter().filter(|i| outright_source(i) != "live").map(|i| (i, one(i)));
                real.iter().zip(all).map(|(i, q)| (i, q.as_ref().and_then(quote_price))).chain(sim).collect()
            }
            None => insts[..trades].iter().take(most).chain(insts[trades..].iter().take(most)).map(|i| (i, one(i))).collect(),
        };
        // the shares first: a trigger on the stock's price is checked with the option's price below. The last close
        // shows until the stock trades, but starts nothing.
        let mut spots: Vec<(String, f64, bool)> = vec![];
        for (i, q) in &priced {
            for (name, _) in shares.iter().filter(|s| s.1 == **i) {
                spots.extend(q.map(|q| (name.clone(), q.0, q.1)));
            }
        }
        let quotes: Vec<(Vec<String>, f64, &str)> =
            priced.into_iter().filter_map(|(i, q)| q.filter(|q| q.1).map(|q| (sim::simlab::outright_codes(i), q.0, outright_source(i)))).collect();
        self.take_hours();
        let mut g = self.inner.lock();
        for (name, px, today) in spots {
            if today || !g.simlab.stocks.spots.contains_key(&name) {
                g.simlab.set_stock_spot(&name, px);
            }
        }
        for (codes, px, _) in &quotes {
            if let Some(c) = codes.first() {
                g.simlab.mark_stock_gtt(c, *px);
            }
        }
        for (codes, px, source) in quotes {
            if let Some(c) = codes.first() {
                g.simlab.mark_outright(c, px, source);
            }
        }
        g.simlab.check_stocks();
        let opened = g.simlab.stocks.gtts.iter().filter(|x| waiting_before.contains(&x.gtt_id) && x.status != "pending").map(|x| match &x.trade_id {
            Some(t) => (format!("Stock GTT {} reached its price: {} opened as {t}.", x.gtt_id, x.title), None, true),
            None => (format!("Stock GTT {} reached its price but did not trade: {}.", x.gtt_id, x.note.as_deref().unwrap_or("no price")), None, true),
        });
        let closed = g.simlab
            .outrights
            .iter()
            .filter(|p| p.status == "closed" && open_before.contains(&p.trade_id))
            .map(|p| (format!("SimLab {} ({}) closed at its {}, {:.2}.", p.trade_id, p.title, if p.exit_reason == "gtt" { "GTT exit" } else { &p.exit_reason }, p.exit_price.unwrap_or(p.last)), Some(p.pnl()), sim::stocklab::is_stock_trade(p)));
        closed.chain(opened).collect()
    }

    /// The trades with whether the market is open, which the page needs to call a price live or the session's last.
    fn outrights_now(&self) -> Value {
        let open = self.market_open_at(&self.now());
        let mut v = self.inner.lock().simlab.outrights_view();
        v["market_open"] = json!(open);
        v["prices_open"] = json!(self.prices_open_at(&self.now()));
        v
    }

    /// Whether no check of those trades is running now.
    pub fn outright_check_idle(&self) -> bool {
        !self.outright_checking.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The stops and targets of trades on stocks and other options, watched by the server in market hours, so they
    /// work with no page open. It runs on a thread of its own: a slow broker must not hold the desk's beat.
    pub(crate) fn outright_background_check(&self, now_wall: f64) {
        use std::sync::atomic::Ordering;
        let now = self.now();
        {
            let g = self.inner.lock();
            let live = g.live_feed.is_some();
            let any = g.simlab.outrights.iter().any(|p| p.status == "open" && (live || p.price_source == "sim"))
                || g.simlab.stocks.gtts.iter().any(|x| x.status == "pending" && (live || outright_source(&x.instrument) == "sim"));
            if !any {
                return;
            }
        }
        if !self.prices_open_at(&now) {
            return;
        }
        {
            let mut last = self.outright_last_wall.lock();
            if now_wall - *last < OUTRIGHT_CHECK_SECONDS {
                return;
            }
            *last = now_wall;
        }
        if self.outright_checking.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = self.arc();
        let run = move || {
            for (text, gd, stocks) in me.refresh_outrights(OUTRIGHT_CHECK_MOST) {
                let mut extra: Vec<(&str, Value)> = gd.map(|x| ("gd", fnum(x))).into_iter().collect();
                if stocks {
                    extra.push(crate::state::on_stocks());
                }
                me.inner.lock().note(&now, "simlab", &text, extra);
                me.notify_text("trades", &text, None, None);
            }
            me.mark_dirty();
            me.outright_checking.store(false, Ordering::SeqCst);
        };
        if std::thread::Builder::new().name("outright-check".into()).spawn(run).is_err() {
            self.outright_checking.store(false, Ordering::SeqCst);
        }
    }

    /// Simulator trades on other instruments (stocks, stock options, other indices' options): they are priced
    /// by their own quotes, not the desk's chain. Actions: outright_execute, outright_refresh, outright_price,
    /// outright_levels, outright_exit, outright_remove.
    fn outright_action(&self, action: &str, body: &Value) -> Result<Value, DeskError> {
        let tid = str_get(body, "trade_id", "");
        let price = opt_float(body.get("price"))?;
        match action {
            "outright_execute" => {
                let inst = body.get("instrument").filter(|v| v.is_object()).ok_or_else(|| DeskError::bad("instrument is required"))?;
                // A price you typed is the entry. Otherwise it is the price now, and with no feed the price sent.
                let typed = body.get("price_typed").map(dcore::pyjson::truthy).unwrap_or(false);
                let (px, source) = match (typed, price) {
                    (true, Some(p)) => (p, if self.outright_quote(inst).is_some() { outright_source(inst) } else { "manual" }),
                    _ => match self.outright_quote(inst) {
                        Some((x, _)) => (x, outright_source(inst)),
                        None => (price.unwrap_or(0.0), "manual"),
                    },
                };
                let advice = body.get("advice").map(clean_advice);
                // a stop or target given in rupees is worked out on the price the trade really opens at
                let qty = opt_float(body.get("qty"))?.unwrap_or(0.0);
                let buy = matches!(str_or(body, "side", "buy").trim().to_lowercase().as_str(), "buy" | "direct" | "long");
                let level = |rs: &str, price_key: &str, loss: bool| -> Result<Option<f64>, DeskError> {
                    match opt_float(body.get(rs))? {
                        Some(r) => Ok(level_from_rupees(px, qty, buy, Some(r), loss)),
                        None => opt_float(body.get(price_key)),
                    }
                };
                let (sl_price, target_price) = (level("sl_rs", "sl_price", true)?, level("target_rs", "target_price", false)?);
                let id = self
                    .inner
                    .lock()
                    .simlab
                    .execute_outright(
                        &str_or(body, "title", ""),
                        inst,
                        &str_or(body, "side", "buy"),
                        qty,
                        px,
                        source,
                        sl_price,
                        target_price,
                        advice,
                    )
                    .map_err(lab_err)?;
                // a leg that belongs with a trade just opened (the picker opens a spread leg by leg)
                if let Some(first) = body.get("basket").and_then(Value::as_str) {
                    let mut g = self.inner.lock();
                    if g.simlab.outrights.iter().any(|p| p.trade_id == first) {
                        if let Some(p) = g.simlab.outrights.iter_mut().find(|p| p.trade_id == id) {
                            p.basket = first.to_string();
                        }
                    }
                }
                self.mark_dirty();
                return Ok(json!({"trade_id": id, "outrights": self.outrights_now()}));
            }
            "outright_refresh" => {
                self.refresh_outrights(usize::MAX);
            }
            "outright_price" => {
                let px = price.ok_or_else(|| DeskError::bad("price is required"))?;
                self.inner.lock().simlab.set_outright_price(&tid, px).map_err(lab_err)?;
            }
            "outright_levels" => {
                self.inner
                    .lock()
                    .simlab
                    .set_outright_levels(&tid, opt_float(body.get("sl_price"))?, opt_float(body.get("target_price"))?)
                    .map_err(lab_err)?;
            }
            "outright_exit" => {
                let inst = self.inner.lock().simlab.outrights.iter().find(|p| p.trade_id == tid).map(|p| p.instrument.clone());
                let live = if price.is_none() { inst.and_then(|i| self.outright_quote(&i)).map(|q| q.0) } else { None };
                self.inner.lock().simlab.exit_outright(&tid, price.or(live)).map_err(lab_err)?;
            }
            "outright_remove" => {
                self.inner.lock().simlab.remove_outright(&tid).map_err(lab_err)?;
            }
            other => return Err(DeskError::bad(format!("unknown simlab action {}", misc::util::py_repr_str(other)))),
        }
        self.mark_dirty();
        Ok(json!({"outrights": self.outrights_now()}))
    }
}

/// Where an outright trade's quote comes from: "sim" for a simulated stock option (priced by Black-Scholes from
/// its code), "live" for anything the broker quotes.
pub(crate) fn outright_source(inst: &Value) -> &'static str {
    let code = inst.get("ws_code").and_then(Value::as_str).unwrap_or("");
    if crate::stock_chains::is_sim_stock_code(code) {
        "sim"
    } else {
        "live"
    }
}

/// The order gateway's advice as the journal keeps it: known fields only, numbers as numbers and short texts.
pub fn clean_advice(a: &Value) -> Value {
    let mut m = Map::new();
    if let Some(b) = a.get("take").and_then(Value::as_bool) {
        m.insert("take".into(), json!(b));
    }
    for k in ["prob_profit", "prob_sl", "expected_value", "worst_case", "suggested_sl", "suggested_target", "sl_gd", "target_gd"] {
        if let Some(x) = a.get(k).and_then(Value::as_f64).filter(|x| x.is_finite()) {
            m.insert(k.into(), json!(x));
        }
    }
    for (k, n) in [("side", 20), ("why", 500), ("via", 20), ("verdict_error", 200)] {
        if let Some(t) = a.get(k).and_then(Value::as_str) {
            let t: String = t.trim().chars().take(n).collect();
            if !t.is_empty() {
                m.insert(k.into(), json!(t));
            }
        }
    }
    if let Some(Value::Array(rs)) = a.get("reasons") {
        let list: Vec<Value> =
            rs.iter().filter_map(Value::as_str).take(5).map(|t| json!(t.chars().take(200).collect::<String>())).collect();
        m.insert("reasons".into(), Value::Array(list));
    }
    Value::Object(m)
}
