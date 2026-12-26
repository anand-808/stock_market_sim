//! Groww Trading API client for real order execution, margins, orders, positions and holdings
//! (port of `optionselling/groww.py`).
//!
//! Live market data stays on the Indstocks feed; [`GrowwTrader`] places and manages orders through
//! `https://api.groww.in/v1` and resolves NSE F&O trading symbols from Groww's instrument CSV.

use crate::feeds::{chars_prefix, chars_suffix, date_fromisoformat, strptime_date, BrokerError, Clock, DictRecords, FeedResult};
use crate::http::{self, HttpResponse};
use chrono::{Duration, NaiveDate, NaiveTime};
use dcore::clock::{combine, date_iso, dt_iso, localize, now_local, Dt};
use dcore::model::Kind;
use dcore::num::{py_round, py_round0, py_sum};
use dcore::pyjson::truthy;
use dcore::Settings;
use misc::util::{format_fixed, format_g, py_float, py_float_str, py_int_str, py_repr, py_str, py_strip};
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

pub const GROWW_API_BASE: &str = "https://api.groww.in/v1";
pub const GROWW_INSTRUMENT_CSV_URL: &str = "https://growwapi-assets.groww.in/instruments/instrument.csv";
pub const GROWW_API_VERSION: &str = "1.0";

pub fn groww_token_expiry_clock() -> NaiveTime {
    NaiveTime::from_hms_opt(6, 0, 0).unwrap()
}

/// `http_request(method, url, headers=, params=, json_body=, timeout=) -> (status, dict)`.
pub trait GrowwHttp: Send + Sync {
    fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        params: Option<&[(String, Value)]>,
        json_body: Option<&Value>,
        timeout: f64,
    ) -> FeedResult<(u16, Map<String, Value>)>;
}

impl<F> GrowwHttp for F
where
    F: Fn(&str, &str, &[(String, String)], Option<&[(String, Value)]>, Option<&Value>, f64) -> FeedResult<(u16, Map<String, Value>)>
        + Send
        + Sync,
{
    fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        params: Option<&[(String, Value)]>,
        json_body: Option<&Value>,
        timeout: f64,
    ) -> FeedResult<(u16, Map<String, Value>)> {
        self(method, url, headers, params, json_body, timeout)
    }
}

/// `http_get_text(url) -> str`.
pub type GrowwGetText = Arc<dyn Fn(&str) -> FeedResult<String> + Send + Sync>;

/// The real transport (`_default_http_request`): the persistent agent of api.groww.in, the body as `requests`
/// writes `json=` (`json.dumps` with its default separators).
pub struct UreqGrowwHttp;

/// Turn an answer into `(status, dict)` as `_default_http_request` does.
pub fn groww_response_dict(resp: &HttpResponse) -> (u16, Map<String, Value>) {
    let data = if resp.body.is_empty() {
        Value::Object(Map::new())
    } else {
        match resp.parse_json() {
            Ok(v) => v,
            Err(_) => json!({"message": chars_prefix(&resp.text(), 400)}),
        }
    };
    let data = match data {
        Value::Object(m) => m,
        other => {
            let mut m = Map::new();
            m.insert("payload".into(), other);
            m
        }
    };
    (resp.status, data)
}

impl GrowwHttp for UreqGrowwHttp {
    fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        params: Option<&[(String, Value)]>,
        json_body: Option<&Value>,
        timeout: f64,
    ) -> FeedResult<(u16, Map<String, Value>)> {
        let full = http::build_url(url, params.unwrap_or(&[]));
        let mut hdrs = headers.to_vec();
        let body = json_body.map(|b| dcore::pyjson::py_dumps(b, None).into_bytes());
        if body.is_some() && !hdrs.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
            hdrs.push(("Content-Type".into(), "application/json".into()));
        }
        let resp = http::http_call(method, &full, &hdrs, body.as_deref(), timeout).map_err(|e| BrokerError::Network(e.0))?;
        Ok(groww_response_dict(&resp))
    }
}

/// `_default_http_get_text`: GET with a 30 s timeout, `raise_for_status`.
pub fn default_get_text(url: &str) -> FeedResult<String> {
    let resp = http::http_call("GET", url, &[], None, 30.0).map_err(|e| BrokerError::Network(e.0))?;
    if resp.status >= 400 {
        let kind = if resp.status < 500 { "Client" } else { "Server" };
        return Err(BrokerError::Network(format!("{} {kind} Error: {} for url: {url}", resp.status, http::reason_phrase(resp.status))));
    }
    Ok(resp.text())
}

/// SHA-256 hex digest of `secret + timestamp` required by the Groww token exchange.
pub fn generate_checksum(secret: &str, timestamp: &str) -> String {
    let mut h = Sha256::new();
    h.update(secret.as_bytes());
    h.update(timestamp.as_bytes());
    misc::util::hex(&h.finalize())
}

/// Exchange a Groww API key + secret for a daily trading access token.
pub fn request_access_token(api_key: &str, api_secret: &str, http_request: &dyn GrowwHttp, now_epoch: Option<i64>) -> FeedResult<String> {
    let key = py_strip(api_key);
    let secret = py_strip(api_secret);
    if key.is_empty() || secret.is_empty() {
        return Err(BrokerError::Config("Both Groww API key and API secret are required to generate a token.".into()));
    }
    let ts = now_epoch.unwrap_or_else(|| dcore::clock::wall_time() as i64).to_string();
    let checksum = generate_checksum(secret, &ts);
    let headers = vec![
        ("Authorization".to_string(), format!("Bearer {key}")),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ];
    let body = json!({"key_type": "approval", "checksum": checksum, "timestamp": ts});
    let (status, data) = http_request.request("POST", &format!("{GROWW_API_BASE}/token/api/access"), &headers, None, Some(&body), 15.0)?;
    if status == 401 || status == 403 {
        return Err(BrokerError::Config(extract_error(&data, "Groww API key/secret authentication failed.")));
    }
    if status >= 400 || status_is_failure(&data) {
        return Err(BrokerError::Broker(extract_error(&data, &format!("Groww token exchange failed (HTTP {status})"))));
    }
    let payload = match data.get("payload") {
        Some(Value::Object(p)) => p,
        _ => &data,
    };
    let token = [payload.get("token"), payload.get("access_token"), data.get("token"), data.get("access_token")]
        .into_iter()
        .flatten()
        .find(|v| truthy(v));
    match token {
        Some(t) => Ok(py_strip(&py_str(t)).to_string()),
        None => Err(BrokerError::Broker("Groww token response did not include an access token.".into())),
    }
}

fn status_is_failure(data: &Map<String, Value>) -> bool {
    let s = data.get("status").map(py_str).unwrap_or_default();
    s.to_uppercase() == "FAILURE"
}

/// `_extract_error`.
pub fn extract_error(data: &Map<String, Value>, fallback: &str) -> String {
    match data.get("error") {
        Some(Value::Object(err)) => {
            return [err.get("message"), err.get("code")]
                .into_iter()
                .flatten()
                .find(|v| truthy(v))
                .map(py_str)
                .unwrap_or_else(|| fallback.to_string());
        }
        Some(Value::String(s)) if !s.is_empty() => return s.clone(),
        _ => {}
    }
    for k in ["message", "errorMessage", "detail"] {
        if let Some(v) = data.get(k) {
            if truthy(v) {
                return py_str(v);
            }
        }
    }
    fallback.to_string()
}

