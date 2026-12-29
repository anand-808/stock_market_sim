//! What the guest login may ask for, and what it gets to see (`misc::login_guard` has the login itself).
//!
//! A guest looks at the owner's desk and changes nothing. That is kept here, in the server, whatever the page shows:
//!
//! * [`read`] and [`post`] hold the whole list of what a guest may ask: each path with the few query names it may carry. They
//!   write the request again from that list, so nothing else goes on. Everything not on it, every new route too, is refused.
//! * [`scrub`] takes the brokers' login details, files and folders out of an answer.
//! * The same two are applied again by an engine on the other server, which knows a guest by [`HEADER`].
//! * `dcore::guest` is on while the desk works out an answer: nothing is fetched on the owner's turns, saved, told or moved.
//! * [`Shelf`] keeps the last answers for all guests together, and one guest request is worked on at a time, so any number of
//!   them costs about what one does.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{json, Map, Value};

/// Marks a request made for a guest, on its way to an index's engine, and the answer to one.
pub const HEADER: &str = "X-Desk-Guest";
/// A guest's request may hold this many bytes.
pub const MAX_BODY: usize = 64 << 10;
/// Price streams open at once for all guests.
pub const STREAMS: usize = 6;
/// Seconds between two messages of a guest's price stream.
pub const STREAM_EVERY: u64 = 3;
/// How long a guest's request waits for another one to finish.
pub const TURN: Duration = Duration::from_secs(25);

/// The answer to anything a guest may not ask for.
pub fn refusal() -> Value {
    json!({"error": "This is a guest login: it can look at the desk and change nothing.", "guest": true})
}

