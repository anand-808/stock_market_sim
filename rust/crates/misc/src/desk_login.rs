//! Login for the desk UI (desk_login.py).
//!
//! The username and a salted PBKDF2-HMAC-SHA256 hash of the password live outside the project: a login file
//! (default `~/.config/optionselling/desk_login.json`, or `OPTIONSELLING_DESK_LOGIN`, or `--login-file`) or the
//! environment pair `OPTIONSELLING_DESK_USER` / `OPTIONSELLING_DESK_PASSWORD_HASH`. The hash text is
//! `pbkdf2_sha256$<iterations>$<salt hex>$<digest hex>`, the same as Python's, so either desk reads the other's.
//!
//! Wrong passwords lock the login: after `max_failures` wrong tries in a row it is locked for
//! `lockout_seconds`, each further lockout before a good login doubles that (up to `max_lockout_seconds`).
//! While locked every try is refused. Sessions are random tokens (`name.<random>` for a plain name) kept in
//! memory, sent in an HttpOnly, SameSite=Strict cookie.

use crate::util::{self, Env};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const LOGIN_FILE_ENV: &str = "OPTIONSELLING_DESK_LOGIN";
pub const USER_ENV: &str = "OPTIONSELLING_DESK_USER";
pub const HASH_ENV: &str = "OPTIONSELLING_DESK_PASSWORD_HASH";
pub const DEFAULT_LOGIN_FILE: &str = "~/.config/optionselling/desk_login.json";
pub const COOKIE_NAME: &str = "desk_session";

/// The session cookie of this process's desk: `desk_session` on Nifty, `desk_session_banknifty` on Bank Nifty,
/// so one browser keeps a login to each desk when both sit behind one address (Caddy picks by `desk_index`).
pub fn cookie_name() -> String {
    let u = dcore::underlyings::active();
    if u.is_nifty() {
        COOKIE_NAME.to_string()
    } else {
        format!("{COOKIE_NAME}_{}", u.key)
    }
}
pub const HASH_SCHEME: &str = "pbkdf2_sha256";
pub const DEFAULT_ITERATIONS: u32 = 600_000;
pub const MIN_PASSWORD_LENGTH: usize = 8;

/// The login file or environment is missing a part or holds something unreadable (a ValueError in Python).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoginConfigError(pub String);

impl std::fmt::Display for LoginConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for LoginConfigError {}

fn pbkdf2_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<sha2::Sha256>(password, salt, iterations, &mut out);
    out
}

/// `pbkdf2_sha256$iterations$salt$hash` with a random 16-byte salt (or the given one). Err for an empty password.
pub fn hash_password(password: &str, iterations: u32, salt: Option<&[u8]>) -> Result<String, String> {
    if password.is_empty() {
        return Err("empty password".into());
    }
    if iterations == 0 {
        return Err("iteration value must be greater than 0.".into());
    }
    let salt = match salt {
        Some(s) => s.to_vec(),
        None => util::random_bytes(16),
    };
    let digest = pbkdf2_sha256(password.as_bytes(), &salt, iterations);
    Ok(format!("{HASH_SCHEME}${iterations}${}${}", util::hex(&salt), util::hex(&digest)))
}

/// True when `password` matches the stored hash text; False for any text that is not such a hash.
pub fn verify_password(password: &str, stored: &str) -> bool {
    let parts: Vec<&str> = stored.split('$').collect();
    if parts.len() != 4 || parts[0] != HASH_SCHEME {
        return false;
    }
    let Some(salt) = util::from_hex(parts[2]) else { return false };
    let iterations = match util::py_int_str(parts[1]) {
        Some(i) if i >= 1 && i <= u32::MAX as i64 => i as u32,
        _ => return false,
    };
    let expected = parts[3];
    if !expected.is_ascii() {
        return false;
    }
    let digest = pbkdf2_sha256(password.as_bytes(), &salt, iterations);
    util::compare_digest(util::hex(&digest).as_bytes(), expected.as_bytes())
}

