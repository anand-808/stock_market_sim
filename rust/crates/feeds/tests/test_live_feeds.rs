//! tests/test_live_feeds.py (the parts without DeskState), plus the real transports against local servers on
//! 127.0.0.1: the persistent per-host HTTP agent with its timing ring, and the WebSocket price stream.
mod common;

use chrono::{Duration, NaiveDate};
use common::*;
use dcore::clock::Dt;
use dcore::model::Kind;
use feeds::feeds::*;
use feeds::http::{self, HttpResponse};
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::sync::Arc;

type Get = Arc<dyn IndstocksHttp>;

/// `_sample_http(exp_iso)`.
fn sample_http(exp_iso: &str) -> Get {
    let index_csv = "EXCH,SEGMENT,SECURITY_ID\nNSE,NIFTY 50,40000001\nNSE,India VIX,40000107\n".to_string();
    let equity_csv = "EXCH,SEGMENT,SECURITY_ID,TRADING_SYMBOL,SYMBOL_NAME\nNSE,E,2885,RELIANCE,RELIANCE INDUSTRIES LTD\n\
                      NSE,E,11536,TCS,TATA CONSULTANCY SERVICES LTD\n"
        .to_string();
    let mut fno = vec!["EXCH,SEGMENT,SECURITY_ID,INSTRUMENT_NAME,EXPIRY_CODE,TRADING_SYMBOL,STRIKE_PRICE,OPTION_TYPE".to_string()];
    let mut strikes = Map::new();
    let mut sid = 50000;
    for i in -6..=6 {
        let strike = 24000 + i * 50;
        let (ce, pe) = (sid.to_string(), (sid + 1).to_string());
        sid += 2;
        fno.push(format!("NSE,D,{ce},OPTIDX,{exp_iso},NIFTY-{exp_iso}-{strike}-CE,{strike},CE"));
        fno.push(format!("NSE,D,{pe},OPTIDX,{exp_iso},NIFTY-{exp_iso}-{strike}-PE,{strike},PE"));
        let s = strike as f64;
        strikes.insert(
            strike.to_string(),
            json!({
                "ce": {"security_id": ce, "last_price": (24050.0 - s + 60.0f64).max(5.0), "top_bid_price": 59.0, "top_ask_price": 61.0, "oi": 100000, "volume": 50000, "iv": 13.5},
                "pe": {"security_id": pe, "last_price": (s - 24050.0 + 60.0f64).max(5.0), "top_bid_price": 59.0, "top_ask_price": 61.0, "oi": 120000, "volume": 45000, "iv": 14.0},
            }),
        );
    }
    let fno_csv = fno.join("\n") + "\n";
    let exp = exp_iso.to_string();
    Arc::new(move |url: &str, _h: &[(String, String)], params: &[(String, Value)], _t: f64| -> Result<HttpResponse, String> {
        let p = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or(Value::Null);
        if url.ends_with("/market/instruments") {
            let text = match p("source").as_str() {
                Some("index") => &index_csv,
                Some("equity") => &equity_csv,
                Some("fno") => &fno_csv,
                _ => return Ok(HttpResponse::new(404, "not found")),
            };
            return Ok(HttpResponse::new(200, text.clone()));
        }
        if url.ends_with("/market/option-chain") {
            return Ok(HttpResponse::json(200, &json!({"status": "success", "data": {"underlying_ltp": 24050.0, "expiry": exp, "strikes": strikes}})));
        }
        if url.ends_with("/market/quotes/ltp") {
            return Ok(HttpResponse::json(200, &json!({"status": "success", "data": {"NIDX_40000107": {"live_price": 15.4}}})));
        }
        if url.ends_with("/market/quotes/full") {
            let code = p("scrip-codes").as_str().unwrap_or("").to_string();
            let mut data = Map::new();
            data.insert(code, json!({"live_price": 2955.5, "prev_close": 2920.0, "bid_price": 2955.0, "ask_price": 2956.0, "volume": 123456}));
            return Ok(HttpResponse::json(200, &json!({"data": data})));
        }
        Ok(HttpResponse::new(404, "not found"))
    })
}

fn opts(dir: &TempDir, http_get: Get, token: &str) -> IndstocksOptions {
    IndstocksOptions {
        token: Some(token.into()),
        cache_dir: dir.path().to_path_buf(),
        cfg: cfg(),
        http_get: Some(http_get),
        auto_stream: false,
        ..IndstocksOptions::default()
    }
}

