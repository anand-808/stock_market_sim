//! The desk parts of tests/test_notify.py: the notify routes and trade messages through the real desk, the
//! desk without Telegram, and the simulator's listeners. Telegram is an in-process fake behind the client's
//! `Transport` (nothing leaves the machine). The login-lockout message and the CLI commands are tested in the
//! server crate and with the binary.

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use common::*;
use misc::notify::{load_telegram, save_telegram, Notifier, NotifierOptions, TelegramClient, Transport, TransportError};
use misc::util::{b64url_nopad, random_bytes};
use serde_json::{json, Value};
use server::Desk;

#[derive(Default)]
struct FakeState {
    sent: Vec<Value>,
    fail_next: Vec<(u16, Value)>,
}

/// Telegram's bot service, in-process: getMe and sendMessage.
#[derive(Clone)]
struct FakeTelegram {
    token: String,
    st: Arc<Mutex<FakeState>>,
}

impl FakeTelegram {
    fn texts(&self) -> Vec<String> {
        self.st.lock().unwrap().sent.iter().map(|m| m["text"].as_str().unwrap().to_string()).collect()
    }
}

impl Transport for FakeTelegram {
    fn post_json(&self, url: &str, body: &[u8], _timeout: f64) -> Result<(u16, Vec<u8>), TransportError> {
        let path = url.strip_prefix("fake://telegram").expect("the fake's base URL");
        let payload: Value = if body.is_empty() { json!({}) } else { serde_json::from_slice(body).unwrap() };
        let mut st = self.st.lock().unwrap();
        let answer = match path.strip_prefix(&format!("/bot{}/", self.token)) {
            None => (401, json!({"ok": false, "error_code": 401, "description": "Unauthorized"})),
            Some(_) if !st.fail_next.is_empty() => st.fail_next.remove(0),
            Some("getMe") => (200, json!({"ok": true, "result": {"id": 1, "is_bot": true, "username": "desk_test_bot"}})),
            Some("sendMessage") => {
                st.sent.push(payload);
                (200, json!({"ok": true, "result": {"message_id": st.sent.len()}}))
            }
            Some(_) => (404, json!({"ok": false, "description": "Not Found"})),
        };
        Ok((answer.0, serde_json::to_vec(&answer.1).unwrap()))
    }
}

fn made_up_token() -> String {
    let n = u32::from_le_bytes(random_bytes(4).try_into().unwrap()) % 1_000_000_000;
    format!("{n}:TEST{}", b64url_nopad(&random_bytes(16)))
}

#[test]
fn desk_notify_routes_and_trade_messages() {
    let dir = TmpDir::new("notify-routes");
    let token = made_up_token();
    let telegram = FakeTelegram { token: token.clone(), st: Arc::default() };
    let path = dir.join("telegram.json");
    let env = HashMap::new();
    save_telegram(&token, "999001", Some(&path), Some(&env), None::<&[&str]>).unwrap();
    let tg = load_telegram(Some(&path), Some(&env)).unwrap().unwrap();
    let client = TelegramClient::with_transport(&tg.token, "fake://telegram", 10.0, Arc::new(telegram.clone())).unwrap();
    let notifier = Arc::new(Notifier::with_categories(client, &tg.chat_id, tg.categories.clone(), NotifierOptions::default()));
    let d = desk(&dir, 5);
    d.set_notifier(Some(notifier.clone()), Some(path.clone()));

    let st = get(&d, "/data/notify");
    assert!(st["configured"] == true && st["chat"] == "…9001" && st["categories"]["trades"] == true, "{st}");
    assert!(!st.to_string().contains(&token));

    let (status, _) = call(&d, "POST", "/data/view", Some(&json!({"simulator": {"action": "place", "key": "long_call", "holding": "intraday"}})));
    assert!(status == 200 && notifier.flush(10.0));
    assert!(telegram.texts().iter().any(|t| t.contains(" placed: long_call (buying, intraday)")), "{:?}", telegram.texts());

    let (status, _) = call(&d, "POST", "/data/notify", Some(&json!({"action": "test"})));
    assert!(status == 200 && telegram.texts().last().unwrap().ends_with("test message from the desk. Notifications are working."));

    let (status, st) = call(&d, "POST", "/data/notify", Some(&json!({"action": "categories", "categories": {"trades": false, "overnight": true}})));
    assert!(status == 200 && st["categories"]["trades"] == false && st["categories"]["overnight"] == true, "{st}");
    let saved = load_telegram(Some(&path), Some(&env)).unwrap().unwrap();
    assert!(!saved.categories.contains("trades") && saved.categories.contains("overnight") && saved.token == token);

    assert_eq!(call(&d, "POST", "/data/notify", Some(&json!({"action": "nonsense"}))).0, 400);
    telegram.st.lock().unwrap().fail_next.push((400, json!({"ok": false, "description": "Bad Request: chat not found"})));
    let (status, err) = call(&d, "POST", "/data/notify", Some(&json!({"action": "test"})));
    assert!(status == 400 && s(&err["error"]).contains("chat not found") && !s(&err["error"]).contains(&token), "{err}");
    d.close();
}

#[test]
fn desk_without_telegram_says_how_to_set_it_up() {
    let dir = TmpDir::new("notify-none");
    let d = desk(&dir, 5);
    let st = get(&d, "/data/notify");
    assert!(st["configured"] == false && s(&st["setup"]).contains("telegram-setup"), "{st}");
    let (status, err) = call(&d, "POST", "/data/notify", Some(&json!({"action": "test"})));
    assert!(status == 400 && s(&err["error"]).contains("not set up"), "{err}");
    d.close();
}

#[test]
fn simulator_listeners_get_every_record_and_never_break_the_journal() {
    let mut sim = sim::simulator::Simulator::new(&dcore::Settings::default(), Default::default()).unwrap();
    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    sim.listeners.push(Box::new(|_: &Value| Err("ZeroDivisionError: division by zero".to_string())));
    let s2 = seen.clone();
    sim.listeners.push(Box::new(move |r: &Value| {
        s2.lock().unwrap().push(r.clone());
        Ok(())
    }));
    let record = sim.note("news_alert", None, None, json!({"headline": "x"}).as_object().unwrap().clone()).unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![record.clone()]);
    assert_eq!(sim.actions, vec![record]);
}
