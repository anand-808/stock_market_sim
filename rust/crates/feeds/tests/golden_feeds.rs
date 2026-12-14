//! Golden test: the feeds crate against data/feeds.json, written by python/golden/gen_feeds.py from the Python code.
mod common;

use chrono::{NaiveDate, NaiveTime};
use common::*;
use dcore::clock::{date_iso, dt_iso, parse_dt, Dt};
use dcore::model::nan_json;
use feeds::feeds::*;
use once_cell::sync::Lazy;
use serde_json::{json, Map, Value};

static GOLDEN: Lazy<Value> = Lazy::new(|| {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../golden/data/feeds.json");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap()
});

fn g(path: &[&str]) -> &'static Value {
    let mut v: &Value = &GOLDEN;
    for p in path {
        v = &v[*p];
    }
    v
}

fn dt(text: &Value) -> Dt {
    parse_dt(text.as_str().unwrap(), &cfg()).unwrap()
}

fn date(text: &Value) -> NaiveDate {
    NaiveDate::parse_from_str(text.as_str().unwrap(), "%Y-%m-%d").unwrap()
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap()
}

fn cues_json(c: Option<Vec<(String, f64)>>) -> Value {
    match c {
        None => Value::Null,
        Some(c) => Value::Object(c.into_iter().map(|(k, v)| (k, nan_json(v))).collect()),
    }
}

// ---- SyntheticFeed ----------------------------------------------------------------------------------------------

fn synthetic_options(args: &Value) -> SyntheticOptions {
    let mut o = SyntheticOptions::default();
    for (k, v) in args.as_object().unwrap() {
        match k.as_str() {
            "spot" => o.spot = v.as_f64().unwrap(),
            "vix" => o.vix = v.as_f64().unwrap(),
            "seed" => o.seed = v.as_i64().unwrap(),
            "move_spot" => o.move_spot = v.as_bool().unwrap(),
            "slope" => o.slope = v.as_f64().unwrap(),
            "curvature" => o.curvature = v.as_f64().unwrap(),
            "strike_step" => o.strike_step = v.as_f64().unwrap(),
            "strikes_each_side" => o.strikes_each_side = v.as_i64().unwrap(),
            "expiries" => o.expiries = Some(v.as_array().unwrap().iter().map(date).collect()),
            "rate" => o.rate = Some(v.as_f64().unwrap()),
            "realized_ratio" => o.realized_ratio = v.as_f64().unwrap(),
            "wall_steps" => o.wall_steps = v.as_f64().unwrap(),
            "trough_steps" => o.trough_steps = v.as_f64().unwrap(),
            "price_tick" => o.price_tick = v.as_f64().unwrap(),
            "expiry_base" => o.expiry_base = Some(date(v)),
            "expiry_lead_days" => o.expiry_lead_days = v.as_array().unwrap().iter().map(|x| x.as_i64().unwrap()).collect(),
            other => panic!("unknown SyntheticFeed argument {other}"),
        }
    }
    o
}

#[test]
fn synthetic_chains_bit_exact() {
    let cases = g(&["synthetic"]).as_array().unwrap();
    assert_eq!(cases.len(), 5);
    let mut frames = 0;
    for case in cases {
        let name = s(&case["name"]);
        let mut feed = SyntheticFeed::new(synthetic_options(&case["args"]));
        let now0 = at(d(2026, 11, 30), 9, 15, 0);
        for (i, step) in case["steps"].as_array().unwrap().iter().enumerate() {
            let what = format!("synthetic {name} step {i}");
            match s(&step["op"]) {
                "frame" => {
                    let f = feed.fetch_frame(&dt(&step["at"])).unwrap();
                    exact(&f.to_record(), &step["frame"], &what);
                    frames += 1;
                }
                "tick" => {
                    let (a, b, c) = feed.fetch_tick(&now0).unwrap();
                    exact(&json!([nan_json(a), nan_json(b), nan_json(c)]), &step["tick"], &what);
                }
                "cues" => exact(&cues_json(feed.fetch_global_cues(&now0)), &step["cues"], &what),
                "drift" => feed.pending_drift = step["value"].as_f64().unwrap(),
                "vix" => feed.vix = step["value"].as_f64().unwrap(),
                "expiries" => {
                    let e: Vec<String> = feed.expiries_for(&dt(&step["at"])).into_iter().map(date_iso).collect();
                    exact(&json!(e), &step["expiries"], &what);
                }
                other => panic!("unknown op {other}"),
            }
        }
    }
    assert_eq!(frames, 19);
}

// ---- helpers ----------------------------------------------------------------------------------------------------

#[test]
fn helper_functions() {
    let h = g(&["helpers"]);
    let c = cfg();
    for case in h["ws"].as_array().unwrap() {
        let r = parse_ws_message(s(&case["raw"])).map(Value::Object).unwrap_or(Value::Null);
        exact(&r, &case["result"], &format!("ws {}", case["raw"]));
    }
    for case in h["expiry"].as_array().unwrap() {
        let r = parse_expiry(s(&case["text"])).map(|d| json!(date_iso(d))).unwrap_or(Value::Null);
        exact(&r, &case["result"], &format!("expiry {}", case["text"]));
    }
    for case in h["iv"].as_array().unwrap() {
        let r = nan_json(normalize_iv(Some(&case["raw"])));
        exact(&r, &case["result"], &format!("iv {}", case["raw"]));
    }
    for case in h["prefix"].as_array().unwrap() {
        assert_eq!(underlying_prefix(s(&case["symbol"])), s(&case["result"]), "prefix {}", case["symbol"]);
    }
    for case in h["reset"].as_array().unwrap() {
        let r = next_daily_reset(&dt(&case["at"]), NaiveTime::from_hms_opt(7, 0, 0).unwrap(), &c);
        assert_eq!(dt_iso(&r), s(&case["result"]), "reset {}", case["at"]);
    }
    for case in h["jwt"].as_array().unwrap() {
        let r = decode_jwt_exp(s(&case["token"]), &c).map(|t| json!(dt_iso(&t))).unwrap_or(Value::Null);
        exact(&r, &case["result"], &format!("jwt {}", case["token"]));
    }
    let header: Vec<&str> = h["rows"]["header"].as_array().unwrap().iter().map(s).collect();
    for case in h["rows"]["cases"].as_array().unwrap() {
        let values: Vec<&str> = case["values"].as_array().unwrap().iter().map(s).collect();
        let text = format!("{}\n{}\n", header.join(","), values.join(","));
        let mut recs = DictRecords::new(&text);
        let rec = recs.next_rec().unwrap();
        let r = parse_instrument_row(&rec, s(&case["source"]), &mut Interner::default())
            .map(|m| Value::Object(Instrument::Master(m).to_json()))
            .unwrap_or(Value::Null);
        exact(&r, &case["result"], &format!("row {values:?}"));
    }
    exact(&json!(available_brokers()), &h["brokers"], "brokers");
    for case in h["create"].as_array().unwrap() {
        let r = create_broker_feed(s(&case["broker"]), None, &c, IndstocksOptions::default()).map(|f| json!(f.name()));
        exact(&attempt(r), &case["result"], &format!("create {}", case["broker"]));
    }
    let mut kite = create_broker_feed("kite", None, &c, IndstocksOptions::default()).unwrap();
    let r = kite.fetch_frame(&at(d(2026, 12, 4), 10, 0, 0)).map(|f| f.to_record());
    exact(&attempt(r), &h["api_feed"], "api_feed");
}