fn pinned(now: Dt) -> Option<Clock> {
    Some(Arc::new(move || now))
}

#[test]
fn indstocks_daily_token_expiry() {
    let c = cfg();
    let seven = chrono::NaiveTime::from_hms_opt(7, 0, 0).unwrap();
    assert_eq!(next_daily_reset(&at(d(2026, 12, 4), 6, 15, 0), seven, &c), at(d(2026, 12, 4), 7, 0, 0));
    let issued = at(d(2026, 12, 4), 10, 30, 0);
    assert_eq!(next_daily_reset(&issued, seven, &c), at(d(2026, 12, 5), 7, 0, 0));

    let dir = TempDir::new("expiry");
    let mut feed =
        IndstocksFeed::new(IndstocksOptions { token_set_at: Some(issued), ..opts(&dir, sample_http("2026-12-10"), "tok-123456") }).unwrap();
    assert_eq!(feed.token_status(Some(&(issued + Duration::hours(2)))), "active");
    let next_morning = at(d(2026, 12, 5), 7, 0, 0);
    assert_eq!(feed.token_status(Some(&next_morning)), "expired");
    let err = feed.fetch_frame(&next_morning).unwrap_err();
    assert!(err.is_token_expired(), "{err:?}");
}

#[test]
fn indstocks_401_marks_token_expired() {
    let dir = TempDir::new("401");
    let unauthorized: Get = Arc::new(|_: &str, _: &[(String, String)], _: &[(String, Value)], _: f64| Ok(HttpResponse::new(401, "expired")));
    let feed = IndstocksFeed::new(opts(&dir, unauthorized, "bad-token")).unwrap();
    let err = feed.ensure_instruments(None).unwrap_err();
    assert!(err.is_token_expired() && err.is_broker_error(), "{err:?}");
    assert_eq!(feed.status()["token_status"], "expired");
}

#[test]
fn indstocks_search_quote_and_ws_overlay() {
    let now = at(d(2026, 12, 4), 10, 30, 0);
    let dir = TempDir::new("overlay");
    let seen = Arc::new(Mutex::new(vec![]));
    let seen2 = seen.clone();
    let mut feed = IndstocksFeed::new(IndstocksOptions {
        token_set_at: Some(now),
        clock: pinned(now),
        on_tick: Some(Arc::new(move |t: &Tick| seen2.lock().push(t.id.clone()))),
        ..opts(&dir, sample_http("2026-12-10"), "valid-token-xyz")
    })
    .unwrap();

    let eq_hits = feed.search_instruments("RELIANCE", 20).unwrap();
    assert_eq!(eq_hits[0]["symbol"], "RELIANCE");
    assert_eq!(eq_hits[0]["ws_code"], "NSE:2885");
    let idx_hits = feed.search_instruments("NIFTY 50", 20).unwrap();
    assert_eq!(idx_hits[0]["ws_code"], "NIDX:40000001");
    let opt_hits = feed.search_instruments("NIFTY 24000 CE", 20).unwrap();
    assert_eq!(opt_hits[0]["strike"], 24000.0);
    assert_eq!(opt_hits[0]["option_type"], "CE");

    let eq = InstrumentRef::from_value(&eq_hits[0]);
    let quote = feed.fetch_quote(&eq).unwrap();
    assert!(approx(quote["ltp"].as_f64().unwrap(), 2955.5));
    assert!(approx(quote["change"].as_f64().unwrap(), 35.5));

    // double-encoded JSON tick (mode=quote sends data.close and data.prev_close)
    let inner = json!({"instrument": "2885", "timestamp": 1796361000000i64, "data": {"close": 2962.0, "prev_close": 2920.0}}).to_string();
    let raw = serde_json::to_string(&inner).unwrap();
    assert_eq!(parse_ws_message(&raw).unwrap()["instrument"], "2885");
    feed.handle_ws_raw(&raw);
    assert_eq!(seen.lock().len(), 1);
    assert!(approx(feed.fetch_quote(&eq).unwrap()["ltp"].as_f64().unwrap(), 2962.0));

    let ce_id = opt_hits[0]["id"].as_str().unwrap().to_string();
    feed.handle_ws_raw(&json!({"instrument": "40000001", "data": {"close": 24088.0, "prev_close": 24000.0}}).to_string());
    feed.handle_ws_raw(&json!({"instrument": "40000107", "data": {"close": 15.65}}).to_string());
    feed.handle_ws_raw(&json!({"instrument": ce_id, "data": {"close": 148.25, "bid": 148.0, "ask": 148.5}}).to_string());
    let frame = feed.fetch_frame(&now).unwrap();
    assert!(approx(frame.spot, 24088.0));
    assert!(approx(frame.vix, 15.65));
    let expiry = NaiveDate::parse_from_str(opt_hits[0]["expiry"].as_str().unwrap(), "%Y-%m-%d").unwrap();
    let ce_row = frame.lookup(expiry, 24000.0, Kind::Upper).unwrap();
    assert!(approx(ce_row.ltp, 148.25));
    assert!(approx(ce_row.iv, 0.135)); // normalised from 13.5 %
}

