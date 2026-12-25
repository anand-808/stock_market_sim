//! Real past days for the History tab: fetch on demand, label, and keep the last few trading days
//! (history_days.py).
//!
//! * NSE's end-of-day F&O file ("bhavcopy") gives the closing option chain of any trading day (UDiFF from
//!   July 2024, the older CSV before that).
//! * NSE's daily index file gives Nifty 50 and India VIX open and close for a day.
//! * INDstocks gives 5-minute candles for the Nifty index, India VIX and option contracts; candles carry no OI,
//!   so intraday snapshots use the previous day's closing OI from NSE.
//!
//! Whatever is not available for a day is left out and reported, never estimated. The last
//! `Settings.history_recent_days` trading days stay and roll forward; any other day stays until the next day;
//! Keep pins a day until the user deletes it.

use crate::telemetry::{skey, weekday_name, TelemetryStore};
use crate::util::{dict_reader, dict_reader_with, py_float, py_str, Result, StoreError};
use chrono::{Datelike, Duration, NaiveDate};
use dcore::clock::{date_iso, from_timestamp, next_operating_day, now_local, previous_trading_days, session_bounds, Dt, Holidays};
use dcore::model::{ChainFrame, ChainRow, Kind};
use dcore::num::py_max;
use dcore::Settings;
use indexmap::IndexMap;
use rusqlite::params;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

pub const NSE_UDIFF_URL: &str = "https://nsearchives.nseindia.com/content/fo/BhavCopy_NSE_FO_0_0_0_{ymd}_F_0000.csv.zip";
pub const NSE_OLD_URL: &str =
    "https://nsearchives.nseindia.com/content/historical/DERIVATIVES/{yyyy}/{mon}/fo{dd}{mon}{yyyy}bhav.csv.zip";
pub const NSE_INDEX_URL: &str = "https://nsearchives.nseindia.com/content/indices/ind_close_all_{dmy}.csv";
/// NSE's first UDiFF F&O file; older days use the old format.
pub fn udiff_from() -> NaiveDate {
    NaiveDate::from_ymd_opt(2024, 7, 8).unwrap()
}
/// NSE stalls on unusual agents.
pub const NSE_HEADERS: [(&str, &str); 2] = [("User-Agent", "Mozilla/5.0"), ("Accept", "*/*")];

pub const NIFTY_CODE: &str = "NIDX_40000001";
pub const VIX_CODE: &str = "NIDX_40000107";
/// INDstocks: scrip codes per live-candle request.
pub const LIVE_BATCH: usize = 5;
/// INDstocks: trading symbols per expired-candle request.
pub const EXPIRED_BATCH: usize = 50;
pub const SOURCE_INTRADAY: &str = "fetched:indstocks";
pub const SOURCE_EOD: &str = "fetched:nse";

/// `http_get(url)`: the body, None when there is no file (404), Err for other failures.
pub type HttpGet<'a> = &'a dyn Fn(&str) -> std::result::Result<Option<Vec<u8>>, String>;

// ---- NSE -------------------------------------------------------------------------------------

static NSE_AGENT: once_cell::sync::Lazy<ureq::Agent> = once_cell::sync::Lazy::new(|| ureq::AgentBuilder::new().build());

/// Download one NSE archive file; None when NSE has no file for that day (404).
pub fn nse_get_timeout(url: &str, timeout: f64) -> std::result::Result<Option<Vec<u8>>, String> {
    let mut req = NSE_AGENT.get(url).timeout(std::time::Duration::from_secs_f64(timeout));
    for (k, v) in NSE_HEADERS {
        req = req.set(k, v);
    }
    match req.call() {
        Ok(resp) => {
            use std::io::Read;
            let mut buf = vec![];
            resp.into_reader().read_to_end(&mut buf).map_err(|e| e.to_string())?;
            Ok(Some(buf))
        }
        Err(ureq::Error::Status(404, _)) => Ok(None),
        Err(ureq::Error::Status(code, r)) => Err(format!("HTTP Error {code}: {}", r.status_text())),
        Err(e) => Err(e.to_string()),
    }
}

/// `nse_get(url)` with its default 20-second timeout.
pub fn nse_get(url: &str) -> std::result::Result<Option<Vec<u8>>, String> {
    nse_get_timeout(url, 20.0)
}

/// One Nifty option's closing line from NSE's end-of-day file.
#[derive(Clone, Debug, PartialEq)]
pub struct EodRow {
    pub expiry: NaiveDate,
    pub strike: f64,
    pub kind: Kind,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
    pub oi: f64,
    pub underlying: f64,
}

impl EodRow {
    pub fn to_json(&self) -> Value {
        let f = dcore::pyjson::fnum;
        json!({"expiry": date_iso(self.expiry), "strike": self.strike, "kind": self.kind.value(), "open": f(self.open),
               "high": f(self.high), "low": f(self.low), "close": f(self.close), "volume": f(self.volume),
               "oi": f(self.oi), "underlying": f(self.underlying)})
    }
}

/// `_num(text)`: `float(str(text).strip().replace(",", ""))`, NaN when that fails.
fn num_text(text: Option<&str>) -> f64 {
    match text {
        None => f64::NAN,
        Some(t) => py_float(&t.trim().replace(',', "")).unwrap_or(f64::NAN),
    }
}

/// `_num(value)` of a JSON value.
pub fn num_value(v: Option<&Value>) -> f64 {
    match v {
        None | Some(Value::Null) => f64::NAN,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => num_text(Some(s)),
        Some(other) => num_text(Some(&py_str(other))),
    }
}

fn kind_of(option_type: Option<&str>) -> Option<Kind> {
    match option_type.unwrap_or("None").trim().to_uppercase().as_str() {
        "CE" => Some(Kind::Upper),
        "PE" => Some(Kind::Lower),
        _ => None,
    }
}

fn kind_value(v: Option<&Value>) -> Option<Kind> {
    match v {
        Some(Value::String(s)) => kind_of(Some(s)),
        Some(other) => kind_of(Some(&py_str(other))),
        None => None,
    }
}

