//! The recorders' own database, `<desk database folder>/recorder/recorder.db`. The desk only reads it.

use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OpenFlags};

use crate::{text, Res};

/// Overrides the folder (deploy/recorders uses it when the recorders' files live elsewhere).
pub const DIR_ENV: &str = "OPTIONSELLING_RECORDER_DIR";

pub const SCHEMA: &str = "
-- one row a day, stock and expiry: what trading its near-the-money options costs
CREATE TABLE IF NOT EXISTS quote_days (
    day TEXT NOT NULL, symbol TEXT NOT NULL, expiry TEXT NOT NULL,
    rounds INTEGER, contracts INTEGER,
    quoted_pct REAL,            -- share of readings with both a bid and an ask
    atm_spread_pct REAL,        -- median ask minus bid over the middle, at the money
    atm_spread_rs REAL,
    otm_spread_pct REAL,        -- the same, one to three strikes out of the money
    p90_spread_pct REAL,        -- nine readings in ten were tighter than this
    open_spread_pct REAL,       -- at the money, before 10:00
    lot REAL,
    cost_per_lot REAL,          -- buying and selling one at-the-money lot costs this in spread
    bid_lots REAL, ask_lots REAL, -- median size at the best price
    volume REAL, oi REAL,       -- last reading, the recorded strikes added up
    PRIMARY KEY (day, symbol, expiry)
);
-- each F&O stock's own day (scores the stock models' predictions)
CREATE TABLE IF NOT EXISTS stock_days (
    day TEXT NOT NULL, symbol TEXT NOT NULL, open REAL, high REAL, low REAL, close REAL, prev_close REAL, volume REAL,
    source TEXT, PRIMARY KEY (day, symbol)
);
CREATE TABLE IF NOT EXISTS flow_days (
    day TEXT NOT NULL, symbol TEXT NOT NULL,
    source TEXT NOT NULL,       -- 'nse' (the exchange's end-of-day file, every expiry) or 'broker' (nearest expiries)
    spot REAL,
    call_oi REAL, put_oi REAL, call_oi_chg REAL, put_oi_chg REAL, call_vol REAL, put_vol REAL,
    pcr_oi REAL, pcr_vol REAL,
    iv_expiry TEXT,             -- the first expiry at least 5 days away: IV and skew are read there
    atm_iv REAL, put_iv25 REAL, call_iv25 REAL, skew REAL,
    call_wall REAL, put_wall REAL, -- the strikes with the most call and put OI
    fut_oi REAL, fut_oi_chg REAL,
    made_at TEXT NOT NULL,
    PRIMARY KEY (day, symbol)
);
CREATE INDEX IF NOT EXISTS flow_days_symbol ON flow_days (symbol, day);
-- NSE's participant-wise open positions, in contracts
CREATE TABLE IF NOT EXISTS participant_oi (
    day TEXT NOT NULL, who TEXT NOT NULL,
    fut_index_long REAL, fut_index_short REAL, fut_stock_long REAL, fut_stock_short REAL,
    call_index_long REAL, put_index_long REAL, call_index_short REAL, put_index_short REAL,
    call_stock_long REAL, put_stock_long REAL, call_stock_short REAL, put_stock_short REAL,
    PRIMARY KEY (day, who)
);
-- every reading of every overnight cue
CREATE TABLE IF NOT EXISTS cues (
    day TEXT NOT NULL, at TEXT NOT NULL, name TEXT NOT NULL, value REAL NOT NULL, change_pct REAL,
    as_of TEXT, source TEXT, PRIMARY KEY (day, at, name)
);
-- a day that was fetched has a row in ban_days even when nothing is banned
CREATE TABLE IF NOT EXISTS ban_days (day TEXT PRIMARY KEY, stocks INTEGER NOT NULL, fetched_at TEXT NOT NULL, source TEXT);
CREATE TABLE IF NOT EXISTS ban_list (day TEXT NOT NULL, symbol TEXT NOT NULL, PRIMARY KEY (day, symbol));
CREATE TABLE IF NOT EXISTS results_dates (
    symbol TEXT NOT NULL, day TEXT NOT NULL, source TEXT NOT NULL, purpose TEXT,
    first_seen TEXT NOT NULL, last_seen TEXT NOT NULL, PRIMARY KEY (symbol, day, source)
);
CREATE INDEX IF NOT EXISTS results_dates_day ON results_dates (day);
CREATE TABLE IF NOT EXISTS job_runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT, job TEXT NOT NULL, started_at TEXT NOT NULL, ended_at TEXT,
    status TEXT NOT NULL,       -- running, ok, partly, idle (nothing to do), failed
    detail TEXT, calls INTEGER, bytes INTEGER, peak_mb REAL, cpu_s REAL
);
CREATE INDEX IF NOT EXISTS job_runs_job ON job_runs (job, id);
";

