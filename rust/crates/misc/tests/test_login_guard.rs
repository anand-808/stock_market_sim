//! The guarded login: the history, the location, blocks by address, authenticator codes, the way back in.

use misc::desk_login::{hash_password, DeskLogin};
use misc::login_guard::*;
use misc::totp;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const PASS: &str = "t-correct-horse-9"; // made up for the tests
const T0: f64 = 1_798_276_500.0; // 26 Dec 2026, 2:45 PM in India
const IPHONE: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.1 Mobile/15E148 Safari/604.1";
const LAPTOP: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36";
const BENGALURU: Place = Place::Fix { lat: 12.9716, lon: 77.5946, accuracy: 18.4 };
const MUMBAI: Place = Place::Fix { lat: 19.076, lon: 72.8777, accuracy: 900.0 };

struct Rig {
    g: LoginGuard,
    login: DeskLogin,
    now: Arc<Mutex<f64>>,
    told: Arc<Mutex<Vec<String>>>,
    db: String,
    codes: PathBuf,
}

fn rig() -> Rig {
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("login-guard-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("desk.db");
    std::fs::write(&db, "").unwrap();
    open(db.display().to_string(), dir.join("codes.json"), Arc::new(Mutex::new(T0)))
}

fn open(db: String, codes: PathBuf, now: Arc<Mutex<f64>>) -> Rig {
    let clock = now.clone();
    let g = LoginGuard::with_clock(&db, Some(codes.clone()), Box::new(move || *clock.lock().unwrap()));
    let told = Arc::new(Mutex::new(vec![]));
    let t = told.clone();
    g.on_alert(Box::new(move |m| t.lock().unwrap().push(m.to_string())));
    Rig { g, login: DeskLogin::new("anand", &hash_password(PASS, 1000, None).unwrap(), ""), now, told, db, codes }
}

fn from<'a>(ip: &str, ua: &'a str) -> Attempt<'a> {
    Attempt { username: "anand", password: PASS, code: "", remember: true, ip: Some(ip.parse().unwrap()), user_agent: ua, device_token: None, place: BENGALURU,
        screen: Some("393x852"), time_zone: Some("Asia/Kolkata"), touch: true }
}

