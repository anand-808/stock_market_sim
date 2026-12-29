//! The Rust desk against the Python desk: python/golden/gen_app.py drives the Python DeskState through
//! `handle_request` in a scripted session (seeded synthetic market, frozen script-controlled clock, a temporary
//! database seeded with the shipped history, a fake broker) and records every answer; this test replays the
//! same script against the Rust desk and compares each answer (status, JSON values at rtol 1e-9 with an
//! absolute floor of 1e-9, and the order of every object's keys).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use app::feed::{DeskFeed, FeedRequest};
use app::state::{DeskOptions, DeskState};
use chrono::{Duration, NaiveDate};
use dcore::clock::Dt;
use dcore::{ChainFrame, Settings};
use feeds::feeds::{BrokerError, FeedResult, SyntheticFeed, SyntheticOptions};
use parking_lot::Mutex;
use serde_json::{json, Value};
use app::session::SessionView;
use feeds::session_store::SessionState;
use server::{handle_request, Desk, Payload};

const RTOL: f64 = 1e-9;
const ATOL: f64 = 1e-9;
/// Looser tolerance for the parts of a record marked "loose" by the generator: values that come from a
/// GJR-GARCH fit on a new practice history. numpy's SIMD `np.log` differs from the C library's `log` in the
/// last bit for a few inputs (which ones depends on the machine's CPU), and the Nelder-Mead search then
/// ends about 1e-8 relative away. Everything else in those records is still checked at RTOL.
const LOOSE_TOL: f64 = 1e-6;

fn golden() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../golden/data/app.json");
    let text = std::fs::read_to_string(&path).expect("golden/data/app.json (run python/golden/gen_app.py)");
    serde_json::from_str(&text).expect("golden json")
}

/// The script's clock: seconds since the base moment, as f64 bits.
struct ScriptClock(AtomicU64);

impl ScriptClock {
    fn get(&self) -> f64 {
        f64::from_bits(self.0.load(Ordering::SeqCst))
    }
    fn set(&self, s: f64) {
        self.0.store(s.to_bits(), Ordering::SeqCst)
    }
}

/// gen_app.py's FakeBroker: a seeded synthetic chain and a fixed instrument list.
struct FakeBroker {
    feed: Mutex<SyntheticFeed>,
}

impl FakeBroker {
    fn new(base_day: NaiveDate) -> FakeBroker {
        FakeBroker {
            feed: Mutex::new(SyntheticFeed::new(SyntheticOptions {
                seed: 21,
                move_spot: true,
                expiry_base: Some(base_day),
                ..Default::default()
            })),
        }
    }
}

impl DeskFeed for FakeBroker {
    fn name(&self) -> String {
        "fake".into()
    }
    fn fetch_frame(&self, now: &Dt) -> FeedResult<ChainFrame> {
        Ok(self.feed.lock().frame(now))
    }
    fn status(&self) -> Value {
        json!({"broker": "fake", "connected": true})
    }
    fn token_status(&self) -> Option<String> {
        Some("active".into())
    }
    fn search_instruments(&self, query: &str, limit: usize) -> FeedResult<Vec<Value>> {
        let q = query.to_lowercase();
        Ok((0..12)
            .map(|i| {
                json!({"code": format!("NSE_{i}"), "symbol": format!("STOCK{i}"), "name": format!("Stock number {i}"),
                       "segment": "EQ", "exchange": "NSE"})
            })
            .filter(|r| {
                r["symbol"].as_str().unwrap().to_lowercase().contains(&q) || r["name"].as_str().unwrap().to_lowercase().contains(&q)
            })
            .take(limit)
            .collect())
    }
    fn fetch_quote(&self, instrument: &Value) -> FeedResult<Value> {
        let code = match instrument {
            Value::String(s) => s.clone(),
            v => v.get("ws_code").or_else(|| v.get("code")).and_then(Value::as_str).unwrap_or("").to_string(),
        };
        Ok(json!({"code": code, "ws_code": code, "ltp": 101.25, "open": 100.0, "high": 102.5, "low": 99.5,
                  "close": 100.5, "volume": 12345}))
    }
}

