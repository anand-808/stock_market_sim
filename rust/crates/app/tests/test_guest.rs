//! A guest looks at the desk (`server::guest`, `dcore::guest`): whatever it opens, the desk, its database, its messages and
//! what it asks the broker for stay what they are without it.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use app::feed::DeskFeed;
use app::state::{DeskOptions, DeskState};
use chrono::NaiveDate;
use common::*;
use dcore::{ChainFrame, Dt};
use feeds::feeds::{BrokerError, FeedResult};
use serde_json::{json, Value};
use server::{Desk, Payload};

#[derive(Default)]
struct Calls {
    chain: AtomicUsize,
    index: AtomicUsize,
    quotes: AtomicUsize,
    watched: AtomicUsize,
    streams: AtomicUsize,
    expiries: Mutex<Vec<BTreeSet<NaiveDate>>>,
}

struct Feed {
    frame: ChainFrame,
    calls: Arc<Calls>,
    down: Arc<std::sync::atomic::AtomicBool>,
}

impl DeskFeed for Feed {
    fn name(&self) -> String {
        "indstocks".into()
    }
    fn fetch_frame(&self, now: &Dt) -> FeedResult<ChainFrame> {
        self.calls.chain.fetch_add(1, Ordering::SeqCst);
        if self.down.load(Ordering::SeqCst) {
            return Err(BrokerError::Broker("HTTP 429 Too many requests".into()));
        }
        Ok(ChainFrame { ts: *now, ..self.frame.clone() })
    }
    fn supports_live_stream(&self) -> bool {
        true
    }
    fn has_start_stream(&self) -> bool {
        true
    }
    fn start_stream(&self) {
        self.calls.streams.fetch_add(1, Ordering::SeqCst);
    }
    fn watch(&self, _i: &[Value]) {
        self.calls.watched.fetch_add(1, Ordering::SeqCst);
    }
    fn status(&self) -> Value {
        json!({"broker": "indstocks", "token_status": "active", "token_masked": "••••zq9xw1", "connected": true, "last_error": null})
    }
    fn token_status(&self) -> Option<String> {
        Some("active".into())
    }
    fn is_token_expired(&self) -> Option<bool> {
        Some(false)
    }
    fn search_instruments(&self, q: &str, _limit: usize) -> FeedResult<Vec<Value>> {
        Ok(vec![json!({"id": "2885", "symbol": q, "name": q, "segment": "EQUITY", "exchange": "NSE", "rest_code": "NSE_2885"})])
    }
    fn fetch_quote(&self, i: &Value) -> FeedResult<Value> {
        self.calls.quotes.fetch_add(1, Ordering::SeqCst);
        let mut q = if i.is_object() { i.clone() } else { json!({"rest_code": i}) };
        q["ltp"] = json!(2955.0);
        Ok(q)
    }
    fn fetch_indices(&self) -> Option<FeedResult<Vec<Value>>> {
        self.calls.index.fetch_add(1, Ordering::SeqCst);
        Some(Ok(vec![json!({"key": "nifty", "name": "Nifty 50", "ltp": 24012.0})]))
    }
    fn extra_expiries(&self) -> Option<BTreeSet<NaiveDate>> {
        Some(BTreeSet::new())
    }
    fn set_extra_expiries(&self, wanted: BTreeSet<NaiveDate>) {
        self.calls.expiries.lock().unwrap().push(wanted);
    }
    fn available_expiries(&self, _now: &Dt) -> Option<FeedResult<Vec<NaiveDate>>> {
        Some(Ok(["2026-12-22", "2026-12-29", "2027-01-05", "2027-01-12"].iter().map(|d| d.parse().unwrap()).collect()))
    }
}

/// One request of a guest, the way the server makes it: (status, answer with the secrets out).
fn guest(d: &DeskState, method: &str, path: &str, query: &str, body: &Value) -> Option<(u16, Value)> {
    let (target, body) = if method == "GET" { (server::guest::read(path, query)?, vec![]) } else { (path.to_string(), server::guest::post(path, query, body)?.to_string().into_bytes()) };
    let _g = dcore::guest::serve();
    let (status, p) = server::handle_request(d, method, &target, &body, false);
    let Payload::Json(mut v) = p else { panic!("not JSON") };
    server::guest::scrub(&mut v);
    Some((status, v))
}