// ---- Indstocks replay ---------------------------------------------------------------------------------------------

use feeds::http::{params_json, HttpResponse};
use parking_lot::Mutex;
use std::sync::Arc;

/// Answers the i-th request with the i-th recorded response, and records the request as Python did.
struct Replay {
    calls: Vec<Value>,
    next: Mutex<usize>,
    seen: Mutex<Vec<Value>>,
    tokens: Vec<String>,
}

impl Replay {
    fn new(calls: &Value, tokens: &[&str]) -> Arc<Replay> {
        Arc::new(Replay {
            calls: calls.as_array().unwrap().clone(),
            next: Mutex::new(0),
            seen: Mutex::new(vec![]),
            tokens: tokens.iter().map(|t| t.to_string()).collect(),
        })
    }

    fn seen(&self) -> Value {
        Value::Array(self.seen.lock().clone())
    }
}

impl IndstocksHttp for Replay {
    fn get(&self, url: &str, headers: &[(String, String)], params: &[(String, Value)], timeout: f64) -> Result<HttpResponse, String> {
        let mut hdrs = Map::new();
        for (k, v) in headers {
            let v = if k == "Authorization" && self.tokens.contains(v) { "<token>".to_string() } else { v.clone() };
            hdrs.insert(k.clone(), json!(v));
        }
        self.seen.lock().push(json!({"url": url, "params": params_json(params), "headers": hdrs, "timeout": timeout}));
        let i = {
            let mut n = self.next.lock();
            *n += 1;
            *n - 1
        };
        let Some(call) = self.calls.get(i) else {
            return Ok(HttpResponse::new(599, "no more recorded responses"));
        };
        let r = &call["response"];
        let mut resp = HttpResponse::new(r["status"].as_u64().unwrap() as u16, s(&r["text"]).as_bytes().to_vec());
        for (k, v) in r["headers"].as_object().unwrap() {
            resp = resp.with_header(k, s(v));
        }
        Ok(resp)
    }
}

struct Harness {
    now: Arc<Mutex<Dt>>,
    sleeps: Arc<Mutex<Vec<f64>>>,
}

impl Harness {
    fn new(now: Dt) -> Harness {
        Harness { now: Arc::new(Mutex::new(now)), sleeps: Arc::new(Mutex::new(vec![])) }
    }

    fn options(&self, dir: &TempDir, replay: &Arc<Replay>, token: &str, set_at: Option<Dt>) -> IndstocksOptions {
        let now = self.now.clone();
        let sleeps = self.sleeps.clone();
        IndstocksOptions {
            token: Some(token.to_string()),
            token_set_at: set_at,
            cache_dir: dir.path().to_path_buf(),
            cfg: cfg(),
            http_get: Some(replay.clone() as Arc<dyn IndstocksHttp>),
            auto_stream: false,
            clock: Some(Arc::new(move || *now.lock())),
            sleep: Some(Arc::new(move |s| sleeps.lock().push(s))),
            wall: Some(Arc::new(|| 1796361000.5)),
            ..IndstocksOptions::default()
        }
    }

    fn feed(&self, dir: &TempDir, replay: &Arc<Replay>, token: &str) -> IndstocksFeed {
        let set_at = *self.now.lock();
        IndstocksFeed::new(self.options(dir, replay, token, Some(set_at))).unwrap()
    }

    fn take_sleeps(&self) -> Value {
        json!(std::mem::take(&mut *self.sleeps.lock()))
    }
}

fn op(name: &str, result: Value) -> Value {
    json!({"op": name, "result": result})
}

fn frame_rec(r: FeedResult<dcore::model::ChainFrame>) -> Value {
    attempt(r.map(|f| f.to_record()))
}

fn ticks_json(t: &std::collections::HashMap<String, Arc<Tick>>) -> Value {
    Value::Object(t.iter().map(|(k, v)| (k.clone(), v.to_json())).collect())
}

fn compare_results(mine: &[Value], python: &Value, what: &str) {
    let python = python.as_array().unwrap();
    assert_eq!(mine.len(), python.len(), "{what}: result count");
    for (m, p) in mine.iter().zip(python) {
        let label = format!("{what} {}", p["op"]);
        let mut m = m.clone();
        // carry the arguments the generator recorded beside the op
        for k in ["query", "reply", "args"] {
            if let Some(v) = p.get(k) {
                m[k] = v.clone();
            }
        }
        same(&m, p, &label);
    }
}

fn compare_calls(replay: &Replay, python: &Value, what: &str) {
    let want: Vec<Value> = python.as_array().unwrap().iter().map(|c| c["request"].clone()).collect();
    exact(&replay.seen(), &Value::Array(want), &format!("{what} requests"));
}

