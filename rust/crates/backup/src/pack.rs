//! Making the zip, and reading it back.
//!
//! The zip is an ordinary one with every file locked by AES-256, so any zip program that knows AES opens it with the recovery
//! key. `manifest.json` lists every file with its size and SHA-256, and `manifest.seal` proves that this desk wrote the list.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zip::write::{FileOptions, SimpleFileOptions};
use zip::{AesMode, CompressionMethod, ZipArchive, ZipWriter};

use crate::stream::{copy_exact, About, Item};
use crate::system::Owners;
use crate::{hex, keepsake, key, plan, say, Config, Res};

pub const LIST: &str = "manifest.json";
pub const SEAL: &str = "manifest.seal";
/// A bigger file is looked up first: the same program on both servers is stored once.
const LOOK_UP: u64 = 1 << 20;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub server: u8,
    #[serde(flatten)]
    pub item: Item,
    pub sha256: String,
    /// stored once under this other name
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_as: Option<String>,
    /// a recording that is in this other zip in Drive, under its SHA-256
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<String>,
}
impl Entry {
    pub fn name(&self) -> String {
        entry_name(self.server, &self.item)
    }
}
fn entry_name(server: u8, i: &Item) -> String {
    format!("server{server}/{}/{}", i.area, i.path.trim_start_matches('/'))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    /// "full", "small" or "recordings"
    pub kind: String,
    pub made: i64,
    pub servers: Vec<About>,
    pub files: Vec<Entry>,
}
impl Manifest {
    pub fn open_trades(&self) -> i64 {
        self.servers.iter().flat_map(|s| s.open.values()).sum()
    }
    pub fn of(&self, server: u8) -> Option<&About> {
        self.servers.iter().find(|s| s.server == server)
    }
}

pub struct Packer {
    zip: ZipWriter<BufWriter<File>>,
    key: String,
    seal: String,
    seen: HashMap<String, String>,
    list: Manifest,
    aside: Option<Aside>,
}

/// Recordings go elsewhere: those Drive has already are only named, new ones go into tonight's box.
pub struct Aside {
    pub index: keepsake::Index,
    pub name: String,
    pub to: std::path::PathBuf,
    files: Option<Box<Packer>>,
}
impl Aside {
    pub fn new(index: keepsake::Index, name: &str, to: &Path) -> Aside {
        Aside { index, name: name.into(), to: to.into(), files: None }
    }
}

fn options(key: &str, packed: bool, big: bool) -> FileOptions<'_, 'static, ()> {
    let o = SimpleFileOptions::default().large_file(big).compression_method(if packed { CompressionMethod::Stored } else { CompressionMethod::Deflated }).compression_level(if packed { None } else { Some(6) });
    o.with_aes_encryption(AesMode::Aes256, key)
}

/// Already packed: a second time costs these small processors minutes and saves nothing.
fn is_packed(path: &str) -> bool {
    [".gz", ".zip", ".png", ".xz", ".zst"].iter().any(|e| path.ends_with(e))
}

impl Packer {
    pub fn new(cfg: &Config, to: &Path, kind: &str, made: i64) -> Res<Packer> {
        Packer::with(key::recovery(cfg)?, key::seal(cfg)?, to, kind, made)
    }
    fn with(key: String, seal: String, to: &Path, kind: &str, made: i64) -> Res<Packer> {
        let f = private_file(to)?;
        Ok(Packer {
            zip: ZipWriter::new(BufWriter::with_capacity(1 << 18, f)),
            key,
            seal,
            seen: HashMap::new(),
            aside: None,
            list: Manifest { format: 1, kind: kind.into(), made, servers: vec![], files: vec![] },
        })
    }

    pub fn put_aside(&mut self, a: Aside) {
        self.aside = Some(a);
    }

    /// One recording for tonight's box.
    fn add_kept(&mut self, server: u8, item: &Item, sha256: String, from: &mut dyn Read) -> Res<()> {
        let (key, seal, made) = (self.key.clone(), self.seal.clone(), self.list.made);
        let Some(a) = &mut self.aside else { return Err("no box for recordings".into()) };
        let had = a.index.holds(&sha256).cloned();
        let new = a.files.as_ref().is_some_and(|p| p.seen.contains_key(&sha256));
        if had.is_some() || new {
            // the bytes are in the way of the next file
            std::io::copy(from, &mut std::io::sink()).map_err(say(&item.path))?;
        } else {
            if a.files.is_none() {
                a.files = Some(Box::new(Packer::with(key, seal, &a.to, "recordings", made)?));
            }
            a.files.as_mut().ok_or("no box for recordings")?.write(server, item, sha256.clone(), Some(sha256.clone()), from)?;
        }
        let name = had.unwrap_or_else(|| a.name.clone());
        self.list.files.push(Entry { server, item: item.clone(), sha256, same_as: None, kept: Some(name) });
        Ok(())
    }

