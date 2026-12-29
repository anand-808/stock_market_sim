//! The HTTP-layer tests of tests/test_desk_login.py, tests/test_notify.py and tests/test_desk.py, ported
//! with a fake desk; plus what the Rust server adds (static caching, keep-alive, streams, shutdown).
mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{call, gunzip, read_answer, request, FakeDesk, Running};
use misc::desk_login::{hash_password, DeskLogin, LockoutRules, LoginSL};
use serde_json::{json, Value};
use server::assets::StaticSource;
use server::{BackgroundRunner, ServerOptions};

const SECRET: &str = "t-correct-horse-9"; // made up for the tests

fn login_sl(rules: LockoutRules) -> LoginSL {
    LoginSL::new(DeskLogin::new("desk_user", &hash_password(SECRET, 1000, None).unwrap(), "test"), rules)
}

fn locked_desk() -> Running {
    let rules = LockoutRules { max_failures: 2, lockout_seconds: 30.0, ..LockoutRules::default() };
    Running::start(FakeDesk::new(), Some(login_sl(rules)), ServerOptions::default())
}

fn post(port: u16, path: &str, body: &Value, cookie: Option<&str>) -> common::Answer {
    let mut headers = vec![("Content-Type", "application/json")];
    if let Some(c) = cookie {
        headers.push(("Cookie", c));
    }
    call(port, "POST", path, Some(body.to_string().as_bytes()), &headers)
}

fn get(port: u16, path: &str, cookie: Option<&str>) -> common::Answer {
    match cookie {
        Some(c) => call(port, "GET", path, None, &[("Cookie", c)]),
        None => call(port, "GET", path, None, &[]),
    }
}

// ---- test_desk_login.py ------------------------------------------------------------------------------

#[test]
fn http_gate_login_and_logout() {
    let d = locked_desk();
    let p = d.port;
    let a = get(p, "/", None);
    assert_eq!((a.code, a.header("Location")), (303, Some("/login")));
    let a = get(p, "/login", None);
    assert!(a.code == 200 && String::from_utf8_lossy(&a.body).contains("id=\"login-form\""));
    assert_eq!(get(p, "/login.js", None).code, 200);
    assert_eq!(get(p, "/style.css", None).code, 200);
    for path in ["/app.js", "/data/synthetic", "/data/captures"] {
        let a = get(p, path, None);
        assert_eq!((a.code, a.json()), (401, json!({"error": "login needed", "login": true})), "{path}");
    }
    assert_eq!(post(p, "/data/view", &json!({}), None).code, 401);
    assert_eq!(
        get(p, "/auth/status", None).json(),
        json!({"login_required": true, "logged_in": false, "locked": false, "retry_after": 0.0, "attempts_left": 2})
    );

    let a = post(p, "/auth/login", &json!({"username": "desk_user", "password": "wrong"}), None);
    assert_eq!((a.code, &a.json()["attempts_left"]), (401, &json!(1)));
    let a = post(p, "/auth/login", &json!({"username": "desk_user", "password": SECRET}), None);
    assert_eq!((a.code, a.json()), (200, json!({"ok": true})));
    let cookie = a.header("Set-Cookie").unwrap().to_string();
    for part in ["HttpOnly", "SameSite=Strict", "Path=/", "Max-Age=43200"] {
        assert!(cookie.contains(part), "{cookie}");
    }
    let session = cookie.split(';').next().unwrap().to_string();
    assert!(session.starts_with("desk_session=desk_user."));

    assert_eq!(get(p, "/", Some(&session)).code, 200);
    let a = get(p, "/login", Some(&format!("a=1; {session}; b=2")));
    assert_eq!((a.code, a.header("Location")), (303, Some("/")));
    assert_eq!(get(p, "/data/synthetic", Some(&session)).code, 200);
    assert_eq!(get(p, "/auth/status", Some(&session)).json()["logged_in"], json!(true));

    let a = post(p, "/auth/logout", &json!({}), Some(&session));
    assert!(a.code == 200 && a.header("Set-Cookie").unwrap().contains("Max-Age=0"));
    assert_eq!(get(p, "/data/synthetic", Some(&session)).code, 401);
}