#[test]
fn broker_registry_and_factory() {
    let brokers: Map<String, Value> =
        available_brokers().into_iter().map(|b| (b["key"].as_str().unwrap().to_string(), b)).collect();
    for k in ["indstocks", "kite", "groww"] {
        assert!(brokers.contains_key(k));
    }
    assert_eq!(brokers["indstocks"]["implemented"], true);
    assert_eq!(brokers["kite"]["implemented"], false);

    // the live-mode part of the Python test, without the desk: a token from the broker page makes a working feed
    let c = cfg();
    let now = dcore::clock::now_local(&c);
    let next_week = dcore::clock::date_iso(now.date_naive() + Duration::days(7));
    let dir = TempDir::new("registry");
    let missing = create_broker_feed("indstocks", None, &c, opts(&dir, sample_http(&next_week), "")).unwrap();
    assert_eq!(missing.status()["token_status"], "missing");
    let creds = json!({"token": "live-tok-999"});
    let mut feed = create_broker_feed(" Indstocks ", creds.as_object(), &c, opts(&dir, sample_http(&next_week), "ignored")).unwrap();
    assert_eq!(feed.status()["token_status"], "active");
    assert_eq!(feed.as_indstocks().unwrap().token(), "live-tok-999");
    let frame = feed.fetch_frame(&now).unwrap();
    assert!(approx(frame.spot, 24050.0));
    let hits = feed.search_instruments("TCS", 20).unwrap();
    assert_eq!(hits[0]["symbol"], "TCS");
    let tcs = InstrumentRef::from_value(&hits[0]);
    feed.watch(std::slice::from_ref(&tcs));
    assert!(feed.as_indstocks().unwrap().watched().contains(&"NSE:11536".to_string()));
    assert!(approx(feed.fetch_quote(&tcs).unwrap()["ltp"].as_f64().unwrap(), 2955.5));
    feed.as_indstocks().unwrap().handle_ws_raw(&json!({"instrument": "11536", "data": {"ltp": 2970.0}}).to_string());
    assert_eq!(feed.live_ticks()["11536"].ltp, Some(2970.0));
    assert!(approx(feed.fetch_quote(&tcs).unwrap()["ltp"].as_f64().unwrap(), 2970.0));

    let kite = create_broker_feed("kite", Some(&Map::new()), &c, IndstocksOptions::default()).unwrap();
    assert_eq!(kite.name(), "kite");
    assert!(!kite.supports_live_stream());
}

