//! Seeding a store from the shipped history (the `seed_*` functions of optionselling/trained/__init__.py).

use crate::telemetry::TelemetryStore;
use crate::util::Result;
use dcore::clock::{date_iso, time_iso};
use dcore::trained::{history_bars, history_cues, history_events};
use rusqlite::params;
use std::collections::{HashMap, HashSet};

/// Copy the shipped history into a store's daily_bars. A day the store already has from an import stays as it
/// is; a day it only built from its own snapshots ("own") is replaced by the shipped bar, which has the true
/// high and low. Returns the number of days added or replaced.
pub fn seed_daily_bars(store: &TelemetryStore) -> Result<usize> {
    let bars = history_bars();
    if bars.is_empty() {
        return Ok(0);
    }
    let mut conn = store.conn();
    let have: HashMap<String, Option<String>> = {
        let mut st = conn.prepare_cached("SELECT day, source FROM daily_bars")?;
        let x = st
            .query_map([], |r| Ok((crate::util::get_s(r, 0)?.unwrap_or_default(), crate::util::get_s(r, 1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        x
    };
    let rows: Vec<_> = bars
        .iter()
        .filter(|b| match have.get(&b.day) {
            None => true,
            Some(src) => src.as_deref() == Some("own"),
        })
        .collect();
    if !rows.is_empty() {
        let tx = conn.transaction()?;
        {
            let mut st = tx.prepare_cached(
                "INSERT OR REPLACE INTO daily_bars (day, open, high, low, close, vix_close, source) VALUES (?, ?, ?, ?, ?, ?, ?)",
            )?;
            for b in &rows {
                st.execute(params![b.day, b.open, b.high, b.low, b.close, b.vix_close, b.source])?;
            }
        }
        tx.commit()?;
    }
    Ok(rows.len())
}

/// Copy the shipped event calendar into a store's events (existing rows stay) and the US close known at each
/// stored day's close into its global_cues (a cue the desk recorded itself stays). Returns (events, cues) added.
pub fn seed_events_and_cues(store: &TelemetryStore) -> Result<(i64, usize)> {
    let mut conn = store.conn();
    let count = |c: &rusqlite::Connection| -> rusqlite::Result<i64> { c.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0)) };
    let before = count(&conn)?;
    {
        let tx = conn.transaction()?;
        {
            let mut st = tx.prepare_cached(
                "INSERT OR IGNORE INTO events (day, at, category, title, importance, source) VALUES (?, ?, ?, ?, ?, ?)",
            )?;
            for e in history_events() {
                st.execute(params![date_iso(e.day), e.at.map(time_iso), e.category, e.title, e.importance, e.source])?;
            }
        }
        tx.commit()?;
    }
    let events = count(&conn)? - before;
    let days: Vec<String> = {
        let mut st = conn.prepare_cached("SELECT day FROM daily_bars")?;
        let x = st.query_map([], |r| Ok(crate::util::get_s(r, 0)?.unwrap_or_default()))?.collect::<rusqlite::Result<_>>()?;
        x
    };
    let have: HashSet<String> = {
        let mut st = conn.prepare_cached("SELECT day FROM global_cues WHERE name = 'us_close'")?;
        let x = st.query_map([], |r| Ok(crate::util::get_s(r, 0)?.unwrap_or_default()))?.collect::<rusqlite::Result<_>>()?;
        x
    };
    let rows: Vec<(String, f64)> = history_cues(&days).into_iter().filter(|(d, _)| !have.contains(d)).collect();
    if !rows.is_empty() {
        let tx = conn.transaction()?;
        {
            let mut st = tx.prepare_cached(
                "INSERT OR IGNORE INTO global_cues (day, name, value, ts, ts_local, source) \
                 VALUES (?, 'us_close', ?, 0, '', 'yahoo history')",
            )?;
            for (d, v) in &rows {
                st.execute(params![d, v])?;
            }
        }
        tx.commit()?;
    }
    Ok((events, rows.len()))
}
