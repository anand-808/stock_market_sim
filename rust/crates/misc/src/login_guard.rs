//! The guarded login (`OPTIONSELLING_LOGIN_GUARD=1`): every login and every wrong try is written down and told on
//! Telegram, a login needs the browser's location, and wrong tries block the address they came from instead of the
//! whole desk. A desk started without it logs in exactly as [`crate::desk_login`] says.
//!
//! * **History**: one JSON line for each try, kept beside the database and readable by the owner only. A typed
//!   password or a wrong username is never written.
//! * **Location**: it comes from the visitor's browser, so it is a record and not a lock: a program can send any place.
//! * **Blocks**: [`MAX_TRIES`] wrong tries block that address (a device that has logged in before is counted by itself),
//!   60 seconds first, twice as long each time, up to a day. [`STRANGER_TRIES`] in an hour from anywhere close the login to
//!   all but known devices until the hour has passed.
//! * **Authenticator codes**: off until switched on in Settings. A device that gave a code is not asked again for
//!   [`TRUST_DAYS`] days.
//! * **The guest**: one second login that may only look (the server refuses it everything else, `server::guest`). The owner
//!   makes it in Settings with a name and a password, and switches it on and off there. A guest gives no location and no
//!   code. Nothing is saved or told about a guest's login or wrong try; an address is kept in memory to slow wrong tries
//!   down, and those never count against the owner's login.
//! * **The way back in**: `optionselling-rs login-pass --db DB` on the server lets one login through within minutes with the
//!   password alone: no location, no code, no block.

use crate::desk_login::{hash_password, new_token, say, DeskLogin, DEFAULT_ITERATIONS, MIN_PASSWORD_LENGTH};
use crate::{totp, util};
use dcore::tgfmt::{b, Card};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

pub const GUARD_ENV: &str = "OPTIONSELLING_LOGIN_GUARD";
pub const DEVICE_COOKIE: &str = "desk_device";
/// How long a browser keeps the device cookie (400 days is the most they allow).
pub const DEVICE_COOKIE_SECONDS: i64 = 400 * 86400;
pub const MAX_TRIES: u32 = 5;
pub const FIRST_BLOCK: f64 = 60.0;
pub const LONGEST_BLOCK: f64 = 86400.0;
pub const STRANGER_TRIES: usize = 20;
pub const STRANGER_WINDOW: f64 = 3600.0;
pub const TRUST_DAYS: i64 = 30;
/// Alerts about refused tries in [`ALERT_WINDOW`] seconds; more are only written down, so a flood of tries can't hold up
/// the desk's other messages. A login is always told.
pub const REFUSED_ALERTS: usize = 10;
pub const ALERT_WINDOW: f64 = 600.0;
pub const BACKUP_CODES: usize = 8;
/// Usernames of the server's other desks, with commas between them: the address of a login picks the desk by the name, so a
/// guest of that name would end up there.
pub const OTHER_LOGINS_ENV: &str = "OPTIONSELLING_OTHER_LOGINS";
/// The web server's file, which names them too. It is read when it can be.
const WEB_SERVER_FILE: &str = "/etc/caddy/Caddyfile";
/// Guests logged in at once, all on the one guest login; the one unused for longest is logged out for the next.
const GUESTS_AT_ONCE: usize = 10;
/// A password shorter than this gets a note in Settings.
pub const GOOD_PASSWORD: usize = 12;
const KEEP_IN: usize = 5000;
const KEEP_REFUSED: usize = 2000;
const KEEP_DEVICES: usize = 200;
/// Addresses whose wrong tries are remembered at once (bounds memory).
const KEEP_BLOCKS: usize = 2000;

pub type ClockFn = Box<dyn Fn() -> f64 + Send + Sync>;
pub type AlertFn = Box<dyn Fn(&str) + Send + Sync>;

/// Seconds since 1970.
pub fn wall() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn no(v: &bool) -> bool {
    !*v
}

/// One line of the history.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Event {
    pub id: u64,
    /// seconds since 1970
    pub at: i64,
    /// `in`, `wrong_password`, `no_location`, `code_asked`, `wrong_code`
    pub result: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lat: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lon: Option<f64>,
    /// metres
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accuracy: Option<f64>,
    /// why there is no location
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_location: Option<String>,
    /// from the login before it
    #[serde(skip_serializing_if = "Option::is_none")]
    pub km: Option<f64>,
    pub device: String,
    pub browser: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub user_agent: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(skip_serializing_if = "no")]
    pub new_device: bool,
    /// the username typed was not the desk's
    #[serde(skip_serializing_if = "no")]
    pub other_name: bool,
    /// this try started a block of so many seconds
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_for: Option<i64>,
    /// `code`, `backup` or `remembered`, when codes are on
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// let in by `login-pass`
    #[serde(skip_serializing_if = "no")]
    pub pass: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Device {
    id: String,
    /// SHA-256 of the cookie, so the file alone opens nothing
    hash: String,
    last: i64,
    /// no code is asked before this time
    trusted_until: i64,
}

/// The authenticator's file.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Codes {
    secret: String,
    on: bool,
    /// SHA-256 of the backup codes left
    backup: Vec<String>,
    /// the last step a code was taken for
    used: i64,
}

/// The guest login's file.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Guest {
    username: String,
    password_hash: String,
    active: bool,
    /// when it was made, seconds since 1970
    since: i64,
}