#[test]
fn index_strip_day_figures_from_the_quote_else_from_todays_candles() {
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let calls2 = calls.clone();
    let get: Get = Arc::new(move |url: &str, _h: &[(String, String)], params: &[(String, Value)], _t: f64| -> Result<HttpResponse, String> {
        calls2.lock().push(url.to_string());
        if url.ends_with("/market/quotes/full") {
            return Ok(HttpResponse::json(
                200,
                &json!({"data": {
                    "NIDX_40000001": {"live_price": 25900.0, "prev_close": 25719.45, "day_open": 25800.0, "day_high": 25950.0, "day_low": 25750.0},
                    "NIDX_40000003": {"live_price": 64000.0, "prev_close": 63518.4},
                    "BIDX_40000006": {"live_price": 84000.0, "prev_close": 83647.5}}}),
            ));
        }
        if url.contains("/market/historical/5minute") {
            let codes = params.iter().find(|(k, _)| k == "scrip-codes").map(|(_, v)| v.clone());
            assert_eq!(codes, Some(json!("NIDX_40000001,NIDX_40000003,BIDX_40000006")));
            let candles = json!([{"ts": 1, "o": 63600.0, "h": 63900.0, "l": 63550.0, "c": 63800.0, "v": 0},
                                 {"ts": 2, "o": 63800.0, "h": 64100.0, "l": 63700.0, "c": 64000.0, "v": 0}]);
            return Ok(HttpResponse::json(200, &json!({"data": {"NIDX_40000003": {"candles": candles}}})));
        }
        Ok(HttpResponse::new(404, "not found"))
    });
    let dir = TempDir::new("strip");
    let feed = IndstocksFeed::new(IndstocksOptions { clock: pinned(at(d(2026, 12, 11), 11, 0, 0)), ..opts(&dir, get, "t") }).unwrap();
    let got: Map<String, Value> =
        feed.fetch_indices().unwrap().into_iter().map(|i| (i["key"].as_str().unwrap().to_string(), i)).collect();
    let ohl = |k: &str| (got[k]["open"].clone(), got[k]["high"].clone(), got[k]["low"].clone());
    assert_eq!(ohl("NIFTY"), (json!(25800.0), json!(25950.0), json!(25750.0)));
    assert_eq!(ohl("BANKNIFTY"), (json!(63600.0), json!(64100.0), json!(63550.0)));
    assert_eq!(got["SENSEX"]["open"], Value::Null); // neither the quote nor a candle: left blank
    feed.fetch_indices().unwrap();
    assert_eq!(calls.lock().iter().filter(|u| u.contains("/market/historical/")).count(), 1); // once a minute
}

// ---- the real transports, against servers on 127.0.0.1 ---------------------------------------------------------------

#[test]
fn feed_over_the_persistent_agent_with_timings() {
    let server = LocalHttp::start(Arc::new(|req: &SeenRequest| {
        let body = json!({"data": {"NSE_2885": {"live_price": 2955.5, "prev_close": 2920.0}}}).to_string().into_bytes();
        if req.header("accept-encoding").is_some_and(|v| v.contains("gzip")) {
            (200, vec![("Content-Type".into(), "application/json".into()), ("Content-Encoding".into(), "gzip".into())], gzip(&body))
        } else {
            (200, vec![("Content-Type".into(), "application/json".into())], body)
        }
    }));
    let dir = TempDir::new("agent");
    let feed = IndstocksFeed::new(IndstocksOptions {
        token: Some("tok-local".into()),
        cache_dir: dir.path().to_path_buf(),
        auto_stream: false,
        base_url: server.url(""),
        ..IndstocksOptions::default()
    })
    .unwrap();
    http::set_http_timing(true);
    let before = http::http_timing_seq();
    for _ in 0..3 {
        let q = feed.fetch_quote(&InstrumentRef::from_value(&json!("NSE:2885"))).unwrap();
        assert!(approx(q["ltp"].as_f64().unwrap(), 2955.5));
    }
    let reqs = server.requests();
    assert_eq!(reqs.len(), 3);
    for r in &reqs {
        assert_eq!(r.method, "GET");
        assert_eq!(r.target, "/market/quotes/full?scrip-codes=NSE_2885");
        assert_eq!(r.header("authorization"), Some("tok-local"));
        assert!(r.header("accept-encoding").unwrap_or("").contains("gzip"));
    }
    // one keep-alive connection for the three calls
    assert!(reqs.iter().all(|r| r.connection == reqs[0].connection));
    let mine: Vec<_> = http::http_timings_since(before).into_iter().filter(|t| t.host == "127.0.0.1" && t.path == "/market/quotes/full").collect();
    assert_eq!(mine.len(), 3);
    assert_eq!(mine[0].new_connection, Some(true));
    assert!(mine[1..].iter().all(|t| t.new_connection == Some(false)));
    for t in &mine {
        assert_eq!((t.method.as_str(), t.path.as_str(), t.status), ("GET", "/market/quotes/full", 200));
        assert!(t.bytes > 20 && t.total_ms >= 0.0 && t.error.is_none());
        assert_eq!(t.to_json()["path"], "/market/quotes/full");
    }
}