/// The desk's one login: a username and the password hash, and where they came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeskLogin {
    pub username: String,
    pub password_hash: String,
    pub source: String,
}

impl DeskLogin {
    pub fn new(username: &str, password_hash: &str, source: &str) -> Self {
        DeskLogin { username: username.into(), password_hash: password_hash.into(), source: source.into() }
    }

    /// Both parts are always checked, so a wrong username takes as long as a wrong password.
    pub fn check(&self, username: &str, password: &str) -> bool {
        let name_ok = util::compare_digest(username.as_bytes(), self.username.as_bytes());
        let password_ok = verify_password(password, &self.password_hash);
        name_ok && password_ok
    }
}

/// The login file: the given path, else `OPTIONSELLING_DESK_LOGIN`, else the default, with `~` expanded.
pub fn login_file_path(path: Option<&Path>, env: Env) -> PathBuf {
    let chosen = match path {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => {
            let e = util::env_get(env, LOGIN_FILE_ENV);
            PathBuf::from(if e.is_empty() { DEFAULT_LOGIN_FILE.to_string() } else { e })
        }
    };
    util::expand_user(&chosen)
}

/// The login from the environment pair, else from the login file; None when neither is set.
pub fn load_login(path: Option<&Path>, env: Env) -> Result<Option<DeskLogin>, LoginConfigError> {
    let user_raw = util::env_get(env, USER_ENV);
    let stored_raw = util::env_get(env, HASH_ENV);
    let (user, stored) = (util::py_strip(&user_raw), util::py_strip(&stored_raw));
    if !user.is_empty() || !stored.is_empty() {
        if user.is_empty() || stored.is_empty() {
            return Err(LoginConfigError(format!("set both {USER_ENV} and {HASH_ENV}, or neither")));
        }
        if !stored.starts_with(&format!("{HASH_SCHEME}$")) {
            return Err(LoginConfigError(format!("{HASH_ENV} must be a hash made by set-login, not a password")));
        }
        return Ok(Some(DeskLogin::new(user, stored, "environment")));
    }
    let file = login_file_path(path, env);
    if !file.exists() {
        return Ok(None);
    }
    let shown = file.display().to_string();
    let read = || -> Result<(String, String), String> {
        let text = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
        let data: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let obj = data.as_object().ok_or_else(|| "the file does not hold a JSON object".to_string())?;
        let u = obj.get("username").ok_or_else(|| "'username'".to_string())?;
        let h = obj.get("password_hash").ok_or_else(|| "'password_hash'".to_string())?;
        Ok((util::py_strip(&util::py_str(u)).to_string(), util::py_strip(&util::py_str(h)).to_string()))
    };
    let (user, stored) = read().map_err(|err| LoginConfigError(format!("cannot read the login file {shown}: {err}")))?;
    if user.is_empty() || !stored.starts_with(&format!("{HASH_SCHEME}$")) {
        return Err(LoginConfigError(format!("the login file {shown} needs a username and a password hash")));
    }
    Ok(Some(DeskLogin::new(&user, &stored, &shown)))
}

/// Write the username and the password hash to the login file, readable by the owner only.
pub fn save_login(username: &str, password: &str, path: Option<&Path>, env: Env, iterations: u32) -> Result<PathBuf, String> {
    let username = util::py_strip(username);
    if username.is_empty() {
        return Err("empty username".into());
    }
    if password.chars().count() < MIN_PASSWORD_LENGTH {
        return Err(format!("the password needs at least {MIN_PASSWORD_LENGTH} characters"));
    }
    let file = login_file_path(path, env);
    let hash = hash_password(password, iterations, None)?;
    let body = dcore::pyjson::py_dumps(&json!({"username": username, "password_hash": hash}), Some(2));
    dcore::private_files::write_private(&file, &format!("{body}\n")).map_err(|e| e.to_string())?;
    Ok(file)
}

/// How many wrong tries lock the login, for how long, and how long a session lasts.
#[derive(Clone, Debug, PartialEq)]
pub struct LockoutRules {
    pub max_failures: i64,
    pub lockout_seconds: f64,
    pub growth: f64,
    pub max_lockout_seconds: f64,
    pub session_hours: f64,
}

