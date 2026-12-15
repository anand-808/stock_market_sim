//! Save and restore the desk's in-memory session (port of `optionselling/session_store.py`).
//!
//! Python pickles the live objects; the Rust desk writes the same document as JSON
//! (`{"code": <fingerprint>, "attrs": {name: value}}`): each part of the desk serializes itself through
//! [`SessionState`], and live connections (locks, the store, broker feeds, the Groww client, notifiers,
//! listeners) are simply not part of what it writes. A file from a different build is carried over: missing
//! fields are filled from the fresh desk ([`backfill`]), then `check` runs; only when reading or the check fails
//! is the file set aside (`<name>.set-aside-<time>`, newest 20 kept) and the desk starts fresh.
//!
//! A Python pickle is not JSON, so a session saved by the Python desk is set aside the first time the Rust desk
//! starts (the desk starts fresh; the file stays for export).

use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

/// The parts of the desk that make up "where you were". Broker connections are not here: the desk reconnects
/// those itself from its broker files.
pub const SESSION_ATTRS: [&str; 19] = [
    "seed", "market", "clock", "feed", "prev", "frame", "day_spots", "daily_bars", "sim", "sim_message", "simlab",
    "watched", "generator", "news", "overnight", "autorun", "autorun_steps", "away_log", "away_seq",
];

pub const SET_ASIDE_MARK: &str = ".set-aside-";
pub const KEEP_SET_ASIDE: usize = 20;

static FINGERPRINTS: Lazy<Mutex<HashMap<Vec<String>, String>>> = Lazy::new(|| Mutex::new(HashMap::new()));

/// What identifies the running code: the first 16 hex digits of a SHA-256 over this program's executable (in
/// Python: the package's .py files) and `extra_files` (name, then bytes, each), cached per `extra_files`.
pub fn code_fingerprint(extra_files: &[PathBuf]) -> String {
    let key: Vec<String> =
        extra_files.iter().map(|f| std::fs::canonicalize(f).unwrap_or_else(|_| f.clone()).to_string_lossy().into_owned()).collect();
    if let Some(fp) = FINGERPRINTS.lock().get(&key) {
        return fp.clone();
    }
    let mut h = Sha256::new();
    let mut files: Vec<PathBuf> = std::env::current_exe().ok().into_iter().collect();
    files.extend(key.iter().map(PathBuf::from));
    for f in &files {
        h.update(f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().as_bytes());
        h.update(std::fs::read(f).unwrap_or_default());
    }
    let fp = chars16(&misc::util::hex(&h.finalize()));
    FINGERPRINTS.lock().insert(key, fp.clone());
    fp
}

fn chars16(s: &str) -> String {
    s.chars().take(16).collect()
}

/// The desk as the session store sees it.
pub trait SessionState {
    /// The current value of each attribute in `attrs` the desk has (`{a: getattr(state, a)}`), serialized.
    fn session_values(&self, attrs: &[&str]) -> Result<Map<String, Value>, String>;

    /// Put the values back (all or nothing is up to the desk; an error makes the restore fail and roll back).
    fn apply_session_values(&mut self, values: Map<String, Value>) -> Result<(), String>;

    /// Fill what an older build's `saved` value lacks from the fresh desk's value of attribute `name`
    /// (Python's `backfill`). The default treats every JSON object as an object with fields (see [`backfill`]);
    /// a desk whose attribute holds a keyed collection overrides this for it.
    fn backfill_value(&self, _name: &str, saved: &mut Value, fresh: Option<&Value>) {
        backfill(saved, fresh);
    }
}

/// Give values from an older session the fields newer code expects: an object takes the fields of `fresh`
/// (the fresh desk's value) it lacks, recursively; lists recurse without a twin.
///
/// Python fills attributes of its own classes and dataclass defaults, but leaves plain dicts alone; JSON does not
/// tell the two apart, so this fills both (override [`SessionState::backfill_value`] where that matters).
pub fn backfill(value: &mut Value, fresh: Option<&Value>) {
    match value {
        Value::Array(items) => {
            for v in items.iter_mut() {
                backfill(v, None);
            }
        }
        Value::Object(have) => {
            let twin = match fresh {
                Some(Value::Object(t)) => Some(t),
                _ => None,
            };
            if let Some(t) = twin {
                for (k, v) in t {
                    if !have.contains_key(k) {
                        have.insert(k.clone(), v.clone());
                    }
                }
            }
            for (k, v) in have.iter_mut() {
                backfill(v, twin.and_then(|t| t.get(k)));
            }
        }
        _ => {}
    }
}

/// `target.with_suffix(".tmp")`.
fn tmp_path(target: &Path) -> PathBuf {
    target.with_extension("tmp")
}

fn write_private_atomic(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let tmp = tmp_path(target);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut fh = opts.open(&tmp)?;
    fh.write_all(bytes)?;
    drop(fh);
    std::fs::rename(&tmp, target) // never leave a half-written file behind
}