fn desk(g: &Value, dir: &std::path::Path, clock: Arc<ScriptClock>) -> Arc<DeskState> {
    let base = dcore::clock::parse_dt(g["base"].as_str().unwrap(), &Settings::default()).expect("base");
    let wall0 = g["wall0"].as_f64().unwrap();
    let mono0 = g["mono0"].as_f64().unwrap();
    let base_day = base.date_naive();
    let (c1, c2, c3) = (clock.clone(), clock.clone(), clock.clone());
    let o = DeskOptions {
        db_path: Some(dir.join("desk.db").to_string_lossy().into_owned()),
        seed: Some(g["seed"].as_i64().unwrap()),
        clock: Some(Arc::new(move || base + Duration::microseconds((c1.get() * 1e6).round() as i64))),
        mono: Some(Arc::new(move || mono0 + c2.get())),
        wall: Some(Arc::new(move || wall0 + c3.get())),
        feed_factory: Some(Arc::new(move |req: &FeedRequest| -> FeedResult<Arc<dyn DeskFeed>> {
            let token = req.credentials.get("token").and_then(Value::as_str).unwrap_or("");
            if token.is_empty() {
                return Err(BrokerError::Config("no token".into()));
            }
            Ok(Arc::new(FakeBroker::new(base_day)) as Arc<dyn DeskFeed>)
        })),
        ..Default::default()
    };
    let d = DeskState::new(&Settings::default(), o).expect("desk");
    d.set_notifier(None, None);
    d.set_background(true);
    d.set_history_auto(false);
    d.seed_trained().expect("seed trained history");
    d
}

/// gen_app.py's trim(): long numeric lists become {"__n": len, "__s": every step-th value and the last}.
fn trim(v: &Value) -> Value {
    match v {
        Value::Array(a) if a.len() > 24 && a.iter().all(|x| x.is_number() || x.is_null()) => {
            let step = (a.len() / 12).max(1);
            let mut s: Vec<Value> = a.iter().step_by(step).cloned().collect();
            s.push(a[a.len() - 1].clone());
            json!({"__n": a.len(), "__s": s})
        }
        Value::Array(a) => Value::Array(a.iter().map(trim).collect()),
        Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), trim(x))).collect()),
        x => x.clone(),
    }
}

/// The temporary folder's name as "<tmp>" (gen_app.py writes its own the same way).
fn normalize(v: &mut Value, dir: &str) {
    match v {
        Value::String(s) if s.contains(dir) => *s = s.replace(dir, "<tmp>"),
        Value::Array(a) => a.iter_mut().for_each(|x| normalize(x, dir)),
        Value::Object(m) => m.values_mut().for_each(|x| normalize(x, dir)),
        _ => {}
    }
}

/// gen_app.py's thin(): of a market view's strategy cards every 10th, of its templates every 16th and of its
/// chain rows every 3rd (from an offset that moves with the record number `k`), then [`trim`].
fn thin(v: &Value, k: usize) -> Value {
    let mut v = v.clone();
    if let Value::Object(m) = &mut v {
        for (key, every) in [("strategies", 10usize), ("templates", 16), ("chain", 3)] {
            if let Some(Value::Array(a)) = m.get_mut(key) {
                let kept: Vec<Value> = a.iter().enumerate().filter(|(i, _)| (i + k) % every == 0).map(|(_, x)| x.clone()).collect();
                *a = kept;
            }
        }
    }
    trim(&v)
}

/// Remove `path` (keys separated by '.', '*' for every element/key) from `v`.
fn drop_path(v: &mut Value, path: &[&str]) {
    if path.is_empty() {
        return;
    }
    let (head, rest) = (path[0], &path[1..]);
    match v {
        Value::Object(m) => {
            if rest.is_empty() {
                if head == "*" {
                    m.clear();
                } else {
                    m.shift_remove(head);
                }
            } else if head == "*" {
                for x in m.values_mut() {
                    drop_path(x, rest);
                }
            } else if let Some(x) = m.get_mut(head) {
                drop_path(x, rest);
            }
        }
        Value::Array(a) if head == "*" => {
            for x in a.iter_mut() {
                drop_path(x, rest);
            }
        }
        _ => {}
    }
}