impl Default for LockoutRules {
    fn default() -> Self {
        LockoutRules { max_failures: 5, lockout_seconds: 60.0, growth: 2.0, max_lockout_seconds: 3600.0, session_hours: 12.0 }
    }
}

impl LockoutRules {
    /// The Python constructor's check (`__post_init__`).
    pub fn validate(self) -> Result<Self, String> {
        if self.max_failures < 1 || self.lockout_seconds <= 0.0 || self.growth < 1.0 || self.session_hours <= 0.0 {
            return Err("max_failures >= 1, lockout_seconds > 0, growth >= 1 and session_hours > 0".into());
        }
        Ok(self)
    }
}

/// The answer to one login try.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct LoginResult {
    pub ok: bool,
    pub token: Option<String>,
    /// seconds left in a lockout
    pub retry_after: f64,
    /// wrong tries left before the next lockout
    pub attempts_left: Option<i64>,
    pub message: String,
}

pub type ClockFn = Box<dyn Fn() -> f64 + Send + Sync>;
pub type LockoutHook = Box<dyn Fn(f64, Option<&str>) + Send + Sync>;

struct LoginState {
    failures: i64,
    lockouts: i64,
    locked_until: f64,
    sessions: HashMap<String, f64>,
}

/// Checks logins, counts wrong tries, applies the timed lockout and keeps the sessions (`LoginSL`).
pub struct LoginSL {
    pub login: DeskLogin,
    pub rules: LockoutRules,
    clock: ClockFn,
    /// called with (seconds, client) when a lockout starts (notifications)
    pub on_lockout: Option<LockoutHook>,
    /// the guarded login (`login_guard`): it keeps the sessions and blocks itself. None: as this file says
    pub guard: Option<crate::login_guard::LoginGuard>,
    state: Mutex<LoginState>,
}

impl std::fmt::Debug for LoginSL {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginSL").field("login", &self.login).field("rules", &self.rules).finish()
    }
}

impl LoginSL {
    /// With the monotonic clock.
    pub fn new(login: DeskLogin, rules: LockoutRules) -> Self {
        Self::with_clock(login, rules, Box::new(dcore::clock::monotonic))
    }

    pub fn with_clock(login: DeskLogin, rules: LockoutRules, clock: ClockFn) -> Self {
        LoginSL {
            login,
            rules,
            clock,
            on_lockout: None,
            guard: None,
            state: Mutex::new(LoginState { failures: 0, lockouts: 0, locked_until: 0.0, sessions: HashMap::new() }),
        }
    }

    pub fn retry_after(&self) -> f64 {
        let st = self.state.lock();
        dcore::num::py_max(0.0, st.locked_until - (self.clock)())
    }

    /// `{"logged_in", "locked", "retry_after", "attempts_left"}` for the login page.
    pub fn status(&self, token: Option<&str>) -> Value {
        let wait = self.retry_after();
        let failures = self.state.lock().failures;
        json!({
            "logged_in": self.valid(token),
            "locked": wait > 0.0,
            "retry_after": dcore::num::py_round(wait, 1),
            "attempts_left": if wait > 0.0 { Value::Null } else { json!(self.rules.max_failures - failures) },
        })
    }