/// Option rows for one underlying from either NSE file format (zip or plain CSV).
pub fn parse_bhavcopy(raw: &[u8], underlying: &str) -> std::result::Result<Vec<EodRow>, String> {
    let owned;
    let raw = if raw.starts_with(b"PK") {
        owned = crate::util::zip_first_member(raw)?;
        &owned[..]
    } else {
        raw
    };
    let text = String::from_utf8_lossy(raw);
    let (fields, rows) = dict_reader_with(&text, |h| h.trim().to_string());
    let udiff = fields.iter().any(|f| f == "TckrSymb");
    let mut out = vec![];
    for r in rows {
        let g = |k: &str| r.get(k).and_then(|v| v.as_deref());
        let (expiry, side, close, settle, open, high, low, volume, oi, underlying_px, strike);
        if udiff {
            if g("TckrSymb") != Some(underlying) || g("FinInstrmTp") != Some("IDO") {
                continue;
            }
            let x = g("XpryDt").ok_or("'NoneType' object has no attribute 'strip'")?.trim();
            expiry = dcore::clock::parse_date(x).filter(|_| x.len() == 10).ok_or_else(|| format!("Invalid isoformat string: '{x}'"))?;
            side = g("OptnTp");
            close = num_text(g("ClsPric"));
            settle = num_text(g("SttlmPric"));
            open = num_text(g("OpnPric"));
            high = num_text(g("HghPric"));
            low = num_text(g("LwPric"));
            volume = num_text(g("TtlTradgVol"));
            oi = num_text(g("OpnIntrst"));
            underlying_px = num_text(g("UndrlygPric"));
            strike = num_text(g("StrkPric"));
        } else {
            if g("SYMBOL").unwrap_or("").trim() != underlying || g("INSTRUMENT").unwrap_or("").trim() != "OPTIDX" {
                continue;
            }
            let x = g("EXPIRY_DT").ok_or("'EXPIRY_DT'")?.trim();
            expiry = crate::telemetry::strptime_date(x, "%d-%b-%Y")
                .ok_or_else(|| format!("time data '{x}' does not match format '%d-%b-%Y'"))?;
            side = g("OPTION_TYP");
            close = num_text(g("CLOSE"));
            settle = num_text(g("SETTLE_PR"));
            open = num_text(g("OPEN"));
            high = num_text(g("HIGH"));
            low = num_text(g("LOW"));
            volume = num_text(g("CONTRACTS"));
            oi = num_text(g("OPEN_INT"));
            underlying_px = f64::NAN;
            strike = num_text(g("STRIKE_PR"));
        }
        let Some(kind) = kind_of(side) else { continue };
        if !strike.is_finite() {
            continue;
        }
        // An untraded contract shows 0 as its close; NSE's settlement price is the official mark then.
        let price = if close > 0.0 { close } else { settle };
        out.push(EodRow { expiry, strike, kind, open, high, low, close: price, volume, oi, underlying: underlying_px });
    }
    Ok(out)
}

fn month_abbr(day: NaiveDate) -> String {
    day.format("%b").to_string().to_uppercase()
}

/// NSE's closing option chain for a day, or None if NSE has no file (holiday, or not out yet).
pub fn nse_bhavcopy(day: NaiveDate, http_get: HttpGet) -> std::result::Result<Option<Vec<EodRow>>, String> {
    let mut urls = vec![];
    if day >= udiff_from() {
        urls.push(NSE_UDIFF_URL.replace("{ymd}", &day.format("%Y%m%d").to_string()));
    }
    let mon = month_abbr(day);
    urls.push(
        NSE_OLD_URL.replace("{yyyy}", &day.year().to_string()).replace("{mon}", &mon).replace("{dd}", &day.format("%d").to_string()),
    );
    for url in urls {
        let raw = match http_get(&url)? {
            Some(r) if !r.is_empty() => r,
            _ => continue,
        };
        match parse_bhavcopy(&raw, dcore::underlyings::active().fo_symbol) {
            Err(err) => {
                log::warn!("NSE file {url} could not be read: {err}");
                continue;
            }
            Ok(rows) if !rows.is_empty() => return Ok(Some(rows)),
            Ok(_) => {}
        }
    }
    Ok(None)
}

/// One index's day from NSE's index file.
#[derive(Clone, Debug, PartialEq)]
pub struct IndexDay {
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub prev_close: f64,
}

/// `nse_index_close`: Nifty 50 and India VIX (either may be absent).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IndexClose {
    pub nifty: Option<IndexDay>,
    pub vix: Option<IndexDay>,
}

impl IndexClose {
    pub fn is_empty(&self) -> bool {
        self.nifty.is_none() && self.vix.is_none()
    }

    pub fn to_json(&self) -> Value {
        let f = dcore::pyjson::fnum;
        let one = |d: &IndexDay| {
            json!({"open": f(d.open), "high": f(d.high), "low": f(d.low), "close": f(d.close), "prev_close": f(d.prev_close)})
        };
        let mut m = Map::new();
        if let Some(n) = &self.nifty {
            m.insert("nifty".into(), one(n));
        }
        if let Some(v) = &self.vix {
            m.insert("vix".into(), one(v));
        }
        Value::Object(m)
    }
}

/// Nifty 50 and India VIX open, high, low, close and previous close for a day from NSE's daily index file
/// (empty when absent). The previous close is the close less NSE's points change.
pub fn nse_index_close(day: NaiveDate, http_get: HttpGet) -> std::result::Result<IndexClose, String> {
    let raw = match http_get(&NSE_INDEX_URL.replace("{dmy}", &day.format("%d%m%Y").to_string()))? {
        Some(r) if !r.is_empty() => r,
        _ => return Ok(IndexClose::default()),
    };
    let text = String::from_utf8_lossy(&raw);
    let mut out = IndexClose::default();
    for r in dict_reader(&text).1 {
        let g = |k: &str| r.get(k).and_then(|v| v.as_deref());
        let name = g("Index Name").unwrap_or("").trim().to_uppercase();
        let slot = match name.as_str() {
            // the desk's index: "NIFTY 50", or "NIFTY BANK" for Bank Nifty
            n if n == dcore::underlyings::active().name => &mut out.nifty,
            "INDIA VIX" => &mut out.vix,
            _ => continue,
        };
        let (close, change) = (num_text(g("Closing Index Value")), num_text(g("Points Change")));
        *slot = Some(IndexDay {
            open: num_text(g("Open Index Value")),
            high: num_text(g("High Index Value")),
            low: num_text(g("Low Index Value")),
            close,
            prev_close: if close.is_finite() && change.is_finite() { close - change } else { f64::NAN },
        });
    }
    Ok(out)
}