/// `_mask_token`.
pub fn mask_token(tok: &str) -> String {
    let s = py_strip(tok);
    if s.is_empty() {
        return String::new();
    }
    if s.chars().count() <= 10 {
        return format!("••••{}", chars_suffix(s, 4));
    }
    format!("{}••••{}", chars_prefix(s, 4), chars_suffix(s, 4))
}

/// `_next_daily_expiry`: the next 06:00 after `set_at`.
pub fn next_daily_expiry(set_at: &Dt, cfg: &Settings) -> Dt {
    let local = localize(*set_at, cfg);
    let mut cutoff = combine(local.date_naive(), groww_token_expiry_clock(), cfg);
    if local >= cutoff {
        cutoff += Duration::days(1);
    }
    cutoff
}

/// `_parse_csv_expiry`.
pub fn parse_csv_expiry(value: &str) -> Option<NaiveDate> {
    let text = py_strip(value);
    if text.is_empty() {
        return None;
    }
    for fmt in ["%Y-%m-%d", "%d-%m-%Y", "%d-%b-%Y", "%Y-%m-%d %H:%M:%S"] {
        if let Some(d) = strptime_date(text, fmt) {
            return Some(d);
        }
    }
    date_fromisoformat(chars_prefix(text, 10))
}

/// `_kind_to_option_type` for a JSON value (a `Kind` maps through its value, "U"/"L").
pub fn kind_to_option_type(kind_raw: &Value) -> FeedResult<&'static str> {
    let text = match kind_raw {
        Value::Null => String::new(),
        v => py_str(v),
    };
    match py_strip(&text).to_uppercase().as_str() {
        "U" | "CE" | "CALL" | "UPPER" => Ok("CE"),
        "L" | "PE" | "PUT" | "LOWER" => Ok("PE"),
        _ => Err(BrokerError::Value(format!("Unknown option type/kind: {}", py_repr(kind_raw)))),
    }
}

pub fn kind_option_type(kind: Kind) -> &'static str {
    match kind {
        Kind::Upper => "CE",
        Kind::Lower => "PE",
    }
}

/// `_side_to_txn`.
pub fn side_to_txn(side_raw: &Value) -> FeedResult<&'static str> {
    let num = match side_raw {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    };
    let s = side_raw.as_str();
    if num == Some(1.0) || matches!(s, Some("1" | "direct" | "DIRECT" | "BUY" | "buy")) {
        return Ok("BUY");
    }
    if num == Some(-1.0) || matches!(s, Some("-1" | "inverse" | "INVERSE" | "SELL" | "sell")) {
        return Ok("SELL");
    }
    Err(BrokerError::Value(format!("Unknown leg side: {}", py_repr(side_raw))))
}

/// `model.as_day` for a JSON value: an ISO date (anything after the first 10 characters ignored).
pub fn as_day(v: &Value) -> FeedResult<NaiveDate> {
    let text = py_str(v);
    let t = chars_prefix(py_strip(&text), 10);
    date_fromisoformat(t).ok_or_else(|| BrokerError::Value(format!("Invalid isoformat string: {}", misc::util::py_repr_str(t))))
}

/// `int(value)` for a JSON value.
fn py_int(v: &Value) -> FeedResult<i64> {
    match v {
        Value::Number(n) => match n.as_i64() {
            Some(i) => Ok(i),
            None => {
                let f = n.as_f64().unwrap_or(f64::NAN);
                if f.is_finite() {
                    Ok(f.trunc() as i64)
                } else {
                    Err(BrokerError::Value("cannot convert float NaN to integer".into()))
                }
            }
        },
        Value::Bool(b) => Ok(*b as i64),
        Value::String(s) => py_int_str(s)
            .ok_or_else(|| BrokerError::Value(format!("invalid literal for int() with base 10: {}", misc::util::py_repr_str(s)))),
        other => Err(BrokerError::Value(format!(
            "int() argument must be a string, a bytes-like object or a real number, not '{}'",
            type_name(other)
        ))),
    }
}

