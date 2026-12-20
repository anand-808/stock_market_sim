//! The exit guard: SL and target exits for live SimLab positions, in a process of its own (exit_guard.py).
//!
//! The desk (web server) and the guard share the desk's SQLite file:
//!
//! * The desk publishes the exit book on every beat: each open live position's legs, SL, target, trailing state and
//!   levels_version (`SimulationSession::guard_book`), plus its own heartbeat.
//! * The guard, every `beat` seconds during market hours, fetches the option chain from the broker the desk is
//!   connected to (the same private broker file), values each position at the legs' mid prices, trails the SL with
//!   the desk's rule (`simlab::trail_levels`) and, when the SL or target is hit, records an exit with the prices in
//!   exit_events. Its heartbeat lists the positions it priced and checked, with their version.
//! * The desk applies recorded exits on its next beat (`SimulationSession::apply_guard_exit`), and also after a
//!   restart. An exit is dropped if the trader changed that position after the guard's check.
//! * Only positions the guard checked in the last GUARD_FRESH_SECONDS at their current version are left to it.
//!   Anything else the desk exits itself, as before. So a position is never unwatched, and never exited twice.
//!
//! Paper only, like SimLab: nothing is sent to a broker. This module is the library; a small binary can wrap
//! [`run_main`]. The feed factory, the clocks (`now_local`, `time.time`, `time.monotonic`), the sleep and the
//! notifier are injectable.

use crate::simlab::{hit_note, level_hit, trail_levels_since};
use crate::util::Clock;
use dcore::clock::{dt_iso_seconds, is_operating_day, now_local, parse_date, parse_dt, session_bounds, Dt, Holidays};
use dcore::config::Settings;
use dcore::model::{finite, ChainFrame, Kind};
use dcore::num::{py_max, py_round};
use dcore::pyjson::{fnum, py_dumps, py_dumps_sorted};
use feeds::feeds::{create_broker_feed, BrokerError, BrokerFeed, IndstocksOptions};
use indexmap::{IndexMap, IndexSet};
use quant::util::fmt_f;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

pub const GUARD: &str = "exit_guard";
pub const DESK: &str = "desk";
pub const GUARD_BEAT_SECONDS: f64 = 15.0;
/// a guard check older than this no longer counts: the desk exits itself
pub const GUARD_FRESH_SECONDS: f64 = 45.0;
/// the desk is taken as down after this: the guard sends the alert itself
pub const DESK_FRESH_SECONDS: f64 = 60.0;

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS exit_book (
    trade_id TEXT PRIMARY KEY,
    version INTEGER NOT NULL,
    payload TEXT NOT NULL,
    updated_ts TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS exit_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    trade_id TEXT NOT NULL,
    version INTEGER NOT NULL,
    payload TEXT NOT NULL,
    created_ts TEXT NOT NULL,
    applied_ts TEXT,
    outcome TEXT
);
CREATE INDEX IF NOT EXISTS exit_events_pending ON exit_events (applied_ts);
CREATE TABLE IF NOT EXISTS process_heartbeats (
    name TEXT PRIMARY KEY,
    ts TEXT NOT NULL,
    wall REAL NOT NULL,
    pid INTEGER,
    status TEXT,
    detail TEXT
);
";

pub type GuardResultT<T> = Result<T, String>;

fn sql(e: rusqlite::Error) -> String {
    e.to_string()
}

/// `time.time()`.
pub fn wall_time() -> f64 {
    dcore::clock::wall_time()
}

pub fn connect(db_path: &str) -> GuardResultT<Connection> {
    let conn = dcore::backends::open_sqlite(db_path).map_err(sql)?;
    conn.execute_batch("PRAGMA busy_timeout=5000").map_err(sql)?;
    conn.execute_batch(SCHEMA).map_err(sql)?;
    Ok(conn)
}

// ---- heartbeats ---------------------------------------------------------------------------------------------------

