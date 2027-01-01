//! The HTTP layer of optionselling/webui.py: `handle_request` (the routing table from method and path to the
//! desk), `make_handler` (login gate, auth routes, static files, JSON answers with gzip, the live price
//! stream), `BackgroundRunner`, `DeskHTTPServer`, `make_server` and `serve`.
//!
//! The desk itself (Python's `DeskState`) is the [`Desk`] trait: one method per DeskState method the
//! router and server call, with the same arguments. Each returns the JSON payload or a [`DeskError`] that
//! stands for the Python exception class the router tells apart.
//!
//! The server is a small blocking HTTP/1.1 server on `std::net`: one thread per connection (keep-alive, so
//! Caddy reuses its connections), a cap on connections and on requests working in the desk at once, and the
//! live price stream (`/data/stream`) on its connection's own thread.

use std::io::{self, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use chrono::NaiveDate;
use misc::desk_login::{cleared_cookie, cookie_token, session_cookie, session_cookie_on, LoginSL};
use misc::login_guard::{self, Answer, Attempt, LoginGuard, Place};
use parking_lot::{Condvar, Mutex};
use serde_json::{json, Map, Value};

use crate::assets::{not_modified, static_name, Assets, StaticSource};
use crate::http1::{self, BodyFraming, ReadHead, Request, Responder};
use crate::pyjson_io;
use crate::pystd::{date_fromisoformat, datetime_fromisoformat, py_int, urlparse, Query};
use dcore::{Dt, Settings};

/// Paths open without a login.
pub const OPEN_PATHS: [&str; 15] = [
    "/login", "/login.html", "/login.js", "/desk.js", "/style.css", "/auth/status", "/auth/login", "/auth/logout",
    // the logo and icons: the login page shows them, and a phone fetches the manifest without cookies
    "/logo.svg", "/favicon.svg", "/favicon.ico", "/apple-touch-icon.png", "/icon-192.png", "/icon-512.png", "/manifest.webmanifest",
];
pub const MAX_BODY_BYTES: usize = 1_000_000;
/// desk_merge.MAX_IMPORT_BYTES (the /data/import body limit).
pub const MAX_IMPORT_BYTES: usize = 20_000_000;
/// JSON answers larger than this go out gzipped when the browser accepts it.
pub const GZIP_MIN_BYTES: usize = 2048;
/// How often the server saves its session to disk when it changed.
pub const SESSION_SAVE_SECONDS: f64 = 15.0;
/// Endpoints that talk to a live broker (answered with an explanation by the offline phone build).
pub const BROKER_PATHS: [&str; 6] = ["/data/broker", "/data/groww", "/data/search", "/data/quote", "/data/watch", "/data/stream"];

// ---- the desk -----------------------------------------------------------------------------------------------

/// A Python exception out of a desk method, by the class the HTTP layer tells apart.
#[derive(Clone, Debug, PartialEq)]
pub enum DeskError {
    /// `TokenExpiredError`: 401 with `needs_token`.
    TokenExpired(String),
    /// `ValueError` or `BrokerConfigError` (and its subclasses, such as LiveOrdersDisabled): 400.
    BadRequest(String),
    /// Any other exception: 500 with "ClassName: message".
    Internal { kind: String, message: String },
    /// The payload held NaN or an infinity: Python returns it and then fails in `json.dumps(allow_nan=False)`.
    NonFinite(f64),
}

impl DeskError {
    pub fn internal(kind: &str, message: impl Into<String>) -> DeskError {
        DeskError::Internal { kind: kind.into(), message: message.into() }
    }
    pub fn bad(message: impl Into<String>) -> DeskError {
        DeskError::BadRequest(message.into())
    }
    /// "ClassName: message" as `f"{type(err).__name__}: {err}"`.
    pub fn with_kind(&self) -> String {
        match self {
            DeskError::TokenExpired(m) => format!("TokenExpiredError: {m}"),
            DeskError::BadRequest(m) => format!("ValueError: {m}"),
            DeskError::Internal { kind, message } => format!("{kind}: {message}"),
            DeskError::NonFinite(x) => format!("ValueError: {}", nonfinite_text(*x)),
        }
    }
}

impl std::fmt::Display for DeskError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DeskError::TokenExpired(m) | DeskError::BadRequest(m) => f.write_str(m),
            DeskError::Internal { message, .. } => f.write_str(message),
            DeskError::NonFinite(x) => f.write_str(&nonfinite_text(*x)),
        }
    }
}

impl std::error::Error for DeskError {}

/// `json.dumps(allow_nan=False)`'s complaint.
pub fn nonfinite_text(x: f64) -> String {
    let r = if x.is_nan() {
        "nan"
    } else if x > 0.0 {
        "inf"
    } else {
        "-inf"
    };
    format!("Out of range float values are not JSON compliant: {r}")
}

pub type DeskResult = Result<Value, DeskError>;

/// What the HTTP layer needs from the desk (Python's `DeskState`). Methods take the arguments
/// `handle_request` passes; each returns the JSON payload (a dict in Python).
pub trait Desk: Send + Sync + 'static {
    // -- GET routes
    fn broker_status(&self) -> DeskResult;
    fn groww_status(&self) -> DeskResult;
    fn simlab_state(&self, source_mode: Option<&str>) -> DeskResult;
    fn autorun_status(&self, since: Option<i64>) -> DeskResult;
    fn search(&self, q: &str, limit: i64) -> DeskResult;
    fn simlab_index_strip(&self) -> DeskResult;
    fn lookup_quote(&self, code: &str) -> DeskResult;
    /// `state.seed`
    fn seed(&self) -> i64;
    fn reset(&self, seed: i64) -> Result<(), DeskError>;
    fn advance(&self) -> Result<(), DeskError>;
    fn synthetic_view(&self) -> DeskResult;
    fn models_page(&self) -> DeskResult;
    fn track_record_page(&self) -> DeskResult;
    /// `state.cfg` (the router localizes `?at=` times with it).
    fn cfg(&self) -> &Settings;
    /// `stored_view(localize(datetime.fromisoformat(at), state.cfg))`: the router parses and localizes.
    fn stored_view(&self, at: Option<Dt>) -> DeskResult;
    fn notify_status(&self) -> DeskResult;
    fn captures(&self, day: Option<NaiveDate>) -> DeskResult;
    fn opening_runs(&self) -> DeskResult;
    fn chart_data(&self, days: i64, rule: Option<&str>) -> DeskResult;
    /// GET /data/instrument_chart: candles of any instrument (a stock, an index or an option) from the live
    /// broker's history, by its broker code or, for a Nifty option, by expiry, strike and type. A desk without
    /// that answers that it is not available.
    fn instrument_chart(&self, _query: &Query) -> DeskResult {
        Err(DeskError::bad("charts of other instruments are not available on this desk"))
    }
    /// GET /data/fno_stocks: every stock with running options (from the live broker's instrument list), for the
    /// stock option chain's picker. A desk without a broker answers an empty list with a hint.
    fn fno_stocks(&self) -> DeskResult {
        Err(DeskError::bad("stock option chains are not available on this desk"))
    }
    /// GET /data/stock_chain?symbol=RELIANCE&expiry=2026-12-29&mode=live|sim&spot=&iv=&strikes=: one F&O stock's
    /// option chain, live from the broker or simulated (Black-Scholes) around a spot price.
    fn stock_chain(&self, _query: &Query) -> DeskResult {
        Err(DeskError::bad("stock option chains are not available on this desk"))
    }
    /// GET /data/index_map?index=nifty: which stocks move the index, by weight, in points of it.
    fn index_map(&self, _query: &Query) -> DeskResult {
        Err(DeskError::bad("the index map is not available on this desk"))
    }
    /// GET /data/stock_chart?symbol=RELIANCE&range=1W (or code= and name=): a stock page's graph.
    fn stock_chart(&self, _query: &Query) -> DeskResult {
        Err(DeskError::bad("stock graphs are not available on this desk"))
    }
    /// GET /data/stock_picks?refresh=1: the stock options picker's scan of every F&O stock, an option trade for each
    /// pick, its size and room in the stock options book (simulator only).
    fn stock_picks(&self, _refresh: bool) -> DeskResult {
        Err(DeskError::bad("the stock picker is not available on this desk"))
    }
    /// POST /data/stock_picks: {"action": "trade", "symbol"} opens a pick in the simulator; {"action": "settings",
    /// ...} saves the picker's settings.
    fn stock_picks_action(&self, _req: &Value) -> DeskResult {
        Err(DeskError::bad("the stock picker is not available on this desk"))
    }
    /// GET /data/recorder and /data/recorder/<what>: what the recorders and the prediction log hold. `what` is empty
    /// (each job's last run), costs, flow, participants, cues, calendar, predictions or prediction_rows.
    fn recorder(&self, _what: &str, _query: &Query) -> DeskResult {
        Err(DeskError::bad("the recorders are not available on this desk"))
    }
    /// GET /data/models/<what>: list (a card a model), one?key= (its details), says (what they say now, in words) or
    /// here (this machine's part, which the main desk asks the other server for).
    fn model_cards(&self, _what: &str, _query: &Query) -> DeskResult {
        Err(DeskError::bad("the model cards are not available on this desk"))
    }
    /// GET /data/journal?days=30 (with book=stocks, the Stocks side's): closed trades with the gateway's advice, and what they add up to.
    fn journal(&self, _days: i64, _stocks: bool) -> DeskResult {
        Err(DeskError::bad("the trade journal is not available on this desk"))
    }
    /// GET /data/portfolio_risk: margin and greeks of every book on every desk, added up (`misc::portfolio_risk`),
    /// with the day rules and where each of this desk's books stands against them.
    fn portfolio_risk(&self) -> DeskResult {
        Err(DeskError::bad("the risk view across desks is not available on this desk"))
    }
    /// GET /data/master_manager: what the master trade manager would do with the open multi-day trades, and how the
    /// closed ones would have ended with its advice (`opening::master_watch`; it changes no trade).
    fn master_manager(&self) -> DeskResult {
        Err(DeskError::bad("the master manager is not available on this desk"))
    }
    /// POST /data/day_rules: save the day rules both desks follow ({"enabled", "daily_loss", "monthly_loss",
    /// "profit_stop", "gap_factor"}); answers the saved rules.
    fn day_rules_save(&self, _req: &Value) -> DeskResult {
        Err(DeskError::bad("day rules are not available on this desk"))
    }
    /// GET and POST /data/upkeep/...: the market calendar (`days`), the brokers' automatic login (`login`), what was
    /// missed while the desk had no prices (`gaps`, `gaps_here`) and the stops kept at Groww (`stops`). `body` is None for a GET.
    fn upkeep(&self, _what: &str, _body: Option<&Value>) -> DeskResult {
        Err(DeskError::bad("not available on this desk"))
    }
    fn algo_view(&self) -> DeskResult;
    /// GET /data/main_algo: the Main algo, one paper book over every index (`app::main_algo`).
    fn main_algo(&self) -> DeskResult {
        Err(DeskError::bad("the main algo is not available on this desk"))
    }
    /// POST /data/main_algo: {"action": "pause"} or {"action": "resume"} its new trades.
    fn main_algo_action(&self, _req: &Value) -> DeskResult {
        Err(DeskError::bad("the main algo is not available on this desk"))
    }
    /// GET /data/main_feed?c=&follow=: this index's signals and option prices, for the Main algo.
    fn main_feed(&self, _query: &Query) -> DeskResult {
        Err(DeskError::bad("the main algo is not available on this desk"))
    }
    /// GET /data/algo/report?sim=p5m: one profile book's full report (`sim` as given; the desk cuts it to 16
    /// characters, as DeskState.algo_report does).
    fn algo_report(&self, sim_id: &str) -> DeskResult;
    fn footprint_view(&self, query: &Query) -> DeskResult;
    fn health(&self) -> DeskResult;
    /// GET /api/widget-summary, which anyone may read: see `crate::widget` before adding to it.
    fn widget_status(&self) -> Result<crate::widget::WidgetStatus, DeskError> {
        Err(DeskError::bad("no widget status on this desk"))
    }
    /// `desk_merge.export_bundle(state, source)`
    fn export_bundle(&self, source: &str) -> DeskResult;
    fn trade_history(&self, limit: i64) -> DeskResult;
    fn coverage(&self, start: Option<NaiveDate>, end: Option<NaiveDate>) -> DeskResult;
    // -- POST routes (the parsed JSON body; any JSON value, as json.loads returns it)
    fn view(&self, req: &Value) -> DeskResult;
    fn configure_broker(&self, req: &Value) -> DeskResult;
    /// GET /data/groww?sync=1 passes {"action": "sync", "segment": ...}
    fn groww_action(&self, req: &Value) -> DeskResult;
    fn simlab_action(&self, req: &Value) -> DeskResult;
    fn autorun_action(&self, req: &Value) -> DeskResult;
    fn watch_action(&self, req: &Value) -> DeskResult;
    fn notify_action(&self, req: &Value) -> DeskResult;
    fn opening_action(&self, req: &Value) -> DeskResult;
    fn algo_action(&self, req: &Value) -> DeskResult;
    /// `desk_merge.import_bundle(state, req.get("bundle") or req, req.get("prefix") or "P-")`
    fn import_bundle(&self, bundle: &Value, prefix: &Value) -> DeskResult;
    fn history_action(&self, req: &Value, offline: bool) -> DeskResult;
    fn fill_demo(&self, days: i64) -> DeskResult;
    // -- the live stream
    fn stream_snapshot(&self) -> DeskResult;
    /// Wait on `state._tick_cond` for up to `timeout` (woken by new ticks and by `close`).
    fn wait_tick(&self, timeout: Duration);
    /// `state._closed`
    fn is_closed(&self) -> bool;
    // -- server state
    /// `state.dirty`: something changed since the session was last saved.
    fn is_dirty(&self) -> bool;
    fn set_dirty(&self, dirty: bool);
    /// `state.background`: the server's runner is beating.
    fn set_background(&self, on: bool);
    /// One beat (`background_tick`): the server's auto step, SimLab live-paper checks, ...
    fn background_tick(&self) -> Result<i64, DeskError>;
    /// `save_session(state, path, SERVER_SESSION_ATTRS)`
    fn save_session(&self, path: &Path) -> bool;
    /// `state.close()`
    fn close(&self);
    /// A notifier was given (`make_server(notifier=...)`): login lockouts are sent too.
    fn has_notifier(&self) -> bool;
    /// `state._notify(category, text, key=key, cooldown=cooldown)`
    fn notify(&self, category: &str, text: &str, key: Option<&str>, cooldown: Option<f64>);
    /// An alert of the guarded login: sent whatever categories are ticked.
    fn login_alert(&self, text: &str) {
        self.notify("login", text, None, Some(0.0));
    }
    // -- serve() start-up hooks
    /// The SQLite file, None for ":memory:".
    fn db_path(&self) -> Option<PathBuf>;
    /// `state.history_auto = ...`
    fn set_history_auto(&self, _on: bool) {}
    /// `trained.seed_daily_bars` and `seed_events_and_cues` on the desk's store: (days added, events, cue days).
    fn seed_trained(&self) -> Result<(i64, i64, i64), DeskError> {
        Ok((0, 0, 0))
    }
    fn start_track_replay(&self) {}
    /// `state.session_path = ...`
    fn set_session_path(&self, _path: Option<PathBuf>) {}
    /// `restore_session(state, path, SERVER_SESSION_ATTRS, check=session_works)`: true when carried on.
    fn restore_session(&self, _path: &Path, _check: &dyn Fn(&Self) -> Result<(), String>) -> bool {
        false
    }
    /// `state.simlab.state()` (raises when a restored session cannot drive SimLab).
    fn simlab_check(&self) -> Result<(), DeskError> {
        Ok(())
    }
    /// "market clock 2026-12-01 11:07, server auto step on" for the restart message.
    fn restore_summary(&self) -> String {
        String::new()
    }
}