#[test]
fn many_quotes_in_one_call_keep_their_order() {
    let calls = Arc::new(Mutex::new(vec![]));
    let calls2 = calls.clone();
    let get: Get = Arc::new(move |url: &str, _h: &[(String, String)], params: &[(String, Value)], _t: f64| -> Result<HttpResponse, String> {
        calls2.lock().push((url.to_string(), params.iter().find(|(k, _)| k == "scrip-codes").map(|(_, v)| v.clone())));
        Ok(HttpResponse::json(200, &json!({"data": {"NFO_2": {"live_price": 12.5}, "NFO_1": {"live_price": 40.0, "bid": 39.8}}})))
    });
    let dir = TempDir::new("quotes");
    let feed = IndstocksFeed::new(opts(&dir, get, "t")).unwrap();
    let watched = feed.watched();
    let refs: Vec<InstrumentRef> = ["NFO:1", "NFO:3", "NFO:2"].iter().map(|c| InstrumentRef::from_value(&json!(c))).collect();
    let q = feed.fetch_quotes(&refs).unwrap().unwrap();
    assert_eq!((q[0].as_ref().unwrap()["ltp"].as_f64(), q[2].as_ref().unwrap()["ltp"].as_f64()), (Some(40.0), Some(12.5)));
    assert!(q[1].is_none(), "the broker gave nothing for it");
    let calls = calls.lock();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].0.ends_with("/market/quotes/full"));
    assert_eq!(calls[0].1, Some(json!("NFO_1,NFO_3,NFO_2")));
    assert_eq!(feed.watched(), watched, "a book of trades does not fill the stream's watch list");
}

#[test]
fn http_call_reports_status_and_transport_errors() {
    let server = LocalHttp::start(Arc::new(|req: &SeenRequest| match req.target.as_str() {
        "/slow-down" => (429, vec![("Retry-After".into(), "2".into())], b"later".to_vec()),
        _ => (200, vec![], [req.method.as_bytes(), b" ", &req.body[..]].concat()),
    }));
    let r = http::http_call("GET", &server.url("/slow-down"), &[], None, 5.0).unwrap();
    assert_eq!((r.status, r.header("Retry-After"), r.text().as_str()), (429, Some("2"), "later"));
    let r = http::http_call("POST", &server.url("/echo"), &[("Content-Type".into(), "application/json".into())], Some(b"{\"a\": 1}"), 5.0)
        .unwrap();
    assert_eq!(r.text(), "POST {\"a\": 1}");
    // nothing listens on this port
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    assert!(http::http_call("GET", &format!("http://127.0.0.1:{closed}/"), &[], None, 2.0).is_err());
    assert_eq!(http::build_url("https://h/x", &http::params(&[("a b", json!("c&d")), ("n", json!(5)), ("z", Value::Null)])), "https://h/x?a+b=c%26d&n=5");
}

// ---- the WebSocket stream -------------------------------------------------------------------------------------------

/// A one-connection WebSocket server: answers the handshake (or refuses it with `refuse`), reads the client's
/// first text frame, then sends `messages` and waits for the client to go away.
fn ws_server(refuse: Option<u16>, messages: Vec<String>) -> (u16, Arc<Mutex<Vec<String>>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let got = Arc::new(Mutex::new(vec![]));
    let got2 = got.clone();
    std::thread::spawn(move || {
        let Ok((mut s, _)) = listener.accept() else { return };
        let mut buf = vec![];
        let mut chunk = [0u8; 4096];
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = s.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                return;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        let head = String::from_utf8_lossy(&buf).to_string();
        got2.lock().push(head.clone());
        if let Some(code) = refuse {
            let _ = s.write_all(format!("HTTP/1.1 {code} Unauthorized\r\nContent-Length: 0\r\n\r\n").as_bytes());
            return;
        }
        let key = head
            .lines()
            .filter_map(|l| l.split_once(':'))
            .find(|(k, _)| k.trim().eq_ignore_ascii_case("sec-websocket-key"))
            .map(|(_, v)| v.trim().to_string())
            .unwrap();
        let reply = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
            feeds::ws::accept_key(&key)
        );
        s.write_all(reply.as_bytes()).unwrap();
        // the client's subscribe frame (masked)
        let mut frame = vec![];
        let text = loop {
            if let Some(t) = read_client_text(&frame) {
                break t;
            }
            let n = s.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                return;
            }
            frame.extend_from_slice(&chunk[..n]);
        };
        got2.lock().push(text);
        for m in messages {
            let mut f = vec![0x81u8];
            let b = m.as_bytes();
            if b.len() < 126 {
                f.push(b.len() as u8);
            } else {
                f.push(126);
                f.extend_from_slice(&(b.len() as u16).to_be_bytes());
            }
            f.extend_from_slice(b);
            s.write_all(&f).unwrap();
        }
        s.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
        while s.read(&mut chunk).unwrap_or(0) > 0 {}
    });
    (port, got)
}

