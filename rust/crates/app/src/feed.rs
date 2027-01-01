//! The live broker feed as the desk uses it. Python's DeskState duck-types its feed (`hasattr(feed, ...)`);
//! here that is [`DeskFeed`]: every optional ability answers `None` when the feed lacks it. The Indstocks feed
//! (all of whose calls are `&self`, so the desk never waits on a network call to read ticks) implements it
//! directly; any other [`BrokerFeed`] goes through [`BoxedFeed`].

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use chrono::NaiveDate;
use dcore::{ChainFrame, Dt, Kind, Settings};
use feeds::feeds::{BrokerError, BrokerFeed, ChainExtra, DayBar, FeedResult, IndstocksFeed, IndstocksHttp, IndstocksOptions, InstrumentRef, Sleeper, Tick, UreqIndstocksHttp};
use parking_lot::Mutex;
use serde_json::{Map, Value};
use store::history_days::BrokerGet;

/// `feed._fno_contracts`: (expiry, strike key, kind) -> the contract (its `id` and `rest_code`, as JSON).
pub type FnoMap = HashMap<(NaiveDate, i64, Kind), Value>;

pub trait DeskFeed: Send + Sync {
    fn name(&self) -> String;
    fn fetch_frame(&self, now: &Dt) -> FeedResult<ChainFrame>;
    fn supports_live_stream(&self) -> bool {
        false
    }
    fn status(&self) -> Value;
    fn search_instruments(&self, _query: &str, _limit: usize) -> FeedResult<Vec<Value>> {
        Ok(vec![])
    }
    fn fetch_quote(&self, _instrument: &Value) -> FeedResult<Value> {
        Err(BrokerError::NotImplemented(format!("{}: live quote lookup is not implemented", self.name())))
    }
    /// Many quotes in few calls, in their order; `Ok(None)`: this feed takes them one by one.
    fn fetch_quotes(&self, _instruments: &[Value]) -> FeedResult<Option<Vec<Option<Value>>>> {
        Ok(None)
    }
    /// `fetch_day_bar()`: None when the feed cannot give one.
    fn fetch_day_bar(&self) -> FeedResult<Option<DayBar>> {
        Ok(None)
    }
    fn watch(&self, _instruments: &[Value]) {}
    /// `live_ticks()`: the latest ticks by instrument id, as dicts.
    fn live_ticks(&self) -> HashMap<String, Value> {
        HashMap::new()
    }
    fn close(&self) {}

    // ---- optional abilities (Python's hasattr checks) ----
    /// `feed.token_status()`
    fn token_status(&self) -> Option<String> {
        None
    }
    /// `feed.is_token_expired()`
    fn is_token_expired(&self) -> Option<bool> {
        None
    }
    /// `feed.ensure_instruments(now)`
    fn ensure_instruments(&self, _now: &Dt) -> Option<FeedResult<()>> {
        None
    }
    /// `hasattr(feed, "start_stream")`
    fn has_start_stream(&self) -> bool {
        false
    }
    fn start_stream(&self) {}
    /// `str(getattr(feed, "underlying_id", ""))`
    fn underlying_id(&self) -> String {
        String::new()
    }
    /// `getattr(feed, "_vix_id", "")`
    fn vix_id(&self) -> String {
        String::new()
    }
    /// `getattr(feed, "_fut_id", "")`
    fn fut_id(&self) -> String {
        String::new()
    }
    /// `getattr(feed, "_fno_contracts", {})`
    fn fno_contracts(&self) -> Option<Arc<FnoMap>> {
        None
    }
    /// `feed.extra_expiries` (None: the feed has no such attribute)
    fn extra_expiries(&self) -> Option<BTreeSet<NaiveDate>> {
        None
    }
    fn set_extra_expiries(&self, _wanted: BTreeSet<NaiveDate>) {}
    /// What the broker sent about an expiry's chain besides the frame (far strikes, previous closes), for the page.
    fn chain_extra(&self, _expiry: NaiveDate) -> Option<Arc<ChainExtra>> {
        None
    }
    /// Units in one lot of the index's options of an expiry, by the exchange's contract list.
    fn lot_of(&self, _expiry: NaiveDate) -> Option<f64> {
        None
    }
    /// `feed.available_expiries(now)`
    fn available_expiries(&self, _now: &Dt) -> Option<FeedResult<Vec<NaiveDate>>> {
        None
    }
    /// `feed.fetch_indices()`
    fn fetch_indices(&self) -> Option<FeedResult<Vec<Value>>> {
        None
    }
    /// `feed._last_error = text` where the feed has that attribute.
    fn set_last_error(&self, _text: &str) {}
    /// The INDstocks REST endpoints (`feed._get`), when this is the INDstocks feed.
    fn broker_get(&self) -> Option<Arc<dyn BrokerGet + Send + Sync>> {
        None
    }
    /// `feed.expiries` when it is an int.
    fn expiries(&self) -> Option<i64> {
        None
    }
    /// Every stock with running NSE options (None: this feed cannot list them).
    fn fno_stocks(&self) -> Option<FeedResult<Vec<feeds::stock_chain::FnoStock>>> {
        None
    }
    /// One F&O stock's option chain as the page shows it (None: this feed cannot fetch stock chains).
    fn stock_chain(&self, _symbol: &str, _expiry: Option<NaiveDate>, _each_side: i64) -> Option<FeedResult<Value>> {
        None
    }
    fn set_expiries(&self, _n: i64) {}
}

