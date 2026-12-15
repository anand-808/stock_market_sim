//! Move paper trades from one desk to another (the phone app's desk into the laptop's); port of
//! `optionselling/desk_merge.py`.
//!
//! A desk that kept its own trades exports them with [`export_bundle`] and the laptop adds them with
//! [`import_bundle`]: the trade history (sim_trades, sim_trade_changes and their sim_journal rows) and the
//! positions themselves, from the running desk and from set-aside sessions. Imported trades get a prefix
//! ("P-R0001"); a trade already imported is skipped, so importing the same file twice changes nothing.
//!
//! Positions travel as the simulator's JSON (see `session_store::sim_to_bytes`):
//! `{"positions": {id: {..., "opened_at": iso, "status": .., "trade_id": ..}}, "actions": [{.., "trade_id", "ts"}]}`.

use crate::session_store::{code_fingerprint, load_sim, sim_to_bytes};
use base64::Engine;
use dcore::clock::Dt;
use rusqlite::types::Value as SqlValue;
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use store::telemetry::TelemetryStore;

pub const FORMAT: &str = "optionselling-desk-export";
pub const VERSION: i64 = 1;
pub const SIM_TABLES: [&str; 3] = ["sim_trades", "sim_trade_changes", "sim_journal"];
pub const TRADE_COLUMNS: [&str; 16] = [
    "trade_id", "opened_ts", "opened_local", "strategy", "legs", "entry_premium", "sl", "target", "market_state", "status",
    "closed_ts", "closed_local", "exit_reason", "exit_value", "gd", "exit_state",
];
pub const CHANGE_COLUMNS: [&str; 8] = ["trade_id", "ts", "ts_local", "field", "old_value", "new_value", "reason", "market_state"];
pub const JOURNAL_COLUMNS: [&str; 5] = ["ts", "ts_local", "trade_id", "action", "detail"];
pub const MAX_IMPORT_BYTES: usize = 20_000_000;
/// The name every saved and set-aside session file carries.
pub const SESSION_FILE_MARK: &str = "session.pickle";

/// The desk as export and import see it.
pub trait MergeDesk {
    /// Whether the desk has a simulator.
    fn has_sim(&self) -> bool;
    /// The running simulator as JSON; None when the desk has none.
    fn sim_json(&self) -> Option<Value>;
    /// The simulator's trade store.
    fn sim_store(&self) -> Option<&TelemetryStore>;
    fn session_path(&self) -> Option<PathBuf>;
    fn db_path(&self) -> String;
    /// (all positions, open positions) of the running simulator.
    fn position_counts(&self) -> (usize, usize);
    /// `opened_at` of the running simulator's position `id`; None when there is no such position.
    fn position_opened_at(&self, id: &str) -> Option<Dt>;
    /// Add a position (the other desk's JSON with its `trade_id` already set to `id`).
    fn add_position(&mut self, id: &str, position: Value) -> Result<(), String>;
    /// Append these journal records to the simulator's actions, sort all of them by [`sort_actions`], and mark
    /// the desk dirty.
    fn finish_import(&mut self, new_actions: Vec<Value>);
}

/// `actions.sort(key=lambda r: r.get("ts") or "")` (stable).
pub fn sort_actions(actions: &mut [Value]) {
    fn key(r: &Value) -> String {
        match r.get("ts") {
            Some(v) if dcore::pyjson::truthy(v) => misc::util::py_str(v),
            _ => String::new(),
        }
    }
    actions.sort_by_cached_key(key);
}

fn b64(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

/// `base64.b64decode` (not validating: characters outside the alphabet are dropped).
pub fn b64decode_loose(text: &str) -> Result<Vec<u8>, String> {
    let kept: String = text.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=')).collect();
    let data_chars = kept.trim_end_matches('=').len();
    if kept.trim_end_matches('=').contains('=') {
        // padding in the middle: Python stops at the first complete quantum; treat as damaged
        return Err("Incorrect padding".into());
    }
    if data_chars % 4 == 1 {
        return Err(format!("Invalid base64-encoded string: number of data characters ({data_chars}) cannot be 1 more than a multiple of 4"));
    }
    let body = kept.trim_end_matches('=');
    let pad = (4 - data_chars % 4) % 4;
    if kept.len() - body.len() < pad {
        return Err("Incorrect padding".into());
    }
    base64::engine::general_purpose::STANDARD_NO_PAD.decode(body).map_err(|e| e.to_string())
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> std::io::Result<TempDir> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let rand = misc::util::hex(&misc::util::random_bytes(6));
        let p = std::env::temp_dir().join(format!("desk-merge-{}-{n}-{rand}", std::process::id()));
        std::fs::create_dir_all(&p)?;
        Ok(TempDir(p))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn placeholders(n: usize) -> String {
    vec!["?"; n].join(", ")
}

fn select_rows(conn: &Connection, sql: &str, ncols: usize) -> rusqlite::Result<Vec<Vec<SqlValue>>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], |r| (0..ncols).map(|i| r.get::<_, SqlValue>(i)).collect::<rusqlite::Result<Vec<_>>>())?;
    rows.collect()
}