impl Rig {
    fn go(&self, a: &Attempt) -> Answer {
        self.g.login(&self.login, 12.0, a)
    }
    fn enter(&self, a: &Attempt) -> (String, String) {
        match self.go(a) {
            Answer::In { token, device_token } => (token, device_token),
            other => panic!("not let in: {other:?}"),
        }
    }
    fn wait(&self, s: f64) {
        *self.now.lock().unwrap() += s;
    }
    fn events(&self) -> Vec<Value> {
        self.g.view(&self.login, None, None, None, 200)["events"].as_array().unwrap().clone()
    }
    fn told(&self) -> Vec<String> {
        std::mem::take(&mut *self.told.lock().unwrap())
    }
    fn ask(&self, token: &str, body: Value) -> Result<Value, String> {
        self.g.action(&self.login, Some(token), &body)
    }
    fn code(&self, secret: &str) -> String {
        totp::code_at(&totp::from_base32(secret).unwrap(), *self.now.lock().unwrap() as i64 / totp::STEP)
    }
    /// The codes set up and switched on from this session; the secret and the backup codes.
    fn codes_on(&self, token: &str) -> (String, Vec<String>) {
        let secret = self.ask(token, json!({"action": "codes_setup", "password": PASS})).unwrap()["secret"].as_str().unwrap().to_string();
        let backup = self.ask(token, json!({"action": "codes_confirm", "code": self.code(&secret)})).unwrap();
        self.wait(30.0);
        self.ask(token, json!({"action": "codes_on", "code": self.code(&secret)})).unwrap();
        self.wait(30.0);
        (secret, backup["backup"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect())
    }
}

#[test]
fn a_login_is_saved_and_told_with_everything() {
    let r = rig();
    let (token, device) = r.enter(&from("49.37.10.20", IPHONE));
    assert!(token.starts_with("anand.") && r.g.valid(Some(&token), None));
    let e = &r.events()[0];
    for (k, v) in [("result", json!("in")), ("ip", json!("49.37.10.20")), ("lat", json!(12.9716)), ("lon", json!(77.5946)), ("accuracy", json!(18.0)),
        ("device", json!("iPhone")), ("browser", json!("Safari 26")), ("screen", json!("393x852")), ("time_zone", json!("Asia/Kolkata")), ("new_device", json!(true)), ("at", json!(T0 as i64))] {
        assert_eq!(e[k], v, "{k}");
    }
    let told = r.told();
    assert_eq!(told, vec!["🆕 <b>Login to your desk from a new device</b>\niPhone, Safari 26\nIP 49.37.10.20\nLocation within 18 m\nhttps://www.google.com/maps?q=12.97160,77.59460\nNot you? Settings &gt; Desk logins &gt; Log out all devices, then change the password.\n<i>26 Dec, 2:45 PM</i>"]);
    // the same phone again, elsewhere: known now, and how far it moved
    r.wait(3600.0);
    let (_, _) = r.enter(&Attempt { device_token: Some(&device), place: MUMBAI, ..from("2409:4042::7", IPHONE) });
    let e = &r.events()[0];
    assert!(e.get("new_device").is_none() && (840.0..850.0).contains(&e["km"].as_f64().unwrap()), "{e}");
    assert!(r.told()[0].contains("<b>Login to your desk</b>") && r.events().len() == 2);
    // nothing secret in any file
    let dir = std::path::Path::new(&r.db).parent().unwrap();
    for f in std::fs::read_dir(dir).unwrap() {
        let f = f.unwrap();
        let text = std::fs::read_to_string(f.path()).unwrap();
        assert!(!text.contains(PASS) && !text.contains(&device) && !text.contains(&token), "{:?}", f.path());
        #[cfg(unix)]
        if f.file_name() != "desk.db" {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(f.metadata().unwrap().permissions().mode() & 0o777, 0o600, "{:?}", f.path());
        }
    }
}

#[test]
fn the_history_and_known_devices_outlast_a_restart_and_logins_do_not() {
    let r = rig();
    let (token, device) = r.enter(&from("49.37.10.20", IPHONE));
    r.go(&Attempt { password: "nope", ..from("8.8.8.8", LAPTOP) });
    // a crash in the middle of a line
    use std::io::Write;
    std::fs::OpenOptions::new().append(true).open(r.db.replace(".db", ".logins.jsonl")).unwrap().write_all(b"{\"id\": 3, \"at\"").unwrap();
    let r2 = open(r.db.clone(), r.codes.clone(), r.now.clone());
    assert!(!r2.g.valid(Some(&token), None));
    assert_eq!(r2.events().iter().map(|e| e["result"].as_str().unwrap()).collect::<Vec<_>>(), ["wrong_password", "in"]);
    r2.enter(&Attempt { device_token: Some(&device), ..from("49.37.10.20", IPHONE) });
    assert!(r2.events()[0].get("new_device").is_none());
    assert_eq!(r2.events()[0]["id"], json!(3));
    // the line after the broken one is whole
    assert_eq!(open(r.db.clone(), r.codes.clone(), r.now.clone()).events().len(), 3);
}

#[test]
fn no_location_no_login() {
    let r = rig();
    // the page's first request: nothing is checked, counted or told, right or wrong
    for p in [PASS, "nope"] {
        assert_eq!(r.go(&Attempt { place: Place::NotSent, password: p, ..from("1.2.3.4", IPHONE) }), Answer::NeedLocation);
    }
    assert!(r.events().is_empty() && r.told().is_empty());
    let refused = Attempt { place: Place::Missing("not allowed"), ..from("1.2.3.4", IPHONE) };
    assert_eq!(r.go(&refused), Answer::NoLocation);
    assert_eq!((r.events()[0]["result"].clone(), r.events()[0]["no_location"].clone()), (json!("no_location"), json!("not allowed")));
    assert!(r.told()[0].contains("Right password, but no location"));
    assert_eq!(r.go(&Attempt { password: "nope", ..refused.clone() }), Answer::Wrong { left: 4 });
    // the way back in: once, with the password alone
    write_pass(&r.db, 15, false, T0).unwrap();
    assert_eq!(r.go(&Attempt { password: "nope", ..refused.clone() }), Answer::Wrong { left: 3 });
    r.told();
    r.enter(&Attempt { place: Place::NotSent, ..refused.clone() });
    assert!(r.told()[0].contains("one-time pass") && r.events()[0]["pass"] == json!(true));
    assert_eq!(r.go(&refused), Answer::NoLocation);
    write_pass(&r.db, 15, false, T0).unwrap();
    r.wait(901.0);
    assert_eq!(r.go(&refused), Answer::NoLocation);
}

#[test]
fn wrong_passwords_block_their_address_and_nobody_else() {
    let r = rig();
    let (_, device) = r.enter(&from("49.37.10.20", IPHONE));
    r.told();
    let wrong = |ip: &str| r.go(&Attempt { password: "nope", ..from(ip, LAPTOP) });
    for left in [4, 3, 2, 1] {
        assert_eq!(wrong("5.5.5.5"), Answer::Wrong { left });
    }
    assert_eq!(wrong("5.5.5.5"), Answer::Blocked { wait: 60.0 });
    assert_eq!(r.told().len(), 5);
    // blocked: even the right password, before anything is checked
    assert_eq!(r.go(&from("5.5.5.5", LAPTOP)), Answer::Blocked { wait: 60.0 });
    assert_eq!(r.g.status(None, None, Some("5.5.5.5".parse().unwrap()))["locked"], json!(true));
    let v = r.g.view(&r.login, None, None, None, 5);
    assert_eq!((v["blocked"][0]["from"].clone(), v["blocked"][0]["refused"].clone()), (json!("5.5.5.5, Windows computer"), json!(1)));
    // anyone else goes in, and so does his own phone from the blocked address
    r.enter(&from("6.6.6.6", LAPTOP));
    assert_eq!(r.g.status(None, Some(&device), Some("5.5.5.5".parse().unwrap()))["locked"], json!(false));
    r.enter(&Attempt { device_token: Some(&device), ..from("5.5.5.5", IPHONE) });
    // twice as long each time
    r.wait(60.0);
    for _ in 0..4 {
        wrong("5.5.5.5");
    }
    assert_eq!(wrong("5.5.5.5"), Answer::Blocked { wait: 120.0 });
    // from Settings
    let id = r.g.view(&r.login, None, None, None, 5)["blocked"][0]["id"].clone();
    r.g.action(&r.login, None, &json!({"action": "unblock", "id": id})).unwrap();
    r.enter(&from("5.5.5.5", LAPTOP));
}

#[test]
fn an_ipv6_home_is_one_address() {
    let r = rig();
    for i in 1..=4 {
        r.go(&Attempt { password: "nope", ..from(&format!("2001:db8::{i}"), LAPTOP) });
    }
    assert!(matches!(r.go(&Attempt { password: "nope", ..from("2001:db8::ffff", LAPTOP) }), Answer::Blocked { .. }));
    r.enter(&from("2001:db8:0:1::1", LAPTOP));
}

#[test]
fn many_addresses_at_once_close_the_login_to_strangers_only() {
    let r = rig();
    let (_, device) = r.enter(&from("49.37.10.20", IPHONE));
    r.told();
    for i in 0..20 {
        r.wait(1.0);
        r.go(&Attempt { password: "nope", ..from(&format!("7.7.{i}.1"), LAPTOP) });
    }
    assert!(matches!(r.go(&from("8.8.4.4", LAPTOP)), Answer::Blocked { wait } if (3500.0..3600.0).contains(&wait)));
    assert!(r.g.view(&r.login, None, None, None, 5)["strangers_until"].is_i64());
    r.enter(&Attempt { device_token: Some(&device), ..from("49.37.10.21", IPHONE) });
    // ten alerts, one note that there are more, and the login's own
    let told = r.told();
    assert_eq!((told.len(), told[10].contains("Many refused logins"), told[11].contains("Login to your desk")), (12, true, true));
    assert_eq!(r.events().len(), 22);
    r.wait(3600.0);
    r.enter(&from("8.8.4.4", LAPTOP));
}

#[test]
fn many_tries_at_the_same_moment_do_not_slip_past_the_count() {
    let r = Arc::new(rig());
    let hits: Vec<_> = (0..40).map(|_| { let r = r.clone(); std::thread::spawn(move || r.go(&Attempt { password: "nope", ..from("5.5.5.5", LAPTOP) })) }).collect();
    let checked = hits.into_iter().map(|h| h.join().unwrap()).filter(|a| matches!(a, Answer::Wrong { .. })).count();
    assert_eq!((checked, r.events().len()), (4, 5)); // the fifth starts the block
}

#[test]
fn see_who_is_in_and_log_them_out() {
    let r = rig();
    let (phone, _) = r.enter(&from("49.37.10.20", IPHONE));
    r.wait(60.0);
    let (laptop, _) = r.enter(&Attempt { touch: false, ..from("103.5.5.5", LAPTOP) });
    r.wait(60.0);
    assert!(r.g.valid(Some(&phone), Some("49.37.99.99".parse().unwrap())));
    let s = r.g.view(&r.login, Some(&laptop), None, None, 5)["sessions"].clone();
    assert_eq!((s[0]["this"].clone(), s[0]["device"].clone(), s[1]["device"].clone(), s[1]["last_ip"].clone()), (json!(true), json!("Windows computer"), json!("iPhone"), json!("49.37.99.99")));
    assert!(!s.to_string().contains(&phone) && !s.to_string().contains(&laptop)); // a session is named by an id, never by its cookie
    r.ask(&laptop, json!({"action": "logout", "id": s[1]["id"]})).unwrap();
    assert!(!r.g.valid(Some(&phone), None) && r.g.valid(Some(&laptop), None));
    let (phone, _) = r.enter(&from("49.37.10.20", IPHONE));
    r.ask(&phone, json!({"action": "logout_others"})).unwrap();
    assert!(r.g.valid(Some(&phone), None) && !r.g.valid(Some(&laptop), None));
    r.ask(&phone, json!({"action": "logout_all"})).unwrap();
    assert!(!r.g.valid(Some(&phone), None));
    // and by itself after 12 hours
    let (t, _) = r.enter(&from("49.37.10.20", IPHONE));
    r.wait(12.0 * 3600.0);
    assert!(!r.g.valid(Some(&t), None));
}

#[test]
fn codes_are_off_until_switched_on_and_a_device_is_remembered() {
    let r = rig();
    let (token, device) = r.enter(&from("49.37.10.20", IPHONE));
    assert_eq!(r.g.view(&r.login, None, None, None, 1)["codes"]["state"], json!("none"));
    assert_eq!(r.ask(&token, json!({"action": "codes_on", "code": "123456"})).unwrap_err(), "Set up the authenticator app first.");
    // setting it up needs the password, so a login left open can't lock its owner out
    assert!(r.ask(&token, json!({"action": "codes_setup", "password": "nope"})).unwrap_err().starts_with("That password is wrong."));
    let set = r.ask(&token, json!({"action": "codes_setup", "password": PASS})).unwrap();
    let secret = set["secret"].as_str().unwrap().to_string();
    assert_eq!((secret.len(), set["uri"].as_str().unwrap()), (32, format!("otpauth://totp/Option%20Desk?secret={secret}&issuer=Option%20Desk").as_str()));
    assert!(!r.codes.exists()); // nothing is kept before a code from the app is right
    assert!(r.ask(&token, json!({"action": "codes_confirm", "code": "000000"})).is_err());
    let backup = r.ask(&token, json!({"action": "codes_confirm", "code": r.code(&secret)})).unwrap()["backup"].as_array().unwrap().len();
    assert_eq!((backup, r.g.view(&r.login, None, None, None, 1)["codes"].clone()), (8, json!({"state": "off", "backup_left": 8, "days": 30})));
    // set up and still off: no code is asked
    let other = from("103.5.5.5", LAPTOP);
    r.enter(&other);
    r.wait(30.0);
    r.told();
    r.ask(&token, json!({"action": "codes_on", "code": r.code(&secret)})).unwrap();
    assert!(r.told()[0].contains("Login codes are on"));
    // the device it was switched on from is remembered; another one is asked, told once
    let (_, device) = r.enter(&Attempt { device_token: Some(&device), ..from("49.37.10.20", IPHONE) });
    assert_eq!(r.events()[0]["code"], json!("remembered"));
    r.told();
    assert_eq!(r.go(&other), Answer::NeedCode);
    assert_eq!(r.go(&other), Answer::NeedCode);
    assert_eq!((r.told().len(), r.events()[0]["result"].clone()), (1, json!("code_asked")));
    assert_eq!(r.go(&Attempt { code: "000000", ..other.clone() }), Answer::WrongCode { left: 4 });
    // the code that switched it on is spent; the next one works, with a space in it
    assert!(matches!(r.go(&Attempt { code: &r.code(&secret), ..other.clone() }), Answer::WrongCode { .. }));
    r.wait(30.0);
    let c = r.code(&secret);
    let (_, laptop) = r.enter(&Attempt { code: &format!("{} {}", &c[..3], &c[3..]), ..other.clone() });
    r.enter(&Attempt { device_token: Some(&laptop), ..other.clone() });
    // thirty days later it is asked again, and a device that was not to be remembered at once
    r.wait(30.0 * 86400.0 + 60.0);
    assert_eq!(r.go(&Attempt { device_token: Some(&device), ..from("49.37.10.20", IPHONE) }), Answer::NeedCode);
    let (_, once) = r.enter(&Attempt { code: &r.code(&secret), remember: false, ..from("9.9.9.9", LAPTOP) });
    assert_eq!(r.go(&Attempt { device_token: Some(&once), ..from("9.9.9.9", LAPTOP) }), Answer::NeedCode);
}

#[test]
fn a_wrong_password_never_learns_that_codes_are_on() {
    let r = rig();
    let (token, _) = r.enter(&from("49.37.10.20", IPHONE));
    let (secret, _) = r.codes_on(&token);
    assert_eq!(r.go(&Attempt { password: "nope", code: &r.code(&secret), ..from("5.5.5.5", LAPTOP) }), Answer::Wrong { left: 4 });
    // wrong codes block like wrong passwords
    for _ in 0..3 {
        r.go(&Attempt { code: "111111", ..from("5.5.5.5", LAPTOP) });
    }
    assert_eq!(r.go(&Attempt { code: "111111", ..from("5.5.5.5", LAPTOP) }), Answer::Blocked { wait: 60.0 });
}

#[test]
fn a_lost_phone() {
    let r = rig();
    let (token, _) = r.enter(&from("49.37.10.20", IPHONE));
    let (secret, backup) = r.codes_on(&token);
    // a backup code works once, typed any way
    let lower = backup[0].to_lowercase();
    r.enter(&Attempt { code: &lower, remember: false, ..from("5.5.5.5", LAPTOP) });
    assert!(matches!(r.go(&Attempt { code: &lower, ..from("5.5.5.5", LAPTOP) }), Answer::WrongCode { .. }));
    assert_eq!(r.g.view(&r.login, None, None, None, 1)["codes"]["backup_left"], json!(7));
    assert!(!std::fs::read_to_string(&r.codes).unwrap().contains(&backup[1].replace('-', "")));
    // log out all devices: nobody is remembered
    let (t, d) = r.enter(&Attempt { code: &r.code(&secret), ..from("5.5.5.5", LAPTOP) });
    r.ask(&t, json!({"action": "logout_all"})).unwrap();
    assert_eq!(r.go(&Attempt { device_token: Some(&d), ..from("5.5.5.5", LAPTOP) }), Answer::NeedCode);
    // no phone and no backup code: the pass from the server, which also switches the codes off
    write_pass(&r.db, 15, true, *r.now.lock().unwrap()).unwrap();
    r.enter(&from("5.5.5.5", LAPTOP));
    assert_eq!(r.g.view(&r.login, None, None, None, 1)["codes"]["state"], json!("off"));
    let (t, _) = r.enter(&from("7.7.7.7", LAPTOP));
    // switching off from Settings needs a code too
    let (secret, _) = r.codes_on(&t);
    assert!(r.ask(&t, json!({"action": "codes_setup", "password": PASS})).unwrap_err().starts_with("The codes are on."));
    assert!(r.ask(&t, json!({"action": "codes_off", "code": "000000"})).is_err());
    r.ask(&t, json!({"action": "codes_off", "code": r.code(&secret)})).unwrap();
    r.enter(&from("8.8.8.8", LAPTOP));
}

#[test]
fn the_history_in_pages_and_its_limits() {
    let r = rig();
    r.enter(&from("49.37.10.20", IPHONE));
    for i in 0..2700u32 {
        r.wait(7200.0);
        r.go(&Attempt { password: "nope", ..from(&std::net::Ipv4Addr::from(0x05000000 + i * 256).to_string(), LAPTOP) });
    }
    let v = r.g.view(&r.login, None, None, Some("in"), 20);
    assert_eq!((v["events"].as_array().unwrap().len(), v["logins"].clone()), (1, json!(1))); // the flood did not push it out
    assert!((2000..=2500).contains(&v["refused"].as_u64().unwrap()));
    let p1 = r.g.view(&r.login, None, None, Some("refused"), 20);
    let last = p1["events"][19]["id"].as_u64().unwrap();
    let p2 = r.g.view(&r.login, None, Some(last), Some("refused"), 20);
    assert_eq!((p1["more"].clone(), p2["events"][0]["id"].clone()), (json!(true), json!(last - 1)));
    let lines = std::fs::read_to_string(r.db.replace(".db", ".logins.jsonl")).unwrap().lines().count();
    assert_eq!(lines as u64, v["refused"].as_u64().unwrap() + 1);
}

#[test]
fn devices_and_browsers() {
    for (ua, touch, device, browser) in [
        (IPHONE, true, "iPhone", "Safari 26"),
        (LAPTOP, false, "Windows computer", "Chrome 143"),
        ("Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/143.0.7499.38 Mobile/15E148 Safari/604.1", true, "iPhone", "Chrome 143"),
        ("Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148", true, "iPhone", "Safari"),
        ("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.2 Safari/605.1.15", true, "iPad", "Safari 18"),
        ("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.2 Safari/605.1.15", false, "Mac", "Safari 18"),
        ("Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Mobile Safari/537.36", true, "Android phone", "Chrome 143"),
        ("Mozilla/5.0 (Linux; Android 15; SM-S921B Build/AP3A) AppleWebKit/537.36 (KHTML, like Gecko) SamsungBrowser/28.0 Chrome/130.0.0.0 Mobile Safari/537.36", true, "Android phone (SM-S921B)", "Samsung Internet 28"),
        ("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36 Edg/143.0.0.0", false, "Windows computer", "Edge 143"),
        ("Mozilla/5.0 (X11; Linux x86_64; rv:145.0) Gecko/20100101 Firefox/145.0", false, "Linux computer", "Firefox 145"),
        ("curl/8.5.0", false, "Unknown device", "not a known browser"),
        ("", false, "Unknown device", "not a known browser"),
    ] {
        assert_eq!(device_of(ua, touch), (device.to_string(), browser.to_string()), "{ua}");
    }
    assert!((km_between((12.9716, 77.5946), (19.076, 72.8777)) - 845.0).abs() < 5.0);
}

#[test]
fn text_from_a_stranger_cannot_change_the_message() {
    let r = rig();
    r.go(&Attempt { password: "nope", username: "<b>x</b>", user_agent: "Mozilla/5.0 (Linux; Android 15; <b>boss</b>\n) Mobile Chrome/1", ..from("5.5.5.5", LAPTOP) });
    let m = &r.told()[0];
    assert!(m.contains("&lt;b&gt;boss&lt;/b&gt;") && m.contains("The username was wrong too.") && !m.contains("<b>x"), "{m}");
    assert!(!std::fs::read_to_string(r.db.replace(".db", ".logins.jsonl")).unwrap().contains("<b>x"));
}

// ---- the guest ------------------------------------------------------------------------------------------------------

const GUEST_PASS: &str = "t-look-only-22"; // made up for the tests

impl Rig {
    fn guest_try(&self, ip: &str, password: &str) -> Answer {
        self.go(&Attempt { username: "Visitor", password, place: Place::NotSent, ..from(ip, LAPTOP) })
    }
    fn guest_in(&self, ip: &str) -> String {
        match self.guest_try(ip, GUEST_PASS) {
            Answer::Guest { token } => token,
            other => panic!("not let in: {other:?}"),
        }
    }
    fn guest_view(&self) -> Value {
        self.g.view(&self.login, None, None, None, 20)["guest"].clone()
    }
    /// Every file the desk keeps beside its database and codes.
    fn files(&self) -> String {
        std::fs::read_dir(std::path::Path::new(&self.db).parent().unwrap()).unwrap().map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap()).collect()
    }
}