fn tick_map(ticks: HashMap<String, Arc<Tick>>) -> HashMap<String, Value> {
    ticks.into_iter().map(|(k, t)| (k, t.to_json())).collect()
}

/// The Indstocks feed with the transport the desk created it with (for `_get`).
pub struct IndDesk {
    pub feed: IndstocksFeed,
    get: Arc<IndGet>,
    fno: Mutex<Option<(usize, Arc<FnoMap>)>>,
}

impl IndDesk {
    pub fn new(feed: IndstocksFeed, base_url: &str, http: Arc<dyn IndstocksHttp>, sleep: Sleeper) -> IndDesk {
        let get = Arc::new(IndGet { feed: feed.clone(), base_url: base_url.to_string(), http, sleep });
        IndDesk { feed, get, fno: Mutex::new(None) }
    }
}

/// `feed._get(path, params, timeout).json()` of the Indstocks feed. (The feed's own `_get` is private; this
/// repeats it over the same transport. It cannot mark the feed's token as rejected on a 401/403.)
pub struct IndGet {
    pub feed: IndstocksFeed,
    pub base_url: String,
    pub http: Arc<dyn IndstocksHttp>,
    pub sleep: Sleeper,
}

impl BrokerGet for IndGet {
    fn get_json(&self, path: &str, params: &[(&str, String)], timeout: f64) -> Result<Value, String> {
        let status = self.feed.token_status(None);
        if status == "missing" {
            return Err("Indstocks access token is missing. Enter today's token in Broker settings.".into());
        }
        if status == "expired" {
            return Err("Indstocks access token has expired (tokens expire daily at 07:00 IST). Please enter today's new token in Broker settings.".into());
        }
        let headers = vec![("Authorization".to_string(), self.feed.token())];
        let pairs: Vec<(String, Value)> = params.iter().map(|(k, v)| (k.to_string(), Value::String(v.clone()))).collect();
        let url = format!("{}{}", self.base_url, path);
        let r = IndstocksFeed::RATE_LIMIT_RETRIES;
        let mut resp = None;
        for wait in [Some(r[0]), Some(r[1]), Some(r[2]), None] {
            let got = self.http.get(&url, &headers, &pairs, timeout)?;
            let status = got.status;
            let asked = match got.header("Retry-After") {
                Some(h) if !h.is_empty() => misc::util::py_float_str(h).unwrap_or(0.0),
                _ => 0.0,
            };
            resp = Some(got);
            let Some(wait) = wait else { break };
            if status != 429 {
                break;
            }
            (self.sleep)(wait.max(asked).min(10.0));
        }
        let resp = resp.expect("one call at least");
        if resp.status == 401 || resp.status == 403 {
            return Err("Indstocks rejected the token (401/403). Tokens expire daily at 07:00 IST — enter a fresh token.".into());
        }
        if resp.status != 200 {
            let text: String = resp.text().chars().take(200).collect();
            return Err(format!("Indstocks {path} failed: HTTP {} {text}", resp.status));
        }
        resp.parse_json()
    }
}