/// A small SQLite file with only the paper-trade tables of `conn` (untyped columns, as Python creates them).
pub fn db_bytes(conn: &Connection) -> Result<Vec<u8>, String> {
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let path = tmp.0.join("trades.db");
    {
        let out = Connection::open(&path).map_err(|e| e.to_string())?;
        for (table, cols) in [("sim_trades", &TRADE_COLUMNS[..]), ("sim_trade_changes", &CHANGE_COLUMNS[..]), ("sim_journal", &JOURNAL_COLUMNS[..])] {
            out.execute_batch(&format!("CREATE TABLE {table} ({})", cols.join(", "))).map_err(|e| e.to_string())?;
            let rows = select_rows(conn, &format!("SELECT {} FROM {table}", cols.join(", ")), cols.len()).unwrap_or_default();
            let tx = out.unchecked_transaction().map_err(|e| e.to_string())?;
            {
                let mut ins = tx.prepare(&format!("INSERT INTO {table} VALUES ({})", placeholders(cols.len()))).map_err(|e| e.to_string())?;
                for r in &rows {
                    ins.execute(rusqlite::params_from_iter(r.iter())).map_err(|e| e.to_string())?;
                }
            }
            tx.commit().map_err(|e| e.to_string())?;
        }
    }
    std::fs::read(&path).map_err(|e| e.to_string())
}

/// Saved and set-aside session files next to the desk's session (or its database), sorted.
pub fn session_files<D: MergeDesk + ?Sized>(state: &D) -> Vec<PathBuf> {
    let folder = match state.session_path() {
        Some(base) => base.parent().map(Path::to_path_buf),
        None => {
            let db = state.db_path();
            if db != ":memory:" {
                Some(Path::new(&db).parent().map(Path::to_path_buf).unwrap_or_default())
            } else {
                None
            }
        }
    };
    let Some(mut folder) = folder else { return vec![] };
    if folder.as_os_str().is_empty() {
        folder = PathBuf::from(".");
    }
    if !folder.exists() {
        return vec![];
    }
    let mut out: Vec<PathBuf> = std::fs::read_dir(&folder)
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    p.is_file() && name.contains(SESSION_FILE_MARK) && !name.ends_with(".tmp")
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

/// Everything needed to rebuild this desk's paper trades on another desk.
pub fn export_bundle<D: MergeDesk + ?Sized>(state: &D, source: &str) -> Result<Value, String> {
    let mut sims = vec![];
    if let Some(sim) = state.sim_json() {
        sims.push(json!({"name": "running", "data": b64(&sim_to_bytes(&sim))}));
    }
    let db = match state.sim_store() {
        Some(store) => db_bytes(&store.conn())?,
        None => vec![],
    };
    for path in session_files(state) {
        let data = std::fs::read(&path).map_err(|e| e.to_string())?;
        sims.push(json!({"name": path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), "data": b64(&data)}));
    }
    let (positions, open) = state.position_counts();
    Ok(json!({
        "format": FORMAT,
        "version": VERSION,
        "source": source,
        "code": code_fingerprint(&[]),
        "exported_at": chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string(),
        "db": b64(&db),
        "sims": sims,
        "summary": {"positions": positions, "open": open},
    }))
}