    pub fn attempt(&self, username: &str, password: &str, client: Option<&str>) -> LoginResult {
        let result = self.attempt_inner(username, password);
        if result.retry_after > 0.0 && result.message.starts_with("too many") {
            if let Some(hook) = &self.on_lockout {
                // a notification problem never blocks the login page
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hook(result.retry_after, client)));
            }
        }
        result
    }

    fn locked(wait: f64) -> LoginResult {
        LoginResult { ok: false, retry_after: wait, message: format!("locked; try again in {}", say(wait)), ..Default::default() }
    }

    fn attempt_inner(&self, username: &str, password: &str) -> LoginResult {
        {
            let st = self.state.lock();
            let now = (self.clock)();
            if now < st.locked_until {
                return Self::locked(st.locked_until - now);
            }
        }
        let good = self.login.check(username, password); // the slow hash runs outside the lock
        let mut st = self.state.lock();
        let now = (self.clock)();
        if now < st.locked_until {
            return Self::locked(st.locked_until - now);
        }
        if good {
            st.failures = 0;
            st.lockouts = 0;
            let token = new_token(&self.login.username);
            st.sessions.insert(token.clone(), now + self.rules.session_hours * 3600.0);
            return LoginResult { ok: true, token: Some(token), message: "logged in".into(), ..Default::default() };
        }
        st.failures += 1;
        if st.failures >= self.rules.max_failures {
            let wait = dcore::num::py_min(
                self.rules.lockout_seconds * self.rules.growth.powf(st.lockouts as f64),
                self.rules.max_lockout_seconds,
            );
            st.lockouts += 1;
            st.failures = 0;
            st.locked_until = now + wait;
            return LoginResult {
                ok: false,
                retry_after: wait,
                message: format!("too many wrong tries; locked for {}", say(wait)),
                ..Default::default()
            };
        }
        let left = self.rules.max_failures - st.failures;
        LoginResult {
            ok: false,
            attempts_left: Some(left),
            message: format!("wrong username or password; {left} {} left", if left == 1 { "try" } else { "tries" }),
            ..Default::default()
        }
    }

    pub fn valid(&self, token: Option<&str>) -> bool {
        if let Some(g) = &self.guard {
            return g.valid(token, None);
        }
        let Some(token) = token.filter(|t| !t.is_empty()) else { return false };
        let mut st = self.state.lock();
        let Some(&expires) = st.sessions.get(token) else { return false };
        if (self.clock)() >= expires {
            st.sessions.remove(token);
            return false;
        }
        true
    }

    pub fn logout(&self, token: Option<&str>) {
        if let Some(g) = &self.guard {
            return g.logout(token);
        }
        self.state.lock().sessions.remove(token.unwrap_or(""));
    }

    pub fn session_seconds(&self) -> i64 {
        (self.rules.session_hours * 3600.0) as i64
    }
}

fn routable(name: &str) -> bool {
    let n = name.chars().count();
    (1..=32).contains(&n) && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// A random session token, led by the lower-cased username when it is a plain name.
pub fn new_token(username: &str) -> String {
    let name = util::py_strip(username).to_lowercase();
    let body = util::b64url_nopad(&util::random_bytes(32));
    if routable(&name) {
        format!("{name}.{body}")
    } else {
        body
    }
}

/// "45 s", "2 min", "1 min 30 s" (rounded up to the second).
pub fn say(seconds: f64) -> String {
    let s = (seconds + 0.999) as i64;
    if s < 60 {
        return format!("{s} s");
    }
    let (m, s) = (s.div_euclid(60), s.rem_euclid(60));
    if s != 0 {
        format!("{m} min {s} s")
    } else {
        format!("{m} min")
    }
}

/// The session token from a Cookie header, if any.
pub fn cookie_token(header: Option<&str>) -> Option<String> {
    for part in header.unwrap_or("").split(';') {
        let part = util::py_strip(part);
        let (name, value) = part.split_once('=').unwrap_or((part, ""));
        if name == cookie_name() && !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

/// "; Secure" behind HTTPS (OPTIONSELLING_SECURE_COOKIE=1).
fn secure() -> &'static str {
    if std::env::var("OPTIONSELLING_SECURE_COOKIE").as_deref() == Ok("1") {
        "; Secure"
    } else {
        ""
    }
}

pub fn session_cookie(token: &str, max_age: i64) -> String {
    format!("{}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{}", cookie_name(), secure())
}

/// The session cookie, marked Secure when this login came over HTTPS, whatever the setting says.
pub fn session_cookie_on(token: &str, max_age: i64, https: bool) -> String {
    let c = session_cookie(token, max_age);
    if https && !c.ends_with("; Secure") {
        c + "; Secure"
    } else {
        c
    }
}

pub fn cleared_cookie() -> String {
    format!("{}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0{}", cookie_name(), secure())
}
