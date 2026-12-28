//! The day's tokens fetched by the desk itself, the warnings while one is missing, and server 2's watch over server 1.
//! Both brokers and Telegram are stand-ins in this process.
mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use app::auto_login::Server1Watch;
use app::feed::{DeskFeed, FeedFactory, FeedRequest};
use app::state::{DeskOptions, DeskState, GrowwFactory};
use common::*;
use dcore::{ChainFrame, Dt};
use feeds::feeds::{BrokerError, FeedResult};
use feeds::groww::{GrowwOptions, GrowwTrader};
use misc::notify::{load_telegram, save_telegram, Notifier, NotifierOptions, TelegramClient, Transport, TransportError};
use serde_json::{json, Map, Value};
use server::Desk;

const SECRET: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

/// INDstocks as it works: a token is good until 07:00.
struct TokenFeed {
    token: String,
    until: Option<Dt>,
    clock: TestClock,
}

impl DeskFeed for TokenFeed {
    fn name(&self) -> String {
        "indstocks".into()
    }
    fn fetch_frame(&self, _now: &Dt) -> FeedResult<ChainFrame> {
        Err(BrokerError::Config("offline in tests".into()))
    }
    fn status(&self) -> Value {
        json!({"broker": "indstocks", "token_status": self.token_status()})
    }
    fn token_status(&self) -> Option<String> {
        Some(if self.token.is_empty() { "missing" } else if self.until.is_some_and(|u| self.clock.now() >= u) { "expired" } else { "active" }.into())
    }
    fn is_token_expired(&self) -> Option<bool> {
        Some(self.token_status().as_deref() != Some("active"))
    }
}

#[derive(Clone, Default)]
struct Telegram(Arc<Mutex<Vec<String>>>);