    /// `known`: the SHA-256 when it was worked out before.
    pub fn add(&mut self, server: u8, item: &Item, known: Option<String>, from: &mut dyn Read) -> Res<()> {
        let name = entry_name(server, item);
        let mut e = Entry { server, item: item.clone(), sha256: String::new(), same_as: None, kept: None };
        if let (Some(_), Some(k), None, true) = (&self.aside, &known, &item.link, item.area == "desk" && plan::recording(&item.path)) {
            return self.add_kept(server, item, k.clone(), from);
        }
        if let Some(l) = &item.link {
            e.sha256 = hex(&Sha256::digest(l.as_bytes()));
            self.list.files.push(e);
            return Ok(());
        }
        if let Some(first) = known.as_ref().and_then(|k| self.seen.get(k)) {
            // the bytes are in the way of the next file
            std::io::copy(from, &mut std::io::sink()).map_err(say(&item.path))?;
            e.same_as = Some(first.clone());
            e.sha256 = known.unwrap_or_default();
            self.list.files.push(e);
            return Ok(());
        }
        self.write(server, item, name, known, from)
    }

    fn write(&mut self, server: u8, item: &Item, name: String, known: Option<String>, from: &mut dyn Read) -> Res<()> {
        let mut e = Entry { server, item: item.clone(), sha256: String::new(), same_as: None, kept: None };
        self.zip.start_file(name.as_str(), options(&self.key, is_packed(&item.path), item.size > 3 << 30)).map_err(say("the zip"))?;
        let mut h = Sha256::new();
        copy_exact(from, item.size, &item.path, |b| {
            h.update(b);
            self.zip.write_all(b).map_err(say("the zip"))
        })?;
        e.sha256 = hex(&h.finalize());
        if known.is_some_and(|k| k != e.sha256) {
            return Err(format!("{} changed while it was read", item.path));
        }
        self.seen.entry(e.sha256.clone()).or_insert(name);
        self.list.files.push(e);
        Ok(())
    }

    pub fn about(&mut self, a: About) {
        self.list.servers.push(a);
    }

    /// The list, and tonight's box (its list) when there was something new for it.
    pub fn finish(mut self) -> Res<(Manifest, Option<Manifest>)> {
        let new = self.aside.take().and_then(|a| a.files).map(|p| p.finish()).transpose()?.map(|m| m.0);
        let text = serde_json::to_vec(&self.list).map_err(say("the list"))?;
        let tag = key::sign(&self.seal, &text);
        for (n, t) in [(LIST, &text[..]), (SEAL, tag.as_bytes())] {
            self.zip.start_file(n, options(&self.key, false, false)).map_err(say("the zip"))?;
            self.zip.write_all(t).map_err(say("the zip"))?;
        }
        let f = self.zip.finish().map_err(say("the zip"))?.into_inner().map_err(say("the zip"))?;
        f.sync_all().map_err(say("the zip"))?;
        Ok((self.list, new))
    }
}

pub fn private_file(p: &Path) -> Res<File> {
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(d) = p.parent() {
        crate::private_dir(d)?;
    }
    let _ = std::fs::remove_file(p);
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(p).map_err(say(p.display()))
}

// ---- this server's own files --------------------------------------------------------------------------------------------

