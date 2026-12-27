//! Which files are the desk. In its folder that is everything but the names below; outside it a fixed list of places.
//! The same rules say what goes into a zip, what an import takes away, and what a zip may write, so a zip can never
//! reach a file that is not the desk's.

use std::path::{Path, PathBuf};

use crate::{say, Config, Res};

/// In the desk's data folder: requests to the backup, and an uploaded zip.
pub const INBOX: &str = "backup-in";

/// Folders at the top of the desk's folder that stay out: another person's desk, the old Python programs, release backups.
const TOP_OUT: [&str; 3] = ["users", "venv", "session-rescue"];
const TOP_OUT_STARTS: [&str; 5] = ["backup-", "before-", "pre-migration", "python-sessions", "."];
/// Folders in data/: release backups, and the brokers' instrument lists, which every desk downloads again each morning.
const DATA_OUT: [&str; 2] = ["instruments", "session-backups"];
const DATA_OUT_STARTS: [&str; 3] = ["backup-", "replaced-", "desk-before-"];
/// Old copies beside the files in use, and files a program was still writing.
const NAME_OUT: [&str; 6] = [".bak-", ".before-", ".set-aside-", ".fresh-after-", ".sync-tmp", ".retired-"];
const ENDS_OUT: [&str; 4] = [".new", ".tmp", ".new.gz", ".part"];
/// A database's side files: a copy is made without them, and an import takes them away.
pub const SIDE: [&str; 3] = ["-wal", "-shm", "-journal"];

/// What a running desk keeps through an import: who logged in may not be made to disappear by bringing back an old copy.
const STAYS: [&str; 1] = [".logins.jsonl"];

fn is_side(name: &str) -> bool {
    SIDE.iter().any(|s| name.strip_suffix(s).is_some_and(|n| n.ends_with(".db")))
}

/// Whether a path in the desk's folder (with /, relative to it) is part of the desk.
pub fn wanted(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    if parts.iter().any(|p| p.is_empty() || *p == "." || *p == "..") {
        return false;
    }
    let (top, name) = (parts[0], parts[parts.len() - 1]);
    if top != ".config" && (TOP_OUT.contains(&top) || TOP_OUT_STARTS.iter().any(|s| top.starts_with(s))) {
        return false;
    }
    if top == "data" && parts.len() > 1 && (DATA_OUT.contains(&parts[1]) || DATA_OUT_STARTS.iter().any(|s| parts[1].starts_with(s))) {
        return false;
    }
    // the recorders' own copy of today's instrument list
    if rel.starts_with("data/recorder/indstocks_") {
        return false;
    }
    !parts.iter().any(|p| NAME_OUT.iter().any(|s| p.contains(s)) || *p == "__pycache__") && !ENDS_OUT.iter().any(|s| name.ends_with(s))
}

pub fn stays(rel: &str) -> bool {
    STAYS.iter().any(|s| rel.ends_with(s))
}

/// The trades and settings: what the small zip for Telegram holds, with the models when they fit.
pub fn small(rel: &str) -> bool {
    rel.starts_with(".config/") || (rel.starts_with("data/") && rel.matches('/').count() == 1) || rel.starts_with("data/shared/") || rel.ends_with(".db")
}
/// What was recorded on a day and doesn't change after it: option minutes, footprints, quotes. Packed files in data/.
pub fn recording(rel: &str) -> bool {
    rel.starts_with("data/") && rel.ends_with(".gz") && wanted(rel)
}
pub fn model(rel: &str) -> bool {
    rel.contains("trained/")
}

/// Every file of the desk under `root`, sorted, as (relative path, is a link). `side`: the databases' side files too.
pub fn walk(root: &Path, side: bool) -> Res<Vec<(String, bool)>> {
    fn go(root: &Path, rel: &str, side: bool, out: &mut Vec<(String, bool)>) -> Res<()> {
        let dir = if rel.is_empty() { root.to_path_buf() } else { root.join(rel) };
        let list = match std::fs::read_dir(&dir) {
            Ok(l) => l,
            // a folder that went away meanwhile
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !rel.is_empty() => return Ok(()),
            Err(e) => return Err(format!("{}: {e}", dir.display())),
        };
        for e in list {
            let e = e.map_err(say(dir.display()))?;
            let Some(name) = e.file_name().to_str().map(str::to_string) else { continue };
            let path = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            if !wanted(&path) || (!side && is_side(&name)) {
                continue;
            }
            let t = e.file_type().map_err(say(dir.display()))?;
            if t.is_symlink() {
                out.push((path, true));
            } else if t.is_dir() {
                go(root, &path, side, out)?;
            } else if t.is_file() {
                out.push((path, false));
            }
        }
        Ok(())
    }
    let mut out = vec![];
    go(root, "", side, &mut out)?;
    out.sort();
    Ok(out)
}

// ---- outside the desk's folder ------------------------------------------------------------------------------------------

/// Service files, which belong to the version of the program: an import puts them back.
fn unit(name: &str) -> bool {
    (name.starts_with("optionselling-") || name.starts_with("optiondesk-")) && !name.contains("backup") && !name.contains("bharat") && !name.contains("preview")
}

