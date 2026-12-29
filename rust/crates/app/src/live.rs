//! The live broker side of DeskState: broker and Groww connections (and their files), search, quotes, the
//! watchlist, the tick stream, the live market view and the index strip.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use chrono::{Duration, NaiveDate};
use dcore::clock::{date_iso, dt_iso, is_operating_day, localize, session_bounds};
use dcore::model::finite;
use dcore::private_files::{broker_file, write_private};
use dcore::{ChainFrame, ChainRow, Dt, Holidays, Kind, Settings};
use feeds::feeds::{available_brokers, BrokerError, ChainExtra, BROKER_SPECS};
use feeds::groww::GrowwOptions;
use misc::util::{format_g, py_str};
use quant::util::Bar;
use opening::algo_auto::Quote;
use opening::catch_up::{contract, Contract};
use quant::volatility::synthetic_daily_bars;
use rank::desk::{desk_view, news_view, DeskOptions, EvaluationContext, PickContext, Templates};
use serde_json::{json, Map, Value};
use server::DeskError;
use store::news::news_between;
use store::telemetry::TelemetryStore;

use crate::feed::{DeskFeed, FeedRequest, FnoMap};
use crate::helpers::{bad, db_err, INDEX_TTL_SECONDS, LIVE_CHAIN_TTL_SECONDS, ORDER_ACTIONS};
use crate::state::{DeskState, Inner};

/// Expiries that come with every fetch of the chain (`IndstocksOptions::expiries`).
const NEAREST_EXPIRIES: usize = 2;
/// How long a later expiry is still fetched after a page last asked for it, and how many of other pages' at once.
const ASKED_SECONDS: f64 = 120.0;
const ASKED_MOST: usize = 2;
/// The Strategies page offers the expiries of the next days up to this one, and at least so many: every weekly one the
/// exchange lists and the next three months' ends. The quarterly and yearly ones behind them hardly trade.
const STRATEGY_DAYS: i64 = 100;
const STRATEGY_LEAST: usize = 4;
/// The index prices a guest's page takes as they are; the desk's own pages ask again after [`INDEX_TTL_SECONDS`].
const GUEST_INDEX_SECONDS: f64 = 15.0;

/// The expiries the Strategies page offers, out of all that run (in order).
pub fn strategy_expiries(running: &[NaiveDate], today: NaiveDate) -> &[NaiveDate] {
    let near = running.iter().take_while(|e| (**e - today).num_days() <= STRATEGY_DAYS).count();
    &running[..near.max(STRATEGY_LEAST).min(running.len())]
}

/// A feed failure as the HTTP layer tells it apart.
pub fn broker_err(e: BrokerError) -> DeskError {
    match e {
        BrokerError::TokenExpired(m) => DeskError::TokenExpired(m),
        BrokerError::Config(m) | BrokerError::Value(m) => DeskError::BadRequest(m),
        other => DeskError::internal(other.class_name(), other.message()),
    }
}

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

fn f64_of(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64)
}

/// The latest ticks the feed holds, read outside the desk's lock.
pub struct TickSnap {
    pub ticks: HashMap<String, Value>,
    pub uid: String,
    pub vid: String,
    pub fid: String,
    pub fno: Option<Arc<FnoMap>>,
}

impl TickSnap {
    pub fn of(feed: &dyn DeskFeed) -> TickSnap {
        TickSnap { ticks: feed.live_ticks(), uid: feed.underlying_id(), vid: feed.vix_id(), fid: feed.fut_id(), fno: feed.fno_contracts() }
    }
    fn ltp(&self, id: &str) -> Option<f64> {
        if id.is_empty() {
            return None;
        }
        self.ticks.get(id).and_then(|t| t.get("ltp")).filter(|v| !v.is_null()).and_then(Value::as_f64)
    }
    fn ltp_value(&self, id: &str) -> Value {
        if id.is_empty() {
            return Value::Null;
        }
        self.ticks.get(id).and_then(|t| t.get("ltp")).cloned().unwrap_or(Value::Null)
    }
}

/// The chain with the stream's latest prices laid over it.
/// `frame` with the far strikes (beyond the window the models read) that SimLab's open legs and pending GTTs are on, so
/// those are marked and triggered at their own price too, and the ones a new order names (`order`, raw legs). The frame
/// itself when there are none.
pub fn with_far_legs(frame: &Arc<ChainFrame>, feed: &dyn DeskFeed, lab: &sim::simlab::SimulationSession, order: &[Value]) -> Arc<ChainFrame> {
    let open = lab.positions.iter().flat_map(|p| &p.legs).filter(|l| l.status.as_str() == "open").map(|l| (l.expiry, l.strike, l.kind));
    let pending = lab.gtts.iter().filter(|g| g.status == "pending").flat_map(|g| &g.legs).chain(order).filter_map(sim::simlab::leg_contract);
    let mut rows: Vec<ChainRow> = vec![];
    for (expiry, strike, kind) in open.chain(pending) {
        if frame.lookup(expiry, strike, kind).is_some() || rows.iter().any(|r| (r.expiry, r.strike, r.kind) == (expiry, strike, kind)) {
            continue;
        }
        if let Some(x) = feed.chain_extra(expiry) {
            rows.extend(x.far.iter().find(|r| r.strike == strike && r.kind == kind).cloned());
        }
    }
    if rows.is_empty() {
        return frame.clone();
    }
    let mut out = (**frame).clone();
    out.rows.extend(rows);
    Arc::new(out)
}

/// The page's extras on a view's option chain: the strikes beyond the usual ones (`chain_far`) and, where the broker
/// gives the day before's numbers, each option's change on the day in percent, price (`day_change_pct`) and OI
/// (`day_oi_change_pct`).
pub fn add_chain_extras(view: &mut Value, frame: &ChainFrame, extra: Option<(&ChainExtra, &TickSnap)>, cfg: &Settings) {
    let far = match extra {
        Some((x, snap)) => {
            let f = Arc::new(ChainFrame { rows: x.far.clone(), ..frame.clone() });
            overlay_live_ticks(&f, snap, frame.ts).rows.clone()
        }
        None => vec![],
    };
    let more = rank::desk::far_chain(frame, &far, view, cfg);
    let Some(m) = view.as_object_mut() else { return };
    m.insert("chain_far".into(), Value::Array(more));
    let Some((x, _)) = extra else { return };
    for part in ["chain", "chain_far"] {
        for row in m.get_mut(part).and_then(Value::as_array_mut).into_iter().flatten() {
            let Some(strike) = row.get("strike").and_then(Value::as_f64) else { continue };
            for (side, kind) in [("upper", Kind::Upper), ("lower", Kind::Lower)] {
                let key = (dcore::model::strike_key(strike), kind);
                let Some(cell) = row.get_mut(side).and_then(Value::as_object_mut) else { continue };
                let now = |k: &str| cell.get(k).and_then(Value::as_f64);
                let price = now("ltp").filter(|v| *v > 0.0).zip(x.prev_close.get(&key)).map(|(v, b)| (v - b) / b * 100.0);
                let oi = now("oi").zip(x.prev_oi.get(&key)).map(|(v, b)| (v - b) / b * 100.0);
                cell.extend([("day_change_pct", price), ("day_oi_change_pct", oi)].into_iter().filter_map(|(k, v)| Some((k.to_string(), json!(v?)))));
            }
        }
    }
}

/// `evaluate.levels`: the order gateway's SL and target, to judge the order on.
pub fn order_levels(evaluate: Option<&Value>) -> Option<(f64, f64)> {
    let l = evaluate?.get("levels")?;
    let (sl, target) = (l.get("sl_gd")?.as_f64()?, l.get("target_gd")?.as_f64()?);
    (sl < 0.0 && target > 0.0).then_some((sl, target))
}

pub fn overlay_live_ticks(frame: &Arc<ChainFrame>, snap: &TickSnap, now: Dt) -> Arc<ChainFrame> {
    if snap.ticks.is_empty() {
        return frame.clone();
    }
    let (mut spot, mut futures, mut vix) = (frame.spot, frame.futures, frame.vix);
    if let Some(x) = snap.ltp(&snap.uid) {
        spot = x;
    }
    if let Some(x) = snap.ltp(&snap.vid) {
        vix = x;
    }
    if let Some(x) = snap.ltp(&snap.fid) {
        futures = x;
    }
    let fno = match &snap.fno {
        Some(m) if !m.is_empty() => m,
        _ => return Arc::new(ChainFrame { spot, futures, vix, ts: now, rows: frame.rows.clone(), source: frame.source.clone() }),
    };
    let rows: Vec<ChainRow> = frame
        .rows
        .iter()
        .map(|r| {
            let tick = fno.get(&r.key()).and_then(|c| c.get("id")).map(py_str).and_then(|id| snap.ticks.get(&id)).filter(|t| t.as_object().map(|m| !m.is_empty()).unwrap_or(false));
            let Some(t) = tick else { return r.clone() };
            let get = |k: &str| t.get(k).filter(|v| !v.is_null()).and_then(Value::as_f64);
            let has_ltp = get("ltp").is_some();
            ChainRow {
                expiry: r.expiry,
                strike: r.strike,
                kind: r.kind,
                ltp: get("ltp").unwrap_or(r.ltp),
                bid: get("bid").unwrap_or(if has_ltp { f64::NAN } else { r.bid }),
                ask: get("ask").unwrap_or(if has_ltp { f64::NAN } else { r.ask }),
                bid_qty: get("bid_qty").unwrap_or(r.bid_qty),
                ask_qty: get("ask_qty").unwrap_or(r.ask_qty),
                volume: get("volume").unwrap_or(r.volume),
                oi: get("oi").unwrap_or(r.oi),
                iv: get("iv").unwrap_or(r.iv),
            }
        })
        .collect();
    Arc::new(ChainFrame { ts: now, spot, rows, futures, vix, source: frame.source.clone() })
}