/// One consistent copy of a database the desk is writing to.
pub fn copy_db(from: &Path, to: &Path) -> Res<()> {
    use rusqlite::{backup::Backup, Connection, OpenFlags};
    let _ = std::fs::remove_file(to);
    let bad = |e: rusqlite::Error| format!("{}: {e}", from.display());
    let src = Connection::open_with_flags(from, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(bad)?;
    src.busy_timeout(std::time::Duration::from_secs(20)).map_err(bad)?;
    let mut dst = Connection::open(to).map_err(bad)?;
    {
        let b = Backup::new(&src, &mut dst).map_err(bad)?;
        // all pages in one step: the copy is of one moment, and a desk that writes in WAL mode is not held up
        b.run_to_completion(i32::MAX, std::time::Duration::from_millis(200), None).map_err(bad)?;
    }
    // the copy is complete by itself, with no side file
    let _ = dst.pragma_update(None, "journal_mode", "delete");
    dst.close().map_err(|(_, e)| bad(e))
}

/// Whether the copy opens and holds together.
pub fn db_ok(p: &Path) -> Res<()> {
    let c = rusqlite::Connection::open_with_flags(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(say(p.display()))?;
    let t: String = c.query_row("PRAGMA quick_check(1)", [], |r| r.get(0)).map_err(say(p.display()))?;
    if t == "ok" { Ok(()) } else { Err(t) }
}

pub fn is_db(p: &Path) -> bool {
    let mut b = [0u8; 16];
    File::open(p).and_then(|mut f| f.read_exact(&mut b)).is_ok() && &b == b"SQLite format 3\0"
}

/// (open paper trades, open real trades) of a database.
pub fn open_trades(p: &Path) -> (Option<i64>, i64) {
    let Ok(c) = rusqlite::Connection::open_with_flags(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else { return (None, 0) };
    let _ = c.busy_timeout(std::time::Duration::from_secs(10));
    let one = |q: &str| c.query_row(q, [], |r| r.get::<_, i64>(0)).ok();
    (one("SELECT count(*) FROM live_trades WHERE status='open'"), one("SELECT count(*) FROM real_trades WHERE open=1").unwrap_or(0))
}

/// Hands every file of this server to `take`: databases as copies made here and now, the rest as it is.
pub fn own_files(cfg: &Config, only: &dyn Fn(&str, &str) -> bool, mut take: impl FnMut(&Item, Option<String>, &mut dyn Read) -> Res<()>) -> Res<About> {
    let owners = Owners::read();
    let tmp = cfg.work.join("db-copy.db");
    crate::private_dir(&cfg.work)?;
    let services = crate::system::Services::new(cfg);
    let mut about = About { server: cfg.server, root: cfg.root.display().to_string(), running: services.running()?, enabled: services.enabled()?, address: address(cfg), ..Default::default() };
    let mut one = |area: &str, path: String, at: &Path, link: bool| -> Res<()> {
        if !only(area, &path) {
            return Ok(());
        }
        // a file that went away between the list and now is not one of this moment's
        let Ok(m) = std::fs::symlink_metadata(at) else { return Ok(()) };
        use std::os::unix::fs::PermissionsExt;
        let mut item = Item { area: area.into(), path, size: m.len(), mode: m.permissions().mode() & 0o7777, owner: owners.of(&m), time: std::os::unix::fs::MetadataExt::mtime(&m), link: None, here: false };
        if link {
            let to = std::fs::read_link(at).map_err(say(at.display()))?;
            item.link = Some(to.to_string_lossy().to_string());
            item.size = 0;
            return take(&item, None, &mut std::io::empty());
        }
        if area == "desk" && item.path.ends_with(".db") && is_db(at) {
            copy_db(at, &tmp)?;
            if let (Some(name), (Some(n), r)) = (counts(cfg, &item.path), open_trades(&tmp)) {
                about.open.insert(name, n);
                about.real += r;
            }
            item.size = std::fs::metadata(&tmp).map_err(say(tmp.display()))?.len();
            let r = File::open(&tmp).map_err(say(tmp.display())).and_then(|f| take(&item, None, &mut BufReader::new(f)));
            let _ = std::fs::remove_file(&tmp);
            return r;
        }
        let known = if (m.len() >= LOOK_UP && !item.path.starts_with("data/")) || (area == "desk" && plan::recording(&item.path) && settled(&m)) { Some(crate::sha256_file(at)?.1) } else { None };
        if area == "desk" && item.path == PROGRAM {
            about.program = known.clone().unwrap_or_default().chars().take(16).collect();
        }
        // a file that grows is taken as long as it was when it was opened
        let f = {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(at).map_err(say(at.display()))?
        };
        item.size = f.metadata().map_err(say(at.display()))?.len();
        take(&item, known, &mut BufReader::with_capacity(1 << 17, f))
    };
    for (p, link) in plan::walk(&cfg.root, false)? {
        let at = cfg.root.join(&p);
        one("desk", p, &at, link)?;
    }
    for p in plan::outside(cfg, true) {
        let at = cfg.sys(&p);
        one("system", p, &at, false)?;
    }
    Ok(about)
}

/// Nobody has written to it for an hour, so it is a finished recording.
fn settled(m: &std::fs::Metadata) -> bool {
    m.modified().ok().and_then(|t| t.elapsed().ok()).is_some_and(|d| d.as_secs() > 3600)
}

pub const PROGRAM: &str = "optionselling-rs";

/// The name a database's open trades are counted under. Server 1 still has the other indices' databases from before they
/// moved to server 2: nothing trades in those, so they don't count.
pub fn counts(cfg: &Config, rel: &str) -> Option<String> {
    let stem = Path::new(rel).file_stem()?.to_string_lossy().to_string();
    let own = cfg.db.as_ref().and_then(|d| d.file_stem()).map(|s| format!("{}_", s.to_string_lossy()));
    match own {
        Some(o) if cfg.server == 1 && !cfg.ssh.is_empty() && stem.starts_with(&o) => None,
        _ => Some(stem),
    }
}

fn address(cfg: &Config) -> String {
    if !cfg.sysroot.as_os_str().is_empty() {
        return String::new();
    }
    crate::system::run("hostname", &["-I"], std::time::Duration::from_secs(5)).ok().and_then(|t| t.split_whitespace().next().map(str::to_string)).unwrap_or_default()
}

// ---- reading a zip ------------------------------------------------------------------------------------------------------

pub struct Zip {
    zip: ZipArchive<BufReader<File>>,
    key: String,
    pub list: Manifest,
    pub sealed: bool,
    /// opened zips with recordings this one names
    pub boxes: Vec<Zip>,
}

fn cant(e: impl std::fmt::Display) -> String {
    format!("The zip is damaged or incomplete ({e}).")
}

impl Zip {
    /// `seal`: this desk's own, to see whether it wrote the zip.
    pub fn open(p: &Path, key: &str, seal: Option<&str>) -> Res<Zip> {
        let f = File::open(p).map_err(say(p.display()))?;
        let mut zip = ZipArchive::new(BufReader::with_capacity(1 << 17, f)).map_err(|e| format!("This is not a whole zip file ({e})."))?;
        let mut read = |name: &str| -> Res<Vec<u8>> {
            let i = zip.index_for_name(name).ok_or("This zip was not made by the desk.")?;
            if !zip.by_index_raw(i).map_err(cant)?.encrypted() {
                return Err("This zip was not made by the desk.".into());
            }
            let e = zip.by_index_decrypt(i, key.as_bytes()).map_err(|e| match e {
                zip::result::ZipError::InvalidPassword => "This zip is locked with another recovery key.".to_string(),
                e => cant(e),
            })?;
            let mut out = vec![];
            e.take(64 << 20).read_to_end(&mut out).map_err(cant)?;
            Ok(out)
        };
        let text = read(LIST)?;
        let tag = read(SEAL)?;
        let sealed = seal.is_some_and(|s| key::signed(s, &text, &String::from_utf8_lossy(&tag)));
        let list: Manifest = serde_json::from_slice(&text).map_err(cant)?;
        if list.format != 1 {
            return Err("This zip was made by a newer desk.".into());
        }
        Ok(Zip { zip, key: key.into(), list, sealed, boxes: vec![] })
    }

    /// Whether this box holds a recording, and that it is what its name says.
    pub fn has(&self, sha256: &str) -> bool {
        self.zip.index_for_name(sha256).is_some()
    }
    pub fn prove(&mut self, sha256: &str, size: u64) -> Res<()> {
        let i = self.zip.index_for_name(sha256).ok_or_else(|| cant("a recording is missing"))?;
        let mut f = self.zip.by_index_decrypt(i, self.key.as_bytes()).map_err(cant)?;
        let mut h = Sha256::new();
        let n = std::io::copy(&mut f, &mut h).map_err(cant)?;
        if n == size && hex(&h.finalize()) == sha256 { Ok(()) } else { Err("One of the recordings in Google Drive is damaged.".into()) }
    }

    /// In a box a file's name is its SHA-256.
    fn name_of(&self, e: &Entry) -> String {
        if self.list.kind == "recordings" { e.sha256.clone() } else { e.same_as.clone().unwrap_or_else(|| e.name()) }
    }

    /// Reads one file of the list.
    pub fn read(&mut self, e: &Entry, use_it: impl FnOnce(&mut dyn Read) -> Res<()>) -> Res<()> {
        if e.item.link.is_some() {
            return use_it(&mut std::io::empty());
        }
        if e.kept.is_some() {
            for b in &mut self.boxes {
                if let Some(i) = b.zip.index_for_name(&e.sha256) {
                    let mut f = b.zip.by_index_decrypt(i, b.key.as_bytes()).map_err(cant)?;
                    return use_it(&mut f);
                }
            }
            return Err(format!("The recording {} is not in any zip that is here.", e.item.path));
        }
        let name = self.name_of(e);
        let i = self.zip.index_for_name(&name).ok_or_else(|| cant(format!("{name} is missing")))?;
        let mut f = self.zip.by_index_decrypt(i, self.key.as_bytes()).map_err(cant)?;
        use_it(&mut f)
    }

    /// Reads all of it: every file against the list, nothing that is not on it, and every database opened.
    pub fn check(&mut self, tmp: &Path) -> Res<()> {
        let files = self.list.files.clone();
        let stored: BTreeSet<String> = files.iter().filter(|e| e.item.link.is_none() && e.same_as.is_none() && e.kept.is_none()).map(|e| self.name_of(e)).collect();
        let there: BTreeSet<String> = self.zip.file_names().filter_map(|n| n.ok()).filter(|n| n != LIST && n != SEAL).map(|n| n.into_owned()).collect();
        if stored != there {
            return Err("Files in the zip don't match its list.".into());
        }
        let sums: BTreeMap<String, String> = files.iter().filter(|e| e.same_as.is_none()).map(|e| (e.name(), e.sha256.clone())).collect();
        let mut bad = 0;
        for e in &files {
            // a recording is checked in its box, or where it is used
            if e.kept.is_some() {
                continue;
            }
            if let Some(l) = &e.item.link {
                bad += usize::from(hex(&Sha256::digest(l.as_bytes())) != e.sha256);
                continue;
            }
            if let Some(s) = &e.same_as {
                bad += usize::from(sums.get(s) != Some(&e.sha256));
                continue;
            }
            let db = e.item.area == "desk" && e.item.path.ends_with(".db");
            let r = self.read(e, |r| {
                let mut out = if db { Some(BufWriter::new(private_file(tmp)?)) } else { None };
                let mut h = Sha256::new();
                copy_exact(r, e.item.size, &e.item.path, |b| {
                    h.update(b);
                    out.as_mut().map_or(Ok(()), |o| o.write_all(b)).map_err(say("no room to check the zip"))
                })?;
                // the last read also checks the lock's own seal over the file
                if r.read(&mut [0u8; 1]).map_err(cant)? != 0 || hex(&h.finalize()) != e.sha256 {
                    return Err("differs".into());
                }
                if let Some(mut o) = out {
                    o.flush().map_err(say("no room to check the zip"))?;
                    drop(o);
                    if is_db(tmp) {
                        db_ok(tmp)?;
                    }
                }
                Ok(())
            });
            if let Err(x) = r {
                log::warn!("{}: {x}", e.name());
                bad += 1;
            }
        }
        let _ = std::fs::remove_file(tmp);
        match bad {
            0 => Ok(()),
            1 => Err("One file in the zip doesn't match its list.".into()),
            n => Err(format!("{n} files in the zip don't match their list.")),
        }
    }
}

/// The small zip for Telegram, out of the big one: the same kind of file, so the same import reads it.
pub fn small(cfg: &Config, big: &mut Zip, to: &Path, models: bool) -> Res<u64> {
    let mut p = Packer::new(cfg, to, "small", big.list.made)?;
    for e in big.list.files.clone() {
        if e.item.area == "desk" && (plan::small(&e.item.path) || (models && plan::model(&e.item.path))) && !e.item.path.contains("predictions.db") {
            big.read(&e, |r| p.add(e.server, &e.item, Some(e.sha256.clone()), r))?;
        }
    }
    for a in big.list.servers.clone() {
        p.about(a);
    }
    p.finish()?;
    Ok(std::fs::metadata(to).map_err(say(to.display()))?.len())
}