#[derive(Clone, Debug)]
struct Session {
    id: String,
    device_id: String,
    device: String,
    browser: String,
    ip: Option<String>,
    last_ip: Option<String>,
    started: i64,
    last: i64,
    expires: f64,
    /// the guest's: it has no device and no address
    guest: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Who {
    Device(String),
    Net(Option<IpAddr>),
    /// tries at the guest login, counted apart: a good one never clears the wrong tries at the owner's
    Guest(Option<IpAddr>),
}

#[derive(Clone, Debug, Default)]
struct Tries {
    wrong: u32,
    blocks: u32,
    until: f64,
    last: f64,
    /// tries refused while blocked
    refused: u64,
    /// shown in Settings
    from: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Place<'a> {
    /// the page sent nothing yet
    NotSent,
    Missing(&'a str),
    Fix { lat: f64, lon: f64, accuracy: f64 },
}

/// One login try, as the server got it.
#[derive(Clone, Debug)]
pub struct Attempt<'a> {
    pub username: &'a str,
    pub password: &'a str,
    pub code: &'a str,
    /// do not ask this device for a code again
    pub remember: bool,
    pub ip: Option<IpAddr>,
    pub user_agent: &'a str,
    pub device_token: Option<&'a str>,
    pub place: Place<'a>,
    pub screen: Option<&'a str>,
    pub time_zone: Option<&'a str>,
    /// a touch screen (an iPad calls itself a Mac)
    pub touch: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    In { token: String, device_token: String },
    /// the guest is in
    Guest { token: String },
    /// the guest's password is right, and the login is switched off
    GuestOff,
    /// nothing was checked yet: the page asks the browser for the location and sends the login again
    NeedLocation,
    /// the password is right, and there is no location
    NoLocation,
    NeedCode,
    Wrong { left: u32 },
    WrongCode { left: u32 },
    Blocked { wait: f64 },
}

#[derive(Default)]
struct State {
    events: Vec<Event>,
    next_id: u64,
    devices: Vec<Device>,
    sessions: HashMap<String, Session>,
    tries: HashMap<Who, Tries>,
    strangers: VecDeque<f64>,
    /// wrong tries at the guest login from anywhere
    guest_wrong: VecDeque<f64>,
    alerts: VecDeque<f64>,
    /// the flood note was sent
    flooded: bool,
    asked: HashMap<Who, f64>,
    /// a secret shown in Settings and not confirmed yet
    pending: Option<(String, Vec<u8>)>,
    short_password: bool,
}

pub struct LoginGuard {
    history: Option<PathBuf>,
    devices_file: Option<PathBuf>,
    pass_file: Option<PathBuf>,
    codes_file: Option<PathBuf>,
    guest_file: Option<PathBuf>,
    clock: ClockFn,
    alert: Mutex<Option<AlertFn>>,
    /// one password is checked at a time: many tries at once neither slip past the count nor fill the processor
    checking: Mutex<()>,
    state: Mutex<State>,
}

fn beside(db: &str, ending: &str) -> Option<PathBuf> {
    (db != ":memory:").then(|| Path::new(db).with_extension(ending))
}

pub fn pass_file(db: &str) -> Option<PathBuf> {
    beside(db, "login_pass.json")
}

pub fn codes_file(db: &str) -> Option<PathBuf> {
    let stem = Path::new(db).file_stem()?.to_string_lossy().to_string();
    (db != ":memory:").then(|| dcore::private_files::secrets_dir().join("login_codes").join(format!("{stem}.json")))
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Option<PathBuf>) -> Option<T> {
    serde_json::from_str(&std::fs::read_to_string(path.as_ref()?).ok()?).ok()
}

/// Written beside and moved over, so a crash never leaves half a file.
fn save(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("new");
    dcore::private_files::write_private(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

/// `login-pass`: one login within `minutes` with the password alone; with `codes_off` that login also switches the
/// authenticator codes off (a lost phone).
pub fn write_pass(db: &str, minutes: i64, codes_off: bool, now: f64) -> Result<PathBuf, String> {
    let file = pass_file(db).ok_or("an in-memory desk has no login pass")?;
    let owner = std::fs::metadata(db).map_err(|e| format!("{db}: {e}"))?;
    save(&file, &json!({"until": now as i64 + minutes * 60, "codes_off": codes_off}).to_string()).map_err(|e| format!("{}: {e}", file.display()))?;
    // made with sudo, it still belongs to the desk that has to read it
    #[cfg(unix)]
    {
        use std::os::unix::fs::{chown, MetadataExt};
        chown(&file, Some(owner.uid()), Some(owner.gid())).map_err(|e| format!("{}: {e}", file.display()))?;
    }
    #[cfg(not(unix))]
    let _ = owner;
    Ok(file)
}

fn digest(text: &str) -> String {
    use sha2::Digest;
    util::hex(&sha2::Sha256::digest(text.as_bytes()))
}

/// An IPv6 customer holds a whole /64, so that counts as one address.
fn net_of(ip: Option<IpAddr>) -> Option<IpAddr> {
    ip.map(|ip| match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) & !(u64::MAX as u128)).into()),
        v4 => v4,
    })
}