/// Upsert a process heartbeat (`wall` is `time.time()` of the beat).
pub fn beat(conn: &Connection, name: &str, status: &str, detail: Option<&Value>, now: &Dt, wall: f64) -> GuardResultT<()> {
    let detail = py_dumps(detail.unwrap_or(&json!({})), None);
    conn.execute(
        "INSERT INTO process_heartbeats (name, ts, wall, pid, status, detail) VALUES (?, ?, ?, ?, ?, ?) \
         ON CONFLICT(name) DO UPDATE SET ts=excluded.ts, wall=excluded.wall, pid=excluded.pid, \
         status=excluded.status, detail=excluded.detail",
        params![name, dt_iso_seconds(now), wall, std::process::id() as i64, status, detail],
    )
    .map_err(sql)?;
    Ok(())
}

/// One process heartbeat as stored, with its age at `wall_now`.
#[derive(Clone, Debug, PartialEq)]
pub struct Heartbeat {
    pub name: String,
    pub ts: String,
    pub wall: f64,
    pub pid: Option<i64>,
    pub status: Option<String>,
    pub detail: Value,
    pub age: f64,
}

impl Heartbeat {
    pub fn to_json(&self) -> Value {
        json!({"name": self.name, "ts": self.ts, "wall": fnum(self.wall), "pid": self.pid, "status": self.status,
               "detail": self.detail, "age": fnum(self.age)})
    }
}

pub fn heartbeat(conn: &Connection, name: &str, wall_now: f64) -> GuardResultT<Option<Heartbeat>> {
    let row = conn
        .query_row("SELECT name, ts, wall, pid, status, detail FROM process_heartbeats WHERE name = ?", [name], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, f64>(2)?,
                r.get::<_, Option<i64>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
            ))
        })
        .optional()
        .map_err(sql)?;
    let Some((name, ts, wall, pid, status, detail)) = row else { return Ok(None) };
    let text = detail.filter(|d| !d.is_empty()).unwrap_or_else(|| "{}".into());
    let detail: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    Ok(Some(Heartbeat { name, ts, wall, pid, status, detail, age: py_max(0.0, wall_now - wall) }))
}

/// {trade_id: version} the guard priced and checked within `fresh` seconds; {} when it is not running.
pub fn guard_watching(conn: &Connection, fresh: f64, wall_now: f64) -> GuardResultT<IndexMap<String, i64>> {
    let Some(hb) = heartbeat(conn, GUARD, wall_now)? else { return Ok(IndexMap::new()) };
    if hb.age > fresh {
        return Ok(IndexMap::new());
    }
    let mut out = IndexMap::new();
    if let Some(Value::Object(m)) = hb.detail.get("watching") {
        for (k, v) in m {
            out.insert(k.clone(), crate::util::py_int_v(v)?);
        }
    }
    Ok(out)
}

// ---- the book (desk -> guard) ---------------------------------------------------------------------------------------

/// Replace the exit book with `book` when it changed. Returns true when it was written.
pub fn publish_book(conn: &mut Connection, book: &[Value], now: &Dt) -> GuardResultT<bool> {
    let mut want: IndexMap<String, String> = IndexMap::new();
    for p in book {
        want.insert(crate::util::py_str_v(&p["trade_id"]), py_dumps_sorted(p));
    }
    let mut have: IndexMap<String, String> = IndexMap::new();
    {
        let mut stmt = conn.prepare("SELECT trade_id, payload FROM exit_book").map_err(sql)?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map_err(sql)?;
        for row in rows {
            let (t, p) = row.map_err(sql)?;
            have.insert(t, p);
        }
    }
    let same = want.len() == have.len() && want.iter().all(|(k, v)| have.get(k) == Some(v));
    if same {
        return Ok(false);
    }
    let tx = conn.transaction().map_err(sql)?;
    tx.execute("DELETE FROM exit_book", []).map_err(sql)?;
    {
        let mut stmt = tx.prepare("INSERT INTO exit_book (trade_id, version, payload, updated_ts) VALUES (?, ?, ?, ?)").map_err(sql)?;
        let stamp = dt_iso_seconds(now);
        for (t, p) in &want {
            let v: Value = serde_json::from_str(p).map_err(|e| e.to_string())?;
            stmt.execute(params![t, v["version"].as_i64(), p, stamp]).map_err(sql)?;
        }
    }
    tx.commit().map_err(sql)?;
    Ok(true)
}