impl DeskFeed for IndDesk {
    fn name(&self) -> String {
        IndstocksFeed::NAME.to_string()
    }
    fn fetch_frame(&self, now: &Dt) -> FeedResult<ChainFrame> {
        self.feed.fetch_chain(now)
    }
    fn supports_live_stream(&self) -> bool {
        true
    }
    fn status(&self) -> Value {
        self.feed.status_json()
    }
    fn search_instruments(&self, query: &str, limit: usize) -> FeedResult<Vec<Value>> {
        // with the lot size, which the order box needs for a stock's or another index's option
        Ok(self
            .feed
            .search(query, limit)?
            .iter()
            .map(|i| {
                let mut row = i.to_json();
                if let feeds::feeds::Instrument::Master(m) = &**i {
                    if let Some(lot) = m.lot_size {
                        row.insert("lot_size".into(), serde_json::json!(lot));
                    }
                }
                Value::Object(row)
            })
            .collect())
    }
    fn fetch_quote(&self, instrument: &Value) -> FeedResult<Value> {
        self.feed.quote(&InstrumentRef::from_value(instrument))
    }
    fn fetch_quotes(&self, instruments: &[Value]) -> FeedResult<Option<Vec<Option<Value>>>> {
        let refs: Vec<InstrumentRef> = instruments.iter().map(InstrumentRef::from_value).collect();
        self.feed.quotes(&refs).map(Some)
    }
    fn fetch_day_bar(&self) -> FeedResult<Option<DayBar>> {
        self.feed.day_bar()
    }
    fn watch(&self, instruments: &[Value]) {
        let refs: Vec<InstrumentRef> = instruments.iter().map(InstrumentRef::from_value).collect();
        self.feed.watch_refs(&refs);
    }
    fn live_ticks(&self) -> HashMap<String, Value> {
        tick_map(self.feed.ticks())
    }
    fn close(&self) {
        self.feed.stop_stream();
    }
    fn token_status(&self) -> Option<String> {
        Some(self.feed.token_status(None).to_string())
    }
    fn is_token_expired(&self) -> Option<bool> {
        Some(self.feed.is_token_expired(None))
    }
    fn ensure_instruments(&self, now: &Dt) -> Option<FeedResult<()>> {
        Some(self.feed.ensure_instruments(Some(now)))
    }
    fn has_start_stream(&self) -> bool {
        true
    }
    fn start_stream(&self) {
        self.feed.start_stream();
    }
    fn underlying_id(&self) -> String {
        self.feed.underlying_id().to_string()
    }
    fn vix_id(&self) -> String {
        self.feed.vix_id().unwrap_or_default()
    }
    fn fut_id(&self) -> String {
        self.feed.fut_id().unwrap_or_default()
    }
    fn fno_contracts(&self) -> Option<Arc<FnoMap>> {
        let raw = self.feed.fno_contracts();
        let key = Arc::as_ptr(&raw) as usize;
        let mut cache = self.fno.lock();
        if let Some((k, m)) = cache.as_ref() {
            if *k == key {
                return Some(m.clone());
            }
        }
        let map: FnoMap = raw.iter().map(|(k, inst)| (*k, Value::Object(inst.to_json()))).collect();
        let map = Arc::new(map);
        *cache = Some((key, map.clone()));
        Some(map)
    }
    fn extra_expiries(&self) -> Option<BTreeSet<NaiveDate>> {
        Some(self.feed.extra_expiries())
    }
    fn set_extra_expiries(&self, wanted: BTreeSet<NaiveDate>) {
        self.feed.set_extra_expiries(wanted);
    }
    fn chain_extra(&self, expiry: NaiveDate) -> Option<Arc<ChainExtra>> {
        self.feed.chain_extra(expiry)
    }
    fn lot_of(&self, expiry: NaiveDate) -> Option<f64> {
        self.feed.lot_of(expiry)
    }
    fn available_expiries(&self, now: &Dt) -> Option<FeedResult<Vec<NaiveDate>>> {
        Some(self.feed.available_expiries(now))
    }
    fn fetch_indices(&self) -> Option<FeedResult<Vec<Value>>> {
        Some(self.feed.fetch_indices())
    }
    fn broker_get(&self) -> Option<Arc<dyn BrokerGet + Send + Sync>> {
        Some(self.get.clone() as Arc<dyn BrokerGet + Send + Sync>)
    }
    fn fno_stocks(&self) -> Option<FeedResult<Vec<feeds::stock_chain::FnoStock>>> {
        Some(self.feed.fno_stocks())
    }
    fn stock_chain(&self, symbol: &str, expiry: Option<NaiveDate>, each_side: i64) -> Option<FeedResult<Value>> {
        Some(self.feed.stock_chain(symbol, expiry, each_side))
    }
}

