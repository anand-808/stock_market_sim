//! GET /api/widget-summary over HTTP: the only data anyone may read without a login.
mod common;

use std::sync::atomic::Ordering;

use common::{call, Answer, FakeDesk, Running};
use misc::desk_login::{hash_password, DeskLogin, LockoutRules, LoginSL};
use serde_json::json;
use server::widget::PATH;
use server::ServerOptions;

fn desk(fake: FakeDesk, opts: ServerOptions) -> Running {
    let login = DeskLogin::new("desk_user", &hash_password("t-correct-horse-9", 1000, None).unwrap(), "test");
    Running::start(fake, Some(LoginSL::new(login, LockoutRules::default())), opts)
}

fn open() -> ServerOptions {
    ServerOptions { widget_summary: true, ..Default::default() }
}

fn from(d: &Running, method: &str, path: &str, ip: &str) -> Answer {
    call(d.port, method, path, None, &[("X-Forwarded-For", ip), ("Origin", "https://example.com")])
}

/// What every answer of the route keeps to, errors too.
fn quiet(a: &Answer) {
    assert_eq!(a.header("X-Robots-Tag"), Some("noindex"));
    assert_eq!(a.header("Server"), None);
    assert!(!a.headers.iter().any(|(n, _)| n.to_ascii_lowercase().starts_with("access-control")), "{:?}", a.headers);
    let text = String::from_utf8_lossy(&a.body).to_string();
    for word in ["/opt", "desk.db", "OperationalError", "OptionSelling", "0.2"] {
        assert!(!text.contains(word), "{text}");
    }
}

#[test]
fn only_the_listed_fields_and_from_the_copy() {
    let d = desk(FakeDesk::new(), open());
    for path in [PATH.to_string(), format!("{PATH}?fields=all&debug=1")] {
        let a = from(&d, "GET", &path, "203.0.113.1");
        assert_eq!(a.code, 200);
        assert_eq!(a.json(), json!({"market": "open", "desk": "running",
            "fno": {"total_pnl": -1250, "today_pnl": 300, "open_positions": 7, "closed_today": 2}, "updated_at": "2026-12-24T10:00:00+05:30"}));
        quiet(&a);
    }
    assert_eq!(d.desk().widget_asks.load(Ordering::SeqCst), 1);
}

#[test]
fn every_other_method_is_refused() {
    let d = desk(FakeDesk::new(), open());
    for m in ["POST", "PUT", "PATCH", "DELETE", "OPTIONS", "TRACE", "get", "XYZ"] {
        let a = from(&d, m, PATH, "203.0.113.2");
        assert_eq!((a.code, a.header("Allow")), (405, Some("GET")), "{m}");
        quiet(&a);
    }
    let raw = common::exchange(d.port, &common::request("HEAD", PATH, None, &[], true), false);
    assert!(raw.starts_with(b"HTTP/1.1 405 ") && raw.ends_with(b"\r\n\r\n"));
    assert_eq!(d.desk().widget_asks.load(Ordering::SeqCst), 0);
}

#[test]
fn thirty_a_minute_and_a_made_up_address_does_not_help() {
    let d = desk(FakeDesk::new(), open());
    for i in 0..30 {
        assert_eq!(from(&d, "GET", PATH, &format!("198.51.100.{i}, 203.0.113.3")).code, 200);
    }
    let a = from(&d, "GET", PATH, "198.51.100.99, 203.0.113.3");
    assert_eq!(a.code, 429);
    assert!(a.header("Retry-After").unwrap().parse::<u64>().unwrap() <= 60);
    quiet(&a);
    assert_eq!(from(&d, "GET", PATH, "203.0.113.4").code, 200);
}

#[test]
fn a_failure_says_nothing_and_is_not_retried_at_once() {
    let d = desk(FakeDesk { widget_fails: true, ..FakeDesk::new() }, open());
    for _ in 0..3 {
        let a = from(&d, "GET", PATH, "203.0.113.5");
        assert_eq!((a.code, a.json()), (503, json!({"error": "unavailable"})));
        quiet(&a);
    }
    assert_eq!(d.desk().widget_asks.load(Ordering::SeqCst), 1);
}

#[test]
fn nothing_else_opens() {
    let closed = [
        "/api", "/api/", "/api/widget-summary/", "/api/widget-summary/x", "/api/Widget-summary", "/api/widget-summary%2f", "/api/state", "/data/broker",
        "/data/health", "/data/algo", "/data/stream", "/data/simlab", "/api/widget-summary/../../data/broker", "/data/broker?x=/api/widget-summary",
    ];
    let (on, off) = (desk(FakeDesk::new(), open()), desk(FakeDesk::new(), ServerOptions::default()));
    for path in closed {
        for d in [&on, &off] {
            assert_eq!(call(d.port, "GET", path, None, &[]).code, 401, "{path}");
            assert_eq!(call(d.port, "POST", path, Some(b"{}"), &[]).code, 401, "{path}");
        }
    }
    assert_eq!(call(off.port, "GET", PATH, None, &[]).code, 401);
    // an engine of the index selector stays behind its secret whatever the switch says
    let engine = Running::start(FakeDesk::new(), None, ServerOptions { internal_key: Some("k".repeat(32)), ..open() });
    assert_eq!(call(engine.port, "GET", PATH, None, &[]).code, 403);
}
