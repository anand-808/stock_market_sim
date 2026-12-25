//! Step 1: data logger (telemetry.py).
//!
//! Keeps every snapshot, market tick, event and simulator trade in the SQLite so any model can be trained or
//! replayed later: frame validation, the store (snapshots, ticks, events, daily bars, global cues, simulator
//! trades and journal, collector log), gap reports, the grid [`Collector`] and the NSE end-of-day importers.
//!
//! The store's connection sits behind a mutex, so one [`TelemetryStore`] can be shared by threads
//! (`Arc<TelemetryStore>`); each method holds the lock only for its own database work.

use crate::util::{db, get_f, get_i, get_s, num, row_to_map, DictRow, Result, StoreError};
use chrono::{Datelike, Duration, NaiveDate, NaiveTime};
use dcore::clock::{
    capture_grid, combine, date_iso, day_bounds, dt_iso, from_timestamp, is_operating_day, localize, now_local,
    previous_operating_day, previous_trading_days, session_bounds, slot_start, timestamp, trading_days, Dt,
    Holidays,
};
use dcore::model::{finite, strike_key, ChainFrame, ChainRow, Event, Kind};
use dcore::pyjson::{fnum, py_dumps};
use dcore::Settings;
use indexmap::IndexMap;
use parking_lot::{Mutex, MutexGuard};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

pub const CAPTURE_KINDS: [&str; 5] = ["intraday", "eod", "import", "pre_close", "post_open"];
/// Snapshots taken during market hours.
pub const SESSION_KINDS: [&str; 3] = ["intraday", "pre_close", "post_open"];
pub const GLOBAL_CUES: [&str; 2] = ["gift_nifty", "us_close"];

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS snapshots (
    capture_id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts INTEGER NOT NULL,
    ts_local TEXT NOT NULL,
    kind TEXT NOT NULL,
    spot REAL,
    futures REAL,
    vix REAL,
    source TEXT,
    row_count INTEGER NOT NULL,
    flags TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS ix_snapshots_ts ON snapshots (ts);

CREATE TABLE IF NOT EXISTS chain_rows (
    capture_id INTEGER NOT NULL REFERENCES snapshots (capture_id),
    expiry TEXT NOT NULL,
    strike REAL NOT NULL,
    kind TEXT NOT NULL,
    ltp REAL,
    bid REAL,
    ask REAL,
    bid_qty REAL,
    ask_qty REAL,
    volume REAL,
    oi REAL,
    iv REAL,
    PRIMARY KEY (capture_id, expiry, strike, kind)
);
CREATE INDEX IF NOT EXISTS ix_chain_rows_option ON chain_rows (expiry, strike, kind);

CREATE TABLE IF NOT EXISTS market_ticks (
    ts INTEGER NOT NULL,
    ts_local TEXT NOT NULL,
    spot REAL,
    futures REAL,
    vix REAL,
    source TEXT
);
CREATE INDEX IF NOT EXISTS ix_market_ticks_ts ON market_ticks (ts);

CREATE TABLE IF NOT EXISTS events (
    event_id INTEGER PRIMARY KEY AUTOINCREMENT,
    day TEXT NOT NULL,
    at TEXT,
    category TEXT NOT NULL,
    title TEXT NOT NULL,
    importance INTEGER NOT NULL DEFAULT 1,
    source TEXT,
    UNIQUE (day, category, title)
);

CREATE TABLE IF NOT EXISTS daily_bars (
    day TEXT PRIMARY KEY,
    open REAL,
    high REAL,
    low REAL,
    close REAL,
    vix_close REAL,
    source TEXT
);

CREATE TABLE IF NOT EXISTS sim_trades (
    trade_id TEXT PRIMARY KEY,
    opened_ts INTEGER NOT NULL,
    opened_local TEXT NOT NULL,
    strategy TEXT NOT NULL,
    legs TEXT NOT NULL,
    entry_premium REAL,
    sl REAL,
    target REAL,
    market_state TEXT,
    status TEXT NOT NULL DEFAULT 'open',
    closed_ts INTEGER,
    closed_local TEXT,
    exit_reason TEXT,
    exit_value REAL,
    gd REAL,
    exit_state TEXT
);

CREATE TABLE IF NOT EXISTS sim_trade_changes (
    change_id INTEGER PRIMARY KEY AUTOINCREMENT,
    trade_id TEXT NOT NULL REFERENCES sim_trades (trade_id),
    ts INTEGER NOT NULL,
    ts_local TEXT NOT NULL,
    field TEXT NOT NULL,
    old_value REAL,
    new_value REAL,
    reason TEXT,
    market_state TEXT
);

CREATE TABLE IF NOT EXISTS global_cues (
    day TEXT NOT NULL,
    name TEXT NOT NULL,
    value REAL,
    ts INTEGER NOT NULL,
    ts_local TEXT NOT NULL,
    source TEXT,
    PRIMARY KEY (day, name)
);

CREATE TABLE IF NOT EXISTS sim_journal (
    action_id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts INTEGER NOT NULL,
    ts_local TEXT NOT NULL,
    trade_id TEXT,
    action TEXT NOT NULL,
    detail TEXT
);

CREATE TABLE IF NOT EXISTS collector_log (
    ts INTEGER NOT NULL,
    ts_local TEXT NOT NULL,
    level TEXT NOT NULL,
    message TEXT NOT NULL
);
";

// --------------------------------------------------------------------------------------------
// Validation
// --------------------------------------------------------------------------------------------

/// `_signature(frame)`: what a stale repeat of a frame has in common with it.
#[derive(Clone, Debug, PartialEq)]
pub struct Signature {
    spot: f64,
    content: Vec<(NaiveDate, f64, &'static str, f64, f64, f64)>,
}

pub fn signature(frame: &ChainFrame) -> Signature {
    let mut content: Vec<_> = frame
        .rows
        .iter()
        .map(|r| (r.expiry, r.strike, r.kind.value(), if finite(r.ltp) { r.ltp } else { -1.0 }, r.oi, r.volume))
        .collect();
    content.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(a.1.total_cmp(&b.1))
            .then(a.2.cmp(b.2))
            .then(a.3.total_cmp(&b.3))
            .then(a.4.total_cmp(&b.4))
            .then(a.5.total_cmp(&b.5))
    });
    Signature { spot: if finite(frame.spot) { frame.spot } else { -1.0 }, content }
}

/// Data-quality flags for a snapshot. An empty list means the frame looks clean.
pub fn validate_frame(frame: &ChainFrame, cfg: &Settings, prev: Option<&ChainFrame>) -> Vec<String> {
    let sig = prev.filter(|p| !p.rows.is_empty()).map(signature);
    validate_with(frame, cfg, sig.as_ref())
}

/// [`validate_frame`] against the signature of the previous frame (which must have had rows).
fn validate_with(frame: &ChainFrame, cfg: &Settings, prev: Option<&Signature>) -> Vec<String> {
    let mut flags: Vec<String> = vec![];
    if frame.rows.is_empty() {
        flags.push("empty".into());
    }
    if !(finite(frame.spot) && frame.spot > 0.0) {
        flags.push("spot_missing".into());
    }
    let (mut duplicate, mut negative_price, mut crossed, mut negative_count, mut no_price) =
        (false, false, false, false, false);
    let mut seen = HashSet::with_capacity(frame.rows.len());
    for r in &frame.rows {
        if !seen.insert(r.key()) {
            duplicate = true;
        }
        if r.ltp < 0.0 || r.bid < 0.0 || r.ask < 0.0 {
            negative_price = true;
        }
        if r.bid > 0.0 && r.ask > 0.0 && r.bid > r.ask {
            crossed = true;
        }
        if r.oi < 0.0 || r.volume < 0.0 || r.bid_qty < 0.0 || r.ask_qty < 0.0 {
            negative_count = true;
        }
        if !finite(r.mid()) {
            no_price = true;
        }
    }
    for (name, hit) in [
        ("duplicate_rows", duplicate),
        ("negative_price", negative_price),
        ("crossed_quote", crossed),
        ("negative_count", negative_count),
        ("no_price", no_price),
    ] {
        if hit {
            flags.push(name.into());
        }
    }
    if !frame.rows.is_empty() {
        let expiry = frame.nearest_expiry(None).unwrap_or_else(|| frame.expiries()[0]);
        if (frame.strikes(expiry).len() as i64) < cfg.min_strikes_per_frame {
            flags.push("few_strikes".into());
        }
    }
    if let Some(p) = prev {
        if !frame.rows.is_empty() && signature(frame) == *p {
            flags.push("stale".into());
        }
    }
    flags
}

// --------------------------------------------------------------------------------------------
// Records
// --------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct ReplayResult {
    pub frame: ChainFrame,
    pub capture_id: i64,
    pub kind: String,
    pub staleness_seconds: f64,
    pub flags: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GapReport {
    pub day: NaiveDate,
    pub expected: i64,
    pub captured: i64,
    pub gaps: Vec<(Dt, Dt)>,
    pub eod_present: bool,
    pub flagged: i64,
}