// ---- INDstocks -------------------------------------------------------------------------------

/// The broker call the history endpoints need: the logged-in INDstocks feed's `_get(path, params, timeout)`
/// answered as JSON. Implemented by the feed crate; tests pass fakes.
pub trait BrokerGet {
    fn get_json(&self, path: &str, params: &[(&str, String)], timeout: f64) -> std::result::Result<Value, String>;
}

/// Candles by code or trading symbol, in the order the broker sent them.
pub type Candles = IndexMap<String, Vec<Value>>;
/// (strike, kind) -> how to ask for its candles, in the broker's order.
pub type Contracts = IndexMap<(i64, Kind), (f64, String)>;

/// The INDstocks history endpoints, through the desk's logged-in feed.
pub struct IndstocksHistory<'a> {
    pub feed: &'a dyn BrokerGet,
    pub cfg: &'a Settings,
}

/// The calls `option_fetch` makes on the history endpoints (so tests can stand in for them).
pub trait HistorySource {
    fn json(&self, path: &str, params: &[(&str, String)]) -> std::result::Result<Value, String>;
    fn contracts(&self, expiry: NaiveDate, today: NaiveDate) -> std::result::Result<Contracts, String>;
    fn expired_candles(&self, symbols: &[String], day: NaiveDate, interval: i64) -> std::result::Result<Candles, String>;
}

impl<'a> IndstocksHistory<'a> {
    pub fn new(feed: &'a dyn BrokerGet, cfg: &'a Settings) -> Self {
        IndstocksHistory { feed, cfg }
    }

    fn get(&self, path: &str, params: &[(&str, String)]) -> std::result::Result<Value, String> {
        self.feed.get_json(path, params, 45.0)
    }

    fn window(&self, day: NaiveDate) -> (i64, i64) {
        let (open_dt, close_dt) = session_bounds(day, self.cfg);
        (open_dt.timestamp() * 1000, (close_dt + Duration::minutes(1)).timestamp() * 1000)
    }

    fn candles_of(payload: &Value, out: &mut Candles) -> std::result::Result<(), String> {
        let data = match payload.get("data") {
            None | Some(Value::Null) => return Ok(()),
            Some(Value::Object(m)) => m,
            Some(v) if !dcore::pyjson::truthy(v) => return Ok(()),
            Some(_) => return Err("'list' object has no attribute 'items'".into()),
        };
        for (key, value) in data {
            let candles = match value.get("candles") {
                Some(Value::Array(a)) => a.clone(),
                _ => vec![],
            };
            out.insert(key.clone(), candles);
        }
        Ok(())
    }

    pub fn candles(&self, codes: &[String], day: NaiveDate, interval: i64) -> std::result::Result<Candles, String> {
        let (start, end) = self.window(day);
        let mut out = Candles::new();
        for batch in codes.chunks(LIVE_BATCH) {
            let payload = self.get(
                &format!("/market/historical/{interval}minute"),
                &[("scrip-codes", batch.join(",")), ("start_time", start.to_string()), ("end_time", end.to_string())],
            )?;
            Self::candles_of(&payload, &mut out)?;
        }
        Ok(out)
    }

    /// One-minute candles of live contracts and shares over some days, by code, as the catch-up after a gap reads them
    /// (`dcore::gaps`). A day the broker has nothing for is simply empty.
    pub fn minutes(&self, codes: &[String], days: &[NaiveDate]) -> std::result::Result<IndexMap<String, dcore::gaps::Minutes>, String> {
        let mut out: IndexMap<String, dcore::gaps::Minutes> = IndexMap::new();
        for day in days {
            for (code, rows) in self.candles(codes, *day, 1)? {
                let m = out.entry(code).or_default();
                for c in rows {
                    let f = |k: &str| c.get(k).and_then(|v| v.as_f64().or_else(|| py_float(&py_str(v)))).filter(|x| x.is_finite() && *x > 0.0);
                    let Some((ts, close)) = c.get("ts").and_then(crate::chart_data::py_int).zip(f("c")) else { continue };
                    m.insert(ts.div_euclid(60) * 60, dcore::gaps::Candle { high: f("h").unwrap_or(close), low: f("l").unwrap_or(close), close });
                }
            }
        }
        Ok(out)
    }

    pub fn expired_candles(&self, symbols: &[String], day: NaiveDate, interval: i64) -> std::result::Result<Candles, String> {
        let (start, end) = self.window(day);
        let mut out = Candles::new();
        for batch in symbols.chunks(EXPIRED_BATCH) {
            let payload = self.get(
                &format!("/market/historical/expired/{interval}minute"),
                &[("trading-symbols", batch.join(",")), ("start_time", start.to_string()), ("end_time", end.to_string())],
            )?;
            Self::candles_of(&payload, &mut out)?;
        }
        Ok(out)
    }

    fn day_list(data: Option<&Value>) -> std::result::Result<Vec<NaiveDate>, String> {
        let items = match data {
            Some(Value::Array(a)) => a.clone(),
            None | Some(Value::Null) => vec![],
            Some(v) if !dcore::pyjson::truthy(v) => vec![],
            Some(_) => return Err("expiry list is not a list".into()),
        };
        items
            .iter()
            .map(|d| {
                let t = py_str(d);
                let t = t.chars().take(10).collect::<String>();
                dcore::clock::parse_date(&t).filter(|_| t.len() == 10).ok_or_else(|| format!("Invalid isoformat string: '{t}'"))
            })
            .collect()
    }

    /// Expiries on or after `day`: past ones from the expired list, then the upcoming ones.
    pub fn expiries(&self, day: NaiveDate, today: NaiveDate, underlying: &str) -> std::result::Result<Vec<NaiveDate>, String> {
        let mut found: Vec<NaiveDate> = vec![];
        if day < today {
            let to = (today - Duration::days(1)).min(day + Duration::days(60));
            let got = self.get(
                "/market/instruments/expired/expiries",
                &[
                    ("underlying", underlying.into()),
                    ("segment", "DERIVATIVE".into()),
                    ("expiry_from", date_iso(day)),
                    ("expiry_to", date_iso(to)),
                ],
            )?;
            found.extend(Self::day_list(got.get("data"))?);
        }
        let got = self.get("/market/instruments/expiries", &[("underlying", underlying.into()), ("segment", "DERIVATIVE".into())])?;
        found.extend(Self::day_list(got.get("data"))?);
        let set: std::collections::BTreeSet<NaiveDate> = found.into_iter().filter(|d| *d >= day).collect();
        Ok(set.into_iter().collect())
    }