#[test]
fn indstocks_replay() {
    let golden = g(&["indstocks"]);
    let now = at(d(2026, 12, 4), 10, 30, 0);
    let h = Harness::new(now);

    // 1. search, quotes, chain snapshots, stream ticks overlaid
    {
        let case = &golden["chain"];
        assert_eq!(dt(&case["now"]), now);
        let dir = TempDir::new("ind-chain");
        let replay = Replay::new(&case["calls"], &["valid-token-xyz"]);
        let mut feed = h.feed(&dir, &replay, "valid-token-xyz");
        let mut res = vec![];
        for q in ["RELIANCE", "NIFTY 50", "NIFTY 24000 CE", "tcs", "BANKNIFTY", "ZZZ", "", "NIFTY 24100"] {
            let mut r = op("search", attempt(feed.search_instruments(q, 5).map(Value::Array)));
            r["query"] = json!(q);
            res.push(r);
        }
        res.push(op("available_expiries", attempt(feed.available_expiries(&now).map(|v| json!(v.into_iter().map(date_iso).collect::<Vec<_>>())))));
        let eq = InstrumentRef::from_value(&feed.search_instruments("RELIANCE", 5).unwrap()[0]);
        res.push(op("quote_hit", attempt(feed.fetch_quote(&eq))));
        res.push(op("frame", frame_rec(feed.fetch_frame(&now))));
        let ce = feed.search_instruments("NIFTY 24000 CE", 5).unwrap()[0].clone();
        let inner = json!({"instrument": "2885", "timestamp": 1796360999000i64, "data": {"close": 2962.0, "prev_close": 2920.0}});
        let raws = [
            serde_json::to_string(&json!(inner.to_string())).unwrap(),
            json!({"instrument": "40000001", "data": {"close": 24088.0, "prev_close": 24000.0, "high": 24120.0}}).to_string(),
            json!({"instrument": "40000107", "data": {"ltp": "15.65"}}).to_string(),
            json!({"instrument": ce["id"], "data": {"close": 148.25, "bid": 148.0, "ask": 148.5, "iv": 12.0, "oi": 5000, "bid_qty": 0}}).to_string(),
            json!({"instrument": "60000", "data": {"last_price": 24130.0}}).to_string(),
            json!({"instrument": "2885", "data": {"volume": 77}}).to_string(),
            json!({"data": {"ltp": 1}}).to_string(),
            json!({"instrument": "1", "data": [1, 2]}).to_string(),
            "not json".to_string(),
            "[1, 2]".to_string(),
            "{}".to_string(),
        ];
        for raw in &raws {
            feed.handle_ws_raw(raw);
        }
        res.push(op("ticks", ticks_json(&feed.live_ticks())));
        res.push(op("quote_stream", attempt(feed.fetch_quote(&eq))));
        res.push(op("quote_code", attempt(feed.fetch_quote(&InstrumentRef::from_value(&json!("NSE:11536"))))));
        res.push(op("quote_unknown", attempt(feed.fetch_quote(&InstrumentRef::from_value(&json!("NSE_99999"))))));
        feed.set_extra_expiries([d(2026, 12, 24), d(2027, 1, 7)].into_iter().collect());
        res.push(op("frame_extra", frame_rec(feed.fetch_frame(&now))));
        res.push(op("day_bar", attempt(feed.fetch_day_bar().map(|b| b.map(|b| b.to_json()).unwrap_or(Value::Null)))));
        res.push(op("indices", attempt(feed.fetch_indices().map(Value::Array))));
        res.push(op("watched", json!(feed.watched())));
        res.push(op("status", feed.status()));
        compare_calls(&replay, &case["calls"], "chain");
        compare_results(&res, &case["results"], "chain");
        exact(&h.take_sleeps(), &case["sleeps"], "chain sleeps");
    }

    // 2. a rejected token
    {
        let case = &golden["rejected"];
        let dir = TempDir::new("ind-rejected");
        let replay = Replay::new(&case["calls"], &["bad-token", "fresh-token-123"]);
        let feed = h.feed(&dir, &replay, "bad-token");
        let res = vec![
            op("ensure", attempt(feed.ensure_instruments(None).map(|_| Value::Null))),
            op("status", feed.status()),
            op("quote", attempt(feed.fetch_quote(&InstrumentRef::from_value(&json!("NSE:2885"))))),
            op("set_token", attempt(feed.set_token("fresh-token-123", None, Some(false)).map(|_| Value::Null))),
            op("status2", feed.status()),
        ];
        compare_calls(&replay, &case["calls"], "rejected");
        compare_results(&res, &case["results"], "rejected");
    }

    // 3. rate limits and failures
    {
        let case = &golden["limits"];
        let dir = TempDir::new("ind-limits");
        let replay = Replay::new(&case["calls"], &["valid-token-xyz"]);
        let feed = h.feed(&dir, &replay, "valid-token-xyz");
        let mut res = vec![];
        for name in ["day_bar_after_429", "day_bar_429s", "day_bar_500", "day_bar_ok", "day_bar_outside"] {
            res.push(op(name, attempt(feed.fetch_day_bar().map(|b| b.map(|b| b.to_json()).unwrap_or(Value::Null)))));
        }
        compare_calls(&replay, &case["calls"], "limits");
        compare_results(&res, &case["results"], "limits");
        exact(&h.take_sleeps(), &case["sleeps"], "limits sleeps");
    }

    // 4. the index strip
    {
        let case = &golden["indices"];
        *h.now.lock() = dt(&case["now"]);
        let dir = TempDir::new("ind-indices");
        let replay = Replay::new(&case["calls"], &["t"]);
        let feed = h.feed(&dir, &replay, "t");
        let mut res = vec![op("indices", attempt(feed.fetch_indices().map(Value::Array)))];
        feed.handle_ws_raw(&json!({"instrument": "40000006", "data": {"ltp": 84100.0, "high": 84200.0, "low": 83500.0, "prev_close": 0}}).to_string());
        res.push(op("indices_cached", attempt(feed.fetch_indices().map(Value::Array))));
        compare_calls(&replay, &case["calls"], "indices");
        compare_results(&res, &case["results"], "indices");
    }
    {
        let case = &golden["indices_early"];
        *h.now.lock() = dt(&case["now"]);
        let dir = TempDir::new("ind-early");
        let replay = Replay::new(&case["calls"], &["t"]);
        let feed = h.feed(&dir, &replay, "t");
        let res = vec![op("indices", attempt(feed.fetch_indices().map(Value::Array)))];
        compare_calls(&replay, &case["calls"], "indices_early");
        compare_results(&res, &case["results"], "indices_early");
    }

    // 5. the token's life
    {
        let case = &golden["token"];
        *h.now.lock() = now;
        let jwt = s(&case["jwt"]);
        let dir = TempDir::new("ind-token");
        let replay = Replay::new(&case["calls"], &[]);
        let mut feed = IndstocksFeed::new(h.options(&dir, &replay, "", None)).unwrap();
        let later = now + chrono::Duration::hours(2);
        let seven = at(d(2026, 12, 4), 7, 0, 0);
        let res = vec![
            op("status_missing", feed.status()),
            op("frame_missing", frame_rec(feed.fetch_frame(&now))),
            op("empty", attempt(feed.set_token("   ", None, None).map(|_| Value::Null))),
            op("jwt", attempt(feed.set_token(jwt, Some(&now), Some(false)).map(|_| Value::Null))),
            op("status_jwt", feed.status()),
            op("token_status_later", json!(feed.token_status(Some(&later)))),
            op("short", attempt(feed.set_token(" abc ", Some(&at(d(2026, 12, 4), 6, 59, 0)), Some(false)).map(|_| Value::Null))),
            op("status_short", feed.status()),
            op("token_status_7am", json!(feed.token_status(Some(&seven)))),
            op("frame_expired", frame_rec(feed.fetch_frame(&seven))),
        ];
        compare_calls(&replay, &case["calls"], "token");
        compare_results(&res, &case["results"], "token");
    }
}

