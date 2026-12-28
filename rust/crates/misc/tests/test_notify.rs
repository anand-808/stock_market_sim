//! Port of tests/test_notify.py: settings outside the project, the bot client against a fake Telegram, the
//! notifier (categories, cooldown, pacing, retries), and journal messages. Nothing talks to the real Telegram:
//! the fake answers in-process through the client's `Transport`, and one test runs the real ureq transport
//! against the same fake served on 127.0.0.1.
//!
//! Not ported here (they need the simulator, the HTTP desk or the CLI, in other crates):
//! test_simulator_listeners_get_every_record_and_never_break_the_journal, test_desk_login_lockout_is_sent,
//! test_desk_notify_routes_and_trade_messages, test_desk_without_telegram_says_how_to_set_it_up,
//! test_setup_and_test_commands.

use misc::notify::*;
use misc::util::{b64url_nopad, random_bytes};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::Arc;

fn made_up_token() -> String {
    let n = u32::from_le_bytes(random_bytes(4).try_into().unwrap()) % 1_000_000_000;
    format!("{n}:TEST{}", b64url_nopad(&random_bytes(16)))
}

#[derive(Default)]
struct FakeState {
    sent: Vec<Value>,
    updates: Vec<Value>,
    offsets: Vec<Value>,
    fail_next: Vec<(u16, Value)>,
}

/// A stand-in for Telegram's bot service: getMe, sendMessage and getUpdates.
#[derive(Clone)]
struct FakeTelegram {
    token: String,
    st: Arc<Mutex<FakeState>>,
}

impl FakeTelegram {
    fn new(token: &str) -> Self {
        FakeTelegram { token: token.into(), st: Arc::new(Mutex::new(FakeState::default())) }
    }

    fn texts(&self) -> Vec<String> {
        self.st.lock().sent.iter().map(|m| m["text"].as_str().unwrap().to_string()).collect()
    }

    fn handle(&self, path: &str, body: &[u8]) -> (u16, Value) {
        let payload: Value = if body.is_empty() { json!({}) } else { serde_json::from_slice(body).unwrap() };
        let prefix = format!("/bot{}/", self.token);
        let Some(method) = path.strip_prefix(&prefix) else {
            return (401, json!({"ok": false, "error_code": 401, "description": "Unauthorized"}));
        };
        let mut st = self.st.lock();
        if !st.fail_next.is_empty() {
            return st.fail_next.remove(0);
        }
        match method {
            "getMe" => (200, json!({"ok": true, "result": {"id": 1, "is_bot": true, "username": "desk_test_bot"}})),
            "sendMessage" => {
                st.sent.push(payload);
                (200, json!({"ok": true, "result": {"message_id": st.sent.len()}}))
            }
            "getUpdates" => {
                st.offsets.push(payload.get("offset").cloned().unwrap_or(Value::Null));
                let off = payload.get("offset").and_then(Value::as_i64).unwrap_or(0);
                let ups: Vec<Value> = st.updates.iter().filter(|u| u["update_id"].as_i64().unwrap() >= off).cloned().collect();
                (200, json!({"ok": true, "result": ups}))
            }
            _ => (404, json!({"ok": false, "description": "Not Found"})),
        }
    }

    /// Serve the fake over HTTP on 127.0.0.1 (for the real transport); returns the base URL.
    fn serve(&self) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let fake = self.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let fake = fake.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_err() {
                        return;
                    }
                    let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let mut len = 0usize;
                    loop {
                        let mut h = String::new();
                        reader.read_line(&mut h).unwrap();
                        if h.trim().is_empty() {
                            break;
                        }
                        if let Some((k, v)) = h.split_once(':') {
                            if k.eq_ignore_ascii_case("content-length") {
                                len = v.trim().parse().unwrap();
                            }
                        }
                    }
                    let mut body = vec![0u8; len];
                    reader.read_exact(&mut body).unwrap();
                    let (status, answer) = fake.handle(&path, &body);
                    let data = serde_json::to_vec(&answer).unwrap();
                    let head = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        data.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&data);
                });
            }
        });
        url
    }
}

impl Transport for FakeTelegram {
    fn post_json(&self, url: &str, body: &[u8], _timeout: f64) -> Result<(u16, Vec<u8>), TransportError> {
        let path = url.strip_prefix("fake://telegram").expect("the fake's base URL");
        let (status, answer) = self.handle(path, body);
        Ok((status, serde_json::to_vec(&answer).unwrap()))
    }
}