/// Save the session (best effort: on failure it prints why and returns false; the desk keeps working).
pub fn save_session<S: SessionState + ?Sized>(state: &S, path: &Path, attrs: &[&str], extra_files: &[PathBuf]) -> bool {
    let result = (|| -> Result<(), String> {
        let values = state.session_values(attrs)?;
        let doc = json!({"code": code_fingerprint(extra_files), "attrs": values});
        let bytes = serde_json::to_vec(&doc).map_err(|e| format!("TypeError: {e}"))?;
        write_private_atomic(path, &bytes).map_err(|e| format!("OSError: {e}"))
    })();
    match result {
        Ok(()) => true,
        Err(err) => {
            println!("[desk] could not save session: {err}");
            false
        }
    }
}

/// Restore a saved session into `state`. False (and the desk untouched) when there is none or it cannot be used;
/// an unusable file is set aside.
pub fn restore_session<S: SessionState + ?Sized>(
    state: &mut S,
    path: &Path,
    attrs: &[&str],
    extra_files: &[PathBuf],
    check: Option<&dyn Fn(&mut S) -> Result<(), String>>,
) -> bool {
    if !path.exists() {
        return false;
    }
    let before = match state.session_values(attrs) {
        Ok(b) => b,
        Err(err) => {
            println!("[desk] saved session could not be used ({err}); starting fresh (kept as nothing)");
            return false;
        }
    };
    let mut carried = false;
    let result = (|| -> Result<(), String> {
        let bytes = std::fs::read(path).map_err(|e| format!("OSError: {e}"))?;
        let data: Value = serde_json::from_slice(&bytes).map_err(|e| format!("UnpicklingError: {e}"))?;
        let Value::Object(mut data) = data else { return Err("UnpicklingError: not a desk session".into()) };
        let Some(Value::Object(saved)) = data.remove("attrs") else { return Err("UnpicklingError: not a desk session".into()) };
        let same_code = data.get("code").and_then(Value::as_str) == Some(code_fingerprint(extra_files).as_str());
        let mut values = Map::new();
        for (name, mut value) in saved {
            if attrs.contains(&name.as_str()) {
                if !same_code {
                    state.backfill_value(&name, &mut value, before.get(&name));
                }
                values.insert(name, value);
            }
        }
        state.apply_session_values(values)?;
        if let Some(check) = check {
            check(state)?;
        }
        carried = !same_code;
        Ok(())
    })();
    match result {
        Ok(()) => {
            if carried {
                println!("[desk] saved session was from an older version of the code; carried it over");
            }
            true
        }
        Err(err) => {
            // back to the fresh desk, untouched by the half-restored session
            let _ = state.apply_session_values(before);
            let kept = set_aside(path);
            let kept_name = kept.as_ref().and_then(|k| k.file_name()).map(|n| n.to_string_lossy().into_owned());
            println!("[desk] saved session could not be used ({err}); starting fresh (kept as {})", kept_name.as_deref().unwrap_or("nothing"));
            false
        }
    }
}

/// Rename a session file the desk cannot use to `<name>.set-aside-<YYYYmmdd-HHMMSS>` (local time), keeping the
/// newest [`KEEP_SET_ASIDE`]. None when the rename fails.
pub fn set_aside(source: &Path) -> Option<PathBuf> {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
    let name = source.file_name()?.to_string_lossy().into_owned();
    let target = source.with_file_name(format!("{name}{SET_ASIDE_MARK}{stamp}"));
    std::fs::rename(source, &target).ok()?;
    let folder = match source.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let prefix = format!("{name}{SET_ASIDE_MARK}");
    let mut old: Vec<PathBuf> = std::fs::read_dir(&folder)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.file_name().map(|n| n.to_string_lossy().starts_with(&prefix)).unwrap_or(false))
        .collect();
    old.sort();
    if old.len() > KEEP_SET_ASIDE {
        for extra in &old[..old.len() - KEEP_SET_ASIDE] {
            if std::fs::remove_file(extra).is_err() {
                return None;
            }
        }
    }
    Some(target)
}

/// One simulator (its positions and journal) the way sessions are saved: `{"code", "sim"}`.
pub fn sim_to_bytes(sim: &Value) -> Vec<u8> {
    serde_json::to_vec(&json!({"code": code_fingerprint(&[]), "sim": sim})).unwrap_or_default()
}

/// The simulator in a saved session or in [`sim_to_bytes`] output, whatever build saved it. None when there is
/// none; an error when the bytes are not a session this program can read (a Python pickle, say).
pub fn load_sim(data: &[u8]) -> Result<Option<Value>, String> {
    let payload: Value = serde_json::from_slice(data).map_err(|e| format!("UnpicklingError: {e}"))?;
    let Value::Object(mut payload) = payload else { return Ok(None) };
    let sim = match payload.remove("sim") {
        Some(sim) => Some(sim),
        None => match payload.remove("attrs") {
            Some(Value::Object(mut attrs)) => attrs.remove("sim"),
            _ => None,
        },
    };
    Ok(sim.filter(|s| !s.is_null()))
}