/// The recorders' folder for the desk whose database is `desk_db`. Every index's desk on a machine keeps its
/// database in one folder, so they share one.
pub fn folder(desk_db: &str) -> PathBuf {
    if let Ok(d) = std::env::var(DIR_ENV) {
        if !d.trim().is_empty() {
            return PathBuf::from(d.trim());
        }
    }
    Path::new(desk_db).parent().unwrap_or(Path::new("")).join("recorder")
}

pub fn path(dir: &Path) -> PathBuf {
    dir.join("recorder.db")
}

/// Opens (and makes) the recorders' database for writing.
pub fn open(dir: &Path) -> Res<Connection> {
    std::fs::create_dir_all(dir).map_err(text)?;
    let c = dcore::backends::open_sqlite(&path(dir).to_string_lossy()).map_err(text)?;
    c.execute_batch(SCHEMA).map_err(text)?;
    Ok(c)
}

/// Opens an existing database so that nothing can be written to it; None when there is none.
pub fn open_read_only(p: &Path) -> Option<Connection> {
    if !p.is_file() {
        return None;
    }
    let c = Connection::open_with_flags(p, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).ok()?;
    c.busy_timeout(std::time::Duration::from_secs(5)).ok()?;
    Some(c)
}

pub fn has_table(c: &Connection, name: &str) -> bool {
    c.query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?", [name], |_| Ok(())).is_ok()
}

/// What one job run used and how it ended.
pub struct Run {
    pub id: i64,
}

pub fn start_run(c: &Connection, job: &str, at: &str) -> Res<Run> {
    // a run cut short (a restart, a kill) never closed its row
    c.execute("UPDATE job_runs SET status = 'failed', detail = COALESCE(detail, 'stopped before it finished') WHERE job = ? AND status = 'running'", [job])
        .map_err(text)?;
    c.execute("INSERT INTO job_runs (job, started_at, status) VALUES (?, ?, 'running')", params![job, at]).map_err(text)?;
    Ok(Run { id: c.last_insert_rowid() })
}

impl Run {
    pub fn note(&self, c: &Connection, detail: &str) {
        let _ = c.execute("UPDATE job_runs SET detail = ? WHERE id = ?", params![detail, self.id]);
    }
    pub fn end(&self, c: &Connection, at: &str, status: &str, detail: &str, used: (u64, u64)) -> Res<()> {
        let (mb, cpu) = usage();
        c.execute(
            "UPDATE job_runs SET ended_at = ?, status = ?, detail = ?, calls = ?, bytes = ?, peak_mb = ?, cpu_s = ? WHERE id = ?",
            params![at, status, detail, used.0 as i64, used.1 as i64, mb, cpu, self.id],
        )
        .map_err(text)?;
        // two years of runs are plenty
        c.execute("DELETE FROM job_runs WHERE id < (SELECT MAX(id) FROM job_runs) - 20000", []).map_err(text)?;
        Ok(())
    }
}

/// (peak memory in MB, processor seconds) of this process.
#[cfg(target_os = "linux")]
pub fn usage() -> (f64, f64) {
    // SAFETY: getrusage fills the zeroed struct it is given.
    let u = unsafe {
        let mut u: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut u);
        u
    };
    let s = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    (crate::rnd(u.ru_maxrss as f64 / 1024.0, 1), crate::rnd(s(u.ru_utime) + s(u.ru_stime), 2))
}

#[cfg(not(target_os = "linux"))]
pub fn usage() -> (f64, f64) {
    (0.0, 0.0)
}