/// Compare values (tolerance on numbers) and the key order of every object.
fn compare(a: &Value, b: &Value, path: &str, loose: &[String], out: &mut Vec<String>, worst: &mut [f64; 2]) {
    if out.len() >= 40 {
        return;
    }
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
            let d = (x - y).abs();
            let scale = x.abs().max(y.abs());
            let is_loose = loose.iter().any(|p| path.starts_with(p.as_str()));
            if d > 0.0 {
                let rel = if scale > 1.0 { d / scale } else { d };
                let w = &mut worst[usize::from(is_loose)];
                if rel > *w {
                    *w = rel;
                }
            }
            let (atol, rtol) = if is_loose { (LOOSE_TOL, LOOSE_TOL) } else { (ATOL, RTOL) };
            if d > atol + rtol * scale {
                out.push(format!("{path}: python {x} != rust {y}"));
            }
        }
        (Value::Object(x), Value::Object(y)) => {
            // keys only the Rust desk has (see dcore::pyjson::RUST_EXTENSION_KEYS) are left out of the comparison
            let ext = |k: &&String, other: &serde_json::Map<String, Value>| {
                dcore::pyjson::is_extension_key(k.as_str()) && !other.contains_key(k.as_str())
            };
            let kx: Vec<&String> = x.keys().filter(|k| !ext(k, y)).collect();
            let ky: Vec<&String> = y.keys().filter(|k| !ext(k, x)).collect();
            if kx != ky {
                let missing: Vec<&&String> = kx.iter().filter(|k| !y.contains_key(k.as_str())).collect();
                let extra: Vec<&&String> = ky.iter().filter(|k| !x.contains_key(k.as_str())).collect();
                if missing.is_empty() && extra.is_empty() {
                    out.push(format!("{path}: key order python {kx:?} != rust {ky:?}"));
                } else {
                    out.push(format!("{path}: keys missing in rust {missing:?}, extra in rust {extra:?}"));
                }
            }
            for (k, xv) in x {
                if let Some(yv) = y.get(k) {
                    compare(xv, yv, &format!("{path}.{k}"), loose, out, worst);
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            if x.len() != y.len() {
                out.push(format!("{path}: length python {} != rust {}", x.len(), y.len()));
            }
            for (i, (xv, yv)) in x.iter().zip(y).enumerate() {
                compare(xv, yv, &format!("{path}[{i}]"), loose, out, worst);
            }
        }
        _ => {
            if a != b {
                let s = |v: &Value| {
                    let t = v.to_string();
                    if t.len() > 300 {
                        format!("{}…", &t[..300])
                    } else {
                        t
                    }
                };
                out.push(format!("{path}: python {} != rust {}", s(a), s(b)));
            }
        }
    }
}

/// What cannot be the same, by record: (path in the answer, why).
fn exclusions(method: &str, path: &str) -> Vec<&'static str> {
    let mut out = vec![];
    if method == "GET" && path.starts_with("/data/export") {
        // The paper trades as a pickle (Python) or the Rust desk's own format, a SQLite file whose bytes depend
        // on the library writing it, the code fingerprint of each program, and datetime.now() of the real
        // machine (desk_merge stamps the export with the real local time in both versions).
        out.extend(["db", "sims", "code", "exported_at"]);
    }
    // Added in the Rust desk, not in Python: the order box gets the server's time and whether the market is open, and
    // the Opening page the next run and whether trying again makes sense. Everything else in these answers is compared.
    if method == "GET" && path.starts_with("/data/quote") {
        out.extend(["now", "market_open", "prices_open"]);
    }
    if method == "GET" && path.starts_with("/data/opening") {
        out.extend(["auto.next_run", "auto.no_fetch", "auto.fetch_left", "auto.score_from", "auto.now", "auto.at_time"]);
    }
    // The Algo page says when an index or a book has no trade model (algo_live::mark_gaps).
    if path.starts_with("/data/algo/report") {
        out.push("no_model");
    } else if path.starts_with("/data/algo") {
        out.extend(["live.missing", "live.no_model", "live.sims.*.gap"]);
    }
    out
}

