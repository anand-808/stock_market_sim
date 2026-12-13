//! Test helpers: the conftest fixtures, a temporary folder, recording fake transports and JSON comparison.
#![allow(dead_code)]

use chrono::{NaiveDate, NaiveTime};
use dcore::clock::{combine, Dt};
use dcore::pyjson::json_diff;
use dcore::Settings;
use feeds::feeds::BrokerError;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

pub fn cfg() -> Settings {
    Settings::default()
}

pub fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

pub fn at(day: NaiveDate, hh: u32, mm: u32, ss: u32) -> Dt {
    combine(day, NaiveTime::from_hms_opt(hh, mm, ss).unwrap(), &cfg())
}

pub fn at_us(day: NaiveDate, hh: u32, mm: u32, ss: u32, us: u32) -> Dt {
    combine(day, NaiveTime::from_hms_micro_opt(hh, mm, ss, us).unwrap(), &cfg())
}

/// A folder removed when dropped (pytest's tmp_path).
pub struct TempDir(pub PathBuf);

static COUNTER: AtomicUsize = AtomicUsize::new(0);

impl TempDir {
    pub fn new(tag: &str) -> TempDir {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos();
        let p = std::env::temp_dir().join(format!("feeds-test-{tag}-{}-{n}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `{"ok": value}` or `{"error": class, "message": text}` (the golden generator's `attempt`).
pub fn attempt(r: Result<Value, BrokerError>) -> Value {
    match r {
        Ok(v) => json!({"ok": v}),
        Err(e) => json!({"error": e.class_name(), "message": e.message()}),
    }
}

pub fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6 * b.abs().max(1e-12)
}

/// Compare with a tolerance; report the largest relative difference among the numbers that differ.
pub fn same_tol(mine: &Value, python: &Value, what: &str, rtol: f64, atol: f64) {
    let mut diffs = vec![];
    json_diff(mine, python, rtol, atol, what, &mut diffs, 20);
    assert!(diffs.is_empty(), "{what}:\n{}", diffs.join("\n"));
    let mut worst = (0.0f64, String::new());
    largest(mine, python, what, &mut worst);
    if worst.0 > 0.0 {
        eprintln!("largest difference {what}: {:.3e} at {}", worst.0, worst.1);
    }
}

pub fn same(mine: &Value, python: &Value, what: &str) {
    same_tol(mine, python, what, 1e-9, 1e-9)
}

/// Bit for bit (numbers compared exactly).
pub fn exact(mine: &Value, python: &Value, what: &str) {
    same_tol(mine, python, what, 0.0, 0.0)
}

fn largest(a: &Value, b: &Value, path: &str, worst: &mut (f64, String)) {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
            if x != y {
                let rel = (x - y).abs() / x.abs().max(y.abs());
                if rel > worst.0 {
                    *worst = (rel, path.to_string());
                }
            }
        }
        (Value::Object(x), Value::Object(y)) => {
            for (k, v) in x {
                if let Some(w) = y.get(k) {
                    largest(v, w, &format!("{path}.{k}"), worst);
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            for (i, (v, w)) in x.iter().zip(y).enumerate() {
                largest(v, w, &format!("{path}[{i}]"), worst);
            }
        }
        _ => {}
    }
}

// ---- a local HTTP/1.1 server on 127.0.0.1 (keep-alive, Content-Length, optional gzip) ------------------------------

/// One request the local server got.
#[derive(Clone, Debug)]
pub struct SeenRequest {
    pub method: String,
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Which accepted connection carried it (0, 1, ...).
    pub connection: usize,
}

impl SeenRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// (status, extra headers, body) for a request.
pub type Handler = std::sync::Arc<dyn Fn(&SeenRequest) -> (u16, Vec<(String, String)>, Vec<u8>) + Send + Sync>;

pub struct LocalHttp {
    pub port: u16,
    pub seen: std::sync::Arc<parking_lot::Mutex<Vec<SeenRequest>>>,
}

impl LocalHttp {
    pub fn start(handler: Handler) -> LocalHttp {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<SeenRequest>::new()));
        let seen2 = seen.clone();
        std::thread::spawn(move || {
            for (n, stream) in listener.incoming().enumerate() {
                let Ok(stream) = stream else { return };
                let handler = handler.clone();
                let seen = seen2.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut out = stream;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        let mut parts = line.trim_end().splitn(3, ' ');
                        let method = parts.next().unwrap_or("").to_string();
                        let target = parts.next().unwrap_or("").to_string();
                        let mut headers = vec![];
                        loop {
                            let mut h = String::new();
                            if reader.read_line(&mut h).unwrap_or(0) == 0 {
                                return;
                            }
                            let h = h.trim_end();
                            if h.is_empty() {
                                break;
                            }
                            if let Some((k, v)) = h.split_once(':') {
                                headers.push((k.trim().to_string(), v.trim().to_string()));
                            }
                        }
                        let len: usize = headers
                            .iter()
                            .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                            .and_then(|(_, v)| v.parse().ok())
                            .unwrap_or(0);
                        let mut body = vec![0u8; len];
                        if reader.read_exact(&mut body).is_err() {
                            return;
                        }
                        let req = SeenRequest { method, target, headers, body, connection: n };
                        seen.lock().push(req.clone());
                        let (status, extra, payload) = handler(&req);
                        let mut head = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: keep-alive\r\n", payload.len());
                        for (k, v) in extra {
                            head.push_str(&format!("{k}: {v}\r\n"));
                        }
                        head.push_str("\r\n");
                        if out.write_all(head.as_bytes()).is_err() || out.write_all(&payload).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        LocalHttp { port, seen }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    pub fn requests(&self) -> Vec<SeenRequest> {
        self.seen.lock().clone()
    }
}

/// gzip-compress (what a server sends with `Content-Encoding: gzip`).
pub fn gzip(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut enc = flate2::write::GzEncoder::new(vec![], flate2::Compression::default());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}