fn read_client_text(buf: &[u8]) -> Option<String> {
    if buf.len() < 2 {
        return None;
    }
    assert_eq!(buf[0] & 0x0F, 1, "a text frame");
    assert!(buf[1] & 0x80 != 0, "client frames are masked");
    let (len, mut at) = match buf[1] & 0x7F {
        126 => (u16::from_be_bytes([*buf.get(2)?, *buf.get(3)?]) as usize, 4),
        127 => panic!("unexpectedly long frame"),
        n => (n as usize, 2),
    };
    let mask: Vec<u8> = buf.get(at..at + 4)?.to_vec();
    at += 4;
    let payload = buf.get(at..at + len)?;
    Some(String::from_utf8(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]).collect()).unwrap())
}

fn wait_until(mut ok: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    false
}

#[test]
fn stream_subscribes_and_overlays_ticks() {
    let tick = json!({"instrument": "40000001", "data": {"ltp": 24111.5, "prev_close": 24000.0}}).to_string();
    let (port, got) = ws_server(None, vec![serde_json::to_string(&tick).unwrap()]);
    let dir = TempDir::new("ws");
    let feed = IndstocksFeed::new(IndstocksOptions {
        ws_url: format!("ws://127.0.0.1:{port}/api/v1/ws/prices"),
        ..opts(&dir, sample_http("2026-12-10"), "ws-token-1")
    })
    .unwrap();
    feed.start_stream();
    assert!(wait_until(|| feed.ticks().contains_key("40000001")), "no tick arrived");
    assert_eq!(feed.ticks()["40000001"].ltp, Some(24111.5));
    assert_eq!(feed.status()["stream_active"], true);
    let seen = got.lock().clone();
    assert!(seen[0].starts_with("GET /api/v1/ws/prices HTTP/1.1\r\n"));
    assert!(seen[0].contains("\r\nAuthorization: ws-token-1\r\n"));
    let sub: Value = serde_json::from_str(&seen[1]).unwrap();
    assert_eq!(sub["action"], "subscribe");
    assert_eq!(sub["mode"], "quote");
    assert_eq!(sub["instruments"], json!(feed.watched()));
    feed.close_and_join(5.0);
    assert!(!feed.stream_thread_alive());
}

#[test]
fn stream_refused_with_401_marks_the_token_expired() {
    let (port, _got) = ws_server(Some(401), vec![]);
    let dir = TempDir::new("ws401");
    let feed = IndstocksFeed::new(IndstocksOptions {
        ws_url: format!("ws://127.0.0.1:{port}/"),
        ..opts(&dir, sample_http("2026-12-10"), "ws-token-2")
    })
    .unwrap();
    feed.start_stream();
    assert!(wait_until(|| feed.status()["token_status"] == "expired"), "{}", feed.status());
    assert!(feed.status()["last_error"].as_str().unwrap_or("").contains("401"));
    feed.close_and_join(5.0);
}