fn with_guest() -> (Rig, String) {
    let r = rig();
    let (mine, _) = r.enter(&from("49.37.10.20", IPHONE));
    r.ask(&mine, json!({"action": "guest_create", "username": " Visitor ", "password": GUEST_PASS})).unwrap();
    r.told();
    (r, mine)
}

#[test]
fn one_guest_made_in_settings_gets_in_with_the_password_alone() {
    let r = rig();
    // none until he makes one: the name is any stranger's
    assert_eq!((r.guest_view(), r.guest_try("5.5.5.5", GUEST_PASS)), (Value::Null, Answer::NeedLocation));
    let (mine, _) = r.enter(&from("49.37.10.20", IPHONE));
    r.told();
    r.ask(&mine, json!({"action": "guest_create", "username": " Visitor ", "password": GUEST_PASS})).unwrap();
    let told = r.told();
    assert!(told.len() == 1 && told[0].contains("A guest account was made") && told[0].contains("visitor") && !told[0].contains(GUEST_PASS), "{told:?}");
    assert_eq!(r.guest_view(), json!({"username": "visitor", "active": true, "since": T0 as i64, "open": 0, "last": null}));
    let before = r.events().len();
    let t = r.guest_in("5.5.5.5");
    assert!(t.starts_with("visitor."));
    assert_eq!((r.g.who_is(Some(&t), Some("5.5.5.5".parse().unwrap())), r.g.who_is(Some(&mine), None)), (Some(true), Some(false)));
    assert_eq!((r.guest_view()["open"].clone(), r.guest_view()["last"].clone()), (json!(1), json!(T0 as i64)));
    // no line in the history, no message, no device, no address, and not among his own sessions
    assert_eq!((r.events().len(), r.told().len()), (before, 0));
    let v = r.g.view(&r.login, Some(&mine), None, None, 20);
    assert_eq!(v["sessions"].as_array().unwrap().len(), 1);
    assert!(!v.to_string().contains("5.5.5.5") && !r.files().contains("5.5.5.5") && !r.files().contains(GUEST_PASS) && !v.to_string().contains("pbkdf2"));
    // one only
    assert!(r.ask(&mine, json!({"action": "guest_create", "username": "second", "password": GUEST_PASS})).unwrap_err().contains("a guest already"));
    // it outlasts a restart; those who are in do not
    let r2 = open(r.db.clone(), r.codes.clone(), r.now.clone());
    assert!(!r2.g.valid(Some(&t), None));
    r2.guest_in("5.5.5.5");
}

