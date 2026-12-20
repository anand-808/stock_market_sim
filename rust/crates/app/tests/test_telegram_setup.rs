//! Telegram set up from the desk's Settings: the token checked with Telegram, the chat found from the newest
//! message to the bot, saved owner-only, used at once without a restart, and removed again. Telegram is an
//! in-process fake behind the client's `Transport` (nothing leaves the machine).

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::*;
use misc::notify::{load_telegram, Transport, TransportError};
use serde_json::{json, Value};
use server::Desk;

#[derive(Default)]
struct FakeState {
    sent: Vec<Value>,
    updates: Vec<Value>,
}

#[derive(Clone)]
struct FakeTelegram {
    token: String,
    st: Arc<Mutex<FakeState>>,
}

impl FakeTelegram {
    fn texts(&self) -> Vec<String> {
        self.st.lock().unwrap().sent.iter().map(|m| m["text"].as_str().unwrap_or("").to_string()).collect()
    }
}

impl Transport for FakeTelegram {
    fn post_json(&self, url: &str, body: &[u8], _timeout: f64) -> Result<(u16, Vec<u8>), TransportError> {
        let path = url.strip_prefix("fake://telegram").expect("the fake's base URL");
        let payload: Value = if body.is_empty() { json!({}) } else { serde_json::from_slice(body).unwrap() };
        let mut st = self.st.lock().unwrap();
        let answer = match path.strip_prefix(&format!("/bot{}/", self.token)) {
            None => (401, json!({"ok": false, "error_code": 401, "description": "Unauthorized"})),
            Some("getMe") => (200, json!({"ok": true, "result": {"id": 1, "is_bot": true, "username": "desk_test_bot"}})),
            Some("getUpdates") => {
                let after = payload.get("offset").and_then(Value::as_i64).unwrap_or(0);
                let list: Vec<Value> =
                    st.updates.iter().filter(|u| u["update_id"].as_i64().unwrap_or(0) >= after).cloned().collect();
                (200, json!({"ok": true, "result": list}))
            }
            Some("sendMessage") => {
                st.sent.push(payload);
                (200, json!({"ok": true, "result": {"message_id": st.sent.len()}}))
            }
            Some(_) => (404, json!({"ok": false, "description": "Not Found"})),
        };
        Ok((answer.0, serde_json::to_vec(&answer.1).unwrap()))
    }
}

fn wait_for(f: impl Fn() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

#[test]
fn telegram_is_set_up_used_and_removed_from_settings() {
    let dir = TmpDir::new("tg-setup");
    let token = "123456:TESTtokenForTheDesk".to_string();
    let telegram = FakeTelegram { token: token.clone(), st: Arc::default() };
    let file = dir.join("telegram.json");
    let d = desk(&dir, 5);
    d.set_notify_setup("fake://telegram", Some(file.clone()), Some(Arc::new(telegram.clone())));

    let st = get(&d, "/data/notify");
    assert_eq!(st["configured"], false);
    assert!(st["setup_steps"].as_str().unwrap().contains("BotFather"));

    // a wrong token: Telegram refuses it, nothing is saved
    let (code, err) = call(&d, "POST", "/data/notify", Some(&json!({"action": "setup", "token": "999:WRONG", "wait": 0})));
    assert_eq!(code, 400, "{err}");
    assert!(err["error"].as_str().unwrap().contains("token did not work"), "{err}");
    assert!(!err.to_string().contains("WRONG"), "the token is never echoed: {err}");
    // no message to the bot yet
    let (code, err) = call(&d, "POST", "/data/notify", Some(&json!({"action": "setup", "token": token, "wait": 0})));
    assert_eq!(code, 400);
    assert!(err["error"].as_str().unwrap().contains("send @desk_test_bot any message"), "{err}");
    assert!(!file.exists());
    let (code, _) = call(&d, "POST", "/data/notify", Some(&json!({"action": "setup", "token": "has space", "wait": 0})));
    assert_eq!(code, 400);

    // the trader sends the bot a message: the chat is found, saved, confirmed and used at once
    telegram.st.lock().unwrap().updates.push(json!({"update_id": 7, "message": {"chat": {"id": 4242001, "first_name": "Anand"}}}));
    let st = post(&d, "/data/notify", &json!({"action": "setup", "token": token, "wait": 0}));
    assert_eq!(st["configured"], true, "{st}");
    assert_eq!(st["bot"], "desk_test_bot");
    assert_eq!(st["chat_name"], "Anand");
    assert!(!st.to_string().contains(&token));
    let saved = load_telegram(Some(&file), Some(&Default::default())).unwrap().unwrap();
    assert_eq!(saved.chat_id, "4242001");
    assert_eq!(saved.token, token);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o077, 0, "owner-only file");
    }
    assert!(telegram.texts().iter().any(|t| t.contains("Telegram alerts are on")), "{:?}", telegram.texts());
    let st = post(&d, "/data/notify", &json!({"action": "test"}));
    assert_eq!(st["configured"], true);

    // set up a second time with the chat given: still one message per trade (one listener)
    post(&d, "/data/notify", &json!({"action": "setup", "token": token, "chat_id": "4242001"}));
    let before = telegram.texts().len();
    let (code, _) = call(&d, "POST", "/data/view", Some(&json!({"simulator": {"action": "place", "key": "long_call", "holding": "intraday"}})));
    assert_eq!(code, 200);
    assert!(wait_for(|| telegram.texts().iter().skip(before).any(|t| t.contains("placed</b> · long_call"))), "{:?}", telegram.texts());
    std::thread::sleep(Duration::from_millis(400));
    let placed = telegram.texts().iter().skip(before).filter(|t| t.contains("placed</b> · long_call")).count();
    assert_eq!(placed, 1, "{:?}", telegram.texts());

    // removed: off, and the settings file is gone
    let st = post(&d, "/data/notify", &json!({"action": "remove"}));
    assert_eq!(st["configured"], false);
    assert!(!file.exists());
    let (code, _) = call(&d, "POST", "/data/notify", Some(&json!({"action": "test"})));
    assert_eq!(code, 400);
    d.close();
}