/// The page's wider chain: the frame the models read is the same as without it, the rest is kept apart, and the broker
/// is asked once per expiry either way.
#[test]
fn far_strikes_are_kept_out_of_the_frame() {
    let base = sample_http("2026-12-10");
    let asked: Arc<Mutex<Vec<i64>>> = Arc::default();
    // the broker's behaviour: `strike_count` strikes each side of the at-the-money one (24050)
    let seen = asked.clone();
    let http: Get = Arc::new(move |url: &str, h: &[(String, String)], params: &[(String, Value)], t: f64| {
        if !url.ends_with("/market/option-chain") {
            return base.get(url, h, params, t);
        }
        let n = params.iter().find(|(k, _)| k == "strike_count").and_then(|(_, v)| v.as_i64()).unwrap();
        seen.lock().push(n);
        let mut strikes = Map::new();
        for i in -n..=n {
            let k = 24050 + i * 50;
            let leg = |id: &str| json!({"security_id": format!("{id}{k}"), "last_price": 110.0, "previous_close_price": 100.0, "oi": 1000, "previous_oi": 800, "volume": 10, "iv": 13.0});
            strikes.insert(k.to_string(), json!({"ce": leg("c"), "pe": leg("p")}));
        }
        Ok(HttpResponse::json(200, &json!({"status": "success", "data": {"underlying_ltp": 24061.0, "strikes": strikes}})))
    });
    let now = at(d(2026, 12, 4), 11, 0, 0);
    let dir = TempDir::new("far");
    let plain = IndstocksFeed::new(opts(&dir, http.clone(), "tok-123456")).unwrap();
    let wide = IndstocksFeed::new(IndstocksOptions { display_each_side: 50, ..opts(&dir, http, "tok-123456") }).unwrap();
    let (a, b) = (plain.fetch_chain(&now).unwrap(), wide.fetch_chain(&now).unwrap());
    let key = |f: &dcore::ChainFrame| {
        let mut v: Vec<(i64, bool)> = f.rows.iter().map(|r| (r.strike as i64, r.kind == Kind::Upper)).collect();
        v.sort();
        v
    };
    assert_eq!(key(&a), key(&b));
    assert_eq!((b.rows.len(), b.strikes(d(2026, 12, 10)).first().copied()), (82, Some(23050.0)));
    assert_eq!(*asked.lock(), vec![20, 50]);
    let x = wide.chain_extra(d(2026, 12, 10)).unwrap();
    assert_eq!(x.far.len(), 2 * 60);
    assert!(x.far.iter().all(|r| (r.strike - 24050.0).abs() > 1000.0));
    assert_eq!((x.prev_close.len(), x.prev_oi.len()), (2 * 101, 2 * 101));
    assert!(plain.chain_extra(d(2026, 12, 10)).unwrap().far.is_empty());
}

/// A later expiry someone looks at: when the broker refuses it, the nearest ones still come.
#[test]
fn a_later_expiry_that_fails_does_not_take_the_chain_away() {
    let days = ["2026-12-10", "2026-12-17", "2026-12-24"];
    let one = sample_http(days[0]);
    let refused = Arc::new(Mutex::new(days[2]));
    let which = refused.clone();
    let get: Get = Arc::new(move |url: &str, h: &[(String, String)], params: &[(String, Value)], t: f64| -> Result<HttpResponse, String> {
        let p = |k: &str| params.iter().find(|(n, _)| n == k).and_then(|(_, v)| v.as_str()).unwrap_or("").to_string();
        if url.ends_with("/market/option-chain") && p("expiry") == *which.lock() {
            return Ok(HttpResponse::new(400, "Invalid expiry"));
        }
        let got = one.get(url, h, params, t)?;
        if !(url.ends_with("/market/instruments") && p("source") == "fno") {
            return Ok(got);
        }
        // the same contracts on all three days
        let text = got.text();
        let rows: Vec<String> = days.iter().flat_map(|d| text.lines().skip(1).map(|l| l.replace(days[0], d)).collect::<Vec<_>>()).collect();
        Ok(HttpResponse::new(200, format!("{}\n{}\n", text.lines().next().unwrap(), rows.join("\n"))))
    });
    let dir = TempDir::new("ind-later-fails");
    let now = at(d(2026, 12, 8), 10, 0, 0);
    let feed = IndstocksFeed::new(IndstocksOptions { token_set_at: Some(now), clock: pinned(now), sleep: Some(Arc::new(|_| {})), ..opts(&dir, get, "tok-123456") }).unwrap();
    feed.set_extra_expiries([d(2026, 12, 24)].into_iter().collect());
    let have = |f: &IndstocksFeed| f.fetch_chain(&now).map(|c| c.expiries());
    assert_eq!(have(&feed).unwrap(), [d(2026, 12, 10), d(2026, 12, 17)]);
    *refused.lock() = "none";
    assert_eq!(have(&feed).unwrap().len(), 3);
    // one of the nearest is needed by everything: that is still an error
    *refused.lock() = days[1];
    assert!(have(&feed).is_err());
}