/// What `handle_request` answers with.
#[derive(Clone, Debug, PartialEq)]
pub enum Payload {
    Json(Value),
    /// A payload holding this non-finite float (Python fails when it encodes the answer).
    NonFinite(f64),
}

impl Payload {
    pub fn json(&self) -> Option<&Value> {
        match self {
            Payload::Json(v) => Some(v),
            Payload::NonFinite(_) => None,
        }
    }
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `value.get(key)` on a parsed body: AttributeError when it is not a dict.
pub fn py_get<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, DeskError> {
    match v {
        Value::Object(m) => Ok(m.get(key)),
        other => Err(DeskError::internal("AttributeError", format!("'{}' object has no attribute 'get'", type_name(other)))),
    }
}

fn load_err(e: pyjson_io::LoadError) -> DeskError {
    if e.is_value_error() {
        DeskError::BadRequest(e.message)
    } else {
        DeskError::internal(e.kind, e.message)
    }
}

fn int_arg(text: &str) -> Result<i64, DeskError> {
    py_int(text).map_err(DeskError::BadRequest)
}

/// Route one request to the desk and return (status, JSON payload) — webui.handle_request.
pub fn handle_request<D: Desk + ?Sized>(state: &D, method: &str, raw_path: &str, body: &[u8], offline: bool) -> (u16, Payload) {
    match route(state, method, raw_path, body, offline) {
        Ok((status, v)) => (status, Payload::Json(v)),
        Err(DeskError::NonFinite(x)) => (200, Payload::NonFinite(x)),
        Err(DeskError::TokenExpired(m)) => (401, Payload::Json(json!({"error": m, "needs_token": true}))),
        Err(DeskError::BadRequest(m)) => (400, Payload::Json(json!({"error": m}))),
        Err(e @ DeskError::Internal { .. }) => {
            log::error!("desk request failed: {}", e.with_kind());
            (500, Payload::Json(json!({"error": e.with_kind()})))
        }
    }
}

/// The process's index, for the page's search and order window (one process, one underlying), and the indices
/// of the page's selector (`desks`: Nifty, Bank Nifty and any set with `--indices`).
pub fn underlying_info() -> Value {
    let u = dcore::underlyings::active();
    let desk = |d: &dcore::underlyings::Underlying| {
        json!({"key": d.key, "symbol": d.fo_symbol, "label": d.short_label(), "name": d.name, "lot": d.lot,
            "strike_step": d.strike_step, "exchange": d.exchange, "example": d.practice_spot,
            "tradingview": d.tradingview, "groww": d.groww_slug})
    };
    json!({
        "key": u.key,
        "symbol": u.fo_symbol,
        "name": u.name,
        "label": u.short_label(),
        "lot": u.lot,
        "strike_step": u.strike_step,
        "exchange": u.exchange,
        "algo_capital": dcore::underlyings::algo_capital(),
        "desks": dcore::underlyings::selector().into_iter().map(desk).collect::<Vec<_>>(),
        // no page of their own: the order box still needs their lot for an option found by search
        "search_only": dcore::underlyings::all().into_iter().filter(|u| dcore::underlyings::search_only(u.key)).map(desk).collect::<Vec<_>>(),
    })
}

fn route<D: Desk + ?Sized>(state: &D, method: &str, raw_path: &str, body: &[u8], offline: bool) -> Result<(u16, Value), DeskError> {
    let url = urlparse(raw_path).map_err(DeskError::BadRequest)?;
    let query = Query::parse(&url.query);
    let path = url.path.as_str();
    let read_json = || -> Result<Value, DeskError> {
        let limit = if path == "/data/import" { MAX_IMPORT_BYTES } else { MAX_BODY_BYTES };
        if body.len() > limit {
            return Err(DeskError::bad("request too large"));
        }
        pyjson_io::loads(if body.is_empty() { b"{}" } else { body }).map_err(load_err)
    };
    let first = |name: &str| query.first(name);
    if offline && BROKER_PATHS.contains(&path) {
        return Ok((
            501,
            json!({"error": "Live broker features are not available in the offline phone version (it has no server to hold broker access). Use the server version for live data."}),
        ));
    }
    if method == "GET" {
        match path {
            "/data/underlying" => return Ok((200, underlying_info())),
            "/data/broker" => return Ok((200, state.broker_status()?)),
            "/data/groww" => {
                if first("sync") == Some("1") {
                    let seg = first("segment").unwrap_or("FNO");
                    return Ok((200, state.groww_action(&json!({"action": "sync", "segment": seg}))?));
                }
                return Ok((200, state.groww_status()?));
            }
            "/data/simlab" if first("book") == Some("stocks") => {
                return Ok((200, state.simlab_action(&json!({"action": "state", "book": "stocks"}))?));
            }
            "/data/simlab" => return Ok((200, state.simlab_state(first("source_mode"))?)),
            "/data/autorun" => {
                let since = match first("since") {
                    None | Some("") => None,
                    Some(s) => Some(int_arg(s)?),
                };
                return Ok((200, state.autorun_status(since)?));
            }
            "/data/search" => {
                let q = first("q").unwrap_or("");
                let limit = match first("limit") {
                    Some(s) => int_arg(s)?,
                    None => 25,
                };
                return Ok((200, state.search(q, limit.clamp(1, 60))?));
            }
            "/data/indices" => {
                if first("for").unwrap_or("simlab") != "simlab" {
                    return Err(DeskError::bad("indices: for must be simlab (the market pages get them with /data/view)"));
                }
                return Ok((200, state.simlab_index_strip()?));
            }
            "/data/quote" => {
                let code = first("code").unwrap_or("");
                if code.is_empty() {
                    return Err(DeskError::bad("code query parameter is required"));
                }
                return Ok((200, state.lookup_quote(code)?));
            }
            "/data/synthetic" => {
                let seed_text = state.seed().to_string();
                if first("reset") == Some("1") || first("seed").is_some_and(|s| s != seed_text) {
                    let seed = match first("seed") {
                        Some(s) => int_arg(s)?,
                        None => state.seed(),
                    };
                    state.reset(seed)?;
                } else if first("advance") == Some("1") {
                    state.advance()?;
                }
                return Ok((200, state.synthetic_view()?));
            }
            "/data/models" => return Ok((200, state.models_page()?)),
            "/data/track_record" => return Ok((200, state.track_record_page()?)),
            "/data/stored" => {
                let at = match first("at") {
                    Some(a) => Some(datetime_fromisoformat(a).map_err(DeskError::BadRequest)?.localize(state.cfg())),
                    None => None,
                };
                return Ok((200, state.stored_view(at)?));
            }
            "/data/notify" => return Ok((200, state.notify_status()?)),
            "/data/captures" => {
                let day = match first("day") {
                    Some(d) => Some(date_fromisoformat(d).map_err(DeskError::BadRequest)?),
                    None => None,
                };
                let mut view = state.captures(day)?;
                if offline {
                    match view.as_object_mut() {
                        Some(m) => {
                            m.insert("can_fetch".into(), Value::Bool(false));
                        }
                        None => {
                            return Err(DeskError::internal(
                                "TypeError",
                                format!("'{}' object does not support item assignment", type_name(&view)),
                            ))
                        }
                    }
                }
                return Ok((200, view));
            }
            "/data/opening" => return Ok((200, state.opening_runs()?)),
            "/data/chart" => {
                let days = int_arg(first("days").unwrap_or("5"))?;
                let rule: String = first("rule").unwrap_or("").chars().take(64).collect();
                return Ok((200, state.chart_data(days, if rule.is_empty() { None } else { Some(&rule) })?));
            }
            "/data/instrument_chart" => return Ok((200, state.instrument_chart(&query)?)),
            "/data/fno_stocks" => return Ok((200, state.fno_stocks()?)),
            "/data/stock_chart" => return Ok((200, state.stock_chart(&query)?)),
            "/data/index_map" => return Ok((200, state.index_map(&query)?)),
            "/data/stock_chain" => return Ok((200, state.stock_chain(&query)?)),
            "/data/stock_picks" => {
                let refresh = matches!(first("refresh"), Some("1") | Some("true") | Some("yes"));
                return Ok((200, state.stock_picks(refresh)?));
            }
            "/data/algo" => return Ok((200, state.algo_view()?)),
            "/data/main_algo" => return Ok((200, state.main_algo()?)),
            "/data/main_feed" => return Ok((200, state.main_feed(&query)?)),
            "/data/recorder" => return Ok((200, state.recorder("", &query)?)),
            p if p.starts_with("/data/recorder/") => return Ok((200, state.recorder(&p["/data/recorder/".len()..], &query)?)),
            p if p.starts_with("/data/models/") => return Ok((200, state.model_cards(&p["/data/models/".len()..], &query)?)),
            "/data/portfolio_risk" => return Ok((200, state.portfolio_risk()?)),
            "/data/master_manager" => return Ok((200, state.master_manager()?)),
            p if p.starts_with("/data/upkeep/") => return Ok((200, state.upkeep(&p["/data/upkeep/".len()..], None)?)),
            "/data/journal" => {
                let days = int_arg(first("days").unwrap_or("30"))?;
                return Ok((200, state.journal(days, first("book") == Some("stocks"))?));
            }
            "/data/algo/report" => {
                return Ok((200, state.algo_report(first("sim").unwrap_or(""))?));
            }
            "/data/footprint" => return Ok((200, state.footprint_view(&query)?)),
            "/data/health" => return Ok((200, state.health()?)),
            "/data/export" => return Ok((200, state.export_bundle(first("source").unwrap_or("desk"))?)),
            "/data/trades" => {
                let limit = match first("limit") {
                    Some(s) => int_arg(s)?,
                    None => 200,
                };
                return Ok((200, state.trade_history(limit)?));
            }
            "/data/coverage" => {
                let start = match first("start") {
                    Some(s) => Some(date_fromisoformat(s).map_err(DeskError::BadRequest)?),
                    None => None,
                };
                let end = match first("end") {
                    Some(s) => Some(date_fromisoformat(s).map_err(DeskError::BadRequest)?),
                    None => None,
                };
                return Ok((200, state.coverage(start, end)?));
            }
            _ => {}
        }
    } else if method == "POST" {
        match path {
            "/data/view" => return Ok((200, state.view(&read_json()?)?)),
            "/data/broker" => return Ok((200, state.configure_broker(&read_json()?)?)),
            "/data/groww" => return Ok((200, state.groww_action(&read_json()?)?)),
            "/data/simlab" => return Ok((200, state.simlab_action(&read_json()?)?)),
            "/data/stock_picks" => return Ok((200, state.stock_picks_action(&read_json()?)?)),
            "/data/autorun" => return Ok((200, state.autorun_action(&read_json()?)?)),
            "/data/watch" => return Ok((200, state.watch_action(&read_json()?)?)),
            "/data/notify" => return Ok((200, state.notify_action(&read_json()?)?)),
            "/data/opening" => return Ok((200, state.opening_action(&read_json()?)?)),
            "/data/algo" => return Ok((200, state.algo_action(&read_json()?)?)),
            "/data/main_algo" => return Ok((200, state.main_algo_action(&read_json()?)?)),
            "/data/day_rules" => return Ok((200, state.day_rules_save(&read_json()?)?)),
            p if p.starts_with("/data/upkeep/") => return Ok((200, state.upkeep(&p["/data/upkeep/".len()..], Some(&read_json()?))?)),
            "/data/import" => {
                let req = read_json()?;
                let bundle = match py_get(&req, "bundle")? {
                    Some(b) if dcore::pyjson::truthy(b) => b,
                    _ => &req,
                };
                let default_prefix = Value::from("P-");
                let prefix = match py_get(&req, "prefix")? {
                    Some(p) if dcore::pyjson::truthy(p) => p,
                    _ => &default_prefix,
                };
                return Ok((200, state.import_bundle(bundle, prefix)?));
            }
            "/data/history" => return Ok((200, state.history_action(&read_json()?, offline)?)),
            "/data/fill-demo" => {
                let days = match first("days") {
                    Some(s) => int_arg(s)?,
                    None => 3,
                };
                return Ok((200, state.fill_demo(days.clamp(1, 20))?));
            }
            _ => {}
        }
    }
    Ok((404, json!({"error": "not found"})))
}

// ---- the request handler ------------------------------------------------------------------------------------

/// How the server runs (none of this exists in Python, which has no limits and no caching).
#[derive(Clone, Debug)]
pub struct ServerOptions {
    /// Where the page's files come from.
    pub static_source: StaticSource,
    /// Static files with ETag/Last-Modified, "Cache-Control: no-cache", 304 answers and gzip. False sends
    /// them exactly as Python does ("no-store", no validators, never compressed).
    pub static_caching: bool,
    /// Open connections at most (Caddy keeps a few; each open stream holds one).
    pub max_connections: usize,
    /// Requests working in the desk at once; more wait their turn (bounds memory on a small machine).
    pub max_active: usize,
    /// How long an idle keep-alive connection is kept. Longer than Caddy's own upstream keep-alive (2 min), so
    /// Caddy always drops an idle connection first and never sends a request on one this server is closing.
    pub idle_timeout: Duration,
    /// Read/write timeout inside a request.
    pub io_timeout: Duration,
    /// Extra headers on every answer (Caddy adds the security headers in front of the desk).
    pub extra_headers: Vec<(String, String)>,
    /// The index selector's engines this desk serves behind it (crate::hosted).
    pub hosted: Option<Arc<crate::hosted::HostedDesks>>,
    /// Set on an engine of the selector: every request must carry this secret in
    /// [`crate::hosted::INTERNAL_HEADER`], so only the desk in front of it is answered.
    pub internal_key: Option<String>,
    /// Answer GET /api/widget-summary to anyone, without a login (crate::widget). Off: the path is like any other.
    pub widget_summary: bool,
}

impl Default for ServerOptions {
    fn default() -> Self {
        ServerOptions {
            static_source: StaticSource::Embedded(crate::assets::default_static_dir()),
            static_caching: true,
            max_connections: 128,
            max_active: 4,
            idle_timeout: Duration::from_secs(150),
            io_timeout: Duration::from_secs(30),
            extra_headers: Vec::new(),
            hosted: None,
            internal_key: None,
            widget_summary: false,
        }
    }
}

/// Counts requests working in the desk.
struct Permits {
    used: Mutex<usize>,
    cv: Condvar,
    max: usize,
}

impl Permits {
    fn acquire(&self) -> PermitGuard<'_> {
        let mut used = self.used.lock();
        while *used >= self.max {
            self.cv.wait(&mut used);
        }
        *used += 1;
        PermitGuard(self)
    }
}