    /// (strike, kind) -> a trading symbol (expired) or NFO_<id> (live).
    pub fn contracts_for(&self, expiry: NaiveDate, today: NaiveDate, underlying: &str) -> std::result::Result<Contracts, String> {
        let mut out = Contracts::new();
        let strike_of = |r: &Value| -> std::result::Result<f64, String> {
            let v = r.get("strike_price").ok_or("'strike_price'")?;
            v.as_f64().or_else(|| py_float(&py_str(v))).ok_or_else(|| format!("could not convert string to float: '{}'", py_str(v)))
        };
        if expiry < today {
            let got = self.get(
                "/market/instruments/expired/contracts",
                &[
                    ("underlying", underlying.into()),
                    ("segment", "DERIVATIVE".into()),
                    ("expiry", date_iso(expiry)),
                    ("instrument_type", "OPTIDX".into()),
                ],
            )?;
            if let Some(Value::Array(rows)) = got.get("data") {
                for r in rows {
                    let kind = kind_value(r.get("option_type"));
                    let sym = r.get("trading_symbol").filter(|v| dcore::pyjson::truthy(v));
                    if let (Some(kind), Some(sym)) = (kind, sym) {
                        let k = strike_of(r)?;
                        out.insert((skey(k), kind), (k, py_str(sym)));
                    }
                }
            }
            return Ok(out);
        }
        let mut page = 1i64;
        loop {
            let got = self.get(
                "/market/instruments/search",
                &[
                    ("underlying", underlying.into()),
                    ("segment", "DERIVATIVE".into()),
                    ("instrument_type", "OPTIDX".into()),
                    ("expiry", date_iso(expiry)),
                    ("page", page.to_string()),
                    ("page_size", "100".into()),
                ],
            )?;
            let data = got.get("data").cloned().unwrap_or(Value::Null);
            let instruments = match data.get("instruments") {
                Some(Value::Array(a)) => a.clone(),
                _ => vec![],
            };
            for r in &instruments {
                let kind = kind_value(r.get("option_type"));
                let id = r.get("security_id").filter(|v| dcore::pyjson::truthy(v));
                if let (Some(kind), Some(id)) = (kind, id) {
                    let k = strike_of(r)?;
                    out.insert((skey(k), kind), (k, format!("{}_{}", dcore::underlyings::active().fo_prefix(), py_str(id))));
                }
            }
            let count = match data.get("count") {
                Some(v) if dcore::pyjson::truthy(v) => v.as_i64().or_else(|| py_str(v).trim().parse().ok()).unwrap_or(0),
                _ => 0,
            };
            if page * 100 >= count || instruments.is_empty() {
                return Ok(out);
            }
            page += 1;
        }
    }
}

impl HistorySource for IndstocksHistory<'_> {
    fn json(&self, path: &str, params: &[(&str, String)]) -> std::result::Result<Value, String> {
        self.get(path, params)
    }
    fn contracts(&self, expiry: NaiveDate, today: NaiveDate) -> std::result::Result<Contracts, String> {
        self.contracts_for(expiry, today, dcore::underlyings::active().fo_symbol)
    }
    fn expired_candles(&self, symbols: &[String], day: NaiveDate, interval: i64) -> std::result::Result<Candles, String> {
        IndstocksHistory::expired_candles(self, symbols, day, interval)
    }
}

// ---- building a day --------------------------------------------------------------------------

/// The day's Nifty open/high/low/close, for the stored daily bars.
#[derive(Clone, Debug, PartialEq)]
pub struct IndexBar {
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub vix_close: f64,
    pub source: String,
}

impl IndexBar {
    pub fn to_json(&self) -> Value {
        let f = dcore::pyjson::fnum;
        json!({"open": f(self.open), "high": f(self.high), "low": f(self.low), "close": f(self.close),
               "vix_close": f(self.vix_close), "source": self.source})
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FetchedDay {
    pub day: NaiveDate,
    /// (frame, capture kind).
    pub frames: Vec<(ChainFrame, String)>,
    pub available: Map<String, Value>,
    pub notes: Vec<String>,
    pub index_bar: Option<IndexBar>,
}

impl FetchedDay {
    pub fn new(day: NaiveDate) -> Self {
        FetchedDay { day, frames: vec![], available: Map::new(), notes: vec![], index_bar: None }
    }

    pub fn summary(&self) -> Value {
        json!({"day": date_iso(self.day), "snapshots": self.frames.len(), "available": self.available, "notes": self.notes})
    }
}

fn by_bucket<'v>(candles: &'v [Value], cfg: &Settings) -> BTreeMap<Dt, &'v Value> {
    let mut out = BTreeMap::new();
    for c in candles {
        let ts = match c.get("ts") {
            Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f.trunc() as i64)),
            Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
            Some(Value::Bool(b)) => Some(*b as i64),
            _ => None,
        };
        if let Some(ts) = ts {
            out.insert(from_timestamp(ts as f64, cfg), c);
        }
    }
    out
}

/// The day's Nifty bar: from NSE's index file, else from INDstocks' candles (only for a day that is over).
fn index_bar(index: &IndexClose, nifty: &BTreeMap<Dt, &Value>, complete: bool) -> Option<IndexBar> {
    let vix_close = index.vix.as_ref().map(|v| v.close).unwrap_or(f64::NAN);
    if let Some(n) = &index.nifty {
        if [n.open, n.high, n.low, n.close].iter().all(|x| x.is_finite()) {
            return Some(IndexBar { open: n.open, high: n.high, low: n.low, close: n.close, vix_close, source: "nse".into() });
        }
    }
    if !nifty.is_empty() && complete {
        let vals = |k: &str| nifty.values().map(|c| num_value(c.get(k))).collect::<Vec<f64>>();
        let (o, h, l, c) = (vals("o"), vals("h"), vals("l"), vals("c"));
        if o.iter().chain(&h).chain(&l).chain(&c).all(|x| x.is_finite()) {
            let high = h.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let low = l.iter().copied().fold(f64::INFINITY, f64::min);
            return Some(IndexBar { open: o[0], high, low, close: c[c.len() - 1], vix_close, source: "indstocks".into() });
        }
    }
    None
}