/// Kilometres between two places on the globe.
pub fn km_between(a: (f64, f64), z: (f64, f64)) -> f64 {
    let (p1, p2) = (a.0.to_radians(), z.0.to_radians());
    let (dp, dl) = ((z.0 - a.0).to_radians(), (z.1 - a.1).to_radians());
    let h = (dp / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    2.0 * 6371.0 * h.sqrt().min(1.0).asin()
}

/// What the browser says it runs on: ("iPhone", "Safari 26"). Browsers don't tell the exact iPhone model, and any program
/// can send any text here.
pub fn device_of(ua: &str, touch: bool) -> (String, String) {
    let after = |mark: &str| -> Option<String> {
        let rest = &ua[ua.find(mark)? + mark.len()..];
        let v: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        (!v.is_empty()).then_some(v)
    };
    let device = if ua.contains("iPhone") {
        "iPhone".to_string()
    } else if ua.contains("iPad") || (ua.contains("Macintosh") && touch) {
        "iPad".to_string()
    } else if ua.contains("Android") {
        let model = ua
            .split(['(', ')'])
            .nth(1)
            .and_then(|inside| inside.split(';').map(str::trim).skip_while(|p| !p.starts_with("Android")).nth(1))
            .map(|m| m.split(" Build/").next().unwrap_or(m).chars().filter(|c| !c.is_control()).take(40).collect::<String>())
            .filter(|m| !m.is_empty() && m != "K" && !m.starts_with("wv") && !m.starts_with("rv:"));
        let kind = if ua.contains("Mobile") { "Android phone" } else { "Android tablet" };
        model.map_or(kind.to_string(), |m| format!("{kind} ({m})"))
    } else if ua.contains("Windows") {
        "Windows computer".to_string()
    } else if ua.contains("Macintosh") {
        "Mac".to_string()
    } else if ua.contains("CrOS") {
        "Chromebook".to_string()
    } else if ua.contains("Linux") {
        "Linux computer".to_string()
    } else {
        "Unknown device".to_string()
    };
    let known = [
        ("Edge", "Edg/"), ("Edge", "EdgA/"), ("Edge", "EdgiOS/"), ("Opera", "OPR/"), ("Samsung Internet", "SamsungBrowser/"),
        ("Firefox", "FxiOS/"), ("Firefox", "Firefox/"), ("Chrome", "CriOS/"), ("Chrome", "Chrome/"),
    ];
    let browser = known
        .iter()
        .find_map(|(name, mark)| after(mark).map(|v| format!("{name} {v}")))
        .or_else(|| (ua.contains("Safari/") || ua.contains("iPhone") || ua.contains("Macintosh")).then(|| after("Version/").map_or("Safari".into(), |v| format!("Safari {v}"))))
        .unwrap_or_else(|| "not a known browser".into());
    (device, browser)
}

fn clip(s: Option<&str>, n: usize) -> Option<String> {
    s.map(|s| s.chars().filter(|c| !c.is_control()).take(n).collect::<String>()).filter(|s: &String| !s.is_empty())
}

/// "26 Dec, 2:55 PM", Indian time.
fn ist(at: i64) -> String {
    chrono::DateTime::from_timestamp(at + 19800, 0).map(|t| t.format("%-d %b, %-I:%M %p").to_string()).unwrap_or_default()
}

fn metres(m: f64) -> String {
    if m < 1000.0 {
        format!("{} m", m.round().max(1.0) as i64)
    } else {
        format!("{} km", dcore::tgfmt::group_in((m / 1000.0).round() as u64))
    }
}

impl LoginGuard {
    /// The guard of the desk on this database, its history read back.
    pub fn open(db: &str) -> LoginGuard {
        Self::with_clock(db, codes_file(db), Box::new(wall))
    }

    pub fn with_clock(db: &str, codes: Option<PathBuf>, clock: ClockFn) -> LoginGuard {
        let mut st = State::default();
        let history = beside(db, "logins.jsonl");
        if let Some(text) = history.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) {
            // a line cut short by a crash is passed over
            st.events = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
            if !text.is_empty() && !text.ends_with('\n') {
                use std::io::Write;
                let _ = std::fs::OpenOptions::new().append(true).open(history.as_ref().unwrap()).and_then(|mut f| f.write_all(b"\n"));
            }
        }
        st.next_id = st.events.iter().map(|e| e.id).max().unwrap_or(0) + 1;
        let devices_file = beside(db, "login_devices.json");
        st.devices = read_json(&devices_file).unwrap_or_default();
        LoginGuard {
            history,
            devices_file,
            pass_file: pass_file(db),
            guest_file: codes.as_ref().map(|c| c.with_extension("guest.json")),
            codes_file: codes,
            clock,
            alert: Mutex::new(None),
            checking: Mutex::new(()),
            state: Mutex::new(st),
        }
    }

    /// Who sends the alerts (the desk's Telegram).
    pub fn on_alert(&self, f: AlertFn) {
        *self.alert.lock() = Some(f);
    }

    fn tell(&self, html: &str) {
        if let Some(f) = &*self.alert.lock() {
            // a notification problem never blocks the login page
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(html)));
        }
    }

    /// A message about a refused try, unless too many went out already.
    fn tell_refused(&self, html: &str) {
        let now = (self.clock)();
        let last = {
            let mut st = self.state.lock();
            while st.alerts.front().is_some_and(|t| now - t >= ALERT_WINDOW) {
                st.alerts.pop_front();
            }
            if st.alerts.len() >= REFUSED_ALERTS {
                if std::mem::replace(&mut st.flooded, true) {
                    return;
                }
                true
            } else {
                st.flooded = false;
                st.alerts.push_back(now);
                false
            }
        };
        if last {
            self.tell(&Card::new("🚨", &b("Many refused logins to your desk"))
                .text("They go on, so the next ones are only listed in Settings > Desk logins. A login that gets in is still told at once.")
                .foot(&ist(now as i64)).html());
        } else {
            self.tell(html);
        }
    }

    // ---- blocks ----------------------------------------------------------------------------------------------------

    fn who(st: &State, token: Option<&str>, ip: Option<IpAddr>) -> (Who, Option<usize>) {
        if let Some(t) = token.filter(|t| !t.is_empty()) {
            let h = digest(t);
            if let Some(i) = st.devices.iter().position(|d| d.hash == h) {
                return (Who::Device(st.devices[i].id.clone()), Some(i));
            }
        }
        (Who::Net(net_of(ip)), None)
    }

    /// Seconds this one still has to wait.
    fn wait(st: &mut State, who: &Who, now: f64) -> f64 {
        for q in [&mut st.strangers, &mut st.guest_wrong] {
            while q.front().is_some_and(|t| now - t >= STRANGER_WINDOW) {
                q.pop_front();
            }
        }
        let own = st.tries.get(who).map_or(0.0, |t| t.until - now);
        let all = match who {
            Who::Net(_) if st.strangers.len() >= STRANGER_TRIES => st.strangers[st.strangers.len() - STRANGER_TRIES] + STRANGER_WINDOW - now,
            Who::Guest(_) if st.guest_wrong.len() >= STRANGER_TRIES => st.guest_wrong[st.guest_wrong.len() - STRANGER_TRIES] + STRANGER_WINDOW - now,
            _ => 0.0,
        };
        own.max(all).max(0.0)
    }

    /// Counts a wrong try: the tries left, or the seconds of the block it starts.
    fn wrong(st: &mut State, who: &Who, from: String, now: f64) -> Result<u32, f64> {
        match who {
            Who::Net(_) => st.strangers.push_back(now),
            Who::Guest(_) => st.guest_wrong.push_back(now),
            Who::Device(_) => {}
        }
        if st.tries.len() >= KEEP_BLOCKS && !st.tries.contains_key(who) {
            st.tries.retain(|_, t| t.until > now);
        }
        let t = st.tries.entry(who.clone()).or_default();
        if now - t.last > LONGEST_BLOCK && t.until <= now {
            *t = Tries::default();
        }
        t.last = now;
        t.from = from;
        t.wrong += 1;
        if t.wrong < MAX_TRIES {
            return Ok(MAX_TRIES - t.wrong);
        }
        let wait = (FIRST_BLOCK * 2f64.powi(t.blocks.min(30) as i32)).min(LONGEST_BLOCK);
        t.wrong = 0;
        t.blocks += 1;
        t.refused = 0;
        t.until = now + wait;
        Err(wait)
    }

    // ---- the login -------------------------------------------------------------------------------------------------

    /// The pass made on the server, while it lasts: Some(true) when it also switches the codes off.
    fn pass_open(&self, now: f64) -> Option<bool> {
        let v = read_json::<Value>(&self.pass_file)?;
        (now < v["until"].as_i64()? as f64).then(|| v["codes_off"].as_bool().unwrap_or(false))
    }

    // ---- the guest -------------------------------------------------------------------------------------------------

    /// The guest there is, switched on or not. One named like the owner (who may have changed names since) is none.
    fn guest(&self, owner: &DeskLogin) -> Option<Guest> {
        read_json::<Guest>(&self.guest_file).filter(|g| !g.username.is_empty() && !g.password_hash.is_empty() && !g.username.eq_ignore_ascii_case(owner.username.trim()))
    }

    fn save_guest(&self, g: &Guest) -> Result<(), String> {
        let f = self.guest_file.as_ref().ok_or("This desk keeps nothing on disk, so it can have no guest.")?;
        save(f, &serde_json::to_string(g).unwrap_or_default()).map_err(|err| {
            log::error!("guest login {}: {err}", f.display());
            "The desk could not save it. Check the server's disk.".to_string()
        })
    }

    /// A try at the guest login: the name and the password only, nothing written down and nobody told.
    fn guest_login(&self, g: &Guest, hours: f64, a: &Attempt, now: f64) -> Answer {
        let who = Who::Guest(net_of(a.ip));
        let wait = || Self::wait(&mut self.state.lock(), &who, now);
        let first = wait();
        if first > 0.0 {
            return Answer::Blocked { wait: first };
        }
        let _one = self.checking.lock();
        let again = wait();
        if again > 0.0 {
            return Answer::Blocked { wait: again };
        }
        if !crate::desk_login::verify_password(a.password, &g.password_hash) {
            return match Self::wrong(&mut self.state.lock(), &who, "The guest login".into(), now) {
                Ok(left) => Answer::Wrong { left },
                Err(wait) => Answer::Blocked { wait },
            };
        }
        let token = new_token(&g.username);
        let mut st = self.state.lock();
        st.tries.remove(&who);
        // looked up again with the sessions held: it may have been switched off, changed or removed while the password was
        // checked, and whoever did that logs out only those who are in by then
        if !read_json::<Guest>(&self.guest_file).is_some_and(|now| now.active && now.password_hash == g.password_hash) {
            return Answer::GuestOff;
        }
        st.sessions.retain(|_, s| s.expires > now);
        let guests: Vec<(i64, String)> = st.sessions.iter().filter(|(_, s)| s.guest).map(|(t, s)| (s.last, t.clone())).collect();
        if guests.len() >= GUESTS_AT_ONCE {
            if let Some((_, oldest)) = guests.into_iter().min() {
                st.sessions.remove(&oldest);
            }
        }
        st.sessions.insert(token.clone(), Session {
            id: util::hex(&util::random_bytes(6)),
            device_id: String::new(),
            device: String::new(),
            browser: String::new(),
            ip: None,
            last_ip: None,
            started: now as i64,
            last: now as i64,
            expires: now + hours * 3600.0,
            guest: true,
        });
        Answer::Guest { token }
    }

    /// One try. `hours` is how long the login lasts.
    pub fn login(&self, login: &DeskLogin, hours: f64, a: &Attempt) -> Answer {
        if let Some(g) = self.guest(login).filter(|g| a.username.trim().eq_ignore_ascii_case(&g.username)) {
            return self.guest_login(&g, hours, a, (self.clock)());
        }
        let now = (self.clock)();
        let made = self.pass_open(now);
        let pass = made.is_some();
        let blocked = |count: bool| {
            let mut st = self.state.lock();
            let (who, _) = Self::who(&st, a.device_token, a.ip);
            let wait = if pass { 0.0 } else { Self::wait(&mut st, &who, now) };
            if wait > 0.0 && count {
                if let Some(t) = st.tries.get_mut(&who) {
                    t.refused += 1;
                }
            }
            (wait > 0.0).then_some(Answer::Blocked { wait })
        };
        if let Some(no) = blocked(true) {
            return no;
        }
        if a.place == Place::NotSent && !pass {
            return Answer::NeedLocation;
        }
        let _one = self.checking.lock();
        if let Some(no) = blocked(true) {
            return no; // others from the same address were wrong while this one waited
        }
        let good = login.check(a.username, a.password);
        let mut e = self.describe(a, now);
        e.other_name = a.username.trim() != login.username;
        if !good {
            return self.refuse(a, e, "wrong_password", now);
        }
        if !matches!(a.place, Place::Fix { .. }) && !pass {
            e.result = "no_location".into();
            let text = Self::card("⛔", "Right password, but no location", &e)
                .text("The desk stayed closed. If this wasn't you, someone knows your password: change it.")
                .foot(&ist(e.at)).html();
            self.write(e);
            self.tell_refused(&text);
            return Answer::NoLocation;
        }
        let codes = read_json::<Codes>(&self.codes_file).filter(|c| c.on);
        let mut trust = false;
        if let (Some(mut c), false) = (codes, pass) {
            let known = {
                let st = self.state.lock();
                Self::who(&st, a.device_token, a.ip).1.is_some_and(|i| st.devices[i].trusted_until as f64 > now)
            };
            if known {
                e.code = Some("remembered".into());
            } else if a.code.trim().is_empty() {
                return self.ask_code(a, e, now);
            } else {
                match c.take(a.code, now) {
                    Some(how) => {
                        e.code = Some(how.into());
                        self.save_codes(&c);
                        trust = a.remember;
                    }
                    None => return self.refuse(a, e, "wrong_code", now),
                }
            }
        }
        if pass {
            e.pass = true;
            if let Some(p) = &self.pass_file {
                if let Err(err) = std::fs::remove_file(p) {
                    log::error!("login pass {}: {err}", p.display()); // it still ends by itself
                }
            }
            if let (Some(true), Some(mut c)) = (made, read_json::<Codes>(&self.codes_file)) {
                c.on = false;
                self.save_codes(&c);
            }
        }
        self.let_in(login, hours, a, e, trust, now)
    }

    fn describe(&self, a: &Attempt, now: f64) -> Event {
        let (device, browser) = device_of(a.user_agent, a.touch);
        let mut e = Event {
            at: now as i64,
            ip: a.ip.map(|ip| ip.to_canonical().to_string()),
            device,
            browser,
            user_agent: clip(Some(a.user_agent), 300).unwrap_or_default(),
            screen: clip(a.screen, 20),
            time_zone: clip(a.time_zone, 40),
            ..Default::default()
        };
        match a.place {
            Place::Fix { lat, lon, accuracy } => {
                // five decimals are about a metre
                let r = |x: f64| (x * 1e5).round() / 1e5;
                (e.lat, e.lon, e.accuracy) = (Some(r(lat)), Some(r(lon)), Some(accuracy.round()));
            }
            Place::Missing(why) => e.no_location = clip(Some(why), 40),
            Place::NotSent => e.no_location = Some("not sent".into()),
        }
        let st = self.state.lock();
        let (_, known) = Self::who(&st, a.device_token, a.ip);
        e.device_id = known.map(|i| st.devices[i].id.clone());
        if let (Some(lat), Some(lon)) = (e.lat, e.lon) {
            let before = st.events.iter().rev().find(|x| x.result == "in" && x.lat.is_some());
            e.km = before.and_then(|x| Some((km_between((x.lat?, x.lon?), (lat, lon)) * 10.0).round() / 10.0));
        }
        e
    }

    fn refuse(&self, a: &Attempt, mut e: Event, result: &str, now: f64) -> Answer {
        let got = {
            let mut st = self.state.lock();
            let (who, _) = Self::who(&st, a.device_token, a.ip);
            Self::wrong(&mut st, &who, format!("{}, {}", e.ip.as_deref().unwrap_or("no address"), e.device), now)
        };
        e.result = result.into();
        e.blocked_for = got.err().map(|s| s as i64);
        let head = if result == "wrong_code" { "Right password, wrong code" } else { "Wrong password on your desk" };
        let mut card = Self::card("⚠️", head, &e);
        if e.other_name {
            card = card.text("The username was wrong too.");
        }
        if result == "wrong_code" {
            card = card.text("If this wasn't you, someone knows your password: change it.");
        }
        if let Err(wait) = got {
            card = card.text(&format!("{MAX_TRIES} wrong tries: blocked for {}.", say(wait)));
        }
        let text = card.foot(&ist(e.at)).html();
        self.write(e);
        self.tell_refused(&text);
        match got {
            Err(wait) => Answer::Blocked { wait },
            Ok(left) if result == "wrong_code" => Answer::WrongCode { left },
            Ok(left) => Answer::Wrong { left },
        }
    }

    fn ask_code(&self, a: &Attempt, mut e: Event, now: f64) -> Answer {
        let first = {
            let mut st = self.state.lock();
            let (who, _) = Self::who(&st, a.device_token, a.ip);
            st.asked.retain(|_, t| now - *t < 600.0);
            st.asked.insert(who, now).is_none()
        };
        if first {
            e.result = "code_asked".into();
            let text = Self::card("🔑", "Right password, waiting for a code", &e)
                .text("If this isn't you, someone knows your password: change it.")
                .foot(&ist(e.at)).html();
            self.write(e);
            self.tell_refused(&text);
        }
        Answer::NeedCode
    }

    fn let_in(&self, login: &DeskLogin, hours: f64, a: &Attempt, mut e: Event, trust: bool, now: f64) -> Answer {
        let token = new_token(&login.username);
        // always a new device cookie: a copied one stops working at its owner's next login
        let device_token = util::b64url_nopad(&util::random_bytes(32));
        {
            let mut st = self.state.lock();
            let (who, known) = Self::who(&st, a.device_token, a.ip);
            st.tries.remove(&who);
            st.asked.remove(&who);
            st.short_password = a.password.chars().count() < GOOD_PASSWORD;
            let i = known.unwrap_or_else(|| {
                e.new_device = true;
                st.devices.push(Device { id: util::hex(&util::random_bytes(4)), ..Default::default() });
                st.devices.len() - 1
            });
            let d = &mut st.devices[i];
            d.hash = digest(&device_token);
            d.last = now as i64;
            if trust {
                d.trusted_until = now as i64 + TRUST_DAYS * 86400;
            }
            let device_id = d.id.clone();
            e.device_id = Some(device_id.clone());
            if st.devices.len() > KEEP_DEVICES {
                st.devices.sort_by_key(|d| d.last);
                st.devices.remove(0);
            }
            self.save_devices(&st.devices);
            st.sessions.retain(|_, s| s.expires > now);
            st.sessions.insert(token.clone(), Session {
                id: util::hex(&util::random_bytes(6)),
                device_id,
                device: e.device.clone(),
                browser: e.browser.clone(),
                ip: e.ip.clone(),
                last_ip: e.ip.clone(),
                started: now as i64,
                last: now as i64,
                expires: now + hours * 3600.0,
                guest: false,
            });
        }
        e.result = "in".into();
        let head = if e.new_device { "Login to your desk from a new device" } else { "Login to your desk" };
        let mut card = Self::card(if e.new_device { "🆕" } else { "✅" }, head, &e);
        if e.pass {
            card = card.text("Let in by the one-time pass made on the server.");
        }
        let saved = self.write(e);
        if !saved {
            card = card.text("It could not be saved in the history: check the server's disk.");
        }
        self.tell(&card.text("Not you? Settings > Desk logins > Log out all devices, then change the password.").foot(&ist(now as i64)).html());
        Answer::In { token, device_token }
    }

    fn card(emoji: &str, head: &str, e: &Event) -> Card {
        let mut c = Card::new(emoji, &b(head)).text(&format!("{}, {}", e.device, e.browser)).text(&format!("IP {}", e.ip.as_deref().unwrap_or("not known")));
        if let (Some(lat), Some(lon)) = (e.lat, e.lon) {
            let far = e.km.map(|km| if km < 1.0 { ", where the last login was".to_string() } else { format!(", {} from the last login", metres(km * 1000.0)) });
            c = c.text(&format!("Location within {}{}", metres(e.accuracy.unwrap_or(0.0)), far.unwrap_or_default())).text(&map_link(lat, lon));
        } else if let Some(why) = &e.no_location {
            c = c.text(&format!("No location ({why})"));
        }
        c
    }

    // ---- what is kept ------------------------------------------------------------------------------------------------

    /// Adds a line to the history; false when the file could not take it.
    fn write(&self, mut e: Event) -> bool {
        let mut st = self.state.lock();
        e.id = st.next_id;
        st.next_id += 1;
        let line = serde_json::to_string(&e).unwrap_or_default();
        st.events.push(e);
        let (ins, all) = (st.events.iter().filter(|e| e.result == "in").count(), st.events.len());
        // refused tries never push a login out of the history
        let prune = ins > KEEP_IN + 500 || all - ins > KEEP_REFUSED + 500;
        if prune {
            let (mut drop_in, mut drop_no) = (ins.saturating_sub(KEEP_IN), (all - ins).saturating_sub(KEEP_REFUSED));
            st.events.retain(|e| {
                let n = if e.result == "in" { &mut drop_in } else { &mut drop_no };
                let gone = *n > 0;
                *n = n.saturating_sub(1);
                !gone
            });
        }
        let Some(file) = &self.history else { return true };
        let done = if prune || !file.exists() {
            let text: String = st.events.iter().filter_map(|e| serde_json::to_string(e).ok()).map(|l| l + "\n").collect();
            save(file, &text)
        } else {
            use std::io::Write;
            std::fs::OpenOptions::new().append(true).open(file).and_then(|mut f| f.write_all(format!("{line}\n").as_bytes()))
        };
        if let Err(err) = &done {
            log::error!("login history {}: {err}", file.display());
        }
        done.is_ok()
    }

    fn save_devices(&self, devices: &[Device]) {
        if let Some(f) = &self.devices_file {
            if let Err(err) = save(f, &serde_json::to_string(devices).unwrap_or_default()) {
                log::error!("login devices {}: {err}", f.display());
            }
        }
    }

    fn save_codes(&self, c: &Codes) -> bool {
        let Some(f) = &self.codes_file else { return false };
        save(f, &serde_json::to_string(c).unwrap_or_default()).map_err(|err| log::error!("login codes {}: {err}", f.display())).is_ok()
    }

    // ---- who is logged in ----------------------------------------------------------------------------------------------

    /// True while this session lasts; notes when and from where it was last used.
    pub fn valid(&self, token: Option<&str>, ip: Option<IpAddr>) -> bool {
        self.who_is(token, ip).is_some()
    }

    /// Whose session this is while it lasts: Some(true) for the guest's, of which no address is noted.
    pub fn who_is(&self, token: Option<&str>, ip: Option<IpAddr>) -> Option<bool> {
        let token = token.filter(|t| !t.is_empty())?;
        let now = (self.clock)();
        let mut st = self.state.lock();
        let s = st.sessions.get_mut(token)?;
        if now >= s.expires {
            st.sessions.remove(token);
            return None;
        }
        s.last = now as i64;
        if let Some(ip) = ip.filter(|_| !s.guest) {
            let ip = ip.to_canonical().to_string();
            if s.last_ip.as_deref() != Some(&ip) {
                s.last_ip = Some(ip);
            }
        }
        Some(s.guest)
    }

    pub fn logout(&self, token: Option<&str>) {
        self.state.lock().sessions.remove(token.unwrap_or(""));
    }

    /// For the login page: whether this visitor is blocked.
    pub fn status(&self, token: Option<&str>, device_token: Option<&str>, ip: Option<IpAddr>) -> Value {
        let logged_in = self.valid(token, ip);
        let now = (self.clock)();
        let pass = self.pass_open(now).is_some();
        let mut st = self.state.lock();
        let (who, _) = Self::who(&st, device_token, ip);
        let wait = if pass { 0.0 } else { Self::wait(&mut st, &who, now) };
        json!({"logged_in": logged_in, "locked": wait > 0.0, "retry_after": dcore::num::py_round(wait, 1),
            "attempts_left": if wait > 0.0 { Value::Null } else { json!(MAX_TRIES - st.tries.get(&who).map_or(0, |t| t.wrong)) }, "guard": true})
    }

    /// The Settings card: who is in, who is blocked, the codes, and a page of the history (newest first).
    pub fn view(&self, login: &DeskLogin, token: Option<&str>, before: Option<u64>, only: Option<&str>, limit: usize) -> Value {
        let now = (self.clock)();
        let guest = self.guest(login);
        let codes = read_json::<Codes>(&self.codes_file);
        let mut st = self.state.lock();
        st.sessions.retain(|_, s| s.expires > now);
        let mut open: Vec<(&String, &Session)> = st.sessions.iter().filter(|x| !x.1.guest).collect();
        let guests: Vec<i64> = st.sessions.values().filter(|s| s.guest).map(|s| s.last).collect();
        open.sort_by_key(|(t, s)| (Some(t.as_str()) != token, -s.last));
        let sessions: Vec<Value> = open.iter().map(|(t, s)| json!({"id": s.id, "this": Some(t.as_str()) == token, "device": s.device, "browser": s.browser,
            "ip": s.ip, "last_ip": s.last_ip, "started": s.started, "last": s.last, "expires": s.expires as i64})).collect();
        let mut blocked: Vec<Value> = st.tries.iter().filter(|(_, t)| t.until > now)
            .map(|(w, t)| json!({"id": block_id(w), "from": t.from, "until": t.until as i64, "refused": t.refused})).collect();
        blocked.sort_by_key(|v| -v["until"].as_i64().unwrap_or(0));
        let want = |e: &&Event| match only {
            Some("in") => e.result == "in",
            Some("refused") => e.result != "in",
            _ => true,
        };
        let mut page: Vec<&Event> = st.events.iter().rev().filter(want).filter(|e| before.is_none_or(|b| e.id < b)).take(limit + 1).collect();
        let more = page.len() > limit;
        page.truncate(limit);
        let ins = st.events.iter().filter(|e| e.result == "in").count();
        let shut = Self::strangers(&st, now);
        json!({
            "now": now as i64,
            "sessions": sessions,
            "blocked": blocked,
            "strangers_until": (shut > 0.0).then_some((now + shut) as i64),
            "events": page,
            "more": more,
            "logins": ins,
            "refused": st.events.len() - ins,
            "since": st.events.first().map(|e| e.at),
            "short_password": st.short_password,
            "codes": codes_view(codes.as_ref()),
            "guest": guest.map(|g| json!({"username": g.username, "active": g.active, "since": g.since, "open": guests.len(), "last": guests.iter().max()})),
        })
    }

    fn strangers(st: &State, now: f64) -> f64 {
        let live = st.strangers.iter().filter(|t| now - **t < STRANGER_WINDOW).count();
        if live < STRANGER_TRIES { 0.0 } else { st.strangers[st.strangers.len() - STRANGER_TRIES] + STRANGER_WINDOW - now }
    }

    /// What the Settings card asks for. `login` checks the password where one is needed.
    pub fn action(&self, login: &DeskLogin, token: Option<&str>, body: &Value) -> Result<Value, String> {
        // the server lets no guest near this; it would get no further here
        if token.is_some_and(|t| self.state.lock().sessions.get(t).is_some_and(|s| s.guest)) {
            return Err("A guest can only look.".into());
        }
        let text = |k: &str| body.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
        match text("action").as_str() {
            "logout" => {
                let id = text("id");
                self.drop_sessions(|_, s| s.id == id);
                Ok(json!({"ok": true}))
            }
            "logout_others" => {
                self.drop_sessions(|t, _| Some(t) != token);
                Ok(json!({"ok": true}))
            }
            "logout_all" => {
                self.drop_sessions(|_, _| true);
                // nobody is remembered either: with codes on, every device is asked again
                let mut st = self.state.lock();
                st.devices.iter_mut().for_each(|d| d.trusted_until = 0);
                self.save_devices(&st.devices);
                Ok(json!({"ok": true}))
            }
            "unblock" => {
                let id = text("id");
                let mut st = self.state.lock();
                st.tries.retain(|w, _| block_id(w) != id);
                Ok(json!({"ok": true}))
            }
            "guest_create" => {
                if self.guest(login).is_some() {
                    return Err("There is a guest already. Change its password, or remove it to make another.".into());
                }
                let username = text("username").to_lowercase();
                guest_name(&username, &login.username, &other_logins())?;
                let password_hash = self.guest_hash(login, body)?;
                let now = (self.clock)();
                // someone still logged in as an older guest is out
                self.drop_sessions(|_, s| s.guest);
                self.save_guest(&Guest { username: username.clone(), password_hash, active: body.get("active").and_then(Value::as_bool).unwrap_or(true), since: now as i64 })?;
                self.tell(&Card::new("👀", &b("A guest account was made"))
                    .text(&format!("{}. It can look at the desk and change nothing. You can switch it off in Settings.", dcore::tgfmt::esc(&username)))
                    .text("If this wasn't you, log out all devices and change your password.")
                    .foot(&ist(now as i64)).html());
                Ok(json!({"ok": true}))
            }
            what @ ("guest_password" | "guest_active") => {
                let mut g = self.guest(login).ok_or("There is no guest account.")?;
                if what == "guest_password" {
                    g.password_hash = self.guest_hash(login, body)?;
                } else {
                    g.active = body.get("on").and_then(Value::as_bool).ok_or("Say whether it is on.")?;
                }
                self.save_guest(&g)?;
                // the old password's guests are out, and so is everyone once it is off
                if what == "guest_password" || !g.active {
                    self.drop_sessions(|_, s| s.guest);
                }
                Ok(json!({"ok": true}))
            }
            "guest_remove" => {
                if let Some(f) = &self.guest_file {
                    if let Err(err) = std::fs::remove_file(f).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }) {
                        log::error!("guest login {}: {err}", f.display());
                        return Err("The desk could not remove it. Check the server's disk.".into());
                    }
                }
                self.drop_sessions(|_, s| s.guest);
                Ok(json!({"ok": true}))
            }
            "codes_setup" => {
                if read_json::<Codes>(&self.codes_file).is_some_and(|c| c.on) {
                    return Err("The codes are on. Switch them off before setting up a new phone.".into());
                }
                self.check_here(token, |_| body.get("password").and_then(Value::as_str).is_some_and(|p| login.check(&login.username, p)), "That password is wrong.")?;
                let secret = util::random_bytes(20);
                let shown = totp::base32(&secret);
                self.state.lock().pending = Some((token.unwrap_or("").into(), secret));
                Ok(json!({"secret": shown, "uri": format!("otpauth://totp/Option%20Desk?secret={shown}&issuer=Option%20Desk")}))
            }
            "codes_confirm" => {
                let secret = self.state.lock().pending.clone().filter(|(t, _)| Some(t.as_str()) == token).map(|(_, s)| s).ok_or("Start the set-up again.")?;
                let mut c = Codes { secret: totp::base32(&secret), ..Default::default() };
                self.check_here(token, |now| c.take(&text("code"), now).is_some(), "That code is wrong or was used already. Wait for the next one, and check that the phone's clock is set automatically.")?;
                // ten characters of base32: 50 random bits each
                let plain: Vec<String> = (0..BACKUP_CODES).map(|_| totp::base32(&util::random_bytes(7))[..10].to_string()).collect();
                c.backup = plain.iter().map(|p| digest(p)).collect();
                if !self.save_codes(&c) {
                    return Err("The desk could not save it. Check the server's disk.".into());
                }
                self.state.lock().pending = None;
                Ok(json!({"backup": plain.iter().map(|p| format!("{}-{}", &p[..5], &p[5..])).collect::<Vec<_>>()}))
            }
            what @ ("codes_on" | "codes_off") => {
                let on = what == "codes_on";
                let mut c = read_json::<Codes>(&self.codes_file).filter(|c| !c.secret.is_empty()).ok_or("Set up the authenticator app first.")?;
                self.check_here(token, |now| c.take(&text("code"), now).is_some(), "That code is wrong or was used already. Wait for the next one.")?;
                c.on = on;
                if !self.save_codes(&c) {
                    return Err("The desk could not save it. Check the server's disk.".into());
                }
                let now = (self.clock)();
                if on {
                    // the device you switch it on from just gave a code
                    let mut st = self.state.lock();
                    let id = token.and_then(|t| st.sessions.get(t)).map(|s| s.device_id.clone());
                    st.devices.iter_mut().for_each(|d| d.trusted_until = if Some(&d.id) == id.as_ref() { now as i64 + TRUST_DAYS * 86400 } else { 0 });
                    self.save_devices(&st.devices);
                }
                self.tell(&Card::new("🔑", &b(if on { "Login codes are on" } else { "Login codes are off" }))
                    .text(if on { "A new device now needs a code from your authenticator app." } else { "A login needs the password and the location only. If this wasn't you, log out all devices and change the password." })
                    .foot(&ist(now as i64)).html());
                Ok(json!({"ok": true}))
            }
            other => Err(format!("unknown action: {other}")),
        }
    }

    /// The hash of the password typed for the guest.
    fn guest_hash(&self, login: &DeskLogin, body: &Value) -> Result<String, String> {
        let password = body.get("password").and_then(Value::as_str).unwrap_or("");
        if password.chars().count() < MIN_PASSWORD_LENGTH {
            return Err(format!("The password needs at least {MIN_PASSWORD_LENGTH} characters."));
        }
        let _one = self.checking.lock();
        if login.check(&login.username, password) {
            return Err("That is your own password. Pick another one for the guest.".into());
        }
        hash_password(password, DEFAULT_ITERATIONS, None)
    }

    /// A password or code typed in Settings, with the same count of wrong tries as a login.
    fn check_here(&self, token: Option<&str>, mut good: impl FnMut(f64) -> bool, wrong: &str) -> Result<(), String> {
        let _one = self.checking.lock();
        let now = (self.clock)();
        let who = {
            let mut st = self.state.lock();
            let (id, from) = token.and_then(|t| st.sessions.get(t)).map(|s| (s.device_id.clone(), s.device.clone())).unwrap_or_default();
            let who = Who::Device(id);
            let wait = Self::wait(&mut st, &who, now);
            if wait > 0.0 {
                return Err(format!("Too many wrong tries. Try again in {}.", say(wait)));
            }
            (who, from)
        };
        if good(now) {
            self.state.lock().tries.remove(&who.0);
            return Ok(());
        }
        match Self::wrong(&mut self.state.lock(), &who.0, who.1, now) {
            Ok(_) => Err(wrong.into()),
            Err(wait) => Err(format!("{wrong} Too many wrong tries: try again in {}.", say(wait))),
        }
    }

    fn drop_sessions(&self, gone: impl Fn(&str, &Session) -> bool) {
        let mut st = self.state.lock();
        let ids: Vec<String> = st.sessions.iter().filter(|(t, s)| gone(t, s)).map(|(_, s)| s.device_id.clone()).collect();
        st.sessions.retain(|t, s| !gone(t, s));
        // a device logged out from Settings gives a code again
        st.devices.iter_mut().filter(|d| ids.contains(&d.id)).for_each(|d| d.trusted_until = 0);
        self.save_devices(&st.devices);
    }
}