impl Transport for Telegram {
    fn post_json(&self, _url: &str, body: &[u8], _timeout: f64) -> Result<(u16, Vec<u8>), TransportError> {
        let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        self.0.lock().unwrap().push(v["text"].as_str().unwrap_or("").to_string());
        Ok((200, br#"{"ok": true, "result": {"message_id": 1}}"#.to_vec()))
    }
}

type Asked = Arc<Mutex<Vec<(String, Value)>>>;

struct Bench {
    d: Arc<DeskState>,
    clock: TestClock,
    asked: Asked,
    answer: Arc<Mutex<(u16, Value)>>,
    told: Telegram,
    notifier: Arc<Notifier>,
    _dir: TmpDir,
}

impl Bench {
    fn new(stem: &str, start: Dt, live_orders: bool) -> Bench {
        private_files();
        std::env::set_var("OPTIONSELLING_BROKER_STEM", stem);
        let dir = TmpDir::new(stem);
        dcore::calendar::install(&dir.join("shared"));
        let clock = TestClock::new(start);
        let c = clock.clone();
        let feeds: FeedFactory = Arc::new(move |req: &FeedRequest| -> FeedResult<Arc<dyn DeskFeed>> {
            let token = req.credentials.get("token").and_then(Value::as_str).unwrap_or("").to_string();
            let until = feeds::groww::next_daily_expiry(&c.now(), &Default::default()) + chrono::Duration::hours(1);
            Ok(Arc::new(TokenFeed { token, until: Some(until), clock: c.clone() }) as Arc<dyn DeskFeed>)
        });
        let trader: GrowwFactory = Arc::new(|o: GrowwOptions| GrowwTrader::new(o).map(Arc::new));
        let d = desk_with(&dir, 1, DeskOptions { feed_factory: Some(feeds), groww_factory: Some(trader), live_orders, ..clock.options() });
        let told = Telegram::default();
        let path = dir.join("telegram.json");
        let env = HashMap::new();
        save_telegram("1:TESTxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx", "999", Some(&path), Some(&env), None::<&[&str]>).unwrap();
        let tg = load_telegram(Some(&path), Some(&env)).unwrap().unwrap();
        let client = TelegramClient::with_transport(&tg.token, "fake://telegram", 10.0, Arc::new(told.clone())).unwrap();
        let notifier = Arc::new(Notifier::with_categories(client, &tg.chat_id, tg.categories.clone(), NotifierOptions::default()));
        d.set_notifier(Some(notifier.clone()), Some(path));
        Bench { d, clock, asked: Arc::default(), answer: Arc::new(Mutex::new((200, json!({"token": "tok-1", "expires_in": 0})))), told, notifier, _dir: dir }
    }
    fn http(&self) -> impl Fn(&str, &str, &[(String, String)], Option<&[(String, Value)]>, Option<&Value>, f64) -> FeedResult<(u16, Map<String, Value>)> + Send + Sync {
        let (asked, answer) = (self.asked.clone(), self.answer.clone());
        move |_m: &str, url: &str, _h: &[(String, String)], _p: Option<&[(String, Value)]>, b: Option<&Value>, _t: f64| {
            asked.lock().unwrap().push((url.to_string(), b.cloned().unwrap_or(Value::Null)));
            let a = answer.lock().unwrap().clone();
            Ok((a.0, a.1.as_object().cloned().unwrap()))
        }
    }
    /// The desk's beat and its once-a-minute round, each minute until `end`.
    fn until(&self, end: Dt) {
        while self.clock.now() < end {
            self.clock.advance_minutes(1);
            self.d.login_round(&self.http());
            self.d.warn_if_no_token();
        }
    }
    fn asked(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
    fn texts(&self) -> Vec<String> {
        assert!(self.notifier.flush(10.0));
        self.told.0.lock().unwrap().clone()
    }
    fn ind(&self) -> Value {
        get(&self.d, "/data/upkeep/login")["logins"][0].clone()
    }
}

fn login() -> Value {
    json!({"broker": "indstocks", "client_id": "CLIENT77", "mpin": "4821", "totp_secret": SECRET})
}

#[test]
fn the_token_comes_by_itself_every_trading_day() {
    let _s = serial();
    let b = Bench::new("auto_days", at(2026, 12, 21, 6, 30), false);
    // nothing set: the page says so, and nothing is asked
    assert_eq!((b.ind()["set"].as_bool(), b.ind()["token"].as_str()), (Some(false), Some("missing")));
    b.d.login_round(&b.http());
    assert_eq!(b.asked(), 0);

    // refused as it is typed: a secret that is none, a PIN with letters, a field left out
    for (k, v) in [("totp_secret", "123"), ("mpin", "abcd"), ("client_id", "")] {
        let mut q = login();
        q[k] = json!(v);
        assert_eq!(refused(&b.d, "POST", "/data/upkeep/login", Some(&q)).0, 400, "{k}");
    }
    let v = post(&b.d, "/data/upkeep/login", &login());
    assert_eq!(v["logins"][0]["set"], true);
    for hidden in ["CLIENT77", "4821", SECRET] {
        assert!(!v.to_string().contains(hidden), "{v}");
    }

    // Monday: at 07:05, once, with the code of that moment
    b.until(at(2026, 12, 21, 7, 4));
    assert_eq!(b.asked(), 0);
    b.until(at(2026, 12, 21, 9, 30));
    assert_eq!(b.asked(), 1);
    let (url, body) = b.asked.lock().unwrap()[0].clone();
    let code = feeds::auto_token::code(b"12345678901234567890", at(2026, 12, 21, 7, 5).timestamp());
    assert_eq!((url.as_str(), &body), (feeds::auto_token::INDSTOCKS_URL, &json!({"mpin": "4821", "totp": code})));
    assert_eq!((b.ind()["token"].as_str(), b.ind()["state"].as_str()), (Some("active"), Some("ok")));
    assert!(b.texts().is_empty(), "{:?}", b.texts());
    // kept where the other indices and server 2 read it, without the login
    let file = std::fs::read_to_string(dcore::private_files::broker_file("x", "broker").unwrap()).unwrap();
    assert!(file.contains("tok-1") && !file.contains("4821"), "{file}");

    // Tuesday again; not on Christmas Day, nor on the weekend; then Monday
    b.until(at(2026, 12, 22, 9, 0));
    assert_eq!(b.asked(), 2);
    b.until(at(2026, 12, 24, 16, 0));
    assert_eq!(b.asked(), 4);
    b.until(at(2026, 12, 27, 23, 0));
    assert_eq!(b.asked(), 4);
    b.until(at(2026, 12, 28, 7, 5));
    assert_eq!(b.asked(), 5);
    assert!(b.texts().is_empty(), "{:?}", b.texts());

    // removed: back to typing it
    assert_eq!(post(&b.d, "/data/upkeep/login", &json!({"broker": "indstocks", "action": "remove"}))["logins"][0]["set"], false);
    b.until(at(2026, 12, 29, 8, 0));
    assert_eq!(b.asked(), 5);
    b.d.close();
    std::env::remove_var("OPTIONSELLING_BROKER_STEM");
}

#[test]
fn a_refused_login_does_not_lock_the_account() {
    let _s = serial();
    let b = Bench::new("auto_refused", at(2026, 12, 21, 7, 0), false);
    post(&b.d, "/data/upkeep/login", &login());
    // a code that just changed: tried once more, then left
    *b.answer.lock().unwrap() = (400, json!({"message": "Invalid TOTP code."}));
    b.until(at(2026, 12, 21, 8, 29));
    assert_eq!(b.asked(), 2);
    assert_eq!((b.ind()["state"].as_str(), b.ind()["message"].as_str()), (Some("stopped"), Some("Invalid TOTP code.")));
    let t = b.texts();
    assert!(t.len() == 1 && t[0].contains("the automatic login was refused") && t[0].contains("Invalid TOTP code."), "{t:?}");

    // from 08:30 every quarter of an hour until the open, then once an hour, until the token is typed at 09:20
    b.until(at(2026, 12, 21, 9, 19));
    let t = b.texts();
    assert_eq!(t.iter().filter(|t| t.contains("No INDstocks token for today")).count(), 4, "{t:?}");
    b.d.configure_broker_impl(&json!({"broker": "indstocks", "credentials": {"token": "typed"}, "verify": false})).unwrap();
    b.until(at(2026, 12, 21, 11, 0));
    let t = b.texts();
    assert!(t.len() == 6 && t[5].contains("The broker token works"), "{t:?}");
    assert_eq!(b.asked(), 2);

    // a wrong PIN is not tried twice, and not the next day either
    let mut q = login();
    q["mpin"] = json!("1111");
    post(&b.d, "/data/upkeep/login", &q);
    *b.answer.lock().unwrap() = (400, json!({"message": "Invalid PIN."}));
    b.until(at(2026, 12, 23, 8, 0));
    assert_eq!(b.asked(), 3);
    // saved again (the PIN only): it goes on, waiting as long as the broker says
    post(&b.d, "/data/upkeep/login", &json!({"broker": "indstocks", "mpin": "4821"}));
    *b.answer.lock().unwrap() = (400, json!({"message": "Too many failed attempts. Try again later."}));
    b.until(at(2026, 12, 23, 8, 10));
    assert_eq!(b.asked(), 4);
    *b.answer.lock().unwrap() = (200, json!({"token": "tok-2"}));
    b.until(at(2026, 12, 23, 8, 20));
    assert_eq!((b.asked(), b.ind()["token"].as_str()), (5, Some("active")));
    b.d.close();
    std::env::remove_var("OPTIONSELLING_BROKER_STEM");
}

#[test]
fn groww_by_code_and_asked_for_only_with_real_orders_on() {
    let _s = serial();
    let b = Bench::new("auto_groww", at(2026, 12, 21, 7, 0), true);
    *b.answer.lock().unwrap() = (200, json!({"token": "g-1", "tokenRefId": "r", "isActive": true}));
    post(&b.d, "/data/upkeep/login", &json!({"broker": "groww", "api_key": "TOTPKEY", "totp_secret": SECRET}));
    b.until(at(2026, 12, 21, 7, 10));
    assert_eq!(b.asked(), 1);
    assert_eq!(b.asked.lock().unwrap()[0].1["key_type"], "totp");
    assert_eq!(get(&b.d, "/data/upkeep/login")["logins"][1]["token"], "active");
    // INDstocks has none: that one is asked for, Groww's is not
    b.until(at(2026, 12, 21, 8, 35));
    let t = b.texts();
    assert!(t.len() == 1 && t[0].contains("No INDstocks token") && !t[0].contains("every 15 minutes"), "a desk that never had a login is told once: {t:?}");
    b.d.close();
    std::env::remove_var("OPTIONSELLING_BROKER_STEM");
}

#[test]
fn server_2_says_when_server_1_is_gone() {
    let mut w = Server1Watch::default();
    let now = at(2026, 12, 21, 10, 0);
    let t0 = 1_000_000.0;
    let at_s = |s: i64| now + chrono::Duration::seconds(s);
    // never had a sign of life (an older sync script): silent
    assert_eq!(w.round(None, true, t0, &now), None);
    assert_eq!(w.round(Some(t0), true, t0 + 60.0, &at_s(60)), None);
    assert_eq!(w.round(Some(t0), true, t0 + 170.0, &at_s(170)), None);
    let (_, text) = w.round(Some(t0), true, t0 + 200.0, &at_s(200)).expect("told");
    assert!(text.contains("Server 1 is not answering since 10:00"), "{text}");
    assert_eq!(w.round(Some(t0), true, t0 + 260.0, &at_s(260)), None, "once an hour");
    assert!(w.round(Some(t0), true, t0 + 3900.0, &at_s(3900)).is_some());
    let (key, text) = w.round(Some(t0 + 4000.0), true, t0 + 4010.0, &at_s(4010)).expect("back");
    assert!(key == "server1-back" && text.contains("down from 10:00"), "{text}");
    assert_eq!(w.round(Some(t0 + 4060.0), true, t0 + 4070.0, &at_s(4070)), None);
    // the server answers but its desk does not: a restart takes a few minutes, so only after seven
    assert_eq!(w.round(Some(t0 + 5000.0), false, t0 + 5000.0, &at_s(5000)), None);
    assert_eq!(w.round(Some(t0 + 5300.0), false, t0 + 5300.0, &at_s(5300)), None);
    assert!(w.round(Some(t0 + 5430.0), false, t0 + 5430.0, &at_s(5430)).unwrap().1.contains("The desk on server 1 is down"));
    // at night nobody is woken
    let mut w = Server1Watch::default();
    assert_eq!(w.round(Some(t0), true, t0 + 9000.0, &at(2026, 12, 21, 23, 30)), None);
}

#[test]
fn without_a_token_the_reminder_slows_to_hourly_after_the_open() {
    let _s = serial();
    let b = Bench::new("auto_hourly", at(2026, 12, 21, 7, 0), false);
    post(&b.d, "/data/upkeep/login", &login());
    *b.answer.lock().unwrap() = (400, json!({"message": "Invalid TOTP code."}));
    b.until(at(2026, 12, 21, 12, 0));
    let t = b.texts();
    let at_: Vec<String> = t.iter().filter(|t| t.contains("No INDstocks token for today")).map(|t| t.rsplit("<i>").next().unwrap_or("").chars().take(5).collect()).collect();
    assert_eq!(at_, vec!["08:30", "08:45", "09:00", "09:15", "10:15", "11:15"], "{t:?}");
    b.d.close();
}
