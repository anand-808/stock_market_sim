//! The import on one server: files are staged and checked beside the desk while it runs, then swapped by renaming, so the
//! desk is never half old and half new for longer than a moment. What was there moves aside whole and can be put back.
//!
//! In the desk's folder: `.import/` holds the staged files, `.undo/` the desk from before the last import. Files outside the
//! folder are staged and kept in the same places, under `system/`.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::stream::{About, Item};
use crate::system::{Owners, Services};
use crate::{hex, pack, plan, say, Config, Res};

pub struct Swap<'a> {
    cfg: &'a Config,
    owners: Owners,
}

/// Kept in `.undo/` so that a server that stopped in the middle can still find its way back.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Mark {
    /// "out" (files move aside), "in" (new ones move in), "done"; "back" (the old ones move in again)
    phase: String,
    at: i64,
    small: bool,
    /// what ran before, and what the backup says ran then
    before: Vec<String>,
    after: Vec<String>,
    #[serde(default)]
    enabled: Vec<String>,
    /// what the import brought, as (area, path)
    #[serde(default)]
    fresh: BTreeSet<(String, String)>,
}

fn rename(from: &Path, to: &Path) -> Res<()> {
    match std::fs::rename(from, to) {
        // /etc on another disk than /opt
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
            use std::os::unix::fs::MetadataExt;
            let m = std::fs::metadata(from).map_err(say(from.display()))?;
            let half = to.with_extension("moving");
            std::fs::copy(from, &half).map_err(say(to.display()))?;
            let o = Owners::read();
            o.set(&half, &format!("{}:{}", m.uid(), m.gid()), Some(m.mode()))?;
            std::fs::rename(&half, to).and_then(|_| std::fs::remove_file(from)).map_err(say(to.display()))
        }
        r => r.map_err(say(to.display())),
    }
}

/// No link inside the desk's folder may lead a file of the import somewhere else.
fn inside(d: &Path, top: &Path) -> Res<()> {
    let real = |p: &Path| p.canonicalize().map_err(say(p.display()));
    if real(d)?.starts_with(real(top)?) { Ok(()) } else { Err(format!("{} leads out of the desk's folder.", d.display())) }
}

fn there(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

fn wipe(d: &Path) -> Res<()> {
    match std::fs::remove_dir_all(d) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", d.display())),
        _ => Ok(()),
    }
}

impl<'a> Swap<'a> {
    pub fn new(cfg: &'a Config) -> Self {
        Swap { cfg, owners: Owners::read() }
    }
    fn stage_dir(&self) -> PathBuf {
        self.cfg.root.join(".import")
    }
    fn undo_dir(&self) -> PathBuf {
        self.cfg.root.join(".undo")
    }
    /// A file's place in `.import` or `.undo`.
    fn aside(&self, dir: &Path, area: &str, path: &str) -> PathBuf {
        dir.join(area).join(path.trim_start_matches('/'))
    }
    fn place(&self, area: &str, path: &str) -> PathBuf {
        if area == "desk" { self.cfg.root.join(path) } else { self.cfg.sys(path) }
    }

    // ---- staging ----------------------------------------------------------------------------------------------------

    pub fn clear_stage(&self) -> Res<()> {
        wipe(&self.stage_dir())
    }