/// One name a query may carry, and what its value may be.
enum Q {
    Any(&'static str),
    Is(&'static str, &'static [&'static str]),
}
use Q::{Any, Is};

const BOOK: Q = Is("book", &["stocks"]);

/// Every GET under /data/ a guest may make.
fn reads(path: &str) -> Option<&'static [Q]> {
    Some(match path {
        "/data/underlying" | "/data/broker" | "/data/models" | "/data/track_record" | "/data/captures" | "/data/fno_stocks" | "/data/algo" | "/data/portfolio_risk" | "/data/master_manager"
        | "/data/health" | "/data/opening" | "/data/upkeep/days" | "/data/stock_picks" => match path {
            "/data/captures" => &[Any("day")],
            _ => &[],
        },
        // the state of the connection; sync=1 would be the owner's own account at Groww
        "/data/groww" => &[Is("sync", &["0"]), Any("segment"), BOOK],
        "/data/simlab" => &[Any("source_mode"), BOOK],
        "/data/autorun" => &[Any("since")],
        "/data/search" => &[Any("q"), Any("limit")],
        "/data/indices" => &[Is("for", &["simlab"])],
        "/data/quote" => &[Any("code"), BOOK],
        "/data/stored" => &[Any("at")],
        "/data/chart" => &[Any("days"), Any("rule")],
        "/data/instrument_chart" => &[Any("code"), Any("name"), Any("days"), Any("interval"), Any("expiry"), Any("strike"), Any("option_type")],
        "/data/stock_chart" => &[Any("symbol"), Any("code"), Any("name"), Any("range")],
        "/data/stock_chain" => &[Any("symbol"), Any("expiry"), Any("mode"), Any("strikes"), Any("spot"), Any("iv"), Any("step")],
        "/data/index_map" => &[Any("index")],
        "/data/recorder" => &[],
        "/data/recorder/costs" | "/data/recorder/flow" => &[Any("symbol"), Any("days")],
        "/data/recorder/participants" | "/data/recorder/calendar" | "/data/recorder/breakout_plan" | "/data/recorder/movers" => &[Any("days")],
        "/data/recorder/cues" | "/data/recorder/picker" | "/data/recorder/stock_algo" => &[],
        "/data/recorder/predictions" | "/data/recorder/prediction_rows" => {
            &[Any("model"), Any("instrument"), Any("target"), Any("source"), Any("status"), Any("from"), Any("to"), Any("limit"), Any("before")]
        }
        "/data/models/list" | "/data/models/says" => &[],
        "/data/models/one" => &[Any("key")],
        "/data/journal" => &[Any("days"), BOOK],
        "/data/algo/report" => &[Any("sim")],
        "/data/footprint" => &[Any("code"), Any("row"), Any("tf"), Any("count"), Any("ratio")],
        "/data/trades" => &[Any("limit")],
        "/data/coverage" => &[Any("start"), Any("end")],
        _ => return None,
    })
}

/// The request a guest's GET becomes, or None when it is refused.
pub fn read(path: &str, query: &str) -> Option<String> {
    let allowed = reads(path)?;
    let mut seen: Vec<&str> = vec![];
    let mut out = path.to_string();
    for part in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = part.split_once('=').unwrap_or((part, ""));
        // a name twice, or one written another way (%62ook), would be read differently further on
        if seen.contains(&k) || v.contains([';', ' ', '\r', '\n']) {
            return None;
        }
        let ok = allowed.iter().any(|q| match q {
            Any(n) => *n == k,
            Is(n, values) => *n == k && values.contains(&v),
        });
        if !ok {
            return None;
        }
        out.push(if seen.is_empty() { '?' } else { '&' });
        out.push_str(k);
        out.push('=');
        out.push_str(v);
        seen.push(k);
    }
    Some(out)
}

/// The body a guest's POST becomes, or None when it is refused. The few reads that are sent as one: the market view, and a
/// day of the opening model with its errors.
pub fn post(path: &str, query: &str, body: &Value) -> Option<Value> {
    if !query.is_empty() {
        return None;
    }
    let b = body.as_object()?;
    match path {
        "/data/view" => Some(view(b)),
        "/data/opening" => match b.get("action").and_then(Value::as_str) {
            Some("batch") => Some(json!({"action": "batch", "batch_id": b.get("batch_id")?.as_i64()?})),
            Some("errors") => Some(json!({"action": "errors"})),
            _ => None,
        },
        _ => None,
    }
}

/// The market view as a guest may ask for it: what is worked out for this one answer. What would set the desk's risk limits,
/// exit rules, trade generator, headlines or practice market, or place a trade there, is left out.
fn view(b: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    for k in ["settings", "templates", "custom", "after_days", "edge_window_days", "carry_sessions", "evaluate", "picker", "chain_expiry", "strategy_expiry"] {
        if let Some(v) = b.get(k) {
            out.insert(k.into(), v.clone());
        }
    }
    let asked = b.get("source").and_then(Value::as_object);
    let mode = asked.and_then(|s| s.get("mode")).and_then(Value::as_str).filter(|m| ["live", "stored", "synthetic"].contains(m)).unwrap_or("synthetic");
    let mut source = Map::new();
    source.insert("mode".into(), json!(mode));
    if mode == "stored" {
        source.insert("at".into(), asked.and_then(|s| s.get("at")).filter(|v| v.is_string()).cloned().unwrap_or(Value::Null));
    } else {
        source.insert("action".into(), json!("none"));
    }
    out.insert("source".into(), Value::Object(source));
    Value::Object(out)
}

/// How long an answer stands for every guest.
pub fn fresh(target: &str) -> Duration {
    let path = target.split('?').next().unwrap_or(target);
    Duration::from_secs(match path {
        "/data/view" => 5,
        "/data/simlab" | "/data/quote" => 3,
        "/data/stock_chain" | "/data/stock_chart" | "/data/algo" | "/data/broker" | "/data/groww" | "/data/health" => 15,
        "/data/search" | "/data/instrument_chart" | "/data/captures" | "/data/coverage" | "/data/upkeep/days" => 60,
        "/data/track_record" | "/data/fno_stocks" | "/data/models/list" | "/data/models/one" | "/data/algo/report" => 120,
        "/data/underlying" => 300,
        p if p.starts_with("/data/recorder") => 30,
        _ => 8,
    })
}

// ---- what is taken out ------------------------------------------------------------------------------------------

/// All a guest sees of a broker's connection: whether it works.
const BROKER: [&str; 15] = [
    "broker", "label", "connected", "stream_active", "token_status", "token_present", "last_tick_at", "subscribed_count", "instruments_loaded", "implemented", "live_orders", "daily_token_expiry", "paper",
    "segment", "name",
];

/// Names that hold a secret, an account or a place on the server, wherever they stand.
const NEVER: [&str; 24] = [
    "token_masked", "token", "access_token", "api_key", "api_secret", "has_api_key", "secret", "password", "password_hash", "credentials", "token_set_at", "token_expires_at", "token_shared", "chat", "chat_id",
    "chat_name", "bot", "ip", "last_ip", "db", "db_path", "shared_dir", "account", "user_id",
];

/// Takes out what a guest may not see. `error` texts and notes may name a file on the server: those names go too.
pub fn scrub(v: &mut Value) {
    match v {
        Value::Object(m) => {
            if m.contains_key("token_status") {
                m.retain(|k, _| BROKER.contains(&k.as_str()));
                // the page reads these two of every broker
                m.insert("token_masked".into(), json!(""));
                m.insert("last_error".into(), Value::Null);
                return;
            }
            m.retain(|k, _| !NEVER.contains(&k.as_str()));
            m.values_mut().for_each(scrub);
        }
        Value::Array(a) => a.iter_mut().for_each(scrub),
        Value::String(s) if s.contains(['/', '\\', '@']) || s.matches('.').count() >= 3 => {
            if let Some(clean) = without_places(s) {
                *s = clean;
            }
        }
        _ => {}
    }
}

/// The text with every file path, server address and mail address in it replaced; None when it has none.
fn without_places(s: &str) -> Option<String> {
    let mut changed = false;
    let out: Vec<String> = s
        .split(' ')
        .map(|w| {
            let bare = w.trim_matches(|c: char| "()[]{}<>,;:'\"`.".contains(c));
            let is_path = (bare.starts_with('/') || bare.starts_with("~/") || bare.get(1..3) == Some(":\\")) && bare.len() > 1 && bare.chars().skip(1).any(|c| c.is_alphabetic());
            let host = bare.rsplit("://").next().unwrap_or(bare).split(['/', ':']).next().unwrap_or("");
            let is_ip = host.split('.').count() == 4 && host.split('.').all(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()));
            let is_mail = bare.split_once('@').is_some_and(|(a, b)| !a.is_empty() && b.contains('.'));
            if is_path || is_ip || is_mail {
                changed = true;
                return w.replacen(bare, if is_path { "a file on the server" } else { "(left out)" }, 1);
            }
            w.to_string()
        })
        .collect();
    changed.then(|| out.join(" "))
}