// ---- Groww replay -------------------------------------------------------------------------------------------------

use feeds::groww::*;

struct GrowwReplay {
    calls: Vec<Value>,
    next: Mutex<usize>,
    seen: Mutex<Vec<Value>>,
    tokens: Vec<String>,
}

impl GrowwReplay {
    fn new(calls: &Value, tokens: &[&str]) -> Arc<GrowwReplay> {
        Arc::new(GrowwReplay {
            calls: calls.as_array().unwrap().clone(),
            next: Mutex::new(0),
            seen: Mutex::new(vec![]),
            tokens: tokens.iter().map(|t| format!("Bearer {t}")).collect(),
        })
    }
}

impl GrowwHttp for GrowwReplay {
    fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        params: Option<&[(String, Value)]>,
        json_body: Option<&Value>,
        timeout: f64,
    ) -> FeedResult<(u16, Map<String, Value>)> {
        let mut hdrs = Map::new();
        for (k, v) in headers {
            let v = if k == "Authorization" && self.tokens.contains(v) { "Bearer <token>".to_string() } else { v.clone() };
            hdrs.insert(k.clone(), json!(v));
        }
        self.seen.lock().push(json!({
            "method": method, "url": url, "headers": hdrs, "params": params.map(params_json),
            "json_body": json_body, "timeout": timeout,
        }));
        let i = {
            let mut n = self.next.lock();
            *n += 1;
            *n - 1
        };
        let call = self.calls.get(i).unwrap_or_else(|| panic!("request {i} ({method} {url}) was not recorded"));
        let r = &call["response"];
        Ok((r["status"].as_u64().unwrap() as u16, r["data"].as_object().unwrap().clone()))
    }
}

fn groww_compare_calls(replay: &GrowwReplay, python: &Value, what: &str) {
    let want: Vec<Value> = python.as_array().unwrap().iter().map(|c| c["request"].clone()).collect();
    exact(&Value::Array(replay.seen.lock().clone()), &Value::Array(want), &format!("{what} requests"));
}

#[test]
fn groww_helpers() {
    let h = g(&["groww", "helpers"]);
    let c = cfg();
    let checks: Vec<String> = [("sec", "1700000000"), ("", ""), ("ü", "1")].iter().map(|(s, t)| generate_checksum(s, t)).collect();
    exact(&json!(checks), &h["checksum"], "checksum");
    let extract: Vec<String> = [
        json!({"error": {"message": "m", "code": "c"}}),
        json!({"error": {"code": 7}}),
        json!({"error": {}}),
        json!({"error": "plain"}),
        json!({"error": ""}),
        json!({"message": "msg"}),
        json!({"errorMessage": "em"}),
        json!({"detail": {"x": 1}}),
        json!({"message": ""}),
        json!({}),
    ]
    .iter()
    .map(|d| extract_error(d.as_object().unwrap(), "fb"))
    .collect();
    exact(&json!(extract), &h["extract"], "extract");
    let masks: Vec<String> = ["", "  ", "abc", "abcdefghij", "abcdefghijk", " tok-1234567890 "].iter().map(|t| mask_token(t)).collect();
    exact(&json!(masks), &h["mask"], "mask");
    let exp: Vec<String> = [at(d(2026, 12, 4), 5, 59, 0), at(d(2026, 12, 4), 6, 0, 0), at(d(2026, 12, 4), 23, 0, 0)]
        .iter()
        .map(|t| dt_iso(&next_daily_expiry(t, &c)))
        .collect();
    exact(&json!(exp), &h["expiry_at"], "expiry_at");
    let csv: Vec<Value> = ["2026-12-08", "08-12-2026", "08-Dec-2026", "2026-12-08 15:30:00", "2026-12-08T15:30", "x", ""]
        .iter()
        .map(|t| parse_csv_expiry(t).map(|d| json!(date_iso(d))).unwrap_or(Value::Null))
        .collect();
    exact(&json!(csv), &h["csv_expiry"], "csv_expiry");
    let kinds: Vec<Value> = [json!("U"), json!(" ce "), json!("put"), json!("lower"), json!("X"), Value::Null]
        .iter()
        .map(|k| attempt(kind_to_option_type(k).map(|s| json!(s))))
        .collect();
    exact(&json!(kinds), &h["kind"], "kind");
    let sides: Vec<Value> = [
        json!(1), json!("1"), json!("direct"), json!("BUY"), json!(-1), json!("-1"), json!("inverse"), json!("sell"), json!(1.0),
        json!(true), json!(0), json!("Buy"), Value::Null,
    ]
    .iter()
    .map(|k| attempt(side_to_txn(k).map(|s| json!(s))))
    .collect();
    exact(&json!(sides), &h["side"], "side");
}

