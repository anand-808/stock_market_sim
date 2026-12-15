//! Port of tests/test_desk_login.py: password hash, login file and environment, timed lockout, sessions.
//!
//! Not ported here (they drive the HTTP desk or the CLI, which live in other crates):
//! test_http_gate_login_and_logout, test_http_lockout_answers_429_with_retry_after,
//! test_desk_without_a_login_stays_open, test_set_login_and_ui_commands,
//! test_large_json_answers_go_out_gzipped_when_the_browser_accepts_it.

use misc::desk_login::*;
use misc::util::{b64url_nopad, random_bytes};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

const FAST: u32 = 1_000; // hash iterations for tests only

fn made_up_password() -> String {
    format!("t-{}", b64url_nopad(&random_bytes(12)))
}

#[derive(Clone)]
struct FakeClock(Arc<AtomicU64>);

impl FakeClock {
    fn new() -> Self {
        FakeClock(Arc::new(AtomicU64::new(1000f64.to_bits())))
    }
    fn now(&self) -> f64 {
        f64::from_bits(self.0.load(Ordering::SeqCst))
    }
    fn add(&self, s: f64) {
        self.0.store((self.now() + s).to_bits(), Ordering::SeqCst);
    }
    fn boxed(&self) -> ClockFn {
        let c = self.clone();
        Box::new(move || c.now())
    }
}

fn login(secret: &str) -> DeskLogin {
    DeskLogin::new("desk_user", &hash_password(secret, FAST, None).unwrap(), "")
}

fn tmpdir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("misc-login-{name}-{}", b64url_nopad(&random_bytes(6))));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

#[test]
fn test_hash_and_verify() {
    let secret = made_up_password();
    let stored = hash_password(&secret, FAST, None).unwrap();
    assert!(stored.starts_with("pbkdf2_sha256$1000$") && !stored.contains(&secret));
    assert!(verify_password(&secret, &stored));
    assert!(!verify_password(&format!("{secret}x"), &stored));
    assert!(!verify_password(&secret, "not-a-hash") && !verify_password(&secret, "md5$1$00$00"));
    assert_ne!(hash_password(&secret, FAST, None).unwrap(), stored); // a new salt every time
    assert!(hash_password("", DEFAULT_ITERATIONS, None).is_err());
}

#[test]
fn test_check_needs_both_parts() {
    let secret = made_up_password();
    let login = login(&secret);
    assert!(login.check("desk_user", &secret));
    assert!(!login.check("other", &secret));
    assert!(!login.check("desk_user", "wrong"));
}