// ---- the shared answers -------------------------------------------------------------------------------------------

/// An answer as it goes out.
#[derive(Clone, Debug)]
pub struct Answer {
    pub status: u16,
    pub gzip: bool,
    pub body: Arc<Vec<u8>>,
}

struct Kept {
    at: Instant,
    used: Instant,
    answer: Answer,
}

/// The last answers, shared by every guest.
#[derive(Default)]
pub struct Shelf {
    kept: Mutex<HashMap<String, Kept>>,
    /// held by the one guest request being worked on: here, and at an index's engine (one that hangs holds up only its own)
    pub turn: [Mutex<()>; 2],
    pub streams: std::sync::atomic::AtomicUsize,
    /// the newest message of the guests' price stream
    pub message: Mutex<Option<(Instant, Arc<Vec<u8>>)>>,
}

const KEEP: usize = 60;
const KEEP_BYTES: usize = 4 << 20;
/// An answer this old is not shown any more, even when no new one can be had.
const OLDEST: Duration = Duration::from_secs(1800);

impl Shelf {
    /// The answer kept for this request, when it is no older than `age`.
    pub fn get(&self, key: &str, age: Duration) -> Option<Answer> {
        let mut m = self.kept.lock();
        let k = m.get_mut(key).filter(|k| k.at.elapsed() < age)?;
        k.used = Instant::now();
        Some(k.answer.clone())
    }

    /// The last good answer however old, for when a new one can't be had now.
    pub fn last(&self, key: &str) -> Option<Answer> {
        self.get(key, OLDEST)
    }