pub fn read_book(conn: &Connection) -> GuardResultT<Vec<Value>> {
    let mut stmt = conn.prepare("SELECT payload FROM exit_book ORDER BY trade_id").map_err(sql)?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(sql)?;
    let mut out = vec![];
    for r in rows {
        out.push(serde_json::from_str(&r.map_err(sql)?).map_err(|e| e.to_string())?);
    }
    Ok(out)
}

// ---- exit events (guard -> desk) ------------------------------------------------------------------------------------

pub fn record_exit(conn: &Connection, event: &Value, now: &Dt) -> GuardResultT<i64> {
    let version = crate::util::py_int_v(&event["version"])?;
    conn.execute(
        "INSERT INTO exit_events (trade_id, version, payload, created_ts) VALUES (?, ?, ?, ?)",
        params![crate::util::py_str_v(&event["trade_id"]), version, py_dumps(event, None), dt_iso_seconds(now)],
    )
    .map_err(sql)?;
    Ok(conn.last_insert_rowid())
}

/// The exits not applied yet, oldest first, each with its "event_id".
pub fn pending_exits(conn: &Connection) -> GuardResultT<Vec<Value>> {
    let mut stmt = conn.prepare("SELECT id, payload FROM exit_events WHERE applied_ts IS NULL ORDER BY id").map_err(sql)?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))).map_err(sql)?;
    let mut out = vec![];
    for r in rows {
        let (id, payload) = r.map_err(sql)?;
        let mut v: Value = serde_json::from_str(&payload).map_err(|e| e.to_string())?;
        if let Value::Object(m) = &mut v {
            m.insert("event_id".into(), json!(id));
        }
        out.push(v);
    }
    Ok(out)
}

pub fn mark_applied(conn: &Connection, event_id: i64, outcome: &str, now: &Dt) -> GuardResultT<()> {
    conn.execute(
        "UPDATE exit_events SET applied_ts = ?, outcome = ? WHERE id = ?",
        params![dt_iso_seconds(now), outcome, event_id],
    )
    .map_err(sql)?;
    Ok(())
}

// ---- the guard ------------------------------------------------------------------------------------------------------

/// (P and L, {leg_id: mid}) at the frame's mid prices; P and L None when an open leg has no usable quote.
pub fn value_position(pos: &Value, frame: &ChainFrame) -> GuardResultT<(Option<f64>, IndexMap<String, f64>)> {
    use crate::util::{py_float_v, py_int_v, py_str_v};
    let mut prices = IndexMap::new();
    let mut pnl = match pos.get("realized_gd") {
        Some(v) if dcore::pyjson::truthy(v) => py_float_v(v)?,
        _ => 0.0,
    };
    let empty = vec![];
    let legs = pos["legs"].as_array().unwrap_or(&empty);
    for leg in legs {
        let expiry = parse_date(&py_str_v(&leg["expiry"])).ok_or_else(|| format!("Invalid isoformat string: {}", leg["expiry"]))?;
        let kind = Kind::from_value(&leg["kind"])?;
        let row = frame.lookup(expiry, py_float_v(&leg["strike"])?, kind);
        let mid = row.map(|r| r.mid()).unwrap_or(f64::NAN);
        if !(finite(mid) && mid > 0.0) {
            return Ok((None, IndexMap::new()));
        }
        prices.insert(py_str_v(&leg["leg_id"]), py_round(mid, 2));
        let qty = py_int_v(&leg["side"])? * py_int_v(&leg["units"])? * py_int_v(&pos["multiple"])?;
        pnl += qty as f64 * (mid - py_float_v(&leg["entry"])?);
    }
    Ok((Some(pnl), prices))
}

/// Why a price fetch (or building the feed) failed: the Python class name and the message.
#[derive(Clone, Debug, PartialEq)]
pub struct GuardError {
    pub class_name: String,
    pub message: String,
}

impl GuardError {
    pub fn new(class_name: &str, message: &str) -> GuardError {
        GuardError { class_name: class_name.into(), message: message.into() }
    }
}

impl From<BrokerError> for GuardError {
    fn from(e: BrokerError) -> GuardError {
        GuardError::new(e.class_name(), e.message())
    }
}

/// The broker feed as the guard uses it.
pub trait GuardFeed: Send {
    fn fetch_frame(&mut self, now: &Dt) -> Result<ChainFrame, GuardError>;
    /// `getattr(feed, "is_token_expired", None) and feed.is_token_expired()`
    fn is_token_expired(&self) -> bool {
        false
    }
    fn close(&self) {}
}