    /// Takes one file of the zip in, unless this server must not have it. `sum`: what it should be.
    pub fn stage(&self, item: &Item, from: &mut dyn Read, sum: Option<&str>, new_server: bool) -> Res<()> {
        let skip = plan::target(self.cfg, &item.area, &item.path, new_server).is_none();
        if skip {
            // read past it: the bytes are in the way of the next file
            std::io::copy(from, &mut std::io::sink()).map_err(say(&item.path))?;
            return if item.area == "system" && plan::bare(&item.path) { Ok(()) } else { Err(format!("The zip holds a file that is not the desk's ({}).", item.path)) };
        }
        // a recording that is still in its place: taken from there, and compared like any other
        let mut near;
        let from: &mut dyn Read = if item.here {
            if item.area != "desk" || !plan::recording(&item.path) {
                return Err("Only a recording can be taken from the desk itself.".into());
            }
            use std::os::unix::fs::OpenOptionsExt;
            let p = self.cfg.root.join(&item.path);
            near = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(&p).map_err(say(p.display()))?;
            &mut near
        } else {
            from
        };
        crate::private_dir(&self.stage_dir())?;
        let to = self.aside(&self.stage_dir(), &item.area, &item.path);
        let up = to.parent().ok_or("a file without a folder")?;
        std::fs::create_dir_all(up).map_err(say(to.display()))?;
        inside(up, &self.stage_dir())?;
        if let Some(l) = &item.link {
            std::os::unix::fs::symlink(l, &to).map_err(say(to.display()))?;
            return self.owners.set(&to, &item.owner, None);
        }
        let mut f = pack::private_file(&to)?;
        let mut h = Sha256::new();
        // a running desk never comes back with real orders on
        if item.area == "system" && item.path.starts_with("/etc/systemd/system/") {
            let mut t = String::new();
            from.read_to_string(&mut t).map_err(say(&item.path))?;
            h.update(t.as_bytes());
            f.write_all(t.replace(" --allow-live-orders", "").as_bytes()).map_err(say(to.display()))?;
        } else {
            crate::stream::copy_exact(from, item.size, &item.path, |b| {
                h.update(b);
                f.write_all(b).map_err(say("no room for the import"))
            })?;
        }
        // a recording that comes back is as old as it was, so tonight's backup knows it for a finished one
        if let (true, Ok(t)) = (item.time > 0, u64::try_from(item.time)) {
            f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(t)).map_err(say(to.display()))?;
        }
        drop(f);
        if sum.is_some_and(|s| s != hex(&h.finalize())) {
            return Err(format!("{} doesn't match the zip's list.", item.path));
        }
        if item.area == "desk" && item.path.ends_with(".db") && pack::is_db(&to) {
            pack::db_ok(&to)?;
        }
        self.owners.set(&to, &item.owner, Some(item.mode))
    }

    /// Every file in `.import` or `.undo`, as (area, path).
    fn list(dir: &Path) -> Res<BTreeSet<(String, String)>> {
        fn go(top: &Path, at: &Path, area: &str, out: &mut BTreeSet<(String, String)>) -> Res<()> {
            for e in std::fs::read_dir(at).map_err(say(at.display()))? {
                let e = e.map_err(say(at.display()))?;
                if e.file_type().map_err(say(at.display()))?.is_dir() {
                    go(top, &e.path(), area, out)?;
                } else {
                    let r = e.path().strip_prefix(top).map_err(say("a path"))?.to_string_lossy().to_string();
                    out.insert((area.into(), if area == "system" { format!("/{r}") } else { r }));
                }
            }
            Ok(())
        }
        let mut out = BTreeSet::new();
        for a in ["desk", "system"] {
            let d = dir.join(a);
            if d.is_dir() {
                go(&d, &d, a, &mut out)?;
            }
        }
        Ok(out)
    }
    fn staged(&self) -> Res<BTreeSet<(String, String)>> {
        Self::list(&self.stage_dir())
    }

    // ---- the swap ---------------------------------------------------------------------------------------------------

    fn mark(&self, m: &Mark) -> Res<()> {
        crate::write_private(&self.undo_dir().join("mark.json"), &serde_json::to_string(m).map_err(say("a mark"))?)
    }
    fn marked(&self) -> Option<Mark> {
        serde_json::from_str(&std::fs::read_to_string(self.undo_dir().join("mark.json")).ok()?).ok()
    }

    /// Everything of the desk that is there now, as (area, path).
    fn now_there(&self, small: bool) -> Res<Vec<(String, String)>> {
        let mut out: Vec<(String, String)> = plan::walk(&self.cfg.root, true)?.into_iter().map(|(p, _)| ("desk".to_string(), p)).collect();
        if small {
            // the small zip brings trades, settings and models back; the rest stays
            let fresh: BTreeSet<String> = self.staged()?.into_iter().map(|(_, p)| p).collect();
            out.retain(|(_, p)| fresh.contains(p) || plan::SIDE.iter().any(|s| p.strip_suffix(s).is_some_and(|b| fresh.contains(b))));
        } else {
            out.extend(plan::outside(self.cfg, false).into_iter().map(|p| ("system".to_string(), p)));
        }
        Ok(out)
    }

    fn put(&self, dir: &Path, area: &str, path: &str) -> Res<()> {
        let to = self.place(area, path);
        let up = to.parent().ok_or("a file without a folder")?;
        self.make_folder(up)?;
        if area == "desk" {
            inside(up, &self.cfg.root)?;
        }
        rename(&self.aside(dir, area, path), &to)
    }
    fn away(&self, dir: &Path, area: &str, path: &str) -> Res<()> {
        let to = self.aside(dir, area, path);
        std::fs::create_dir_all(to.parent().ok_or("a file without a folder")?).map_err(say(to.display()))?;
        rename(&self.place(area, path), &to)
    }
    /// A folder the desk's user can write to, like the one it stands in.
    fn make_folder(&self, d: &Path) -> Res<()> {
        use std::os::unix::fs::MetadataExt;
        if d.is_dir() {
            return Ok(());
        }
        let up = d.parent().ok_or("a folder without a place")?;
        self.make_folder(up)?;
        std::fs::create_dir(d).map_err(say(d.display()))?;
        let m = std::fs::metadata(up).map_err(say(up.display()))?;
        let mode = if d.file_name().is_some_and(|n| n == ".config" || n == "brokers" || n == "login_codes") { 0o700 } else { m.mode() };
        let owner = if d.starts_with(&self.cfg.root) { format!("{0}:{0}", self.cfg.user) } else { format!("{}:{}", m.uid(), m.gid()) };
        self.owners.set(d, &owner, Some(mode))
    }

    pub fn stop(&self) -> Res<Vec<String>> {
        let s = Services::new(self.cfg);
        let units = s.running()?;
        s.stop(&units)?;
        Ok(units)
    }

    /// With the desk stopped: the old files go aside, the staged ones in. `before`: what ran.
    pub fn swap(&self, about: &About, before: Vec<String>, small: bool, at: i64) -> Res<()> {
        let fresh = self.staged()?;
        if fresh.is_empty() {
            return Err("Nothing is staged on this server.".into());
        }
        let old = self.now_there(small)?;
        wipe(&self.undo_dir())?;
        let undo = self.undo_dir();
        crate::private_dir(&undo)?;
        let mut m = Mark { phase: "out".into(), at, small, before: before.clone(), after: if small { before } else { about.running.clone() }, enabled: if small { vec![] } else { about.enabled.clone() }, fresh: fresh.clone() };
        self.mark(&m)?;
        for (a, p) in &old {
            if !(a == "desk" && plan::stays(p)) {
                self.away(&undo, a, p)?;
            }
        }
        m.phase = "in".into();
        self.mark(&m)?;
        for (a, p) in &fresh {
            // the history of logins is this desk's own, whatever copy comes back
            if !(a == "desk" && plan::stays(p) && there(&self.place(a, p))) {
                self.put(&self.stage_dir(), a, p)?;
            }
        }
        m.phase = "done".into();
        self.mark(&m)?;
        wipe(&self.stage_dir())
    }

    /// Starts what the files in place belong with.
    pub fn start(&self) -> Res<Vec<String>> {
        let m = self.marked().ok_or("There is no import to start.")?;
        let s = Services::new(self.cfg);
        s.reload()?;
        // units that were not there before the import would not come up with the server
        s.enable(&m.after.iter().filter(|u| m.enabled.contains(u)).cloned().collect::<Vec<_>>())?;
        s.start(&m.after)?;
        Ok(m.after)
    }

    pub fn has_undo(&self) -> Option<i64> {
        self.marked().filter(|m| m.phase == "done").map(|m| m.at)
    }
    /// An import that was cut off (the server went down in it).
    pub fn half_done(&self) -> bool {
        self.marked().is_some_and(|m| m.phase != "done")
    }

    /// With the desk stopped: everything as it was before the import. Works from any point the import had reached.
    pub fn back(&self) -> Res<Vec<String>> {
        let mut m = self.marked().ok_or("There is no import to undo.")?;
        let undo = self.undo_dir();
        let gone = self.cfg.root.join(".undone");
        wipe(&gone)?;
        crate::private_dir(&gone)?;
        let kept = Self::list(&undo)?;
        match m.phase.as_str() {
            // nothing new is in place yet, or nothing new any more
            "out" | "back" => {}
            // some of the staged files are in: those that are not staged any more
            "in" => {
                let waiting = self.staged().unwrap_or_default();
                for (a, p) in self.now_there(false)? {
                    let k = (a.clone(), p.clone());
                    if !waiting.contains(&k) && !plan::stays(&p) && (!m.small || m.fresh.contains(&k)) {
                        self.away(&gone, &a, &p)?;
                    }
                }
            }
            _ => {
                for (a, p) in self.now_there(false)? {
                    let ours = !m.small || m.fresh.contains(&(a.clone(), p.clone())) || plan::SIDE.iter().any(|s| p.strip_suffix(s).is_some_and(|b| m.fresh.contains(&(a.clone(), b.to_string()))));
                    if ours && !plan::stays(&p) {
                        self.away(&gone, &a, &p)?;
                    }
                }
            }
        }
        m.phase = "back".into();
        self.mark(&m)?;
        for (a, p) in &kept {
            self.put(&undo, a, p)?;
        }
        wipe(&undo)?;
        wipe(&self.stage_dir())?;
        wipe(&gone)?;
        Services::new(self.cfg).reload()?;
        Ok(m.before)
    }

    /// The old desk is let go after its days are over.
    pub fn forget(&self, before: i64) -> Res<bool> {
        match self.has_undo() {
            Some(at) if at < before => wipe(&self.undo_dir()).map(|_| true),
            _ => Ok(false),
        }
    }
}