struct GrowwHarness {
    now: Arc<Mutex<Dt>>,
    texts: Arc<Mutex<Vec<String>>>,
}

impl GrowwHarness {
    fn options(&self, dir: &TempDir, replay: &Arc<GrowwReplay>, csv: &'static str) -> GrowwOptions {
        let now = self.now.clone();
        let texts = self.texts.clone();
        GrowwOptions {
            cache_dir: Some(dir.path().join("inst")),
            cfg: cfg(),
            http_request: Some(replay.clone() as Arc<dyn GrowwHttp>),
            http_get_text: Some(Arc::new(move |url: &str| {
                texts.lock().push(url.to_string());
                Ok(csv.to_string())
            })),
            clock: Some(Arc::new(move || *now.lock())),
            wall: Some(Arc::new(|| 1796361000.25)),
            ..GrowwOptions::default()
        }
    }
}

const SAMPLE_CSV: &str = "exchange,exchange_token,trading_symbol,groww_symbol,name,instrument_type,segment,series,isin,underlying_symbol,underlying_exchange_token,expiry_date,strike_price,lot_size,tick_size,freeze_quantity,is_reserved,buy_allowed,sell_allowed
NSE,10001,NIFTY08DEC25750CE,NSE-NIFTY-08Dec26-25750-CE,NIFTY CE,CE,FNO,,,NIFTY,,2026-12-08,25750,75,0.05,1800,0,1,1
NSE,10002,NIFTY08DEC25750PE,NSE-NIFTY-08Dec26-25750-PE,NIFTY PE,PE,FNO,,,NIFTY,,2026-12-08,25750,75,0.05,1800,0,1,1
NSE,10003,NIFTY08DEC26050CE,NSE-NIFTY-08Dec26-26050-CE,NIFTY CE,CE,FNO,,,NIFTY,,2026-12-08,26050,75,0.05,1800,0,1,1
NSE,10004,NIFTY08DEC25450PE,NSE-NIFTY-08Dec26-25450-PE,NIFTY PE,PE,FNO,,,NIFTY,,2026-12-08,25450,75,0.05,1800,0,1,1
NSE,10005,NIFTY15DEC25500.5CE,,NIFTY CE,ce,fno,,,nifty,,15-12-2026,25500.456,,0.1,1800,0,1,1
NSE,10006,BANKNIFTY29DECFUT,,BN FUT,FUT,FNO,,,BANKNIFTY,,29-Dec-2026,,30,,1800,0,1,1
,10007,NIFTY22DEC25500PE,,NIFTY PE,PE,FNO,,,NIFTY,,2026-12-22 00:00:00,25500,x,y,1800,0,1,1
NSE,10008,RELIANCE,,REL,EQ,CASH,,,RELIANCE,,,,1,0.05,,0,1,1
NSE,10009,,,blank symbol,CE,FNO,,,NIFTY,,2026-12-08,25800,75,0.05,1800,0,1,1
NSE,10010,NIFTYBAD,,bad expiry,CE,FNO,,,NIFTY,,someday,25800,75,0.05,1800,0,1,1
";

fn legs() -> Vec<Map<String, Value>> {
    [
        json!({"side": "inverse", "kind": "U", "strike": 25750, "expiry": "2026-12-08", "units": 1, "entry": 155.0}),
        json!({"side": "inverse", "kind": "L", "strike": 25750, "expiry": "2026-12-08", "units": "2", "entry": 156.45}),
        json!({"side": "direct", "kind": "U", "strike": 26050, "expiry": "2026-12-08", "units": 1.7, "entry": 46.6}),
        json!({"action": "BUY", "kind": "L", "strike": "25450", "expiry": "2026-12-08", "units": 0, "entry": "54.25"}),
    ]
    .into_iter()
    .map(|v| v.as_object().unwrap().clone())
    .collect()
}

fn orders_json(r: FeedResult<Vec<PreparedOrder>>) -> Value {
    attempt(r.map(|v| Value::Array(v.iter().map(|o| o.to_json()).collect())))
}

fn order_request(kw: &Value) -> OrderRequest {
    let mut o = OrderRequest::new(s(&kw["trading_symbol"]), kw["quantity"].as_i64().unwrap(), s(&kw["transaction_type"]));
    let text = |k: &str| kw.get(k).map(|v| s(v).to_string());
    if let Some(v) = text("order_type") {
        o.order_type = v;
    }
    if let Some(v) = text("product") {
        o.product = v;
    }
    if let Some(v) = text("exchange") {
        o.exchange = v;
    }
    if let Some(v) = text("segment") {
        o.segment = v;
    }
    if let Some(v) = text("validity") {
        o.validity = v;
    }
    o.order_reference_id = text("order_reference_id");
    // the generator wrote the NaN price as null
    o.price = kw.get("price").map(|v| v.as_f64().unwrap_or(f64::NAN));
    o.trigger_price = kw.get("trigger_price").map(|v| v.as_f64().unwrap());
    o
}