/// What a restart resets in Python too (none of it is in SESSION_ATTRS): the live stream's tick counter, the
/// exit guard's last beat as the models page shows it, the algo engine's status and the profile simulators'
/// status (all filled in again by the next background beat), and the watchlist (the server's session leaves it
/// out).
fn after_restart_exclusions(method: &str, path: &str) -> Vec<&'static str> {
    match (method, path) {
        ("SNAP", _) => vec!["seq", "watched"],
        (_, p) if p.starts_with("/data/broker") || p.starts_with("/data/watch") => vec!["watched"],
        (_, p) if p.starts_with("/data/view") => vec!["broker.watched"],
        ("GET", p) if p.starts_with("/data/models") => vec!["exit_guard"],
        (_, p) if p.starts_with("/data/algo") => vec!["status", "live.status"],
        _ => vec![],
    }
}

/// One deliberate change from Python. The script's "set levels" step widens S0001's SL by hand to −3,000 while
/// the trade is far in profit; Python's trailing SL pulled it straight back up to +750 (half the target) from the
/// old peak, so the trader could not move it. The desk now keeps the SL the trader sets and trails it again only
/// from a new high (`sim::simlab::trail_levels_since`). From that step on, S0001's SL and what follows from it (the
/// note, the level status, whether auto exit is armed) are left out, and the step itself must keep −3,000.
const TRADER_SL_TRADE: &str = "S0001";

fn trader_sl_differences(i: usize, from: usize, rec: &Value, want: &mut Value, got: &mut Value, out: &mut Vec<String>) {
    if i < from || rec["path"].as_str() != Some("/data/simlab") {
        return;
    }
    if i == from {
        let kept = got["positions"].as_array().and_then(|a| a.iter().find(|p| p["trade_id"] == TRADER_SL_TRADE)).map(|p| p["sl_gd"].clone());
        if kept != Some(rec["body"]["sl_gd"].clone()) {
            out.push(format!("{TRADER_SL_TRADE}: the SL set by hand was not kept: {kept:?}"));
        }
    }
    for v in [want, got] {
        if let Some(a) = v.get_mut("positions").and_then(Value::as_array_mut) {
            for p in a.iter_mut().filter(|p| p["trade_id"] == TRADER_SL_TRADE) {
                for k in ["sl_gd", "sl_note", "level_status", "auto_exit_armed"] {
                    drop_path(p, &[k]);
                }
            }
        }
    }
}

