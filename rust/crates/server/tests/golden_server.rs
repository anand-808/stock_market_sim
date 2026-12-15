//! Replays rust/golden/data/server.json (made by python/golden/gen_server.py from Python's webui.make_handler
//! and handle_request against a stub desk) over real sockets against the Rust server with the same fake
//! desk, and checks every status line, header (but Date and Server) and body; then the standard-library
//! pieces the layer relies on.
mod common;

use common::{exchange, find, gunzip, FakeDesk, Running};
use misc::desk_login::{hash_password, DeskLogin, LockoutRules, LoginSL};
use serde_json::{json, Value};
use server::pystd::{date_fromisoformat, datetime_fromisoformat, py_int, urlparse, Query};
use server::{pyjson_io, ServerOptions};
use sha2::{Digest, Sha256};

fn golden() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../golden/data/server.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("run python/golden/gen_server.py first")).unwrap()
}

fn latin1(b: &[u8]) -> String {
    b.iter().map(|&c| c as char).collect()
}

fn unlatin1(s: &str) -> Vec<u8> {
    s.chars().map(|c| c as u32 as u8).collect()
}

fn summarize(body: &[u8]) -> Value {
    if body.len() > 4096 {
        json!({"len": body.len(), "sha256": format!("{:x}", Sha256::digest(body))})
    } else {
        json!({"text": latin1(body)})
    }
}

/// The page's own files (index.html, app.js, ...) are the desk's now, not Python's: the answer for one of them
/// is the file as it is in ui_static, whatever it was when the Python answers were recorded. The rest of the
/// recorded answer (status, headers, their order) still has to match.
fn with_current_ui_file(want: &Value, first_line: &str) -> Value {
    let mut parts = first_line.split(' ');
    let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    if method != "GET" || want["code"] != 200 || want["gzip"] == true {
        return want.clone();
    }
    // the file the desk serves at this path (so /login is login.html and /algo-report algo_report.html)
    let name = match server::assets::static_name(path.split('?').next().unwrap_or("")) {
        Some(n) => n.to_string(),
        None => return want.clone(),
    };
    if name.is_empty() || name.contains('/') || name.contains("..") {
        return want.clone();
    }
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui_static").join(&name);
    let Ok(bytes) = std::fs::read(&file) else { return want.clone() };
    let mut out = want.clone();
    out["body"] = summarize(&bytes);
    if let Some(Value::Array(hs)) = out.get_mut("headers") {
        for h in hs.iter_mut() {
            if h[0] == "Content-Length" {
                h[1] = json!(bytes.len().to_string());
            }
        }
    }
    out
}

/// gen_server.py's parse_response.
fn parse_response(data: &[u8]) -> Value {
    if !data.starts_with(b"HTTP/") {
        return json!({"bare": true, "body": summarize(data)});
    }
    let i = find(data, b"\r\n\r\n").unwrap_or(data.len());
    let head = latin1(&data[..i]);
    let mut body = data.get(i + 4..).unwrap_or(&[]).to_vec();
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap().splitn(3, ' ');
    first.next();
    let code: i64 = first.next().unwrap().parse().unwrap();
    let reason = first.next().unwrap_or("").to_string();
    let mut headers = Vec::new();
    let mut gz = false;
    for line in lines {
        let (name, value) = line.split_once(": ").unwrap_or((line, ""));
        if name == "Date" || name == "Server" {
            continue;
        }
        let mut value = value.to_string();
        if name == "Set-Cookie" && value.starts_with("desk_session=") && !value.starts_with("desk_session=;") {
            value = format!("desk_session=<token>;{}", value.split_once(';').unwrap().1);
        }
        if name == "Content-Encoding" && value == "gzip" {
            gz = true;
        }
        headers.push((name.to_string(), value));
    }
    if gz {
        body = gunzip(&body);
        for h in headers.iter_mut() {
            if h.0 == "Content-Length" {
                h.1 = "<gz>".into();
            }
        }
    }
    let headers: Vec<Value> = headers.into_iter().map(|(n, v)| json!([n, v])).collect();
    json!({"code": code, "reason": reason, "headers": headers, "gzip": gz, "body": summarize(&body)})
}

fn python_compatible() -> ServerOptions {
    ServerOptions { static_caching: false, ..ServerOptions::default() }
}

fn run_scenario(sc: &Value) -> usize {
    let login = sc["login"].as_bool().unwrap();
    let sl = login.then(|| {
        let salt: Vec<u8> = (0u8..16).collect();
        let hash = hash_password("golden-pass-123", 1000, Some(&salt)).unwrap();
        let rules = LockoutRules { max_failures: 2, lockout_seconds: 30.0, ..LockoutRules::default() };
        LoginSL::with_clock(DeskLogin::new("desk_user", &hash, "golden"), rules, Box::new(|| 1000.0))
    });
    let run = Running::start(FakeDesk::new(), sl, python_compatible());
    let mut cookie = String::new();
    let mut failures = Vec::new();
    let exchanges = sc["exchanges"].as_array().unwrap();
    for (n, ex) in exchanges.iter().enumerate() {
        // the recorded request already has the Python run's cookie in it: put ours in its place
        let recorded = ex["request"].as_str().unwrap();
        let mut raw = unlatin1(recorded);
        if let Some(i) = find(&raw, b"desk_session=") {
            let end = raw[i..].iter().position(|&c| c == b';' || c == b'\r').map(|p| i + p).unwrap();
            if !cookie.is_empty() && &raw[i..end] != b"desk_session=forged.token" {
                raw.splice(i..end, cookie.bytes());
            }
        }
        let first_line = &raw[..find(&raw, b"\r\n").unwrap_or(raw.len())];
        let sse = find(first_line, b" /data/stream").is_some();
        let data = exchange(run.port, &raw, sse);
        if let Some(i) = find(&data, b"Set-Cookie: desk_session=") {
            let rest = &data[i + 12..];
            let tok = &rest[..rest.iter().position(|&c| c == b';').unwrap()];
            if tok != b"desk_session=" {
                cookie = latin1(tok);
            }
        }
        let got = parse_response(&data);
        let want = with_current_ui_file(&ex["response"], &latin1(first_line));
        if got != want {
            failures.push(format!(
                "#{n} {}\n   want {}\n   got  {}",
                recorded.lines().next().unwrap_or(""),
                want,
                got
            ));
        }
    }
    assert!(failures.is_empty(), "{} of {} answers differ:\n{}", failures.len(), exchanges.len(), failures.join("\n"));
    exchanges.len()
}