#[test]
fn the_guests_name_and_password_are_its_own() {
    let r = rig();
    let (mine, _) = r.enter(&from("49.37.10.20", IPHONE));
    let make = |name: &str, password: &str| r.ask(&mine, json!({"action": "guest_create", "username": name, "password": password}));
    for name in ["anand", "ANAND", " Anand", "", "ab", "a b c", "a.b.c", "x=y;z", "дом", &"a".repeat(33)] {
        assert!(make(name, GUEST_PASS).is_err(), "{name:?}");
    }
    assert!(make("visitor", "short").unwrap_err().contains("at least 8"));
    assert!(make("visitor", PASS).unwrap_err().contains("your own password"));
    assert_eq!(r.guest_view(), Value::Null);
    // the other desks' names, as the web server's file or the settings have them
    let caddy = "@bharat {\n  path /auth/login\n  query user=Bharat\n}\n@b2 header_regexp Cookie (^|; )desk_session=bharat\\.\n@c expression {query.user} == \"kiran_2\"\n query user=kiran_2";
    assert_eq!(names_in(caddy), ["bharat", "kiran_2"]);
    let others = names_in(caddy);
    assert!(guest_name("bharat", "anand", &others).is_err() && guest_name("kiran_2", "anand", &others).is_err() && guest_name("visitor", "anand", &others).is_ok());
}

