//! A fake desk for the HTTP tests: the golden generator's StubState (python/golden/gen_server.py), method by
//! method. Every method echoes what the router passed it; a few text arguments trigger errors, NaN payloads
//! and a large body.
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::NaiveDate;
use serde_json::{json, Value};
use server::pystd::Query;
use server::{Desk, DeskError, DeskHttpServer, DeskResult, ServerOptions};

pub fn big_payload() -> Value {
    rows_payload(1500)
}

pub fn rows_payload(n: i64) -> Value {
    let rows: Vec<Value> = (0..n)
        .map(|i| {
            // Python: -i / 7 is (-i) / 7 with ints, so row 0 gives 0.0, not -0.0
            json!({"i": i, "x": i as f64 * 0.1 + 1e-7, "s": "é".repeat((i % 3) as usize), "neg": (-i) as f64 / 7.0})
        })
        .collect();
    json!({"m": "big", "rows": rows})
}

/// About 300 KB of JSON, built once (each answer clones it, as a desk would build its view).
pub fn huge_payload() -> Value {
    static HUGE: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    HUGE.get_or_init(|| rows_payload(4300)).clone()
}

#[derive(Default)]
pub struct FakeDesk {
    pub seed: AtomicI64,
    pub steps: AtomicI64,
    pub dirty: AtomicBool,
    pub closed: AtomicBool,
    pub background: AtomicBool,
    pub notifier: bool,
    /// Answer /data/notify like the real desk (test_notify) instead of echoing.
    pub notify_routes: bool,
    pub notes: Mutex<Vec<(String, String, Option<f64>)>>,
    pub saves: Mutex<Vec<PathBuf>>,
    pub ticks: AtomicI64,
    /// trade_history raises (a session that cannot drive the desk)
    pub broken_trades: bool,
    pub closes: AtomicI64,
    /// widget_status: how often it was asked, and whether it fails
    pub widget_asks: AtomicI64,
    pub widget_fails: bool,
}

impl FakeDesk {
    pub fn new() -> FakeDesk {
        let d = FakeDesk::default();
        d.seed.store(7, Ordering::SeqCst);
        d
    }

    fn echo(name: &str, args: Vec<Value>) -> DeskResult {
        Ok(json!({"m": name, "args": args}))
    }

    fn trigger(value: Option<&str>) -> Option<DeskResult> {
        Some(match value? {
            "nan" => Err(DeskError::NonFinite(f64::NAN)),
            "inf" => Err(DeskError::NonFinite(f64::NEG_INFINITY)),
            "boom" => Err(DeskError::internal("KeyError", "'boom'")),
            "bad" => Err(DeskError::bad("bad input here")),
            "token" => Err(DeskError::TokenExpired("token expired; paste today's token".into())),
            "cfg" => Err(DeskError::bad("no broker set up")),
            "big" => Ok(big_payload()),
            "huge" => Ok(huge_payload()), // about 300 KB of JSON
            _ => return None,
        })
    }
}

fn opt<T: Into<Value>>(v: Option<T>) -> Value {
    v.map(Into::into).unwrap_or(Value::Null)
}

