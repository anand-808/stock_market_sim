//! Storage backends (backends.py): SQLite through rusqlite. Parquet export is not part of the Rust build.

use rusqlite::Connection;
use std::path::Path;

/// `open_sqlite(path)`: WAL journal for files, foreign keys on.
pub fn open_sqlite(path: &str) -> rusqlite::Result<Connection> {
    let memory = path == ":memory:";
    if !memory {
        if let Some(parent) = Path::new(path).parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
    }
    let conn = if memory { Connection::open_in_memory()? } else { Connection::open(path)? };
    if !memory {
        conn.pragma_update(None, "journal_mode", "WAL")?;
    }
    conn.pragma_update(None, "foreign_keys", "ON")?;
    // Python's sqlite3 waits up to 5 s for a lock held by the other process (exit guard).
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(conn)
}

pub fn parquet_available() -> bool {
    false
}