impl GapReport {
    pub fn ok(&self) -> bool {
        self.gaps.is_empty() && self.eod_present
    }

    pub fn text(&self) -> String {
        let state = if self.ok() { "ok" } else { "GAPS" };
        let mut lines = vec![format!(
            "{} {state}: {}/{} intraday snapshots, end-of-day {}, flagged {}",
            date_iso(self.day),
            self.captured,
            self.expected,
            if self.eod_present { "yes" } else { "no" },
            self.flagged
        )];
        for (a, b) in &self.gaps {
            let minutes = dcore::clock::seconds_between(b, a) / 60.0;
            lines.push(format!("  gap {} -> {} ({} min)", a.format("%H:%M"), b.format("%H:%M"), crate::util::fmt_f0(minutes)));
        }
        lines.join("\n")
    }

    pub fn to_json(&self) -> Value {
        json!({
            "day": date_iso(self.day),
            "expected": self.expected,
            "captured": self.captured,
            "gaps": self.gaps.iter().map(|(a, b)| json!([dt_iso(a), dt_iso(b)])).collect::<Vec<_>>(),
            "eod_present": self.eod_present,
            "flagged": self.flagged,
            "ok": self.ok(),
        })
    }
}

/// One row of `captures_between`.
#[derive(Clone, Debug, PartialEq)]
pub struct Capture {
    pub capture_id: i64,
    pub ts: i64,
    pub ts_local: String,
    pub kind: String,
    pub flags: String,
}

impl Capture {
    pub fn to_json(&self) -> Value {
        json!({"capture_id": self.capture_id, "ts": self.ts, "ts_local": self.ts_local, "kind": self.kind,
               "flags": self.flags})
    }
}

/// One row of `market_ticks`.
#[derive(Clone, Debug, PartialEq)]
pub struct Tick {
    pub ts: i64,
    pub ts_local: String,
    pub spot: Option<f64>,
    pub futures: Option<f64>,
    pub vix: Option<f64>,
    pub source: Option<String>,
}

impl Tick {
    pub fn to_json(&self) -> Value {
        json!({"ts": self.ts, "ts_local": self.ts_local, "spot": self.spot, "futures": self.futures,
               "vix": self.vix, "source": self.source})
    }
}

/// One row of `daily_bars` (and the bar `build_daily_bar` returns).
#[derive(Clone, Debug, PartialEq)]
pub struct DailyBar {
    pub day: String,
    pub open: Option<f64>,
    pub high: Option<f64>,
    pub low: Option<f64>,
    pub close: Option<f64>,
    pub vix_close: Option<f64>,
    pub source: Option<String>,
}

impl DailyBar {
    pub fn to_json(&self) -> Value {
        json!({"day": self.day, "open": self.open, "high": self.high, "low": self.low, "close": self.close,
               "vix_close": self.vix_close, "source": self.source})
    }
}

/// The exchange's own figures for a day (`save_official_bar`'s `bar`).
#[derive(Clone, Debug, PartialEq)]
pub struct OfficialBar {
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub vix_close: Option<f64>,
}

/// One row of `collector_log`.
#[derive(Clone, Debug, PartialEq)]
pub struct CollectorMessage {
    pub ts: i64,
    pub ts_local: String,
    pub level: String,
    pub message: String,
}

impl CollectorMessage {
    pub fn to_json(&self) -> Value {
        json!({"ts": self.ts, "ts_local": self.ts_local, "level": self.level, "message": self.message})
    }
}

/// `session_gap`: the gap between the previous session's close and this session's open, with the cues.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionGap {
    pub day: String,
    pub prev_day: String,
    pub prev_close: f64,
    pub open: f64,
    pub gap_points: f64,
    pub gap_pct: f64,
    pub gift_nifty: f64,
    pub us_close: f64,
}

impl SessionGap {
    /// The dict the page gets (NaN cues as null).
    pub fn to_json(&self) -> Value {
        json!({"day": self.day, "prev_day": self.prev_day, "prev_close": fnum(self.prev_close),
               "open": fnum(self.open), "gap_points": fnum(self.gap_points), "gap_pct": fnum(self.gap_pct),
               "gift_nifty": fnum(self.gift_nifty), "us_close": fnum(self.us_close)})
    }
}

fn read_bar(row: &rusqlite::Row<'_>) -> rusqlite::Result<DailyBar> {
    Ok(DailyBar {
        day: get_s(row, 0)?.unwrap_or_default(),
        open: get_f(row, 1)?,
        high: get_f(row, 2)?,
        low: get_f(row, 3)?,
        close: get_f(row, 4)?,
        vix_close: get_f(row, 5)?,
        source: get_s(row, 6)?,
    })
}

fn marks(n: usize) -> String {
    vec!["?"; n].join(",")
}

// --------------------------------------------------------------------------------------------
// Store
// --------------------------------------------------------------------------------------------

/// SQLite-backed store for snapshots, ticks, events, daily bars and simulator trades. Thread-safe: the
/// connection is behind a mutex that each call holds only for its own statements.
pub struct TelemetryStore {
    pub cfg: Settings,
    pub path: String,
    conn: Arc<Mutex<Connection>>,
    last_intraday: Mutex<Option<Signature>>,
}

pub const CHAIN_COLUMNS: [&str; 12] =
    ["capture_id", "expiry", "strike", "kind", "ltp", "bid", "ask", "bid_qty", "ask_qty", "volume", "oi", "iv"];

impl TelemetryStore {
    /// `TelemetryStore(path, cfg)`; `path` None means `cfg.sqlite_path`.
    pub fn open(path: Option<&str>, cfg: &Settings) -> Result<TelemetryStore> {
        let path = path.map(str::to_string).unwrap_or_else(|| cfg.sqlite_path.clone());
        let conn = dcore::backends::open_sqlite(&path)?;
        conn.execute_batch(SCHEMA)?;
        let store = TelemetryStore {
            cfg: cfg.clone(),
            path,
            conn: Arc::new(Mutex::new(conn)),
            last_intraday: Mutex::new(None),
        };
        store.align_chain_columns()?;
        Ok(store)
    }