impl Desk for FakeDesk {
    fn broker_status(&self) -> DeskResult {
        Self::echo("broker_status", vec![])
    }
    fn groww_status(&self) -> DeskResult {
        Self::echo("groww_status", vec![])
    }
    fn simlab_state(&self, source_mode: Option<&str>) -> DeskResult {
        Self::echo("simlab_state", vec![opt(source_mode)])
    }
    fn autorun_status(&self, since: Option<i64>) -> DeskResult {
        Self::echo("autorun_status", vec![opt(since)])
    }
    fn search(&self, q: &str, limit: i64) -> DeskResult {
        Self::trigger(Some(q)).unwrap_or_else(|| Self::echo("search", vec![q.into(), limit.into()]))
    }
    fn simlab_index_strip(&self) -> DeskResult {
        Self::echo("simlab_index_strip", vec![])
    }
    fn lookup_quote(&self, code: &str) -> DeskResult {
        Self::echo("lookup_quote", vec![code.into()])
    }
    fn seed(&self) -> i64 {
        self.seed.load(Ordering::SeqCst)
    }
    fn reset(&self, seed: i64) -> Result<(), DeskError> {
        self.seed.store(seed, Ordering::SeqCst);
        self.steps.store(0, Ordering::SeqCst);
        Ok(())
    }
    fn advance(&self) -> Result<(), DeskError> {
        self.steps.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn synthetic_view(&self) -> DeskResult {
        Ok(json!({"m": "synthetic_view", "seed": self.seed(), "steps": self.steps.load(Ordering::SeqCst)}))
    }
    fn models_page(&self) -> DeskResult {
        Self::echo("models_page", vec![])
    }
    fn track_record_page(&self) -> DeskResult {
        Self::echo("track_record_page", vec![])
    }
    fn cfg(&self) -> &dcore::Settings {
        dcore::config::default_settings()
    }
    fn stored_view(&self, at: Option<dcore::Dt>) -> DeskResult {
        let at = at.map(|d| dcore::clock::dt_iso(&d));
        Self::echo("stored_view", vec![opt(at)])
    }
    fn notify_status(&self) -> DeskResult {
        Self::echo("notify_status", vec![])
    }
    fn captures(&self, day: Option<NaiveDate>) -> DeskResult {
        Self::echo("captures", vec![opt(day.map(|d| d.format("%Y-%m-%d").to_string()))])
    }
    fn opening_runs(&self) -> DeskResult {
        Self::echo("opening_runs", vec![])
    }
    fn chart_data(&self, days: i64, rule: Option<&str>) -> DeskResult {
        Self::echo("chart_data", vec![days.into(), opt(rule)])
    }
    fn algo_view(&self) -> DeskResult {
        Self::echo("algo_view", vec![])
    }
    fn algo_report(&self, sim_id: &str) -> DeskResult {
        Self::echo("algo_report", vec![sim_id.into()])
    }
    fn footprint_view(&self, query: &Query) -> DeskResult {
        Self::echo("footprint_view", vec![query.to_json()])
    }
    fn health(&self) -> DeskResult {
        let dirty = self.dirty.swap(false, Ordering::SeqCst);
        Ok(json!({"m": "health", "dirty": dirty}))
    }
    fn export_bundle(&self, source: &str) -> DeskResult {
        Self::echo("export_bundle", vec![source.into()])
    }
    fn trade_history(&self, limit: i64) -> DeskResult {
        if self.broken_trades {
            return Err(DeskError::internal("AttributeError", "'NoneType' object has no attribute 'rows'"));
        }
        Self::echo("trade_history", vec![limit.into()])
    }
    fn coverage(&self, start: Option<NaiveDate>, end: Option<NaiveDate>) -> DeskResult {
        let f = |d: Option<NaiveDate>| opt(d.map(|d| d.format("%Y-%m-%d").to_string()));
        Self::echo("coverage", vec![f(start), f(end)])
    }
    fn view(&self, req: &Value) -> DeskResult {
        if let Value::Object(m) = req {
            if let Some(r) = Self::trigger(m.get("do").and_then(Value::as_str)) {
                return r;
            }
        }
        Self::echo("view", vec![req.clone()])
    }
    fn configure_broker(&self, req: &Value) -> DeskResult {
        Self::echo("configure_broker", vec![req.clone()])
    }
    fn groww_action(&self, req: &Value) -> DeskResult {
        Self::echo("groww_action", vec![req.clone()])
    }
    fn simlab_action(&self, req: &Value) -> DeskResult {
        Self::echo("simlab_action", vec![req.clone()])
    }
    fn autorun_action(&self, req: &Value) -> DeskResult {
        Self::echo("autorun_action", vec![req.clone()])
    }
    fn watch_action(&self, req: &Value) -> DeskResult {
        Self::echo("watch_action", vec![req.clone()])
    }
    fn notify_action(&self, req: &Value) -> DeskResult {
        // the desk's notify routes (test_notify): test / categories / anything else is a 400
        if !self.notify_routes {
            return Self::echo("notify_action", vec![req.clone()]);
        }
        match req.get("action").and_then(Value::as_str) {
            Some("test") if self.notifier => {
                self.notify("test", "test message from the desk. Notifications are working.", None, None);
                Self::echo("notify_action", vec![req.clone()])
            }
            Some("test") => Err(DeskError::bad("Telegram is not set up")),
            Some("categories") => Ok(json!({"categories": req.get("categories").cloned().unwrap_or(Value::Null)})),
            other => Err(DeskError::bad(format!("unknown notify action: {}", other.unwrap_or("")))),
        }
    }
    fn opening_action(&self, req: &Value) -> DeskResult {
        Self::echo("opening_action", vec![req.clone()])
    }
    fn algo_action(&self, req: &Value) -> DeskResult {
        Self::echo("algo_action", vec![req.clone()])
    }
    fn import_bundle(&self, bundle: &Value, prefix: &Value) -> DeskResult {
        Self::echo("import_bundle", vec![bundle.clone(), prefix.clone()])
    }
    fn history_action(&self, req: &Value, offline: bool) -> DeskResult {
        Self::echo("history_action", vec![req.clone(), offline.into()])
    }
    fn fill_demo(&self, days: i64) -> DeskResult {
        Self::echo("fill_demo", vec![days.into()])
    }
    fn stream_snapshot(&self) -> DeskResult {
        Ok(json!({"seq": 1, "ticks": {"NIFTY": {"ltp": 24000.5}}, "note": "é"}))
    }
    fn wait_tick(&self, timeout: Duration) {
        std::thread::sleep(timeout.min(Duration::from_millis(50)));
    }
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }
    fn is_dirty(&self) -> bool {
        self.dirty.load(Ordering::SeqCst)
    }
    fn set_dirty(&self, dirty: bool) {
        self.dirty.store(dirty, Ordering::SeqCst)
    }
    fn set_background(&self, on: bool) {
        self.background.store(on, Ordering::SeqCst)
    }
    fn background_tick(&self) -> Result<i64, DeskError> {
        self.ticks.fetch_add(1, Ordering::SeqCst);
        Ok(0)
    }
    fn save_session(&self, path: &Path) -> bool {
        self.saves.lock().unwrap().push(path.to_path_buf());
        true
    }
    fn close(&self) {
        self.closes.fetch_add(1, Ordering::SeqCst);
        self.closed.store(true, Ordering::SeqCst)
    }
    fn has_notifier(&self) -> bool {
        self.notifier
    }
    fn notify(&self, category: &str, text: &str, _key: Option<&str>, cooldown: Option<f64>) {
        self.notes.lock().unwrap().push((category.into(), text.into(), cooldown));
    }
    fn widget_status(&self) -> Result<server::widget::WidgetStatus, DeskError> {
        self.widget_asks.fetch_add(1, Ordering::SeqCst);
        if self.widget_fails {
            return Err(DeskError::internal("OperationalError", "unable to open /opt/optionselling/data/desk.db"));
        }
        let fno = server::widget::FnoSummary { total_pnl: -1250, today_pnl: 300, open_positions: 7, closed_today: 2 };
        Ok(server::widget::WidgetStatus { market_open: true, desk_running: true, fno: Some(fno), updated_at: "2026-12-24T10:00:00+05:30".into() })
    }
    fn db_path(&self) -> Option<PathBuf> {
        None
    }
}