/// A [`BrokerFeed`] as a guard feed.
pub struct BrokerGuardFeed(pub Box<dyn BrokerFeed>);

impl GuardFeed for BrokerGuardFeed {
    fn fetch_frame(&mut self, now: &Dt) -> Result<ChainFrame, GuardError> {
        self.0.fetch_frame(now).map_err(Into::into)
    }
    fn is_token_expired(&self) -> bool {
        self.0.as_indstocks().is_some_and(|f| f.is_token_expired(None))
    }
    fn close(&self) {
        self.0.close();
    }
}

/// `feed_factory(broker, credentials=, cfg=, token_set_at=)`.
pub type FeedFactory = Arc<dyn Fn(&str, &Map<String, Value>, &Settings, Option<Dt>) -> Result<Box<dyn GuardFeed>, GuardError> + Send + Sync>;

/// The default factory: `create_broker_feed`.
pub fn default_feed_factory() -> FeedFactory {
    Arc::new(|broker, creds, cfg, token_set_at| {
        let opts = IndstocksOptions { token_set_at, cfg: cfg.clone(), ..Default::default() };
        let feed = create_broker_feed(broker, Some(creds), cfg, opts)?;
        Ok(Box::new(BrokerGuardFeed(feed)) as Box<dyn GuardFeed>)
    })
}

/// Where the guard's alerts go when the desk is down.
pub trait GuardNotifier: Send {
    fn notify(&self, category: &str, text: &str) -> Result<(), String>;
    fn close(&self, _timeout: f64) {}
}

impl GuardNotifier for misc::notify::Notifier {
    fn notify(&self, category: &str, text: &str) -> Result<(), String> {
        misc::notify::Notifier::notify(self, category, text, None, None).map(|_| ())
    }
    fn close(&self, timeout: f64) {
        misc::notify::Notifier::close(self, timeout)
    }
}

/// What one check found.
#[derive(Clone, Debug, PartialEq)]
pub struct GuardResult {
    /// "idle" | "closed" | "no_feed" | "watching"
    pub status: String,
    pub watching: IndexMap<String, i64>,
    pub exits: Vec<Value>,
}

impl GuardResult {
    fn quiet(status: &str) -> GuardResult {
        GuardResult { status: status.into(), watching: IndexMap::new(), exits: vec![] }
    }

    pub fn to_json(&self) -> Value {
        json!({"status": self.status, "watching": ints_json(&self.watching), "exits": self.exits})
    }
}

/// `time.time()`, `time.monotonic()` and `time.sleep` of the guard (tests pin them).
#[derive(Clone)]
pub struct GuardClocks {
    pub now: Option<Clock>,
    pub wall: Arc<dyn Fn() -> f64 + Send + Sync>,
    pub monotonic: Arc<dyn Fn() -> f64 + Send + Sync>,
    pub sleep: Arc<dyn Fn(f64) + Send + Sync>,
}

impl Default for GuardClocks {
    fn default() -> Self {
        GuardClocks {
            now: None,
            wall: Arc::new(wall_time),
            monotonic: Arc::new(dcore::clock::monotonic),
            sleep: Arc::new(|s| std::thread::sleep(std::time::Duration::from_secs_f64(s.max(0.0)))),
        }
    }
}

/// One check per `run_once`; `run` loops. `feed_factory` builds the feed from the desk's broker file (re-read when
/// the desk saves a new token).
pub struct ExitGuard {
    pub db_path: String,
    pub cfg: Settings,
    pub conn: Connection,
    pub feed_factory: FeedFactory,
    pub broker_path: Option<PathBuf>,
    pub notifier: Option<Box<dyn GuardNotifier>>,
    pub feed: Option<Box<dyn GuardFeed>>,
    broker_stamp: Option<f64>,
    /// (trade, version) -> (peak, sl) seen here
    pub peaks: IndexMap<(String, i64), (f64, f64)>,
    pub exited: HashSet<(String, i64)>,
    pub last_status: String,
    pub clocks: GuardClocks,
}

