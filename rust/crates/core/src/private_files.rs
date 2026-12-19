//! Where the desk keeps broker credentials: outside the project folder (private_files.py).

use std::path::{Path, PathBuf};

pub const SECRETS_DIR_ENV: &str = "OPTIONSELLING_SECRETS_DIR";

fn expand_user(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return Path::new(&home).join(rest);
        }
    } else if p == "~" {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home);
        }
    }
    PathBuf::from(p)
}

pub fn secrets_dir() -> PathBuf {
    match std::env::var(SECRETS_DIR_ENV) {
        Ok(v) if !v.is_empty() => expand_user(&v),
        _ => expand_user("~/.config/optionselling"),
    }
}

/// Write text to path, readable and writable by the owner only.
pub fn write_private(path: &Path, text: &str) -> std::io::Result<PathBuf> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(text.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(path.to_path_buf())
}

/// The stem whose broker files a desk reads when OPTIONSELLING_BROKER_STEM is not set: another index's desk
/// keeps its database beside the Nifty desk's as `<nifty stem>_<index>.db` (deploy/server_side.sh), so it reads the
/// Nifty desk's files and one token entered on either desk covers both.
pub fn shared_stem(own: &str) -> String {
    let und = crate::underlyings::active();
    if und.is_nifty() {
        return own.to_string();
    }
    match own.strip_suffix(&format!("_{}", und.key)) {
        Some(base) if !base.is_empty() => base.to_string(),
        _ => own.to_string(),
    }
}

/// The private file for one desk's broker settings, e.g. kind "broker" or "groww". None for ":memory:".
pub fn broker_file(db_path: &str, kind: &str) -> Option<PathBuf> {
    if db_path == ":memory:" {
        return None;
    }
    let db = Path::new(db_path);
    // OPTIONSELLING_BROKER_STEM: share another desk's broker files (the Bank Nifty desk uses the Nifty desk's
    // tokens: one INDstocks and Groww login for both indices)
    let stem = match std::env::var("OPTIONSELLING_BROKER_STEM") {
        Ok(v) if !v.trim().is_empty() && !v.contains('/') && !v.contains("..") => v.trim().to_string(),
        _ => shared_stem(&db.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()),
    };
    let target = secrets_dir().join("brokers").join(format!("{stem}.{kind}.json"));
    let legacy = db.with_extension(format!("{kind}.json"));
    if legacy.exists() {
        let moved = (|| -> std::io::Result<()> {
            if !target.exists() {
                let text = std::fs::read_to_string(&legacy)?;
                write_private(&target, &text)?;
                log::warn!("moved broker settings out of the project: {} -> {}", legacy.display(), target.display());
            }
            std::fs::remove_file(&legacy)
        })();
        if let Err(err) = moved {
            log::warn!("could not move {} out of the project: {err}", legacy.display());
        }
    }
    Some(target)
}