type OiMap = HashMap<(i64, Kind), f64>;

/// OI at the previous trading day's close (what the market knew that morning).
fn previous_close_oi(day: NaiveDate, expiry: NaiveDate, http_get: HttpGet) -> std::result::Result<(OiMap, Option<NaiveDate>), String> {
    for back in 1..8 {
        let prev = day - Duration::days(back);
        if prev.weekday().num_days_from_monday() >= 5 {
            continue;
        }
        if let Some(rows) = nse_bhavcopy(prev, http_get)? {
            let map = rows.iter().filter(|r| r.expiry == expiry).map(|r| ((skey(r.strike), r.kind), r.oi)).collect();
            return Ok((map, Some(prev)));
        }
    }
    Ok((HashMap::new(), None))
}

fn nearest(strikes: &[f64], center: f64, each_side: i64) -> Vec<f64> {
    let mut uniq: Vec<f64> = vec![];
    let mut seen = HashSet::new();
    for &k in strikes {
        if seen.insert(k.to_bits()) {
            uniq.push(k);
        }
    }
    uniq.sort_by(|a, b| (a - center).abs().total_cmp(&(b - center).abs()).then(a.total_cmp(b)));
    let n = (2 * each_side + 1).max(0) as usize;
    let mut out: Vec<f64> = uniq.into_iter().take(n).collect();
    out.sort_by(|a, b| a.total_cmp(b));
    out
}