/// The optional parts of `ExitGuard(...)`.
#[derive(Default)]
pub struct GuardOptions {
    pub feed_factory: Option<FeedFactory>,
    pub broker_path: Option<PathBuf>,
    pub notifier: Option<Box<dyn GuardNotifier>>,
    pub clocks: GuardClocks,
}

impl ExitGuard {
    pub fn new(db_path: &str, cfg: &Settings, o: GuardOptions) -> GuardResultT<ExitGuard> {
        Ok(ExitGuard {
            db_path: db_path.to_string(),
            cfg: cfg.clone(),
            conn: connect(db_path)?,
            feed_factory: o.feed_factory.unwrap_or_else(default_feed_factory),
            broker_path: o.broker_path.or_else(|| dcore::private_files::broker_file(db_path, "broker")),
            notifier: o.notifier,
            feed: None,
            broker_stamp: None,
            peaks: IndexMap::new(),
            exited: HashSet::new(),
            last_status: String::new(),
            clocks: o.clocks,
        })
    }

    fn now(&self) -> Dt {
        match &self.clocks.now {
            Some(c) => c(),
            None => now_local(&self.cfg),
        }
    }

    pub fn close(self) {
        if let Some(f) = &self.feed {
            f.close();
        }
    }

    fn ensure_feed(&mut self) -> Result<bool, GuardError> {
        let path = self.broker_path.clone();
        let stamp = path.as_ref().and_then(|p| std::fs::metadata(p).ok()).and_then(|m| m.modified().ok()).map(|t| {
            t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
        });
        if self.feed.is_some() && stamp == self.broker_stamp {
            return Ok(true);
        }
        if let Some(f) = self.feed.take() {
            f.close();
        }
        self.broker_stamp = stamp;
        let (Some(_), Some(path)) = (stamp, path) else { return Ok(false) };
        let text = std::fs::read_to_string(&path).map_err(|e| GuardError::new("OSError", &e.to_string()))?;
        let saved: Value = serde_json::from_str(&text).map_err(|e| GuardError::new("JSONDecodeError", &e.to_string()))?;
        let broker = saved.get("broker").filter(|v| dcore::pyjson::truthy(v)).map(crate::util::py_str_v);
        let creds = match saved.get("credentials") {
            Some(Value::Object(m)) if !m.is_empty() => Some(m.clone()),
            _ => None,
        };
        let (Some(broker), Some(creds)) = (broker, creds) else { return Ok(false) };
        let token_set_at = match saved.get("token_set_at") {
            Some(Value::String(s)) if !s.is_empty() => {
                Some(parse_dt(s, &self.cfg).ok_or_else(|| GuardError::new("ValueError", &format!("Invalid isoformat string: {s:?}")))?)
            }
            _ => None,
        };
        self.feed = Some((self.feed_factory)(&broker, &creds, &self.cfg, token_set_at)?);
        Ok(true)
    }

    fn beat(&mut self, now: &Dt, status: &str, watching: Option<&IndexMap<String, i64>>, extra: Option<Map<String, Value>>) -> GuardResultT<()> {
        let mut detail = Map::new();
        detail.insert("watching".into(), watching.map(ints_json).unwrap_or_else(|| json!({})));
        for (k, v) in extra.unwrap_or_default() {
            detail.insert(k, v);
        }
        beat(&self.conn, GUARD, status, Some(&Value::Object(detail)), now, (self.clocks.wall)())?;
        if status != self.last_status {
            log::info!("exit guard: {status}");
            self.last_status = status.to_string();
        }
        Ok(())
    }