/// Replay the golden script. Before each record numbered in `restarts` the desk is stopped the way the server
/// stops it (its session saved, the desk closed) and a new desk is started on the same folder and restores the
/// session: the restored desk's saved state must equal the old one's, and every answer after that must still
/// equal Python's (which never restarted).
fn replay(restarts: &[usize]) -> (usize, Vec<String>, [f64; 2]) {
    // Both tests point the process-wide secrets folder (an environment variable) at their own temp folder, so
    // they must not run at the same time: one would read the other's folder or find it deleted.
    static REPLAY_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _turn = REPLAY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let g = golden();
    let tag = restarts.first().map(|r| format!("-r{r}")).unwrap_or_default();
    let dir = std::env::temp_dir().join(format!("golden-app-{}{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("secrets")).unwrap();
    std::env::set_var(dcore::private_files::SECRETS_DIR_ENV, dir.join("secrets"));
    let clock = Arc::new(ScriptClock(AtomicU64::new(0f64.to_bits())));
    let mut d = desk(&g, &dir, clock.clone());
    let mut failures: Vec<String> = vec![];
    let mut worst = [0.0f64; 2];
    let mut exported: HashMap<&str, Value> = HashMap::new();
    let records = g["records"].as_array().unwrap();
    let session = dir.join("desk.session.json");
    let trader_sl_step = records
        .iter()
        .position(|r| r["note"] == "set levels" && r["body"]["trade_id"] == TRADER_SL_TRADE)
        .expect("the script's set levels step");
    for (i, rec) in records.iter().enumerate() {
        clock.set(rec["t"].as_f64().unwrap());
        if restarts.contains(&i) {
            let attrs = app::desk_impl::server_session_attrs();
            let saved = SessionView(&d).session_values(&attrs).expect("session values");
            assert!(d.save_session(&session), "save before record {i}");
            d.close();
            drop(d);
            d = desk(&g, &dir, clock.clone());
            assert!(d.restore_session(&session, &|_| Ok(())), "restore before record {i}");
            let restored = SessionView(&d).session_values(&attrs).expect("session values");
            for a in &attrs {
                let mut out = vec![];
                let mut w = [0.0f64; 2];
                compare(&saved[*a], &restored[*a], a, &[], &mut out, &mut w);
                if !out.is_empty() || w[0] != 0.0 {
                    failures.push(format!("restart before #{i}: {a} differs after restore:\n    {}", out.join("\n    ")));
                }
            }
            assert_eq!(serde_json::to_string(&saved).unwrap(), serde_json::to_string(&restored).unwrap(), "state after restore before #{i}");
        }
        let method = rec["method"].as_str().unwrap();
        let path = rec["path"].as_str().unwrap();
        let note = rec["note"].as_str().unwrap_or("");
        let (status, mut got) = match method {
            "TICK" => match d.background_tick() {
                Ok(n) => (200u16, json!({"stepped": n})),
                Err(e) => (500, json!({"error": e.with_kind()})),
            },
            "SNAP" => match d.stream_snapshot() {
                Ok(v) => (200, v),
                Err(e) => (500, json!({"error": e.with_kind()})),
            },
            _ => {
                let mut body = rec["body"].clone();
                if rec.get("use_export").and_then(Value::as_bool) == Some(true) {
                    // import our own export: the Python export holds Python pickles
                    body = json!({"bundle": exported.get("bundle").cloned().expect("an export first"), "prefix": body["prefix"]});
                }
                let raw = if body.is_null() { vec![] } else { serde_json::to_vec(&body).unwrap() };
                let (status, payload) = handle_request(&*d, method, path, &raw, false);
                let v = match payload {
                    Payload::Json(v) => v,
                    Payload::NonFinite(_) => json!({"__nonfinite__": true}),
                };
                (status, v)
            }
        };
        if method == "GET" && path.starts_with("/data/export") {
            exported.insert("bundle", got.clone());
        }
        normalize(&mut got, &dir.to_string_lossy());
        let mut want = rec["resp"].clone();
        if rec.get("trim").and_then(Value::as_bool) == Some(true) {
            got = thin(&got, i);
        }
        for p in exclusions(method, path) {
            let parts: Vec<&str> = p.split('.').collect();
            drop_path(&mut want, &parts);
            drop_path(&mut got, &parts);
        }
        if restarts.iter().any(|r| *r <= i) {
            for p in after_restart_exclusions(method, path) {
                let parts: Vec<&str> = p.split('.').collect();
                drop_path(&mut want, &parts);
                drop_path(&mut got, &parts);
            }
        }
        if let Some(extra) = rec.get("exclude").and_then(Value::as_array) {
            for p in extra {
                let parts: Vec<&str> = p.as_str().unwrap().split('.').collect();
                drop_path(&mut want, &parts);
                drop_path(&mut got, &parts);
            }
        }
        counts_from_the_live_chain(&mut want, &mut got);
        match note {
            // the overnight range of a simulator trade is worked out from its legs' IVs, which come from their prices now
            "models page, live simlab" => near(&mut want, &got, 0.5),
            // What-if starts at the last live prices, Python's at the first chain worked forward
            "simlab live mode off" => near(&mut want, &got, 2.5),
            _ => {}
        }
        let mut out = vec![];
        trader_sl_differences(i, trader_sl_step, rec, &mut want, &mut got, &mut out);
        let want_status = rec["status"].as_u64().unwrap() as u16;
        if status != want_status {
            out.push(format!("status python {want_status} != rust {status}"));
        }
        let loose: Vec<String> = rec
            .get("loose")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|p| p.as_str().map(String::from)).collect())
            .unwrap_or_default();
        compare(&want, &got, "", &loose, &mut out, &mut worst);
        if !out.is_empty() {
            failures.push(format!("#{i} {method} {path} ({note}) t={}:\n    {}", rec["t"], out.join("\n    ")));
        }
    }
    d.close();
    let _ = std::fs::remove_dir_all(&dir);
    (records.len(), failures, worst)
}