struct PermitGuard<'a>(&'a Permits);

impl Drop for PermitGuard<'_> {
    fn drop(&mut self) {
        *self.0.used.lock() -= 1;
        self.0.cv.notify_one();
    }
}

/// Byte buffers kept between answers (JSON text and its gzip), so a few hundred KB are not allocated and
/// faulted in on every view.
static BUFFERS: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());
const BUFFERS_KEEP: usize = 4;
const BUFFER_MAX_KEEP: usize = 2 << 20;

fn take_buf() -> Vec<u8> {
    BUFFERS.lock().pop().unwrap_or_default()
}

fn give_buf(mut b: Vec<u8>) {
    if b.capacity() > BUFFER_MAX_KEEP {
        return;
    }
    b.clear();
    let mut pool = BUFFERS.lock();
    if pool.len() < BUFFERS_KEEP {
        pool.push(b);
    }
}

/// Everything a connection thread needs (Python's handler class closure).
pub struct Shared<D: Desk> {
    pub desk: Arc<D>,
    pub sl: Option<Arc<LoginSL>>,
    pub assets: Assets,
    pub opts: ServerOptions,
    /// `server._stop_event`
    pub stop: AtomicBool,
    permits: Permits,
    conns: AtomicUsize,
    widget: crate::widget::Widget,
    guests: crate::guest::Shelf,
}