    pub fn put(&self, key: String, answer: Answer) {
        let mut m = self.kept.lock();
        let now = Instant::now();
        m.retain(|_, k| k.at.elapsed() < OLDEST);
        m.insert(key, Kept { at: now, used: now, answer });
        while m.len() > KEEP || (m.len() > 1 && m.values().map(|k| k.answer.body.len()).sum::<usize>() > KEEP_BYTES) {
            let Some(old) = m.iter().min_by_key(|(_, k)| k.used).map(|(k, _)| k.clone()) else { break };
            m.remove(&old);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_listed_reads_with_listed_names() {
        assert_eq!(read("/data/simlab", "source_mode=live"), Some("/data/simlab?source_mode=live".into()));
        assert_eq!(read("/data/simlab", ""), Some("/data/simlab".into()));
        assert_eq!(read("/data/groww", "sync=0&segment=FNO"), Some("/data/groww?sync=0&segment=FNO".into()));
        for (p, q) in [
            ("/data/groww", "sync=1"), ("/data/groww", "sync=0&sync=1"), ("/data/groww", "%73ync=1"), ("/data/groww", "sync=0;sync=1"), ("/data/synthetic", ""), ("/data/synthetic", "reset=1"),
            ("/data/stock_picks", "refresh=1"), ("/data/export", ""), ("/data/notify", ""), ("/data/upkeep/login", ""), ("/data/upkeep/backup", ""), ("/data/upkeep/real", ""), ("/data/upkeep/gaps", ""),
            ("/data/models/here", ""), ("/data/simlab", "book=fno"), ("/data/simlab", "book=stocks&book=x"), ("/data/view", ""), ("/data/", ""), ("/data/algo/", ""), ("/DATA/algo", ""), ("/data//algo", ""),
            ("/auth/logins", ""), ("/data/stream", ""),
        ] {
            assert_eq!(read(p, q), None, "{p}?{q}");
        }
    }

    #[test]
    fn the_view_keeps_what_is_worked_out_for_it_alone() {
        let all = json!({"settings": {"unit_multiple": 65}, "chain_expiry": "2026-12-31", "risk_limits": {"max_trades": 9}, "exit_manager": {"on": true}, "generator": {"sizing": "x", "show": true},
            "news": {"headline": "x"}, "simulator": {"action": "exit_all"}, "source": {"mode": "synthetic", "action": "reset", "seed": 3, "market": {"spot": 1}}});
        assert_eq!(post("/data/view", "", &all).unwrap(), json!({"settings": {"unit_multiple": 65}, "chain_expiry": "2026-12-31", "source": {"mode": "synthetic", "action": "none"}}));
        let live = post("/data/view", "", &json!({"source": {"mode": "live", "action": "refresh"}})).unwrap();
        assert_eq!(live, json!({"source": {"mode": "live", "action": "none"}}));
        assert_eq!(post("/data/view", "", &json!({"source": "live"})).unwrap()["source"]["mode"], "synthetic");
        for (p, b) in [
            ("/data/simlab", json!({"action": "state"})), ("/data/watch", json!({"action": "refresh"})), ("/data/opening", json!({"action": "fetch"})), ("/data/opening", json!({"action": "rescore", "batch_id": 1})),
            ("/data/opening", json!({"action": "batch", "batch_id": "1"})), ("/data/view", json!([])),
        ] {
            assert_eq!(post(p, "", &b), None, "{p} {b}");
        }
        assert_eq!(post("/data/opening", "", &json!({"action": "batch", "batch_id": 4, "x": 1})), Some(json!({"action": "batch", "batch_id": 4})));
        assert_eq!(post("/data/view", "x=1", &json!({})), None);
    }

    #[test]
    fn secrets_and_places_go() {
        let mut v = json!({
            "broker": {"broker": "indstocks", "status": {"broker": "indstocks", "token_status": "active", "token_masked": "••••abcdef", "token_expires_at": "x", "last_error": "HTTP 401 at /user", "connected": true}},
            "status": {"token_status": "missing", "has_api_key": true, "live_orders": false}, "db": "/opt/x/desk.db", "needs_token": true,
            "events": [{"text": "the broker token in /opt/desk/.config/broker.json changed (entered on the other desk); reconnecting"}, {"text": "server 10.0.0.12:8771 did not answer"}],
            "rows": [{"what": "CE/PE at 25,000", "url": "https://www.nseindia.com/a", "pct": "1.2.3"}]
        });
        scrub(&mut v);
        let t = v.to_string();
        for gone in ["abcdef", "/opt", "10.0.0.12", "has_api_key", "token_expires_at", "/user", "desk.db"] {
            assert!(!t.contains(gone), "{gone}: {t}");
        }
        assert_eq!(v["broker"]["status"]["connected"], true);
        assert_eq!(v["needs_token"], true);
        assert_eq!(v["events"][0]["text"], "the broker token in a file on the server changed (entered on the other desk); reconnecting");
        assert_eq!(v["rows"], json!([{"what": "CE/PE at 25,000", "url": "https://www.nseindia.com/a", "pct": "1.2.3"}]));
    }

    #[test]
    fn the_shelf_stays_small() {
        let s = Shelf::default();
        let a = |n: usize| Answer { status: 200, gzip: false, body: Arc::new(vec![0; n]) };
        for i in 0..200 {
            s.put(format!("k{i}"), a(100));
        }
        assert_eq!(s.kept.lock().len(), KEEP);
        assert!(s.get("k199", Duration::from_secs(5)).is_some() && s.last("k0").is_none());
        for i in 0..20 {
            s.put(format!("big{i}"), a(1 << 20));
        }
        assert!(s.kept.lock().values().map(|k| k.answer.body.len()).sum::<usize>() <= KEEP_BYTES);
        assert!(s.get("big19", Duration::ZERO).is_none() && s.last("big19").is_some());
    }
}