/// A transport that never reaches anything (like an unreachable host), optionally slowly.
struct Unreachable(f64);

impl Transport for Unreachable {
    fn post_json(&self, _url: &str, _body: &[u8], _timeout: f64) -> Result<(u16, Vec<u8>), TransportError> {
        std::thread::sleep(std::time::Duration::from_secs_f64(self.0));
        Err(TransportError::Unreachable("[Errno 111] Connection refused".into()))
    }
}

const BASE: &str = "fake://telegram";

fn client(fake: &FakeTelegram, token: &str) -> TelegramClient {
    TelegramClient::with_transport(token, BASE, 10.0, Arc::new(fake.clone())).unwrap()
}

#[derive(Clone, Default)]
struct Clock(Arc<Mutex<(f64, Vec<f64>)>>);

impl Clock {
    fn now(&self) -> f64 {
        self.0.lock().0
    }
    fn add(&self, s: f64) {
        self.0.lock().0 += s;
    }
    fn slept(&self) -> Vec<f64> {
        self.0.lock().1.clone()
    }
    fn clock_fn(&self) -> ClockFn {
        let c = self.clone();
        Arc::new(move || c.now())
    }
    fn sleep_fn(&self) -> SleepFn {
        let c = self.clone();
        Arc::new(move |s| {
            let mut g = c.0.lock();
            g.1.push(s);
            g.0 += s;
        })
    }
}

fn tmpdir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("misc-notify-{name}-{}", b64url_nopad(&random_bytes(6))));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
}