#[test]
fn switched_off_the_guest_is_out_at_once() {
    let (r, mine) = with_guest();
    let (a, b) = (r.guest_in("5.5.5.5"), r.guest_in("6.6.6.6"));
    r.ask(&mine, json!({"action": "guest_active", "on": false})).unwrap();
    assert!(!r.g.valid(Some(&a), None) && !r.g.valid(Some(&b), None) && r.g.valid(Some(&mine), None));
    // the right password says so, a wrong one says no more than usual; neither asks for a location or leaves a trace
    let before = r.events().len();
    assert_eq!(r.guest_try("5.5.5.5", GUEST_PASS), Answer::GuestOff);
    assert!(matches!(r.guest_try("5.5.5.5", "nope"), Answer::Wrong { .. }));
    assert_eq!((r.events().len(), r.told().len()), (before, 0));
    r.ask(&mine, json!({"action": "guest_active", "on": true})).unwrap();
    let t = r.guest_in("5.5.5.5");
    // a new password: the old one and everyone in on it are out
    r.ask(&mine, json!({"action": "guest_password", "password": "t-another-look-3"})).unwrap();
    assert!(!r.g.valid(Some(&t), None) && matches!(r.guest_try("5.5.5.5", GUEST_PASS), Answer::Wrong { .. }));
    r.ask(&mine, json!({"action": "guest_password", "password": GUEST_PASS})).unwrap();
    let t = r.guest_in("5.5.5.5");
    // removed: the name is a stranger's again
    r.ask(&mine, json!({"action": "guest_remove"})).unwrap();
    assert!(!r.g.valid(Some(&t), None) && r.guest_view() == Value::Null);
    assert_eq!(r.guest_try("5.5.5.5", GUEST_PASS), Answer::NeedLocation);
    assert!(!r.files().contains("visitor"));
}