/// `_decode`: the database bytes and the (name, bytes) of each saved simulator.
pub fn decode_bundle(bundle: &Value) -> Result<(Vec<u8>, Vec<(String, Vec<u8>)>), String> {
    let Value::Object(b) = bundle else { return Err("not a desk export file".into()) };
    if b.get("format").and_then(Value::as_str) != Some(FORMAT) {
        return Err("not a desk export file".into());
    }
    let version = match b.get("version") {
        None => 0,
        Some(Value::Number(n)) => n.as_i64().unwrap_or_else(|| n.as_f64().unwrap_or(0.0).trunc() as i64),
        Some(Value::Bool(x)) => *x as i64,
        Some(Value::String(s)) => {
            misc::util::py_int_str(s).ok_or_else(|| format!("invalid literal for int() with base 10: {}", misc::util::py_repr_str(s)))?
        }
        Some(other) => return Err(format!("int() argument must be a string, a bytes-like object or a real number, not {}", misc::util::py_repr(other))),
    };
    if version > VERSION {
        return Err("this export was made by a newer version of the desk; update the laptop first".into());
    }
    let damaged = |e: String| format!("the export file is damaged: {e}");
    let db = match b.get("db") {
        Some(v) if dcore::pyjson::truthy(v) => match v {
            Value::String(s) => b64decode_loose(s).map_err(damaged)?,
            _ => return Err(damaged("argument should be a bytes-like object or ASCII string, not 'object'".into())),
        },
        _ => vec![],
    };
    let mut sims = vec![];
    if let Some(list) = b.get("sims").filter(|v| dcore::pyjson::truthy(v)) {
        let Value::Array(list) = list else { return Err(damaged("'sims' is not a list".into())) };
        for s in list {
            let Value::Object(s) = s else { return Err(damaged("a saved desk is not an object".into())) };
            let name = match s.get("name") {
                Some(v) => misc::util::py_str(v),
                None => "?".into(),
            };
            let data = match s.get("data") {
                Some(Value::String(t)) => b64decode_loose(t).map_err(damaged)?,
                Some(_) => return Err(damaged("argument should be a bytes-like object or ASCII string, not 'object'".into())),
                None => return Err(damaged("'data'".into())),
            };
            sims.push((name, data));
        }
    }
    Ok((db, sims))
}

fn sql_str(v: &SqlValue) -> String {
    match v {
        SqlValue::Null => "None".into(),
        SqlValue::Integer(i) => i.to_string(),
        SqlValue::Real(f) => dcore::pyjson::py_float_repr(*f),
        SqlValue::Text(t) => t.clone(),
        SqlValue::Blob(b) => format!("b{}", misc::util::py_repr_str(&String::from_utf8_lossy(b))),
    }
}

fn parse_opened_at(pos: &Value) -> Option<Dt> {
    let text = pos.get("opened_at")?.as_str()?;
    dcore::clock::parse_dt(text, &dcore::Settings::default())
}