/// The usernames of the server's other desks, as far as this one can tell.
fn other_logins() -> Vec<String> {
    let mut v: Vec<String> = std::env::var(OTHER_LOGINS_ENV).unwrap_or_default().split(',').map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
    if let Ok(t) = std::fs::read_to_string(WEB_SERVER_FILE) {
        v.extend(names_in(&t));
    }
    v
}

/// The names a web server's file sends to a desk of their own: `user=NAME` of a login, `desk_session=NAME.` of a cookie.
pub fn names_in(file: &str) -> Vec<String> {
    let file = file.to_lowercase();
    let mut out: Vec<String> = vec![];
    for mark in ["user=", "session="] {
        for (i, _) in file.match_indices(mark) {
            let name: String = file[i + mark.len()..].chars().skip_while(|c| "\"'(^*".contains(*c)).take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
            if name.len() >= 2 && !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}

/// Whether the guest may have this name.
pub fn guest_name(name: &str, owner: &str, others: &[String]) -> Result<(), String> {
    if !(3..=32).contains(&name.len()) || !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-') {
        return Err("The username needs 3 to 32 letters or numbers, with no spaces.".into());
    }
    if name.eq_ignore_ascii_case(owner.trim()) || others.iter().any(|o| o.eq_ignore_ascii_case(name)) {
        return Err("That username is taken. Pick another one.".into());
    }
    Ok(())
}

impl Codes {
    /// Takes a code from the app or an unused backup code: `code` or `backup`. None when it is wrong.
    fn take(&mut self, typed: &str, now: f64) -> Option<&'static str> {
        let t: String = typed.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_uppercase();
        if t.len() == 6 && t.bytes().all(|c| c.is_ascii_digit()) {
            let secret = totp::from_base32(&self.secret).filter(|s| s.len() >= 10)?;
            self.used = totp::matching_step(&secret, &t, now as i64, self.used)?;
            return Some("code");
        }
        let i = self.backup.iter().position(|h| *h == digest(&t))?;
        self.backup.remove(i);
        Some("backup")
    }
}