#[test]
fn a_guest_changes_nothing_in_settings() {
    let (r, mine) = with_guest();
    let t = r.guest_in("5.5.5.5");
    for what in ["logout", "logout_others", "logout_all", "unblock", "guest_create", "guest_password", "guest_active", "guest_remove", "codes_setup", "codes_confirm", "codes_on", "codes_off"] {
        let body = json!({"action": what, "username": "x-visitor", "password": PASS, "on": true, "code": "1"});
        assert_eq!(r.ask(&t, body), Err("A guest can only look.".into()), "{what}");
    }
    assert!(r.g.valid(Some(&mine), None));
}

#[test]
fn wrong_tries_at_the_guest_are_slowed_and_never_block_the_owner() {
    let (r, _) = with_guest();
    let before = r.events().len();
    for left in [4, 3, 2, 1] {
        assert_eq!(r.guest_try("5.5.5.5", "nope"), Answer::Wrong { left });
    }
    assert!(matches!(r.guest_try("5.5.5.5", "nope"), Answer::Blocked { .. }));
    assert!(matches!(r.guest_try("5.5.5.5", GUEST_PASS), Answer::Blocked { .. }), "the right one waits too");
    // nobody told, nothing written, and the same address may still log in as the owner
    assert_eq!((r.events().len(), r.told().len()), (before, 0));
    assert!(!r.files().contains("5.5.5.5"));
    r.enter(&from("5.5.5.5", LAPTOP));
    // a good guest login does not clear wrong tries at the owner's
    for _ in 0..4 {
        r.go(&Attempt { password: "nope", ..from("7.7.7.7", LAPTOP) });
    }
    r.guest_in("7.7.7.7");
    assert!(matches!(r.go(&Attempt { password: "nope", ..from("7.7.7.7", LAPTOP) }), Answer::Blocked { .. }));
    // many addresses together
    let mut n = 0;
    while !matches!(r.guest_try(&format!("60.{}.{}.1", n / 200, n % 200), "nope"), Answer::Blocked { .. }) {
        n += 1;
        assert!(n < 200, "never blocked");
    }
    assert!(matches!(r.guest_try("99.1.1.1", GUEST_PASS), Answer::Blocked { .. }));
}