#[test]
fn golden_http_answers_match_python() {
    let g = golden();
    let mut total = 0;
    for sc in g["scenarios"].as_array().unwrap() {
        total += run_scenario(sc);
    }
    assert!(total > 170, "only {total} exchanges");
}

fn outcome<T>(r: Result<T, String>, ok: impl Fn(T) -> Value) -> Value {
    match r {
        Ok(v) => json!({"ok": ok(v)}),
        Err(e) => json!({"error": format!("ValueError: {e}")}),
    }
}

#[test]
fn golden_stdlib_pieces_match_python() {
    let g = golden();
    let mut failures = Vec::new();
    let mut check = |section: &str, case: &Value, want: &Value, got: Value| {
        if &got != want {
            failures.push(format!("{section} {case}: want {want}, got {got}"));
        }
    };
    for c in g["int"].as_array().unwrap() {
        let text = c[0].as_str().unwrap();
        if text == "99999999999999999999999" {
            continue; // beyond i64: Rust saturates (a documented deviation)
        }
        check("int", &c[0], &c[1], outcome(py_int(text), |v| json!(v)));
    }
    for c in g["date"].as_array().unwrap() {
        let got = outcome(date_fromisoformat(c[0].as_str().unwrap()), |d| json!(d.format("%Y-%m-%d").to_string()));
        check("date", &c[0], &c[1], got);
    }
    let cfg = dcore::config::default_settings();
    for c in g["datetime"].as_array().unwrap() {
        let got = outcome(datetime_fromisoformat(c[0].as_str().unwrap()), |d| {
            json!([d.isoformat(), dcore::clock::dt_iso(&d.localize(cfg))])
        });
        check("datetime", &c[0], &c[1], got);
    }
    for c in g["url"].as_array().unwrap() {
        let got = outcome(urlparse(c[0].as_str().unwrap()), |u| {
            json!([u.scheme, u.netloc, u.path, u.params, u.query, u.fragment])
        });
        check("url", &c[0], &c[1], got);
    }
    for c in g["qs"].as_array().unwrap() {
        check("qs", &c[0], &c[1], Query::parse(c[0].as_str().unwrap()).to_json());
    }
    for c in g["json"].as_array().unwrap() {
        let got = match pyjson_io::loads_str(c[0].as_str().unwrap()) {
            Ok(v) => json!({"ok": String::from_utf8(pyjson_io::dumps(&v)).unwrap()}),
            Err(e) => json!({"error": format!("{}: {}", e.kind, e.message)}),
        };
        check("json", &c[0], &c[1], got);
    }
    let floats = &g["floats"];
    let dumped = String::from_utf8(pyjson_io::dumps(&floats["values"])).unwrap();
    check("floats", &json!("dumps"), &floats["dumps"], json!(dumped));
    assert!(failures.is_empty(), "{} differ:\n{}", failures.len(), failures.join("\n"));
}

/// `handle_request` called directly (offline phone build and `session_works`): status and encoded payload.
#[test]
fn golden_handle_request_direct_calls_match_python() {
    let g = golden();
    let calls = g["direct"].as_array().unwrap();
    let mut failures = Vec::new();
    let desks = [FakeDesk::new(), FakeDesk::new()];
    for c in calls {
        let offline = c["offline"].as_bool().unwrap();
        let path = c["path"].as_str().unwrap();
        let body: Vec<u8> = match c["body"].as_str() {
            Some(b) => unlatin1(b),
            None => match path {
                "/data/view" => vec![b'x'; c["body_len"].as_u64().unwrap() as usize],
                _ => {
                    let mut b = vec![b'{'];
                    b.resize(c["body_len"].as_u64().unwrap() as usize - 1, b' ');
                    b.push(b'}');
                    b
                }
            },
        };
        assert_eq!(body.len() as u64, c["body_len"].as_u64().unwrap());
        let desk = &desks[usize::from(offline)];
        let (status, payload) = server::handle_request(desk, c["method"].as_str().unwrap(), path, &body, offline);
        let text = match &payload {
            server::Payload::Json(v) => String::from_utf8(pyjson_io::dumps(v)).unwrap(),
            server::Payload::NonFinite(x) => format!("ValueError: {}", server::webui::nonfinite_text(*x)),
        };
        let got = json!({"status": status, "payload": text});
        let want = json!({"status": c["status"], "payload": c["payload"]});
        if got != want {
            failures.push(format!("{offline} {} {path}: want {want}, got {got}", c["method"]));
        }
    }
    assert!(calls.len() >= 50);
    assert!(failures.is_empty(), "{} differ:\n{}", failures.len(), failures.join("\n"));
}
