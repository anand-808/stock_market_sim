//! The guest login over HTTP: every route the server has, asked as a guest. What is not on the guest's list is refused
//! before it reaches the desk, on this server and on an index's engine.
mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{call, gunzip, request, Answer, FakeDesk, Running};
use misc::desk_login::{hash_password, DeskLogin, LockoutRules, LoginSL};
use serde_json::{json, Value};
use server::hosted::{HostedDesks, HostedIndex};
use server::ServerOptions;

const SECRET: &str = "t-correct-horse-9"; // made up for the tests
const GUEST: &str = "t-look-only-22"; // made up for the tests
const KEY: &str = "kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk"; // made up for the tests

fn desk(name: &str, opts: ServerOptions) -> Running {
    let dir = std::env::temp_dir().join(format!("http-guest-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut sl = LoginSL::new(DeskLogin::new("desk_user", &hash_password(SECRET, 1000, None).unwrap(), "test"), LockoutRules::default());
    let db = dir.join("desk.db").display().to_string();
    sl.guard = Some(misc::login_guard::LoginGuard::with_clock(&db, Some(dir.join("codes.json")), Box::new(misc::login_guard::wall)));
    Running::start(FakeDesk { notifier: true, ..FakeDesk::new() }, Some(sl), opts)
}

fn send(port: u16, method: &str, path: &str, body: Option<&Value>, cookie: &str) -> Answer {
    let text = body.map(|b| b.to_string());
    call(port, method, path, text.as_ref().map(|b| b.as_bytes()), &[("Cookie", cookie), ("Content-Type", "application/json"), ("X-Forwarded-For", "49.37.10.20"), ("X-Forwarded-Proto", "https")])
}

fn cookie(a: &Answer) -> String {
    a.headers.iter().filter(|(n, _)| n.eq_ignore_ascii_case("Set-Cookie")).map(|(_, v)| v.split(';').next().unwrap()).collect::<Vec<_>>().join("; ")
}

fn owner(d: &Running) -> String {
    let a = send(d.port, "POST", "/auth/login", Some(&json!({"username": "desk_user", "password": SECRET, "location": {"lat": 1.0, "lon": 2.0, "accuracy": 3.0}})), "");
    assert_eq!(a.code, 200);
    cookie(&a)
}

/// The owner's cookies and a guest's.
fn both(d: &Running) -> (String, String) {
    let mine = owner(d);
    let a = send(d.port, "POST", "/auth/logins", Some(&json!({"action": "guest_create", "username": "visitor", "password": GUEST})), &mine);
    assert_eq!((a.code, a.json()), (200, json!({"ok": true})));
    (mine, guest(d))
}

fn guest(d: &Running) -> String {
    let a = send(d.port, "POST", "/auth/login?user=visitor", Some(&json!({"username": "visitor", "password": GUEST})), "");
    assert_eq!((a.code, a.json()), (200, json!({"ok": true})), "no location is asked for");
    let set: Vec<&(String, String)> = a.headers.iter().filter(|(n, _)| n.eq_ignore_ascii_case("Set-Cookie")).collect();
    assert!(set.len() == 1 && set[0].1.starts_with("desk_session=visitor.") && set[0].1.contains("HttpOnly") && set[0].1.ends_with("; Secure"), "{set:?}");
    cookie(&a)
}

/// Every address under /data/ in the server's own source, so that a new route is looked at here too. The four that take the
/// rest of the address as a name come with all their names.
fn every_route() -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for part in include_str!("../src/webui.rs").split("\"/data/").skip(1) {
        let p = part.split('"').next().unwrap();
        if !p.contains('{') && !out.contains(&format!("/data/{p}")) {
            out.push(format!("/data/{p}"));
        }
    }
    assert!(out.len() > 35, "{out:?}");
    for (head, names) in [
        ("upkeep/", "login real gaps backup days secrets"),
        ("models/", "list says one here"),
        ("recorder/", "costs flow participants calendar breakout_plan movers cues picker stock_algo predictions prediction_rows trade save x"),
    ] {
        out.extend(names.split(' ').map(|n| format!("/data/{head}{n}")));
    }
    out
}

const READS: &[&str] = &[
    "/data/underlying", "/data/broker", "/data/groww", "/data/simlab", "/data/autorun", "/data/search", "/data/indices", "/data/quote", "/data/models", "/data/track_record", "/data/stored", "/data/captures", "/data/opening",
    "/data/chart", "/data/instrument_chart", "/data/fno_stocks", "/data/stock_chart", "/data/index_map", "/data/stock_chain", "/data/stock_picks", "/data/algo", "/data/recorder", "/data/portfolio_risk", "/data/master_manager",
    "/data/journal", "/data/algo/report", "/data/footprint", "/data/health", "/data/trades", "/data/coverage", "/data/stream", "/data/upkeep/days", "/data/models/list", "/data/models/says", "/data/models/one",
    "/data/recorder/costs", "/data/recorder/flow", "/data/recorder/participants", "/data/recorder/calendar", "/data/recorder/breakout_plan", "/data/recorder/movers", "/data/recorder/cues", "/data/recorder/picker",
    "/data/recorder/stock_algo", "/data/recorder/predictions", "/data/recorder/prediction_rows",
];

#[test]
fn every_route_as_a_guest() {
    let d = desk("routes", ServerOptions::default());
    let (_, g) = both(&d);
    let notes = d.desk().notes.lock().unwrap().len();
    let mut refused = vec![];
    for p in every_route() {
        if p != "/data/stream" {
            let a = send(d.port, "GET", &p, None, &g);
            assert_eq!(a.code == 403, !READS.contains(&p.as_str()), "GET {p}: {}", a.code);
            if a.code == 403 {
                assert_eq!(a.json(), server::guest::refusal(), "{p}");
                refused.push(format!("GET {p}"));
            } else {
                assert_eq!(a.header(server::guest::HEADER), Some("1"), "{p}");
            }
        }
        // every change, with whatever body, with and without a query
        for body in [json!({}), json!({"action": "sync"}), json!({"action": "state"}), json!({"action": "place", "confirm": true, "days": 3}), json!([1])] {
            for query in ["", "?book=stocks", "?sync=1"] {
                let a = send(d.port, "POST", &format!("{p}{query}"), Some(&body), &g);
                if p == "/data/view" && query.is_empty() && body.is_object() {
                    assert_eq!(a.json()["m"], "view");
                    continue;
                }
                assert_eq!(a.code, 403, "POST {p}{query} {body}");
            }
        }
        refused.push(format!("POST {p}"));
    }
    for (m, p) in [("GET", "/auth/logins"), ("POST", "/auth/logins"), ("GET", "/auth/logins?limit=5"), ("POST", "/auth/other"), ("POST", "/"), ("POST", "/data/simlab/"), ("GET", "/data/%73ynthetic"), ("GET", "/data/../auth/logins")] {
        let a = send(d.port, m, p, (m == "POST").then(|| json!({"action": "logout_all"})).as_ref(), &g);
        assert_eq!(a.code, 403, "{m} {p}");
        refused.push(format!("{m} {p}"));
    }
    println!("refused to a guest:\n  {}", refused.join("\n  "));
    // other ways to ask
    for m in ["PUT", "DELETE", "PATCH", "OPTIONS"] {
        let a = send(d.port, m, "/data/simlab", Some(&json!({"action": "clear"})), &g);
        assert!(a.code >= 400, "{m}: {}", a.code);
    }
    // nothing reached the desk that changes it
    assert_eq!((d.desk().steps.load(std::sync::atomic::Ordering::SeqCst), d.desk().seed.load(std::sync::atomic::Ordering::SeqCst)), (0, 7));
    assert_eq!(d.desk().notes.lock().unwrap().len(), notes);
    assert!(!d.desk().dirty.load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn reads_with_side_effects_are_cut_down() {
    let d = desk("side", ServerOptions::default());
    let (mine, g) = both(&d);
    let get = |p: &str| send(d.port, "GET", p, None, &g);
    // the owner's account at Groww is not read
    assert_eq!(get("/data/groww").json()["m"], "groww_status");
    assert_eq!(get("/data/groww?sync=0&segment=FNO").json()["m"], "groww_status");
    for p in ["/data/groww?sync=1", "/data/groww?sync=1&segment=FNO", "/data/groww?sync=0&sync=1", "/data/stock_picks?refresh=1", "/data/synthetic?advance=1", "/data/synthetic?reset=1&seed=4", "/data/export?source=desk", "/data/simlab?book=stocks&x=1"] {
        assert_eq!(get(p).code, 403, "{p}");
    }
    let v = send(d.port, "POST", "/data/view", Some(&json!({"simulator": {"action": "exit_all"}, "risk_limits": {"max_trades": 1}, "news": {"headline": "x"}, "source": {"mode": "live", "action": "refresh"}, "chain_expiry": "2026-12-31"})), &g);
    assert_eq!(v.json(), json!({"m": "view", "args": [{"chain_expiry": "2026-12-31", "source": {"mode": "live", "action": "none"}}]}));
    // the owner's own requests are as they were
    assert_eq!(send(d.port, "GET", "/data/groww?sync=1", None, &mine).json()["m"], "groww_action");
    let mine_view = send(d.port, "POST", "/data/view", Some(&json!({"simulator": {"action": "exit_all"}})), &mine);
    assert_eq!(mine_view.json()["args"][0], json!({"simulator": {"action": "exit_all"}}));
    assert_eq!(send(d.port, "GET", "/data/synthetic?advance=1", None, &mine).json()["steps"], 1);
    assert!(send(d.port, "GET", "/data/broker", None, &mine).header(server::guest::HEADER).is_none());
    // the pages know who is looking
    assert_eq!(get("/auth/status").json()["guest"], true);
    assert!(send(d.port, "GET", "/auth/status", None, &mine).json().get("guest").is_none());
    assert_eq!((get("/").code, get("/app.js").code), (200, 200));
    // too large, or no JSON
    let big = json!({"settings": "x".repeat(70_000)});
    assert_eq!(send(d.port, "POST", "/data/view", Some(&big), &g).code, 403);
    let a = call(d.port, "POST", "/data/view", Some(b"{not json"), &[("Cookie", &g)]);
    assert_eq!(a.code, 403);
}

/// A search or stock page a guest opens is answered once for everyone, and what a guest gets is never given to the owner.
#[test]
fn guests_share_answers_and_the_owner_does_not() {
    let d = desk("shelf", ServerOptions::default());
    let (mine, g) = both(&d);
    let g2 = guest(&d);
    let q = "/data/search?q=RELIANCE&limit=8";
    let a = send(d.port, "GET", q, None, &g);
    assert_eq!(a.json(), json!({"m": "search", "args": ["RELIANCE", 8]}));
    assert_eq!(send(d.port, "GET", q, None, &g2).body, a.body);
    // health swaps the fake desk's flag: the second guest within the time gets the first one's answer
    d.desk().dirty.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(send(d.port, "GET", "/data/health", None, &g).json()["dirty"], true);
    assert_eq!(send(d.port, "GET", "/data/health", None, &g2).json()["dirty"], true);
    assert_eq!(send(d.port, "GET", "/data/health", None, &mine).json()["dirty"], false);
    // an answer that failed is not kept, and one that worked before stands in for it with a 200
    assert_eq!(send(d.port, "GET", "/data/search?q=bad", None, &g).code, 400);
    assert_eq!(send(d.port, "GET", "/data/search?q=token", None, &g).code, 401);
    let z = call(d.port, "GET", "/data/search?q=big", None, &[("Cookie", &g), ("Accept-Encoding", "gzip")]);
    assert_eq!(serde_json::from_slice::<Value>(&gunzip(&z.body)).unwrap(), common::big_payload());
    let plain = send(d.port, "GET", "/data/search?q=big", None, &g);
    assert!(plain.header("Content-Encoding").is_none() && plain.json() == common::big_payload());
}

fn hosted(port: u16) -> ServerOptions {
    let bank = HostedIndex { key: "banknifty".into(), label: "Bank Nifty".into(), host: "127.0.0.1".into(), port };
    ServerOptions { hosted: Some(Arc::new(HostedDesks { entries: vec![bank], internal_key: KEY.into() })), ..ServerOptions::default() }
}

#[test]
fn an_index_on_the_other_server_refuses_a_guest_too() {
    let engine = Running::start(FakeDesk { notifier: true, ..FakeDesk::new() }, None, ServerOptions { internal_key: Some(KEY.into()), ..ServerOptions::default() });
    let d = desk("engine", hosted(engine.port));
    let (mine, g) = both(&d);
    let g = format!("{g}; desk_index=banknifty");
    for p in every_route() {
        let bodies = [json!({}), json!({"action": "place", "confirm": true})];
        for b in &bodies {
            let a = send(d.port, "POST", &p, Some(b), &g);
            assert_eq!(a.code == 200, p == "/data/view", "POST {p}");
            // straight at the engine with the guest's mark, as if the desk in front had let it through
            let text = b.to_string();
            let a = call(engine.port, "POST", &p, Some(text.as_bytes()), &[("X-Desk-Internal", KEY), (server::guest::HEADER, "1")]);
            assert_eq!(a.code == 200, p == "/data/view", "engine POST {p}");
        }
        if p != "/data/stream" {
            assert_eq!(send(d.port, "GET", &p, None, &g).code == 403, !READS.contains(&p.as_str()), "GET {p}");
            let a = call(engine.port, "GET", &p, None, &[("X-Desk-Internal", KEY), (server::guest::HEADER, "1")]);
            assert_eq!(a.code == 403, !READS.contains(&p.as_str()), "engine GET {p}");
        }
    }
    assert_eq!(engine.desk().steps.load(std::sync::atomic::Ordering::SeqCst), 0);
    // it is the engine that answers a guest there
    engine.desk().dirty.store(true, std::sync::atomic::Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(10));
    assert_eq!(send(d.port, "GET", "/data/trades?limit=3", None, &g).json(), json!({"m": "trade_history", "args": [3]}));
    // the owner on that index is as before
    assert_eq!(send(d.port, "GET", "/data/synthetic?advance=1", None, &format!("{mine}; desk_index=banknifty")).json()["steps"], 1);
    // without the secret the engine answers nobody
    assert_eq!(call(engine.port, "GET", "/data/broker", None, &[(server::guest::HEADER, "1")]).code, 403);
}

/// An engine still on the program before this one would answer a guest like the owner: the desk in front doesn't pass that on.
#[test]
fn an_older_engine_shows_a_guest_nothing() {
    let old = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = old.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in old.incoming() {
            let mut s = s.unwrap();
            let mut buf = [0u8; 8192];
            let _ = s.read(&mut buf);
            let body = r#"{"token_masked": "secret-of-the-owner"}"#;
            let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes());
        }
    });
    let d = desk("old-engine", hosted(port));
    let (_, g) = both(&d);
    for p in ["/data/broker", "/data/stream"] {
        let a = send(d.port, "GET", p, None, &format!("{g}; desk_index=banknifty"));
        assert!(a.code == 503 && !String::from_utf8_lossy(&a.body).contains("secret"), "{p}: {}", a.code);
    }
}