/// A path outside the desk's folder that an import on a running server may write.
pub fn system(abs: &str) -> bool {
    if abs.split('/').skip(1).any(|p| p.is_empty() || p == "." || p == "..") || NAME_OUT.iter().any(|s| abs.contains(s)) {
        return false;
    }
    if let Some(r) = abs.strip_prefix("/etc/systemd/system/") {
        let mut p = r.split('/');
        let (first, second, more) = (p.next().unwrap_or(""), p.next(), p.next());
        return more.is_none()
            && match second {
                None => unit(first) && [".service", ".timer", ".path"].iter().any(|e| first.ends_with(e)),
                Some(c) => unit(first) && first.ends_with(".service.d") && c.ends_with(".conf"),
            };
    }
    false
}

/// Helper scripts. A running server keeps its own: server 1 reaches server 2 through one of them, also in the middle of an
/// import that went wrong.
fn script(abs: &str) -> bool {
    abs.strip_prefix("/usr/local/sbin/").is_some_and(|n| !n.contains('/') && !NAME_OUT.iter().any(|s| n.contains(s)) && ["recorders", "engines-"].iter().any(|s| n.starts_with(s)))
}

/// Paths only a new server gets back: helper scripts, the web address's set-up and certificate, the firewall, the key
/// between the servers.
pub fn bare(abs: &str) -> bool {
    !abs.split('/').skip(1).any(|p| p.is_empty() || p == "." || p == "..")
        && (script(abs) || ["/etc/caddy/Caddyfile", "/etc/iptables/rules.v4", "/root/.ssh/engines_sync", "/root/.ssh/engines_sync.pub", "/root/.ssh/engines_known_hosts"].contains(&abs) || abs.starts_with("/var/lib/caddy/.local/share/caddy/"))
}

/// Every file outside the desk's folder that is there now.
pub fn outside(cfg: &Config, with_bare: bool) -> Vec<String> {
    let mut out = vec![];
    fn go(cfg: &Config, abs: &str, deep: usize, keep: &dyn Fn(&str) -> bool, out: &mut Vec<String>) {
        let Ok(list) = std::fs::read_dir(cfg.sys(abs)) else { return };
        for e in list.flatten() {
            let Some(name) = e.file_name().to_str().map(str::to_string) else { continue };
            let p = format!("{abs}/{name}");
            match e.file_type() {
                Ok(t) if t.is_file() && keep(&p) => out.push(p),
                Ok(t) if t.is_dir() && deep > 0 => go(cfg, &p, deep - 1, keep, out),
                _ => {}
            }
        }
    }
    go(cfg, "/etc/systemd/system", 1, &system, &mut out);
    if with_bare {
        for d in ["/usr/local/sbin", "/etc/caddy", "/etc/iptables", "/root/.ssh"] {
            go(cfg, d, 0, &bare, &mut out);
        }
        go(cfg, "/var/lib/caddy/.local/share/caddy", 6, &bare, &mut out);
    }
    out.sort();
    out
}

/// Where an entry of a zip goes on this server; None when it may not go anywhere here.
pub fn target(cfg: &Config, area: &str, path: &str, new_server: bool) -> Option<PathBuf> {
    match area {
        "desk" if wanted(path) && !is_side(path) => Some(cfg.root.join(path)),
        "system" if system(path) || (new_server && bare(path)) => Some(cfg.sys(path)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_the_desk_and_what_is_not() {
        for p in ["data/desk.db", "data/shared/brokers/token.json", ".config/x", "optionselling-rs", "trained/a.json", "data/replay/a.gz", "src/ui/app.js"] {
            assert!(wanted(p), "{p}");
        }
        for p in ["users/bharat/data/b.db", "venv/bin/python", "backup-dec/x", "data/instruments/x", "data/recorder/indstocks_fno_2026-12-26.csv", "data/desk.db.bak-1", ".import/desk/a", ".undo/mark.json", "data/backup-in/1.req", "a/../b", "data//x", "x.tmp"] {
            assert!(!wanted(p), "{p}");
        }
    }

    #[test]
    fn recordings_are_the_packed_files_of_past_days() {
        for p in ["data/expired_1m/a/b.csv.gz", "data/footprint_sensex/footprint-2026-12-24.jsonl.gz", "data/recorder/quotes/quotes-2026-12-24.csv.gz"] {
            assert!(recording(p) && !small(p), "{p}");
        }
        for p in ["data/desk.db", "data/footprint/footprint-2026-12-24.jsonl", "trained/x.gz", "data/backup-dec/x.gz", "data/shared/day_rules.json"] {
            assert!(!recording(p), "{p}");
        }
    }

    #[test]
    fn a_zip_can_write_only_where_the_desk_lives() {
        for p in ["/etc/systemd/system/optionselling-web.service", "/etc/systemd/system/optiondesk-x.timer", "/etc/systemd/system/optionselling-web.service.d/80-x.conf"] {
            assert!(system(p), "{p}");
        }
        for p in ["/etc/passwd", "/etc/systemd/system/ssh.service", "/etc/systemd/system/optiondesk-backup.service", "/etc/systemd/system/optionselling-bharat.service", "/etc/systemd/system/optiondesk-x.service.d/../../../passwd", "/etc/systemd/system/optiondesk-x/y/z", "/usr/local/sbin/engines-sync-recv", "/root/.ssh/authorized_keys", "/etc/caddy/Caddyfile"] {
            assert!(!system(p), "{p}");
        }
        assert!(bare("/usr/local/sbin/engines-sync-recv") && !bare("/usr/local/sbin/ls") && !bare("/usr/local/sbin/engines-sync.bak-1"));
        assert!(bare("/etc/caddy/Caddyfile") && !bare("/root/.ssh/authorized_keys") && !bare("/var/lib/caddy/.local/share/caddy/../../x"));
    }
}