/// Add another desk's paper trades to this one. Returns what was added and skipped.
pub fn import_bundle<D: MergeDesk + ?Sized>(state: &mut D, bundle: &Value, prefix: &str) -> Result<Value, String> {
    let prefix = if prefix.is_empty() { "P-" } else { prefix };
    let (db, sims) = decode_bundle(bundle)?;
    if !state.has_sim() || state.sim_store().is_none() {
        return Err("this desk has no trade store to import into".into());
    }
    let mut trades_added = 0usize;
    let mut trades_skipped = 0usize;
    let mut positions_added = 0usize;
    let mut open_added = 0usize;
    let mut positions_skipped = 0usize;
    let mut unreadable: Vec<String> = vec![];

    // 1. Trade history from the other desk's database.
    let mut imported_ids: HashSet<String> = HashSet::new();
    if !db.is_empty() {
        let tmp = TempDir::new().map_err(|e| e.to_string())?;
        let path = tmp.0.join("other.db");
        std::fs::write(&path, &db).map_err(|e| e.to_string())?;
        let read = (|| -> rusqlite::Result<_> {
            let other = Connection::open(&path)?;
            let trades = select_rows(&other, &format!("SELECT {} FROM sim_trades", TRADE_COLUMNS.join(", ")), TRADE_COLUMNS.len())?;
            let changes =
                select_rows(&other, &format!("SELECT {} FROM sim_trade_changes", CHANGE_COLUMNS.join(", ")), CHANGE_COLUMNS.len())?;
            let journal = select_rows(
                &other,
                &format!("SELECT {} FROM sim_journal WHERE trade_id IS NOT NULL", JOURNAL_COLUMNS.join(", ")),
                JOURNAL_COLUMNS.len(),
            )?;
            Ok((trades, changes, journal))
        })();
        let (trades, changes, journal) = read.map_err(|e| format!("the export's trade history cannot be read: {e}"))?;
        drop(tmp);
        let store = state.sim_store().expect("checked above");
        let conn = store.conn();
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        {
            let mut exists = tx.prepare("SELECT 1 FROM sim_trades WHERE trade_id = ?").map_err(|e| e.to_string())?;
            let mut ins = tx
                .prepare(&format!("INSERT INTO sim_trades ({}) VALUES ({})", TRADE_COLUMNS.join(", "), placeholders(TRADE_COLUMNS.len())))
                .map_err(|e| e.to_string())?;
            for row in &trades {
                let new_id = format!("{prefix}{}", sql_str(&row[0]));
                if exists.exists([&new_id]).map_err(|e| e.to_string())? {
                    trades_skipped += 1;
                    continue;
                }
                let mut vals: Vec<SqlValue> = Vec::with_capacity(row.len());
                vals.push(SqlValue::Text(new_id));
                vals.extend(row[1..].iter().cloned());
                ins.execute(rusqlite::params_from_iter(vals.iter())).map_err(|e| e.to_string())?;
                imported_ids.insert(sql_str(&row[0]));
                trades_added += 1;
            }
            let mut ins = tx
                .prepare(&format!(
                    "INSERT INTO sim_trade_changes ({}) VALUES ({})",
                    CHANGE_COLUMNS.join(", "),
                    placeholders(CHANGE_COLUMNS.len())
                ))
                .map_err(|e| e.to_string())?;
            for r in changes.iter().filter(|r| imported_ids.contains(&sql_str(&r[0]))) {
                let mut vals: Vec<SqlValue> = vec![SqlValue::Text(format!("{prefix}{}", sql_str(&r[0])))];
                vals.extend(r[1..].iter().cloned());
                ins.execute(rusqlite::params_from_iter(vals.iter())).map_err(|e| e.to_string())?;
            }
            let mut ins = tx
                .prepare(&format!("INSERT INTO sim_journal ({}) VALUES ({})", JOURNAL_COLUMNS.join(", "), placeholders(JOURNAL_COLUMNS.len())))
                .map_err(|e| e.to_string())?;
            for r in journal.iter().filter(|r| imported_ids.contains(&sql_str(&r[2]))) {
                let mut vals: Vec<SqlValue> = r[..2].to_vec();
                vals.push(SqlValue::Text(format!("{prefix}{}", sql_str(&r[2]))));
                vals.extend(r[3..].iter().cloned());
                ins.execute(rusqlite::params_from_iter(vals.iter())).map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
    }

    // 2. The positions, so open ones are marked and managed here from now on.
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut new_actions: Vec<Value> = vec![];
    for (name, data) in &sims {
        let other_sim = match load_sim(data) {
            Ok(Some(s)) => s,
            Ok(None) => continue,
            Err(err) => {
                // an export from code too different to read
                unreadable.push(format!("{name}: {err}"));
                continue;
            }
        };
        let empty = Map::new();
        let positions = other_sim.get("positions").and_then(Value::as_object).unwrap_or(&empty);
        let actions: &[Value] = other_sim.get("actions").and_then(Value::as_array).map(|a| a.as_slice()).unwrap_or(&[]);
        for (old_id, pos) in positions {
            let Some(opened_at) = parse_opened_at(pos) else {
                unreadable.push(format!("{name}: position {old_id} has no opened_at"));
                continue;
            };
            let key = (old_id.clone(), dcore::clock::dt_iso(&opened_at));
            if !seen.insert(key) {
                continue;
            }
            let mut new_id = format!("{prefix}{old_id}");
            if let Some(mine_opened) = state.position_opened_at(&new_id) {
                if mine_opened == opened_at {
                    positions_skipped += 1;
                    continue;
                }
                new_id = format!("{new_id}-{}", opened_at.format("%m%d%H%M")); // a different trade that reused the id
                if state.position_opened_at(&new_id).is_some() {
                    positions_skipped += 1;
                    continue;
                }
            }
            let mut pos = pos.clone();
            if let Value::Object(m) = &mut pos {
                m.insert("trade_id".into(), json!(new_id));
            }
            let is_open = pos.get("status").and_then(Value::as_str) == Some("open");
            state.add_position(&new_id, pos)?;
            for rec in actions {
                if rec.get("trade_id").and_then(Value::as_str) == Some(old_id.as_str()) {
                    let mut r = rec.clone();
                    if let Value::Object(m) = &mut r {
                        m.insert("trade_id".into(), json!(new_id));
                    }
                    new_actions.push(r);
                }
            }
            positions_added += 1;
            open_added += is_open as usize;
        }
    }
    state.finish_import(new_actions);
    Ok(json!({
        "trades_added": trades_added,
        "trades_skipped": trades_skipped,
        "positions_added": positions_added,
        "open_added": open_added,
        "positions_skipped": positions_skipped,
        "unreadable": unreadable,
        "prefix": prefix,
    }))
}

/// Parse an uploaded export file.
pub fn bundle_from_json(text: &str) -> Result<Value, String> {
    if text.chars().count() > MAX_IMPORT_BYTES {
        return Err("export file too large".into());
    }
    serde_json::from_str(text).map_err(|e| format!("not a desk export file ({e})"))
}