fn stream(port: u16, cookie: &str) -> TcpStream {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    s.write_all(&request("GET", "/data/stream", None, &[("Cookie", cookie)], false)).unwrap();
    s
}

fn first(s: &mut TcpStream) -> String {
    let mut buf = [0u8; 4096];
    let mut text = String::new();
    while !text.contains("\n\n") {
        let n = s.read(&mut buf).unwrap();
        assert!(n > 0, "ended early: {text}");
        text.push_str(&String::from_utf8_lossy(&buf[..n]));
    }
    text
}

/// Switched off in Settings, a guest's pages and price stream end at once, here and on another index. The owner's go on.
#[test]
fn switching_the_guest_off_ends_what_is_open() {
    let engine = Running::start(FakeDesk::new(), None, ServerOptions { internal_key: Some(KEY.into()), ..ServerOptions::default() });
    let d = desk("off", hosted(engine.port));
    let (mine, g) = both(&d);
    let (mut a, mut b, mut c) = (stream(d.port, &g), stream(d.port, &format!("{g}; desk_index=banknifty")), stream(d.port, &mine));
    for s in [&mut a, &mut b] {
        let t = first(s);
        assert!(t.contains("event: ticks") && t.contains("X-Desk-Guest: 1"), "{t}");
    }
    first(&mut c);
    assert_eq!(send(d.port, "POST", "/auth/logins", Some(&json!({"action": "guest_active", "on": false})), &mine).code, 200);
    let t = Instant::now();
    let mut buf = [0u8; 4096];
    for s in [&mut a, &mut b] {
        while s.read(&mut buf).unwrap() > 0 {}
    }
    println!("both streams ended after {:?}", t.elapsed());
    assert!(t.elapsed() < Duration::from_millis(1500), "{:?}", t.elapsed());
    assert!(c.read(&mut buf).unwrap() > 0);
    assert_eq!((send(d.port, "GET", "/data/broker", None, &g).code, send(d.port, "GET", "/", None, &g).code), (401, 303));
    assert_eq!(send(d.port, "GET", "/data/broker", None, &mine).code, 200);
    // the right password now says why, and asks for no location
    let r = send(d.port, "POST", "/auth/login?user=visitor", Some(&json!({"username": "visitor", "password": GUEST})), "");
    assert_eq!((r.code, r.json(), r.header("Set-Cookie")), (403, json!({"error": "This guest login is switched off."}), None));
}

#[test]
fn only_so_many_streams_for_guests() {
    let d = desk("streams", ServerOptions::default());
    let (mine, g) = both(&d);
    let mut open: Vec<TcpStream> = (0..server::guest::STREAMS).map(|_| stream(d.port, &g)).collect();
    open.iter_mut().for_each(|s| assert!(first(s).contains("200 OK")));
    assert_eq!(send(d.port, "GET", "/data/stream", None, &g).code, 503);
    assert!(first(&mut stream(d.port, &mine)).contains("200 OK"));
}