#[test]
fn groww_replay() {
    let golden = g(&["groww"]);
    let now = at(d(2026, 12, 4), 10, 30, 0);
    let h = GrowwHarness { now: Arc::new(Mutex::new(now)), texts: Arc::new(Mutex::new(vec![])) };

    // token exchange
    {
        let case = &golden["token"];
        assert_eq!(dt(&case["now"]), now);
        assert_eq!(case["wall"].as_f64(), Some(1796361000.25));
        let dir = TempDir::new("groww-token");
        let replay = GrowwReplay::new(&case["calls"], &[]);
        let t = GrowwTrader::new(GrowwOptions {
            api_key: Some(" key-1 ".into()),
            api_secret: Some("sec-1".into()),
            ..h.options(&dir, &replay, SAMPLE_CSV)
        })
        .unwrap();
        let mut res = vec![op("status", t.status()), op("token", json!(t.access_token()))];
        for _ in 0..5 {
            res.push(op("refresh", attempt(t.refresh_access_token().map(|s| json!(s)))));
        }
        res.push(op("missing_secret", attempt(request_access_token("k", " ", &*replay, None).map(|s| json!(s)))));
        groww_compare_calls(&replay, &case["calls"], "token");
        compare_results(&res, &case["results"], "token");
    }

    let case = &golden["trading"];
    let dir = TempDir::new("groww-trading");
    let replay = GrowwReplay::new(&case["calls"], &["tok-live"]);
    let t = GrowwTrader::new(GrowwOptions {
        access_token: Some("tok-live".into()),
        token_set_at: Some(at(d(2026, 12, 4), 9, 0, 0)),
        ..h.options(&dir, &replay, SAMPLE_CSV)
    })
    .unwrap();
    let mut res = vec![];
    let idx = t.ensure_instruments(None, false).unwrap();
    let mut rows: Vec<(String, String, f64, &str, Value)> = idx
        .iter()
        .map(|(k, v)| (k.0.to_string(), date_iso(k.1), f64::from_bits(k.2), k.3, v.to_json()))
        .collect();
    rows.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)).then(a.2.partial_cmp(&b.2).unwrap()).then(a.3.cmp(b.3)));
    res.push(op("index", json!(rows.into_iter().map(|r| json!([r.0, r.1, r.2, r.3, r.4])).collect::<Vec<_>>())));
    res.push(op("status", t.status()));
    for args in [
        json!({"expiry": "2026-12-08", "strike": 25750, "kind": "U"}),
        json!({"expiry": "2026-12-15T00:00", "strike": 25500.456, "kind": "ce", "underlying": " nifty "}),
        json!({"expiry": "2026-12-08", "strike": 25750.001, "kind": "L"}),
        json!({"expiry": "2026-12-08", "strike": 25751, "kind": "L"}),
        json!({"expiry": "2026-12-08", "strike": 1, "kind": "U", "trading_symbol": " MYSYM "}),
        json!({"expiry": "bad", "strike": 1, "kind": "U"}),
        json!({"expiry": "2026-12-08", "strike": 25750, "kind": "Z"}),
    ] {
        let r = t.resolve_fno_contract(
            args.get("underlying").map(s).unwrap_or("NIFTY"),
            &args["expiry"],
            args["strike"].as_f64().unwrap(),
            &args["kind"],
            args.get("trading_symbol").map(s),
        );
        res.push(op("resolve", attempt(r.map(|c| c.to_json()))));
    }
    let legs = legs();
    let dflt = BasketOptions::default();
    let limit = BasketOptions { order_type: "LIMIT".into(), ..BasketOptions::default() };
    res.push(op("prepare_market", orders_json(t.prepare_basket_orders(&legs, &dflt))));
    res.push(op(
        "prepare_limit",
        orders_json(t.prepare_basket_orders(
            &legs,
            &BasketOptions { order_type: "limit".into(), product: " mis ".into(), limit_buffer_pct: 2.5, unit_multiple: Some(50), ..BasketOptions::default() },
        )),
    ));
    let mut noentry = legs[0].clone();
    noentry.insert("entry".into(), Value::Null);
    res.push(op("prepare_limit_noentry", orders_json(t.prepare_basket_orders(&[noentry], &limit))));
    let mut badside = legs[0].clone();
    badside.insert("side".into(), json!("up"));
    res.push(op("prepare_badside", orders_json(t.prepare_basket_orders(&[badside], &dflt))));
    res.push(op("prepare_empty", orders_json(t.prepare_basket_orders(&[], &dflt))));
    res.push(op("preview_ok", attempt(t.preview_basket(&legs, &dflt))));
    res.push(op("preview_limit", attempt(t.preview_basket(&legs, &BasketOptions { limit_buffer_pct: 1.0, ..limit.clone() }))));
    res.push(op("preview_short", attempt(t.preview_basket(&legs[..3], &dflt))));
    res.push(op("preview_parts", attempt(t.preview_basket(&legs[2..4], &dflt))));
    res.push(op("preview_error", attempt(t.preview_basket(&legs[..1], &dflt))));
    res.push(op("preview_missing", attempt(t.preview_basket(&legs[..1], &dflt))));
    res.push(op("place_ok", attempt(t.place_basket(&legs, &dflt))));
    res.push(op("place_buy_fails", attempt(t.place_basket(&legs, &dflt))));
    res.push(op("place_sell_fails", attempt(t.place_basket(&legs, &limit))));
    for r in case["results"].as_array().unwrap().iter().filter(|r| r["op"] == "place_order") {
        let mut x = op("place_order", attempt(t.place_order(&order_request(&r["args"]))));
        x["args"] = r["args"].clone();
        res.push(x);
    }
    let m = ModifyRequest { quantity: Some(150), price: Some(11.111), trigger_price: Some(10.0), order_type: Some("sl".into()), ..ModifyRequest::default() };
    res.push(op("modify", attempt(t.modify_order(" GMK1 ", &m))));
    let m = ModifyRequest { segment: Some(String::new()), validity: Some("ioc".into()), ..ModifyRequest::default() };
    res.push(op("modify_min", attempt(t.modify_order("GMK1", &m))));
    res.push(op("modify_blank", attempt(t.modify_order("  ", &ModifyRequest::default()))));
    res.push(op("cancel", attempt(t.cancel_order("GMK2", "cash"))));
    res.push(op("detail", attempt(t.order_detail("GMK2", "FNO"))));
    res.push(op("square_off", attempt(t.square_off_position("X", -150, "NSE", "FNO", "NRML"))));
    res.push(op("square_off_zero", attempt(t.square_off_position("X", 0, "NSE", "FNO", "NRML"))));
    res.push(op("orders", attempt(t.list_orders("FNO", 0, 100).map(Value::Array))));
    res.push(op("snapshot", attempt(t.account_snapshot("FNO"))));
    res.push(op("snapshot_401", attempt(t.account_snapshot("FNO"))));
    res.push(op("status_after", t.status()));
    *h.now.lock() = at(d(2026, 12, 5), 6, 0, 0);
    res.push(op("expired", attempt(t.list_holdings().map(Value::Array))));
    res.push(op("status_expired", t.status()));
    *h.now.lock() = now;
    let t2 = GrowwTrader::new(GrowwOptions {
        http_get_text: Some(Arc::new(|_: &str| Ok(String::new()))),
        ..h.options(&dir, &replay, SAMPLE_CSV)
    })
    .unwrap();
    res.push(op("no_token", attempt(t2.user_margin())));
    res.push(op("status_none", t2.status()));
    groww_compare_calls(&replay, &case["calls"], "trading");
    compare_results(&res, &case["results"], "trading");
    exact(&json!(*h.texts.lock()), &case["texts"], "texts");
}