#[test]
fn test_settings_file_and_environment() {
    use std::os::unix::fs::PermissionsExt;
    let token = made_up_token();
    let dir = tmpdir("settings");
    let path = dir.join("cfg").join("telegram.json");
    let none = HashMap::new();
    assert!(load_telegram(Some(&path), Some(&none)).unwrap().is_none());
    save_telegram(&token, "4242", Some(&path), Some(&none), Some(&["trades", "news"])).unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    let cfg = load_telegram(Some(&path), Some(&none)).unwrap().unwrap();
    assert!(cfg.chat_id == "4242" && cfg.categories == set(&["trades", "news"]) && cfg.source == path.display().to_string());
    assert!(!format!("{cfg:?}").contains(&token) && cfg.masked_chat() == "4242");
    save_categories(&["alerts"], Some(&path), Some(&none)).unwrap();
    let again = load_telegram(Some(&path), Some(&none)).unwrap().unwrap();
    assert!(again.categories == set(&["alerts"]) && again.token == token); // the token stays as it was

    let env: HashMap<String, String> =
        [(TOKEN_ENV.to_string(), token.clone()), (CHAT_ENV.to_string(), "-100987654321".to_string())].into();
    let from_env = load_telegram(Some(&dir.join("missing.json")), Some(&env)).unwrap().unwrap();
    assert!(from_env.source == "environment" && from_env.masked_chat() == "…4321" && from_env.categories == default_on());
    let only_token: HashMap<String, String> = [(TOKEN_ENV.to_string(), token.clone())].into();
    assert!(load_telegram(Some(&path), Some(&only_token)).is_err());
    assert!(save_telegram(&token, "1", Some(&path), Some(&none), Some(&["nonsense"])).is_err());
    std::fs::write(&path, "[1, 2]").unwrap();
    assert!(load_telegram(Some(&path), Some(&none)).is_err());
    std::fs::write(&path, json!({"token": token}).to_string()).unwrap();
    assert!(load_telegram(Some(&path), Some(&none)).is_err());
    let d = default_on();
    assert!(!d.contains("sl_moves") && !d.contains("overnight") && d.contains("trades"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn test_settings_file_text_matches_python() {
    let dir = tmpdir("text");
    let path = dir.join("telegram.json");
    save_telegram("123:ABC", "77", Some(&path), Some(&HashMap::new()), Some(&["trades", "alerts"])).unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "{\n  \"token\": \"123:ABC\",\n  \"chat_id\": \"77\",\n  \"categories\": [\n    \"alerts\",\n    \"trades\"\n  ]\n}\n"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn test_client_against_fake_telegram_never_shows_the_token() {
    let token = made_up_token();
    let telegram = FakeTelegram::new(&token);
    let c = client(&telegram, &token);
    assert!(!format!("{c:?}").contains(&token));
    assert_eq!(c.get_me().unwrap()["username"], "desk_test_bot");
    c.send_message("77", &"x".repeat(5000)).unwrap();
    {
        let st = telegram.st.lock();
        assert!(st.sent[0]["chat_id"] == "77" && st.sent[0]["text"].as_str().unwrap().len() == 3500);
        assert_eq!(st.sent[0]["disable_web_page_preview"], true);
    }
    let err = client(&telegram, &format!("{token}x")).get_me().unwrap_err();
    assert!(err.status == Some(401) && !err.to_string().contains(&token));
    telegram.st.lock().fail_next.push((429, json!({"ok": false, "description": "Too Many Requests", "parameters": {"retry_after": 7}})));
    let err = c.send_message("77", "hi").unwrap_err();
    assert!(err.retry_after == Some(7.0) && err.status == Some(429));
    let off = TelegramClient::with_transport(&token, BASE, 2.0, Arc::new(Unreachable(0.0))).unwrap();
    let err = off.get_me().unwrap_err();
    assert!(err.to_string().contains("cannot reach Telegram") && !err.to_string().contains(&token));
}

#[test]
fn test_real_transport_against_a_local_fake() {
    let token = made_up_token();
    let telegram = FakeTelegram::new(&token);
    let url = telegram.serve();
    let c = TelegramClient::new(&token, &url, 10.0).unwrap();
    assert_eq!(c.get_me().unwrap()["username"], "desk_test_bot");
    c.send_message("77", "héllo").unwrap();
    assert_eq!(telegram.texts(), vec!["héllo".to_string()]);
    let err = TelegramClient::new(&format!("{token}x"), &url, 10.0).unwrap().get_me().unwrap_err();
    assert!(err.status == Some(401) && err.to_string() == "Telegram refused getMe: Unauthorized");
    telegram.st.lock().fail_next.push((429, json!({"ok": false, "description": "slow", "parameters": {"retry_after": 3}})));
    let err = c.send_message("77", "hi").unwrap_err();
    assert!(err.retry_after == Some(3.0) && err.status == Some(429));
    let err = TelegramClient::new(&token, "http://127.0.0.1:9", 2.0).unwrap().get_me().unwrap_err();
    assert!(err.to_string().contains("cannot reach Telegram") && !err.to_string().contains(&token), "{err}");
    assert_eq!(err.status, None);
}

#[test]
fn test_find_chat_takes_the_newest_message_and_marks_it_read() {
    let token = made_up_token();
    let telegram = FakeTelegram::new(&token);
    let c = client(&telegram, &token);
    let clock = Clock::default();
    let now = || clock.now();
    assert!(find_chat(&c, 0.0, &now).unwrap().is_none());
    telegram.st.lock().updates = vec![
        json!({"update_id": 10, "message": {"chat": {"id": 111, "first_name": "Old"}}}),
        json!({"update_id": 11, "message": {"chat": {"id": 222, "first_name": "Desk", "last_name": "Owner"}}}),
    ];
    let found = find_chat(&c, 0.0, &now).unwrap().unwrap();
    assert_eq!(found.to_value(), json!({"id": "222", "name": "Desk Owner"}));
    assert_eq!(telegram.st.lock().offsets.last().unwrap(), &json!(12));
}

#[test]
fn test_notifier_categories_cooldown_pacing_and_retries() {
    let token = made_up_token();
    let telegram = FakeTelegram::new(&token);
    let clock = Clock::default();
    let opts = NotifierOptions {
        sync: true,
        cooldown_seconds: 60.0,
        per_minute: 3,
        retries: 2,
        clock: clock.clock_fn(),
        sleep: clock.sleep_fn(),
        ..Default::default()
    };
    let n = Notifier::new(client(&telegram, &token), "55", Some(&["trades", "alerts"]), opts).unwrap();
    assert!(n.notify("trades", "one", None, None).unwrap() && !n.notify("news", "off by category", None, None).unwrap());
    assert!(!n.notify("trades", "one", None, None).unwrap()); // same text inside the cooldown
    clock.add(61.0);
    assert!(n.notify("trades", "one", None, None).unwrap());
    assert!(n.notify("alerts", "two", None, None).unwrap() && n.notify("alerts", "three", None, None).unwrap());
    assert!(clock.slept().is_empty());
    assert!(n.notify("alerts", "four", None, None).unwrap()); // a fourth inside the same minute waits
    assert_eq!(clock.slept().len(), 1);
    assert!((clock.slept()[0] - 60.0).abs() < 1e-9);
    assert!(telegram.texts()[0] == "one\n<i>Option selling desk</i>" && n.sent() == 5);
    assert!(n.notify("nonsense", "x", None, None).is_err());

    telegram.st.lock().fail_next.push((429, json!({"ok": false, "description": "slow down", "parameters": {"retry_after": 3}})));
    assert!(n.notify("trades", "after a retry", None, None).unwrap());
    assert!(clock.slept().contains(&3.5) && telegram.texts().last().unwrap().starts_with("after a retry"));
    telegram.st.lock().fail_next.push((400, json!({"ok": false, "description": "Bad Request: chat not found"})));
    n.notify("trades", "bad chat", None, None).unwrap();
    assert!(n.failed() == 1 && n.status()["last_error"].as_str().unwrap().contains("chat not found"));
    for _ in 0..3 {
        telegram.st.lock().fail_next.push((502, json!({"ok": false, "description": "Bad Gateway"})));
    }
    n.notify("trades", "three gateways", None, None).unwrap();
    assert!(n.failed() == 2 && n.sent() == 6);

    n.set_categories(&[("news".into(), true), ("trades".into(), false)]).unwrap();
    let st = n.status();
    assert!(st["categories"]["news"] == true && st["categories"]["trades"] == false);
    let labels: BTreeSet<String> = st["labels"].as_object().unwrap().keys().cloned().collect();
    assert_eq!(labels, CATEGORIES.iter().map(|(k, _)| k.to_string()).collect::<BTreeSet<_>>());
    assert!(n.set_categories(&[("nonsense".into(), true)]).is_err());
    assert!(!st.to_string().contains(&token));
}

#[test]
fn test_background_notifier_sends_and_drops_when_full() {
    let token = made_up_token();
    let telegram = FakeTelegram::new(&token);
    let opts = NotifierOptions { queue_size: 50, ..Default::default() };
    let n = Notifier::new(client(&telegram, &token), "55", Some(&["trades"]), opts).unwrap();
    for i in 0..5 {
        n.notify("trades", &format!("message {i}"), None, None).unwrap();
    }
    assert!(n.flush(10.0));
    assert_eq!(telegram.texts(), (0..5).map(|i| format!("message {i}\n<i>Option selling desk</i>")).collect::<Vec<_>>());
    n.close(5.0);

    let slow = TelegramClient::with_transport(&token, BASE, 1.0, Arc::new(Unreachable(0.2))).unwrap();
    let opts = NotifierOptions { queue_size: 1, retries: 0, ..Default::default() };
    let blocked = Notifier::new(slow, "55", Some(&["trades"]), opts).unwrap();
    let results: Vec<bool> = (0..4).map(|i| blocked.notify("trades", &format!("m{i}"), None, None).unwrap()).collect();
    assert!(results[0] && !results.iter().all(|&r| r) && blocked.status()["dropped"].as_u64().unwrap() >= 1);
    blocked.close(3.0);
    assert!(blocked.failed() >= 1);
}

#[test]
fn test_journal_records_become_messages() {
    let place = json!({"ts": "2026-12-09T10:00:00+05:30", "trade_id": "R0001", "action": "place",
        "detail": {"strategy": "long_call", "family": "buying", "holding": "intraday",
                   "net_premium": -1234.5, "sl": -600.0, "target": "inf"}});
    let (cat, text, key) = describe(&place).unwrap();
    assert!(cat == "trades" && key.as_deref() == Some("place-R0001"));
    assert_eq!(
        text,
        "📥 <b>Trade R0001 placed</b> · long_call\nbuying · intraday · Nifty 50\nPremium −₹1,234 · SL −₹600 · Target none\n<i>10:00</i>"
    );
    let exit = json!({"ts": "2026-12-09T11:30:00+05:30", "trade_id": "R0001", "action": "exit",
        "detail": {"reason": "time_stop", "gd": 1520.0}});
    assert_eq!(describe(&exit).unwrap().1, "🟢 <b>+₹1,520</b> · Trade R0001 closed\nTime stop\nNifty 50\n<i>11:30</i>");
    let news = json!({"ts": "2026-12-09T11:31:00+05:30", "trade_id": null, "action": "news_alert",
        "detail": {"headline": "Shares slide & <fall>", "topic": "market", "importance": 3,
                   "paused_until": "2026-12-09T13:31:00+05:30", "actions": [{"trade_id": "R0002"}]}});
    let d = describe(&news).unwrap();
    assert_eq!(
        (d.0.as_str(), d.1.as_str()),
        ("news", "📰 <b>New trades paused until 13:31</b>\nShares slide &amp; &lt;fall&gt;\nmarket · importance 3 · 1 trade(s) acted on\n<i>11:31</i>")
    );
    let gen = |payoff: &str, extra: Value| {
        let mut detail = json!({"payoff": payoff});
        for (k, v) in extra.as_object().unwrap() {
            detail[k] = v.clone();
        }
        json!({"ts": "2026-12-09T12:00:00+05:30", "trade_id": null, "action": "generator", "detail": detail})
    };
    let shut = gen("shutdown", json!({"reason": "by hand", "exited": ["R1", "R2"]}));
    assert_eq!(describe(&shut).unwrap().0, "generator");
    assert_eq!(
        describe(&shut).unwrap().1,
        "🛑 <b>Kill switch: trading stopped</b>\n2 open trade(s) exited · by hand\nNo new trades until you resume.\n<i>12:00</i>"
    );
    assert!(describe(&gen("daily_loss_limit", json!({"day_gd": -10500, "limit": 10000, "exited": []})))
        .unwrap()
        .1
        .starts_with("🛑 <b>Daily loss limit hit: −₹10,500</b>\nLimit ₹10,000 · 0 open trade(s) exited"));
    assert!(describe(&gen("proposed", json!({"top": [{"label": "fwd", "score": 0.42}]}))).unwrap().1.contains("Top pick: fwd · score 0.42"));
    assert_eq!(describe(&gen("refused", json!({"reasons": ["cool-off"]}))).unwrap().0, "limits");
    assert!(describe(&gen("placed", json!({}))).is_none() && describe(&gen("skip", json!({}))).is_none());
    let sl = json!({"ts": "2026-12-09T12:05:00+05:30", "trade_id": "R3", "action": "sl",
        "detail": {"old": -800, "new": 0, "reason": "trail"}});
    assert_eq!(describe(&sl), Some(("sl_moves".into(), "✏️ <b>SL moved</b> · Trade R3\n−₹800 → ₹0 · trail\n<i>12:05</i>".into(), None)));
    let refused = json!({"ts": "2026-12-09T12:06:00+05:30", "trade_id": null, "action": "refused",
        "detail": {"strategy": "long_call", "reasons": ["weekly premium cap", "cool-off"]}});
    assert_eq!(describe(&refused).unwrap().1, "🚫 <b>Order refused</b> · long_call\n• weekly premium cap\n• cool-off\n<i>12:06</i>");
    assert!(describe(&json!({"action": "mode", "detail": {}})).is_none());
}

#[test]
fn test_journal_listener_sends_wanted_records() {
    let token = made_up_token();
    let telegram = FakeTelegram::new(&token);
    let opts = NotifierOptions { sync: true, ..Default::default() };
    let n = Arc::new(Notifier::new(client(&telegram, &token), "55", None::<&[&str]>, opts).unwrap());
    let listen = journal_listener(n.clone());
    listen(&json!({"ts": "2026-12-09T12:05:00+05:30", "trade_id": "R3", "action": "sl", "detail": {"old": 1, "new": 2}}));
    listen(&json!({"ts": "2026-12-09T12:06:00+05:30", "trade_id": "R3", "action": "exit", "detail": {"reason": "x", "gd": -5}}));
    assert_eq!(telegram.texts(), vec!["🔴 <b>−₹5</b> · Trade R3 closed\nX\nNifty 50\n<i>12:06 · Option selling desk</i>".to_string()]);
}

#[test]
fn test_bad_formatting_is_sent_as_plain_text_and_long_messages_in_pieces() {
    let token = made_up_token();
    let telegram = FakeTelegram::new(&token);
    let clock = Clock::default();
    let opts = NotifierOptions { sync: true, prefix: String::new(), clock: clock.clock_fn(), sleep: clock.sleep_fn(), ..Default::default() };
    let n = Notifier::new(client(&telegram, &token), "55", Some(&["trades"]), opts).unwrap();
    telegram.st.lock().fail_next.push((400, json!({"ok": false, "description": "Bad Request: can't parse entities: Unsupported start tag"})));
    assert!(n.notify("trades", "🟢 <b>+₹5 &amp; more</b> <x", None, None).unwrap());
    assert_eq!(telegram.texts().last().unwrap(), "🟢 +₹5 & more ");
    assert!(n.sent() == 1 && n.failed() == 0);
    let long: Vec<String> = (0..400).map(|k| format!("line {k:04} with some words")).collect();
    assert!(n.notify("trades", &long.join("\n"), None, None).unwrap());
    let texts = telegram.texts();
    assert!(texts.len() >= 4 && texts[1..].iter().all(|t| t.chars().count() <= misc::notify::MAX_TEXT));
    assert_eq!(texts[1..].join("\n"), long.join("\n"));
    // a network outage longer than a few seconds is ridden out
    for _ in 0..6 {
        telegram.st.lock().fail_next.push((502, json!({"ok": false, "description": "Bad Gateway"})));
    }
    assert!(n.notify("trades", "after an outage", None, None).unwrap());
    assert_eq!(telegram.texts().last().unwrap(), "after an outage");
    assert_eq!(n.failed(), 0);
    assert!(clock.slept().iter().sum::<f64>() >= 31.0);
}

#[test]
fn test_paper_mode_is_kept_in_the_settings_file() {
    let dir = std::env::temp_dir().join(format!("paper-mode-{}", std::process::id()));
    let path = dir.join("telegram.json");
    let env = std::collections::HashMap::new();
    assert!(!misc::notify::paper_each_in(Some(&path), Some(&env))); // no file: the digest
    misc::notify::save_telegram("1:A", "9", Some(&path), Some(&env), None::<&[&str]>).unwrap();
    assert!(!misc::notify::paper_each_in(Some(&path), Some(&env)));
    misc::notify::save_paper_mode("each", Some(&path), Some(&env)).unwrap();
    assert!(misc::notify::paper_each_in(Some(&path), Some(&env)));
    let tg = misc::notify::load_telegram(Some(&path), Some(&env)).unwrap().unwrap();
    assert_eq!(tg.token, "1:A"); // token and chat untouched
    misc::notify::save_categories(&["trades"], Some(&path), Some(&env)).unwrap();
    assert!(misc::notify::paper_each_in(Some(&path), Some(&env))); // kept when categories change
    assert!(misc::notify::save_paper_mode("loud", Some(&path), Some(&env)).is_err());
    misc::notify::save_paper_mode("digest", Some(&path), Some(&env)).unwrap();
    assert!(!misc::notify::paper_each_in(Some(&path), Some(&env)));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn test_repeated_exit_manager_alerts_go_once_an_hour() {
    let token = made_up_token();
    let telegram = FakeTelegram::new(&token);
    let clock = Clock::default();
    let opts = NotifierOptions { sync: true, clock: clock.clock_fn(), sleep: clock.sleep_fn(), ..Default::default() };
    let n = Arc::new(Notifier::new(client(&telegram, &token), "55", Some(&["alerts"]), opts).unwrap());
    let listen = journal_listener(n.clone());
    for m in 0..30 {
        clock.add(60.0);
        listen(&json!({"ts": format!("2026-12-28T10:{m:02}:00+05:30"), "trade_id": "S0003", "action": "alert", "detail": {"reason": "delta drifted"}}));
    }
    assert_eq!(telegram.texts().len(), 1);
    listen(&json!({"ts": "2026-12-28T10:31:00+05:30", "trade_id": "S0003", "action": "alert", "detail": {"reason": "near the stop"}}));
    assert_eq!(telegram.texts().len(), 2); // a new reason is new
    clock.add(3600.0);
    listen(&json!({"ts": "2026-12-28T11:40:00+05:30", "trade_id": "S0003", "action": "alert", "detail": {"reason": "delta drifted"}}));
    assert_eq!(telegram.texts().len(), 3);
}