impl<D: Desk> Shared<D> {
    pub fn new(desk: Arc<D>, sl: Option<Arc<LoginSL>>, opts: ServerOptions) -> Shared<D> {
        Shared {
            desk,
            sl,
            assets: Assets::new(opts.static_source.clone()),
            permits: Permits { used: Mutex::new(0), cv: Condvar::new(), max: opts.max_active.max(1) },
            opts,
            stop: AtomicBool::new(false),
            conns: AtomicUsize::new(0),
            widget: Default::default(),
            guests: Default::default(),
        }
    }
}

/// A failure inside a handler, as the Python handler's except clauses see it.
enum HErr {
    /// The connection broke: nothing more is sent.
    Io(io::Error),
    /// A ValueError (or BrokerConfigError): POST answers 400 with the text, GET 500 with "ValueError: ...".
    Value(String),
    /// Any other exception, already "ClassName: message": 500.
    Other(String),
}

impl From<io::Error> for HErr {
    fn from(e: io::Error) -> Self {
        HErr::Io(e)
    }
}

fn desk_herr(e: DeskError) -> HErr {
    match e {
        DeskError::BadRequest(m) => HErr::Value(m),
        DeskError::NonFinite(x) => HErr::Value(nonfinite_text(x)),
        other => HErr::Other(other.with_kind()),
    }
}

/// One request on one connection.
struct Exchange<'a, D: Desk> {
    sh: &'a Shared<D>,
    reader: &'a mut BufReader<TcpStream>,
    out: Responder<'a>,
    req: &'a Request,
    client: Option<String>,
    /// the request body has been read (or there is none)
    body_done: bool,
    /// the connection is closed after this answer
    close: bool,
    /// this request is a guest's (set by `gate`)
    guest: bool,
}

const DRAIN_MAX: u64 = MAX_BODY_BYTES as u64;