#[test]
fn http_lockout_answers_429_with_retry_after() {
    let d = locked_desk();
    let p = d.port;
    let mut last = None;
    for _ in 0..2 {
        last = Some(post(p, "/auth/login", &json!({"username": "desk_user", "password": "wrong"}), None));
    }
    let a = last.unwrap();
    assert_eq!((a.code, a.header("Retry-After")), (429, Some("30")));
    let body = a.json();
    assert!(body["locked"].as_bool().unwrap() && body["retry_after"].as_f64() == Some(30.0));
    let a = post(p, "/auth/login", &json!({"username": "desk_user", "password": SECRET}), None);
    assert!(a.code == 429 && a.header("Set-Cookie").is_none());
    let st = get(p, "/auth/status", None).json();
    let retry = st["retry_after"].as_f64().unwrap();
    assert!(st["locked"] == json!(true) && retry > 0.0 && retry <= 30.0);
}

#[test]
fn desk_without_a_login_stays_open() {
    let d = Running::start(FakeDesk::new(), None, ServerOptions::default());
    assert_eq!(get(d.port, "/", None).code, 200);
    assert_eq!(get(d.port, "/auth/status", None).json()["login_required"], json!(false));
    assert_eq!(get(d.port, "/login", None).code, 303);
}

#[test]
fn large_json_answers_go_out_gzipped_when_the_browser_accepts_it() {
    let d = Running::start(FakeDesk::new(), None, ServerOptions::default());
    // both requests on one keep-alive connection, as Caddy sends them
    let mut s = TcpStream::connect(("127.0.0.1", d.port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let body = br#"{"do": "big"}"#;
    s.write_all(&request("POST", "/data/view", Some(body), &[("Accept-Encoding", "gzip, deflate")], false)).unwrap();
    let zipped = read_answer(&mut s);
    assert_eq!((zipped.code, zipped.header("Content-Encoding")), (200, Some("gzip")));
    assert_eq!(zipped.header("Vary"), Some("Accept-Encoding"));
    s.write_all(&request("POST", "/data/view", Some(body), &[], false)).unwrap();
    let plain = read_answer(&mut s);
    assert!(plain.header("Content-Encoding").is_none());
    assert_eq!(gunzip(&zipped.body), plain.body);
    assert!(zipped.body.len() < plain.body.len() / 2);
    assert_eq!(plain.json(), common::big_payload());
    // a small answer is never compressed
    s.write_all(&request("GET", "/data/broker", None, &[("Accept-Encoding", "gzip")], true)).unwrap();
    let small = read_answer(&mut s);
    assert!(small.header("Content-Encoding").is_none() && small.json()["m"] == json!("broker_status"));
}

// ---- test_notify.py ------------------------------------------------------------------------------------

#[test]
fn desk_login_lockout_is_sent() {
    let desk = FakeDesk { notifier: true, ..FakeDesk::new() };
    let rules = LockoutRules { max_failures: 2, ..LockoutRules::default() };
    let d = Running::start(desk, Some(login_sl(rules)), ServerOptions::default());
    let wrong = json!({"username": "desk_user", "password": "wrong"});
    assert_eq!(post(d.port, "/auth/login", &wrong, None).code, 401);
    assert!(d.desk().notes.lock().unwrap().is_empty()); // one wrong try sends nothing
    assert_eq!(post(d.port, "/auth/login", &wrong, None).code, 429);
    let notes = d.desk().notes.lock().unwrap().clone();
    assert_eq!(
        notes,
        vec![(
            "login".to_string(),
            "🔐 <b>Desk login locked for 60 s</b>\nRepeated wrong passwords. If this wasn't you, check who has the desk's address.\nFrom 127.0.0.1".to_string(),
            Some(0.0)
        )]
    );
    assert!(!format!("{notes:?}").contains(SECRET));
}

#[test]
fn desk_notify_routes() {
    let desk = FakeDesk { notifier: true, notify_routes: true, ..FakeDesk::new() };
    let d = Running::start(desk, None, ServerOptions::default());
    assert_eq!(get(d.port, "/data/notify", None).json()["m"], json!("notify_status"));
    assert_eq!(post(d.port, "/data/notify", &json!({"action": "test"}), None).code, 200);
    assert!(d.desk().notes.lock().unwrap().last().unwrap().1.ends_with("Notifications are working."));
    let a = post(d.port, "/data/notify", &json!({"action": "categories", "categories": {"trades": false}}), None);
    assert_eq!((a.code, a.json()["categories"]["trades"].clone()), (200, json!(false)));
    assert_eq!(post(d.port, "/data/notify", &json!({"action": "nonsense"}), None).code, 400);

    let quiet = Running::start(FakeDesk { notify_routes: true, ..FakeDesk::new() }, None, ServerOptions::default());
    let a = post(quiet.port, "/data/notify", &json!({"action": "test"}), None);
    assert!(a.code == 400 && a.json()["error"].as_str().unwrap().contains("not set up"));
}

// ---- test_desk.py --------------------------------------------------------------------------------------

#[test]
fn server_serves_page_and_assets() {
    let d = Running::start(FakeDesk::new(), None, ServerOptions::default());
    let a = get(d.port, "/", None);
    assert!(a.code == 200 && a.header("Content-Type").unwrap().starts_with("text/html"));
    assert!(String::from_utf8_lossy(&a.body).contains("Option Desk"));
    assert_eq!(get(d.port, "/app.js", None).code, 200);
    assert_eq!(get(d.port, "/style.css", None).code, 200);
    for (path, ctype) in [("/logo.svg", "image/svg+xml"), ("/favicon.svg", "image/svg+xml"), ("/apple-touch-icon.png", "image/png"),
                          ("/icon-512.png", "image/png"), ("/manifest.webmanifest", "application/manifest+json")] {
        let r = get(d.port, path, None);
        assert!(r.code == 200 && r.header("Content-Type").unwrap().starts_with(ctype), "{path}");
    }
    assert_eq!(get(d.port, "/nope", None).code, 404);
}

#[test]
fn server_synthetic_steps_and_bad_input() {
    let d = Running::start(FakeDesk::new(), None, ServerOptions::default());
    assert_eq!(get(d.port, "/data/synthetic", None).json()["steps"], json!(0));
    assert_eq!(get(d.port, "/data/synthetic?advance=1", None).json()["steps"], json!(1));
    assert_eq!(get(d.port, "/data/synthetic?seed=9", None).json()["seed"], json!(9));
    assert_eq!(get(d.port, "/data/stored?at=not-a-time", None).code, 400);
    let a = post(d.port, "/data/view", &json!({"do": "bad"}), None);
    assert_eq!((a.code, a.json()), (400, json!({"error": "bad input here"})));
}

// ---- what the Rust server adds ------------------------------------------------------------------------

#[test]
fn static_files_are_cached_and_compressed() {
    let d = Running::start(FakeDesk::new(), None, ServerOptions::default());
    let plain = get(d.port, "/app.js", None);
    assert_eq!(plain.header("Content-Type"), Some("text/javascript; charset=utf-8"));
    assert_eq!(plain.header("Cache-Control"), Some("no-cache"));
    let etag = plain.header("ETag").unwrap().to_string();
    let modified = plain.header("Last-Modified").unwrap().to_string();
    let disk = std::fs::read(server::assets::default_static_dir().join("app.js")).unwrap();
    assert_eq!(plain.body, disk);

    let zipped = call(d.port, "GET", "/app.js", None, &[("Accept-Encoding", "br, gzip")]);
    assert_eq!(zipped.header("Content-Encoding"), Some("gzip"));
    assert_ne!(zipped.header("ETag").unwrap(), etag);
    assert_eq!(gunzip(&zipped.body), disk);
    assert!(zipped.body.len() < disk.len() / 3);

    for (name, value) in [("If-None-Match", etag.as_str()), ("If-Modified-Since", modified.as_str())] {
        let a = call(d.port, "GET", "/app.js", None, &[(name, value)]);
        assert!(a.code == 304 && a.body.is_empty() && a.header("ETag") == Some(etag.as_str()), "{name}");
    }
    let a = call(d.port, "GET", "/app.js", None, &[("If-None-Match", "\"other\"")]);
    assert_eq!(a.code, 200);
}

#[test]
fn static_files_can_come_from_disk() {
    let dir = std::env::temp_dir().join(format!("server-static-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("index.html"), "<p>first</p>").unwrap();
    let opts = ServerOptions { static_source: StaticSource::Disk(dir.clone()), ..ServerOptions::default() };
    let d = Running::start(FakeDesk::new(), None, opts);
    assert_eq!(get(d.port, "/", None).body, b"<p>first</p>");
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(dir.join("index.html"), "<p>second, longer</p>").unwrap();
    assert_eq!(get(d.port, "/", None).body, b"<p>second, longer</p>");
    // a missing file fails like Python's open()
    let a = get(d.port, "/app.js", None);
    assert_eq!(a.code, 500);
    assert!(a.json()["error"].as_str().unwrap().starts_with("FileNotFoundError: [Errno 2] No such file or directory:"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn keep_alive_serves_many_requests_on_one_connection() {
    let d = Running::start(FakeDesk::new(), None, ServerOptions::default());
    let mut s = TcpStream::connect(("127.0.0.1", d.port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    for i in 0..20 {
        let body = json!({"n": i}).to_string();
        s.write_all(&request("POST", "/data/view", Some(body.as_bytes()), &[], false)).unwrap();
        let a = read_answer(&mut s);
        assert_eq!(a.json(), json!({"m": "view", "args": [{"n": i}]}));
        assert!(a.header("Connection").is_none());
    }
    // pipelined: two requests in one write
    let mut both = request("GET", "/data/broker", None, &[], false);
    both.extend(request("GET", "/data/groww", None, &[], true));
    s.write_all(&both).unwrap();
    assert_eq!(read_answer(&mut s).json()["m"], json!("broker_status"));
    assert_eq!(read_answer(&mut s).json()["m"], json!("groww_status"));
    let mut rest = Vec::new();
    s.read_to_end(&mut rest).unwrap(); // closed after "Connection: close"
    assert!(rest.is_empty());

    // HTTP/1.0 always closes, as Python's server does
    let mut s = TcpStream::connect(("127.0.0.1", d.port)).unwrap();
    s.write_all(b"GET /data/broker HTTP/1.0\r\n\r\n").unwrap();
    let mut all = Vec::new();
    s.read_to_end(&mut all).unwrap();
    assert!(all.starts_with(b"HTTP/1.1 200 OK\r\n") && all.ends_with(b"\"args\": []}"));
}

#[test]
fn chunked_request_bodies_are_read() {
    let d = Running::start(FakeDesk::new(), None, ServerOptions::default());
    let mut s = TcpStream::connect(("127.0.0.1", d.port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    s.write_all(b"POST /data/view HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a\"\r\n3\r\n: 1\r\n1\r\n}\r\n0\r\n\r\n")
        .unwrap();
    assert_eq!(read_answer(&mut s).json(), json!({"m": "view", "args": [{"a": 1}]}));
}

#[test]
fn stream_sends_ticks_and_ends_on_shutdown() {
    let d = Running::start(FakeDesk::new(), None, ServerOptions::default());
    let mut s = TcpStream::connect(("127.0.0.1", d.port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    s.write_all(&request("GET", "/data/stream", None, &[], false)).unwrap();
    let mut got = Vec::new();
    let mut buf = [0u8; 4096];
    while !String::from_utf8_lossy(&got).contains("\n\n") || !String::from_utf8_lossy(&got).contains("event: ticks") {
        let n = s.read(&mut buf).unwrap();
        assert!(n > 0);
        got.extend_from_slice(&buf[..n]);
    }
    let text = String::from_utf8_lossy(&got).into_owned();
    assert!(text.contains("Content-Type: text/event-stream; charset=utf-8\r\n"));
    assert!(text.contains("event: ticks\ndata: {\"seq\": 1, \"ticks\": {\"NIFTY\": {\"ltp\": 24000.5}}, \"note\": \"\\u00e9\"}\n\n"));
    let started = Instant::now();
    d.server.shutdown();
    s.read_to_end(&mut got).unwrap(); // the stream ends with the server
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(d.desk().closes.load(Ordering::SeqCst), 1);
}

#[test]
fn shutdown_closes_the_desk_once_and_stops_accepting() {
    let d = Running::start(FakeDesk::new(), None, ServerOptions::default());
    let port = d.port;
    assert_eq!(get(port, "/data/broker", None).code, 200);
    d.server.shutdown();
    d.server.server_close();
    assert_eq!(d.desk().closes.load(Ordering::SeqCst), 1);
    drop(d);
}

#[test]
fn background_runner_beats_and_saves_on_stop() {
    let desk = Arc::new(FakeDesk::new());
    let path = PathBuf::from("/nonexistent/desk.session.pickle");
    let runner = BackgroundRunner::new(desk.clone(), Some(path.clone()), Duration::from_millis(10));
    runner.start();
    assert!(desk.background.load(Ordering::SeqCst));
    desk.dirty.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(120));
    assert!(desk.ticks.load(Ordering::SeqCst) >= 3);
    assert!(desk.saves.lock().unwrap().is_empty()); // not before SESSION_SAVE_SECONDS
    runner.stop();
    assert!(!desk.background.load(Ordering::SeqCst));
    assert_eq!(desk.saves.lock().unwrap().as_slice(), &[path]);
    assert!(!desk.dirty.load(Ordering::SeqCst));
}

#[test]
fn http_errors_have_a_status_line_and_extra_headers_are_sent() {
    let opts = ServerOptions {
        extra_headers: vec![("X-Content-Type-Options".into(), "nosniff".into())],
        ..ServerOptions::default()
    };
    let d = Running::start(FakeDesk::new(), None, opts);
    let a = get(d.port, "/data/broker", None);
    assert_eq!(a.header("X-Content-Type-Options"), Some("nosniff"));
    assert!(a.header("Server").unwrap().starts_with("OptionSellingDesk/"));
    // HEAD stays unsupported as in Python: the error page's length but no page
    let raw = common::exchange(d.port, &request("HEAD", "/", None, &[], true), false);
    let text = String::from_utf8_lossy(&raw);
    assert!(text.starts_with("HTTP/1.1 501 Unsupported method ('HEAD')\r\n") && text.ends_with("\r\n\r\n"), "{text}");
}

// ---- test_desk.py / test_background.py (the HTTP-layer parts) -----------------------------------------

#[test]
fn server_reports_bad_input() {
    let d = Running::start(FakeDesk::new(), None, ServerOptions::default());
    let a = get(d.port, "/data/stored?at=not-a-time", None);
    assert_eq!(a.code, 400);
    assert_eq!(a.json(), json!({"error": "Invalid isoformat string: 'not-a-time'"}));
}

#[test]
fn session_works_checks_the_main_reads() {
    assert_eq!(server::session_works(&FakeDesk::new()), Ok(()));
    let broken = FakeDesk { broken_trades: true, ..FakeDesk::new() };
    assert_eq!(
        server::session_works(&broken),
        Err("GET /data/trades failed after restore: {'error': \"AttributeError: 'NoneType' object has no attribute 'rows'\"}".into())
    );
}

#[test]
fn serve_refuses_an_open_host_without_a_login() {
    let opts = server::ServeOptions { host: "0.0.0.0".into(), port: 0, handle_signals: false, ..Default::default() };
    let err = server::serve(Arc::new(FakeDesk::new()), opts).unwrap_err();
    assert!(err.starts_with("Refusing to listen on 0.0.0.0 without a login: this desk can place real broker orders.\n"));
}

/// An index engine on server 2 listens on that server's private address without a login of its own: allowed only
/// with the engines' secret, without which it answers nothing.
#[test]
fn an_engine_with_the_secret_may_listen_on_a_private_address() {
    assert_eq!(server::webui::listen_allowed("10.0.0.244", false, true), Ok(()));
    assert!(server::webui::listen_allowed("10.0.0.244", false, false).unwrap_err().starts_with("Refusing to listen on 10.0.0.244 without a login"));
    assert_eq!(server::webui::listen_allowed("0.0.0.0", true, false), Ok(()));
    assert_eq!(server::webui::listen_allowed("127.0.0.1", false, false), Ok(()));
    // an empty secret is no secret: serve() still refuses
    let mut opts = server::ServeOptions { host: "0.0.0.0".into(), port: 0, handle_signals: false, ..Default::default() };
    opts.server.internal_key = Some("  ".into());
    assert!(server::serve(Arc::new(FakeDesk::new()), opts).unwrap_err().starts_with("Refusing to listen on 0.0.0.0"));
}

/// Another index's page shows this desk's Groww connection, even with that index's engine down, and no order or token goes
/// from there. The engine here is a closed port: whatever is passed on to it answers 503.
#[test]
fn another_index_reads_groww_here_and_orders_nothing() {
    let closed = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
    let bank = server::hosted::HostedIndex { key: "banknifty".into(), label: "Bank Nifty".into(), host: "127.0.0.1".into(), port: closed };
    let hosted = server::hosted::HostedDesks { entries: vec![bank], internal_key: "k".repeat(32) };
    let d = Running::start(FakeDesk::new(), None, ServerOptions { hosted: Some(Arc::new(hosted)), ..ServerOptions::default() });
    let on = |index: &str, method: &str, path: &str, body: Option<&Value>| {
        let cookie = format!("desk_index={index}");
        let body = body.map(|b| b.to_string());
        call(d.port, method, path, body.as_ref().map(|b| b.as_bytes()), &[("Cookie", cookie.as_str())])
    };
    for index in ["nifty", "banknifty"] {
        assert_eq!(on(index, "GET", "/data/groww", None).json(), json!({"m": "groww_status", "args": []}), "{index}");
        // reading the account asks Groww for a sync and nothing else, whatever the address says
        let a = on(index, "GET", "/data/groww?sync=1&segment=FNO&action=place_basket&confirm=true", None);
        assert_eq!(a.json(), json!({"m": "groww_action", "args": [{"action": "sync", "segment": "FNO"}]}), "{index}");
    }
    // everything else of that index still goes to its engine
    assert_eq!(on("banknifty", "GET", "/data/broker", None).code, 503);
    for action in ["preview_basket", "place_basket", "place_order", "modify_order", "cancel_order", "square_off", "connect", "disconnect", "sync", "status"] {
        let body = json!({"action": action, "confirm": true, "access_token": "t"});
        for path in ["/data/groww", "/data/groww?book=fno"] {
            let a = on("banknifty", "POST", path, Some(&body));
            assert_eq!((a.code, a.json()), (400, json!({"error": server::hosted::GROWW_ELSEWHERE})), "{action} {path}");
        }
        // Nifty's own page and the Stocks side reach the desk as before, where every lock is
        assert_eq!(on("nifty", "POST", "/data/groww", Some(&body)).json()["args"][0], body, "{action}");
        assert_eq!(on("banknifty", "POST", "/data/groww?book=stocks", Some(&body)).json()["args"][0], body, "{action}");
    }
}

#[test]
fn offline_build_answers_broker_paths_with_an_explanation() {
    let desk = FakeDesk::new();
    let (status, payload) = server::handle_request(&desk, "GET", "/data/quote?code=NIFTY", b"", true);
    assert_eq!(status, 501);
    assert!(payload.json().unwrap()["error"].as_str().unwrap().contains("offline phone version"));
    let (status, payload) = server::handle_request(&desk, "GET", "/data/captures", b"", true);
    assert_eq!((status, payload.json().unwrap()["can_fetch"].clone()), (200, json!(false)));
    let (_, payload) = server::handle_request(&desk, "POST", "/data/history", b"{}", true);
    assert_eq!(payload.json().unwrap()["args"][1], json!(true));
}

// ---- the guarded login (misc::login_guard) ----------------------------------------------------------------

fn guarded_desk(name: &str, desk: FakeDesk) -> Running {
    let dir = std::env::temp_dir().join(format!("http-guard-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut sl = login_sl(LockoutRules::default());
    sl.guard = Some(misc::login_guard::LoginGuard::with_clock(
        &dir.join("desk.db").display().to_string(),
        Some(dir.join("codes.json")),
        Box::new(misc::login_guard::wall),
    ));
    Running::start(desk, Some(sl), ServerOptions::default())
}

/// A login as Caddy passes it on.
fn guarded_login(port: u16, ip: &str, password: &str, location: Value, cookie: &str) -> common::Answer {
    let body = json!({"username": "desk_user", "password": password, "location": location, "screen": "393x852", "touch": true});
    call(port, "POST", "/auth/login?user=desk_user", Some(body.to_string().as_bytes()),
        &[("X-Forwarded-For", ip), ("X-Forwarded-Proto", "https"), ("User-Agent", "Mozilla/5.0 (iPhone) Version/26.1 Safari/604.1"), ("Cookie", cookie)])
}

fn cookies(a: &common::Answer) -> String {
    a.headers.iter().filter(|(n, _)| n.eq_ignore_ascii_case("Set-Cookie")).map(|(_, v)| v.split(';').next().unwrap()).collect::<Vec<_>>().join("; ")
}

#[test]
fn guarded_login_over_http() {
    let d = guarded_desk("login", FakeDesk { notifier: true, ..FakeDesk::new() });
    let p = d.port;
    let here = json!({"lat": 12.9716, "lon": 77.5946, "accuracy": 20});
    assert_eq!((get(p, "/auth/status", None).json()["guard"].clone(), get(p, "/auth/logins", None).code), (json!(true), 401));
    let a = guarded_login(p, "49.37.10.20", SECRET, Value::Null, "");
    assert_eq!((a.code, a.json()["need_location"].clone(), a.header("Set-Cookie")), (428, json!(true), None));
    let a = guarded_login(p, "49.37.10.20", SECRET, json!({"error": "not allowed"}), "");
    assert_eq!((a.code, a.json()["no_location"].clone(), a.header("Set-Cookie")), (403, json!(true), None));
    // a made-up place that is on no map is no location
    assert_eq!(guarded_login(p, "49.37.10.20", SECRET, json!({"lat": 912.0, "lon": 77.0, "accuracy": 20}), "").code, 403);
    let a = guarded_login(p, "49.37.10.20", SECRET, here.clone(), "");
    assert_eq!((a.code, a.json()), (200, json!({"ok": true})));
    let set: Vec<&str> = a.headers.iter().filter(|(n, _)| n.eq_ignore_ascii_case("Set-Cookie")).map(|(_, v)| v.as_str()).collect();
    assert!(set.len() == 2 && set.iter().all(|c| c.contains("HttpOnly") && c.contains("SameSite=Strict") && c.ends_with("; Secure")), "{set:?}");
    let mine = cookies(&a);
    assert_eq!(get(p, "/data/synthetic", Some(&mine)).code, 200);
    // the address is the visitor's, not Caddy's
    let v = get(p, "/auth/logins", Some(&mine)).json();
    assert_eq!((v["events"][0]["ip"].clone(), v["events"][0]["device"].clone(), v["sessions"][0]["this"].clone()), (json!("49.37.10.20"), json!("iPhone"), json!(true)));
    assert_eq!(v["events"].as_array().unwrap().len(), 3);
    let notes = d.desk().notes.lock().unwrap().clone();
    assert!(notes.len() == 3 && notes[2].0 == "login" && notes[2].1.contains("Login to your desk from a new device") && notes[2].1.contains("49.37.10.20"));
    assert!(!format!("{notes:?}{v}").contains(SECRET));
    // a stranger is blocked, he is not
    for _ in 0..4 {
        assert_eq!(guarded_login(p, "5.5.5.5", "wrong", here.clone(), "").code, 401);
    }
    let a = guarded_login(p, "5.5.5.5", "wrong", here.clone(), "");
    assert_eq!((a.code, a.header("Retry-After")), (429, Some("60")));
    assert_eq!(guarded_login(p, "5.5.5.5", SECRET, here.clone(), "").code, 429);
    // an address the stranger writes itself is not believed: Caddy's is the last one
    assert_eq!(guarded_login(p, "49.37.10.20, 5.5.5.5", SECRET, here.clone(), "").code, 429);
    let b = guarded_login(p, "49.37.10.20", SECRET, here, &mine);
    assert_eq!(b.code, 200);
    // log the first one out from the second
    let other = cookies(&b);
    let v = get(p, "/auth/logins", Some(&other)).json();
    let id = v["sessions"].as_array().unwrap().iter().find(|s| s["this"] == json!(false)).unwrap()["id"].clone();
    assert_eq!(post(p, "/auth/logins", &json!({"action": "logout", "id": id}), Some(&other)).code, 200);
    assert_eq!((get(p, "/data/synthetic", Some(&mine)).code, get(p, "/data/synthetic", Some(&other)).code), (401, 200));
    assert_eq!(post(p, "/auth/logins", &json!({"action": "nonsense"}), Some(&other)).code, 400);
    assert_eq!(post(p, "/auth/logins", &json!({"action": "logout_all"}), None).code, 401);
    assert_eq!(post(p, "/auth/logout", &json!({}), Some(&other)).code, 200);
    assert_eq!(get(p, "/data/synthetic", Some(&other)).code, 401);
}

#[test]
fn logging_a_device_out_ends_its_price_stream() {
    let d = guarded_desk("stream", FakeDesk::new());
    let a = guarded_login(d.port, "49.37.10.20", SECRET, json!({"lat": 1.0, "lon": 2.0, "accuracy": 3.0}), "");
    let mine = cookies(&a);
    let mut s = TcpStream::connect(("127.0.0.1", d.port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    s.write_all(&request("GET", "/data/stream", None, &[("Cookie", &mine)], false)).unwrap();
    let mut buf = [0u8; 4096];
    assert!(s.read(&mut buf).unwrap() > 0);
    assert_eq!(post(d.port, "/auth/logins", &json!({"action": "logout_all"}), Some(&mine)).code, 200);
    let t = Instant::now();
    while s.read(&mut buf).unwrap() > 0 {}
    assert!(t.elapsed() < Duration::from_secs(5));
}

/// Bharat's desk: started without the guard, it answers as it always did.
#[test]
fn a_desk_without_the_guard_has_none_of_it() {
    let d = locked_desk();
    let st = get(d.port, "/auth/status", None).json();
    assert!(st.get("guard").is_none());
    let a = guarded_login(d.port, "49.37.10.20", SECRET, Value::Null, "");
    assert_eq!((a.code, a.json()), (200, json!({"ok": true})));
    let mine = cookies(&a);
    assert!(mine.starts_with("desk_session=") && !mine.contains(';'), "one cookie: {mine}");
    assert!(!a.header("Set-Cookie").unwrap().contains("Secure"));
    assert_eq!(get(d.port, "/auth/logins", Some(&mine)).code, 404);
    assert_eq!(post(d.port, "/auth/logins", &json!({"action": "logout_all"}), Some(&mine)).code, 404);
    assert_eq!(get(d.port, "/", Some(&mine)).code, 200);
}