/// Everything that exists for one past day, as History snapshots, plus what was missing.
///
/// `feed` is a logged-in INDstocks feed (5-minute candles); without it only NSE's closing data is used.
pub fn fetch_day(
    day: NaiveDate,
    feed: Option<&dyn BrokerGet>,
    cfg: &Settings,
    http_get: HttpGet,
    today: Option<NaiveDate>,
    interval: Option<i64>,
    strikes_each_side: Option<i64>,
) -> std::result::Result<FetchedDay, String> {
    let interval = interval.filter(|i| *i != 0).unwrap_or(cfg.history_interval_minutes);
    let each_side = strikes_each_side.filter(|i| *i != 0).unwrap_or(cfg.history_strikes_each_side);
    let today = today.unwrap_or_else(|| now_local(cfg).date_naive());
    let mut out = FetchedDay::new(day);
    {
        let a = &mut out.available;
        a.insert("interval".into(), json!(interval));
        a.insert("nifty_intraday".into(), json!(false));
        a.insert("vix_intraday".into(), json!(false));
        a.insert("options_intraday".into(), json!(0));
        a.insert("options_wanted".into(), json!(0));
        a.insert("eod_chain".into(), json!(false));
        a.insert("start_oi_from".into(), Value::Null);
        a.insert("expiry".into(), Value::Null);
    }
    if day > today {
        return Err("that day has not happened yet".into());
    }
    if day.weekday().num_days_from_monday() >= 5 {
        return Err(format!("{} is a {}: the market was closed", date_iso(day), weekday_name(day)));
    }

    let eod = nse_bhavcopy(day, http_get)?;
    let index = nse_index_close(day, http_get)?;
    if eod.is_none() {
        if day == today {
            out.notes.push("NSE's closing file for today is not out yet (it comes after about 6 pm).".into());
        } else {
            out.notes.push("NSE has no closing file for this day: probably a market holiday.".into());
        }
    }

    let hist = feed.map(|f| IndstocksHistory::new(f, cfg));
    if hist.is_none() {
        out.notes.push(
            "INDstocks is not connected, so there are no 5-minute prices: connect it in Settings and fetch again for a full replay."
                .into(),
        );
    }

    // Expiry: the nearest one on or after the day.
    let mut expiry: Option<NaiveDate> = None;
    if let Some(rows) = eod.as_ref().filter(|r| !r.is_empty()) {
        expiry = rows.iter().map(|r| r.expiry).filter(|e| *e >= day).min();
    }
    if expiry.is_none() {
        if let Some(h) = &hist {
            match h.expiries(day, today, dcore::underlyings::active().fo_symbol) {
                Ok(list) => expiry = list.first().copied(),
                Err(err) => out.notes.push(format!("INDstocks expiry list failed: {err}")),
            }
        }
    }
    let Some(expiry) = expiry else {
        out.notes.push("No option expiry found for this day, so there is nothing to show.".into());
        return Ok(out);
    };
    out.available.insert("expiry".into(), json!(date_iso(expiry)));

    // Index candles (the desk's index: Nifty, or Bank Nifty).
    let index_code = dcore::underlyings::active().index_code();
    let mut index_candles = Candles::new();
    if let Some(h) = &hist {
        match h.candles(&[index_code.clone(), VIX_CODE.to_string()], day, interval) {
            Ok(got) => index_candles = got,
            Err(err) => out.notes.push(format!("INDstocks index candles failed: {err}")),
        }
    }
    let empty: Vec<Value> = vec![];
    let nifty = by_bucket(index_candles.get(&index_code).unwrap_or(&empty), cfg);
    let vix = by_bucket(index_candles.get(VIX_CODE).unwrap_or(&empty), cfg);
    out.available.insert("nifty_intraday".into(), json!(!nifty.is_empty()));
    out.available.insert("vix_intraday".into(), json!(!vix.is_empty()));
    out.index_bar = index_bar(&index, &nifty, day < today);

    // Strikes around the opening price.
    let mut center = f64::NAN;
    if let Some((_, c)) = nifty.iter().next() {
        center = num_value(c.get("o"));
    }
    if !center.is_finite() {
        center = index.nifty.as_ref().map(|n| n.open).unwrap_or(f64::NAN);
    }
    if !center.is_finite() {
        if let Some(rows) = &eod {
            center = rows.iter().map(|r| r.underlying).find(|u| u.is_finite()).unwrap_or(f64::NAN);
        }
    }

    let eod_rows: Vec<&EodRow> = eod.iter().flatten().filter(|r| r.expiry == expiry).collect();
    let mut contracts = Contracts::new();
    if let Some(h) = &hist {
        if !nifty.is_empty() {
            match h.contracts_for(expiry, today, dcore::underlyings::active().fo_symbol) {
                Ok(c) => contracts = c,
                Err(err) => out.notes.push(format!("INDstocks contract list failed: {err}")),
            }
        }
    }
    let strike_pool: Vec<f64> = if !eod_rows.is_empty() {
        eod_rows.iter().map(|r| r.strike).collect()
    } else {
        contracts.values().map(|(k, _)| *k).collect()
    };
    if strike_pool.is_empty() || !center.is_finite() {
        out.notes.push("Could not tell which strikes to use for this day.".into());
        return Ok(out);
    }
    let strikes = nearest(&strike_pool, center, each_side);

    // Intraday option candles.
    let mut series: IndexMap<(i64, Kind), (f64, BTreeMap<Dt, &Value>)> = IndexMap::new();
    let mut wanted: IndexMap<(i64, Kind), (f64, String)> = IndexMap::new();
    for &k in &strikes {
        for kind in [Kind::Upper, Kind::Lower] {
            if let Some((_, ident)) = contracts.get(&(skey(k), kind)) {
                wanted.insert((skey(k), kind), (k, ident.clone()));
            }
        }
    }
    out.available.insert("options_wanted".into(), json!(strikes.len() * 2));
    let option_candles: Candles = if !wanted.is_empty() {
        let ids: Vec<String> = wanted.values().map(|(_, i)| i.clone()).collect();
        let h = hist.as_ref().expect("contracts come from INDstocks");
        let got = if expiry < today { h.expired_candles(&ids, day, interval) } else { h.candles(&ids, day, interval) };
        match got {
            Ok(g) => g,
            Err(err) => {
                out.notes.push(format!("INDstocks option candles failed: {err}"));
                Candles::new()
            }
        }
    } else {
        Candles::new()
    };
    for (key, (k, ident)) in &wanted {
        if let Some(c) = option_candles.get(ident).filter(|c| !c.is_empty()) {
            series.insert(*key, (*k, by_bucket(c, cfg)));
        }
    }
    out.available.insert("options_intraday".into(), json!(series.len()));
    if !nifty.is_empty() && series.is_empty() {
        out.notes.push(
            "INDstocks has no 5-minute option prices for this day (only Nifty), so History shows NSE's closing chain for it.".into(),
        );
    }

    // Intraday snapshots: one at the open, then one at the end of each candle.
    if !nifty.is_empty() && !series.is_empty() {
        let (start_oi, oi_day) = previous_close_oi(day, expiry, http_get)?;
        out.available.insert("start_oi_from".into(), oi_day.map(|d| json!(date_iso(d))).unwrap_or(Value::Null));
        if oi_day.is_none() {
            out.notes.push("No previous-day OI found, so intraday snapshots show OI as 0.".into());
        }
        let (open_dt, close_dt) = session_bounds(day, cfg);
        let step = Duration::minutes(interval);
        let mut buckets = vec![];
        let mut slot = open_dt;
        while slot < close_dt {
            buckets.push(slot);
            slot += step;
        }
        // (strike key, kind) -> (strike, last price); volume so far.
        let mut last_px: BTreeMap<(i64, u8), (f64, Kind, f64)> = BTreeMap::new();
        let mut vol: HashMap<(i64, Kind), f64> = HashMap::new();
        let mut spot = f64::NAN;
        let mut vix_now = f64::NAN;
        let frame_at = |ts: Dt, spot: f64, vix_now: f64, last_px: &BTreeMap<(i64, u8), (f64, Kind, f64)>, vol: &HashMap<(i64, Kind), f64>| {
            let rows = last_px
                .values()
                .map(|&(k, kd, px)| {
                    let mut r = ChainRow::new(expiry, k, kd);
                    r.ltp = px;
                    r.volume = vol.get(&(skey(k), kd)).copied().unwrap_or(0.0);
                    r.oi = start_oi.get(&(skey(k), kd)).copied().unwrap_or(0.0);
                    r.normalized()
                })
                .collect();
            let mut f = ChainFrame::new(ts, spot);
            f.vix = vix_now;
            f.rows = rows;
            f.source = SOURCE_INTRADAY.into();
            f
        };
        let px_key = |key: &(i64, Kind)| (key.0, key.1.sort_key());
        let first = buckets[0];
        if let Some(c) = nifty.get(&first) {
            spot = num_value(c.get("o"));
            vix_now = vix.get(&first).map(|c| num_value(c.get("o"))).unwrap_or(f64::NAN);
            for (key, (k, s)) in &series {
                if let Some(c) = s.get(&first) {
                    last_px.insert(px_key(key), (*k, key.1, num_value(c.get("o"))));
                }
            }
            if !last_px.is_empty() {
                out.frames.push((frame_at(first, spot, vix_now, &last_px, &vol), "intraday".into()));
            }
        }
        for b in &buckets {
            if let Some(c) = nifty.get(b) {
                spot = num_value(c.get("c"));
            }
            if let Some(c) = vix.get(b) {
                vix_now = num_value(c.get("c"));
            }
            for (key, (k, s)) in &series {
                if let Some(c) = s.get(b) {
                    last_px.insert(px_key(key), (*k, key.1, num_value(c.get("c"))));
                    let v = vol.get(key).copied().unwrap_or(0.0) + py_max(num_value(c.get("v")), 0.0);
                    vol.insert(*key, v);
                }
            }
            if !last_px.is_empty() && spot.is_finite() {
                out.frames.push((frame_at(*b + step, spot, vix_now, &last_px, &vol), "intraday".into()));
            }
        }
    }

    // The closing chain from NSE.
    if !eod_rows.is_empty() {
        out.available.insert("eod_chain".into(), json!(true));
        let mut spot_eod = index.nifty.as_ref().map(|n| n.close).unwrap_or(f64::NAN);
        if !spot_eod.is_finite() {
            spot_eod = eod_rows.iter().map(|r| r.underlying).find(|u| u.is_finite()).unwrap_or(f64::NAN);
        }
        let vix_eod = index.vix.as_ref().map(|v| v.close).unwrap_or(f64::NAN);
        let rows = eod_rows
            .iter()
            .filter(|r| strikes.iter().any(|k| *k == r.strike))
            .map(|r| {
                let mut row = ChainRow::new(r.expiry, r.strike, r.kind);
                row.ltp = r.close;
                row.volume = r.volume;
                row.oi = r.oi;
                row.normalized()
            })
            .collect();
        let close_dt = session_bounds(day, cfg).1;
        let mut f = ChainFrame::new(close_dt + Duration::minutes(cfg.eod_capture_delay_minutes), spot_eod);
        f.vix = vix_eod;
        f.rows = rows;
        f.source = SOURCE_EOD.into();
        out.frames.push((f, "eod".into()));
    } else if let Some(last) = out.frames.last_mut() {
        last.1 = "eod".into(); // no NSE file: the last candle's prices are the close
    }
    Ok(out)
}