#[test]
fn the_servers_pass_and_the_codes_are_not_the_guests() {
    let (r, mine) = with_guest();
    r.codes_on(&mine);
    // codes are for his own login
    r.guest_in("5.5.5.5");
    // the way back in, made on the server, is still there after a guest came in, and lets no guest past its block
    let pass = write_pass(&r.db, 10, false, *r.now.lock().unwrap()).unwrap();
    r.guest_in("5.5.5.5");
    for _ in 0..5 {
        r.guest_try("8.8.4.4", "nope");
    }
    assert!(pass.exists() && matches!(r.guest_try("8.8.4.4", GUEST_PASS), Answer::Blocked { .. }));
    // no more than ten at once
    let first = r.guest_in("5.5.5.5");
    for _ in 0..10 {
        r.wait(1.0);
        r.guest_in("5.5.5.5");
    }
    assert!(!r.g.valid(Some(&first), None));
    assert_eq!(r.guest_view()["open"], json!(10));
}

/// Someone who logs in at the very moment it is switched off does not stay in.
#[test]
fn a_login_in_flight_ends_with_the_switch() {
    let (r, mine) = with_guest();
    for _ in 0..4 {
        r.ask(&mine, json!({"action": "guest_active", "on": true})).unwrap();
        let tokens: Vec<String> = std::thread::scope(|s| {
            let tries: Vec<_> = (0..3).map(|i| { let r = &r; s.spawn(move || match r.guest_try(&format!("5.5.{i}.5"), GUEST_PASS) { Answer::Guest { token } => Some(token), _ => None }) }).collect();
            std::thread::sleep(std::time::Duration::from_millis(60));
            r.ask(&mine, json!({"action": "guest_active", "on": false})).unwrap();
            tries.into_iter().filter_map(|t| t.join().unwrap()).collect()
        });
        assert!(tokens.iter().all(|t| !r.g.valid(Some(t), None)));
        assert_eq!(r.guest_view()["open"], json!(0));
    }
}