/// `float(value)` for a JSON value, with Python's error text.
fn py_float_v(v: &Value) -> FeedResult<f64> {
    py_float(v).ok_or_else(|| match v {
        Value::String(s) => BrokerError::Value(format!("could not convert string to float: {}", misc::util::py_repr_str(s))),
        other => BrokerError::Value(format!("float() argument must be a string or a real number, not '{}'", type_name(other))),
    })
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

/// One F&O contract of Groww's instrument CSV (or the stub a given trading symbol resolves to).
#[derive(Clone, Debug, PartialEq)]
pub struct GrowwContract {
    pub exchange: Arc<str>,
    pub segment: Arc<str>,
    pub trading_symbol: Box<str>,
    /// None for the stub built from a given trading symbol (it has no master fields).
    pub master: Option<GrowwMaster>,
    pub lot_size: i64,
    pub tick_size: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GrowwMaster {
    pub groww_symbol: Box<str>,
    pub underlying_symbol: Arc<str>,
    pub expiry_date: NaiveDate,
    pub strike_price: f64,
    pub instrument_type: &'static str,
}

impl GrowwContract {
    /// The dict Python keeps, in its key order.
    pub fn to_json(&self) -> Value {
        let mut o = Map::new();
        o.insert("exchange".into(), json!(&*self.exchange));
        o.insert("segment".into(), json!(&*self.segment));
        o.insert("trading_symbol".into(), json!(&*self.trading_symbol));
        if let Some(m) = &self.master {
            o.insert("groww_symbol".into(), json!(&*m.groww_symbol));
            o.insert("underlying_symbol".into(), json!(&*m.underlying_symbol));
            o.insert("expiry_date".into(), json!(date_iso(m.expiry_date)));
            o.insert("strike_price".into(), json!(m.strike_price));
            o.insert("instrument_type".into(), json!(m.instrument_type));
        }
        o.insert("lot_size".into(), json!(self.lot_size));
        o.insert("tick_size".into(), json!(self.tick_size));
        Value::Object(o)
    }
}

/// Key of the F&O index: (underlying, expiry, strike rounded to 2 places as its float bits, CE/PE/FUT).
pub type FnoKey = (Arc<str>, NaiveDate, u64, &'static str);
pub type FnoIndex = HashMap<FnoKey, Arc<GrowwContract>>;

fn strike_bits(x: f64) -> u64 {
    // round(x, 2) compared as Python floats compare (0.0 == -0.0)
    let r = py_round(x, 2);
    if r == 0.0 {
        0
    } else {
        r.to_bits()
    }
}

/// A basket leg resolved into a Groww order (`prepare_basket_orders`).
#[derive(Clone, Debug, PartialEq)]
pub struct PreparedOrder {
    pub trading_symbol: String,
    pub exchange: String,
    pub segment: String,
    pub transaction_type: &'static str,
    pub quantity: i64,
    pub units: i64,
    pub lot_size: i64,
    pub product: String,
    pub order_type: String,
    pub price: Option<f64>,
    pub validity: &'static str,
    pub strike: f64,
    pub expiry: NaiveDate,
    pub option_type: &'static str,
}

impl PreparedOrder {
    pub fn to_json(&self) -> Value {
        json!({
            "trading_symbol": self.trading_symbol,
            "exchange": self.exchange,
            "segment": self.segment,
            "transaction_type": self.transaction_type,
            "quantity": self.quantity,
            "units": self.units,
            "lot_size": self.lot_size,
            "product": self.product,
            "order_type": self.order_type,
            "price": self.price,
            "validity": self.validity,
            "strike": self.strike,
            "expiry": date_iso(self.expiry),
            "option_type": self.option_type,
        })
    }
}

/// `place_order` keyword arguments with Python's defaults.
#[derive(Clone, Debug)]
pub struct OrderRequest {
    pub trading_symbol: String,
    pub quantity: i64,
    pub transaction_type: String,
    pub order_type: String,
    pub product: String,
    pub exchange: String,
    pub segment: String,
    pub validity: String,
    pub price: Option<f64>,
    pub trigger_price: Option<f64>,
    pub order_reference_id: Option<String>,
}

impl OrderRequest {
    pub fn new(trading_symbol: &str, quantity: i64, transaction_type: &str) -> OrderRequest {
        OrderRequest {
            trading_symbol: trading_symbol.into(),
            quantity,
            transaction_type: transaction_type.into(),
            order_type: "MARKET".into(),
            product: "NRML".into(),
            exchange: "NSE".into(),
            segment: "FNO".into(),
            validity: "DAY".into(),
            price: None,
            trigger_price: None,
            order_reference_id: None,
        }
    }
}

/// One leg of a stock order as the desk has it: shares, or an option on the stock (expiry, strike, a call).
#[derive(Clone, Debug)]
pub struct StockOrderLeg {
    pub underlying: String,
    pub contract: Option<(NaiveDate, f64, bool)>,
    pub buy: bool,
    pub quantity: i64,
    pub price: Option<f64>,
}

/// An order ready to go, and how the page shows it.
#[derive(Clone, Debug)]
pub struct ReadyOrder {
    pub req: OrderRequest,
    pub view: Value,
}

/// `modify_order` keyword arguments.
#[derive(Clone, Debug, Default)]
pub struct ModifyRequest {
    pub segment: Option<String>,
    pub quantity: Option<i64>,
    pub price: Option<f64>,
    pub trigger_price: Option<f64>,
    pub order_type: Option<String>,
    pub validity: Option<String>,
}

/// The basket keyword arguments shared by prepare/preview/place.
#[derive(Clone, Debug)]
pub struct BasketOptions {
    pub product: String,
    pub order_type: String,
    pub unit_multiple: Option<i64>,
    pub underlying: String,
    pub limit_buffer_pct: f64,
}

impl Default for BasketOptions {
    fn default() -> Self {
        BasketOptions { product: "NRML".into(), order_type: "MARKET".into(), unit_multiple: None, underlying: dcore::underlyings::active().fo_symbol.into(), limit_buffer_pct: 0.0 }
    }
}

/// Constructor arguments of [`GrowwTrader`] plus injection points for tests.
#[derive(Clone, Default)]
pub struct GrowwOptions {
    pub access_token: Option<String>,
    pub api_key: Option<String>,
    pub api_secret: Option<String>,
    pub token_set_at: Option<Dt>,
    pub cache_dir: Option<PathBuf>,
    pub cfg: Settings,
    pub http_request: Option<Arc<dyn GrowwHttp>>,
    pub http_get_text: Option<GrowwGetText>,
    /// `now_local` (tests pin it).
    pub clock: Option<Clock>,
    /// `time.time` for order reference ids and the token exchange (tests pin it).
    pub wall: Option<Arc<dyn Fn() -> f64 + Send + Sync>>,
}

struct GrowwState {
    access_token: String,
    token_set_at: Option<Dt>,
    last_error: Option<String>,
    fno_index: Arc<FnoIndex>,
    fno_day: Option<NaiveDate>,
}

/// Groww Trading API v1 client for order placement, modification, cancellation, margins and portfolio.
/// All calls take `&self`; the client is shared between request threads.
pub struct GrowwTrader {
    pub cfg: Settings,
    http: Arc<dyn GrowwHttp>,
    get_text: GrowwGetText,
    cache_dir: PathBuf,
    api_key: String,
    api_secret: String,
    clock: Option<Clock>,
    wall: Option<Arc<dyn Fn() -> f64 + Send + Sync>>,
    st: Mutex<GrowwState>,
    seq: AtomicU64,
}

impl GrowwTrader {
    pub const NAME: &'static str = "groww";

    pub fn new(o: GrowwOptions) -> FeedResult<GrowwTrader> {
        let access_token = py_strip(o.access_token.as_deref().unwrap_or("")).to_string();
        let trader = GrowwTrader {
            http: o.http_request.unwrap_or_else(|| Arc::new(UreqGrowwHttp)),
            get_text: o.http_get_text.unwrap_or_else(|| Arc::new(default_get_text)),
            cache_dir: o.cache_dir.unwrap_or_else(|| PathBuf::from("data/instruments")),
            api_key: py_strip(o.api_key.as_deref().unwrap_or("")).to_string(),
            api_secret: py_strip(o.api_secret.as_deref().unwrap_or("")).to_string(),
            clock: o.clock,
            wall: o.wall,
            st: Mutex::new(GrowwState { access_token: String::new(), token_set_at: None, last_error: None, fno_index: Arc::new(HashMap::new()), fno_day: None }),
            seq: AtomicU64::new(1),
            cfg: o.cfg,
        };
        let set_at = match o.token_set_at {
            Some(t) => Some(localize(t, &trader.cfg)),
            None if !access_token.is_empty() => Some(trader.now()),
            None => None,
        };
        {
            let mut st = trader.st.lock();
            st.access_token = access_token;
            st.token_set_at = set_at;
        }
        let no_token = trader.st.lock().access_token.is_empty();
        if no_token && !trader.api_key.is_empty() && !trader.api_secret.is_empty() {
            trader.refresh_access_token()?;
        }
        Ok(trader)
    }

    fn now(&self) -> Dt {
        match &self.clock {
            Some(c) => c(),
            None => now_local(&self.cfg),
        }
    }

    fn wall_time(&self) -> f64 {
        match &self.wall {
            Some(w) => w(),
            None => dcore::clock::wall_time(),
        }
    }

    pub fn access_token(&self) -> String {
        self.st.lock().access_token.clone()
    }
    pub fn token_set_at(&self) -> Option<Dt> {
        self.st.lock().token_set_at
    }
    pub fn last_error(&self) -> Option<String> {
        self.st.lock().last_error.clone()
    }

    pub fn refresh_access_token(&self) -> FeedResult<String> {
        let tok = request_access_token(&self.api_key, &self.api_secret, &*self.http, Some(self.wall_time() as i64))?;
        let now = self.now();
        let mut st = self.st.lock();
        st.access_token = tok.clone();
        st.token_set_at = Some(now);
        st.last_error = None;
        Ok(tok)
    }

    pub fn is_token_expired(&self, now: Option<&Dt>) -> bool {
        let (has, set_at) = {
            let st = self.st.lock();
            (!st.access_token.is_empty(), st.token_set_at)
        };
        let Some(set_at) = set_at.filter(|_| has) else { return false };
        let reference = localize(now.copied().unwrap_or_else(|| self.now()), &self.cfg);
        reference >= next_daily_expiry(&set_at, &self.cfg)
    }

    pub fn token_status(&self, now: Option<&Dt>) -> &'static str {
        if self.st.lock().access_token.is_empty() {
            return "missing";
        }
        if self.is_token_expired(now) {
            return "expired";
        }
        "active"
    }

    pub fn status(&self) -> Value {
        let tstat = self.token_status(None);
        let st = self.st.lock();
        let expires_at = st.token_set_at.map(|t| dt_iso(&next_daily_expiry(&t, &self.cfg)));
        json!({
            "broker": Self::NAME,
            "label": "Groww (Orders & Portfolio)",
            "connected": tstat == "active",
            "token_present": !st.access_token.is_empty(),
            "token_masked": mask_token(&st.access_token),
            "token_status": tstat,
            "token_expires_at": expires_at,
            "daily_token_expiry": "06:00 IST",
            "has_api_key": !self.api_key.is_empty() && !self.api_secret.is_empty(),
            "last_error": st.last_error,
        })
    }

    fn headers(&self, has_body: bool) -> FeedResult<Vec<(String, String)>> {
        let token = self.st.lock().access_token.clone();
        if token.is_empty() {
            return Err(BrokerError::TokenExpired("Groww access token is not set. Connect Groww in Broker settings.".into()));
        }
        if self.is_token_expired(None) {
            return Err(BrokerError::TokenExpired("Groww daily token expired (06:00 IST). Refresh or enter today's token.".into()));
        }
        let mut h = vec![
            ("Accept".to_string(), "application/json".to_string()),
            ("Authorization".to_string(), format!("Bearer {token}")),
            ("X-API-VERSION".to_string(), GROWW_API_VERSION.to_string()),
        ];
        if has_body {
            h.push(("Content-Type".into(), "application/json".into()));
        }
        Ok(h)
    }

    pub(crate) fn clock_now(&self) -> Dt {
        self.now()
    }

    pub(crate) fn api(&self, method: &str, path: &str, params: Option<&[(String, Value)]>, json_body: Option<&Value>) -> FeedResult<Value> {
        let headers = self.headers(json_body.is_some())?;
        let url = format!("{GROWW_API_BASE}{path}");
        let (status, mut data) = self.http.request(method, &url, &headers, params, json_body, 15.0)?;
        if status == 401 {
            let msg = extract_error(&data, "Groww access token expired or invalid (HTTP 401).");
            self.st.lock().last_error = Some(msg.clone());
            return Err(BrokerError::TokenExpired(msg));
        }
        if status >= 400 || status_is_failure(&data) {
            let msg = extract_error(&data, &format!("Groww API error (HTTP {status})"));
            self.st.lock().last_error = Some(msg.clone());
            return Err(BrokerError::Broker(msg));
        }
        self.st.lock().last_error = None;
        Ok(match data.remove("payload") {
            Some(p) => p,
            None => Value::Object(data),
        })
    }

    // ---- instrument master -----------------------------------------------------------------

    /// Groww's instrument list of the day, from the day's file when it was fetched already.
    fn instruments_csv(&self, today: NaiveDate, force: bool) -> FeedResult<String> {
        let cache_file = self.cache_dir.join(format!("groww_instruments_{}.csv", date_iso(today)));
        let mut csv_text: Option<String> = None;
        if !force && cache_file.exists() {
            csv_text = std::fs::read(&cache_file).ok().and_then(|b| String::from_utf8(b).ok());
        }
        Ok(match csv_text {
            Some(t) => t,
            None => {
                let t = (self.get_text)(GROWW_INSTRUMENT_CSV_URL)?;
                if std::fs::create_dir_all(&self.cache_dir).is_ok() {
                    let _ = std::fs::write(&cache_file, t.as_bytes());
                }
                t
            }
        })
    }

    pub fn ensure_instruments(&self, now: Option<&Dt>, force: bool) -> FeedResult<Arc<FnoIndex>> {
        let today = localize(now.copied().unwrap_or_else(|| self.now()), &self.cfg).date_naive();
        {
            let st = self.st.lock();
            if !force && !st.fno_index.is_empty() && st.fno_day == Some(today) {
                return Ok(st.fno_index.clone());
            }
        }
        let csv_text = self.instruments_csv(today, force)?;
        let unit = self.cfg.unit_multiple;
        let mut index: FnoIndex = HashMap::new();
        let mut intern: HashMap<String, Arc<str>> = HashMap::new();
        let mut interned = |s: String| -> Arc<str> { intern.entry(s.clone()).or_insert_with(|| Arc::from(s.as_str())).clone() };
        let mut reader = DictRecords::new(&csv_text);
        while let Some(row) = reader.next_rec() {
            let g = |k: &str| row.get(k).unwrap_or("");
            let seg = py_strip(g("segment")).to_uppercase();
            if seg != "FNO" {
                continue;
            }
            let itype: &'static str = match py_strip(g("instrument_type")).to_uppercase().as_str() {
                "CE" => "CE",
                "PE" => "PE",
                "FUT" => "FUT",
                _ => continue,
            };
            let underlying = py_strip(g("underlying_symbol")).to_uppercase();
            let exp = parse_csv_expiry(g("expiry_date"));
            let Some(exp) = exp.filter(|_| !underlying.is_empty()) else { continue };
            let strike_raw = g("strike_price");
            let strike = if strike_raw.is_empty() { 0.0 } else { py_float_str(strike_raw).map(|x| py_round(x, 2)).unwrap_or(0.0) };
            let lot_raw = g("lot_size");
            let lot_size = if lot_raw.is_empty() {
                unit
            } else {
                match py_float_str(lot_raw) {
                    Some(x) if x.is_finite() => x.trunc() as i64,
                    _ => unit,
                }
            };
            let tick_raw = g("tick_size");
            let tick_size = if tick_raw.is_empty() { 0.05 } else { py_float_str(tick_raw).unwrap_or(0.05) };
            let tsym = py_strip(g("trading_symbol"));
            if tsym.is_empty() {
                continue;
            }
            let exch_raw = g("exchange");
            let exchange = if exch_raw.is_empty() { "NSE".to_string() } else { py_strip(exch_raw).to_uppercase() };
            let und: Arc<str> = interned(underlying);
            let contract = GrowwContract {
                exchange: interned(exchange),
                segment: interned(seg),
                trading_symbol: tsym.into(),
                master: Some(GrowwMaster {
                    groww_symbol: py_strip(g("groww_symbol")).into(),
                    underlying_symbol: und.clone(),
                    expiry_date: exp,
                    strike_price: strike,
                    instrument_type: itype,
                }),
                lot_size,
                tick_size,
            };
            index.insert((und, exp, strike_bits(strike), itype), Arc::new(contract));
        }
        let index = Arc::new(index);
        let mut st = self.st.lock();
        st.fno_index = index.clone();
        st.fno_day = Some(today);
        Ok(index)
    }

    /// `resolve_fno_contract(underlying=, expiry=, strike=, kind=, trading_symbol=)`.
    pub fn resolve_fno_contract(
        &self,
        underlying: &str,
        expiry: &Value,
        strike: f64,
        kind: &Value,
        trading_symbol: Option<&str>,
    ) -> FeedResult<Arc<GrowwContract>> {
        if let Some(ts) = trading_symbol.filter(|t| !t.is_empty()) {
            return Ok(Arc::new(GrowwContract {
                exchange: Arc::from("NSE"),
                segment: Arc::from("FNO"),
                trading_symbol: py_strip(ts).into(),
                master: None,
                lot_size: self.cfg.unit_multiple,
                tick_size: 0.05,
            }));
        }
        let exp_day = as_day(expiry)?;
        let opt = kind_to_option_type(kind)?;
        let u = py_strip(if underlying.is_empty() { dcore::underlyings::active().fo_symbol } else { underlying }).to_uppercase();
        let key = py_round(strike, 2);
        let idx = self.ensure_instruments(None, false)?;
        let k: FnoKey = (Arc::from(u.as_str()), exp_day, strike_bits(key), opt);
        if let Some(hit) = idx.get(&k) {
            return Ok(hit.clone());
        }
        Err(BrokerError::Broker(format!(
            "Could not find Groww F&O instrument for {u} {} {} {opt} in master CSV.",
            date_iso(exp_day),
            format_g(key)
        )))
    }

    // ---- account, margins, orders, positions & holdings ---------------------------------

    pub fn user_margin(&self) -> FeedResult<Value> {
        let payload = self.api("GET", "/margins/detail/user", None, None)?;
        Ok(if payload.is_object() { payload } else { json!({}) })
    }

    pub fn margin_required(&self, orders: &[Value], segment: &str) -> FeedResult<Value> {
        if orders.is_empty() {
            return Ok(json!({}));
        }
        let params = http::params(&[("segment", json!(segment))]);
        let body = Value::Array(orders.to_vec());
        let payload = self.api("POST", "/margins/detail/orders", Some(&params), Some(&body))?;
        Ok(if payload.is_object() { payload } else { json!({"raw": payload}) })
    }

    fn list_from(payload: Value, keys: &[&str]) -> Vec<Value> {
        match payload {
            Value::Array(a) => a,
            Value::Object(mut m) => {
                for k in keys {
                    if matches!(m.get(*k), Some(Value::Array(_))) {
                        if let Some(Value::Array(a)) = m.remove(*k) {
                            return a;
                        }
                    }
                }
                vec![]
            }
            _ => vec![],
        }
    }

    pub fn list_orders(&self, segment: &str, page: i64, page_size: i64) -> FeedResult<Vec<Value>> {
        let params = http::params(&[("segment", json!(segment)), ("page", json!(page)), ("page_size", json!(page_size))]);
        let payload = self.api("GET", "/order/list", Some(&params), None)?;
        Ok(Self::list_from(payload, &["order_list", "orders", "data"]))
    }

    pub fn order_detail(&self, groww_order_id: &str, segment: &str) -> FeedResult<Value> {
        let oid = py_strip(groww_order_id);
        if oid.is_empty() {
            return Err(BrokerError::Value("groww_order_id is required".into()));
        }
        let params = http::params(&[("segment", json!(segment))]);
        let payload = self.api("GET", &format!("/order/detail/{oid}"), Some(&params), None)?;
        Ok(if payload.is_object() { payload } else { json!({}) })
    }

    pub fn list_positions(&self, segment: &str) -> FeedResult<Vec<Value>> {
        let params = http::params(&[("segment", json!(segment))]);
        let payload = self.api("GET", "/positions/user", Some(&params), None)?;
        Ok(Self::list_from(payload, &["positions", "data"]))
    }

    pub fn list_holdings(&self) -> FeedResult<Vec<Value>> {
        let payload = self.api("GET", "/holdings/user", None, None)?;
        Ok(Self::list_from(payload, &["holdings", "data"]))
    }

    /// 8..20 alphanumeric characters with at most 2 hyphens.
    fn next_ref_id(&self) -> String {
        let n = self.seq.fetch_add(1, Ordering::Relaxed);
        format!("OS-{:06}-{:04}", (self.wall_time() as i64).rem_euclid(1_000_000), n)
    }

    pub fn place_order(&self, o: &OrderRequest) -> FeedResult<Value> {
        let qty = o.quantity;
        if qty <= 0 {
            return Err(BrokerError::Value(format!("Order quantity must be positive, got {}", o.quantity)));
        }
        let txn = py_strip(&o.transaction_type).to_uppercase();
        if txn != "BUY" && txn != "SELL" {
            return Err(BrokerError::Value(format!("transaction_type must be BUY or SELL, got {}", misc::util::py_repr_str(&o.transaction_type))));
        }
        let otype = py_strip(&o.order_type).to_uppercase();
        if !matches!(otype.as_str(), "MARKET" | "LIMIT" | "SL" | "SL_M" | "SL-M") {
            return Err(BrokerError::Value(format!("Unsupported order_type {}", misc::util::py_repr_str(&o.order_type))));
        }
        let or_default = |s: &str, d: &str| -> String {
            if s.is_empty() {
                d.to_string()
            } else {
                py_strip(s).to_uppercase()
            }
        };
        let ref_id = match o.order_reference_id.as_deref().filter(|s| !s.is_empty()) {
            Some(r) => r.to_string(),
            None => self.next_ref_id(),
        };
        let mut body = Map::new();
        body.insert("trading_symbol".into(), json!(py_strip(&o.trading_symbol)));
        body.insert("quantity".into(), json!(qty));
        body.insert("validity".into(), json!(or_default(&o.validity, "DAY")));
        body.insert("exchange".into(), json!(or_default(&o.exchange, "NSE")));
        body.insert("segment".into(), json!(or_default(&o.segment, "FNO")));
        body.insert("product".into(), json!(or_default(&o.product, "NRML")));
        body.insert("order_type".into(), json!(otype));
        body.insert("transaction_type".into(), json!(txn));
        body.insert("order_reference_id".into(), json!(chars_prefix(&ref_id, 20)));
        match o.price {
            Some(p) if p.is_finite() && p > 0.0 => {
                body.insert("price".into(), json!(py_round(p, 2)));
            }
            _ if otype == "LIMIT" || otype == "SL" => {
                return Err(BrokerError::Value(format!("{otype} order requires a positive limit price")));
            }
            _ => {}
        }
        match o.trigger_price {
            Some(p) if p.is_finite() && p > 0.0 => {
                body.insert("trigger_price".into(), json!(py_round(p, 2)));
            }
            _ if matches!(otype.as_str(), "SL" | "SL_M" | "SL-M") => {
                return Err(BrokerError::Value(format!("{otype} order requires a positive trigger_price")));
            }
            _ => {}
        }
        let payload = self.api("POST", "/order/create", None, Some(&Value::Object(body)))?;
        Ok(if payload.is_object() { payload } else { json!({"result": payload}) })
    }

    pub fn modify_order(&self, groww_order_id: &str, m: &ModifyRequest) -> FeedResult<Value> {
        let oid = py_strip(groww_order_id);
        if oid.is_empty() {
            return Err(BrokerError::Value("groww_order_id is required".into()));
        }
        let up = |s: Option<&str>, d: &str| match s.filter(|x| !x.is_empty()) {
            Some(x) => py_strip(x).to_uppercase(),
            None => d.to_string(),
        };
        let mut body = Map::new();
        body.insert("groww_order_id".into(), json!(oid));
        body.insert("segment".into(), json!(up(m.segment.as_deref(), "FNO")));
        body.insert("validity".into(), json!(up(m.validity.as_deref(), "DAY")));
        if let Some(q) = m.quantity {
            body.insert("quantity".into(), json!(q));
        }
        if let Some(p) = m.price {
            body.insert("price".into(), json!(py_round(p, 2)));
        }
        if let Some(p) = m.trigger_price {
            body.insert("trigger_price".into(), json!(py_round(p, 2)));
        }
        if let Some(t) = m.order_type.as_deref().filter(|t| !t.is_empty()) {
            body.insert("order_type".into(), json!(py_strip(t).to_uppercase()));
        }
        let payload = self.api("POST", "/order/modify", None, Some(&Value::Object(body)))?;
        Ok(if payload.is_object() { payload } else { json!({"result": payload}) })
    }

    pub fn cancel_order(&self, groww_order_id: &str, segment: &str) -> FeedResult<Value> {
        let oid = py_strip(groww_order_id);
        if oid.is_empty() {
            return Err(BrokerError::Value("groww_order_id is required".into()));
        }
        let seg = if segment.is_empty() { "FNO".to_string() } else { py_strip(segment).to_uppercase() };
        let body = json!({"groww_order_id": oid, "segment": seg});
        let payload = self.api("POST", "/order/cancel", None, Some(&body))?;
        Ok(if payload.is_object() { payload } else { json!({"result": payload}) })
    }

    // ---- basket helpers (hedge-first safety) --------------------------------------------

    /// Resolve each basket leg into a Groww order, ordered BUY first then SELL.
    pub fn prepare_basket_orders(&self, raw_legs: &[Map<String, Value>], o: &BasketOptions) -> FeedResult<Vec<PreparedOrder>> {
        if raw_legs.is_empty() {
            return Err(BrokerError::Value("Basket has no legs.".into()));
        }
        let otype = if o.order_type.is_empty() { "MARKET".to_string() } else { py_strip(&o.order_type).to_uppercase() };
        let prod = if o.product.is_empty() { "NRML".to_string() } else { py_strip(&o.product).to_uppercase() };
        let inverse = json!("inverse");
        let u_default = json!("U");
        let mut prepared = Vec::with_capacity(raw_legs.len());
        for raw in raw_legs {
            let side = [raw.get("side"), raw.get("action")].into_iter().flatten().find(|v| truthy(v)).unwrap_or(&inverse);
            let txn = side_to_txn(side)?;
            let units = py_int(raw.get("units").unwrap_or(&json!(1)))?.max(1);
            let underlying = match raw.get("underlying").filter(|v| truthy(v)) {
                Some(v) => py_str(v),
                None => o.underlying.clone(),
            };
            let expiry = raw.get("expiry").ok_or_else(|| BrokerError::Other("'expiry'".into()))?;
            let strike = py_float_v(raw.get("strike").ok_or_else(|| BrokerError::Other("'strike'".into()))?)?;
            let kind = raw.get("kind").unwrap_or(&u_default);
            let tsym = match raw.get("trading_symbol") {
                Some(v) if truthy(v) => Some(py_str(v)),
                _ => None,
            };
            let contract = self.resolve_fno_contract(&underlying, expiry, strike, kind, tsym.as_deref())?;
            let lot = match o.unit_multiple.filter(|u| *u != 0) {
                Some(u) => u,
                None if contract.lot_size != 0 => contract.lot_size,
                None => self.cfg.unit_multiple,
            };
            let qty = units * lot;
            let mut limit_px = None;
            if otype == "LIMIT" {
                let entry = match raw.get("entry") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(py_float_v(v)?),
                };
                let Some(entry) = entry.filter(|e| *e > 0.0) else {
                    return Err(BrokerError::Value(format!("Limit order for {} requires a positive price", contract.trading_symbol)));
                };
                let mult = if txn == "BUY" {
                    1.0 + o.limit_buffer_pct / 100.0
                } else {
                    dcore::num::py_max(0.05, 1.0 - o.limit_buffer_pct / 100.0)
                };
                let tick = if contract.tick_size != 0.0 { contract.tick_size } else { 0.05 };
                limit_px = Some(py_round(py_round0((entry * mult) / tick) * tick, 2));
            }
            prepared.push(PreparedOrder {
                trading_symbol: contract.trading_symbol.to_string(),
                exchange: contract.exchange.to_string(),
                segment: contract.segment.to_string(),
                transaction_type: txn,
                quantity: qty,
                units,
                lot_size: lot,
                product: prod.clone(),
                order_type: otype.clone(),
                price: limit_px,
                validity: "DAY",
                strike,
                expiry: as_day(expiry)?,
                option_type: kind_to_option_type(kind)?,
            });
        }
        // Execute BUY legs BEFORE SELL legs so NSE hedged margin applies and a BUY failure prevents naked SELLs.
        prepared.sort_by_key(|p| if p.transaction_type == "BUY" { 0 } else { 1 });
        Ok(prepared)
    }

    /// The orders of a stock trade: shares on the cash segment, or options on one stock. The lot is Groww's own, and an
    /// order that is not whole lots of it is refused, so a wrong lot size here can't change what is bought.
    pub fn prepare_stock_orders(&self, legs: &[StockOrderLeg], product: &str, order_type: &str) -> FeedResult<Vec<ReadyOrder>> {
        let bad = |t: String| Err(BrokerError::Value(t));
        if legs.is_empty() {
            return bad("The order has no legs.".into());
        }
        let otype = py_strip(order_type).to_uppercase();
        if otype != "MARKET" && otype != "LIMIT" {
            return bad(format!("Unsupported order_type {}", misc::util::py_repr_str(order_type)));
        }
        let prod = py_strip(product).to_uppercase();
        let shares = legs[0].contract.is_none();
        if legs.iter().any(|l| l.contract.is_none() != shares) || (shares && legs.len() > 1) {
            return bad("Shares and options go to Groww as separate orders.".into());
        }
        let allowed: &[&str] = if shares { &["CNC", "MIS"] } else { &["NRML", "MIS"] };
        if !allowed.contains(&prod.as_str()) {
            return bad(format!("The product must be {}.", allowed.join(" or ")));
        }
        let mut out = vec![];
        for l in legs {
            let name = py_strip(&l.underlying).to_uppercase();
            if l.quantity <= 0 {
                return bad(format!("The quantity of {name} must be above zero."));
            }
            let txn = if l.buy { "BUY" } else { "SELL" };
            let (contract, option_type) = match &l.contract {
                None => (Arc::new(self.cash_instrument(&name, l.buy)?), "EQ"),
                Some((expiry, strike, call)) => {
                    let opt = if *call { "CE" } else { "PE" };
                    let idx = self.ensure_instruments(None, false)?;
                    let k: FnoKey = (Arc::from(name.as_str()), *expiry, strike_bits(py_round(*strike, 2)), opt);
                    let Some(c) = idx.get(&k).cloned() else {
                        return Err(BrokerError::Broker(format!("Groww's list has no {name} {} {} {opt}.", date_iso(*expiry), format_g(*strike))));
                    };
                    (c, opt)
                }
            };
            let lot = contract.lot_size.max(1);
            if l.quantity % lot != 0 {
                return bad(format!("One lot of {} on Groww is {lot}, and this order is for {}. Nothing was sent.", contract.trading_symbol, l.quantity));
            }
            let mut price = None;
            if otype == "LIMIT" {
                let Some(p) = l.price.filter(|p| p.is_finite() && *p > 0.0) else {
                    return bad(format!("Limit order for {} requires a positive price", contract.trading_symbol));
                };
                let tick = if contract.tick_size > 0.0 { contract.tick_size } else { 0.05 };
                price = Some(py_round(py_round0(p / tick).max(1.0) * tick, 2));
            }
            let mut req = OrderRequest::new(&contract.trading_symbol, l.quantity, txn);
            req.order_type = otype.clone();
            req.product = prod.clone();
            req.exchange = contract.exchange.to_string();
            req.segment = contract.segment.to_string();
            req.price = price;
            let view = json!({"trading_symbol": req.trading_symbol, "exchange": req.exchange, "segment": req.segment, "transaction_type": txn, "quantity": l.quantity,
                "units": l.quantity / lot, "lot_size": lot, "product": prod, "order_type": otype, "price": price, "validity": "DAY", "underlying": name,
                "strike": l.contract.map(|c| c.1), "expiry": l.contract.map(|c| date_iso(c.0)), "option_type": option_type, "tick_size": contract.tick_size});
            out.push(ReadyOrder { req, view });
        }
        out.sort_by_key(|o| if o.req.transaction_type == "BUY" { 0 } else { 1 });
        Ok(out)
    }

    /// A share of Groww's list, on NSE.
    fn cash_instrument(&self, symbol: &str, buy: bool) -> FeedResult<GrowwContract> {
        let today = localize(self.now(), &self.cfg).date_naive();
        let csv_text = self.instruments_csv(today, false)?;
        let mut reader = DictRecords::new(&csv_text);
        while let Some(row) = reader.next_rec() {
            let g = |k: &str| py_strip(row.get(k).unwrap_or("")).to_uppercase();
            if g("segment") != "CASH" || g("exchange") != "NSE" || g("instrument_type").starts_with("ID") || g("trading_symbol") != symbol {
                continue;
            }
            if g(if buy { "buy_allowed" } else { "sell_allowed" }) == "0" {
                return Err(BrokerError::Broker(format!("Groww does not allow {symbol} to be {} now.", if buy { "bought" } else { "sold" })));
            }
            return Ok(GrowwContract {
                exchange: Arc::from("NSE"),
                segment: Arc::from("CASH"),
                trading_symbol: symbol.into(),
                master: None,
                lot_size: 1,
                tick_size: py_float_str(&g("tick_size")).filter(|t| *t > 0.0).unwrap_or(0.05),
            });
        }
        Err(BrokerError::Broker(format!("Groww's list has no share {symbol} on NSE.")))
    }

    /// Margin check of a stock order. Nothing is placed.
    pub fn preview_stock_orders(&self, orders: &[ReadyOrder]) -> FeedResult<Value> {
        let segment = orders.first().map(|o| o.req.segment.as_str()).unwrap_or("FNO");
        let payload: Vec<Value> = orders
            .iter()
            .map(|o| {
                let mut m = json!({"trading_symbol": o.req.trading_symbol, "transaction_type": o.req.transaction_type, "quantity": o.req.quantity, "product": o.req.product,
                    "order_type": o.req.order_type, "exchange": o.req.exchange, "segment": o.req.segment});
                if let Some(p) = o.req.price {
                    m["price"] = json!(p);
                }
                m
            })
            .collect();
        let has_sell = orders.iter().any(|o| o.req.transaction_type == "SELL");
        let product = orders.first().map(|o| o.req.product.as_str()).unwrap_or("");
        self.margin_view(&payload, segment, has_sell, product, orders.iter().map(|o| o.view.clone()).collect())
    }

    /// Places a stock order: BUY legs first, and a failed BUY skips every SELL leg.
    pub fn place_stock_orders(&self, orders: &[ReadyOrder]) -> FeedResult<Value> {
        self.place_each(orders)
    }

    /// Margin check of a basket before it is placed.
    pub fn preview_basket(&self, raw_legs: &[Map<String, Value>], o: &BasketOptions) -> FeedResult<Value> {
        let orders = self.prepare_basket_orders(raw_legs, o)?;
        let margin_payload: Vec<Value> = orders
            .iter()
            .map(|p| {
                let mut m = Map::new();
                m.insert("trading_symbol".into(), json!(p.trading_symbol));
                m.insert("transaction_type".into(), json!(p.transaction_type));
                m.insert("quantity".into(), json!(p.quantity));
                m.insert("product".into(), json!(p.product));
                m.insert("order_type".into(), json!(p.order_type));
                m.insert("exchange".into(), json!(p.exchange));
                if let Some(px) = p.price.filter(|x| *x != 0.0) {
                    m.insert("price".into(), json!(px));
                }
                Value::Object(m)
            })
            .collect();
        let has_sell = orders.iter().any(|p| p.transaction_type == "SELL");
        self.margin_view(&margin_payload, "FNO", has_sell, "", orders.iter().map(PreparedOrder::to_json).collect())
    }

    /// What Groww says the orders need, against what the account has.
    fn margin_view(&self, margin_payload: &[Value], segment: &str, has_sell: bool, product: &str, orders: Vec<Value>) -> FeedResult<Value> {
        let mut required = json!({});
        let mut available = json!({});
        let mut margin_error: Option<String> = None;
        match self.margin_required(margin_payload, segment) {
            Ok(r) => required = r,
            Err(e) if e.is_broker_error() => margin_error = Some(e.to_string()),
            Err(e) => return Err(e),
        }
        match self.user_margin() {
            Ok(a) => available = a,
            Err(e) if e.is_broker_error() => {
                if margin_error.is_none() {
                    margin_error = Some(e.to_string());
                }
            }
            Err(e) => return Err(e),
        }
        let cash = segment == "CASH";
        let empty = Map::new();
        let req = required.as_object().unwrap_or(&empty);
        let mut req_amt: Option<f64> = None;
        let own: &[&str] = match (cash, product) {
            (true, "MIS") => &["total_requirement", "cash_mis_margin_required"],
            (true, _) => &["total_requirement", "cash_cnc_margin_required"],
            _ => &["total_requirement", "total_margin_required"],
        };
        for k in own.iter().copied() {
            if let Some(v) = req.get(k).filter(|v| !v.is_null()) {
                if let Some(x) = py_float(v) {
                    req_amt = Some(x);
                    break;
                }
            }
        }
        if req_amt.is_none() && !req.is_empty() {
            let mut nums = vec![];
            for k in ["span_required", "exposure_required", "option_buy_premium"] {
                if let Some(v) = req.get(k).filter(|v| !v.is_null()) {
                    nums.push(py_float_v(v)?);
                }
            }
            if !nums.is_empty() {
                req_amt = Some(py_sum(nums));
            }
        }
        let avail = available.as_object().unwrap_or(&empty);
        let fno = match avail.get(if cash { "equity_margin_details" } else { "fno_margin_details" }) {
            Some(Value::Object(m)) => m,
            _ => &empty,
        };
        let preferred = if cash {
            if product == "MIS" { "mis_balance_available" } else { "cnc_balance_available" }
        } else if has_sell { "option_sell_balance_available" } else { "option_buy_balance_available" };
        let mut avail_amt: Option<f64> = None;
        for (src, key) in [(fno, preferred), (avail, "clear_cash")] {
            if let Some(v) = src.get(key).filter(|v| !v.is_null()) {
                if let Some(x) = py_float(v) {
                    avail_amt = Some(x);
                    break;
                }
            }
        }
        let clear_cash = avail.get("clear_cash").filter(|v| !v.is_null()).and_then(py_float);
        let mut shortfall: Option<f64> = None;
        let mut sufficient = false;
        let reason: Option<String>;
        if let Some(e) = &margin_error {
            reason = Some(e.clone());
        } else {
            match (req_amt, avail_amt) {
                (Some(r), Some(a)) => {
                    if a + 1e-6 < r {
                        let s = py_round(r - a, 2);
                        shortfall = Some(s);
                        reason = Some(format!(
                            "Insufficient Groww funds: available ₹{} is less than required ₹{} (shortfall ₹{}).",
                            format_fixed(a, ",.2f"),
                            format_fixed(r, ",.2f"),
                            format_fixed(s, ",.2f")
                        ));
                    } else {
                        sufficient = true;
                        shortfall = Some(0.0);
                        reason = None;
                    }
                }
                _ => reason = Some("Groww did not return both required margin and available balance.".into()),
            }
        }
        let g = |k: &str| req.get(k).cloned().unwrap_or(Value::Null);
        let margin_summary = json!({
            "available_amount": avail_amt.map(|a| py_round(a, 2)),
            "required_amount": req_amt.map(|r| py_round(r, 2)),
            "clear_cash": clear_cash.map(|c| py_round(c, 2)),
            "span_required": g("span_required"),
            "exposure_required": g("exposure_required"),
            "option_buy_premium": g("option_buy_premium"),
            "brokerage_and_charges": g("brokerage_and_charges"),
            "sufficient": sufficient,
            "shortfall": shortfall,
            "surplus": match (avail_amt, req_amt) { (Some(a), Some(r)) => Some(py_round(a - r, 2)), _ => None },
            "reason": reason,
        });
        Ok(json!({
            "orders": orders,
            "required_margin": required,
            "user_margin": available,
            "margin_summary": margin_summary,
            "margin_error": margin_error,
        }))
    }

    /// Place a basket: BUY legs first; a failed BUY skips every SELL leg.
    pub fn place_basket(&self, raw_legs: &[Map<String, Value>], o: &BasketOptions) -> FeedResult<Value> {
        let orders: Vec<ReadyOrder> = self
            .prepare_basket_orders(raw_legs, o)?
            .iter()
            .map(|p| {
                let mut req = OrderRequest::new(&p.trading_symbol, p.quantity, p.transaction_type);
                req.order_type = p.order_type.clone();
                req.product = p.product.clone();
                req.exchange = p.exchange.clone();
                req.segment = p.segment.clone();
                req.price = p.price;
                ReadyOrder { req, view: p.to_json() }
            })
            .collect();
        self.place_each(&orders)
    }

    fn place_each(&self, orders: &[ReadyOrder]) -> FeedResult<Value> {
        let mut results: Vec<Value> = vec![];
        let ok_count = |results: &[Value]| results.iter().filter(|r| r["ok"] == json!(true)).count();
        for p in orders.iter().filter(|p| p.req.transaction_type == "BUY") {
            match self.place_order(&p.req) {
                Ok(res) => {
                    let id = res.get("groww_order_id").cloned().unwrap_or(Value::Null);
                    results.push(json!({"order": p.view, "ok": true, "response": res, "groww_order_id": id}));
                }
                Err(err) => {
                    results.push(json!({"order": p.view, "ok": false, "error": err.to_string()}));
                    return Ok(json!({
                        "ok": false,
                        "aborted_before_sell": true,
                        "placed_count": ok_count(&results),
                        "total_count": orders.len(),
                        "error": format!("BUY hedge leg {} failed ({err}); skipped SELL legs for safety.", p.req.trading_symbol),
                        "results": results,
                    }));
                }
            }
        }
        for p in orders.iter().filter(|p| p.req.transaction_type == "SELL") {
            match self.place_order(&p.req) {
                Ok(res) => {
                    let id = res.get("groww_order_id").cloned().unwrap_or(Value::Null);
                    results.push(json!({"order": p.view, "ok": true, "response": res, "groww_order_id": id}));
                }
                Err(err) => results.push(json!({"order": p.view, "ok": false, "error": err.to_string()})),
            }
        }
        let first_error = results.iter().find(|r| r["ok"] != json!(true)).map(|r| r["error"].clone());
        Ok(json!({
            "ok": first_error.is_none(),
            "aborted_before_sell": false,
            "placed_count": ok_count(&results),
            "total_count": orders.len(),
            "error": first_error,
            "results": results,
        }))
    }

    pub fn square_off_position(&self, trading_symbol: &str, quantity: i64, exchange: &str, segment: &str, product: &str) -> FeedResult<Value> {
        if quantity == 0 {
            return Err(BrokerError::Value("Position quantity is already zero.".into()));
        }
        let txn = if quantity > 0 { "SELL" } else { "BUY" };
        let mut req = OrderRequest::new(trading_symbol, quantity.abs(), txn);
        req.exchange = exchange.into();
        req.segment = segment.into();
        req.product = product.into();
        self.place_order(&req)
    }

    /// Live margin, orders, positions and holdings together (account endpoints only).
    pub fn account_snapshot(&self, segment: &str) -> FeedResult<Value> {
        let mut errors: Vec<String> = vec![];
        let mut margin = json!({});
        let mut orders: Vec<Value> = vec![];
        let mut positions: Vec<Value> = vec![];
        let mut holdings: Vec<Value> = vec![];
        let mut note = |name: &str, e: BrokerError| -> FeedResult<()> {
            if e.is_token_expired() {
                return Err(e);
            }
            errors.push(format!("{name}: {e}"));
            Ok(())
        };
        match self.user_margin() {
            Ok(v) => margin = v,
            Err(e) => note("margin", e)?,
        }
        match self.list_orders(segment, 0, 100) {
            Ok(v) => orders = v,
            Err(e) => note("orders", e)?,
        }
        match self.list_positions(segment) {
            Ok(v) => positions = v,
            Err(e) => note("positions", e)?,
        }
        match self.list_holdings() {
            Ok(v) => holdings = v,
            Err(e) => note("holdings", e)?,
        }
        Ok(json!({
            "status": self.status(),
            "margin": margin,
            "orders": orders,
            "positions": positions,
            "holdings": holdings,
            "errors": errors,
        }))
    }
}