const READS: &[(&str, &str)] = &[
    ("/data/underlying", ""), ("/data/broker", ""), ("/data/groww", ""), ("/data/groww", "sync=0&segment=FNO"), ("/data/simlab", ""), ("/data/simlab", "source_mode=live"), ("/data/simlab", "source_mode=synthetic"), ("/data/simlab", "book=stocks"),
    ("/data/autorun", ""), ("/data/autorun", "since=0"), ("/data/search", "q=RELIANCE&limit=8"), ("/data/indices", ""), ("/data/indices", "for=simlab"), ("/data/quote", "code=NSE_2885"), ("/data/quote", "code=NSE_2885&book=stocks"),
    ("/data/models", ""), ("/data/track_record", ""), ("/data/stored", ""), ("/data/captures", ""), ("/data/captures", "day=2026-12-21"), ("/data/opening", ""), ("/data/chart", "days=5"), ("/data/instrument_chart", "code=NSE_2885&name=RELIANCE&days=5"),
    ("/data/fno_stocks", ""), ("/data/stock_chart", "symbol=RELIANCE&range=1D"), ("/data/stock_chart", "symbol=RELIANCE&range=1Y"), ("/data/index_map", ""), ("/data/index_map", "index=nifty"), ("/data/stock_chain", "symbol=RELIANCE&mode=live"),
    ("/data/stock_chain", "symbol=RELIANCE&mode=sim&spot=2900"), ("/data/stock_picks", ""), ("/data/algo", ""), ("/data/algo/report", ""), ("/data/recorder", ""), ("/data/recorder/costs", ""), ("/data/recorder/flow", ""), ("/data/recorder/cues", ""),
    ("/data/recorder/picker", ""), ("/data/recorder/stock_algo", ""), ("/data/recorder/movers", ""), ("/data/recorder/breakout_plan", ""), ("/data/recorder/calendar", ""), ("/data/recorder/predictions", ""), ("/data/recorder/prediction_rows", "limit=5"),
    ("/data/recorder/participants", ""), ("/data/models/list", ""), ("/data/models/says", ""), ("/data/models/one", "key=x"), ("/data/portfolio_risk", ""), ("/data/master_manager", ""), ("/data/journal", "days=30"), ("/data/journal", "days=30&book=stocks"),
    ("/data/footprint", ""), ("/data/health", ""), ("/data/trades", ""), ("/data/coverage", ""), ("/data/upkeep/days", ""),
];

fn views() -> Vec<Value> {
    vec![
        json!({"source": {"mode": "live"}}),
        json!({"source": {"mode": "live", "action": "refresh"}, "chain_expiry": "2027-01-05", "strategy_expiry": "2027-01-12"}),
        json!({"source": {"mode": "synthetic", "action": "step"}}),
        json!({"source": {"mode": "synthetic", "action": "reset", "seed": 5, "market": {"spot": 20000}}}),
        json!({"source": {"mode": "stored"}}),
        json!({"source": {"mode": "live"}, "simulator": {"action": "place"}, "risk_limits": {"max_trades": 1}, "exit_manager": {"on": true}, "generator": {"show": true, "action": "shutdown"}, "news": {"headline": "x"}}),
        json!({"source": {"mode": "live"}, "settings": {"unit_multiple": 3}, "evaluate": {}, "templates": ["short_strangle"]}),
    ]
}

/// Everything a guest can ask for, once.
fn look_at_everything(d: &DeskState) -> Vec<String> {
    let mut seen = vec![];
    for (p, q) in READS {
        let (status, v) = guest(d, "GET", p, q, &Value::Null).unwrap_or_else(|| panic!("{p}?{q} is not on the list"));
        assert!(status < 500, "{p}?{q}: {status} {v}");
        assert!(!d.is_dirty(), "{p}?{q} has the desk saved");
        // the notes of what happened are the owner's
        assert!(*q != "since=0" || v["events"] == json!([]), "{v}");
        seen.push(v.to_string());
    }
    for b in views() {
        let (status, v) = guest(d, "POST", "/data/view", "", &b).unwrap();
        assert!(status == 200 || b["source"]["mode"] == "stored", "{b}: {status} {}", v["error"]);
        assert!(!d.is_dirty(), "{b} has the desk saved");
        seen.push(v.to_string());
    }
    for b in [json!({"action": "errors"}), json!({"action": "batch", "batch_id": 1})] {
        guest(d, "POST", "/data/opening", "", &b).unwrap();
    }
    {
        let _g = dcore::guest::serve();
        let mut s = d.stream_snapshot().unwrap();
        server::guest::scrub(&mut s);
        seen.push(s.to_string());
    }
    seen
}