// ---- session_store.backfill -------------------------------------------------------------------------------------

#[test]
fn session_backfill() {
    let cases = g(&["backfill"]).as_array().unwrap();
    assert_eq!(cases.len(), 2);
    for (i, case) in cases.iter().enumerate() {
        let mut saved = case["saved"].clone();
        feeds::session_store::backfill(&mut saved, Some(&case["fresh"]));
        exact(&saved, &case["result"], &format!("backfill {i}"));
    }
    // the field the old session lacked now has the fresh value
    assert_eq!(cases[0]["result"]["cfg"]["record_interval_minutes"], cases[0]["fresh"]["cfg"]["record_interval_minutes"]);
    assert!(cases[0]["saved"]["cfg"].get("record_interval_minutes").is_none());
}

// ---- desk_merge -------------------------------------------------------------------------------------------------

use feeds::desk_merge::{self, MergeDesk};
use rusqlite::types::Value as SqlValue;
use store::telemetry::TelemetryStore;

fn sql_from(v: &Value) -> SqlValue {
    match v {
        Value::Null => SqlValue::Null,
        Value::Object(m) => {
            let (k, x) = m.iter().next().unwrap();
            match k.as_str() {
                "int" => SqlValue::Integer(x.as_i64().unwrap()),
                "real" => SqlValue::Real(x.as_f64().unwrap()),
                "text" => SqlValue::Text(s(x).to_string()),
                other => panic!("unexpected cell kind {other}"),
            }
        }
        other => panic!("unexpected cell {other}"),
    }
}

fn sql_json(v: &SqlValue) -> Value {
    use base64::Engine;
    match v {
        SqlValue::Null => Value::Null,
        SqlValue::Integer(i) => json!({"int": i}),
        SqlValue::Real(f) => json!({"real": f}),
        SqlValue::Text(t) => json!({"text": t}),
        SqlValue::Blob(b) => json!({"blob": base64::engine::general_purpose::STANDARD.encode(b)}),
    }
}

fn insert_rows(conn: &rusqlite::Connection, table: &str, cols: &[&str], rows: &Value) {
    let sql = format!("INSERT INTO {table} ({}) VALUES ({})", cols.join(", "), vec!["?"; cols.len()].join(", "));
    for r in rows.as_array().unwrap() {
        let vals: Vec<SqlValue> = r.as_array().unwrap().iter().map(sql_from).collect();
        conn.execute(&sql, rusqlite::params_from_iter(vals.iter())).unwrap();
    }
}

fn table_rows(conn: &rusqlite::Connection, table: &str, cols: &[&str]) -> Value {
    let mut st = conn.prepare(&format!("SELECT {} FROM {table} ORDER BY rowid", cols.join(", "))).unwrap();
    let rows = st
        .query_map([], |r| (0..cols.len()).map(|i| r.get::<_, SqlValue>(i).map(|v| sql_json(&v))).collect::<Result<Vec<_>, _>>())
        .unwrap();
    Value::Array(rows.map(|r| Value::Array(r.unwrap())).collect())
}

fn all_tables(conn: &rusqlite::Connection) -> Value {
    json!({
        "sim_trades": table_rows(conn, "sim_trades", &desk_merge::TRADE_COLUMNS),
        "sim_trade_changes": table_rows(conn, "sim_trade_changes", &desk_merge::CHANGE_COLUMNS),
        "sim_journal": table_rows(conn, "sim_journal", &desk_merge::JOURNAL_COLUMNS),
    })
}

/// The desk as the merge sees it: a trade store and the simulator's positions and journal.
pub struct TestDesk {
    pub store: Option<TelemetryStore>,
    pub positions: Map<String, Value>,
    pub actions: Vec<Value>,
    pub session_path: Option<std::path::PathBuf>,
    pub db_path: String,
    pub dirty: bool,
}

impl MergeDesk for TestDesk {
    fn has_sim(&self) -> bool {
        true
    }
    fn sim_json(&self) -> Option<Value> {
        Some(json!({"positions": self.positions, "actions": self.actions}))
    }
    fn sim_store(&self) -> Option<&TelemetryStore> {
        self.store.as_ref()
    }
    fn session_path(&self) -> Option<std::path::PathBuf> {
        self.session_path.clone()
    }
    fn db_path(&self) -> String {
        self.db_path.clone()
    }
    fn position_counts(&self) -> (usize, usize) {
        (self.positions.len(), self.positions.values().filter(|p| p["status"] == "open").count())
    }
    fn position_opened_at(&self, id: &str) -> Option<Dt> {
        self.positions.get(id).and_then(|p| p["opened_at"].as_str()).and_then(|t| parse_dt(t, &cfg()))
    }
    fn add_position(&mut self, id: &str, position: Value) -> Result<(), String> {
        self.positions.insert(id.to_string(), position);
        Ok(())
    }
    fn finish_import(&mut self, new_actions: Vec<Value>) {
        self.actions.extend(new_actions);
        desk_merge::sort_actions(&mut self.actions);
        self.dirty = true;
    }
}

fn b64(data: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(data)
}

fn b64d(text: &str) -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(text).unwrap()
}

