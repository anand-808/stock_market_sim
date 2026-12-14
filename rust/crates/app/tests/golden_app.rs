//! The Rust desk against the Python desk: rust/golden/gen_app.py drives the Python DeskState through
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
    let text = std::fs::read_to_string(&path).expect("golden/data/app.json (run rust/golden/gen_app.py)");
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
            let kx: Vec<&String> = x.keys().collect();
            let ky: Vec<&String> = y.keys().collect();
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
    out
}

#[test]
fn golden_app_session() {
    let g = golden();
    let dir = std::env::temp_dir().join(format!("golden-app-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("secrets")).unwrap();
    std::env::set_var(dcore::private_files::SECRETS_DIR_ENV, dir.join("secrets"));
    let clock = Arc::new(ScriptClock(AtomicU64::new(0f64.to_bits())));
    let d = desk(&g, &dir, clock.clone());
    let mut failures: Vec<String> = vec![];
    let mut worst = [0.0f64; 2];
    let mut exported: HashMap<&str, Value> = HashMap::new();
    let records = g["records"].as_array().unwrap();
    for (i, rec) in records.iter().enumerate() {
        clock.set(rec["t"].as_f64().unwrap());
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
        if let Some(extra) = rec.get("exclude").and_then(Value::as_array) {
            for p in extra {
                let parts: Vec<&str> = p.as_str().unwrap().split('.').collect();
                drop_path(&mut want, &parts);
                drop_path(&mut got, &parts);
            }
        }
        let mut out = vec![];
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
    eprintln!(
        "{} records, worst relative difference {:e} (in GJR-fit parts of practice resets: {:e})",
        records.len(),
        worst[0],
        worst[1]
    );
    assert!(failures.is_empty(), "{} of {} records differ:\n{}", failures.len(), records.len(), failures.join("\n"));
}