/// What the desk is: its saved session, the rows of its database, its files.
fn everything(d: &DeskState, dir: &TmpDir) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let was = d.is_dirty();
    let f = dir.path().parent().unwrap().join(format!("{}-session.json", dir.path().file_name().unwrap().to_string_lossy()));
    assert!(d.save_session(&f));
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
    let _ = std::fs::remove_file(&f);
    d.set_dirty(was);
    if let Some(m) = v.as_object_mut() {
        m.remove("saved_at");
    }
    out.insert("session".into(), v.to_string());
    out.insert("dirty".into(), was.to_string());
    let db = rusqlite::Connection::open(dir.join("desk.db")).unwrap();
    let tables: Vec<String> = db.prepare("SELECT name FROM sqlite_master WHERE type='table'").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    // the candles the charts keep are the market's, not the desk's: a guest's chart may add some
    for t in tables.into_iter().filter(|t| t != "chart_bars") {
        let mut st = db.prepare(&format!("SELECT * FROM \"{t}\"")).unwrap();
        let n = st.column_count();
        let rows: Vec<String> = st.query_map([], |r| Ok((0..n).map(|i| format!("{:?}", r.get_ref(i).unwrap())).collect::<Vec<_>>().join("|"))).unwrap().map(Result::unwrap).collect();
        out.insert(format!("table {t}"), rows.join("\n"));
    }
    fn files(at: &std::path::Path, out: &mut BTreeMap<String, String>) {
        for f in std::fs::read_dir(at).unwrap().flatten() {
            let p = f.path();
            if p.is_dir() {
                files(&p, out);
            } else if !p.file_name().unwrap().to_string_lossy().starts_with("desk.db") {
                out.insert(p.display().to_string(), String::from_utf8_lossy(&std::fs::read(&p).unwrap()).into_owned());
            }
        }
    }
    files(dir.path(), &mut out);
    out
}

fn same(a: &BTreeMap<String, String>, b: &BTreeMap<String, String>) {
    for k in a.keys().chain(b.keys()) {
        // a table a page makes on its first look is no change while it is empty
        let rows = |m: &BTreeMap<String, String>| m.get(k).cloned().filter(|s| !(k.starts_with("table ") && s.is_empty()));
        let (x, y) = (rows(a), rows(b));
        if x != y {
            let (x, y) = (x.unwrap_or_default(), y.unwrap_or_default());
            let at = x.bytes().zip(y.bytes()).position(|(p, q)| p != q).unwrap_or(x.len().min(y.len()));
            let cut = |s: &str| s.chars().skip(s[..].char_indices().take_while(|(i, _)| *i < at).count().saturating_sub(120)).take(260).collect::<String>();
            panic!("a guest changed {k}:\n was {}\n is  {}", cut(&x), cut(&y));
        }
    }
}

type Rig = (Arc<DeskState>, Arc<Calls>, Arc<std::sync::atomic::AtomicBool>);