/// A server on 127.0.0.1 with its own accept thread.
pub struct Running {
    pub server: Arc<DeskHttpServer<FakeDesk>>,
    pub port: u16,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Running {
    pub fn start(desk: FakeDesk, sl: Option<misc::desk_login::LoginSL>, opts: ServerOptions) -> Running {
        let server = Arc::new(server::make_server(Arc::new(desk), "127.0.0.1", 0, sl, opts).expect("bind"));
        let port = server.server_address().port();
        let s = server.clone();
        let thread = std::thread::spawn(move || s.serve_forever());
        Running { server, port, thread: Some(thread) }
    }

    pub fn desk(&self) -> &FakeDesk {
        self.server.desk()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.server.shutdown();
        self.server.server_close();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Send raw bytes on a new connection and read until the server closes it (or, for a stream, until the
/// first event is in).
pub fn exchange(port: u16, raw: &[u8], sse: bool) -> Vec<u8> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    s.write_all(raw).unwrap();
    let mut data = Vec::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = match s.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => 0,
            Err(e) => panic!("read: {e}"),
        };
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
        if sse {
            if let Some(i) = find(&data, b"\r\n\r\n") {
                if find(&data[i + 4..], b"\n\n").is_some() {
                    break;
                }
            }
        }
    }
    data
}

pub fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// A parsed answer.
#[derive(Debug)]
pub struct Answer {
    pub code: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Answer {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("json body")
    }
}

/// Read one response from a stream (by Content-Length; to EOF when there is none).
pub fn read_answer(s: &mut TcpStream) -> Answer {
    let mut data = Vec::new();
    let mut b = [0u8; 1];
    while find(&data, b"\r\n\r\n").is_none() {
        let n = s.read(&mut b).expect("read head");
        assert!(n == 1, "closed before the head ended: {:?}", String::from_utf8_lossy(&data));
        data.push(b[0]);
    }
    let head = String::from_utf8_lossy(&data[..data.len() - 4]).into_owned();
    let mut lines = head.split("\r\n");
    let status = lines.next().unwrap();
    let mut parts = status.splitn(3, ' ');
    parts.next();
    let code: u16 = parts.next().unwrap().parse().unwrap();
    let reason = parts.next().unwrap_or("").to_string();
    let headers: Vec<(String, String)> =
        lines.map(|l| l.split_once(": ").map(|(a, b)| (a.to_string(), b.to_string())).unwrap()).collect();
    let mut ans = Answer { code, reason, headers, body: Vec::new() };
    match ans.header("Content-Length").map(|v| v.parse::<usize>().unwrap()) {
        Some(n) => {
            ans.body.resize(n, 0);
            s.read_exact(&mut ans.body).unwrap();
        }
        None => {
            s.read_to_end(&mut ans.body).unwrap();
        }
    }
    ans
}

/// One request on its own connection ("Connection: close").
pub fn call(port: u16, method: &str, path: &str, body: Option<&[u8]>, headers: &[(&str, &str)]) -> Answer {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    s.write_all(&request(method, path, body, headers, true)).unwrap();
    read_answer(&mut s)
}

pub fn request(method: &str, path: &str, body: Option<&[u8]>, headers: &[(&str, &str)], close: bool) -> Vec<u8> {
    let mut out = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n");
    if close {
        out.push_str("Connection: close\r\n");
    }
    for (n, v) in headers {
        out.push_str(&format!("{n}: {v}\r\n"));
    }
    if let Some(b) = body {
        out.push_str(&format!("Content-Length: {}\r\n", b.len()));
    }
    out.push_str("\r\n");
    let mut raw = out.into_bytes();
    if let Some(b) = body {
        raw.extend_from_slice(b);
    }
    raw
}

pub fn gunzip(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(data).read_to_end(&mut out).expect("gunzip");
    out
}
