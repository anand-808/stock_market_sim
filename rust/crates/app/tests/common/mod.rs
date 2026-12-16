//! Shared fixtures for the desk tests (tests/conftest.py and the `desk` fixtures of the Python test files).
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Once};

use app::state::{DeskOptions, DeskState};
use chrono::{FixedOffset, TimeZone};
use dcore::clock::Dt;
use dcore::Settings;
use parking_lot::{Mutex, MutexGuard};
use serde_json::{json, Value};
use server::{handle_request, Payload};

static SECRETS: Once = Once::new();
static SEQ: AtomicUsize = AtomicUsize::new(0);
static SERIAL: Mutex<()> = Mutex::new(());

/// Broker settings written by a test go to a folder of this test process, never ~/.config/optionselling
/// (conftest's `_private_files_in_tmp`; one folder per process, since the variable is process-wide).
pub fn private_files() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("app-tests-private-{}", std::process::id()));
    SECRETS.call_once(|| {
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var(dcore::private_files::SECRETS_DIR_ENV, &dir);
    });
    dir
}

/// Tests that read or write the broker files take turns.
pub fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock()
}

/// A fresh temporary folder (pytest's `tmp_path`), removed when dropped.
pub struct TmpDir(pub PathBuf);

impl TmpDir {
    pub fn new(tag: &str) -> TmpDir {
        private_files();
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("app-test-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TmpDir(dir)
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
    pub fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn ist() -> FixedOffset {
    FixedOffset::east_opt(5 * 3600 + 1800).unwrap()
}

pub fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> Dt {
    ist().with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap()
}

/// A clock the test moves (minutes after `base`).
#[derive(Clone)]
pub struct TestClock {
    pub base: Dt,
    pub seconds: Arc<AtomicI64>,
}

impl TestClock {
    pub fn new(base: Dt) -> TestClock {
        TestClock { base, seconds: Arc::new(AtomicI64::new(0)) }
    }
    pub fn now(&self) -> Dt {
        self.base + chrono::Duration::seconds(self.seconds.load(Ordering::SeqCst))
    }
    pub fn set(&self, t: Dt) {
        self.seconds.store((t - self.base).num_seconds(), Ordering::SeqCst);
    }
    pub fn advance_minutes(&self, m: i64) {
        self.seconds.fetch_add(m * 60, Ordering::SeqCst);
    }
    pub fn options(&self) -> DeskOptions {
        let c = self.clone();
        DeskOptions { clock: Some(Arc::new(move || c.now())), ..Default::default() }
    }
}

/// `DeskState(cfg, tmp_path / "desk.db", seed)` (the real clock unless `o` has one); the broker files are left
/// alone unless the test asks.
pub fn desk_with(dir: &TmpDir, seed: i64, mut o: DeskOptions) -> Arc<DeskState> {
    o.db_path = Some(dir.join("desk.db").to_string_lossy().into_owned());
    o.seed = Some(seed);
    // the day rules are off unless a test switches them on (their own tests do; the others test other things)
    misc::day_rules::save(&dir.join("shared"), &misc::day_rules::DayRules { enabled: false, ..Default::default() }).expect("day rules");
    DeskState::new(&Settings::default(), o).expect("desk")
}

pub fn desk(dir: &TmpDir, seed: i64) -> Arc<DeskState> {
    desk_with(dir, seed, DeskOptions { skip_broker_restore: true, ..Default::default() })
}

/// One request through the desk's HTTP handler: (status, JSON answer).
pub fn call(d: &DeskState, method: &str, path: &str, body: Option<&Value>) -> (u16, Value) {
    let raw = body.map(|b| serde_json::to_vec(b).unwrap()).unwrap_or_default();
    let (status, payload) = handle_request(d, method, path, &raw, false);
    let v = match payload {
        Payload::Json(v) => v,
        Payload::NonFinite(x) => panic!("the answer holds the non-finite float {x}"),
    };
    (status, v)
}

pub fn get(d: &DeskState, path: &str) -> Value {
    let (status, v) = call(d, "GET", path, None);
    assert_eq!(status, 200, "GET {path}: {v}");
    v
}

pub fn post(d: &DeskState, path: &str, body: &Value) -> Value {
    let (status, v) = call(d, "POST", path, Some(body));
    assert_eq!(status, 200, "POST {path} {body}: {v}");
    v
}

/// `post_view(base, body)`.
pub fn post_view(d: &DeskState, body: Value) -> Value {
    post(d, "/data/view", &body)
}

/// A request the desk must refuse: (status, the error text).
pub fn refused(d: &DeskState, method: &str, path: &str, body: Option<&Value>) -> (u16, String) {
    let (status, v) = call(d, method, path, body);
    assert!(status >= 400, "{method} {path} should fail: {v}");
    (status, v["error"].as_str().unwrap_or_default().to_string())
}

pub fn view_error(d: &DeskState, body: Value) -> (u16, String) {
    refused(d, "POST", "/data/view", Some(&body))
}

pub fn step() -> Value {
    json!({"source": {"mode": "synthetic", "action": "step"}})
}

pub fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"))
}

pub fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_else(|| panic!("not text: {v}"))
}

pub fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6 * b.abs().max(1e-12)
}

/// Python's `==` between a JSON number and a number (2 == 2.0).
pub fn eqn(v: &Value, x: f64) -> bool {
    v.as_f64() == Some(x)
}
