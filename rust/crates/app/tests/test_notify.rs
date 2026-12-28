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
    assert!(telegram.texts().iter().any(|t| t.contains("placed</b> · long_call") && t.contains("buying · intraday")), "{:?}", telegram.texts());

    let (status, _) = call(&d, "POST", "/data/notify", Some(&json!({"action": "test"})));
    assert!(status == 200 && telegram.texts().last().unwrap().contains("Test message: alerts are working"));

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

/// The day's breakouts through the desk's own beat: every trading day has its one message, whatever is missing.
#[test]
fn every_trading_day_gets_one_breakout_message() {
    let dir = TmpDir::new("notify-breakouts");
    let telegram = FakeTelegram { token: made_up_token(), st: Arc::default() };
    let path = dir.join("telegram.json");
    save_telegram(&telegram.token, "999001", Some(&path), Some(&HashMap::new()), Some(&["opening"])).unwrap();
    let clock = TestClock::new(at(2026, 12, 29, 8, 40));
    let start = || {
        let tg = load_telegram(Some(&path), Some(&HashMap::new())).unwrap().unwrap();
        let client = TelegramClient::with_transport(&tg.token, "fake://telegram", 10.0, Arc::new(telegram.clone())).unwrap();
        let n = Arc::new(Notifier::with_categories(client, &tg.chat_id, tg.categories.clone(), NotifierOptions::default()));
        let d = desk_with(&dir, 5, server_options(&clock));
        d.set_notifier(Some(n.clone()), Some(path.clone()));
        (d, n)
    };
    fn server_options(clock: &TestClock) -> app::state::DeskOptions {
        app::state::DeskOptions { skip_broker_restore: true, ..clock.options() }
    }
    let texts = || telegram.texts().into_iter().filter(|t| t.contains("Breakout")).collect::<Vec<_>>();
    let beat = |d: &Arc<app::state::DeskState>, n: &Notifier, day: u32, h: u32, m: u32| {
        clock.set(at(2026, 12, day, h, m));
        d.background_tick_at(None).unwrap();
        // the message is made on a thread of its own
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert!(n.flush(10.0));
    };
    let folder = recorder::db::folder(&dir.join("desk.db").to_string_lossy());
    let movers = recorder::movers::open(&folder).unwrap();
    let round = |day: &str, read_at: &str| {
        movers.execute("INSERT OR REPLACE INTO days (day, first_at, read_at, rounds, stocks) VALUES (?1, ?1 || 'T09:16:30+05:30', ?2, 26, 1161)", [day, read_at]).unwrap();
    };
    let (d, n) = start();
    // Tuesday: nothing to do before the open, so nothing is said at 8:45
    beat(&d, &n, 29, 8, 45);
    assert!(texts().is_empty(), "{:?}", texts());
    // 10:20 with prices of 10:19: the day's stocks
    round("2026-12-29", "2026-12-29T10:19:02+05:30");
    movers.execute("INSERT INTO moves (day, symbol, name, fno, usual, prev, open, at, price, high, last, value) VALUES ('2026-12-29', 'YESBANK', 'YES BANK', 1, 1e9, 19.69, 19.8, '09:29', 20.56, 21.3, 21.25, 2e9)", []).unwrap();
    beat(&d, &n, 29, 10, 20);
    assert_eq!(texts().len(), 1, "{:?}", telegram.texts());
    assert!(texts()[0].contains("1 stock is up 4% or more at 10:19 AM") && texts()[0].contains("<b>YESBANK</b> +7.9% at 21.25, at its high") && texts()[0].contains("No plan was made last evening"), "{}", texts()[0]);
    // once a day, also after a restart
    beat(&d, &n, 29, 10, 21);
    d.close();
    let (d, n) = start();
    beat(&d, &n, 29, 10, 45);
    assert_eq!(texts().len(), 1);
    // Wednesday: a list with no stock on it says so
    round("2026-12-30", "2026-12-30T10:19:02+05:30");
    beat(&d, &n, 30, 10, 20);
    assert!(texts().len() == 2 && texts()[1].contains("No breakout stocks. At 10:19 AM no stock is up 4% or more."), "{:?}", texts());
    // Thursday: no list at all. It is tried until 10:40, then the message says that there is none
    beat(&d, &n, 31, 10, 20);
    beat(&d, &n, 31, 10, 39);
    assert_eq!(texts().len(), 2);
    beat(&d, &n, 31, 10, 40);
    assert!(texts().len() == 3 && texts()[2].contains("No list at 10:40 AM"), "{:?}", texts());
    d.close();
    // a day off has no message
    let (d, n) = start();
    clock.set(at(2027, 1, 2, 10, 45));
    d.background_tick_at(None).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(400));
    assert!(n.flush(10.0));
    assert_eq!(texts().len(), 3);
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