fn mark(v: Option<&Value>) -> &'static str {
    if v.map(dcore::pyjson::truthy).unwrap_or(false) {
        "✓"
    } else {
        "✗"
    }
}

/// One line for the page, e.g. "Nifty 5-min ✓ · options 5-min 82/82 · NSE closing chain ✓".
/// "Nifty", or the desk's other index ("Bank Nifty").
fn index_word() -> &'static str {
    let u = dcore::underlyings::active();
    if u.is_nifty() {
        "Nifty"
    } else {
        u.label
    }
}

pub fn describe(available: &Map<String, Value>) -> String {
    if available.is_empty() {
        return String::new();
    }
    let step = available.get("interval").map(py_str).unwrap_or_else(|| "5".into());
    let mut parts = vec![
        format!("{} {step}-min {}", index_word(), mark(available.get("nifty_intraday"))),
        format!("VIX {step}-min {}", mark(available.get("vix_intraday"))),
    ];
    let or0 = |k: &str| available.get(k).filter(|v| dcore::pyjson::truthy(v)).map(py_str).unwrap_or_else(|| "0".into());
    let wanted = or0("options_wanted");
    let got = or0("options_intraday");
    if available.get("options_wanted").map(dcore::pyjson::truthy).unwrap_or(false) {
        parts.push(format!("options {step}-min {got}/{wanted}"));
    } else {
        parts.push(format!("options {step}-min ✗"));
    }
    parts.push(format!("NSE closing chain {}", mark(available.get("eod_chain"))));
    if let Some(v) = available.get("start_oi_from").filter(|v| dcore::pyjson::truthy(v)) {
        parts.push(format!("OI from {} close", py_str(v)));
    }
    if let Some(v) = available.get("expiry").filter(|v| dcore::pyjson::truthy(v)) {
        parts.push(format!("expiry {}", py_str(v)));
    }
    parts.join(" · ")
}

// ---- the day list: labels, arrival, keep, rotation -------------------------------------------

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS history_days (
    day TEXT PRIMARY KEY,
    source TEXT NOT NULL,
    arrived_at TEXT NOT NULL,
    keep INTEGER NOT NULL DEFAULT 0,
    available TEXT
);
";

pub fn label(source: &str) -> &'static str {
    match source {
        "fetched" => "Fetched",
        "demo" => "Demo",
        _ => "Recorded",
    }
}

fn ensure(conn: &rusqlite::Connection) -> Result<()> {
    conn.execute_batch(SCHEMA)?;
    Ok(())
}

fn guess_source(store: &TelemetryStore, day: NaiveDate) -> Result<&'static str> {
    let conn = store.conn();
    let mut st = conn.prepare_cached("SELECT DISTINCT source FROM snapshots WHERE ts_local LIKE ?")?;
    let sources: HashSet<String> =
        st.query_map([format!("{}%", date_iso(day))], |r| crate::util::get_s(r, 0))?.map(|s| s.map(|x| x.unwrap_or_default())).collect::<rusqlite::Result<_>>()?;
    if !sources.is_empty() && sources.iter().all(|s| s.starts_with("fetched")) {
        return Ok("fetched");
    }
    if !sources.is_empty() && sources.iter().all(|s| s == "synthetic") {
        return Ok("demo");
    }
    Ok("recorded")
}

/// Note when a day arrived. Recording adds to a day without moving its arrival time.
pub fn register_day(store: &TelemetryStore, day: NaiveDate, source: &str, now: &Dt, available: Option<&Map<String, Value>>, replace: bool) -> Result<()> {
    let conn = store.conn();
    ensure(&conn)?;
    let avail = dcore::pyjson::py_dumps(&Value::Object(available.cloned().unwrap_or_default()), None);
    let sql = if replace {
        "INSERT INTO history_days (day, source, arrived_at, keep, available) VALUES (?, ?, ?, 0, ?) \
         ON CONFLICT(day) DO UPDATE SET source = excluded.source, arrived_at = excluded.arrived_at, \
         available = excluded.available"
    } else {
        "INSERT OR IGNORE INTO history_days (day, source, arrived_at, keep, available) VALUES (?, ?, ?, 0, ?)"
    };
    conn.prepare_cached(sql)?.execute(params![date_iso(day), source, dcore::clock::dt_iso(now), avail])?;
    Ok(())
}

/// The last `history_recent_days` trading days, today included when it is one, oldest first.
pub fn recent_days(today: NaiveDate, cfg: &Settings, holidays: &Holidays) -> Vec<NaiveDate> {
    if cfg.history_recent_days == 0 {
        return vec![];
    }
    previous_trading_days(today, cfg.history_recent_days.max(0) as usize, holidays)
}

/// The first date on which `day` is no longer one of the last `history_recent_days` trading days.
fn leaves_recent(day: NaiveDate, cfg: &Settings, holidays: &Holidays) -> NaiveDate {
    let mut out = day;
    for _ in 0..cfg.history_recent_days.max(1) {
        out = next_operating_day(out, holidays);
    }
    out
}

struct DayRow {
    source: String,
    arrived_at: String,
    keep: bool,
    available: Option<String>,
}

fn read_day_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<DayRow> {
    Ok(DayRow {
        source: crate::util::get_s(r, 1)?.unwrap_or_default(),
        arrived_at: crate::util::get_s(r, 2)?.unwrap_or_default(),
        keep: crate::util::get_i(r, 3)?.unwrap_or(0) != 0,
        available: crate::util::get_s(r, 4)?,
    })
}