#[test]
fn test_login_file_and_environment() {
    use std::os::unix::fs::PermissionsExt;
    let secret = made_up_password();
    let dir = tmpdir("file");
    let path = dir.join("cfg").join("login.json");
    let none = env(&[]);
    assert!(load_login(Some(&path), Some(&none)).unwrap().is_none());
    let saved = save_login(" desk_user ", &secret, Some(&path), Some(&none), FAST).unwrap();
    assert_eq!(saved, path);
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    let text = std::fs::read_to_string(&path).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(!text.contains(&secret) && parsed["username"] == "desk_user");
    let loaded = load_login(Some(&path), Some(&none)).unwrap().unwrap();
    assert!(loaded.username == "desk_user" && loaded.check("desk_user", &secret) && loaded.source == path.display().to_string());
    let by_env = env(&[("OPTIONSELLING_DESK_LOGIN", path.to_str().unwrap())]);
    assert_eq!(load_login(None, Some(&by_env)).unwrap().unwrap().username, "desk_user");
    assert!(save_login("desk_user", "short", Some(&path), Some(&none), DEFAULT_ITERATIONS).is_err());

    let stored = hash_password(&secret, FAST, None).unwrap();
    let from_env = load_login(Some(&path), Some(&env(&[(USER_ENV, "env_user"), (HASH_ENV, &stored)]))).unwrap().unwrap();
    assert!(from_env.username == "env_user" && from_env.source == "environment");
    assert!(load_login(Some(&path), Some(&env(&[(USER_ENV, "env_user")]))).is_err());
    assert!(load_login(Some(&path), Some(&env(&[(USER_ENV, "env_user"), (HASH_ENV, &secret)]))).is_err()); // a password, not a hash
    std::fs::write(&path, "{not json").unwrap();
    assert!(load_login(Some(&path), Some(&none)).is_err());
    std::fs::write(&path, r#"{"username": "u", "password_hash": "plain"}"#).unwrap();
    assert!(load_login(Some(&path), Some(&none)).is_err());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn test_lockout_after_wrong_tries_refuses_even_the_right_password() {
    let secret = made_up_password();
    let clock = FakeClock::new();
    let rules = LockoutRules { max_failures: 3, lockout_seconds: 60.0, growth: 2.0, max_lockout_seconds: 150.0, ..Default::default() }
        .validate()
        .unwrap();
    let sl = LoginSL::with_clock(login(&secret), rules, clock.boxed());
    let first = sl.attempt("desk_user", "wrong", None);
    assert!(!first.ok && first.attempts_left == Some(2) && first.message.contains("2 tries left"));
    assert_eq!(sl.attempt("nobody", &secret, None).attempts_left, Some(1));
    let locked = sl.attempt("desk_user", "wrong", None);
    assert!(!locked.ok && locked.retry_after == 60.0 && locked.message.contains("locked for 1 min"));
    assert!(sl.status(None)["locked"] == true && sl.status(None)["retry_after"] == 60.0);

    clock.add(59.0);
    let during = sl.attempt("desk_user", &secret, None);
    assert!(!during.ok && (during.retry_after - 1.0).abs() < 1e-6 && during.token.is_none());

    clock.add(1.0);
    let mut again = LoginResult::default();
    for _ in 0..3 {
        again = sl.attempt("desk_user", "wrong", None);
    }
    assert_eq!(again.retry_after, 120.0); // the second lockout doubles
    clock.add(120.0);
    let mut third = LoginResult::default();
    for _ in 0..3 {
        third = sl.attempt("desk_user", "wrong", None);
    }
    assert_eq!(third.retry_after, 150.0); // capped
    clock.add(150.0);

    let good = sl.attempt("desk_user", &secret, None);
    assert!(good.ok && good.token.is_some() && sl.valid(good.token.as_deref()));
    assert_eq!(
        sl.status(good.token.as_deref()),
        serde_json::json!({"logged_in": true, "locked": false, "retry_after": 0.0, "attempts_left": 3})
    );
    let mut after = LoginResult::default();
    for _ in 0..3 {
        after = sl.attempt("desk_user", "wrong", None);
    }
    assert_eq!(after.retry_after, 60.0); // a good login starts the doubling again
}

#[test]
fn test_sessions_expire_and_end_on_logout() {
    let secret = made_up_password();
    let clock = FakeClock::new();
    let rules = LockoutRules { session_hours: 1.0, ..Default::default() }.validate().unwrap();
    let sl = LoginSL::with_clock(login(&secret), rules, clock.boxed());
    let token = sl.attempt("desk_user", &secret, None).token.unwrap();
    let other = sl.attempt("desk_user", &secret, None).token.unwrap();
    assert!(token != other && sl.valid(Some(&token)) && !sl.valid(None) && !sl.valid(Some("made-up")));
    sl.logout(Some(&other));
    assert!(!sl.valid(Some(&other)) && sl.valid(Some(&token)));
    clock.add(3600.0);
    assert!(!sl.valid(Some(&token)));
    assert_eq!(sl.session_seconds(), 3600);
    assert_eq!(cookie_token(Some(&format!("a=1; {COOKIE_NAME}=abc; b=2"))).as_deref(), Some("abc"));
    assert_eq!(cookie_token(None), None);
    assert!(LockoutRules { max_failures: 0, ..Default::default() }.validate().is_err());
}

#[test]
fn test_lockout_hook_gets_the_wait_and_the_client() {
    let secret = made_up_password();
    let seen = Arc::new(parking_lot::Mutex::new(vec![]));
    let rules = LockoutRules { max_failures: 2, lockout_seconds: 30.0, ..Default::default() };
    let mut sl = LoginSL::with_clock(login(&secret), rules, FakeClock::new().boxed());
    let s2 = seen.clone();
    sl.on_lockout = Some(Box::new(move |wait, client| s2.lock().push((wait, client.map(String::from)))));
    sl.attempt("desk_user", "wrong", Some("127.0.0.1"));
    assert!(seen.lock().is_empty()); // one wrong try sends nothing
    sl.attempt("desk_user", "wrong", Some("127.0.0.1"));
    sl.attempt("desk_user", "wrong", Some("127.0.0.1")); // refused while locked: no second call
    assert_eq!(*seen.lock(), vec![(30.0, Some("127.0.0.1".to_string()))]);
}

#[test]
fn test_cookie_is_secure_only_on_the_https_server() {
    std::env::remove_var("OPTIONSELLING_SECURE_COOKIE");
    assert!(!session_cookie("abc", 60).contains("Secure") && !cleared_cookie().contains("Secure"));
    std::env::set_var("OPTIONSELLING_SECURE_COOKIE", "1");
    assert!(session_cookie("abc", 60).ends_with("; Secure") && cleared_cookie().ends_with("; Secure"));
    std::env::remove_var("OPTIONSELLING_SECURE_COOKIE");
    let c = session_cookie("abc", 43200);
    assert!(c.contains("HttpOnly") && c.contains("SameSite=Strict") && c.contains("Path=/") && c.contains("Max-Age=43200"));
}

#[test]
fn test_tokens_start_with_a_plain_username() {
    assert!(new_token("Bharat").starts_with("bharat.") && new_token("bharat").len() > 40);
    assert_ne!(new_token("bharat"), new_token("bharat"));
    assert!(!new_token("two words").contains('.') && !new_token("a;b=c").contains('.')); // not a routable name
}

#[test]
fn test_say_rounds_up_to_the_second() {
    assert_eq!(say(0.2), "1 s");
    assert_eq!(say(60.0), "1 min");
    assert_eq!(say(90.0), "1 min 30 s");
    assert_eq!(say(59.0001), "59 s");
    assert_eq!(say(59.002), "1 min");
}