/// Any other [`BrokerFeed`] (the unwired Kite and Groww adapters): its calls take turns.
pub struct BoxedFeed {
    pub feed: Mutex<Box<dyn BrokerFeed>>,
    name: String,
    stream: bool,
}

impl BoxedFeed {
    pub fn new(feed: Box<dyn BrokerFeed>) -> BoxedFeed {
        let name = feed.name().to_string();
        let stream = feed.supports_live_stream();
        BoxedFeed { feed: Mutex::new(feed), name, stream }
    }
}

impl DeskFeed for BoxedFeed {
    fn name(&self) -> String {
        self.name.clone()
    }
    fn fetch_frame(&self, now: &Dt) -> FeedResult<ChainFrame> {
        self.feed.lock().fetch_frame(now)
    }
    fn supports_live_stream(&self) -> bool {
        self.stream
    }
    fn status(&self) -> Value {
        self.feed.lock().status()
    }
    fn search_instruments(&self, query: &str, limit: usize) -> FeedResult<Vec<Value>> {
        self.feed.lock().search_instruments(query, limit)
    }
    fn fetch_quote(&self, instrument: &Value) -> FeedResult<Value> {
        self.feed.lock().fetch_quote(&InstrumentRef::from_value(instrument))
    }
    fn fetch_day_bar(&self) -> FeedResult<Option<DayBar>> {
        self.feed.lock().fetch_day_bar()
    }
    fn watch(&self, instruments: &[Value]) {
        let refs: Vec<InstrumentRef> = instruments.iter().map(InstrumentRef::from_value).collect();
        self.feed.lock().watch(&refs);
    }
    fn live_ticks(&self) -> HashMap<String, Value> {
        tick_map(self.feed.lock().live_ticks())
    }
    fn close(&self) {
        self.feed.lock().close();
    }
}

/// What the desk's `feed_factory` is called with (Python: broker, credentials=, cfg=, on_tick=, token_set_at=).
pub struct FeedRequest<'a> {
    pub broker: &'a str,
    pub credentials: &'a Map<String, Value>,
    pub cfg: &'a Settings,
    /// The desk's tick callback (Python passes `on_tick=self._on_live_tick` except for unimplemented brokers).
    pub on_tick: Option<Arc<dyn Fn(&Value) + Send + Sync>>,
    pub token_set_at: Option<Dt>,
}

pub type FeedFactory = Arc<dyn Fn(&FeedRequest) -> FeedResult<Arc<dyn DeskFeed>> + Send + Sync>;

/// Strikes each side on the page's option chain (the most INDstocks sends).
pub const CHAIN_DISPLAY_EACH_SIDE: i64 = 50;