fn codes_view(c: Option<&Codes>) -> Value {
    match c.filter(|c| !c.secret.is_empty()) {
        None => json!({"state": "none", "days": TRUST_DAYS}),
        Some(c) => json!({"state": if c.on { "on" } else { "off" }, "backup_left": c.backup.len(), "days": TRUST_DAYS}),
    }
}

fn block_id(w: &Who) -> String {
    digest(&format!("{w:?}"))[..12].to_string()
}

pub fn map_link(lat: f64, lon: f64) -> String {
    format!("https://www.google.com/maps?q={lat:.5},{lon:.5}")
}

/// The device token from a Cookie header, if any.
pub fn device_token(cookie: Option<&str>) -> Option<String> {
    cookie.unwrap_or("").split(';').filter_map(|p| p.trim().split_once('=')).find(|(n, v)| *n == DEVICE_COOKIE && !v.is_empty()).map(|(_, v)| v.to_string())
}

/// Only the login reads it, so it goes to `/auth/` alone.
pub fn device_cookie(token: &str, https: bool) -> String {
    format!("{DEVICE_COOKIE}={token}; Path=/auth/; HttpOnly; SameSite=Strict; Max-Age={DEVICE_COOKIE_SECONDS}{}", if https { "; Secure" } else { "" })
}