    /// Check every position in the book once.
    pub fn run_once(&mut self, now: Option<Dt>) -> GuardResultT<GuardResult> {
        let now = now.unwrap_or_else(|| self.now());
        let book: Vec<Value> = read_book(&self.conn)?
            .into_iter()
            .filter(|p| p.get("legs").is_some_and(dcore::pyjson::truthy))
            .collect();
        let (open_dt, close_dt) = session_bounds(now.date_naive(), &self.cfg);
        if book.is_empty() {
            self.beat(&now, "idle: no open live SimLab position", None, None)?;
            return Ok(GuardResult::quiet("idle"));
        }
        if !(is_operating_day(now.date_naive(), &Holidays::new()) && open_dt <= now && now <= close_dt) {
            self.beat(&now, "idle: market closed", None, None)?;
            return Ok(GuardResult::quiet("closed"));
        }
        let fetched = (|| -> Result<Option<ChainFrame>, GuardError> {
            if !self.ensure_feed()? {
                return Ok(None);
            }
            let feed = self.feed.as_mut().expect("a feed");
            if feed.is_token_expired() {
                return Err(GuardError::new("", "token expired"));
            }
            feed.fetch_frame(&now).map(Some)
        })();
        let frame = match fetched {
            Ok(Some(f)) => f,
            Ok(None) => {
                self.beat(&now, "no broker connected on the desk", None, None)?;
                return Ok(GuardResult::quiet("no_feed"));
            }
            Err(e) if e.class_name.is_empty() => {
                self.beat(&now, "broker token expired: the desk checks exits itself", None, None)?;
                return Ok(GuardResult::quiet("no_feed"));
            }
            Err(e) => {
                self.beat(&now, &format!("price fetch failed ({}): the desk checks exits itself", e.class_name), None, None)?;
                return Ok(GuardResult::quiet("no_feed"));
            }
        };
        let mut pending: HashSet<(String, i64)> = HashSet::new();
        for e in pending_exits(&self.conn)? {
            pending.insert((crate::util::py_str_v(&e["trade_id"]), crate::util::py_int_v(&e["version"])?));
        }
        let mut watching: IndexMap<String, i64> = IndexMap::new();
        let mut exits: Vec<Value> = vec![];
        let mut unpriced: Vec<String> = vec![];
        let f = |pos: &Value, k: &str| pos.get(k).and_then(misc::util::py_float).unwrap_or(f64::NAN);
        for pos in &book {
            let trade_id = crate::util::py_str_v(&pos["trade_id"]);
            let key = (trade_id.clone(), crate::util::py_int_v(&pos["version"])?);
            if self.exited.contains(&key) || pending.contains(&key) {
                // exit recorded; the desk applies it
                watching.insert(trade_id, key.1);
                continue;
            }
            let (pnl, prices) = value_position(pos, &frame)?;
            let Some(pnl) = pnl else {
                // left to the desk (it can price from its model)
                unpriced.push(trade_id);
                continue;
            };
            let (pos_peak, pos_sl, target) = (f(pos, "peak_gd"), f(pos, "sl_gd"), f(pos, "target_gd"));
            let (seen_peak, seen_sl) = self.peaks.get(&key).copied().unwrap_or((pos_peak, pos_sl));
            let trailing = pos.get("trailing_sl").is_some_and(dcore::pyjson::truthy);
            let edited = pos.get("trail_edited").is_some_and(dcore::pyjson::truthy);
            let (peak, sl, _) =
                trail_levels_since(pnl, py_max(seen_peak, pos_peak), py_max(seen_sl, pos_sl), f(pos, "original_sl_gd"), target, trailing, edited);
            self.peaks.insert(key.clone(), (peak, sl));
            watching.insert(trade_id.clone(), key.1);
            let hit = level_hit(pnl, sl, target);
            let armed = pos.get("armed").map(dcore::pyjson::truthy).unwrap_or(true);
            if let (Some(hit), true) = (hit, armed) {
                let title = pos.get("title").cloned().unwrap_or_else(|| json!(""));
                let mut ev = Map::new();
                ev.insert("trade_id".into(), json!(key.0));
                ev.insert("version".into(), json!(key.1));
                ev.insert("title".into(), title);
                ev.insert("hit".into(), json!(hit));
                ev.insert("note".into(), json!(hit_note(hit, sl, target)));
                ev.insert("pnl".into(), fnum(py_round(pnl, 2)));
                ev.insert("sl_gd".into(), fnum(sl));
                ev.insert("peak_gd".into(), fnum(peak));
                ev.insert("prices".into(), Value::Object(prices.iter().map(|(k, v)| (k.clone(), fnum(*v))).collect()));
                ev.insert("spot".into(), if finite(frame.spot) { fnum(frame.spot) } else { Value::Null });
                ev.insert("at".into(), json!(dt_iso_seconds(&now)));
                let event = Value::Object(ev);
                record_exit(&self.conn, &event, &now)?;
                log::info!("exit guard: {} {} at P and L {} ({:?})", key.0, event["note"], fmt_f(pnl, 0, false, false), prices);
                self.exited.insert(key);
                exits.push(event);
            }
        }
        let ids: IndexSet<String> = book.iter().map(|p| crate::util::py_str_v(&p["trade_id"])).collect();
        self.peaks.retain(|k, _| ids.contains(&k.0));
        let mut status = format!("watching {} position(s)", watching.len());
        if !unpriced.is_empty() {
            status += &format!("; no quote for {}", unpriced.join(", "));
        }
        let mut extra = Map::new();
        extra.insert("unpriced".into(), json!(unpriced));
        extra.insert("spot".into(), fnum(frame.spot));
        self.beat(&now, &status, Some(&watching), Some(extra))?;
        if !exits.is_empty() {
            self.alert_if_desk_down(&exits)?;
        }
        Ok(GuardResult { status: "watching".into(), watching, exits })
    }