    /// The connection (locked) for statements of other modules.
    pub fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock()
    }

    /// The shared connection, for helpers that keep their own handle (chart bars).
    pub fn shared_conn(&self) -> Arc<Mutex<Connection>> {
        self.conn.clone()
    }

    /// Forget the previous session frame (the stale check starts over), as `store._last_intraday = None`.
    pub fn reset_last_intraday(&self) {
        *self.last_intraday.lock() = None;
    }

    /// A SQLite written under other column names for the queue quantities is brought to the current names,
    /// column by column in schema sequence, so its stored rows stay readable.
    fn align_chain_columns(&self) -> Result<()> {
        let mut conn = self.conn.lock();
        let cols: Vec<String> = {
            let mut st = conn.prepare("PRAGMA table_info(chain_rows)")?;
            let rows = st.query_map([], |r| r.get::<_, String>(1))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        if cols.len() != CHAIN_COLUMNS.len() {
            return Ok(());
        }
        let tx = conn.transaction()?;
        for (have, want) in cols.iter().zip(CHAIN_COLUMNS) {
            if have != want && !cols.iter().any(|c| c == want) {
                tx.execute(&format!("ALTER TABLE chain_rows RENAME COLUMN \"{have}\" TO \"{want}\""), [])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Closes the store (the connection closes when the last handle goes).
    pub fn close(self) {}

    fn stamp(&self, ts: Option<&Dt>) -> (i64, String) {
        let ts = match ts {
            Some(t) => localize(*t, &self.cfg),
            None => now_local(&self.cfg),
        };
        (ts.timestamp(), dt_iso(&ts))
    }

    // ---- snapshots --------------------------------------------------------------------

    /// Store a full snapshot (always, even when flagged) and return its capture id.
    pub fn save_frame(&self, frame: &ChainFrame, kind: &str) -> Result<i64> {
        if !CAPTURE_KINDS.contains(&kind) {
            return Err(StoreError::Value(format!("kind must be one of {CAPTURE_KINDS:?}")));
        }
        let session = SESSION_KINDS.contains(&kind);
        let flags = {
            let prev = self.last_intraday.lock();
            validate_with(frame, &self.cfg, if session { prev.as_ref() } else { None })
        };
        let (ts, ts_local) = self.stamp(Some(&frame.ts));
        // {r.key(): r for r in rows}: first position, last value.
        let mut order: Vec<&ChainRow> = Vec::with_capacity(frame.rows.len());
        let mut at: HashMap<(NaiveDate, i64, Kind), usize> = HashMap::with_capacity(frame.rows.len());
        for r in &frame.rows {
            match at.get(&r.key()) {
                Some(&i) => order[i] = r,
                None => {
                    at.insert(r.key(), order.len());
                    order.push(r);
                }
            }
        }
        let flag_text = flags.join(",");
        let capture_id = {
            let mut conn = self.conn.lock();
            let tx = conn.transaction()?;
            let capture_id = {
                let mut st = tx.prepare_cached(
                    "INSERT INTO snapshots (ts, ts_local, kind, spot, futures, vix, source, row_count, flags) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                )?;
                st.execute(params![
                    ts,
                    ts_local,
                    kind,
                    db(frame.spot),
                    db(frame.futures),
                    db(frame.vix),
                    frame.source,
                    frame.rows.len() as i64,
                    flag_text
                ])?;
                tx.last_insert_rowid()
            };
            {
                let mut st = tx.prepare_cached(
                    "INSERT INTO chain_rows (capture_id, expiry, strike, kind, ltp, bid, ask, bid_qty, \
                     ask_qty, volume, oi, iv) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                )?;
                for r in &order {
                    st.execute(params![
                        capture_id,
                        date_iso(r.expiry),
                        r.strike,
                        r.kind.value(),
                        db(r.ltp),
                        db(r.bid),
                        db(r.ask),
                        db(r.bid_qty),
                        db(r.ask_qty),
                        db(r.volume),
                        db(r.oi),
                        db(r.iv)
                    ])?;
                }
                let mut st = tx.prepare_cached(
                    "INSERT INTO market_ticks (ts, ts_local, spot, futures, vix, source) VALUES (?, ?, ?, ?, ?, ?)",
                )?;
                st.execute(params![ts, ts_local, db(frame.spot), db(frame.futures), db(frame.vix), frame.source])?;
            }
            tx.commit()?;
            capture_id
        };
        if session {
            *self.last_intraday.lock() = if frame.rows.is_empty() { None } else { Some(signature(frame)) };
        }
        if !flags.is_empty() {
            log::warn!("snapshot {capture_id} flagged: {flag_text}");
        }
        Ok(capture_id)
    }

    pub fn load_frame(&self, capture_id: i64) -> Result<ChainFrame> {
        let conn = self.conn.lock();
        let head = conn
            .prepare_cached("SELECT ts_local, spot, futures, vix, source FROM snapshots WHERE capture_id = ?")?
            .query_row([capture_id], |r| Ok((get_s(r, 0)?, get_f(r, 1)?, get_f(r, 2)?, get_f(r, 3)?, get_s(r, 4)?)))
            .optional()?;
        let Some((ts_local, spot, futures, vix, source)) = head else {
            return Err(StoreError::Key(capture_id.to_string()));
        };
        let mut st = conn.prepare_cached(
            "SELECT expiry, strike, kind, ltp, bid, ask, bid_qty, ask_qty, volume, oi, iv FROM chain_rows \
             WHERE capture_id = ?",
        )?;
        let mut rows = vec![];
        let mut q = st.query([capture_id])?;
        while let Some(r) = q.next()? {
            let expiry_text = get_s(r, 0)?.unwrap_or_default();
            let expiry = dcore::clock::parse_date(&expiry_text)
                .ok_or_else(|| StoreError::Value(format!("Invalid isoformat string: {expiry_text:?}")))?;
            let kind = Kind::parse(&get_s(r, 2)?.unwrap_or_default()).map_err(StoreError::Value)?;
            rows.push(
                ChainRow {
                    expiry,
                    strike: num(get_f(r, 1)?),
                    kind,
                    ltp: num(get_f(r, 3)?),
                    bid: num(get_f(r, 4)?),
                    ask: num(get_f(r, 5)?),
                    bid_qty: num(get_f(r, 6)?),
                    ask_qty: num(get_f(r, 7)?),
                    volume: num(get_f(r, 8)?),
                    oi: num(get_f(r, 9)?),
                    iv: num(get_f(r, 10)?),
                }
                .normalized(),
            );
        }
        let ts_text = ts_local.unwrap_or_default();
        let ts = dcore::clock::parse_dt(&ts_text, &self.cfg)
            .ok_or_else(|| StoreError::Value(format!("Invalid isoformat string: {ts_text:?}")))?;
        Ok(ChainFrame {
            ts,
            spot: num(spot),
            rows,
            futures: num(futures),
            vix: num(vix),
            source: source.filter(|s| !s.is_empty()).unwrap_or_else(|| "feed".into()),
        })
    }

    /// Rebuild the option chain as it stood at `at`: the latest snapshot at or before it.
    pub fn replay_chain(&self, at: &Dt, max_staleness_minutes: Option<f64>, kinds: &[&str]) -> Result<Option<ReplayResult>> {
        let at = localize(*at, &self.cfg);
        let m = marks(kinds.len());
        let head = {
            let conn = self.conn.lock();
            let latest: Option<i64> = conn
                .prepare_cached(&format!("SELECT MAX(ts) AS ts FROM snapshots WHERE ts <= ? AND kind IN ({m})"))?
                .query_row(
                    params_from_iter(
                        std::iter::once(rusqlite::types::Value::Integer(at.timestamp()))
                            .chain(kinds.iter().map(|k| rusqlite::types::Value::Text(k.to_string()))),
                    ),
                    |r| r.get(0),
                )?;
            let Some(latest) = latest else { return Ok(None) };
            let staleness = timestamp(&at) - latest as f64;
            if let Some(max) = max_staleness_minutes {
                if staleness > max * 60.0 {
                    return Ok(None);
                }
            }
            let row = conn
                .prepare_cached(&format!(
                    "SELECT capture_id, kind, flags FROM snapshots WHERE capture_id = \
                     (SELECT MAX(capture_id) FROM snapshots WHERE ts = ? AND kind IN ({m}))"
                ))?
                .query_row(
                    params_from_iter(
                        std::iter::once(rusqlite::types::Value::Integer(latest))
                            .chain(kinds.iter().map(|k| rusqlite::types::Value::Text(k.to_string()))),
                    ),
                    |r| Ok((r.get::<_, i64>(0)?, get_s(r, 1)?.unwrap_or_default(), get_s(r, 2)?.unwrap_or_default())),
                )?;
            (row, staleness)
        };
        let ((capture_id, kind, flags), staleness) = head;
        let flags = flags.split(',').filter(|f| !f.is_empty()).map(str::to_string).collect();
        Ok(Some(ReplayResult { frame: self.load_frame(capture_id)?, capture_id, kind, staleness_seconds: staleness, flags }))
    }

    pub fn captures_between(&self, start: &Dt, end: &Dt, kinds: &[&str]) -> Result<Vec<Capture>> {
        let lo = localize(*start, &self.cfg).timestamp();
        let hi = localize(*end, &self.cfg).timestamp();
        let conn = self.conn.lock();
        let mut st = conn.prepare_cached(&format!(
            "SELECT capture_id, ts, ts_local, kind, flags FROM snapshots WHERE ts >= ? AND ts < ? AND kind IN ({})",
            marks(kinds.len())
        ))?;
        let args = [rusqlite::types::Value::Integer(lo), rusqlite::types::Value::Integer(hi)]
            .into_iter()
            .chain(kinds.iter().map(|k| rusqlite::types::Value::Text(k.to_string())));
        let mut out: Vec<Capture> = st
            .query_map(params_from_iter(args), |r| {
                Ok(Capture {
                    capture_id: r.get(0)?,
                    ts: get_i(r, 1)?.unwrap_or(0),
                    ts_local: get_s(r, 2)?.unwrap_or_default(),
                    kind: get_s(r, 3)?.unwrap_or_default(),
                    flags: get_s(r, 4)?.unwrap_or_default(),
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        out.sort_by_key(|c| (c.ts, c.capture_id));
        Ok(out)
    }

    pub fn capture_days(&self) -> Result<Vec<NaiveDate>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare_cached("SELECT DISTINCT substr(ts_local, 1, 10) AS day FROM snapshots")?;
        let mut out = vec![];
        for d in st.query_map([], |r| get_s(r, 0))? {
            let text = d?.unwrap_or_default();
            out.push(
                dcore::clock::parse_date(&text)
                    .ok_or_else(|| StoreError::Value(format!("Invalid isoformat string: {text:?}")))?,
            );
        }
        out.sort();
        Ok(out)
    }

    pub fn latest_capture_time(&self) -> Result<Option<Dt>> {
        let conn = self.conn.lock();
        let row: Option<Option<String>> = conn
            .prepare_cached("SELECT ts_local FROM snapshots WHERE ts = (SELECT MAX(ts) FROM snapshots)")?
            .query_row([], |r| get_s(r, 0))
            .optional()?;
        Ok(row.flatten().and_then(|t| dcore::clock::parse_dt(&t, &self.cfg)))
    }

    pub fn has_capture_kind(&self, day: NaiveDate, kind: &str) -> Result<bool> {
        let (start, end) = day_bounds(day, &self.cfg);
        Ok(self.captures_between(&start, &end, &CAPTURE_KINDS)?.iter().any(|c| c.kind == kind))
    }

    pub fn has_eod(&self, day: NaiveDate) -> Result<bool> {
        self.has_capture_kind(day, "eod")
    }

    // ---- gaps -----------------------------------------------------------------------------

    pub fn gap_report(&self, day: NaiveDate) -> Result<GapReport> {
        let cfg = &self.cfg;
        let (open_dt, close_dt) = session_bounds(day, cfg);
        let (open_ts, close_ts) = (open_dt.timestamp(), close_dt.timestamp());
        let (start, end) = day_bounds(day, cfg);
        let caps = self.captures_between(&start, &end, &CAPTURE_KINDS)?;
        let intraday: Vec<i64> = caps
            .iter()
            .filter(|c| SESSION_KINDS.contains(&c.kind.as_str()) && open_ts <= c.ts && c.ts <= close_ts)
            .map(|c| c.ts)
            .collect();
        let tolerance = (cfg.capture_interval_minutes * 60) as f64 * cfg.gap_tolerance_factor;
        let mut m = Vec::with_capacity(intraday.len() + 2);
        m.push(open_ts);
        m.extend_from_slice(&intraday);
        m.push(close_ts);
        let gaps = m
            .windows(2)
            .filter(|w| (w[1] - w[0]) as f64 > tolerance)
            .map(|w| (from_timestamp(w[0] as f64, cfg), from_timestamp(w[1] as f64, cfg)))
            .collect();
        let eod_present = caps.iter().any(|c| (c.kind == "eod" || c.kind == "import") && c.ts >= close_ts);
        let flagged = caps.iter().filter(|c| !c.flags.is_empty()).count() as i64;
        Ok(GapReport {
            day,
            expected: capture_grid(day, cfg).len() as i64,
            captured: intraday.len() as i64,
            gaps,
            eod_present,
            flagged,
        })
    }

    pub fn coverage(&self, start: NaiveDate, end: NaiveDate) -> Result<Vec<GapReport>> {
        let holidays = self.holidays()?;
        trading_days(start, end, &holidays).into_iter().map(|d| self.gap_report(d)).collect()
    }

    /// True when each of the last `days` trading days up to `end` has no gaps.
    pub fn clean_streak(&self, end: NaiveDate, days: usize) -> Result<bool> {
        let holidays = self.holidays()?;
        for d in previous_trading_days(end, days, &holidays) {
            if !self.gap_report(d)?.ok() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    // ---- market ticks ------------------------------------------------------------------------

    pub fn save_tick(&self, ts: &Dt, spot: f64, futures: f64, vix: f64, source: &str) -> Result<()> {
        let (stamp, local) = self.stamp(Some(ts));
        let conn = self.conn.lock();
        conn.prepare_cached("INSERT INTO market_ticks (ts, ts_local, spot, futures, vix, source) VALUES (?, ?, ?, ?, ?, ?)")?
            .execute(params![stamp, local, db(spot), db(futures), db(vix), source])?;
        Ok(())
    }

    pub fn ticks_between(&self, start: &Dt, end: &Dt) -> Result<Vec<Tick>> {
        let lo = localize(*start, &self.cfg).timestamp();
        let hi = localize(*end, &self.cfg).timestamp();
        let conn = self.conn.lock();
        let mut st = conn.prepare_cached("SELECT * FROM market_ticks WHERE ts >= ? AND ts < ?")?;
        let mut out: Vec<Tick> = st
            .query_map([lo, hi], |r| {
                Ok(Tick {
                    ts: get_i(r, 0)?.unwrap_or(0),
                    ts_local: get_s(r, 1)?.unwrap_or_default(),
                    spot: get_f(r, 2)?,
                    futures: get_f(r, 3)?,
                    vix: get_f(r, 4)?,
                    source: get_s(r, 5)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        out.sort_by_key(|t| t.ts);
        Ok(out)
    }

    // ---- events -----------------------------------------------------------------------------

    pub fn add_event(&self, event: &Event) -> Result<()> {
        let conn = self.conn.lock();
        conn.prepare_cached(
            "INSERT OR IGNORE INTO events (day, at, category, title, importance, source) VALUES (?, ?, ?, ?, ?, ?)",
        )?
        .execute(params![
            date_iso(event.day),
            event.at.map(dcore::clock::time_iso),
            event.category,
            event.title,
            event.importance,
            event.source
        ])?;
        Ok(())
    }

    pub fn events_between(&self, start: NaiveDate, end: NaiveDate, categories: Option<&[&str]>) -> Result<Vec<Event>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare_cached("SELECT * FROM events WHERE day >= ? AND day <= ?")?;
        let mut q = st.query([date_iso(start), date_iso(end)])?;
        let mut out = vec![];
        while let Some(r) = q.next()? {
            let category = get_s(r, 3)?.unwrap_or_default();
            if let Some(cats) = categories {
                if !cats.contains(&category.as_str()) {
                    continue;
                }
            }
            let day_text = get_s(r, 1)?.unwrap_or_default();
            let day = dcore::clock::parse_date(&day_text)
                .ok_or_else(|| StoreError::Value(format!("Invalid isoformat string: {day_text:?}")))?;
            let at = get_s(r, 2)?.and_then(|t| dcore::clock::parse_time(&t));
            let source = get_s(r, 6)?.filter(|s| !s.is_empty()).unwrap_or_else(|| "manual".into());
            out.push(
                Event::new(day, &category, &get_s(r, 4)?.unwrap_or_default(), get_i(r, 5)?.unwrap_or(1), at, &source)
                    .map_err(StoreError::Value)?,
            );
        }
        out.sort_by(|a, b| {
            a.day.cmp(&b.day).then(a.at.unwrap_or(NaiveTime::MIN).cmp(&b.at.unwrap_or(NaiveTime::MIN))).then(a.title.cmp(&b.title))
        });
        Ok(out)
    }

    pub fn holidays(&self) -> Result<Holidays> {
        let conn = self.conn.lock();
        let mut st = conn.prepare_cached("SELECT day FROM events WHERE category = 'holiday'")?;
        let cal = dcore::calendar::current();
        let mut out = cal.as_ref().map(|c| c.closed()).unwrap_or_default();
        for d in st.query_map([], |r| get_s(r, 0))? {
            let text = d?.unwrap_or_default();
            out.insert(
                dcore::clock::parse_date(&text)
                    .ok_or_else(|| StoreError::Value(format!("Invalid isoformat string: {text:?}")))?,
            );
        }
        if let Some(c) = cal {
            out.retain(|d| c.operating(*d) != Some(true)); // a day the desk says is open is open
        }
        Ok(out)
    }

    // ---- daily bars -------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn save_daily_bar(&self, day: NaiveDate, open: f64, high: f64, low: f64, close: f64, vix_close: f64, source: &str) -> Result<()> {
        let conn = self.conn.lock();
        conn.prepare_cached(
            "INSERT OR REPLACE INTO daily_bars (day, open, high, low, close, vix_close, source) VALUES (?, ?, ?, ?, ?, ?, ?)",
        )?
        .execute(params![date_iso(day), db(open), db(high), db(low), db(close), db(vix_close), source])?;
        Ok(())
    }

    /// Closing VIX for a stored bar; false when that day has no bar.
    pub fn set_vix_close(&self, day: NaiveDate, vix_close: f64) -> Result<bool> {
        let conn = self.conn.lock();
        let n = conn
            .prepare_cached("UPDATE daily_bars SET vix_close = ? WHERE day = ?")?
            .execute(params![db(vix_close), date_iso(day)])?;
        Ok(n > 0)
    }

    pub fn daily_bars(&self, start: Option<NaiveDate>, end: Option<NaiveDate>) -> Result<Vec<DailyBar>> {
        let lo = start.map(date_iso).unwrap_or_else(|| "0001-01-01".into());
        let hi = end.map(date_iso).unwrap_or_else(|| "9999-12-31".into());
        let conn = self.conn.lock();
        let mut st = conn.prepare_cached(
            "SELECT day, open, high, low, close, vix_close, source FROM daily_bars WHERE day >= ? AND day <= ?",
        )?;
        let mut out: Vec<DailyBar> = st.query_map([lo, hi], read_bar)?.collect::<rusqlite::Result<_>>()?;
        out.sort_by(|a, b| a.day.cmp(&b.day));
        Ok(out)
    }

    /// The exchange's own figures for a day from the broker. Replaces a bar the desk built from its own ticks,
    /// never an imported one (kite, nse). False when it was not saved.
    pub fn save_official_bar(&self, day: NaiveDate, bar: &OfficialBar, source: &str) -> Result<bool> {
        {
            let conn = self.conn.lock();
            let existing: Option<Option<String>> = conn
                .prepare_cached("SELECT source FROM daily_bars WHERE day = ?")?
                .query_row([date_iso(day)], |r| get_s(r, 0))
                .optional()?;
            if let Some(src) = existing {
                let src = src.unwrap_or_default();
                if src != "own" && src != source {
                    return Ok(false);
                }
            }
            let prev = conn
                .prepare_cached("SELECT open, high, low, close FROM daily_bars WHERE day < ? ORDER BY day DESC LIMIT 1")?
                .query_row([date_iso(day)], |r| Ok([get_f(r, 0)?, get_f(r, 1)?, get_f(r, 2)?, get_f(r, 3)?]))
                .optional()?;
            if let Some(p) = prev {
                let now = [bar.open, bar.high, bar.low, bar.close];
                if p.iter().zip(now).all(|(a, b)| (num(*a) - b).abs() < 1e-6) {
                    return Ok(false); // the previous day's figures again: no session today
                }
            }
        }
        self.save_daily_bar(day, bar.open, bar.high, bar.low, bar.close, bar.vix_close.unwrap_or(f64::NAN), source)?;
        Ok(true)
    }

    /// Open, high, low and close of Nifty from our own snapshots and ticks for one day.
    ///
    /// Never replaces a bar from another source (for example a NSE import). With `full_session_minutes` the
    /// ticks must start that close to the open and end that close to the close, else no bar.
    pub fn build_daily_bar(&self, day: NaiveDate, source: &str, full_session_minutes: Option<f64>) -> Result<Option<DailyBar>> {
        let (open_dt, close_dt) = session_bounds(day, &self.cfg);
        let (start, end) = (open_dt.timestamp(), close_dt.timestamp() + 3600);
        let (rows, existing) = {
            let conn = self.conn.lock();
            let mut st = conn.prepare_cached(
                "SELECT ts, spot, vix FROM market_ticks WHERE ts >= ? AND ts <= ? AND spot IS NOT NULL",
            )?;
            let mut rows: Vec<(i64, f64, Option<f64>)> = st
                .query_map([start, end], |r| Ok((get_i(r, 0)?.unwrap_or(0), num(get_f(r, 1)?), get_f(r, 2)?)))?
                .collect::<rusqlite::Result<_>>()?;
            if rows.is_empty() {
                return Ok(None);
            }
            rows.sort_by_key(|r| r.0);
            let existing: Option<Option<String>> = conn
                .prepare_cached("SELECT source FROM daily_bars WHERE day = ?")?
                .query_row([date_iso(day)], |r| get_s(r, 0))
                .optional()?;
            (rows, existing)
        };
        if let Some(full) = full_session_minutes {
            let slack = full * 60.0;
            if rows[0].0 as f64 > timestamp(&open_dt) + slack || (rows[rows.len() - 1].0 as f64) < timestamp(&close_dt) - slack {
                return Ok(None);
            }
        }
        let spots: Vec<f64> = rows.iter().map(|r| r.1).collect();
        let vix_close = rows.iter().filter_map(|r| r.2).last();
        let high = spots[1..].iter().fold(spots[0], |m, &x| dcore::num::py_max(m, x));
        let low = spots[1..].iter().fold(spots[0], |m, &x| dcore::num::py_min(m, x));
        let bar = DailyBar {
            day: date_iso(day),
            open: Some(spots[0]),
            high: Some(high),
            low: Some(low),
            close: Some(spots[spots.len() - 1]),
            vix_close,
            source: Some(source.to_string()),
        };
        let replace = match &existing {
            None => true,
            Some(s) => s.as_deref() == Some(source),
        };
        if replace {
            self.save_daily_bar(day, spots[0], high, low, spots[spots.len() - 1], num(vix_close), source)?;
        }
        Ok(Some(bar))
    }

    // ---- global cues and the gap between sessions ---------------------------------------------

    pub fn save_global_cue(&self, day: NaiveDate, name: &str, value: f64, source: &str, ts: Option<&Dt>) -> Result<()> {
        if !GLOBAL_CUES.contains(&name) {
            return Err(StoreError::Value(format!("cue must be one of {GLOBAL_CUES:?}")));
        }
        let (stamp, local) = self.stamp(ts);
        let conn = self.conn.lock();
        conn.prepare_cached(
            "INSERT OR REPLACE INTO global_cues (day, name, value, ts, ts_local, source) VALUES (?, ?, ?, ?, ?, ?)",
        )?
        .execute(params![date_iso(day), name, db(value), stamp, local, source])?;
        Ok(())
    }

    pub fn global_cues(&self, day: NaiveDate) -> Result<BTreeMap<String, f64>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare_cached("SELECT name, value FROM global_cues WHERE day = ?")?;
        let rows = st.query_map([date_iso(day)], |r| Ok((get_s(r, 0)?.unwrap_or_default(), num(get_f(r, 1)?))))?;
        let mut out = BTreeMap::new();
        for r in rows {
            let (k, v) = r?;
            out.insert(k, v);
        }
        Ok(out)
    }

    fn capture_spot(&self, day: NaiveDate, kinds: &[&str], latest: bool) -> Result<f64> {
        let (start, end) = day_bounds(day, &self.cfg);
        let caps: Vec<Capture> = self
            .captures_between(&start, &end, &CAPTURE_KINDS)?
            .into_iter()
            .filter(|c| kinds.contains(&c.kind.as_str()))
            .collect();
        let pick = if latest { caps.last() } else { caps.first() };
        match pick {
            None => Ok(f64::NAN),
            Some(c) => Ok(self.load_frame(c.capture_id)?.spot),
        }
    }

    /// Gap between the previous session's close and this session's open, with the global cues.
    ///
    /// Prefers daily bars; falls back to the near-close and just-after-open snapshots.
    pub fn session_gap(&self, day: NaiveDate) -> Result<Option<SessionGap>> {
        let prev = previous_operating_day(day, &self.holidays()?);
        let bars: HashMap<String, DailyBar> =
            self.daily_bars(Some(prev), Some(day))?.into_iter().map(|b| (b.day.clone(), b)).collect();
        let mut prev_close = num(bars.get(&date_iso(prev)).and_then(|b| b.close));
        if !finite(prev_close) {
            prev_close = self.capture_spot(prev, &["eod", "pre_close", "intraday"], true)?;
        }
        let mut day_open = self.capture_spot(day, &["post_open"], false)?;
        if !finite(day_open) {
            day_open = num(bars.get(&date_iso(day)).and_then(|b| b.open));
        }
        if !finite(day_open) {
            day_open = self.capture_spot(day, &SESSION_KINDS, false)?;
        }
        if !(finite(prev_close) && finite(day_open)) {
            return Ok(None);
        }
        let cues = self.global_cues(prev)?;
        Ok(Some(SessionGap {
            day: date_iso(day),
            prev_day: date_iso(prev),
            prev_close,
            open: day_open,
            gap_points: day_open - prev_close,
            gap_pct: (day_open / prev_close - 1.0) * 100.0,
            gift_nifty: cues.get("gift_nifty").copied().unwrap_or(f64::NAN),
            us_close: cues.get("us_close").copied().unwrap_or(f64::NAN),
        }))
    }

    // ---- simulator trades ---------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn open_sim_trade(
        &self,
        trade_id: &str,
        strategy: &str,
        legs: &Value,
        entry_premium: f64,
        sl: f64,
        target: f64,
        market_state: &Value,
        ts: Option<&Dt>,
    ) -> Result<()> {
        let (stamp, local) = self.stamp(ts);
        let conn = self.conn.lock();
        conn.prepare_cached(
            "INSERT INTO sim_trades (trade_id, opened_ts, opened_local, strategy, legs, entry_premium, sl, \
             target, market_state) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )?
        .execute(params![
            trade_id,
            stamp,
            local,
            strategy,
            py_dumps(legs, None),
            db(entry_premium),
            db(sl),
            db(target),
            py_dumps(market_state, None)
        ])?;
        Ok(())
    }

    /// Log an SL, target or other change together with the market state at that moment.
    #[allow(clippy::too_many_arguments)]
    pub fn change_sim_trade(
        &self,
        trade_id: &str,
        field_name: &str,
        old_value: f64,
        new_value: f64,
        reason: &str,
        market_state: &Value,
        ts: Option<&Dt>,
    ) -> Result<()> {
        let (stamp, local) = self.stamp(ts);
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.prepare_cached(
            "INSERT INTO sim_trade_changes (trade_id, ts, ts_local, field, old_value, new_value, reason, market_state) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )?
        .execute(params![
            trade_id,
            stamp,
            local,
            field_name,
            db(old_value),
            db(new_value),
            reason,
            py_dumps(market_state, None)
        ])?;
        if field_name == "sl" || field_name == "target" {
            tx.prepare_cached(&format!("UPDATE sim_trades SET {field_name} = ? WHERE trade_id = ?"))?
                .execute(params![db(new_value), trade_id])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn close_sim_trade(&self, trade_id: &str, reason: &str, exit_value: f64, gd: f64, market_state: &Value, ts: Option<&Dt>) -> Result<()> {
        let (stamp, local) = self.stamp(ts);
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let n = tx
            .prepare_cached(
                "UPDATE sim_trades SET status = 'exited', closed_ts = ?, closed_local = ?, exit_reason = ?, \
                 exit_value = ?, gd = ?, exit_state = ? WHERE trade_id = ? AND status = 'open'",
            )?
            .execute(params![stamp, local, reason, db(exit_value), db(gd), py_dumps(market_state, None), trade_id])?;
        if n != 1 {
            // Python raises inside `with conn:`, which rolls the statement back.
            drop(tx);
            return Err(StoreError::Key(format!("no open simulator trade {trade_id:?}")));
        }
        tx.commit()?;
        Ok(())
    }

    pub fn has_sim_trade(&self, trade_id: &str) -> Result<bool> {
        let conn = self.conn.lock();
        let found = conn.prepare_cached("SELECT 1 FROM sim_trades WHERE trade_id = ?")?.exists([trade_id])?;
        Ok(found)
    }

    /// The trade with its legs, states and every change (as Python's dict).
    pub fn sim_trade_journal(&self, trade_id: &str) -> Result<Value> {
        let conn = self.conn.lock();
        let head = conn
            .prepare_cached("SELECT * FROM sim_trades WHERE trade_id = ?")?
            .query_row([trade_id], row_to_map)
            .optional()?;
        let Some(mut record) = head else { return Err(StoreError::Key(trade_id.to_string())) };
        for key in ["legs", "market_state", "exit_state"] {
            if let Some(Value::String(text)) = record.get(key) {
                if !text.is_empty() {
                    let v = crate::util::py_loads(text).map_err(StoreError::Value)?;
                    record.insert(key.into(), v);
                }
            }
        }
        let mut changes: Vec<Map<String, Value>> = conn
            .prepare_cached("SELECT * FROM sim_trade_changes WHERE trade_id = ?")?
            .query_map([trade_id], row_to_map)?
            .collect::<rusqlite::Result<_>>()?;
        for ch in changes.iter_mut() {
            let state = match ch.get("market_state") {
                Some(Value::String(t)) if !t.is_empty() => crate::util::py_loads(t).map_err(StoreError::Value)?,
                _ => json!({}),
            };
            ch.insert("market_state".into(), state);
        }
        changes.sort_by_key(|c| (c.get("ts").and_then(Value::as_i64), c.get("change_id").and_then(Value::as_i64)));
        record.insert("changes".into(), Value::Array(changes.into_iter().map(Value::Object).collect()));
        Ok(Value::Object(record))
    }

    pub fn log_sim_action(&self, trade_id: Option<&str>, action: &str, detail: &Value, ts: Option<&Dt>) -> Result<()> {
        let (stamp, local) = self.stamp(ts);
        let conn = self.conn.lock();
        conn.prepare_cached("INSERT INTO sim_journal (ts, ts_local, trade_id, action, detail) VALUES (?, ?, ?, ?, ?)")?
            .execute(params![stamp, local, trade_id, action, py_dumps(detail, None)])?;
        Ok(())
    }

    pub fn sim_actions(&self, trade_id: Option<&str>) -> Result<Vec<Value>> {
        let conn = self.conn.lock();
        let rows: Vec<Map<String, Value>> = match trade_id {
            None => conn.prepare_cached("SELECT * FROM sim_journal")?.query_map([], row_to_map)?.collect::<rusqlite::Result<_>>()?,
            Some(t) => conn
                .prepare_cached("SELECT * FROM sim_journal WHERE trade_id = ?")?
                .query_map([t], row_to_map)?
                .collect::<rusqlite::Result<_>>()?,
        };
        let mut out = vec![];
        for mut r in rows {
            let detail = match r.get("detail") {
                Some(Value::String(t)) if !t.is_empty() => crate::util::py_loads(t).map_err(StoreError::Value)?,
                _ => json!({}),
            };
            r.insert("detail".into(), detail);
            out.push(r);
        }
        out.sort_by_key(|r| (r.get("ts").and_then(Value::as_i64), r.get("action_id").and_then(Value::as_i64)));
        Ok(out.into_iter().map(Value::Object).collect())
    }

    // ---- collector log and Parquet export -------------------------------------------------

    pub fn log_collector(&self, level: &str, message: &str, ts: Option<&Dt>) -> Result<()> {
        let (stamp, local) = self.stamp(ts);
        {
            let conn = self.conn.lock();
            conn.prepare_cached("INSERT INTO collector_log (ts, ts_local, level, message) VALUES (?, ?, ?, ?)")?
                .execute(params![stamp, local, level, message])?;
        }
        match level {
            "warning" => log::warn!("{message}"),
            "error" => log::error!("{message}"),
            _ => log::info!("{message}"),
        }
        Ok(())
    }

    pub fn collector_messages(&self, level: Option<&str>) -> Result<Vec<CollectorMessage>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare_cached("SELECT * FROM collector_log")?;
        let rows = st.query_map([], |r| {
            Ok(CollectorMessage {
                ts: get_i(r, 0)?.unwrap_or(0),
                ts_local: get_s(r, 1)?.unwrap_or_default(),
                level: get_s(r, 2)?.unwrap_or_default(),
                message: get_s(r, 3)?.unwrap_or_default(),
            })
        })?;
        let mut out = vec![];
        for r in rows {
            let r = r?;
            if level.map(|l| r.level == l).unwrap_or(true) {
                out.push(r);
            }
        }
        Ok(out)
    }

    /// Parquet export: the Rust build has no Parquet writer (as Python without pandas/pyarrow), so this logs
    /// and returns None.
    pub fn export_day_parquet(&self, _day: NaiveDate, _out_dir: Option<&Path>) -> Option<std::path::PathBuf> {
        log::warn!("Parquet libraries not installed; skipping export");
        None
    }
}

// --------------------------------------------------------------------------------------------
// Feeds and the collector
// --------------------------------------------------------------------------------------------

/// Why a feed call failed. `NotImplemented` passes through the collector (Python's `NotImplementedError`).
#[derive(Clone, Debug, PartialEq)]
pub enum FeedError {
    NotImplemented(String),
    Other(String),
}

impl std::fmt::Display for FeedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FeedError::NotImplemented(m) | FeedError::Other(m) => f.write_str(m),
        }
    }
}

/// What the collector needs from a market data feed. Optional calls return None by default (a feed without
/// `fetch_global_cues` / `fetch_news` in Python).
pub trait Feed {
    /// `getattr(feed, "name", "feed")`.
    fn name(&self) -> String {
        "feed".into()
    }
    fn fetch_frame(&mut self, now: &Dt) -> std::result::Result<ChainFrame, FeedError>;
    /// GIFT Nifty and the US close (`{"gift_nifty": .., "us_close": ..}`), in the feed's order.
    fn fetch_global_cues(&mut self, _now: &Dt) -> Option<Vec<(String, f64)>> {
        None
    }
    /// Headlines: `[{"ts", "headline", "source"?, "importance"?, "topic"?}]`.
    fn fetch_news(&mut self, _now: &Dt) -> Option<Vec<Value>> {
        None
    }
}

/// Captures the chain on a fixed grid during market hours plus one end-of-day snapshot.
///
/// `step(now)` decides and performs at most one action and returns its name, which keeps the schedule testable
/// with a fake clock; `run_loop()` repeats it unattended.
pub struct Collector<F: Feed> {
    pub feed: F,
    pub store: Arc<TelemetryStore>,
    pub cfg: Settings,
    clock: Box<dyn Fn() -> Dt + Send + Sync>,
    pause: Box<dyn FnMut(f64) + Send>,
    last_slot: Option<Dt>,
    eod_day: Option<NaiveDate>,
    holidays: Holidays,
    holidays_day: Option<NaiveDate>,
    tagged: HashMap<&'static str, NaiveDate>,
    /// `news_collector`: also keep the feed's headlines after every intraday snapshot.
    pub collect_news: bool,
}

impl<F: Feed> Collector<F> {
    /// `Collector(feed, store, cfg, clock, pause)`; None uses the store's settings, the wall clock and sleep.
    pub fn new(
        feed: F,
        store: Arc<TelemetryStore>,
        cfg: Option<&Settings>,
        clock: Option<Box<dyn Fn() -> Dt + Send + Sync>>,
        pause: Option<Box<dyn FnMut(f64) + Send>>,
    ) -> Result<Collector<F>> {
        let cfg = cfg.cloned().unwrap_or_else(|| store.cfg.clone());
        let clock_cfg = cfg.clone();
        let holidays = store.holidays()?;
        Ok(Collector {
            feed,
            store,
            cfg,
            clock: clock.unwrap_or_else(|| Box::new(move || now_local(&clock_cfg))),
            pause: pause.unwrap_or_else(|| Box::new(|s: f64| std::thread::sleep(std::time::Duration::from_secs_f64(s.max(0.0))))),
            last_slot: None,
            eod_day: None,
            holidays,
            holidays_day: None,
            tagged: HashMap::new(),
            collect_news: false,
        })
    }

    /// Tag the first grid capture after the open window and after the near-close time.
    fn session_kind(&self, now: &Dt, open_dt: &Dt) -> Result<&'static str> {
        let day = now.date_naive();
        let post_open_at = *open_dt + Duration::minutes(self.cfg.post_open_minutes);
        let pre_close_at = combine(day, self.cfg.pre_close_time, &self.cfg);
        for (kind, due) in [("post_open", post_open_at), ("pre_close", pre_close_at)] {
            if *now >= due && self.tagged.get(kind) != Some(&day) && !self.store.has_capture_kind(day, kind)? {
                return Ok(kind);
            }
        }
        Ok("intraday")
    }

    fn store_cues(&mut self, now: &Dt) -> Result<()> {
        let cues = self.feed.fetch_global_cues(now);
        let name = self.feed.name();
        for (k, v) in cues.unwrap_or_default() {
            if GLOBAL_CUES.contains(&k.as_str()) && finite(v) {
                self.store.save_global_cue(now.date_naive(), &k, v, &name, Some(now))?;
            }
        }
        Ok(())
    }

    /// One snapshot with retries; None when every attempt failed (each failure is logged).
    pub fn capture(&mut self, now: &Dt, kind: &str) -> Result<Option<i64>> {
        let attempts = self.cfg.capture_retries.max(1);
        for attempt in 1..=attempts {
            let err = match self.feed.fetch_frame(now) {
                Ok(frame) => match self.store.save_frame(&frame, kind) {
                    Ok(id) => return Ok(Some(id)),
                    Err(e) => e.to_string(),
                },
                Err(FeedError::NotImplemented(m)) => return Err(StoreError::NotImplemented(m)),
                Err(FeedError::Other(m)) => m,
            };
            self.store.log_collector("error", &format!("{kind} snapshot attempt {attempt} failed: {err}"), Some(now))?;
            if attempt < attempts {
                (self.pause)(self.cfg.capture_retry_pause_seconds);
            }
        }
        Ok(None)
    }

    fn refresh_holidays(&mut self, day: NaiveDate) -> Result<()> {
        if self.holidays_day != Some(day) {
            self.holidays = self.store.holidays()?;
            self.holidays_day = Some(day);
        }
        Ok(())
    }

    pub fn step(&mut self, now: Option<&Dt>) -> Result<&'static str> {
        let now = localize(now.copied().unwrap_or_else(|| (self.clock)()), &self.cfg);
        let status = self.step_inner(&now)?;
        if self.collect_news && status == "captured" {
            let cfg = self.cfg.clone();
            crate::news::collect_feed_news(&mut self.feed, &self.store, &now, &cfg, None)?;
        }
        Ok(status)
    }

    fn step_inner(&mut self, now: &Dt) -> Result<&'static str> {
        let day = now.date_naive();
        self.refresh_holidays(day)?;
        if !is_operating_day(day, &self.holidays) {
            return Ok("idle");
        }
        let (open_dt, close_dt) = session_bounds(day, &self.cfg);
        if open_dt <= *now && *now <= close_dt {
            let slot = slot_start(now, &open_dt, self.cfg.capture_interval_minutes);
            if Some(slot) == self.last_slot {
                return Ok("waiting");
            }
            self.last_slot = Some(slot);
            let kind = self.session_kind(now, &open_dt)?;
            if self.capture(now, kind)?.is_none() {
                return Ok("failed");
            }
            if kind != "intraday" {
                self.tagged.insert(kind, day);
                if kind == "pre_close" {
                    self.store_cues(now)?;
                }
            }
            return Ok("captured");
        }
        let eod_at = close_dt + Duration::minutes(self.cfg.eod_capture_delay_minutes);
        if *now >= eod_at && self.eod_day != Some(day) {
            if self.store.has_eod(day)? {
                self.eod_day = Some(day);
                return Ok("idle");
            }
            if self.capture(now, "eod")?.is_some() {
                self.eod_day = Some(day);
                self.store.build_daily_bar(day, "own", None)?;
                self.store_cues(now)?;
                return Ok("eod");
            }
            return Ok("failed");
        }
        Ok("idle")
    }

    /// `loop()`: step, pause, repeat (forever with `max_steps` None).
    pub fn run_loop(&mut self, poll_seconds: f64, max_steps: Option<usize>) -> Result<()> {
        let mut steps = 0;
        self.store.log_collector("info", "collector started", None)?;
        while max_steps.map(|m| steps < m).unwrap_or(true) {
            let action = self.step(None)?;
            if matches!(action, "captured" | "eod" | "failed") {
                log::info!("collector: {action}");
            }
            steps += 1;
            (self.pause)(poll_seconds);
        }
        Ok(())
    }
}

// --------------------------------------------------------------------------------------------
// NSE end-of-day importers
// --------------------------------------------------------------------------------------------

pub const DATE_FORMATS: [&str; 8] = ["%Y-%m-%d", "%d-%m-%Y", "%d-%b-%Y", "%d/%m/%Y", "%Y%m%d", "%d-%b-%y", "%d %b %Y", "%d %B %Y"];

const MONTHS: [&str; 12] =
    ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];

/// `datetime.strptime(text, fmt).date()` for the date directives the importers use.
pub fn strptime_date(text: &str, fmt: &str) -> Option<NaiveDate> {
    let t = text.as_bytes();
    let f = fmt.as_bytes();
    let (mut i, mut j) = (0usize, 0usize);
    let (mut year, mut month, mut day) = (1900i32, 1u32, 1u32);
    let digits = |i: &mut usize, min: usize, max: usize| -> Option<u32> {
        let start = *i;
        while *i < t.len() && *i - start < max && t[*i].is_ascii_digit() {
            *i += 1;
        }
        if *i - start < min {
            return None;
        }
        std::str::from_utf8(&t[start..*i]).ok()?.parse().ok()
    };
    while j < f.len() {
        if f[j] == b'%' && j + 1 < f.len() {
            match f[j + 1] {
                b'Y' => year = digits(&mut i, 4, 4)? as i32,
                b'y' => {
                    let y = digits(&mut i, 2, 2)? as i32;
                    year = if y < 69 { 2000 + y } else { 1900 + y };
                }
                b'm' | b'd' => {
                    // a leading space is allowed before a one-digit day, like Python's regex
                    if f[j + 1] == b'd' && i < t.len() && t[i] == b' ' {
                        i += 1;
                    }
                    let start = i;
                    let mut v = digits(&mut i, 1, 2)?;
                    let (lo, hi) = if f[j + 1] == b'm' { (1, 12) } else { (1, 31) };
                    if !(lo..=hi).contains(&v) && i - start == 2 {
                        i = start + 1;
                        v = (t[start] - b'0') as u32;
                    }
                    if !(lo..=hi).contains(&v) {
                        return None;
                    }
                    if f[j + 1] == b'm' {
                        month = v;
                    } else {
                        day = v;
                    }
                }
                b'b' | b'B' => {
                    let rest = text.get(i..)?.to_ascii_lowercase();
                    let full = f[j + 1] == b'B';
                    let (k, len) = MONTHS.iter().enumerate().find_map(|(k, m)| {
                        let name = if full { *m } else { &m[..3] };
                        rest.starts_with(name).then_some((k, name.len()))
                    })?;
                    month = k as u32 + 1;
                    i += len;
                }
                _ => return None,
            }
            j += 2;
        } else if f[j].is_ascii_whitespace() {
            // whitespace in the format matches one or more blanks
            let start = i;
            while i < t.len() && t[i].is_ascii_whitespace() {
                i += 1;
            }
            if i == start {
                return None;
            }
            j += 1;
        } else {
            if i >= t.len() || !t[i].eq_ignore_ascii_case(&f[j]) {
                return None;
            }
            i += 1;
            j += 1;
        }
    }
    if i != t.len() {
        return None;
    }
    NaiveDate::from_ymd_opt(year, month, day)
}

pub fn parse_day(text: &str) -> Result<NaiveDate> {
    let t = text.trim();
    for fmt in DATE_FORMATS {
        if let Some(d) = strptime_date(t, fmt) {
            return Ok(d);
        }
    }
    Err(StoreError::Value(format!("unrecognised date: '{t}'")))
}

/// `_clean(rec)`: keys stripped, empty keys dropped.
fn clean(rec: DictRow) -> DictRow {
    let mut out = DictRow::new();
    for (k, v) in rec {
        if !k.is_empty() {
            out.insert(k.trim().to_string(), v);
        }
    }
    out
}

fn header_aliases(name: &str) -> &'static [&'static str] {
    if name == "day" {
        &["date"]
    } else {
        &[]
    }
}

/// A CSV value by its mapped header: exact first, then ignoring case, then the usual aliases.
fn field<'a>(rec: &'a DictRow, name: &str, wanted: Option<&str>) -> Option<&'a Option<String>> {
    let wanted = wanted?;
    if let Some(v) = rec.get(wanted) {
        return Some(v);
    }
    let mut folded: HashMap<String, &Option<String>> = HashMap::new();
    for (k, v) in rec {
        folded.insert(k.to_lowercase(), v);
    }
    std::iter::once(wanted).chain(header_aliases(name).iter().copied()).find_map(|k| folded.get(&k.to_lowercase()).copied())
}

/// `as_float(value)` of a CSV cell (None and blanks are NaN).
fn cell_float(v: Option<&Option<String>>) -> f64 {
    match v {
        Some(Some(s)) => crate::util::py_float(s).unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}

/// `_number(value)`: as_float with thousands commas removed.
fn number(v: Option<&Option<String>>) -> f64 {
    match v {
        Some(Some(s)) => crate::util::py_float(&s.replace(',', "")).unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}

fn cell_text(v: &Option<String>) -> String {
    v.clone().unwrap_or_else(|| "None".into())
}

/// Column map: defaults overridden by `columns` (our name -> CSV header, None for "no such column").
fn column_map(defaults: &[(&str, &str)], columns: Option<&[(&str, Option<&str>)]>) -> IndexMap<String, Option<String>> {
    let mut cols: IndexMap<String, Option<String>> =
        defaults.iter().map(|(k, v)| (k.to_string(), Some(v.to_string()))).collect();
    for (k, v) in columns.unwrap_or(&[]) {
        cols.insert(k.to_string(), v.map(str::to_string));
    }
    cols
}

fn read_csv_file(path: &Path) -> Result<Vec<DictRow>> {
    let text = std::fs::read_to_string(path)?;
    Ok(crate::util::dict_reader(crate::util::strip_bom(&text)).1)
}

pub const BAR_COLUMNS: [(&str, &str); 6] =
    [("day", "day"), ("open", "open"), ("high", "high"), ("low", "low"), ("close", "close"), ("vix_close", "vix_close")];
pub const VIX_COLUMNS: [(&str, &str); 2] = [("day", "day"), ("vix_close", "close")];
pub const NSE_CHAIN_COLUMNS: [(&str, &str); 8] = [
    ("day", "day"),
    ("expiry", "expiry"),
    ("strike", "strike"),
    ("kind", "kind"),
    ("ltp", "ltp"),
    ("volume", "volume"),
    ("oi", "oi"),
    ("spot", "spot"),
];
pub const OPTIONAL_CHAIN_FIELDS: [&str; 5] = ["bid", "ask", "bid_qty", "ask_qty", "iv"];

/// Import daily spot bars (and VIX close when present). `columns` maps our names to CSV headers.
pub fn import_nse_daily_bars(store: &TelemetryStore, path: &Path, columns: Option<&[(&str, Option<&str>)]>, source: &str) -> Result<usize> {
    let cols = column_map(&BAR_COLUMNS, columns);
    let c = |k: &str| cols.get(k).cloned().flatten();
    let mut count = 0;
    for rec in read_csv_file(path)? {
        let rec = clean(rec);
        let Some(Some(day)) = field(&rec, "day", c("day").as_deref()) else {
            return Err(StoreError::Value(format!("no '{}' column in {}", c("day").unwrap_or_default(), path.display())));
        };
        store.save_daily_bar(
            parse_day(day)?,
            number(field(&rec, "open", c("open").as_deref())),
            number(field(&rec, "high", c("high").as_deref())),
            number(field(&rec, "low", c("low").as_deref())),
            number(field(&rec, "close", c("close").as_deref())),
            number(field(&rec, "vix_close", c("vix_close").as_deref())),
            source,
        )?;
        count += 1;
    }
    Ok(count)
}

/// Closing VIX per day from a separate CSV, written into the daily bars already stored for those days.
/// Returns (bars updated, days with no stored bar).
pub fn import_nse_vix(store: &TelemetryStore, path: &Path, columns: Option<&[(&str, Option<&str>)]>) -> Result<(usize, usize)> {
    let cols = column_map(&VIX_COLUMNS, columns);
    let c = |k: &str| cols.get(k).cloned().flatten();
    let (mut updated, mut missing) = (0, 0);
    for rec in read_csv_file(path)? {
        let rec = clean(rec);
        let Some(Some(day)) = field(&rec, "day", c("day").as_deref()) else {
            return Err(StoreError::Value(format!("no '{}' column in {}", c("day").unwrap_or_default(), path.display())));
        };
        let value = number(field(&rec, "vix_close", c("vix_close").as_deref()));
        if !finite(value) {
            continue;
        }
        if store.set_vix_close(parse_day(day)?, value)? {
            updated += 1;
        } else {
            missing += 1;
        }
    }
    Ok((updated, missing))
}

/// Import end-of-day chain rows, one stored snapshot per day, stamped at market close.
///
/// `kind_values` maps the file's own upper/lower codes to "U" / "L". When the file has no spot column, the
/// day's close from daily_bars is used.
pub fn import_nse_chain(
    store: &TelemetryStore,
    path: &Path,
    columns: Option<&[(&str, Option<&str>)]>,
    kind_values: Option<&[(&str, &str)]>,
    source: &str,
) -> Result<usize> {
    let cols = column_map(&NSE_CHAIN_COLUMNS, columns);
    let c = |k: &str| cols.get(k).cloned().flatten();
    let mut kinds: HashMap<String, Kind> = HashMap::new();
    for (k, v) in kind_values.unwrap_or(&[("U", "U"), ("L", "L")]) {
        kinds.insert(k.trim().to_lowercase(), Kind::parse(v).map_err(StoreError::Value)?);
    }
    let mut by_day: BTreeMap<NaiveDate, Vec<ChainRow>> = BTreeMap::new();
    let mut spots: HashMap<NaiveDate, f64> = HashMap::new();
    let get = |rec: &DictRow, key: Option<String>| -> Option<Option<String>> { key.and_then(|k| rec.get(&k).cloned()) };
    let need = |rec: &DictRow, key: &str| -> Result<String> {
        match c(key).and_then(|k| rec.get(&k).cloned()) {
            Some(v) => Ok(cell_text(&v)),
            None => Err(StoreError::Key(c(key).unwrap_or_else(|| "None".into()))),
        }
    };
    for rec in read_csv_file(path)? {
        let rec = clean(rec);
        let raw_kind = match get(&rec, c("kind")) {
            None => String::new(),
            Some(v) => cell_text(&v),
        }
        .trim()
        .to_lowercase();
        let Some(&kind) = kinds.get(&raw_kind) else { continue };
        let day = parse_day(&need(&rec, "day")?)?;
        let strike_text = need(&rec, "strike")?;
        let strike = crate::util::py_float(&strike_text)
            .ok_or_else(|| StoreError::Value(format!("could not convert string to float: '{strike_text}'")))?;
        let mut row = ChainRow::new(parse_day(&need(&rec, "expiry")?)?, strike, kind);
        row.ltp = cell_float(get(&rec, c("ltp")).as_ref());
        row.volume = cell_float(get(&rec, c("volume")).as_ref());
        row.oi = cell_float(get(&rec, c("oi")).as_ref());
        row = row.normalized();
        for name in OPTIONAL_CHAIN_FIELDS {
            if cols.contains_key(name) {
                let v = cell_float(get(&rec, c(name)).as_ref());
                match name {
                    "bid" => row.bid = v,
                    "ask" => row.ask = v,
                    "bid_qty" => row.bid_qty = v,
                    "ask_qty" => row.ask_qty = v,
                    _ => row.iv = v,
                }
            }
        }
        by_day.entry(day).or_default().push(row);
        let spot = match c("spot").filter(|s| !s.is_empty()) {
            Some(k) => cell_float(rec.get(&k)),
            None => f64::NAN,
        };
        if finite(spot) {
            spots.entry(day).or_insert(spot);
        }
    }
    let bars: HashMap<String, DailyBar> = store.daily_bars(None, None)?.into_iter().map(|b| (b.day.clone(), b)).collect();
    let n = by_day.len();
    for (day, rows) in by_day {
        let spot = spots.get(&day).copied().unwrap_or_else(|| num(bars.get(&date_iso(day)).and_then(|b| b.close)));
        let mut frame = ChainFrame::new(session_bounds(day, &store.cfg).1, spot);
        frame.rows = rows;
        frame.source = source.to_string();
        store.save_frame(&frame, "import")?;
    }
    Ok(n)
}

/// The weekday name Python's `strftime("%A")` gives.
pub fn weekday_name(day: NaiveDate) -> &'static str {
    ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"][day.weekday().num_days_from_monday() as usize]
}

/// `strike_key` re-exported for the modules that key maps by strike.
pub fn skey(strike: f64) -> i64 {
    strike_key(strike)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_like_strptime() {
        let d = |y, m, dd| NaiveDate::from_ymd_opt(y, m, dd).unwrap();
        assert_eq!(parse_day("05-Jan-2026").unwrap(), d(2026, 1, 5));
        assert_eq!(parse_day("05 Jan 2026").unwrap(), d(2026, 1, 5));
        assert_eq!(parse_day("5 January 2026").unwrap(), d(2026, 1, 5));
        assert_eq!(parse_day("20260105").unwrap(), d(2026, 1, 5));
        assert_eq!(parse_day("2026-01-05").unwrap(), d(2026, 1, 5));
        assert_eq!(parse_day("05/01/2026").unwrap(), d(2026, 1, 5));
        assert_eq!(parse_day("05-JAN-26").unwrap(), d(2026, 1, 5));
        assert!(parse_day("31-Feb-2026").is_err());
    }
}