/// `create_broker_feed`: the real broker feeds.
pub fn default_feed_factory() -> FeedFactory {
    Arc::new(|req: &FeedRequest| {
        let mut opts = IndstocksOptions { token_set_at: req.token_set_at, display_each_side: CHAIN_DISPLAY_EACH_SIDE, ..Default::default() };
        if let Some(cb) = req.on_tick.clone() {
            opts.on_tick = Some(Arc::new(move |t: &Tick| cb(&t.to_json())));
        }
        let http: Arc<dyn IndstocksHttp> = Arc::new(UreqIndstocksHttp);
        opts.http_get = Some(http.clone());
        let sleep: Sleeper = Arc::new(|s: f64| std::thread::sleep(std::time::Duration::from_secs_f64(s.max(0.0))));
        opts.sleep = Some(sleep.clone());
        let base = opts.base_url.clone();
        let feed = feeds::feeds::create_broker_feed(req.broker, Some(req.credentials), req.cfg, opts)?;
        if let Some(ind) = feed.as_indstocks() {
            return Ok(Arc::new(IndDesk::new(ind.clone(), &base, http, sleep)) as Arc<dyn DeskFeed>);
        }
        Ok(Arc::new(BoxedFeed::new(feed)) as Arc<dyn DeskFeed>)
    })
}

/// The desk's feed as `opening_auto` reads it.
pub struct OpeningFeed {
    pub feed: Arc<dyn DeskFeed>,
    get: Option<Arc<dyn BrokerGet + Send + Sync>>,
    /// How many expiries the opening model asked for (0: the feed's own default), on a feed that fetches later
    /// expiries only when asked (INDstocks: its `extra_expiries`).
    want: Mutex<i64>,
}

impl OpeningFeed {
    pub fn new(feed: Arc<dyn DeskFeed>) -> OpeningFeed {
        let get = feed.broker_get();
        OpeningFeed { feed, get, want: Mutex::new(0) }
    }

    /// The chain with the first `n` running expiries: the later ones are added to the feed's extra expiries for
    /// this one fetch, then taken off again (what the live page asked for stays).
    fn fetch_with_expiries(&self, now: &Dt, n: i64) -> FeedResult<ChainFrame> {
        let (Some(before), Some(Ok(running))) = (self.feed.extra_expiries(), self.feed.available_expiries(now)) else {
            return self.feed.fetch_frame(now);
        };
        let added: BTreeSet<NaiveDate> =
            running.into_iter().take(n.max(0) as usize).filter(|e| !before.contains(e)).collect();
        if added.is_empty() {
            return self.feed.fetch_frame(now);
        }
        self.feed.set_extra_expiries(before.union(&added).cloned().collect());
        let out = self.feed.fetch_frame(now);
        let now_extra = self.feed.extra_expiries().unwrap_or_default();
        self.feed.set_extra_expiries(now_extra.into_iter().filter(|e| !added.contains(e) || before.contains(e)).collect());
        out
    }
}

fn py_err(e: BrokerError) -> opening::util::PyErr {
    opening::util::PyErr::new(e.class_name(), e.message())
}

impl opening::opening_auto::LiveFeed for OpeningFeed {
    fn fetch_frame(&self, now: &Dt) -> opening::util::PyResult<ChainFrame> {
        let want = *self.want.lock();
        if want > 0 && self.feed.expiries().is_none() {
            return self.fetch_with_expiries(now, want).map_err(py_err);
        }
        self.feed.fetch_frame(now).map_err(py_err)
    }
    fn expiries(&self) -> Option<i64> {
        // A feed with a settable count says it; one that adds later expiries on request (INDstocks) reports what
        // the model asked for, so `fetch_live` can ask for more than the nearest two.
        self.feed.expiries().or_else(|| self.feed.extra_expiries().map(|_| *self.want.lock()))
    }
    fn set_expiries(&self, n: i64) {
        if self.feed.expiries().is_some() {
            self.feed.set_expiries(n)
        } else {
            *self.want.lock() = n;
        }
    }
    fn fut_id(&self) -> Option<String> {
        let f = self.feed.fut_id();
        if f.is_empty() {
            None
        } else {
            Some(f)
        }
    }
    fn fetch_quote(&self, code: &str) -> Option<opening::util::PyResult<Value>> {
        Some(self.feed.fetch_quote(&Value::String(code.to_string())).map_err(py_err))
    }
    fn broker(&self) -> Option<&dyn BrokerGet> {
        self.get.as_deref().map(|g| g as &dyn BrokerGet)
    }
}