fn live_desk(dir: &TmpDir, clock: &TestClock) -> Rig {
    let d = desk_with(dir, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    let (calls, down) = (Arc::new(Calls::default()), Arc::new(std::sync::atomic::AtomicBool::new(false)));
    let frame = d.with_inner(|g| (*g.frame).clone());
    d.with_inner(|g| g.live_feed = Some(Arc::new(Feed { frame, calls: calls.clone(), down: down.clone() })));
    (d, calls, down)
}

/// A simulator trade, and the owner's pages opened once.
fn owner_at_work(d: &DeskState) {
    post_view(d, json!({"source": {"mode": "live", "action": "refresh"}}));
    get(d, "/data/simlab?source_mode=live");
    let frame = d.with_inner(|g| (*g.live_frame.clone().expect("the live chain")).clone());
    let strike = (frame.spot / 50.0).round() * 50.0;
    let out = post(d, "/data/simlab", &json!({"action": "execute", "title": "Short call", "source_mode": "live", "sl_gd": -1e9, "target_gd": 1e9,
        "legs": [{"kind": "U", "side": "sell", "strike": strike, "expiry": dcore::clock::date_iso(frame.expiries()[0]), "units": 1}]}));
    assert_eq!(out["positions"].as_array().map(Vec::len), Some(1), "{}", out["message"]);
    get(d, "/data/stock_picks");
    get(d, "/data/algo");
}

#[test]
fn whatever_a_guest_opens_the_desk_stays_as_it_is() {
    let (dir, clock) = (TmpDir::new("guest-looks"), TestClock::new(at(2026, 12, 22, 10, 0)));
    let (d, calls, _) = live_desk(&dir, &clock);
    owner_at_work(&d);
    let view = json!({"source": {"mode": "live"}});
    let (mine, lab, before) = (post_view(&d, view.clone()), get(&d, "/data/simlab"), everything(&d, &dir));
    let n = |c: &Calls| (c.chain.load(Ordering::SeqCst), c.watched.load(Ordering::SeqCst), c.streams.load(Ordering::SeqCst), c.expiries.lock().unwrap().len());
    let was = n(&calls);
    let seen = look_at_everything(&d);
    same(&before, &everything(&d, &dir));
    assert_eq!(n(&calls), was, "no chain fetched, nothing more in the stream, no expiry asked for");
    // the owner's next look is what it would have been
    assert_eq!(get(&d, "/data/simlab"), lab);
    let again = post_view(&d, view);
    for k in ["chain", "settings", "chain_expiry", "strategy_expiry", "simulator", "risk_limits", "candidates", "chain_expiries"] {
        assert_eq!(again[k], mine[k], "{k}");
    }
    for s in &seen {
        assert!(!s.contains("zq9xw1") && !s.contains("guest-looks"), "a token or a place on the server: {}", s.chars().take(300).collect::<String>());
    }
}

/// Minutes pass with only a guest there: the desk's own beat makes the prices, a guest's page none.
#[test]
fn a_guest_alone_starts_nothing() {
    let (dir, clock) = (TmpDir::new("guest-alone"), TestClock::new(at(2026, 12, 22, 10, 0)));
    let (d, calls, down) = live_desk(&dir, &clock);
    // a desk that has no prices yet: one chain is fetched for a guest, and after a failure not again at once
    down.store(true, Ordering::SeqCst);
    for _ in 0..5 {
        let (status, v) = guest(&d, "POST", "/data/view", "", &json!({"source": {"mode": "live"}})).unwrap();
        assert!(status == 200 && v["live_ready"] != true, "{status}");
    }
    assert_eq!(calls.chain.load(Ordering::SeqCst), 1);
    down.store(false, Ordering::SeqCst);
    owner_at_work(&d);
    let was = calls.chain.load(Ordering::SeqCst);
    let before = everything(&d, &dir);
    for _ in 0..12 {
        clock.advance_minutes(5);
        look_at_everything(&d);
    }
    assert_eq!(calls.chain.load(Ordering::SeqCst), was, "an hour of looking fetched no chain");
    same(&before, &everything(&d, &dir));
}

#[test]
fn a_guest_searches_and_opens_what_it_finds() {
    let (dir, clock) = (TmpDir::new("guest-search"), TestClock::new(at(2026, 12, 22, 10, 0)));
    let (d, calls, _) = live_desk(&dir, &clock);
    owner_at_work(&d);
    let watch = d.with_inner(|g| serde_json::to_string(&g.simlab.state()).unwrap().len());
    let (status, v) = guest(&d, "GET", "/data/search", "q=RELIANCE&limit=8", &Value::Null).unwrap();
    assert_eq!((status, v["results"][0]["symbol"].clone()), (200, json!("RELIANCE")), "{v}");
    let (status, q) = guest(&d, "GET", "/data/quote", "code=NSE_2885", &Value::Null).unwrap();
    assert_eq!((status, q["ltp"].clone()), (200, json!(2955.0)), "{q}");
    let (status, c) = guest(&d, "GET", "/data/stock_chain", "symbol=RELIANCE&mode=sim&spot=2900", &Value::Null).unwrap();
    assert!(status == 200 && !c["rows"].as_array().unwrap().is_empty(), "{c}");
    assert_eq!(calls.watched.load(Ordering::SeqCst), 0);
    assert_eq!(d.with_inner(|g| serde_json::to_string(&g.simlab.state()).unwrap().len()), watch);
}