#[test]
fn desk_merge_bundle() {
    let m = g(&["merge"]);
    let tmp = TempDir::new("merge");
    let c = cfg();

    // the phone desk: its trade history, its running simulator and two set-aside sessions
    std::fs::create_dir_all(tmp.path().join("phone")).unwrap();
    let phone_db = tmp.path().join("phone/desk.db");
    let phone_store = TelemetryStore::open(Some(phone_db.to_str().unwrap()), &c).unwrap();
    {
        let conn = phone_store.conn();
        conn.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
        insert_rows(&conn, "sim_trades", &desk_merge::TRADE_COLUMNS, &m["phone_rows"]["sim_trades"]);
        insert_rows(&conn, "sim_trade_changes", &desk_merge::CHANGE_COLUMNS, &m["phone_rows"]["sim_trade_changes"]);
        insert_rows(&conn, "sim_journal", &desk_merge::JOURNAL_COLUMNS, &m["phone_rows"]["sim_journal"]);
    }
    // the exported database holds the rows as Python's export does
    let exported = desk_merge::db_bytes(&phone_store.conn()).unwrap();
    let path = tmp.path().join("exported.db");
    std::fs::write(&path, &exported).unwrap();
    exact(&all_tables(&rusqlite::Connection::open(&path).unwrap()), &m["exported_rows"], "exported rows");
    // and the database Python exported reads the same here
    let path = tmp.path().join("python.db");
    std::fs::write(&path, b64d(s(&m["db"]))).unwrap();
    exact(&all_tables(&rusqlite::Connection::open(&path).unwrap()), &m["exported_rows"], "python's exported rows");

    let older = &m["older_sim"];
    std::fs::write(
        tmp.path().join("phone/session.pickle.set-aside-20261203-120000"),
        serde_json::to_vec(&json!({"code": "old", "attrs": {"sim": older}})).unwrap(),
    )
    .unwrap();
    std::fs::write(tmp.path().join("phone/session.pickle.set-aside-20261203-130000"), b"not a pickle").unwrap();
    std::fs::write(tmp.path().join("phone/session.pickle.tmp"), b"half written").unwrap();
    let phone = TestDesk {
        store: Some(phone_store),
        positions: m["phone_sim"]["positions"].as_object().unwrap().clone(),
        actions: m["phone_sim"]["actions"].as_array().unwrap().clone(),
        session_path: Some(tmp.path().join("phone/session.pickle")),
        db_path: phone_db.to_string_lossy().into_owned(),
        dirty: false,
    };
    let bundle = desk_merge::export_bundle(&phone, "phone").unwrap();
    let bundle = desk_merge::bundle_from_json(&serde_json::to_string(&bundle).unwrap()).unwrap();
    exact(&bundle["summary"], &m["bundle_summary"], "bundle summary");
    let names: Vec<Value> = bundle["sims"].as_array().unwrap().iter().map(|x| x["name"].clone()).collect();
    exact(&json!(names), &m["bundle_sim_names"], "bundle sims");
    assert_eq!(bundle["format"], desk_merge::FORMAT);
    assert_eq!(bundle["source"], "phone");

    // the laptop desk: a trade imported before and one of its own
    std::fs::create_dir_all(tmp.path().join("laptop")).unwrap();
    let laptop_db = tmp.path().join("laptop/desk.db");
    let laptop_store = TelemetryStore::open(Some(laptop_db.to_str().unwrap()), &c).unwrap();
    insert_rows(&laptop_store.conn(), "sim_trades", &desk_merge::TRADE_COLUMNS, &m["laptop_rows"]["sim_trades"]);
    let mut laptop = TestDesk {
        store: Some(laptop_store),
        positions: m["laptop_sim"]["positions"].as_object().unwrap().clone(),
        actions: m["laptop_sim"]["actions"].as_array().unwrap().clone(),
        session_path: None,
        db_path: laptop_db.to_string_lossy().into_owned(),
        dirty: false,
    };
    let report = desk_merge::import_bundle(&mut laptop, &bundle, "").unwrap();
    compare_report(&report, &m["report"], "report");
    assert!(laptop.dirty);
    exact(&all_tables(&laptop.store.as_ref().unwrap().conn()), &m["after_rows"], "rows after the import");
    exact(&Value::Object(laptop.positions.clone()), &m["after_positions"], "positions after the import");
    let order: Vec<&String> = laptop.positions.keys().collect();
    let want: Vec<&String> = m["after_positions"].as_object().unwrap().keys().collect();
    assert_eq!(order, want, "position order");
    exact(&json!(laptop.actions), &m["after_actions"], "actions after the import");
    let again = desk_merge::import_bundle(&mut laptop, &bundle, "P-").unwrap();
    compare_report(&again, &m["again"], "again");

    // the Python bundle's own database imports the same rows
    let mut py_bundle = bundle.clone();
    py_bundle["db"] = m["db"].clone();
    py_bundle["sims"] = json!([]);
    let fresh_db = tmp.path().join("fresh.db");
    let mut fresh = TestDesk {
        store: Some(TelemetryStore::open(Some(fresh_db.to_str().unwrap()), &c).unwrap()),
        positions: Map::new(),
        actions: vec![],
        session_path: None,
        db_path: fresh_db.to_string_lossy().into_owned(),
        dirty: false,
    };
    let r = desk_merge::import_bundle(&mut fresh, &py_bundle, "").unwrap();
    assert_eq!(r["trades_added"], 3);

    for case in m["decode"].as_array().unwrap() {
        let r = desk_merge::decode_bundle(&case["bundle"])
            .map(|(db, sims)| json!([[b64(&db)], sims.iter().map(|(n, d)| json!([n, b64(d)])).collect::<Vec<_>>()]))
            .map_err(BrokerError::Value);
        exact(&attempt(r), &case["result"], &format!("decode {}", case["bundle"]));
    }
    let big = "x".repeat(desk_merge::MAX_IMPORT_BYTES + 1);
    exact(&attempt(desk_merge::bundle_from_json(&big).map_err(BrokerError::Value)), &m["too_large"], "too large");
}

/// The import reports match, except the wording of why a Python pickle cannot be read here.
fn compare_report(mine: &Value, python: &Value, what: &str) {
    let mut a = mine.clone();
    let mut b = python.clone();
    let names = |v: &mut Value| -> Vec<String> {
        let list = v["unreadable"].take();
        list.as_array().unwrap().iter().map(|x| s(x).split(':').next().unwrap().to_string()).collect()
    };
    assert_eq!(names(&mut a), names(&mut b), "{what}: unreadable sessions");
    exact(&a, &b, what);
}