/// A broker file's modification time and size, to tell when another desk has written it.
pub(crate) type FileStamp = (std::time::SystemTime, u64);

fn file_stamp(path: &std::path::Path) -> Option<FileStamp> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

/// What this desk last saw of the shared broker files, and the day it last warned about a missing token.
#[derive(Default)]
pub(crate) struct BrokerStamps {
    pub broker: Option<FileStamp>,
    pub groww: Option<FileStamp>,
    pub warned_day: Option<NaiveDate>,
}

fn read_json_file(path: &std::path::Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

impl DeskState {
    // ---- broker persistence & lifecycle --------------------------------------------------

    fn save_broker_state(&self, broker: &str, credentials: Option<Map<String, Value>>) {
        let Some(path) = broker_file(&self.db_path, "broker") else { return };
        let result = (|| -> Result<(), String> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            let existing = if path.exists() { read_json_file(&path).ok_or("bad json")? } else { json!({}) };
            let has = credentials.as_ref().map(|c| !c.is_empty()).unwrap_or(false);
            let payload = json!({
                "broker": broker,
                "credentials": match &credentials { Some(c) => Value::Object(c.clone()), None => existing.get("credentials").cloned().unwrap_or(json!({})) },
                "token_set_at": if has { json!(dt_iso(&self.now())) } else { existing.get("token_set_at").cloned().unwrap_or(Value::Null) },
            });
            write_private(&path, &dcore::pyjson::py_dumps(&payload, Some(2))).map_err(|e| e.to_string())?;
            Ok(())
        })();
        if let Err(e) = result {
            log::debug!("Could not persist broker settings: {e}");
        }
        self.broker_stamps.lock().broker = file_stamp(&path);
    }

    fn on_tick_callback(&self) -> Arc<dyn Fn(&Value) + Send + Sync> {
        let me = self.me.clone();
        Arc::new(move |t: &Value| {
            if let Some(d) = me.upgrade() {
                d.on_live_tick(t);
            }
        })
    }

    pub(crate) fn restore_broker_state(&self) {
        let path = broker_file(&self.db_path, "broker");
        self.broker_stamps.lock().broker = path.as_deref().and_then(file_stamp);
        let saved = match &path {
            Some(p) if p.exists() => read_json_file(p).unwrap_or(json!({})),
            _ => json!({}),
        };
        let mut g = self.inner.lock();
        let mut broker = saved.get("broker").filter(|b| dcore::pyjson::truthy(b)).map(py_str).unwrap_or_else(|| g.broker_name.clone());
        if BROKER_SPECS.get(&broker).is_none() {
            broker = "indstocks".into();
        }
        g.broker_name = broker.clone();
        let creds = saved.get("credentials").and_then(Value::as_object).cloned().unwrap_or_default();
        let set_at = saved.get("token_set_at").filter(|v| dcore::pyjson::truthy(v)).and_then(Value::as_str).and_then(|s| dcore::clock::parse_dt(s, &self.cfg));
        drop(g);
        let req = FeedRequest {
            broker: &broker,
            credentials: &creds,
            cfg: &self.cfg,
            on_tick: Some(self.on_tick_callback()),
            token_set_at: if broker == "indstocks" { set_at } else { None },
        };
        match (self.feed_factory)(&req) {
            Ok(feed) => {
                // Only auto-start the stream if the token is still active (not past 07:00 IST).
                if feed.supports_live_stream() && feed.is_token_expired() == Some(false) && feed.has_start_stream() {
                    feed.start_stream();
                }
                self.inner.lock().live_feed = Some(feed);
            }
            Err(err) => {
                log::debug!("Could not restore broker {broker}: {}", err.message());
                self.inner.lock().live_feed = None;
            }
        }
    }

    fn save_groww_state(&self, access_token: &str, api_key: &str, api_secret: &str, token_set_at: Option<Dt>) {
        let Some(path) = broker_file(&self.db_path, "groww") else { return };
        let result = (|| -> Result<(), String> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            let payload = json!({"access_token": access_token, "api_key": api_key, "api_secret": api_secret,
                                 "token_set_at": token_set_at.map(|t| dt_iso(&t))});
            write_private(&path, &dcore::pyjson::py_dumps(&payload, Some(2))).map_err(|e| e.to_string())?;
            Ok(())
        })();
        if let Err(e) = result {
            log::debug!("Could not persist Groww execution settings: {e}");
        }
        self.broker_stamps.lock().groww = file_stamp(&path);
    }

    fn groww_cache_dir(&self) -> std::path::PathBuf {
        let parent = std::path::Path::new(&self.db_path).parent().map(|p| p.to_path_buf()).unwrap_or_default();
        parent.join("instruments")
    }

    pub(crate) fn restore_groww_state(&self) {
        let Some(path) = broker_file(&self.db_path, "groww") else { return };
        self.broker_stamps.lock().groww = file_stamp(&path);
        if !path.exists() {
            return;
        }
        let Some(saved) = read_json_file(&path) else { return };
        let s = |k: &str| saved.get(k).filter(|v| dcore::pyjson::truthy(v)).map(py_str).unwrap_or_default().trim().to_string();
        let (tok, akey, asec) = (s("access_token"), s("api_key"), s("api_secret"));
        if tok.is_empty() && (akey.is_empty() || asec.is_empty()) {
            return;
        }
        let set_at = saved.get("token_set_at").and_then(Value::as_str).filter(|s| !s.is_empty()).and_then(|s| dcore::clock::parse_dt(s, &self.cfg));
        let o = GrowwOptions {
            access_token: Some(tok),
            api_key: Some(akey),
            api_secret: Some(asec),
            token_set_at: set_at,
            cache_dir: Some(self.groww_cache_dir()),
            cfg: self.cfg.clone(),
            ..Default::default()
        };
        match (self.groww_factory)(o) {
            Ok(t) => self.inner.lock().groww_trader = Some(t),
            Err(e) => {
                log::debug!("Could not restore Groww execution client: {}", e.message());
                self.inner.lock().groww_trader = None;
            }
        }
    }

    /// Both desks keep their broker token in one shared file (private_files::broker_file). When the other desk
    /// has written it since this desk last read it (today's token entered there), reconnect with it, so one entry
    /// covers both desks without a restart. Returns true when anything was reloaded.
    pub fn sync_shared_broker_files(&self) -> bool {
        let mut reloaded = false;
        if let Some(path) = broker_file(&self.db_path, "broker") {
            let now = file_stamp(&path);
            let seen = self.broker_stamps.lock().broker;
            if now.is_some() && now != seen {
                log::info!("the broker token in {} changed (entered on the other desk); reconnecting", path.display());
                let old = {
                    let mut g = self.inner.lock();
                    g.live_frame = None;
                    g.live_prev = None;
                    g.live_last_fetch_wall = 0.0;
                    g.index_cache = None;
                    g.live_feed.take()
                };
                if let Some(f) = old {
                    f.close();
                }
                self.restore_broker_state();
                let watched: Vec<Value> = self.watched.lock().values().cloned().collect();
                let feed = self.inner.lock().live_feed.clone();
                if let (Some(feed), false) = (feed, watched.is_empty()) {
                    feed.watch(&watched);
                }
                reloaded = true;
            }
        }
        if let Some(path) = broker_file(&self.db_path, "groww") {
            let now = file_stamp(&path);
            let seen = self.broker_stamps.lock().groww;
            if now.is_some() && now != seen {
                log::info!("the Groww token in {} changed (entered on the other desk); reconnecting", path.display());
                self.inner.lock().groww_trader = None;
                self.restore_groww_state();
                reloaded = true;
            }
        }
        reloaded
    }

    /// Say plainly when this desk has no working broker token: on the page (the "while you were away" card) and in the log
    /// once a trading day from 09:00 to the close, by Telegram again and again until it works (`auto_login`). The token
    /// is shared, so entering it on either desk fixes both.
    pub fn warn_if_no_token(&self) {
        // the golden sessions were recorded from the Python desk, which had no such warning
        if opening::algo_live::PYTHON_SIZING.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let Some(path) = broker_file(&self.db_path, "broker") else { return };
        if !Self::is_engine() {
            self.warn_tokens();
        }
        let now = self.now();
        let day = now.date_naive();
        let t = now.time();
        let open = chrono::NaiveTime::from_hms_opt(9, 0, 0).expect("time");
        let close = chrono::NaiveTime::from_hms_opt(15, 30, 0).expect("time");
        if !is_operating_day(day, &Holidays::new()) || t < open || t > close {
            return;
        }
        if self.broker_stamps.lock().warned_day == Some(day) {
            return;
        }
        let (name, feed) = {
            let g = self.inner.lock();
            (g.broker_name.clone(), g.live_feed.clone())
        };
        let implemented = BROKER_SPECS.get(&name).and_then(|s| s.get("implemented")).and_then(Value::as_bool).unwrap_or(false);
        if !implemented {
            return;
        }
        let status = feed.as_ref().and_then(|f| f.token_status()).unwrap_or_else(|| "missing".into());
        if status == "active" {
            return;
        }
        self.broker_stamps.lock().warned_day = Some(day);
        let und = dcore::underlyings::active();
        let text = format!(
            "{} desk: no broker token for today (token {status}). Enter today's token on the desk; every index reads it from {}.",
            und.label,
            path.display()
        );
        log::warn!("{text}");
        {
            let mut g = self.inner.lock();
            g.note(&now, "error", &text, vec![]);
        }
    }

    pub fn groww_status_view(&self) -> Value {
        let trader = self.inner.lock().groww_trader.clone();
        match trader {
            None => json!({"status": {
                "broker": "groww",
                "label": "Groww (Orders & Portfolio)",
                "connected": false,
                "token_present": false,
                "token_masked": "",
                "token_status": "missing",
                "token_expires_at": null,
                "daily_token_expiry": "06:00 IST",
                "has_api_key": false,
                "last_error": null,
                "live_orders": self.live_orders,
            }}),
            Some(t) => {
                let mut st = obj(t.status());
                st.insert("live_orders".into(), json!(self.live_orders));
                json!({"status": st})
            }
        }
    }

    pub fn groww_action_impl(&self, body: &Value) -> Result<Value, DeskError> {
        let Value::Object(b) = body else { return Err(DeskError::bad("request body must be a JSON object")) };
        let sv = |k: &str, d: &str| b.get(k).filter(|v| dcore::pyjson::truthy(v)).map(py_str).unwrap_or_else(|| d.to_string());
        let action = sv("action", "status").trim().to_lowercase();
        let segment = sv("segment", "FNO").trim().to_uppercase();
        if ORDER_ACTIONS.contains(&action.as_str()) {
            if !self.live_orders {
                return Err(DeskError::bad("Real orders are off. Nothing was sent to Groww. To allow them, restart the desk with --allow-live-orders."));
            }
            if b.get("confirm") != Some(&Value::Bool(true)) {
                return Err(DeskError::bad("Order not confirmed. Nothing was sent to Groww."));
            }
        }
        if action == "status" || action == "state" {
            return Ok(self.groww_status_view());
        }
        if action == "disconnect" {
            self.inner.lock().groww_trader = None;
            self.save_groww_state("", "", "", None);
            return Ok(self.groww_status_view());
        }
        if action == "connect" {
            let tok = b.get("access_token").filter(|v| dcore::pyjson::truthy(v)).or_else(|| b.get("token").filter(|v| dcore::pyjson::truthy(v))).map(py_str).unwrap_or_default().trim().to_string();
            let akey = sv("api_key", "").trim().to_string();
            let asec = sv("api_secret", "").trim().to_string();
            if tok.is_empty() && (akey.is_empty() || asec.is_empty()) {
                return Err(DeskError::bad("Enter a Groww Access Token (or API Key + API Secret) to connect."));
            }
            let cache_dir = if self.memory_db() { std::path::PathBuf::from("data/instruments") } else { self.groww_cache_dir() };
            let o = GrowwOptions {
                access_token: Some(tok.clone()),
                api_key: Some(akey.clone()),
                api_secret: Some(asec.clone()),
                token_set_at: if tok.is_empty() { None } else { Some(self.now()) },
                cache_dir: Some(cache_dir),
                cfg: self.cfg.clone(),
                ..Default::default()
            };
            let trader = (self.groww_factory)(o).map_err(broker_err)?;
            self.inner.lock().groww_trader = Some(trader.clone());
            self.save_groww_state(&trader.access_token(), &akey, &asec, trader.token_set_at());
            if b.get("verify").map(dcore::pyjson::truthy).unwrap_or(true) {
                return trader.account_snapshot(&segment).map_err(broker_err);
            }
            return Ok(json!({"status": trader.status()}));
        }
        let trader = self
            .inner
            .lock()
            .groww_trader
            .clone()
            .ok_or_else(|| DeskError::bad("Groww order execution is not connected. Connect Groww in Settings first."))?;
        self.real_action(&trader, &action, b, &segment)
    }

    // ---- live ticks ---------------------------------------------------------------------------

    /// The stream's callback: footprint, watchlist prices, and a wake-up for the live stream's waiters.
    pub fn on_live_tick(&self, tick: &Value) {
        let sid = tick.get("id").filter(|v| dcore::pyjson::truthy(v)).map(py_str).unwrap_or_default();
        self.record_footprint(tick);
        {
            let mut watched = self.watched.lock();
            let ws_code = tick.get("ws_code");
            for (code, item) in watched.iter_mut() {
                let item_id = item.get("id").map(py_str).unwrap_or_else(|| "None".into());
                if item_id == sid || ws_code.and_then(Value::as_str) == Some(code.as_str()) {
                    let Some(m) = item.as_object_mut() else { continue };
                    if let Some(ltp) = tick.get("ltp").filter(|v| !v.is_null()) {
                        m.insert("ltp".into(), ltp.clone());
                        if let (Some(prev), Some(l)) = (m.get("prev_close").and_then(Value::as_f64), ltp.as_f64()) {
                            if prev > 0.0 {
                                let change = l - prev;
                                m.insert("change".into(), json!(change));
                                m.insert("change_pct".into(), json!((change / prev) * 100.0));
                            }
                        }
                    }
                    for fld in ["bid", "ask", "volume", "oi", "high", "low", "lag_ms", "ts"] {
                        if let Some(v) = tick.get(fld).filter(|v| !v.is_null()) {
                            m.insert(fld.into(), v.clone());
                        }
                    }
                    m.insert("stream".into(), json!("websocket"));
                }
            }
        }
        self.bump_tick();
    }

    fn record_footprint(&self, tick: &Value) {
        let code = tick.get("ws_code").filter(|v| dcore::pyjson::truthy(v)).or_else(|| tick.get("id").filter(|v| dcore::pyjson::truthy(v))).map(py_str).unwrap_or_default();
        let ltp = tick.get("ltp").filter(|v| !v.is_null());
        if code.is_empty() || ltp.is_none() {
            return;
        }
        let when = match tick.get("ts").and_then(Value::as_str) {
            Some(s) => match misc::footprint::Stamp::parse(s) {
                Some(st) => st,
                None => {
                    log::error!("footprint tick failed: Invalid isoformat string: '{s}'");
                    return;
                }
            },
            None => misc::footprint::Stamp::aware(&self.now()),
        };
        let symbol = tick.get("symbol").filter(|v| dcore::pyjson::truthy(v)).map(py_str).unwrap_or_default();
        self.footprint.add_tick(&code, when, f64_of(ltp), f64_of(tick.get("bid")), f64_of(tick.get("ask")), f64_of(tick.get("volume")), &symbol);
    }

    // ---- broker status and configuration ------------------------------------------------------

    pub fn broker_status_view(&self) -> Value {
        if !dcore::guest::on() {
            self.sync_shared_broker_files();
        }
        let (name, feed) = {
            let g = self.inner.lock();
            (g.broker_name.clone(), g.live_feed.clone())
        };
        let spec = BROKER_SPECS.get(&name).or_else(|| BROKER_SPECS.get("indstocks")).cloned().unwrap_or(json!({}));
        let implemented = spec.get("implemented").and_then(Value::as_bool).unwrap_or(false);
        let mut st = match &feed {
            Some(f) => obj(f.status()),
            None => obj(json!({
                "broker": name,
                "label": spec.get("label"),
                "connected": false,
                "stream_active": false,
                "token_present": false,
                "token_masked": "",
                "token_status": if implemented { "missing" } else { "not_implemented" },
                "token_expires_at": null,
                "daily_token_expiry": spec.get("daily_token_expiry").cloned().unwrap_or(Value::Null),
                "last_tick_at": null,
                "last_error": if implemented { Value::Null } else { spec.get("description").cloned().unwrap_or(Value::Null) },
                "subscribed_count": 0,
            })),
        };
        st.insert("implemented".into(), json!(implemented));
        st.insert("token_shared".into(), json!(broker_file(&self.db_path, "broker").is_some()));
        let watched: Vec<Value> = self.watched.lock().values().cloned().collect();
        json!({"broker": name, "brokers": available_brokers(), "status": st, "watched": watched})
    }

    pub fn configure_broker_impl(&self, body: &Value) -> Result<Value, DeskError> {
        let Value::Object(b) = body else { return Err(DeskError::bad("request body must be a JSON object")) };
        let action = b.get("action").filter(|v| dcore::pyjson::truthy(v)).map(py_str).unwrap_or_else(|| "connect".into()).trim().to_lowercase();
        let current = self.inner.lock().broker_name.clone();
        let broker = b.get("broker").filter(|v| dcore::pyjson::truthy(v)).map(py_str).unwrap_or(current).trim().to_lowercase();
        if BROKER_SPECS.get(&broker).is_none() {
            return Err(DeskError::bad(format!("unknown broker {}", misc::util::py_repr_str(&broker))));
        }
        let old = {
            let mut g = self.inner.lock();
            g.broker_name = broker.clone();
            if action == "disconnect" {
                g.index_cache = None;
            }
            g.live_frame = None;
            g.live_prev = None;
            g.live_last_fetch_wall = 0.0;
            g.live_feed.take()
        };
        if let Some(f) = old {
            f.close();
        }
        if action == "disconnect" {
            self.save_broker_state(&broker, Some(Map::new()));
            return Ok(self.broker_status_view());
        }
        let creds = match b.get("credentials") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(m)) => m.clone(),
            Some(v) if !dcore::pyjson::truthy(v) => Map::new(),
            Some(_) => return Err(DeskError::bad("credentials must be an object")),
        };
        let spec = BROKER_SPECS.get(&broker).cloned().unwrap_or(json!({}));
        if !spec.get("implemented").and_then(Value::as_bool).unwrap_or(false) {
            self.save_broker_state(&broker, Some(Map::new()));
            let req = FeedRequest { broker: &broker, credentials: &creds, cfg: &self.cfg, on_tick: None, token_set_at: None };
            let feed = (self.feed_factory)(&req).map_err(broker_err)?;
            self.inner.lock().live_feed = Some(feed);
            return Ok(self.broker_status_view());
        }
        let token = creds.get("token").filter(|v| dcore::pyjson::truthy(v)).map(py_str).unwrap_or_default().trim().to_string();
        if token.is_empty() {
            return Err(DeskError::bad("Enter a daily access token to connect"));
        }
        let mut c = Map::new();
        c.insert("token".into(), json!(token));
        let req = FeedRequest { broker: &broker, credentials: &c, cfg: &self.cfg, on_tick: Some(self.on_tick_callback()), token_set_at: None };
        let feed = (self.feed_factory)(&req).map_err(broker_err)?;
        self.inner.lock().live_feed = Some(feed.clone());
        self.save_broker_state(&broker, Some(c));
        // Keep watched subscriptions alive on the new feed.
        let watched: Vec<Value> = self.watched.lock().values().cloned().collect();
        if !watched.is_empty() {
            feed.watch(&watched);
        }
        if b.get("verify").map(dcore::pyjson::truthy).unwrap_or(true) {
            if let Some(res) = feed.ensure_instruments(&self.now()) {
                match res {
                    Ok(()) => {}
                    Err(BrokerError::TokenExpired(m)) => {
                        // Keep the feed so status shows token_status="expired" and last_error.
                        self.notify_text("feed", &dcore::tgfmt::Card::new("🔌", &dcore::tgfmt::b("Broker token expired")).text("Enter today's token on the desk. Live prices and paper trades wait for it.").html(), Some("token-expired"), Some(3.0 * 3600.0));
                        let mut out = obj(self.broker_status_view());
                        out.insert("error".into(), json!(m));
                        return Ok(Value::Object(out));
                    }
                    Err(e) if e.is_broker_error() => feed.set_last_error(e.message()),
                    Err(e) => return Err(broker_err(e)),
                }
            }
        }
        if feed.supports_live_stream() && feed.has_start_stream() {
            feed.start_stream();
        }
        Ok(self.broker_status_view())
    }

    // ---- search & live watchlist ---------------------------------------------------------

    pub fn search_impl(&self, query: &str, limit: i64) -> Result<Value, DeskError> {
        let q = query.trim().to_string();
        if q.is_empty() {
            return Ok(json!({"query": "", "results": [], "source": "none"}));
        }
        let (feed, frame) = {
            let g = self.inner.lock();
            (g.live_feed.clone(), g.frame.clone())
        };
        if let Some(feed) = feed.filter(|f| f.token_status().as_deref() == Some("active")) {
            match feed.search_instruments(&q, limit.max(0) as usize) {
                Ok(results) => return Ok(json!({"query": q, "results": results, "source": feed.name()})),
                Err(BrokerError::TokenExpired(m)) => {
                    return Ok(json!({"query": q, "results": [], "source": feed.name(), "needs_token": true, "error": m}))
                }
                Err(e) => return Err(broker_err(e)),
            }
        }
        // Fallback: search strikes inside the current frame so Search stays useful offline.
        let q_up = q.to_uppercase();
        let terms: Vec<&str> = q_up.split_whitespace().collect();
        let mut results: Vec<Value> = vec![];
        let und = dcore::underlyings::active();
        let spot_terms = if und.is_nifty() { "NIFTY SPOT INDEX".to_string() } else { format!("{} {} SPOT INDEX", und.fo_symbol, und.label.to_uppercase()) };
        if terms.iter().all(|t| spot_terms.contains(t)) {
            results.push(json!({
                "id": "SYNTH_SPOT", "symbol": format!("{} (Synthetic)", und.fo_symbol), "name": format!("Synthetic {} spot", if und.is_nifty() { "Nifty" } else { und.label }), "segment": "SYNTHETIC",
                "exchange": "SIM", "instrument_type": "INDEX", "expiry": null, "strike": null, "option_type": null,
                "ws_code": "SIM:SPOT", "rest_code": "SIM_SPOT",
            }));
        }
        for row in &frame.rows {
            let opt = if row.kind == Kind::Upper { "CE" } else { "PE" };
            let exp = date_iso(row.expiry);
            let k = format_g(row.strike);
            let sym = format!("{} {exp} {k} {opt}", und.fo_symbol);
            let up = sym.to_uppercase();
            if terms.iter().all(|t| up.contains(t)) {
                results.push(json!({
                    "id": format!("SIM_{exp}_{k}_{opt}"), "symbol": sym, "name": format!("Synthetic {sym}"),
                    "segment": "SYNTHETIC", "exchange": "SIM", "instrument_type": "OPT", "expiry": exp, "strike": row.strike,
                    "option_type": opt, "ws_code": format!("SIM:{exp}:{k}:{opt}"), "rest_code": format!("SIM_{exp}_{k}_{opt}"),
                }));
                if results.len() as i64 >= limit {
                    break;
                }
            }
        }
        Ok(json!({"query": q, "results": results, "source": "synthetic",
                  "hint": "Connect a live broker in Broker settings to search live NSE stocks and options."}))
    }

    pub fn lookup_quote_impl(&self, instrument: &Value) -> Result<Value, DeskError> {
        // a simulated stock option from the stock chain: priced by its own code
        if let Some(s) = instrument.as_str().filter(|s| crate::stock_chains::is_sim_stock_code(s)) {
            return self.sim_stock_quote(s);
        }
        if let Some(code) = instrument.get("ws_code").map(py_str).filter(|s| crate::stock_chains::is_sim_stock_code(s)) {
            return self.sim_stock_quote(&code);
        }
        if let Some(s) = instrument.as_str().filter(|s| s.starts_with("SIM:")) {
            return self.synthetic_quote(s);
        }
        if let Some(code) = instrument.get("ws_code").map(py_str).filter(|s| s.starts_with("SIM:")) {
            return self.synthetic_quote(&code);
        }
        let feed = self.inner.lock().live_feed.clone();
        let Some(feed) = feed else { return Err(DeskError::bad("No live broker feed connected")) };
        feed.fetch_quote(instrument).map_err(broker_err)
    }

    pub fn synthetic_quote(&self, ws_code: &str) -> Result<Value, DeskError> {
        let f = self.inner.lock().frame.clone();
        if ws_code == "SIM:SPOT" {
            return Ok(json!({"id": "SYNTH_SPOT", "symbol": format!("{} (Synthetic)", dcore::underlyings::active().fo_symbol), "segment": "SYNTHETIC", "ws_code": ws_code,
                             "ltp": f.spot, "bid": null, "ask": null, "volume": null, "oi": null, "ts": dt_iso(&f.ts),
                             "stream": "synthetic"}));
        }
        let parts: Vec<&str> = ws_code.split(':').collect();
        let index_err = || DeskError::internal("IndexError", "list index out of range");
        let p1 = *parts.get(1).ok_or_else(index_err)?;
        let exp = dcore::clock::parse_date(p1).ok_or_else(|| DeskError::bad(format!("Invalid isoformat string: {}", misc::util::py_repr_str(p1))))?;
        let p2 = *parts.get(2).ok_or_else(index_err)?;
        let strike = misc::util::py_float_str(p2).ok_or_else(|| DeskError::bad(format!("could not convert string to float: {}", misc::util::py_repr_str(p2))))?;
        let p3 = *parts.get(3).ok_or_else(index_err)?;
        let kind = if p3 == "CE" { Kind::Upper } else { Kind::Lower };
        let row = f.lookup(exp, strike, kind);
        let g = |x: Option<f64>| x.map(dcore::pyjson::fnum).unwrap_or(Value::Null);
        Ok(json!({
            "id": ws_code, "symbol": format!("{} {p1} {} {p3}", dcore::underlyings::active().fo_symbol, format_g(strike)), "segment": "SYNTHETIC", "expiry": p1,
            "strike": strike, "option_type": p3, "ws_code": ws_code,
            "ltp": g(row.map(|r| r.ltp)), "bid": g(row.map(|r| r.bid)), "ask": g(row.map(|r| r.ask)),
            "volume": g(row.map(|r| r.volume)), "oi": g(row.map(|r| r.oi)), "ts": dt_iso(&f.ts), "stream": "synthetic",
        }))
    }

    pub fn watch_action_impl(&self, body: &Value) -> Result<Value, DeskError> {
        let Value::Object(b) = body else { return Err(DeskError::bad("request body must be a JSON object")) };
        let action = b.get("action").filter(|v| dcore::pyjson::truthy(v)).map(py_str).unwrap_or_else(|| "add".into()).trim().to_lowercase();
        let list = |s: &DeskState| -> Vec<Value> { s.watched.lock().values().cloned().collect() };
        if action == "remove" {
            let code = b.get("ws_code").filter(|v| dcore::pyjson::truthy(v)).map(py_str).unwrap_or_default().trim().to_string();
            self.watched.lock().shift_remove(&code);
            return Ok(json!({"watched": list(self)}));
        }
        if action == "refresh" {
            for item in list(self) {
                if let Ok(q) = self.lookup_quote_impl(&item) {
                    let code = q.get("ws_code").map(py_str).unwrap_or_default();
                    self.watched.lock().insert(code, q);
                }
            }
            return Ok(json!({"watched": list(self)}));
        }
        if action != "add" {
            return Err(DeskError::bad("watch action must be add, remove or refresh"));
        }
        let inst = b.get("instrument").filter(|v| dcore::pyjson::truthy(v)).ok_or_else(|| DeskError::bad("instrument is required"))?;
        let quote = self.lookup_quote_impl(inst)?;
        let code = quote.get("ws_code").map(py_str).ok_or_else(|| DeskError::internal("KeyError", "'ws_code'"))?;
        self.watched.lock().insert(code, quote.clone());
        Ok(json!({"quote": quote, "watched": list(self)}))
    }

    pub fn stream_snapshot_impl(&self) -> Result<Value, DeskError> {
        let feed = self.inner.lock().live_feed.clone();
        let snap = feed.as_ref().map(|f| TickSnap::of(&**f));
        // the synthetic quotes in the watchlist follow the practice market
        let watched: Vec<Value> = {
            let mut w = self.watched.lock();
            let sims: Vec<String> = w.keys().filter(|_| true).cloned().collect();
            for code in sims {
                let Some(item) = w.get(&code) else { continue };
                let wc = item.get("ws_code").map(py_str).unwrap_or_default();
                if wc.starts_with("SIM:") {
                    if let Ok(Value::Object(q)) = self.synthetic_quote(&wc) {
                        if let Some(m) = w.get_mut(&code).and_then(Value::as_object_mut) {
                            for (k, v) in q {
                                m.insert(k, v);
                            }
                        }
                    }
                }
            }
            w.values().cloned().collect()
        };
        let (spot, vix, fut, n) = match &snap {
            Some(s) => (s.ltp_value(&s.uid), s.ltp_value(&s.vid), s.ltp_value(&s.fid), s.ticks.len()),
            None => (Value::Null, Value::Null, Value::Null, 0),
        };
        let mut simlab_snap = Value::Null;
        if dcore::guest::on() {
            // as it stands: only the desk's own beat and pages move the simulator on
            let g = self.inner.lock();
            if g.simlab.live_mode {
                simlab_snap = g.simlab.state();
            }
        } else if let (Some(feed), Some(snap)) = (&feed, &snap) {
            let now = self.now();
            self.take_hours();
            let mut g = self.inner.lock();
            let st = &mut *g;
            if st.simlab.live_mode {
                if let Some(lf) = st.live_frame.clone() {
                    let overlaid = overlay_live_ticks(&with_far_legs(&lf, &**feed, &st.simlab, &[]), snap, now);
                    let prev_open = open_legs(&st.simlab);
                    if let Err(e) = st.simlab.sync_live_frame(overlaid, Some(&self.cfg)) {
                        return Err(crate::simlab::lab_err(e));
                    }
                    if open_legs(&st.simlab) > prev_open {
                        watch_simlab_open_legs(st, &**feed);
                    }
                    simlab_snap = st.simlab.state();
                }
            }
        }
        let status = self.broker_status_view().get("status").cloned().unwrap_or(Value::Null);
        Ok(json!({"seq": self.tick_seq(), "status": status, "spot": spot, "vix": vix, "futures": fut, "watched": watched,
                  "ticks_count": n, "simlab": simlab_snap}))
    }

    // ---- live view ----------------------------------------------------------------------------

    /// Stored daily bars before `day`, the same list while the history is unchanged (the fitted models are
    /// cached by content in this port, so this only saves the reads).
    pub fn stored_bars_before(&self, store: &TelemetryStore, day: NaiveDate) -> Result<Arc<Vec<Bar>>, DeskError> {
        let iso = date_iso(day);
        let key = {
            let conn = store.conn();
            let (n, last): (i64, Option<String>) = conn
                .query_row("SELECT COUNT(*), MAX(day) FROM daily_bars WHERE day < ?", [&iso], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(db_err)?;
            let tail: Option<String> = match &last {
                Some(l) => conn
                    .query_row("SELECT open, high, low, close, vix_close, source FROM daily_bars WHERE day = ?", [l], |r| {
                        let f = |i: usize| -> rusqlite::Result<String> { Ok(format!("{:?}", r.get::<_, Option<f64>>(i)?)) };
                        Ok(format!("{},{},{},{},{},{:?}", f(0)?, f(1)?, f(2)?, f(3)?, f(4)?, r.get::<_, Option<String>>(5)?))
                    })
                    .ok(),
                None => None,
            };
            format!("{}|{iso}|{n}|{last:?}|{tail:?}", store.path)
        };
        if let Some((k, bars)) = &self.inner.lock().stored_bars_cache {
            if *k == key {
                return Ok(bars.clone());
            }
        }
        let bars: Vec<Bar> = store
            .daily_bars(None, None)
            .map_err(db_err)?
            .into_iter()
            .filter(|b| b.day < iso)
            .map(|b| Bar {
                day: b.day,
                open: b.open.unwrap_or(f64::NAN),
                high: b.high.unwrap_or(f64::NAN),
                low: b.low.unwrap_or(f64::NAN),
                close: b.close.unwrap_or(f64::NAN),
                vix_close: b.vix_close,
                source: b.source.unwrap_or_default(),
            })
            .collect();
        let bars = Arc::new(bars);
        self.inner.lock().stored_bars_cache = Some((key, bars.clone()));
        Ok(bars)
    }

    fn live_bars_for(&self, frame: &ChainFrame, store: &TelemetryStore) -> Result<(Arc<Vec<Bar>>, &'static str), DeskError> {
        let bars = self.stored_bars_before(store, frame.ts.date_naive())?;
        if bars.len() >= 60 {
            return Ok((bars, "stored"));
        }
        let day = frame.ts.date_naive();
        if let Some((d, b)) = &self.inner.lock().live_fallback_bars {
            if *d == day {
                return Ok((b.clone(), "calibrated_fallback"));
            }
        }
        let vol = if finite(frame.vix) && frame.vix > 0.0 { frame.vix / 100.0 / 1.1 } else { 0.13 };
        let spot = if finite(frame.spot) && frame.spot > 0.0 { frame.spot } else { dcore::underlyings::active().practice_spot };
        let synth = synthetic_daily_bars(day - Duration::days(440), 300, 7, spot, vol, None, 1.1, 0.2);
        let scale = spot / synth[synth.len() - 1].close;
        let scaled: Vec<Bar> = synth.into_iter().map(|b| Bar { open: b.open * scale, high: b.high * scale, low: b.low * scale, close: b.close * scale, ..b }).collect();
        let scaled = Arc::new(scaled);
        self.inner.lock().live_fallback_bars = Some((day, scaled.clone()));
        Ok((scaled, "calibrated_fallback"))
    }

    /// Keep the live chain for the History tab: one snapshot per capture interval, in market hours only.
    pub fn record_live(&self, frame: &ChainFrame, store: &TelemetryStore) -> bool {
        let ts = localize(frame.ts, &self.cfg);
        if !dcore::clock::in_session(&ts, &self.cfg, &Holidays::new()) {
            return false;
        }
        let r = (|| -> Result<bool, String> {
            if let Some(latest) = store.latest_capture_time().map_err(|e| e.to_string())? {
                let gap = (ts - localize(latest, &self.cfg)).num_microseconds().unwrap_or(i64::MAX) as f64 / 1e6;
                if gap.abs() < (self.cfg.record_interval_minutes * 60) as f64 {
                    return Ok(false);
                }
            }
            store.save_frame(frame, "intraday").map_err(|e| e.to_string())?;
            store::history_days::register_day(store, ts.date_naive(), "recorded", &self.now(), None, false).map_err(|e| e.to_string())?;
            Ok(true)
        })();
        r.unwrap_or(false)
    }

    /// Tells the feed which expiries to fetch besides the nearest: the ones asked for now, the ones the simulator's open
    /// trades and waiting orders are on (their stops need the price), and [`ASKED_MOST`] that other pages looked at in the
    /// last [`ASKED_SECONDS`]. Each is one more broker call at every fetch, so nothing else is kept. True when one asked
    /// for now is new and not in the chain there: worth a fetch at once.
    pub(crate) fn want_expiries(&self, feed: &dyn DeskFeed, now: &Dt, asked: &BTreeSet<NaiveDate>) -> bool {
        // a guest sees the expiries the desk has: another one would be a broker call more at every fetch
        if dcore::guest::on() {
            return false;
        }
        let Some(have) = feed.extra_expiries() else { return false };
        let mut wanted: BTreeSet<NaiveDate> = {
            let g = self.inner.lock();
            let open = g.simlab.positions.iter().flat_map(|p| &p.legs).filter(|l| l.status.as_str() == "open").map(|l| l.expiry);
            let waiting = g.simlab.gtts.iter().filter(|t| t.status == "pending").flat_map(|t| &t.legs).filter_map(sim::simlab::leg_contract).map(|c| c.0);
            open.chain(waiting).chain(asked.iter().copied()).collect()
        };
        let mut recent = self.asked_expiries.lock();
        if wanted.is_empty() && recent.is_empty() && have.is_empty() {
            return false;
        }
        // the nearest come with every fetch, and one that has run out has no chain
        let later: Option<BTreeSet<NaiveDate>> = match feed.available_expiries(now) {
            Some(Ok(l)) if !l.is_empty() => Some(l.into_iter().skip(NEAREST_EXPIRIES).collect()),
            _ => None,
        };
        let fetched_apart = |e: &NaiveDate| later.as_ref().is_none_or(|l| l.contains(e));
        let at = (self.mono)();
        recent.extend(asked.iter().filter(|e| fetched_apart(e)).map(|e| (*e, at)));
        recent.retain(|_, t| at - *t < ASKED_SECONDS);
        let mut others: Vec<(NaiveDate, f64)> = recent.iter().filter(|(e, _)| !wanted.contains(e)).map(|(e, t)| (*e, *t)).collect();
        others.sort_by(|a, b| b.1.total_cmp(&a.1));
        wanted.extend(others.into_iter().take(ASKED_MOST).map(|x| x.0));
        wanted.retain(fetched_apart);
        drop(recent);
        if wanted == have {
            return false;
        }
        let got = self.inner.lock().live_frame.as_ref().map(|f| f.expiries()).unwrap_or_default();
        let missing = asked.iter().any(|e| wanted.contains(e) && !got.contains(e));
        feed.set_extra_expiries(wanted);
        missing
    }

    /// Fetches the live chain when the one there is [`LIVE_CHAIN_TTL_SECONDS`] old (always with `force`). One fetch at a
    /// time: pages, the simulator's checks and the algo that ask during it wait for it and take what it brought, a
    /// failure too, instead of each asking the broker again.
    pub(crate) fn refresh_live_chain(&self, feed: &dyn DeskFeed, now: &Dt, force: bool) -> Result<(), BrokerError> {
        let stale = || {
            let g = self.inner.lock();
            g.live_frame.is_none() || ((self.mono)() - g.live_last_fetch_wall) >= LIVE_CHAIN_TTL_SECONDS
        };
        if dcore::guest::on() {
            return self.chain_for_guest(feed, now);
        }
        if !force && !stale() {
            return Ok(());
        }
        let asked = std::time::Instant::now();
        let mut failed = self.chain_failed.lock();
        if !force {
            if !stale() {
                return Ok(());
            }
            if let Some((at, e)) = failed.as_ref().filter(|x| x.0 > asked) {
                log::debug!("the chain fetch this one waited for failed {:.1} s ago", at.elapsed().as_secs_f64());
                return Err(e.clone());
            }
        }
        let got = match feed.fetch_frame(now) {
            Ok(f) => Arc::new(f),
            Err(e) => {
                *failed = Some((std::time::Instant::now(), e.clone()));
                return Err(e);
            }
        };
        let mut g = self.inner.lock();
        if let Some(lf) = g.live_frame.clone() {
            if lf.ts.date_naive() == got.ts.date_naive() {
                g.live_prev = Some(lf);
            }
        }
        g.live_frame = Some(got);
        g.live_last_fetch_wall = (self.mono)();
        Ok(())
    }

    /// A guest takes the chain the desk fetched last (its own beats do that every half minute while the market is open, and
    /// the stream's ticks are laid over it). Only a desk that has none yet fetches one, and tries again after a minute at the
    /// earliest.
    fn chain_for_guest(&self, feed: &dyn DeskFeed, now: &Dt) -> Result<(), BrokerError> {
        if self.inner.lock().live_frame.is_some() {
            return Ok(());
        }
        {
            let mut tried = self.guest_tried.lock();
            if tried.is_some_and(|t: std::time::Instant| t.elapsed().as_secs() < 60) {
                return Err(BrokerError::Broker("The desk has no prices yet. This page looks again by itself.".into()));
            }
            *tried = Some(std::time::Instant::now());
        }
        dcore::guest::as_desk(|| self.refresh_live_chain(feed, now, false))
    }

    /// Prices of options on strikes beyond the chain the models read, for the algo's open trades: from the wider chain the
    /// broker already sent with it (ticks laid over it), and past its end from one quote call.
    pub(crate) fn held_quotes(&self, wanted: &[Contract]) -> HashMap<Contract, Quote> {
        let (feed, frame) = {
            let g = self.inner.lock();
            (g.live_feed.clone(), g.live_frame.clone())
        };
        let (Some(feed), Some(frame)) = (feed, frame) else { return HashMap::new() };
        let sent = frame.expiries();
        let kind = |c: &Contract| if c.2 { Kind::Upper } else { Kind::Lower };
        let mut far = ChainFrame::new(frame.ts, frame.spot);
        for c in wanted.iter().filter(|c| sent.contains(&c.0)) {
            // only an expiry of this very chain: an older one's far strikes may still be there
            let Some(x) = feed.chain_extra(c.0) else { continue };
            far.rows.extend(x.far.iter().find(|r| r.kind == kind(c) && (r.strike + 0.0).to_bits() == c.1).cloned());
        }
        let snap = TickSnap::of(&*feed);
        let mut out: HashMap<Contract, Quote> = overlay_live_ticks(&Arc::new(far), &snap, frame.ts)
            .rows
            .iter()
            .filter(|r| r.mid().is_finite() && r.mid() > 0.0)
            .map(|r| (contract(r.expiry, r.strike, r.kind == Kind::Upper), Quote { mid: r.mid(), bid: r.bid, ask: r.ask }))
            .collect();
        let rest: Vec<(Contract, Value)> = wanted
            .iter()
            .filter(|c| !out.contains_key(c))
            .filter_map(|c| Some((*c, snap.fno.as_ref()?.get(&(c.0, dcore::model::strike_key(f64::from_bits(c.1)), kind(c)))?.clone())))
            .collect();
        if rest.is_empty() {
            return out;
        }
        let asked: Vec<Value> = rest.iter().map(|x| x.1.clone()).collect();
        match feed.fetch_quotes(&asked) {
            Ok(got) => {
                for ((c, _), q) in rest.iter().zip(got.unwrap_or_default()) {
                    // yesterday's close is not a price of now
                    let Some(q) = q.filter(|q| q["stream"] != "close") else { continue };
                    let num = |k: &str| q[k].as_f64().unwrap_or(f64::NAN);
                    let row = ChainRow { ltp: num("ltp"), bid: num("bid"), ask: num("ask"), ..ChainRow::new(c.0, f64::from_bits(c.1), kind(c)) };
                    if row.mid().is_finite() && row.mid() > 0.0 {
                        out.insert(*c, Quote { mid: row.mid(), bid: row.bid, ask: row.ask });
                    }
                }
            }
            Err(e) => log::warn!("quotes of {} open algo options: {e}", rest.len()),
        }
        out
    }

    fn live_failure(&self, needs_token: bool, error: String) -> Value {
        json!({"mode": "live", "live_ready": false, "needs_token": needs_token, "broker": self.broker_status_view(),
               "error": error, "simulator": {"available": false}})
    }

    #[allow(clippy::too_many_arguments)]
    pub fn live_view(
        &self,
        cfg: Option<&Settings>,
        templates: Option<&Templates>,
        custom: Option<&Value>,
        after_days: Value,
        edge_window_days: Value,
        picker: Option<&Value>,
        evaluate: Option<&Value>,
        force_refresh: bool,
        chain_expiry: Option<NaiveDate>,
        strategy_expiry: Option<NaiveDate>,
    ) -> Result<Value, DeskError> {
        let broker_info = self.broker_status_view();
        let feed = self.inner.lock().live_feed.clone();
        let Some(feed) = feed else {
            return Ok(json!({"mode": "live", "live_ready": false, "needs_token": true, "broker": broker_info,
                             "error": "No live broker is connected. Open Broker settings to connect.", "simulator": {"available": false}}));
        };
        let use_cfg = cfg.unwrap_or(&self.cfg);
        let now = localize((self.clock)(), use_cfg);
        let mut force = force_refresh;
        let fetched: Result<(Arc<ChainFrame>, Option<Arc<ChainFrame>>), BrokerError> = (|| {
            // A later expiry the page picked is fetched with the nearest ones while the page shows it.
            // (the strategy expiry the Strategies page picked is fetched the same way)
            let picked: BTreeSet<NaiveDate> = chain_expiry.into_iter().chain(strategy_expiry).collect();
            force |= self.want_expiries(&*feed, &now, &picked);
            self.refresh_live_chain(&*feed, &now, force)?;
            let snap = TickSnap::of(&*feed);
            let now2 = self.now();
            let mut g = self.inner.lock();
            let lf = g.live_frame.clone().expect("fetched above");
            let frame = overlay_live_ticks(&lf, &snap, now2);
            let prev = g.live_prev.clone();
            if finite(frame.spot) && !dcore::guest::on() {
                g.live_day_spots.entry(frame.ts.date_naive()).or_default().push(frame.spot);
            }
            Ok((frame, prev))
        })();
        let (frame, prev) = match fetched {
            Ok(x) => x,
            Err(BrokerError::TokenExpired(m)) => {
                self.notify_text("feed", &dcore::tgfmt::Card::new("🔌", &dcore::tgfmt::b("Broker token expired")).text("Enter today's token on the desk. Live prices and paper trades wait for it.").html(), Some("token-expired"), Some(3.0 * 3600.0));
                return Ok(self.live_failure(true, m));
            }
            Err(BrokerError::NotImplemented(m)) => return Ok(self.live_failure(false, m)),
            Err(e) => {
                self.notify_text(
                    "feed",
                    &dcore::tgfmt::Card::new("🔌", &dcore::tgfmt::b("Live feed error: prices not updating"))
                        .text(&format!("{}: {}", e.class_name(), e.message().chars().take(160).collect::<String>()))
                        .html(),
                    Some("feed-error"),
                    Some(1800.0),
                );
                return Ok(self.live_failure(false, format!("Live feed error: {}", e.message())));
            }
        };
        if frame.rows.is_empty() {
            return Ok(self.live_failure(false, "Live broker returned an empty option chain (market may be closed or no strikes matched).".into()));
        }
        let (bars, bars_source, events, news_items) = {
            let store = self.fresh_store().map_err(db_err)?;
            if !dcore::guest::on() {
                self.record_live(&frame, &store);
            }
            let (bars, src) = self.live_bars_for(&frame, &store)?;
            let day = frame.ts.date_naive();
            let events = store.events_between(day, day + Duration::days(10), None).map_err(db_err)?;
            let news = news_between(&store, &(frame.ts - Duration::days(1)), &frame.ts).map_err(db_err)?;
            (bars, src, events, news)
        };
        let eval_key = evaluate.and_then(|e| e.get("key")).filter(|k| dcore::pyjson::truthy(k)).map(py_str);
        let eval_holding = evaluate.and_then(|e| e.get("holding")).map(py_str).unwrap_or_else(|| "intraday".into());
        let eval_ctx = eval_key.as_deref().map(|k| EvaluationContext { key: Some(k), bars: &bars, holding: Some(&eval_holding), news: &news_items, levels: order_levels(evaluate), ..Default::default() });
        let flag = |k: &str| picker.and_then(|p| p.get(k)).map(dcore::pyjson::truthy).unwrap_or(false);
        let pick_ctx = PickContext { bars: &bars, rank: flag("rank"), suggest: flag("suggest"), news: &news_items, ..Default::default() };
        let far = strategy_expiry.and_then(|e| feed.chain_extra(e)).map(|x| {
            overlay_live_ticks(&Arc::new(ChainFrame { rows: x.far.clone(), ..(*frame).clone() }), &TickSnap::of(&*feed), frame.ts)
        });
        let o = DeskOptions {
            prev: prev.as_deref(),
            now: Some(frame.ts),
            templates,
            custom,
            after_days,
            volatility_bars: Some(&bars),
            edge_window_days,
            events: &events,
            evaluation_context: eval_ctx.as_ref(),
            pick_context: Some(&pick_ctx),
            chain_expiry,
            strategy_expiry,
            strategy_far: far.as_ref().map_or(&[], |f| &f.rows),
            ..Default::default()
        };
        let mut view = desk_view(&frame, use_cfg, &o).map_err(bad)?;
        let shown = view.get("chain_expiry").and_then(Value::as_str).and_then(dcore::clock::parse_date);
        let extra = shown.and_then(|e| feed.chain_extra(e));
        let snap = TickSnap::of(&*feed);
        add_chain_extras(&mut view, &frame, extra.as_deref().map(|x| (x, &snap)), use_cfg);
        let later = match feed.available_expiries(&now) {
            Some(Ok(l)) => l,
            _ => vec![],
        };
        let m = view.as_object_mut().expect("the view is an object");
        // the expiry pickers of a guest hold the expiries the desk has prices of
        let later: Vec<NaiveDate> = if dcore::guest::on() {
            let have = frame.expiries();
            later.into_iter().filter(|e| have.contains(e)).collect()
        } else {
            later
        };
        if !later.is_empty() {
            m.insert("chain_expiries".into(), json!(later.iter().map(|d| date_iso(*d)).collect::<Vec<_>>()));
            m.insert("strategy_expiries".into(), json!(strategy_expiries(&later, now.date_naive()).iter().map(|d| date_iso(*d)).collect::<Vec<_>>()));
        }
        m.insert("news".into(), news_view(&news_items, &events, &frame.ts, use_cfg, None, 20));
        m.insert("mode".into(), json!("live"));
        m.insert("live_ready".into(), json!(true));
        m.insert("needs_token".into(), json!(false));
        m.insert("bars_source".into(), json!(bars_source));
        m.insert("broker".into(), self.broker_status_view());
        m.insert("simulator".into(), json!({"available": false}));
        Ok(view)
    }

    // ---- the index strip ------------------------------------------------------------------------

    /// Nifty 50, Bank Nifty and Sensex for the top of the market page.
    pub fn index_strip(&self, view: &Value) -> Result<Value, DeskError> {
        let mode = view.get("mode").filter(|m| dcore::pyjson::truthy(m)).and_then(Value::as_str).unwrap_or("synthetic").to_string();
        if view.get("mode").and_then(Value::as_str) == Some("stored") && view.get("ts").map(dcore::pyjson::truthy).unwrap_or(false) {
            return self.history_index_strip(view);
        }
        let (feed, cached) = {
            let g = self.inner.lock();
            (g.live_feed.clone(), g.index_cache.clone())
        };
        if let Some(feed) = feed {
            if let Some(_probe) = Some(()) {
                let mut strip: Option<Value> = None;
                let mut has = true;
                match cached.clone() {
                    Some((t, s)) if (self.mono)() - t < if dcore::guest::on() { GUEST_INDEX_SECONDS } else { INDEX_TTL_SECONDS } => strip = Some(s),
                    _ => match feed.fetch_indices() {
                        None => has = false,
                        Some(Ok(items)) => {
                            let s = json!({"live": true, "items": items});
                            self.inner.lock().index_cache = Some(((self.mono)(), s.clone()));
                            strip = Some(s);
                        }
                        Some(Err(e)) => {
                            log::debug!("index quotes failed: {}", e.message());
                            strip = cached.filter(|_| dcore::guest::on()).map(|c| c.1);
                        }
                    },
                }
                if has {
                    if let Some(strip) = strip {
                        let note = match mode.as_str() {
                            "live" => "",
                            "simlab" => "Live index prices; the positions below are the simulation's.",
                            "stored" => "Live index prices; the market below is stored history.",
                            _ => "Live index prices; the market below is the practice market.",
                        };
                        let mut out = obj(self.live_session(&strip, None));
                        out.insert("note".into(), json!(note));
                        return Ok(Value::Object(out));
                    }
                }
            }
        }
        let mut items: Vec<Map<String, Value>> = [("NIFTY", "Nifty 50"), ("BANKNIFTY", "Bank Nifty"), ("SENSEX", "Sensex")]
            .iter()
            .map(|(k, n)| obj(json!({"key": k, "name": n, "ltp": null, "prev_close": null, "change": null, "change_pct": null})))
            .collect();
        let spot = view.get("spot").and_then(Value::as_f64).filter(|x| x.is_finite());
        let prev = view.get("prev_spot").and_then(Value::as_f64);
        // the view's spot is the desk's own index (Nifty, or Bank Nifty)
        let und = dcore::underlyings::active();
        let at = match items.iter().position(|it| it.get("key").and_then(Value::as_str) == Some(und.fo_symbol)) {
            Some(i) => i,
            None => {
                // an index of the selector (Fin Nifty, Midcap Select, Next 50) gets its own place at the end
                items.push(obj(json!({"key": und.fo_symbol, "name": und.label, "ltp": null, "prev_close": null, "change": null, "change_pct": null})));
                items.len() - 1
            }
        };
        if let Some(spot) = spot {
            items[at].insert("ltp".into(), view.get("spot").cloned().unwrap_or(Value::Null));
            if let Some(prev) = prev.filter(|p| p.is_finite() && *p > 0.0) {
                items[at].insert("prev_close".into(), view.get("prev_spot").cloned().unwrap_or(Value::Null));
                items[at].insert("change".into(), json!(spot - prev));
                items[at].insert("change_pct".into(), json!((spot - prev) / prev * 100.0));
            }
        }
        let name = und.spoken();
        let extra = if mode == "synthetic" {
            format!(" {name} here is the practice market's.")
        } else if mode == "simlab" && !items[at]["ltp"].is_null() {
            format!(" {name} here is the simulation's.")
        } else {
            String::new()
        };
        Ok(json!({"live": false, "items": items, "note": format!("Connect a broker in Settings for live index prices.{extra}")}))
    }

    /// The live strip's day: no open, high or low before 09:15, and no close until the 15:30 close.
    pub fn live_session(&self, strip: &Value, now: Option<Dt>) -> Value {
        let now = localize(now.unwrap_or_else(|| self.now()), &self.cfg);
        let (open_dt, close_dt) = session_bounds(now.date_naive(), &self.cfg);
        let trading = dcore::calendar::is_session_day(now.date_naive(), &self.holidays());
        let session = if !trading || now >= close_dt {
            "closed"
        } else if now >= open_dt {
            "open"
        } else {
            "pre"
        };
        let mut items = vec![];
        for it in strip.get("items").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
            let mut it = obj(it.clone());
            match session {
                "pre" => {
                    for k in ["open", "high", "low", "close"] {
                        it.insert(k.into(), Value::Null);
                    }
                }
                "open" => {
                    it.insert("close".into(), Value::Null);
                    if let Some(ltp) = it.get("ltp").and_then(Value::as_f64) {
                        if let Some(h) = it.get("high").and_then(Value::as_f64) {
                            let v = if ltp > h { it["ltp"].clone() } else { it["high"].clone() };
                            it.insert("high".into(), v);
                        }
                        if let Some(l) = it.get("low").and_then(Value::as_f64) {
                            let v = if ltp < l { it["ltp"].clone() } else { it["low"].clone() };
                            it.insert("low".into(), v);
                        }
                    }
                }
                _ => {
                    let ltp = it.get("ltp").cloned().unwrap_or(Value::Null);
                    it.insert("close".into(), ltp);
                }
            }
            items.push(Value::Object(it));
        }
        let mut out = obj(strip.clone());
        out.insert("items".into(), Value::Array(items));
        out.insert("session".into(), json!(session));
        Value::Object(out)
    }

    pub fn holidays(&self) -> Holidays {
        if self.memory_db() {
            return Holidays::new();
        }
        self.store.holidays().unwrap_or_default()
    }

    /// History: the desk's index (Nifty 50, or Bank Nifty) on the day on screen.
    fn history_index_strip(&self, view: &Value) -> Result<Value, DeskError> {
        let ts_text = view.get("ts").map(py_str).unwrap_or_default();
        let ts = localize(server::pystd::datetime_fromisoformat(&ts_text).map_err(DeskError::BadRequest)?.localize(&self.cfg), &self.cfg);
        let day = ts.date_naive();
        let und = dcore::underlyings::active();
        let mut item = obj(json!({"key": und.fo_symbol, "name": und.label, "ltp": null, "prev_close": null, "change": null,
                                  "change_pct": null, "open": null, "high": null, "low": null, "close": null}));
        if let Some(s) = view.get("spot").filter(|v| v.as_f64().map(f64::is_finite).unwrap_or(false)) {
            item.insert("ltp".into(), s.clone());
        }
        let mut source = String::new();
        let store = self.read_store().map_err(db_err)?;
        let bars = store.daily_bars(Some(day - Duration::days(15)), Some(day)).map_err(db_err)?;
        let iso = date_iso(day);
        let bar = bars.iter().find(|b| b.day == iso);
        let prev = bars.iter().rev().find(|b| b.day < iso);
        if let Some(bar) = bar {
            for (k, v) in [("open", bar.open), ("high", bar.high), ("low", bar.low), ("close", bar.close)] {
                item.insert(k.into(), dcore::pyjson::onum(v));
            }
            source = match bar.source.as_deref() {
                Some("own") => "the desk's own recording",
                Some("indstocks") => "INDstocks candles",
                _ => "NSE",
            }
            .to_string();
        } else {
            let (open_dt, close_dt) = session_bounds(day, &self.cfg);
            let spots: Vec<f64> = {
                let conn = store.conn();
                let mut st = conn
                    .prepare("SELECT ts, spot FROM market_ticks WHERE ts >= ? AND ts <= ? AND spot IS NOT NULL ORDER BY ts")
                    .map_err(db_err)?;
                let rows = st.query_map([open_dt.timestamp(), close_dt.timestamp() + 3600], |r| r.get::<_, f64>(1)).map_err(db_err)?;
                rows.collect::<rusqlite::Result<_>>().map_err(db_err)?
            };
            if spots.len() >= 2 {
                item.insert("open".into(), json!(spots[0]));
                item.insert("high".into(), json!(crate::state::py_max_all(&spots)));
                item.insert("low".into(), json!(crate::state::py_min_all(&spots)));
                item.insert("close".into(), if ts >= close_dt { json!(spots[spots.len() - 1]) } else { Value::Null });
                source = "the stored snapshots".into();
            }
        }
        if let Some(c) = prev.and_then(|p| p.close) {
            item.insert("prev_close".into(), json!(c));
        }
        for k in ["open", "high", "low", "close", "prev_close"] {
            let ok = item.get(k).and_then(Value::as_f64).map(f64::is_finite).unwrap_or(false);
            if !ok {
                item.insert(k.into(), Value::Null);
            }
        }
        let ltp = item.get("ltp").and_then(Value::as_f64);
        let pc = item.get("prev_close").and_then(Value::as_f64).filter(|p| *p != 0.0);
        if let (Some(l), Some(p)) = (ltp, pc) {
            let change = l - p;
            item.insert("change".into(), json!(change));
            item.insert("change_pct".into(), json!(change / p * 100.0));
        }
        let name = format!("{} {} {}", day.format("%a"), chrono::Datelike::day(&day), day.format("%b %Y"));
        let note = if !source.is_empty() {
            format!("Nifty 50 on {name}: the price is this snapshot's; open, high, low and close are the day's, from {source}.")
        } else {
            format!("Nifty 50 on {name}: no open, high, low or close stored for this day.")
        };
        Ok(json!({"live": false, "history": true, "day": iso, "items": [item], "note": note}))
    }

    pub fn simlab_index_strip_impl(&self) -> Result<Value, DeskError> {
        let spot = self.inner.lock().simlab.sim_spot;
        self.index_strip(&json!({"mode": "simlab", "spot": dcore::pyjson::fnum(spot)}))
    }
}

pub fn open_legs(lab: &sim::simlab::SimulationSession) -> usize {
    lab.positions.iter().flat_map(|p| p.legs.iter()).filter(|l| l.status.as_str() == "open").count()
}

/// Subscribe the stream to every open SimLab leg's contract.
pub fn watch_simlab_open_legs(st: &Inner, feed: &dyn DeskFeed) {
    let Some(fno) = feed.fno_contracts().filter(|m| !m.is_empty()) else { return };
    let mut contracts = vec![];
    for pos in &st.simlab.positions {
        for leg in &pos.legs {
            if leg.status.as_str() == "open" {
                if let Some(c) = fno.get(&(leg.expiry, dcore::model::strike_key(leg.strike), leg.kind)) {
                    contracts.push(c.clone());
                }
            }
        }
    }
    if !contracts.is_empty() {
        feed.watch(&contracts);
    }
}