    /// The desk alerts when it applies an exit; when it is down, the guard says so itself.
    fn alert_if_desk_down(&self, exits: &[Value]) -> GuardResultT<()> {
        let Some(notifier) = &self.notifier else { return Ok(()) };
        if let Some(desk) = heartbeat(&self.conn, DESK, (self.clocks.wall)())? {
            if desk.age <= DESK_FRESH_SECONDS {
                return Ok(());
            }
        }
        for e in exits {
            let pnl = e["pnl"].as_f64().unwrap_or(f64::NAN);
            let text = dcore::tgfmt::Card::new(
                dcore::tgfmt::dot(pnl),
                &format!(
                    "{} · SimLab {} exited by the exit guard",
                    dcore::tgfmt::b(&dcore::tgfmt::rs_signed(pnl)),
                    dcore::tgfmt::esc(&crate::util::py_str_v(&e["trade_id"]))
                ),
            )
            .text(&format!("{} · {}", crate::util::py_str_v(&e["title"]), crate::util::py_str_v(&e["note"])))
            .text("The desk is not running; it records the exit when it starts.")
            .foot("Exit guard")
            .html();
            if let Err(err) = notifier.notify("trades", &text) {
                log::error!("exit guard alert failed: {err}");
            }
        }
        Ok(())
    }

    /// Check every `beat_seconds` until `stop()` says so.
    pub fn run(&mut self, beat_seconds: f64, stop: &dyn Fn() -> bool) {
        while !stop() {
            let started = (self.clocks.monotonic)();
            if let Err(e) = self.run_once(None) {
                log::error!("exit guard check failed: {e}");
            }
            let mut remaining = beat_seconds - ((self.clocks.monotonic)() - started);
            while remaining > 0.0 && !stop() {
                (self.clocks.sleep)(remaining.min(1.0));
                remaining -= 1.0;
            }
        }
    }

    /// The final "stopped" heartbeat of `main`.
    pub fn stopped(&mut self) -> GuardResultT<()> {
        let now = self.now();
        self.beat(&now, "stopped", None, None)
    }
}

/// `main(db_path, beat_seconds, once)` without the signal handling and the Telegram loading: the caller gives the
/// notifier and a `stop` flag. With `once`, prints the check as JSON (indent 2).
pub fn run_main(db_path: &str, cfg: &Settings, beat_seconds: f64, once: bool, o: GuardOptions, stop: &dyn Fn() -> bool) -> GuardResultT<i32> {
    let mut guard = ExitGuard::new(db_path, cfg, o)?;
    log::info!("exit guard on {db_path}, a check every {} s during market hours", fmt_f(beat_seconds, 0, false, false));
    let out = if once {
        guard.run_once(None).map(|r| println!("{}", py_dumps(&r.to_json(), Some(2))))
    } else {
        guard.run(beat_seconds, stop);
        Ok(())
    };
    let stopped = guard.stopped();
    if let Some(n) = &guard.notifier {
        n.close(3.0);
    }
    guard.close();
    out?;
    stopped?;
    Ok(0)
}

/// `{name: int}` as JSON.
pub fn ints_json(m: &IndexMap<String, i64>) -> Value {
    Value::Object(m.iter().map(|(k, v)| (k.clone(), json!(v))).collect())
}