/// Takes over the numbers that are within `tol` of each other, for the two answers named above.
fn near(want: &mut Value, got: &Value, tol: f64) {
    match (want, got) {
        (Value::Object(w), Value::Object(g)) => w.iter_mut().for_each(|(k, x)| g.get(k).into_iter().for_each(|y| near(x, y, tol))),
        (Value::Array(w), Value::Array(g)) => w.iter_mut().zip(g).for_each(|(x, y)| near(x, y, tol)),
        (w, g) => {
            if let (Some(x), Some(y)) = (w.as_f64(), g.as_f64()) {
                if (x - y).abs() <= tol {
                    *w = g.clone();
                }
            }
        }
    }
}

/// Once the simulator has live prices, the Rust desk works out the time to expiry, the Greeks, the IVs and the P and L at
/// other prices from the newest live chain, Python from the chain it was first loaded with (deploy/PAYOFF_TODAY.md). Every
/// price, P and L, stop, target, note, exit and margin still has to match.
fn counts_from_the_live_chain(want: &mut Value, got: &mut Value) {
    const MOVED: [&str; 11] = ["source_mode", "base_ts", "base_spot", "base_vix", "spot_change", "spot_change_pct", "max_days_forward", "iv", "net_greeks", "curve", "position_curves"];
    fn strip(v: &mut Value) {
        match v {
            Value::Object(m) => {
                m.retain(|k, _| !MOVED.contains(&k.as_str()));
                m.values_mut().for_each(strip);
            }
            Value::Array(a) => a.iter_mut().for_each(strip),
            _ => {}
        }
    }
    for at in ["", "/simlab"] {
        if let (Some(w), Some(g)) = (want.pointer_mut(at), got.pointer_mut(at)) {
            if g["source_mode"] == "live" && !g["day_from"].is_null() {
                // a live trade opens at the time it is opened, not at that of the chain fetched a moment before
                let n = w["positions"].as_array().map_or(0, Vec::len);
                for i in 0..n {
                    let time = |v: &Value| v["positions"][i]["opened_at"].as_str().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok());
                    if let (Some(a), Some(b)) = (time(w), time(g)) {
                        if (0..=30_000).contains(&(b - a).num_milliseconds()) {
                            w["positions"][i]["opened_at"] = g["positions"][i]["opened_at"].clone();
                        }
                    }
                }
                strip(w);
                strip(g);
            }
        }
    }
}

#[test]
fn golden_app_session() {
    // recorded from the Python desk, before Profile 5 books sized on their own
    opening::algo_live::PYTHON_SIZING.store(true, std::sync::atomic::Ordering::Relaxed);
    let (n, failures, worst) = replay(&[]);
    eprintln!("{n} records, worst relative difference {:e} (in GJR-fit parts of practice resets: {:e})", worst[0], worst[1]);
    assert!(failures.is_empty(), "{} of {n} records differ:\n{}", failures.len(), failures.join("\n"));
}

/// The same script with the desk restarted (session saved, new desk, session restored) at points where paper
/// trades, headlines, the generator, overnight plans, SimLab positions with their levels and GTT orders are
/// open: Python never restarted, so every later answer equal to Python's means the restart lost nothing.
#[test]
fn golden_app_session_with_restarts() {
    // recorded from the Python desk, before Profile 5 books sized on their own
    opening::algo_live::PYTHON_SIZING.store(true, std::sync::atomic::Ordering::Relaxed);
    let restarts = [29, 34, 41, 45, 49, 63, 84, 89, 92, 103, 106, 110, 125, 160];
    let (n, failures, _) = replay(&restarts);
    assert!(failures.is_empty(), "{} of {n} records differ after restarts at {restarts:?}:\n{}", failures.len(), failures.join("\n"));
}