impl<D: Desk> Exchange<'_, D> {
    fn accept_gzip(&self) -> bool {
        self.req.header("Accept-Encoding").unwrap_or("").to_lowercase().contains("gzip")
    }

    /// Decide before an answer goes out whether the connection stays open, and say so to the client.
    fn before_send(&mut self) {
        let body_ok = self.body_done
            || match self.req.body_framing() {
                BodyFraming::None | BodyFraming::Chunked => true,
                BodyFraming::Length(n) => n <= DRAIN_MAX,
                BodyFraming::Unknown => false,
            };
        if !body_ok || self.sh.stop.load(Ordering::Relaxed) {
            self.close = true;
        }
        self.out.announce_close = self.req.keep_alive && self.close;
    }

    fn send(&mut self, code: u16, headers: &[(&str, &str)], body: &[u8]) -> io::Result<()> {
        self.before_send();
        let reason = http1::status_text(code).0;
        if self.sh.opts.extra_headers.is_empty() {
            self.out.send(code, reason, headers, body)
        } else {
            let mut all: Vec<(&str, &str)> = headers.to_vec();
            all.extend(self.sh.opts.extra_headers.iter().map(|(n, v)| (n.as_str(), v.as_str())));
            self.out.send(code, reason, &all, body)
        }
    }

    /// `_json(payload, status, headers)`: JSON text, gzipped (level 5) past 2048 bytes for browsers that take it.
    fn json(&mut self, payload: &Value, status: u16, extra: &[(&str, &str)]) -> io::Result<()> {
        let mut text = take_buf();
        pyjson_io::dumps_into(payload, &mut text);
        let result = if text.len() > GZIP_MIN_BYTES && self.accept_gzip() {
            let mut gz = take_buf();
            crate::gz::gzip_into(&text, 5, crate::gz::now_mtime(), &mut gz);
            let len = gz.len().to_string();
            let mut headers: Vec<(&str, &str)> = vec![
                ("Content-Type", "application/json; charset=utf-8"),
                ("Content-Length", &len),
                ("Cache-Control", "no-store"),
            ];
            headers.extend_from_slice(extra);
            headers.push(("Content-Encoding", "gzip"));
            headers.push(("Vary", "Accept-Encoding"));
            let r = self.send(status, &headers, &gz);
            give_buf(gz);
            r
        } else {
            let len = text.len().to_string();
            let mut headers: Vec<(&str, &str)> =
                vec![("Content-Type", "application/json; charset=utf-8"), ("Content-Length", &len), ("Cache-Control", "no-store")];
            headers.extend_from_slice(extra);
            self.send(status, &headers, &text)
        };
        give_buf(text);
        result
    }

    fn error(&mut self, status: u16, message: &str) -> io::Result<()> {
        self.json(&json!({ "error": message }), status, &[])
    }

    /// `_respond`: the (status, payload) of handle_request; a non-finite payload fails like json.dumps.
    fn respond(&mut self, status: u16, payload: &Payload) -> Result<(), HErr> {
        match payload {
            Payload::Json(v) => Ok(self.json(v, status, &[])?),
            Payload::NonFinite(x) => Err(HErr::Value(nonfinite_text(*x))),
        }
    }

    // -- the public widget summary (crate::widget)

    fn is_widget(&self) -> bool {
        self.sh.opts.widget_summary
            && self.sh.opts.internal_key.is_none()
            && self.req.path.split(['?', '#']).next() == Some(crate::widget::PATH)
    }

    /// Any method on the widget's path. Every answer is one of these few, and none names the program or its state.
    fn widget_summary(&mut self) -> io::Result<()> {
        self.out.hide_version = true;
        self.close |= self.req.command != "GET";
        let now = Instant::now();
        let ip = crate::widget::client_ip(self.client.as_deref(), self.req);
        let (code, extra, body) = if let Some(wait) = self.sh.widget.over_limit(ip, now) {
            (429, Some(("Retry-After", wait.to_string())), br#"{"error":"too many requests"}"#.to_vec())
        } else if self.req.command != "GET" {
            (405, Some(("Allow", "GET".to_string())), br#"{"error":"method not allowed"}"#.to_vec())
        } else {
            match self.sh.widget.answer(now, || self.sh.desk.widget_status()) {
                Some(b) => (200, None, b),
                None => (503, None, br#"{"error":"unavailable"}"#.to_vec()),
            }
        };
        let len = body.len().to_string();
        let mut headers =
            vec![("Content-Type", "application/json"), ("Content-Length", len.as_str()), ("Cache-Control", "no-store"), ("X-Robots-Tag", "noindex")];
        if let Some((n, v)) = &extra {
            headers.push((n, v));
        }
        self.send(code, &headers, if self.req.command == "HEAD" { b"" } else { &body })
    }

    // -- login

    fn token(&self) -> Option<String> {
        cookie_token(self.req.header("Cookie"))
    }

    fn logged_in(&self) -> bool {
        self.who().is_some()
    }

    /// Who is logged in here: Some(true) for a guest, by its login or by the mark the desk in front of an engine puts on its
    /// requests. A mark anyone else sends is believed too, since it only takes away.
    fn who(&self) -> Option<bool> {
        let who = match &self.sh.sl {
            None => Some(false),
            Some(sl) => match &sl.guard {
                Some(g) => g.who_is(self.token().as_deref(), self.client_ip()),
                None => sl.valid(self.token().as_deref()).then_some(false),
            },
        };
        who.map(|guest| guest || self.req.header(crate::guest::HEADER).is_some())
    }

    fn client_ip(&self) -> Option<std::net::IpAddr> {
        crate::widget::client_ip(self.client.as_deref(), self.req)
    }

    fn guard(&self) -> Option<&'_ LoginGuard> {
        self.sh.sl.as_ref()?.guard.as_ref()
    }

    /// False once this page's login was ended from Settings: a price stream already open stops then too.
    fn stream_goes_on(&self) -> bool {
        self.guard().is_none() || self.logged_in()
    }

    fn redirect(&mut self, location: &str) -> io::Result<()> {
        self.send(303, &[("Location", location), ("Content-Length", "0"), ("Cache-Control", "no-store")], b"")
    }

    /// True when the request may go on; otherwise the answer (login page or 401) is sent.
    fn gate(&mut self, path: &str) -> io::Result<bool> {
        // looked up once: a guest whose login ends while this request is worked on stays a guest to the end of it
        let who = self.who();
        self.guest = who == Some(true);
        if path == "/login" || path == "/login.html" {
            if who.is_some() {
                self.redirect("/")?;
                return Ok(false);
            }
            return Ok(true);
        }
        if OPEN_PATHS.contains(&path) || who.is_some() {
            return Ok(true);
        }
        if path == "/" || path == "/index.html" {
            self.redirect("/login")?;
        } else {
            self.json(&json!({"error": "login needed", "login": true}), 401, &[])?;
        }
        Ok(false)
    }

    fn auth_status(&mut self) -> Result<(), HErr> {
        let body = match &self.sh.sl {
            None => json!({"login_required": false, "logged_in": true, "locked": false, "retry_after": 0}),
            Some(sl) => {
                let mut m = Map::new();
                m.insert("login_required".into(), Value::Bool(true));
                let token = self.token();
                let status = match &sl.guard {
                    Some(g) => g.status(token.as_deref(), login_guard::device_token(self.req.header("Cookie")).as_deref(), self.client_ip()),
                    None => sl.status(token.as_deref()),
                };
                if let Value::Object(st) = status {
                    m.extend(st);
                }
                Value::Object(m)
            }
        };
        let mut body = body;
        if self.guest {
            body["guest"] = json!(true);
        }
        Ok(self.json(&body, 200, &[])?)
    }

    fn auth_login(&mut self) -> Result<(), HErr> {
        let Some(sl) = self.sh.sl.clone() else {
            return Ok(self.json(&json!({"ok": true, "login_required": false}), 200, &[])?);
        };
        let body = self.read_json_body()?;
        let field = |name: &str| -> Result<String, HErr> {
            match py_get(&body, name).map_err(desk_herr)? {
                Some(v) => Ok(misc::util::py_str(v)),
                None => Ok(String::new()),
            }
        };
        let (username, password) = (field("username")?, field("password")?);
        if let Some(g) = &sl.guard {
            return self.guarded_login(&sl, g, &body, &username, &password);
        }
        let result = sl.attempt(&username, &password, self.client.as_deref());
        if result.ok {
            let cookie = session_cookie(result.token.as_deref().unwrap_or(""), sl.session_seconds());
            return Ok(self.json(&json!({"ok": true}), 200, &[("Set-Cookie", &cookie)])?);
        }
        if result.retry_after > 0.0 {
            let wait = dcore::num::py_round(result.retry_after, 1);
            let retry = ((result.retry_after + 0.999) as i64).to_string();
            return Ok(self.json(
                &json!({"error": result.message, "locked": true, "retry_after": wait}),
                429,
                &[("Retry-After", &retry)],
            )?);
        }
        Ok(self.json(&json!({"error": result.message, "locked": false, "attempts_left": result.attempts_left}), 401, &[])?)
    }

    /// The guarded login (`misc::login_guard`): the location, and the code when codes are on, come with the password.
    fn guarded_login(&mut self, sl: &LoginSL, g: &LoginGuard, body: &Value, username: &str, password: &str) -> Result<(), HErr> {
        let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        let at = &body["location"];
        let missing = text(at, "error");
        let place = match (at["lat"].as_f64(), at["lon"].as_f64(), at["accuracy"].as_f64()) {
            (Some(lat), Some(lon), Some(accuracy)) if lat.abs() <= 90.0 && lon.abs() <= 180.0 && accuracy >= 0.0 => Place::Fix { lat, lon, accuracy },
            _ if at.is_null() => Place::NotSent,
            _ => Place::Missing(missing.as_deref().unwrap_or("not readable")),
        };
        let https = self.req.header("X-Forwarded-Proto").is_some_and(|p| p.eq_ignore_ascii_case("https"));
        let device_token = login_guard::device_token(self.req.header("Cookie"));
        let (code, screen, time_zone) = (text(body, "code"), text(body, "screen"), text(body, "time_zone"));
        let answer = g.login(&sl.login, sl.rules.session_hours, &Attempt {
            username,
            password,
            code: code.as_deref().unwrap_or(""),
            remember: body["remember"].as_bool().unwrap_or(false),
            ip: self.client_ip(),
            user_agent: self.req.header("User-Agent").unwrap_or(""),
            device_token: device_token.as_deref(),
            place,
            screen: screen.as_deref(),
            time_zone: time_zone.as_deref(),
            touch: body["touch"].as_bool().unwrap_or(false),
        });
        let (status, answer) = match answer {
            Answer::In { token, device_token } => {
                let session = session_cookie_on(&token, sl.session_seconds(), https);
                let device = login_guard::device_cookie(&device_token, https);
                return Ok(self.json(&json!({"ok": true}), 200, &[("Set-Cookie", &session), ("Set-Cookie", &device)])?);
            }
            Answer::Guest { token } => {
                let session = session_cookie_on(&token, sl.session_seconds(), https);
                return Ok(self.json(&json!({"ok": true}), 200, &[("Set-Cookie", &session)])?);
            }
            Answer::Blocked { wait } => {
                let retry = ((wait + 0.999) as i64).to_string();
                let body = json!({"error": format!("blocked; try again in {}", misc::desk_login::say(wait)), "locked": true, "retry_after": dcore::num::py_round(wait, 1)});
                return Ok(self.json(&body, 429, &[("Retry-After", &retry)])?);
            }
            Answer::GuestOff => (403, json!({"error": "This guest login is switched off."})),
            Answer::NeedLocation => (428, json!({"error": "this desk needs your location", "need_location": true})),
            Answer::NoLocation => (403, json!({"error": "this desk opens only with your location", "no_location": true})),
            Answer::NeedCode => (401, json!({"error": "enter the code from your authenticator app", "need_code": true})),
            Answer::WrongCode { left } => (401, json!({"error": "wrong code", "need_code": true, "attempts_left": left})),
            Answer::Wrong { left } => (401, json!({"error": "wrong username or password", "locked": false, "attempts_left": left})),
        };
        Ok(self.json(&answer, status, &[])?)
    }

    /// GET /auth/logins (the history and who is logged in) and POST /auth/logins (log out, unblock, the codes).
    fn auth_logins(&mut self, query: Option<&Query>) -> Result<(), HErr> {
        let sh = self.sh;
        let Some((sl, g)) = sh.sl.as_ref().and_then(|sl| Some((sl, sl.guard.as_ref()?))) else {
            return Ok(self.error(404, "not found")?);
        };
        let token = self.token();
        if let Some(q) = query {
            let limit = q.first("limit").and_then(|v| v.parse().ok()).unwrap_or(20usize).clamp(1, 200);
            let mut v = g.view(&sl.login, token.as_deref(), q.first("before").and_then(|v| v.parse().ok()), q.first("only"), limit);
            v["telegram"] = match sh.desk.notify_status() {
                Ok(s) => json!({"on": s["configured"], "last_error": s["last_error"]}),
                Err(_) => json!({"on": false}),
            };
            return Ok(self.json(&v, 200, &[])?);
        }
        let body = self.read_json_body()?;
        match g.action(&sl.login, token.as_deref(), &body) {
            Ok(v) => Ok(self.json(&v, 200, &[])?),
            Err(m) => Ok(self.error(400, &m)?),
        }
    }

    fn auth_logout(&mut self) -> Result<(), HErr> {
        self.read_json_body()?; // read what was sent: closing with unread bytes resets the connection
        if let Some(sl) = &self.sh.sl {
            sl.logout(self.token().as_deref());
        }
        let cookie = cleared_cookie();
        Ok(self.json(&json!({"ok": true}), 200, &[("Set-Cookie", &cookie)])?)
    }

    /// `int(self.headers.get("Content-Length") or 0)`
    fn content_length(&self) -> Result<i64, HErr> {
        match self.req.header("Content-Length") {
            None | Some("") => Ok(0),
            Some(v) => py_int(v).map_err(HErr::Value),
        }
    }

    /// `self.rfile.read(length)` (a chunked body is read whole, up to the limit).
    fn read_body(&mut self, length: i64, limit: usize) -> Result<Vec<u8>, HErr> {
        if self.req.body_framing() == BodyFraming::Chunked {
            let body = http1::read_chunked(self.reader, limit)?;
            self.body_done = true;
            return match body {
                Some(b) => Ok(b),
                None => {
                    self.close = true;
                    Err(HErr::Value("request too large".into()))
                }
            };
        }
        if length <= 0 {
            if length < 0 {
                self.close = true; // Python would read to the end of the stream
            }
            return Ok(Vec::new());
        }
        let body = http1::read_body(self.reader, length as usize)?;
        self.body_done = true;
        Ok(body)
    }

    fn read_json_body(&mut self) -> Result<Value, HErr> {
        let length = self.content_length()?;
        if length > MAX_BODY_BYTES as i64 {
            return Err(HErr::Value("request too large".into()));
        }
        let body = self.read_body(length, MAX_BODY_BYTES)?;
        pyjson_io::loads(if body.is_empty() { b"{}" } else { &body }).map_err(|e| desk_herr(load_err(e)))
    }

    // -- static files

    fn static_file(&mut self, path: &str) -> Result<bool, HErr> {
        let Some(name) = static_name(path) else { return Ok(false) };
        let asset = self.sh.assets.get(name).map_err(HErr::Other)?;
        if self.guest && name == "index.html" {
            // the page says from its first line that a guest is looking (ui_static/guest.js). Kept by no browser: the owner
            // may log in on it next
            let page = String::from_utf8_lossy(&asset.bytes).replacen("<html ", "<html data-guest ", 1).into_bytes();
            let mut zipped = Vec::new();
            let gzip = self.accept_gzip();
            if gzip {
                crate::gz::gzip_into(&page, 5, crate::gz::now_mtime(), &mut zipped);
            }
            let body = if gzip { &zipped } else { &page };
            let len = body.len().to_string();
            let mut headers = vec![("Content-Type", asset.content_type), ("Content-Length", len.as_str()), ("Cache-Control", "no-store"), ("Vary", "Accept-Encoding")];
            if gzip {
                headers.push(("Content-Encoding", "gzip"));
            }
            self.send(200, &headers, body)?;
            return Ok(true);
        }
        if !self.sh.opts.static_caching {
            let len = asset.bytes.len().to_string();
            self.send(200, &[("Content-Type", asset.content_type), ("Content-Length", &len), ("Cache-Control", "no-store")], &asset.bytes)?;
            return Ok(true);
        }
        let last_modified = http1::http_date(asset.mtime);
        let gzip = self.accept_gzip();
        let etag = if gzip { asset.etag_gz.as_str() } else { asset.etag.as_str() };
        if not_modified(self.req.header("If-None-Match"), self.req.header("If-Modified-Since"), &asset) {
            self.send(
                304,
                &[("Cache-Control", "no-cache"), ("ETag", etag), ("Last-Modified", &last_modified), ("Vary", "Accept-Encoding")],
                b"",
            )?;
            return Ok(true);
        }
        let body: &[u8] = if gzip { &asset.gz } else { &asset.bytes };
        let len = body.len().to_string();
        let mut headers: Vec<(&str, &str)> = vec![
            ("Content-Type", asset.content_type),
            ("Content-Length", &len),
            ("Cache-Control", "no-cache"),
            ("ETag", etag),
            ("Last-Modified", &last_modified),
        ];
        if gzip {
            headers.push(("Content-Encoding", "gzip"));
        }
        headers.push(("Vary", "Accept-Encoding"));
        self.send(200, &headers, body)?;
        Ok(true)
    }

    // -- the selector's other indices (crate::hosted)

    /// An engine of the selector answers only the desk in front of it.
    fn internal_ok(&mut self) -> io::Result<bool> {
        let Some(key) = self.sh.opts.internal_key.as_deref() else { return Ok(true) };
        if self.req.header(crate::hosted::INTERNAL_HEADER).is_some_and(|v| crate::hosted::same_secret(v, key)) {
            return Ok(true);
        }
        self.close = true;
        self.json(&json!({"error": "this index's desk is reached through the main desk"}), 403, &[])?;
        Ok(false)
    }

    /// The engine a /data request goes to, when the page's index is one this desk serves behind it.
    fn hosted_target(&self, path: &str) -> Option<crate::hosted::HostedIndex> {
        let hosted = self.sh.opts.hosted.as_ref()?;
        if !path.starts_with("/data/") || crate::hosted::stays_here(&self.req.path) || crate::hosted::asks_groww(&self.req.command, &self.req.path) {
            return None;
        }
        let key = crate::hosted::desk_index(self.req.header("Cookie"))?;
        if key == dcore::underlyings::active().key {
            return None;
        }
        hosted.get(&key).cloned()
    }

    fn engine_down(&mut self, h: &crate::hosted::HostedIndex, e: &io::Error) -> Result<(), HErr> {
        log::info!("desk: the {} engine did not answer: {e}", h.label);
        let msg = if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) {
            format!("The {} desk is slow to answer right now; asking again.", h.label)
        } else {
            format!("The {} desk is starting or restarting. Try again in a few seconds.", h.label)
        };
        Ok(self.json(&json!({"error": msg, "starting": true, "index": h.key}), 503, &[("Retry-After", "3")])?)
    }

    /// Forwards the request to the engine and sends its answer back on this connection.
    fn proxy(&mut self, h: &crate::hosted::HostedIndex, method: &str, body: &[u8]) -> Result<(), HErr> {
        let key = self.sh.opts.hosted.as_ref().map(|d| d.internal_key.clone()).unwrap_or_default();
        let up = match crate::hosted::fetch(&h.host, h.port, method, &self.req.path, &self.req.headers, body, &key) {
            Ok(u) => u,
            Err(e) => return self.engine_down(h, &e),
        };
        let len = up.body.len().to_string();
        let mut headers: Vec<(&str, &str)> = up.headers.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
        headers.push(("Content-Length", &len));
        Ok(self.send(up.status, &headers, &up.body)?)
    }

    /// The live price stream of an engine, copied through as it comes.
    fn proxy_stream(&mut self, h: &crate::hosted::HostedIndex) -> Result<(), HErr> {
        let key = self.sh.opts.hosted.as_ref().map(|d| d.internal_key.clone()).unwrap_or_default();
        // the engine sends at least a heartbeat every 5 s
        let guest = self.guest;
        let mut asked = self.req.headers.clone();
        if guest {
            asked.push((crate::guest::HEADER.into(), "1".into()));
        }
        let up = match crate::hosted::open(&h.host, h.port, "GET", if guest { "/data/stream" } else { &self.req.path }, &asked, b"", &key, Duration::from_secs(30)) {
            Ok(s) => s,
            Err(e) => return self.engine_down(h, &e),
        };
        let mut r = BufReader::new(up);
        let (status, headers) = match crate::hosted::read_head(&mut r) {
            Ok(x) => x,
            Err(e) => return self.engine_down(h, &e),
        };
        if guest && !headers.iter().any(|(n, _)| n.eq_ignore_ascii_case(crate::guest::HEADER)) {
            return self.engine_down(h, &io::Error::new(io::ErrorKind::InvalidData, "the engine is an older program"));
        }
        self.close = true;
        let mut hs: Vec<(&str, &str)> = headers
            .iter()
            .filter(|(n, _)| !matches!(n.to_ascii_lowercase().as_str(), "connection" | "date" | "server" | "transfer-encoding"))
            .map(|(n, v)| (n.as_str(), v.as_str()))
            .collect();
        hs.push(("Connection", "keep-alive"));
        self.send(status, &hs, b"")?;
        // a guest's login is looked at every half second, not only when something comes: switched off, the stream ends
        if guest {
            let _ = r.get_ref().set_read_timeout(Some(Duration::from_millis(500)));
        }
        let mut buf = [0u8; 8192];
        let mut heard = Instant::now();
        while !self.sh.stop.load(Ordering::Relaxed) && self.stream_goes_on() {
            let n = match std::io::Read::read(&mut r, &mut buf) {
                Err(e) if guest && matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) && heard.elapsed() < Duration::from_secs(30) => continue,
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            heard = Instant::now();
            if self.out.stream.write_all(&buf[..n]).and_then(|_| self.out.stream.flush()).is_err() {
                break;
            }
        }
        Ok(())
    }

    // -- the guest (crate::guest)

    fn guest_get(&mut self, path: &str, query: &str) -> Result<(), HErr> {
        if path == "/data/stream" {
            return self.guest_stream();
        }
        match crate::guest::read(path, query) {
            Some(target) => self.guest_answer("GET", &target, b""),
            None => Ok(self.json(&crate::guest::refusal(), 403, &[])?),
        }
    }

    fn guest_post(&mut self, path: &str, query: &str) -> Result<(), HErr> {
        let length = self.content_length()?;
        if length > crate::guest::MAX_BODY as i64 {
            self.close = true;
            return Ok(self.json(&crate::guest::refusal(), 403, &[])?);
        }
        let body = self.read_body(length, crate::guest::MAX_BODY)?;
        let body = pyjson_io::loads(if body.is_empty() { b"{}" } else { &body }).unwrap_or(Value::Null);
        match crate::guest::post(path, query, &body) {
            Some(b) => self.guest_answer("POST", path, b.to_string().as_bytes()),
            None => Ok(self.json(&crate::guest::refusal(), 403, &[])?),
        }
    }

    /// Where a guest's request goes: the engine of the index picked, or nowhere else.
    fn guest_target(&self, target: &str) -> Option<crate::hosted::HostedIndex> {
        let hosted = self.sh.opts.hosted.as_ref()?;
        if crate::hosted::stays_here(target) || crate::hosted::asks_groww("GET", target) {
            return None;
        }
        let key = crate::hosted::desk_index(self.req.header("Cookie")).filter(|k| *k != dcore::underlyings::active().key)?;
        hosted.get(&key).cloned()
    }

    fn guest_send(&mut self, a: &crate::guest::Answer) -> Result<(), HErr> {
        let len = a.body.len().to_string();
        let mut headers = vec![("Content-Type", "application/json; charset=utf-8"), ("Content-Length", &len), ("Cache-Control", "no-store"), (crate::guest::HEADER, "1")];
        if a.gzip {
            headers.extend([("Content-Encoding", "gzip"), ("Vary", "Accept-Encoding")]);
        }
        Ok(self.send(a.status, &headers, &a.body)?)
    }

    /// A guest's answer: the one another guest just got, or a new one, or the last good one when a new one can't be had.
    /// `target` and `body` are what `crate::guest` made of the request.
    fn guest_answer(&mut self, method: &str, target: &str, body: &[u8]) -> Result<(), HErr> {
        let engine = self.guest_target(target);
        let sh = self.sh;
        let gzip = self.accept_gzip();
        let key = format!("{} {gzip} {method} {target} {}", engine.as_ref().map_or("", |h| h.key.as_str()), String::from_utf8_lossy(body));
        // an engine has the desk in front of it, which keeps the answers
        let age = if sh.opts.internal_key.is_some() { Duration::ZERO } else { crate::guest::fresh(target) };
        if let Some(a) = sh.guests.get(&key, age) {
            return self.guest_send(&a);
        }
        let turn = sh.guests.turn[usize::from(engine.is_some())].try_lock_for(crate::guest::TURN);
        if let Some(a) = sh.guests.get(&key, age).or_else(|| if turn.is_none() { sh.guests.last(&key) } else { None }) {
            return self.guest_send(&a);
        }
        if turn.is_none() {
            return Ok(self.json(&json!({"error": "Many guests are looking right now. This page asks again by itself.", "starting": true}), 503, &[("Retry-After", "5")])?);
        }
        let made = match &engine {
            Some(h) => {
                let secret = sh.opts.hosted.as_ref().map(|d| d.internal_key.clone()).unwrap_or_default();
                let mut headers = self.req.headers.clone();
                headers.push((crate::guest::HEADER.into(), "1".into()));
                match crate::hosted::fetch(&h.host, h.port, method, target, &headers, body, &secret) {
                    // an engine that doesn't know guests yet would say too much
                    Ok(up) if up.headers.iter().any(|(n, _)| n.eq_ignore_ascii_case(crate::guest::HEADER)) || up.status == 403 => crate::guest::Answer {
                        status: up.status,
                        gzip: up.headers.iter().any(|(n, v)| n.eq_ignore_ascii_case("content-encoding") && v.contains("gzip")),
                        body: Arc::new(up.body),
                    },
                    got => {
                        drop(turn);
                        if let Some(a) = sh.guests.last(&key) {
                            return self.guest_send(&a);
                        }
                        let e = got.err().unwrap_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the engine is an older program"));
                        return self.engine_down(h, &e);
                    }
                }
            }
            None => {
                let (status, payload) = {
                    let _guest = dcore::guest::serve();
                    let _permit = sh.permits.acquire();
                    handle_request(&*sh.desk, method, target, body, false)
                };
                let mut v = match payload {
                    Payload::Json(v) => v,
                    Payload::NonFinite(x) => return Err(HErr::Value(nonfinite_text(x))),
                };
                crate::guest::scrub(&mut v);
                let mut text = take_buf();
                pyjson_io::dumps_into(&v, &mut text);
                let zip = gzip && text.len() > GZIP_MIN_BYTES;
                let mut out = Vec::new();
                if zip {
                    crate::gz::gzip_into(&text, 5, crate::gz::now_mtime(), &mut out);
                } else {
                    out.extend_from_slice(&text);
                }
                give_buf(text);
                out.shrink_to_fit();
                crate::guest::Answer { status, gzip: zip, body: Arc::new(out) }
            }
        };
        drop(turn);
        if made.status == 200 {
            if sh.opts.internal_key.is_none() {
                sh.guests.put(key, made.clone());
            }
        } else if let Some(a) = sh.guests.last(&key) {
            return self.guest_send(&a);
        }
        self.guest_send(&made)
    }

    /// The live prices for a guest: every few seconds, one message for all of them.
    fn guest_stream(&mut self) -> Result<(), HErr> {
        let sh = self.sh;
        struct Seat<'a>(&'a AtomicUsize);
        impl Drop for Seat<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let before = sh.guests.streams.fetch_add(1, Ordering::SeqCst);
        let _seat = Seat(&sh.guests.streams);
        if before >= crate::guest::STREAMS {
            return Ok(self.json(&json!({"error": "Many guests are looking right now."}), 503, &[("Retry-After", "30")])?);
        }
        if let Some(h) = self.guest_target("/data/stream") {
            return self.proxy_stream(&h);
        }
        self.close = true;
        self.send(200, &[("Content-Type", "text/event-stream; charset=utf-8"), ("Cache-Control", "no-cache"), ("Connection", "keep-alive"), (crate::guest::HEADER, "1")], b"")?;
        let every = Duration::from_secs(crate::guest::STREAM_EVERY);
        while !sh.desk.is_closed() && !sh.stop.load(Ordering::Relaxed) && self.stream_goes_on() {
            let msg = {
                let mut kept = sh.guests.message.lock();
                match &*kept {
                    Some((at, m)) if at.elapsed() < every - Duration::from_millis(200) => m.clone(),
                    _ => {
                        let mut snap = {
                            let _guest = dcore::guest::serve();
                            sh.desk.stream_snapshot().map_err(desk_herr)?
                        };
                        crate::guest::scrub(&mut snap);
                        let mut m = b"event: ticks\ndata: ".to_vec();
                        pyjson_io::dumps_into(&snap, &mut m);
                        m.extend_from_slice(b"\n\n");
                        let m = Arc::new(m);
                        *kept = Some((Instant::now(), m.clone()));
                        m
                    }
                }
            };
            if self.out.stream.write_all(&msg).and_then(|_| self.out.stream.flush()).is_err() {
                return Ok(());
            }
            // the login may be switched off meanwhile: looked at every half second
            for _ in 0..every.as_millis() / 500 {
                std::thread::sleep(Duration::from_millis(500));
                if sh.stop.load(Ordering::Relaxed) || !self.stream_goes_on() {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    // -- the live stream

    fn sse(&mut self) -> Result<(), HErr> {
        self.close = true;
        self.send(
            200,
            &[("Content-Type", "text/event-stream; charset=utf-8"), ("Cache-Control", "no-cache"), ("Connection", "keep-alive")],
            b"",
        )?;
        let desk = &self.sh.desk;
        let mut last_seq = Value::from(-1);
        let mut last_heartbeat = Instant::now();
        let mut msg: Vec<u8> = Vec::new();
        while !desk.is_closed() && !self.sh.stop.load(Ordering::Relaxed) && self.stream_goes_on() {
            let snap = desk.stream_snapshot().map_err(desk_herr)?;
            let now = Instant::now();
            let seq = match snap.get("seq") {
                Some(s) => s.clone(),
                None => return Err(HErr::Other("KeyError: 'seq'".into())),
            };
            let changed = seq != last_seq;
            if changed || now.duration_since(last_heartbeat) >= Duration::from_secs(5) {
                if changed {
                    last_seq = seq;
                }
                msg.clear();
                msg.extend_from_slice(b"event: ticks\ndata: ");
                pyjson_io::dumps_into(&snap, &mut msg);
                msg.extend_from_slice(b"\n\n");
                if self.out.stream.write_all(&msg).and_then(|_| self.out.stream.flush()).is_err() {
                    return Ok(());
                }
                last_heartbeat = now;
            }
            desk.wait_tick(Duration::from_millis(750));
        }
        Ok(())
    }

    // -- methods

    fn do_get(&mut self) {
        let Ok(url) = urlparse(&self.req.path) else {
            self.close = true; // Python's handler raises before answering
            return;
        };
        let path = url.path.as_str();
        let result = (|| -> Result<(), HErr> {
            if !self.internal_ok()? || !self.gate(path)? {
                return Ok(());
            }
            if path == "/auth/status" {
                return self.auth_status();
            }
            if self.guest {
                return if self.static_file(path)? { Ok(()) } else { self.guest_get(path, &url.query) };
            }
            if path == "/auth/logins" {
                return self.auth_logins(Some(&Query::parse(&url.query)));
            }
            if self.static_file(path)? {
                return Ok(());
            }
            if let Some(h) = self.hosted_target(path) {
                return if path == "/data/stream" { self.proxy_stream(&h) } else { self.proxy(&h, "GET", b"") };
            }
            if path == "/data/stream" {
                return self.sse();
            }
            let sh = self.sh;
            let _permit = sh.permits.acquire();
            let (status, payload) = handle_request(&*sh.desk, "GET", &self.req.path, b"", false);
            if path.starts_with("/data/synthetic") || path.starts_with("/data/simlab") {
                sh.desk.set_dirty(true); // these can move the market or trigger levels
            }
            self.respond(status, &payload)
        })();
        match result {
            Ok(()) => {}
            Err(HErr::Io(e)) => {
                log::debug!("desk: the page closed the connection before the answer (GET {path}): {e}");
                self.close = true;
            }
            Err(HErr::Value(m)) => self.fail(500, &format!("ValueError: {m}")),
            Err(HErr::Other(m)) => self.fail(500, &m),
        }
    }

    fn do_post(&mut self) {
        let Ok(url) = urlparse(&self.req.path) else {
            self.close = true;
            return;
        };
        let path = url.path.as_str();
        let result = (|| -> Result<(), HErr> {
            if !self.internal_ok()? || !self.gate(path)? {
                return Ok(());
            }
            if path == "/auth/login" {
                return self.auth_login();
            }
            if path == "/auth/logout" {
                return self.auth_logout();
            }
            if self.guest {
                return self.guest_post(path, &url.query);
            }
            if path == "/auth/logins" {
                return self.auth_logins(None);
            }
            let length = self.content_length()?;
            let limit = if path == "/data/import" { MAX_IMPORT_BYTES } else { MAX_BODY_BYTES };
            if length > limit as i64 {
                return Ok(self.error(400, "request too large")?);
            }
            let body = self.read_body(length, limit)?;
            if let Some(h) = self.hosted_target(path) {
                // the page shows this desk's Groww connection on every index, but no order and no token goes from there
                if path == crate::hosted::GROWW_PATH {
                    return Ok(self.error(400, crate::hosted::GROWW_ELSEWHERE)?);
                }
                return self.proxy(&h, "POST", &body);
            }
            let sh = self.sh;
            let _permit = sh.permits.acquire();
            let (status, payload) = handle_request(&*sh.desk, "POST", &self.req.path, &body, false);
            drop(body);
            sh.desk.set_dirty(true);
            self.respond(status, &payload)
        })();
        match result {
            Ok(()) => {}
            Err(HErr::Io(e)) => {
                log::debug!("desk: the page closed the connection before the answer (POST {path}): {e}");
                self.close = true;
            }
            Err(HErr::Value(m)) => self.fail(400, &m),
            Err(HErr::Other(m)) => self.fail(500, &m),
        }
    }

    fn fail(&mut self, status: u16, message: &str) {
        if status >= 500 {
            log::error!("desk request failed: {message}");
        }
        if self.error(status, message).is_err() {
            self.close = true;
        }
    }

    /// Read whatever body the handler left unread, so the next request starts in the right place.
    fn finish(&mut self) {
        if self.close || self.body_done {
            return;
        }
        let ok = match self.req.body_framing() {
            BodyFraming::None => true,
            BodyFraming::Length(n) if n <= DRAIN_MAX => http1::discard(self.reader, n).is_ok(),
            BodyFraming::Chunked => matches!(http1::read_chunked(self.reader, MAX_BODY_BYTES), Ok(Some(_))),
            _ => false,
        };
        if !ok {
            self.close = true;
        }
    }
}

/// Serve one connection: requests one after another while the client keeps it open.
pub fn serve_connection<D: Desk>(sh: &Shared<D>, stream: TcpStream) {
    let client = stream.peer_addr().ok().map(|a| a.ip().to_string());
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(sh.opts.io_timeout));
    let Ok(mut write) = stream.try_clone() else { return };
    let mut reader = BufReader::with_capacity(8192, stream);
    let mut line = Vec::with_capacity(256);
    let mut head = Vec::with_capacity(512);
    loop {
        let _ = reader.get_ref().set_read_timeout(Some(sh.opts.idle_timeout));
        let read = match http1::read_head(&mut reader, &mut line) {
            Ok(r) => r,
            Err(_) => return,
        };
        let _ = reader.get_ref().set_read_timeout(Some(sh.opts.io_timeout));
        match read {
            ReadHead::Nothing => return,
            ReadHead::Error(e) => {
                let mut out = Responder { hide_version: false, stream: &mut write, bare: false, announce_close: false, head, last_code: 0, requestline: "" };
                let _ = out.send_error(e.code, Some(&e.message), e.explain.as_deref(), false);
                return;
            }
            ReadHead::Request(req) => {
                if req.keep_alive && req.header("Expect").is_some_and(|v| v.eq_ignore_ascii_case("100-continue")) {
                    let _ = write.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
                }
                let out =
                    Responder { hide_version: false, stream: &mut write, bare: req.is_http09(), announce_close: false, head, last_code: 0, requestline: &req.requestline };
                let mut ex = Exchange {
                    sh,
                    reader: &mut reader,
                    out,
                    req: &req,
                    client: client.clone(),
                    body_done: false,
                    close: !req.keep_alive,
                    guest: false,
                };
                match req.command.as_str() {
                    _ if ex.is_widget() => {
                        if ex.widget_summary().is_err() {
                            ex.close = true;
                        }
                    }
                    "GET" => ex.do_get(),
                    "POST" => ex.do_post(),
                    other => {
                        let msg = format!("Unsupported method ({})", crate::pystd::py_repr_str(other));
                        let _ = ex.out.send_error(501, Some(&msg), None, other == "HEAD");
                        ex.close = true;
                    }
                }
                ex.finish();
                let close = ex.close;
                head = std::mem::take(&mut ex.out.head);
                if close || sh.stop.load(Ordering::Relaxed) {
                    return;
                }
            }
        }
    }
}

// ---- background runner ----------------------------------------------------------------------------------------

/// Keeps the desk working while no page is open, and keeps it saved: once a beat it calls
/// `background_tick`, and when something changed it saves the session at most every SESSION_SAVE_SECONDS.
pub struct BackgroundRunner<D: Desk> {
    desk: Arc<D>,
    pub session_path: Option<PathBuf>,
    pub beat: Duration,
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Mutex<Option<JoinHandle<()>>>,
    last_save: Arc<Mutex<Instant>>,
}

fn runner_save<D: Desk>(desk: &D, path: Option<&Path>, last_save: &Mutex<Instant>) -> bool {
    let Some(path) = path else { return false };
    desk.set_dirty(false);
    let ok = desk.save_session(path);
    if !ok {
        desk.set_dirty(true);
    }
    *last_save.lock() = Instant::now();
    ok
}

impl<D: Desk> BackgroundRunner<D> {
    pub fn new(desk: Arc<D>, session_path: Option<PathBuf>, beat: Duration) -> Self {
        BackgroundRunner {
            desk,
            session_path,
            beat,
            stop: Arc::new((Mutex::new(false), Condvar::new())),
            thread: Mutex::new(None),
            last_save: Arc::new(Mutex::new(Instant::now())),
        }
    }

    pub fn start(&self) {
        self.desk.set_background(true);
        let (desk, stop, last_save, path, beat) =
            (self.desk.clone(), self.stop.clone(), self.last_save.clone(), self.session_path.clone(), self.beat);
        let handle = std::thread::Builder::new()
            .name("desk-background".into())
            .spawn(move || loop {
                {
                    let (lock, cv) = &*stop;
                    let mut stopped = lock.lock();
                    if !*stopped {
                        cv.wait_for(&mut stopped, beat);
                    }
                    if *stopped {
                        return;
                    }
                }
                if let Err(e) = desk.background_tick() {
                    log::error!("desk background beat failed: {}", e.with_kind());
                }
                if desk.is_dirty() && last_save.lock().elapsed().as_secs_f64() >= SESSION_SAVE_SECONDS {
                    runner_save(&*desk, path.as_deref(), &last_save);
                }
            })
            .expect("spawn the background thread");
        *self.thread.lock() = Some(handle);
    }

    pub fn stop(&self) {
        {
            let (lock, cv) = &*self.stop;
            *lock.lock() = true;
            cv.notify_all();
        }
        if let Some(t) = self.thread.lock().take() {
            let _ = t.join();
        }
        self.desk.set_background(false);
        self.save();
    }

    pub fn save(&self) -> bool {
        runner_save(&*self.desk, self.session_path.as_deref(), &self.last_save)
    }
}

// ---- server -----------------------------------------------------------------------------------------------------

/// The desk's HTTP server (DeskHTTPServer): accepts connections and gives each its own thread.
pub struct DeskHttpServer<D: Desk> {
    pub shared: Arc<Shared<D>>,
    listener: TcpListener,
    addr: SocketAddr,
    runner: Mutex<Option<BackgroundRunner<D>>>,
    desk_closed: AtomicBool,
    serving: Mutex<bool>,
    served: Condvar,
}

impl<D: Desk> DeskHttpServer<D> {
    pub fn bind(desk: Arc<D>, host: &str, port: u16, sl: Option<LoginSL>, opts: ServerOptions) -> io::Result<Self> {
        let addrs: Vec<SocketAddr> = (host, port).to_socket_addrs()?.collect();
        let listener = TcpListener::bind(&addrs[..])?;
        let addr = listener.local_addr()?;
        Ok(DeskHttpServer {
            shared: Arc::new(Shared::new(desk, sl.map(Arc::new), opts)),
            listener,
            addr,
            runner: Mutex::new(None),
            desk_closed: AtomicBool::new(false),
            serving: Mutex::new(false),
            served: Condvar::new(),
        })
    }

    /// `server.server_address`
    pub fn server_address(&self) -> SocketAddr {
        self.addr
    }

    /// `server.desk_state`
    pub fn desk(&self) -> &Arc<D> {
        &self.shared.desk
    }

    pub fn login_sl(&self) -> Option<&Arc<LoginSL>> {
        self.shared.sl.as_ref()
    }

    /// Keep the desk running (and saved to `session_path`) while no page is open.
    pub fn start_background(&self, session_path: Option<PathBuf>, beat: Duration) {
        let runner = BackgroundRunner::new(self.shared.desk.clone(), session_path, beat);
        runner.start();
        *self.runner.lock() = Some(runner);
    }

    fn stop_background(&self) {
        let runner = self.runner.lock().take();
        if let Some(r) = runner {
            r.stop(); // saves the session before the store is closed
        }
    }

    /// Accept connections until `shutdown`.
    pub fn serve_forever(&self) {
        *self.serving.lock() = true;
        for stream in self.listener.incoming() {
            if self.shared.stop.load(Ordering::SeqCst) {
                break;
            }
            let Ok(stream) = stream else { continue };
            let sh = self.shared.clone();
            if sh.conns.fetch_add(1, Ordering::SeqCst) >= sh.opts.max_connections {
                sh.conns.fetch_sub(1, Ordering::SeqCst);
                let mut s = stream;
                let _ = s.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                continue;
            }
            let spawned = std::thread::Builder::new().name("desk-conn".into()).spawn(move || {
                serve_connection(&sh, stream);
                sh.conns.fetch_sub(1, Ordering::SeqCst);
            });
            if spawned.is_err() {
                self.shared.conns.fetch_sub(1, Ordering::SeqCst);
            }
        }
        *self.serving.lock() = false;
        self.served.notify_all();
    }

    fn wake_accept(&self) {
        let mut addr = self.addr;
        if addr.ip().is_unspecified() {
            addr.set_ip(if addr.is_ipv4() { [127, 0, 0, 1].into() } else { std::net::Ipv6Addr::LOCALHOST.into() });
        }
        let _ = TcpStream::connect_timeout(&addr, Duration::from_secs(1));
    }

    fn close_desk(&self) {
        if !self.desk_closed.swap(true, Ordering::SeqCst) {
            self.shared.desk.close();
        }
    }

    /// Stop serving: the stream loops end, the background runner saves and stops, the desk closes.
    pub fn shutdown(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.stop_background();
        self.close_desk();
        self.wake_accept();
        let mut serving = self.serving.lock();
        if *serving {
            self.served.wait_for(&mut serving, Duration::from_secs(5));
        }
    }

    pub fn server_close(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.stop_background();
        self.close_desk();
        if *self.serving.lock() {
            self.wake_accept();
        }
    }

    /// A request to stop from outside (a signal): ends `serve_forever`.
    pub fn request_stop(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.wake_accept();
    }
}

/// `make_server`: the desk behind an HTTP server on host:port. `login_sl=None` serves without a login.
/// When the desk has a notifier, a login lockout is sent as a "login" notification.
pub fn make_server<D: Desk>(desk: Arc<D>, host: &str, port: u16, login_sl: Option<LoginSL>, opts: ServerOptions) -> io::Result<DeskHttpServer<D>> {
    let mut sl = login_sl;
    if let Some(sl) = sl.as_mut() {
        if let Some(g) = &sl.guard {
            // asked each time: Telegram may be set up later, from Settings
            let d = desk.clone();
            g.on_alert(Box::new(move |text| {
                if d.has_notifier() {
                    d.login_alert(text);
                }
            }));
        } else if desk.has_notifier() && sl.on_lockout.is_none() {
            let d = desk.clone();
            sl.on_lockout = Some(Box::new(move |seconds: f64, client: Option<&str>| {
                let mut card = dcore::tgfmt::Card::new("🔐", &dcore::tgfmt::b(&format!("Desk login locked for {} s", (seconds + 0.999) as i64)))
                    .text("Repeated wrong passwords. If this wasn't you, check who has the desk's address.");
                if let Some(c) = client.filter(|c| !c.is_empty()) {
                    card = card.text(&format!("From {c}"));
                }
                let text = card.html();
                d.notify("login", &text, None, Some(0.0));
            }));
        }
    }
    DeskHttpServer::bind(desk, host, port, sl, opts)
}

/// Raises (Err) when a restored session cannot drive the desk (the page's main reads).
pub fn session_works<D: Desk + ?Sized>(state: &D) -> Result<(), String> {
    state.simlab_check().map_err(|e| e.with_kind())?;
    for path in ["/data/trades", "/data/simlab"] {
        let (status, payload) = handle_request(state, "GET", path, b"", false);
        if status >= 500 {
            let text = payload.json().map(misc::util::py_repr).unwrap_or_default();
            return Err(format!("GET {path} failed after restore: {text}"));
        }
    }
    Ok(())
}

/// The arguments of `serve()` besides the desk.
pub struct ServeOptions {
    pub host: String,
    pub port: u16,
    pub fill_days: i64,
    pub login_sl: Option<LoginSL>,
    pub server: ServerOptions,
    /// Stop on SIGINT/SIGTERM (saving the session), as the Python server does.
    pub handle_signals: bool,
}

impl Default for ServeOptions {
    fn default() -> Self {
        ServeOptions {
            host: "127.0.0.1".into(),
            port: 8765,
            fill_days: 0,
            login_sl: None,
            server: ServerOptions::default(),
            handle_signals: true,
        }
    }
}

/// Windows (laptop preview only): no signal wait; Ctrl-C ends the process.
#[cfg(not(unix))]
fn stop_on_signals(_on_signal: impl FnOnce() + Send + 'static) {}

/// Block SIGINT and SIGTERM in this and every later thread, and wait for them on a thread of their own.
#[cfg(unix)]
fn stop_on_signals(on_signal: impl FnOnce() + Send + 'static) {
    // SAFETY: plain libc signal-mask calls on a zeroed sigset_t.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        let set_copy = set;
        let _ = std::thread::Builder::new().name("desk-signals".into()).stack_size(64 * 1024).spawn(move || {
            let mut sig: libc::c_int = 0;
            libc::sigwait(&set_copy, &mut sig);
            on_signal();
        });
    }
}

/// Whether a desk may listen on `host`: anywhere with a login; without one only on this machine, unless it is an
/// index engine (`internal_key`), which answers nothing without the secret only the desk in front of it holds
/// (engines on server 2 listen on that server's private address).
pub fn listen_allowed(host: &str, has_login: bool, has_internal_key: bool) -> Result<(), String> {
    if has_login || has_internal_key || ["127.0.0.1", "localhost", "::1"].contains(&host) {
        return Ok(());
    }
    Err(format!(
        "Refusing to listen on {host} without a login: this desk can place real broker orders.\n\
         Set one with: python -m optionselling.cli set-login --username NAME, or use --host 127.0.0.1."
    ))
}

/// `serve()`: start the desk server and run until stopped (Ctrl-C or SIGTERM), saving the session on the way out.
pub fn serve<D: Desk>(desk: Arc<D>, opts: ServeOptions) -> Result<(), String> {
    let host = opts.host.as_str();
    listen_allowed(host, opts.login_sl.is_some(), opts.server.internal_key.as_deref().is_some_and(|k| !k.trim().is_empty()))?;
    if opts.handle_signals {
        // before any thread starts, so all of them inherit the blocked mask
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        stop_on_signals(move || {
            let _ = tx.send(());
        });
        let server = Arc::new(make_server(desk.clone(), host, opts.port, opts.login_sl, opts.server).map_err(|e| e.to_string())?);
        let watcher = server.clone();
        std::thread::Builder::new()
            .name("desk-stop".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                if rx.recv().is_ok() {
                    watcher.request_stop();
                }
            })
            .map_err(|e| e.to_string())?;
        run_server(&server, host, opts.fill_days)
    } else {
        let server = make_server(desk.clone(), host, opts.port, opts.login_sl, opts.server).map_err(|e| e.to_string())?;
        run_server(&server, host, opts.fill_days)
    }
}

fn run_server<D: Desk>(server: &DeskHttpServer<D>, host: &str, fill_days: i64) -> Result<(), String> {
    let state = server.desk().clone();
    let db_path = state.db_path();
    state.set_history_auto(db_path.is_some());
    if db_path.is_some() {
        let (added, events, cues) = state.seed_trained().map_err(|e| e.with_kind())?;
        if added != 0 {
            let u = dcore::underlyings::active();
            let index = if u.is_nifty() { "Nifty" } else { u.label };
            println!("added {added} days of {index} and VIX history to the stored daily bars");
        }
        if events != 0 || cues != 0 {
            println!("added {events} scheduled events (FOMC, RBI, Budget, elections) and the US close for {cues} days");
        }
    }
    if fill_days > 0 {
        let filled = state.fill_demo(fill_days).map_err(|e| e.with_kind())?;
        let written: Vec<String> = filled
            .get("written_days")
            .and_then(|w| w.as_array())
            .map(|a| a.iter().map(misc::util::py_str).collect())
            .unwrap_or_default();
        if !written.is_empty() {
            println!("filled demo history for {}", written.join(", "));
        }
    }
    state.start_track_replay();
    let session_path = db_path.map(|p| p.with_extension("session.pickle"));
    state.set_session_path(session_path.clone());
    if let Some(p) = &session_path {
        if state.restore_session(p, &|d: &D| session_works(d)) {
            println!("carried on from the saved session: {}", state.restore_summary());
        }
    }
    server.shared.assets.warm();
    server.start_background(session_path, Duration::from_secs(1));
    println!("Option Desk on http://{host}:{}/  (Ctrl-C to stop)", server.server_address().port());
    server.serve_forever();
    server.server_close();
    Ok(())
}