fn parse_arrived(text: &str, cfg: &Settings) -> Result<NaiveDate> {
    dcore::clock::parse_dt(text, cfg)
        .map(|d| d.date_naive())
        .ok_or_else(|| StoreError::Value(format!("Invalid isoformat string: '{text}'")))
}

/// Every day History can show, newest first, with its label and when it will be removed.
pub fn day_list(store: &TelemetryStore, now: &Dt, cfg: &Settings) -> Result<Vec<Value>> {
    {
        let conn = store.conn();
        ensure(&conn)?;
    }
    let holidays = store.holidays()?;
    let today = now.date_naive();
    let recent: HashSet<NaiveDate> = recent_days(today, cfg, &holidays).into_iter().collect();
    let known: HashMap<String, DayRow> = {
        let conn = store.conn();
        let mut st = conn.prepare_cached("SELECT day, source, arrived_at, keep, available FROM history_days")?;
        let x = st
            .query_map([], |r| Ok((crate::util::get_s(r, 0)?.unwrap_or_default(), read_day_row(r)?)))?
            .collect::<rusqlite::Result<_>>()?;
        x
    };
    let mut days = store.capture_days()?;
    days.sort();
    days.reverse();
    let mut out = vec![];
    for day in days {
        let key = date_iso(day);
        let fresh;
        let row = match known.get(&key) {
            Some(r) => r,
            None => {
                // a day from before this list existed: it arrives now, so nothing vanishes at once
                let src = guess_source(store, day)?;
                register_day(store, day, src, now, None, false)?;
                let conn = store.conn();
                fresh = conn
                    .prepare_cached("SELECT day, source, arrived_at, keep, available FROM history_days WHERE day = ?")?
                    .query_row([&key], read_day_row)?;
                &fresh
            }
        };
        let arrived = parse_arrived(&row.arrived_at, cfg)?;
        let is_recent = recent.contains(&day);
        let expires = if row.keep {
            Value::Null
        } else {
            let gone = if is_recent { leaves_recent(day, cfg, &holidays) } else { today + Duration::days(1) };
            json!(date_iso(gone.max(arrived + Duration::days(1))))
        };
        let available = match row.available.as_deref().filter(|s| !s.is_empty()) {
            Some(t) => crate::util::py_loads(t).map_err(StoreError::Value)?,
            None => json!({}),
        };
        let describe_text = match &available {
            Value::Object(m) => describe(m),
            _ => String::new(),
        };
        let mut m = Map::new();
        m.insert("day".into(), json!(key));
        m.insert("source".into(), json!(row.source));
        m.insert("label".into(), json!(label(&row.source)));
        m.insert("arrived_at".into(), json!(row.arrived_at));
        m.insert("keep".into(), json!(row.keep));
        m.insert("recent".into(), json!(is_recent));
        m.insert("expires".into(), expires);
        m.insert("available".into(), available);
        m.insert("describe".into(), json!(describe_text));
        out.push(Value::Object(m));
    }
    Ok(out)
}

pub fn set_keep(store: &TelemetryStore, day: NaiveDate, keep: bool) -> Result<()> {
    let conn = store.conn();
    ensure(&conn)?;
    let n = conn.prepare_cached("UPDATE history_days SET keep = ? WHERE day = ?")?.execute(params![keep as i64, date_iso(day)])?;
    if n == 0 {
        return Err(StoreError::Value(format!("no stored day {}", date_iso(day))));
    }
    Ok(())
}

/// Remove a day's snapshots (and its entry). Returns the number of snapshots removed.
pub fn delete_day(store: &TelemetryStore, day: NaiveDate) -> Result<usize> {
    let like = format!("{}%", date_iso(day));
    let n = {
        let mut conn = store.conn();
        ensure(&conn)?;
        let tx = conn.transaction()?;
        let ids: Vec<i64> = {
            let mut st = tx.prepare_cached("SELECT capture_id FROM snapshots WHERE ts_local LIKE ?")?;
            let x = st.query_map([&like], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            x
        };
        {
            let mut st = tx.prepare_cached("DELETE FROM chain_rows WHERE capture_id = ?")?;
            for id in &ids {
                st.execute([id])?;
            }
        }
        tx.prepare_cached("DELETE FROM snapshots WHERE ts_local LIKE ?")?.execute([&like])?;
        tx.prepare_cached("DELETE FROM market_ticks WHERE ts_local LIKE ?")?.execute([&like])?;
        tx.prepare_cached("DELETE FROM history_days WHERE day = ?")?.execute([date_iso(day)])?;
        tx.commit()?;
        ids.len()
    };
    store.reset_last_intraday();
    Ok(n)
}

/// Remove the days that should go: not kept, not one of the last `history_recent_days` trading days, and not
/// arrived today. Returns the days removed.
pub fn rotate(store: &TelemetryStore, now: &Dt, cfg: &Settings) -> Result<Vec<String>> {
    let mut removed = vec![];
    let today = now.date_naive();
    for entry in day_list(store, now, cfg)? {
        let day = entry["day"].as_str().unwrap_or_default().to_string();
        if entry["keep"] == json!(true) || entry["recent"] == json!(true) || day == date_iso(today) {
            continue;
        }
        if parse_arrived(entry["arrived_at"].as_str().unwrap_or_default(), cfg)? < today {
            let d = dcore::clock::parse_date(&day).ok_or_else(|| StoreError::Value(day.clone()))?;
            delete_day(store, d)?;
            removed.push(day);
        }
    }
    Ok(removed)
}

/// Replace the day's snapshots with the fetched ones and note it as fetched.
pub fn save_fetched(store: &TelemetryStore, fetched: &FetchedDay, now: &Dt) -> Result<usize> {
    if fetched.frames.is_empty() {
        return Ok(0);
    }
    delete_day(store, fetched.day)?;
    for (frame, kind) in &fetched.frames {
        store.save_frame(frame, kind)?;
    }
    register_day(store, fetched.day, "fetched", now, Some(&fetched.available), true)?;
    if let Some(bar) = &fetched.index_bar {
        // never replaces a bar already stored
        if store.daily_bars(Some(fetched.day), Some(fetched.day))?.is_empty() {
            store.save_daily_bar(fetched.day, bar.open, bar.high, bar.low, bar.close, bar.vix_close, &bar.source)?;
        }
    }
    Ok(fetched.frames.len())
}
