//! Server 1's jobs: the nightly backup, and what the page asks for.

use std::os::fd::AsRawFd;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{NaiveTime, Timelike};
use dcore::calendar::Calendar;
use serde_json::Value;

use crate::drive::{Copy, Drive, Turn};
use crate::keepsake::{self, Boxed, Index};
use crate::pack::{self, Packer, Zip};
use crate::server2::{self, State, SwapAsk};
use crate::status::{self, Check, Connect, Last, Status, Undo};
use crate::stream::{About, Item};
use crate::swap::Swap;
use crate::system::{self, Services};
use crate::{ist, key, now, say, telegram, Config, Res, KEEP, KEEP_HERE, UNDO_DAYS};

/// The desk alone on server 1 is up within a minute or two; an old index engine inside it takes longer.
const COME_UP: Duration = Duration::from_secs(8 * 60);

pub struct Jobs<'a> {
    pub cfg: &'a Config,
    pub status: Status,
    /// how long to wait before asking Google again (tests shorten it)
    pub patience: Duration,
}

/// Only one of these runs at a time on a server.
pub struct Turnstile(#[allow(dead_code)] std::fs::File);
impl Turnstile {
    pub fn take(cfg: &Config) -> Res<Option<Turnstile>> {
        crate::private_dir(&cfg.work)?;
        let f = std::fs::OpenOptions::new().create(true).append(true).open(cfg.work.join("lock")).map_err(say("the lock"))?;
        // SAFETY: a lock on a file this process holds open
        Ok((unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0).then_some(Turnstile(f)))
    }
}

impl Turnstile {
    pub fn wait(cfg: &Config, seconds: u64) -> Res<Option<Turnstile>> {
        for _ in 0..seconds {
            if let Some(t) = Turnstile::take(cfg)? {
                return Ok(Some(t));
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        Turnstile::take(cfg)
    }
}

/// From half an hour before the market opens to a quarter past its end the servers belong to the market.
pub fn market_on(at: i64, cal: &Calendar) -> bool {
    let t = ist(at);
    let d = t.date_naive();
    let (open, close) = match cal.hours(d) {
        Some(h) => h,
        None if dcore::clock::is_operating_day(d, &cal.closed()) && cal.operating(d) != Some(false) => (NaiveTime::from_hms_opt(9, 15, 0).expect("a time"), NaiveTime::from_hms_opt(15, 30, 0).expect("a time")),
        None => return false,
    };
    let m = |t: NaiveTime| t.hour() as i64 * 60 + t.minute() as i64;
    (m(open) - 30..m(close) + 15).contains(&m(t.time()))
}

fn calendar(cfg: &Config) -> Calendar {
    let saved = std::fs::read_to_string(cfg.root.join("data/shared/market_calendar.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
    match saved {
        Some(v) => Calendar::nse().with_saved(&v).0,
        None => Calendar::nse(),
    }
}

/// An import needs up to half an hour, and the desk must be up well before the market opens.
const LEAD: i64 = 45 * 60;
const BUSY_SWAP: &str = "The desk can't be swapped from 8 AM to 3:45 PM on a market day. Try again after that.";
const BUSY: &str = "The servers belong to the market from 8:45 AM to 3:45 PM. Try again after that.";

fn when(ts: i64) -> String {
    ist(ts).format("%-d %b, %-I:%M %p").to_string()
}
fn mb(n: u64) -> String {
    format!("{} MB", (n as f64 / 1e6).round().max(1.0))
}
fn html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub fn zip_name(made: i64) -> String {
    format!("OptionDesk-{}.zip", ist(made).format("%Y-%m-%d-%H%M"))
}

impl<'a> Jobs<'a> {
    pub fn new(cfg: &'a Config) -> Self {
        let mut status = status::read(cfg);
        let d = Drive::new(cfg);
        status.drive = d.connected();
        status.telegram = misc::notify::load_telegram(cfg.telegram.as_deref(), None).ok().flatten().is_some();
        status.key_saved = cfg.secrets.join("key-saved").exists();
        Jobs { cfg, status, patience: Duration::from_secs(5) }
    }
    fn drive(&self) -> Drive<'a> {
        let mut d = Drive::new(self.cfg);
        d.patience = self.patience;
        d
    }
    pub fn show(&mut self) {
        if let Err(e) = status::write(self.cfg, &mut self.status) {
            log::error!("the page is not told: {e}");
        }
    }
    fn at(&mut self, i: usize) {
        self.status.at(i);
        self.show();
    }
    fn here(&self) -> PathBuf {
        self.cfg.work.join("here")
    }
    fn tell(&self, text: &str) {
        if let Err(e) = telegram::say(self.cfg, text) {
            log::warn!("not told on Telegram: {e}");
        }
    }
    fn two(&self) -> bool {
        !self.cfg.ssh.is_empty()
    }

    // ---- the backup --------------------------------------------------------------------------------------------------

    /// Makes, checks and sends today's backup.
    pub fn backup(&mut self) -> Res<()> {
        self.status.begin("backup", 0, &["Copy both servers into one locked zip", "Read the whole zip back", "Put it in Google Drive", "Send the small one to Telegram"]);
        self.show();
        let r = self.backup_steps();
        self.status.job = None;
        match &r {
            Ok(l) => {
                let trouble = l.problem.clone();
                self.status.last = Some(l.clone());
                match trouble {
                    None => self.status.say(true, "The backup is made and checked."),
                    Some(t) => {
                        self.tell(&format!("⚠️ <b>Backup made, but not everywhere</b>\n{}", html(&t)));
                        self.status.say(false, t);
                    }
                }
            }
            Err(e) => {
                self.tell(&format!("⚠️ <b>No backup was made</b>\n{}\nThe copies you have are untouched.", html(e)));
                self.status.say(false, e.clone());
            }
        }
        self.show();
        r.map(|_| ())
    }

    fn backup_steps(&mut self) -> Res<Last> {
        let cfg = self.cfg;
        let made = now();
        if market_on(made, &calendar(cfg)) {
            return Err(BUSY.into());
        }
        system::be_gentle();
        let room = system::free_bytes(&cfg.root).unwrap_or(u64::MAX);
        let need = self.status.last.as_ref().map_or(1 << 30, |l| l.size * 5 / 2).max(1 << 30);
        if room < need {
            return Err(format!("Server 1 has only {} of disk left; the backup needs {}.", mb(room), mb(need)));
        }
        self.at(0);
        let part = cfg.work.join("making.zip");
        // with Drive there, recordings go aside; without it the zip is whole by itself
        let mut d = self.drive();
        let box_name = format!("OptionDesk-recordings-{}.zip", ist(made).format("%Y-%m-%d-%H%M%S"));
        let box_part = cfg.work.join("making-recordings.zip");
        let mut index = Index::load(cfg);
        let there = if d.connected() { d.boxes().inspect_err(|e| log::warn!("Drive's recordings can't be listed: {e}")).ok() } else { None };
        let aside = there.as_ref().map(|t| {
            index.compare(t);
            pack::Aside::new(index.clone(), &box_name, &box_part)
        });
        let tidy = || {
            let _ = std::fs::remove_file(&part);
            let _ = std::fs::remove_file(&box_part);
        };
        let (list, new_box) = self.make(&part, made, aside).inspect_err(|_| tidy())?;
        self.at(1);
        let k = key::recovery(cfg)?;
        let mut zip = Zip::open(&part, &k, Some(&key::seal(cfg)?))?;
        zip.check(&cfg.work.join("check.db")).inspect_err(|_| tidy())?;
        if new_box.is_some() {
            Zip::open(&box_part, &k, None)?.check(&cfg.work.join("check.db")).inspect_err(|_| tidy())?;
        }
        let (size, sum) = crate::sha256_file(&part)?;
        let name = zip_name(made);
        crate::private_dir(&self.here())?;
        let zip_at = self.here().join(&name);
        std::fs::rename(&part, &zip_at).map_err(say("the zip"))?;
        self.keep_here();
        let mut last = Last { made, size, checked: true, ..Default::default() };
        let mut trouble: Vec<String> = vec![];

        self.at(2);
        if d.connected() {
            let r = self.to_drive(&mut d, index, new_box.as_ref().map(|b| (box_name.as_str(), box_part.as_path(), b)), &zip_at, &name, &sum, &list);
            let _ = std::fs::remove_file(&box_part);
            match r {
                Ok(old) => {
                    last.drive = true;
                    trouble.extend(old);
                }
                Err(e) => trouble.push(e),
            }
            self.status.room = d.room();
        } else {
            trouble.push("Google Drive is not connected yet, so this copy is only on server 1.".into());
        }

        self.at(3);
        if self.status.telegram {
            match self.small_one(&zip_at, made, size, last.drive, list.open_trades()) {
                Ok(()) => last.telegram = true,
                Err(e) => trouble.push(e),
            }
        }
        if !trouble.is_empty() {
            last.problem = Some(trouble.join(" "));
        }
        Ok(last)
    }

    /// Tonight's new recordings first, then the copy that names them, then what is not needed any more goes: five copies stay,
    /// and the recordings they need. The answer: what went wrong with the tidying, when the new copy itself is safe.
    #[allow(clippy::too_many_arguments)]
    fn to_drive(&mut self, d: &mut Drive, mut index: Index, new: Option<(&str, &Path, &pack::Manifest)>, zip: &Path, name: &str, sum: &str, list: &pack::Manifest) -> Res<Option<String>> {
        let cfg = self.cfg;
        if let Some((n, p, l)) = new {
            let (size, sha256) = crate::sha256_file(p)?;
            let c = d.store_box(p, n, &sha256, l.made)?;
            index.boxes.insert(n.into(), Boxed { id: c.id, sha256, size, made: l.made, files: l.files.iter().map(|e| e.sha256.clone()).collect() });
            // it stays even when the copy after it fails: the next one names it
            index.save(cfg)?;
        }
        let (copies, mut trouble) = d.store(zip, name, sum, list.made, list.open_trades())?;
        if let Some(c) = copies.iter().find(|c| c.sha256.eq_ignore_ascii_case(sum)) {
            index.needs.insert(c.id.clone(), keepsake::needed(list));
        }
        let boxes = d.boxes();
        if let (Ok(boxes), None) = (&boxes, &trouble) {
            for c in index.unneeded(&copies, boxes) {
                match d.erase_box(&c) {
                    Ok(()) => {
                        index.boxes.remove(&c.name);
                    }
                    Err(e) => trouble = Some(format!("Old recordings could not be deleted from Google Drive; the next backup tries again. {e}")),
                }
            }
        }
        index.save(cfg)?;
        self.status.copies = copies;
        self.status.recordings = Some((index.boxes.len(), index.boxes.values().map(|b| b.size).sum()));
        Ok(trouble)
    }

    fn make(&mut self, to: &Path, made: i64, aside: Option<pack::Aside>) -> Res<(pack::Manifest, Option<pack::Manifest>)> {
        let cfg = self.cfg;
        let mut p = Packer::new(cfg, to, "full", made)?;
        if let Some(a) = aside {
            p.put_aside(a);
        }
        let a = pack::own_files(cfg, &|_, _| true, |i, known, r| p.add(1, i, known, r))?;
        p.about(a);
        if self.two() {
            // the engines' server is asked first whether it is there, so that a lost connection doesn't cost a whole zip
            let _: State = server2::ask(cfg, "backup-state", None)?;
            let a = server2::files(cfg, |i, known, r| p.add(2, i, known, r))?;
            p.about(a);
        }
        p.finish()
    }

    fn small_one(&self, big: &Path, made: i64, size: u64, in_drive: bool, trades: i64) -> Res<()> {
        let cfg = self.cfg;
        let to = cfg.work.join("small.zip");
        let mut zip = Zip::open(big, &key::recovery(cfg)?, None)?;
        let mut n = pack::small(cfg, &mut zip, &to, true)?;
        if n > telegram::MOST {
            n = pack::small(cfg, &mut zip, &to, false)?;
        }
        let head = format!("🗄 <b>Backup of {}</b>\n{} with {trades} open paper trades, checked{}.", when(made), mb(size), if in_drive { format!(", in Google Drive (the newest {KEEP} are kept)") } else { ", on server 1 only".into() });
        let r = if n > telegram::MOST {
            telegram::say(cfg, &format!("{head}\nThe small copy is over Telegram's 50 MB, so it is not attached."))
        } else {
            telegram::send_zip(cfg, &to, &zip_name(made).replace("OptionDesk", "OptionDesk-small"), &format!("{head}\nAttached: trades, settings and models, locked with your recovery key."))
        };
        let _ = std::fs::remove_file(&to);
        r
    }

    fn zips_here(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(self.here()).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "zip")).collect();
        v.sort();
        v.reverse();
        v
    }
    fn keep_here(&self) {
        for p in self.zips_here().into_iter().skip(KEEP_HERE) {
            let _ = std::fs::remove_file(p);
        }
    }

    /// The nightly round: the backup, and old undo copies let go.
    pub fn nightly(&mut self) -> Res<()> {
        // the server was off last night and is back in market hours: the watch has told him, tonight makes the next one
        if market_on(now(), &calendar(self.cfg)) {
            return Ok(());
        }
        // server 2 may be starting again, or the line between the two down for a moment: ten minutes cost nothing at night
        for _ in 0..20 {
            if !self.two() || server2::ask::<State>(self.cfg, "backup-state", None).is_ok() {
                break;
            }
            std::thread::sleep(self.patience * 6);
        }
        let r = self.backup();
        let limit = now() - UNDO_DAYS * 86400;
        if Swap::new(self.cfg).forget(limit).unwrap_or(false) || self.status.undo.as_ref().is_some_and(|u| u.until < now()) {
            self.status.undo = None;
            self.show();
        }
        r
    }

    /// An hour and a half later: was there a backup tonight?
    pub fn watch(&mut self) {
        let fresh = self.status.last.as_ref().is_some_and(|l| now() - l.made < 20 * 3600);
        let told = self.status.said.as_ref().is_some_and(|s| !s.good && now() - s.at < 20 * 3600);
        if !fresh && !told {
            let last = self.status.last.as_ref().map_or("There is none yet.".to_string(), |l| format!("The last one is from {}.", when(l.made)));
            self.tell(&format!("⚠️ <b>No backup was made tonight</b>\n{last}"));
        }
    }

    /// After the installation: what a backup would hold, and whether server 2 answers. Copies nothing.
    pub fn look(&mut self) -> Res<Vec<String>> {
        let cfg = self.cfg;
        let mut out = vec![];
        let (mut n, mut size) = (0, 0u64);
        for (p, link) in crate::plan::walk(&cfg.root, false)? {
            n += 1;
            size += if link { 0 } else { std::fs::metadata(cfg.root.join(&p)).map_or(0, |m| m.len()) };
        }
        let say_open = |a: &About| format!("{} open paper trades, {} real ones", a.open.values().sum::<i64>(), a.real);
        out.push(format!("server 1: {n} files of the desk, {} before packing, {} service files; {}", mb(size), crate::plan::outside(cfg, false).len(), say_open(&server2::open_now(cfg)?)));
        if self.two() {
            let s: State = server2::ask(cfg, "backup-state", None)?;
            out.push(format!("server 2 answers: {} of its services run; {}", s.units.len(), say_open(&s.about)));
        }
        out.push(format!("Telegram: {}. Google Drive: {}.", if self.status.telegram { "set up" } else { "not set up" }, if self.status.drive { "connected" } else { "not connected yet, in Settings, Backups" }));
        key::recovery(cfg)?;
        key::seal(cfg)?;
        self.show();
        Ok(out)
    }

    // ---- looking at a copy ----------------------------------------------------------------------------------------------

    pub fn refresh(&mut self) -> Res<()> {
        let mut d = self.drive();
        self.status.drive = d.connected();
        if d.connected() {
            self.status.copies = d.copies()?;
            self.status.recordings = Some(d.boxes()?).map(|b| (b.len(), b.iter().map(|c| c.size).sum()));
            self.status.room = d.room();
        }
        self.show();
        Ok(())
    }

    // ---- recordings an import needs --------------------------------------------------------------------------------------

    fn boxes_here(&self) -> PathBuf {
        self.cfg.work.join("import-recordings")
    }

    /// Which recordings of the copy each server still has in their place (by SHA-256): [server 1's, server 2's].
    fn near(&self, list: &pack::Manifest) -> Res<[BTreeSet<String>; 2]> {
        let want = |s: u8| -> Vec<(String, String)> { keepsake::kept(list, s).map(|e| (e.item.path.clone(), e.sha256.clone())).collect() };
        let (one, two) = (want(1), want(2));
        let gone1: BTreeSet<String> = keepsake::missing(self.cfg, &one).into_iter().collect();
        let gone2: BTreeSet<String> = if two.is_empty() || !self.two() { BTreeSet::new() } else { server2::ask_with::<Vec<String>>(self.cfg, "backup-have", Some(&two))?.into_iter().collect() };
        let left = |v: Vec<(String, String)>, gone: &BTreeSet<String>| v.into_iter().map(|x| x.1).filter(|s| !gone.contains(s)).collect();
        Ok([left(one, &gone1), left(two, &gone2)])
    }

    /// Fetches the boxes with recordings a server has lost, and reads what is needed of them. Mostly there is nothing to fetch.
    fn fetch_boxes(&self, list: &pack::Manifest) -> Res<()> {
        let dir = self.boxes_here();
        let _ = std::fs::remove_dir_all(&dir);
        let near = self.near(list)?;
        let lost: Vec<&pack::Entry> = [1u8, 2].iter().flat_map(|s| keepsake::kept(list, *s)).filter(|e| !near[e.server as usize - 1].contains(&e.sha256)).collect();
        let names: BTreeSet<&String> = lost.iter().filter_map(|e| e.kept.as_ref()).collect();
        if names.is_empty() {
            return Ok(());
        }
        let mut d = self.drive();
        if !d.connected() {
            return Err("Some old recordings of this copy are only in Google Drive. Connect Drive first.".into());
        }
        crate::private_dir(&dir)?;
        let all = d.boxes()?;
        for n in names {
            let c = all.iter().find(|c| c.name == *n).ok_or_else(|| format!("Recordings this copy needs ({n}) are not in Google Drive any more."))?;
            if system::free_bytes(&self.cfg.root).is_some_and(|r| r < c.size + (500 << 20)) {
                return Err(format!("Server 1 has no room to fetch the recordings; they need {}.", mb(c.size)));
            }
            d.download(c, &dir.join(n))?;
        }
        let mut boxes = self.open_boxes()?;
        for e in lost {
            boxes.iter_mut().find(|b| b.has(&e.sha256)).ok_or_else(|| format!("The recording {} is missing in Google Drive.", e.item.path))?.prove(&e.sha256, e.item.size)?;
        }
        Ok(())
    }
    fn open_boxes(&self) -> Res<Vec<Zip>> {
        let k = key::recovery(self.cfg)?;
        std::fs::read_dir(self.boxes_here()).into_iter().flatten().flatten().map(|e| Zip::open(&e.path(), &k, None)).collect()
    }

    fn import_zip(&self) -> PathBuf {
        self.cfg.work.join("import.zip")
    }

    /// Fetches a copy and reads all of it. `id`: Drive's name for it, or "file" for an uploaded one.
    pub fn check(&mut self, id: &str) -> Res<()> {
        self.status.check = None;
        let made = self.status.copies.iter().find(|c| c.id == id).map_or(0, |c| c.made);
        self.status.begin("check", made, &["Get the zip", "Check every file in it"]);
        self.show();
        let mut c = Check { id: id.into(), made, ..Default::default() };
        let r = self.check_steps(id, &mut c);
        self.status.job = None;
        c.ok = r.is_ok();
        c.problem = r.err();
        if !c.ok {
            let _ = std::fs::remove_file(self.import_zip());
        }
        self.status.check = Some(c);
        self.show();
        Ok(())
    }

    fn check_steps(&mut self, id: &str, c: &mut Check) -> Res<()> {
        let cfg = self.cfg;
        self.at(0);
        let to = self.import_zip();
        let need = self.status.copies.iter().find(|x| x.id == id).map_or(1 << 30, |x| x.size) + (500 << 20);
        if system::free_bytes(&cfg.root).is_some_and(|r| r < need) {
            return Err(format!("Server 1 has no room to fetch it; it needs {}.", mb(need)));
        }
        if id == "file" {
            c.name = "The file you chose".into();
            let inbox = Inbox::open(cfg)?;
            inbox.take_zip(&to)?;
        } else {
            let copy: Copy = match self.status.copies.iter().find(|x| x.id == id) {
                Some(x) => x.clone(),
                None => {
                    let all = self.drive().copies()?;
                    let x = all.iter().find(|x| x.id == id).cloned();
                    self.status.copies = all;
                    x.ok_or("That copy is not in Google Drive any more.")?
                }
            };
            c.name = copy.name.clone();
            let near = self.here().join(&copy.name);
            if !copy.sha256.is_empty() && crate::sha256_file(&near).is_ok_and(|(_, s)| s == copy.sha256) {
                std::fs::copy(&near, &to).map_err(say("the zip"))?;
            } else {
                self.drive().download(&copy, &to)?;
            }
        }
        self.at(1);
        let mut zip = Zip::open(&to, &key::recovery(cfg)?, Some(&key::seal(cfg)?))?;
        if !zip.sealed {
            return Err("This zip opens with your key, but this desk did not make it.".into());
        }
        c.made = zip.list.made;
        c.small = zip.list.kind == "small";
        c.open_then = zip.list.open_trades();
        let mine = server2::open_now(cfg)?;
        c.open_now = mine.open.values().sum::<i64>();
        if self.two() {
            let s: State = server2::ask(cfg, "backup-state", None)?;
            c.open_now += s.about.open.values().sum::<i64>();
        }
        c.program_same = zip.list.of(1).is_some_and(|a| a.program == mine.program);
        zip.check(&cfg.work.join("check.db"))?;
        self.fetch_boxes(&zip.list)?;
        c.blocked = self.may_swap().err();
        (c.size, c.sha256) = crate::sha256_file(&to)?;
        Ok(())
    }

    // ---- the import ---------------------------------------------------------------------------------------------------

    /// Nothing of this may start while the market is on or a real position is open.
    fn may_swap(&self) -> Res<()> {
        let cfg = self.cfg;
        let cal = calendar(cfg);
        if market_on(now(), &cal) || market_on(now() + LEAD, &cal) {
            return Err(BUSY_SWAP.into());
        }
        let mut real = server2::open_now(cfg)?.real;
        if self.two() {
            let s: State = server2::ask(cfg, "backup-state", None)?;
            real += s.about.real;
            if s.half_done {
                return Err("Server 2 is still in the middle of an earlier import.".into());
            }
        }
        if real > 0 {
            return Err(format!("{real} real {} open. Close {} first: an import would make the desk forget {}.", if real == 1 { "trade is" } else { "trades are" }, if real == 1 { "it" } else { "them" }, if real == 1 { "it" } else { "them" }));
        }
        Ok(())
    }

    pub fn import(&mut self, id: &str) -> Res<()> {
        let c = self.status.check.clone().filter(|c| c.id == id && c.ok).ok_or("Check this copy first.")?;
        self.status.begin("import", c.made, &["Check that the zip is whole", "Copy its files beside the desk", "Stop the desk and save it as it is now", "Swap the files and compare the trades", "Start server 2", "Start server 1"]);
        self.show();
        let r = self.import_steps(&c);
        self.status.job = None;
        self.status.check = None;
        let _ = std::fs::remove_file(self.import_zip());
        let _ = std::fs::remove_dir_all(self.boxes_here());
        match &r {
            Ok(()) => {
                self.status.undo = Some(Undo { imported: now(), made: c.made, until: now() + UNDO_DAYS * 86400 });
                let text = format!("The backup of {} is in, with all {} open paper trades. Real orders are off.", when(c.made), c.open_then);
                self.tell(&format!("✅ <b>Import done</b>\n{}\nThe desk from before is kept until {}. Undo is in Settings, Backups.", html(&text), when(now() + UNDO_DAYS * 86400)));
                self.status.say(true, text);
            }
            Err(e) => {
                self.tell(&format!("⚠️ <b>Import not done</b>\n{}", html(e)));
                self.status.say(false, e.clone());
            }
        }
        self.show();
        r
    }

    fn import_steps(&mut self, c: &Check) -> Res<()> {
        let cfg = self.cfg;
        self.at(0);
        self.may_swap()?;
        let at = self.import_zip();
        // the same bytes that were checked
        if crate::sha256_file(&at)?.1 != c.sha256 {
            return Err("The zip changed since it was checked. Nothing on the desk was changed.".into());
        }
        let mut zip = Zip::open(&at, &key::recovery(cfg)?, Some(&key::seal(cfg)?))?;
        if !zip.sealed {
            return Err("This desk did not make that zip. Nothing on the desk was changed.".into());
        }
        let need: u64 = zip.list.files.iter().map(|e| e.item.size).sum::<u64>() + (500 << 20);
        if system::free_bytes(&cfg.root).is_some_and(|r| r < need) {
            return Err(format!("Server 1 has no room for the import; it needs {}. Nothing on the desk was changed.", mb(need)));
        }
        self.at(1);
        let swap = Swap::new(cfg);
        let staged = self.stage_both(&swap, &mut zip);
        if let Err(e) = staged {
            let _ = swap.clear_stage();
            if self.two() {
                let _ = server2::ask::<bool>(cfg, "backup-clear", None);
            }
            return Err(format!("{e} Nothing on the desk was changed."));
        }
        self.at(2);
        let small = zip.list.kind == "small";
        let at = now();
        let r = self.swap_both(&swap, &zip.list, small, at);
        match r {
            Ok(()) => {
                self.settled();
                Ok(())
            }
            Err((e, touched)) => {
                if touched {
                    // an earlier import's undo may be gone on one server by now
                    self.status.undo = None;
                    let b = self.both_back(&swap, at);
                    Err(match b {
                        Ok(()) => format!("{e} The desk is back as it was before."),
                        Err(b) => format!("{e} Going back did not work either: {b}. The files from before are safe in the .undo folder on both servers."),
                    })
                } else {
                    Err(format!("{e} Nothing on the desk was changed."))
                }
            }
        }
    }

    fn stage_both(&self, swap: &Swap, zip: &mut Zip) -> Res<()> {
        let near = self.near(&zip.list)?;
        zip.boxes = self.open_boxes()?;
        if self.two() {
            server2::stage(self.cfg, zip, &near[1])?;
        }
        swap.clear_stage()?;
        for e in zip.list.files.clone().iter().filter(|e| e.server == 1 && !crate::plan::bare(&e.item.path)) {
            if e.kept.is_some() && near[0].contains(&e.sha256) {
                swap.stage(&Item { here: true, ..e.item.clone() }, &mut std::io::empty(), Some(&e.sha256), false)?;
                continue;
            }
            zip.read(e, |r| swap.stage(&e.item, r, e.item.link.is_none().then_some(e.sha256.as_str()), false))?;
        }
        Ok(())
    }

    /// The error, and whether anything was touched by then.
    fn swap_both(&mut self, swap: &Swap, list: &pack::Manifest, small: bool, at: i64) -> Result<(), (String, bool)> {
        let cfg = self.cfg;
        let one = list.of(1).cloned().unwrap_or_default();
        let two = list.of(2).cloned();
        // the web desk goes first, so that nobody trades on half a desk; what ran is written down in case the server goes
        // down in the middle
        let svc = Services::new(cfg);
        let before1 = svc.running().and_then(|u| self.note(at, &u).map(|_| u)).map_err(|e| (e, false))?;
        svc.stop(&before1).map_err(|e| (e, true))?;
        if let (true, Some(two)) = (self.two(), &two) {
            let before2: Vec<String> = server2::ask(cfg, "backup-stop", None).map_err(|e| (e, true))?;
            self.at(3);
            let got: About = server2::ask(cfg, "backup-swap", Some(&SwapAsk { about: two.clone(), before: before2, small, at })).map_err(|e| (e, true))?;
            same(two, &got, small).map_err(|e| (e, true))?;
        }
        self.at(3);
        swap.swap(&one, before1, small, at).map_err(|e| (e, true))?;
        let got = server2::open_now(cfg).map_err(|e| (e, true))?;
        same(&one, &got, small).map_err(|e| (e, true))?;
        self.at(4);
        if self.two() && two.is_some() {
            server2::ask::<bool>(cfg, "backup-start", None).map_err(|e| (e, true))?;
        }
        self.at(5);
        let units = swap.start().map_err(|e| (e, true))?;
        Services::new(cfg).healthy(&units, COME_UP).map_err(|e| (e, true))?;
        Ok(())
    }

    fn under_way(&self) -> PathBuf {
        self.cfg.work.join("under-way.json")
    }
    /// From here until it is settled, a restart of the server means going back.
    fn note(&self, at: i64, units: &[String]) -> Res<()> {
        crate::write_private(&self.under_way(), &serde_json::to_string(&(at, units)).map_err(say("a note"))?)
    }
    fn settled(&self) {
        let _ = std::fs::remove_file(self.under_way());
    }
    fn noted(&self) -> Option<(i64, Vec<String>)> {
        serde_json::from_str(&std::fs::read_to_string(self.under_way()).ok()?).ok()
    }

    /// Both servers as they were before the import of `at`, however far it had come. A server that import had not reached
    /// yet may still hold the undo of an earlier one, which is left alone.
    fn both_back(&self, swap: &Swap, at: i64) -> Res<()> {
        let cfg = self.cfg;
        let svc = Services::new(cfg);
        let ran = self.noted().map(|n| n.1).unwrap_or_default();
        let one = || -> Res<()> {
            swap.stop()?;
            let units = if swap.half_done() || swap.has_undo() == Some(at) { swap.back()? } else { ran };
            swap.clear_stage()?;
            svc.reload()?;
            svc.start(&units)?;
            svc.healthy(&units, COME_UP)
        };
        let two = || -> Res<()> {
            if !self.two() {
                return Ok(());
            }
            // it may be starting again itself
            let mut tries = 0;
            let s: State = loop {
                match server2::ask(cfg, "backup-state", None) {
                    Ok(s) => break s,
                    Err(e) if tries == 60 => return Err(e),
                    Err(_) => std::thread::sleep(self.patience * 2),
                }
                tries += 1;
            };
            let word = if s.half_done || s.undo == Some(at) { "backup-back" } else { "backup-again" };
            server2::ask::<bool>(cfg, word, None).map(|_| ())
        };
        // either one comes back even when the other has trouble
        let (one, two) = (one(), two());
        match (one, two) {
            (Ok(()), Ok(())) => {
                self.settled();
                Ok(())
            }
            (Err(a), Err(b)) => Err(format!("{a}; {b}")),
            (Err(e), _) | (_, Err(e)) => Err(e),
        }
    }

    pub fn undo(&mut self) -> Res<()> {
        let u = self.status.undo.clone().filter(|u| u.until > now()).ok_or("There is no import to undo.")?;
        self.status.begin("undo", u.made, &["Look whether this is a good moment", "Bring the desk from before the import back"]);
        self.at(0);
        let r = self.may_swap().and_then(|_| {
            self.at(1);
            let swap = Swap::new(self.cfg);
            let at = swap.has_undo().ok_or("The desk from before the import is not there any more.")?;
            if self.two() && server2::ask::<State>(self.cfg, "backup-state", None)?.undo != Some(at) {
                return Err("The desk from before the import is not there any more on server 2.".into());
            }
            self.note(at, &Services::new(self.cfg).running()?)?;
            self.both_back(&swap, at)
        });
        self.status.job = None;
        match &r {
            Ok(()) => {
                self.status.undo = None;
                self.tell("↩️ <b>Import undone</b>\nThe desk is as it was before the import.");
                self.status.say(true, "The import is undone. The desk is as it was before it.");
            }
            Err(e) => {
                self.tell(&format!("⚠️ <b>Undo not done</b>\n{}", html(e)));
                self.status.say(false, e.clone());
            }
        }
        self.show();
        r
    }

    /// After a restart of the server in the middle of an import: back to the desk from before.
    pub fn recover(&mut self) {
        let swap = Swap::new(self.cfg);
        let Some((at, _)) = self.noted() else {
            if self.status.job.take().is_some() {
                self.status.say(false, "The last job was cut off. Start it again.");
                self.show();
            }
            return;
        };
        log::warn!("an import was cut off; the desk from before it comes back");
        let r = self.both_back(&swap, at);
        self.status.job = None;
        self.status.check = None;
        let text = match r {
            Ok(()) => "The import was cut off, so the desk is back as it was before it.".to_string(),
            Err(e) => format!("The import was cut off, and going back did not work: {e}"),
        };
        self.tell(&format!("⚠️ <b>Import cut off</b>\n{}", html(&text)));
        self.status.say(false, text);
        self.show();
    }

    // ---- what the page asks for ---------------------------------------------------------------------------------------

    /// Works through the requests in the inbox and waits for the owner's code when one is out.
    pub fn serve(&mut self) -> Res<()> {
        self.recover();
        let inbox = Inbox::open(self.cfg)?;
        loop {
            while let Some(q) = inbox.next()? {
                if let Err(e) = self.one(&q, &inbox) {
                    self.status.job = None;
                    self.status.say(false, e);
                }
                self.show();
            }
            let mut d = self.drive();
            if !d.waiting() {
                if self.status.connect.take().is_some() {
                    self.status.say(false, "The code ran out. Ask for a new one.");
                    self.show();
                }
                return Ok(());
            }
            match d.turn() {
                Ok(Turn::Waiting) => std::thread::sleep(d.interval()),
                Ok(Turn::Connected) => {
                    self.status.connect = None;
                    self.status.drive = true;
                    self.status.say(true, "Google Drive is connected.");
                    if let Err(e) = self.refresh() {
                        self.status.say(false, e);
                    }
                }
                // a lost connection is no answer: the code is still good
                Err(e) if d.waiting() && e.contains("could not be reached") => std::thread::sleep(d.interval()),
                Err(e) => {
                    self.status.connect = None;
                    self.status.say(false, e);
                }
            }
            self.show();
        }
    }

    fn one(&mut self, q: &Value, inbox: &Inbox) -> Res<()> {
        let text = |k: &str| q[k].as_str().unwrap_or("").trim().to_string();
        match q["action"].as_str().unwrap_or("") {
            "run" => self.backup(),
            "refresh" => self.refresh(),
            "check" => self.check(&text("id")),
            "forget_check" => {
                self.status.check = None;
                let _ = std::fs::remove_file(self.import_zip());
                let _ = std::fs::remove_dir_all(self.boxes_here());
                Ok(())
            }
            "import" => self.import(&text("id")),
            "undo" => self.undo(),
            "connect" => {
                let c = self.drive().connect(&text("client_id"), &text("client_secret"))?;
                self.status.said = None;
                self.status.connect = Some(Connect { code: c.code, url: c.url, until: c.until });
                Ok(())
            }
            "disconnect" => {
                self.drive().disconnect()?;
                self.status.drive = false;
                self.status.connect = None;
                self.status.copies.clear();
                self.status.room = None;
                self.status.say(true, "Google Drive is not connected any more. Your copies stay in your Drive.");
                Ok(())
            }
            // the page has stopped waiting by then, and a key is not left lying about
            "key" if q["at"].as_i64().is_none_or(|t| now() - t > 20) => Ok(()),
            "key" => inbox.give(&format!("key-{}.json", text("nonce")), &serde_json::json!({"key": key::recovery(self.cfg)?}).to_string()),
            "key_saved" => {
                crate::write_private(&self.cfg.secrets.join("key-saved"), &format!("{}\n", now()))?;
                self.status.key_saved = true;
                Ok(())
            }
            _ => Err("The page asked for something this server doesn't know.".into()),
        }
    }
}

/// The small zip leaves alone what it doesn't hold, so only its own databases are compared.
fn same(then: &About, got: &About, small: bool) -> Res<()> {
    let ok = if small { then.open.iter().all(|(k, n)| got.open.get(k) == Some(n)) } else { then.open == got.open };
    if ok {
        Ok(())
    } else {
        Err("The trades after the swap were not those of the backup.".into())
    }
}

// ---- the inbox ------------------------------------------------------------------------------------------------------------

/// The one folder the desk writes to for us. The desk's user owns it, so nothing in it is trusted: no link is followed, and
/// only plain files of a sensible size are read.
pub struct Inbox {
    dir: std::fs::File,
    user: String,
}
impl Inbox {
    pub fn open(cfg: &Config) -> Res<Inbox> {
        use std::os::unix::fs::OpenOptionsExt;
        let dir = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(cfg.inbox()).map_err(say("the desk's inbox"))?;
        Ok(Inbox { dir, user: cfg.user.clone() })
    }
    fn at(&self, name: &str) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}/{name}", self.dir.as_raw_fd()))
    }
    fn plain(&self, name: &str, most: u64) -> Res<std::fs::File> {
        use std::os::unix::fs::OpenOptionsExt;
        let f = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(self.at(name)).map_err(say("a request"))?;
        let m = f.metadata().map_err(say("a request"))?;
        if !m.is_file() || m.len() > most {
            return Err("a request is not a plain file".into());
        }
        Ok(f)
    }
    /// The oldest request, which is gone from the folder once it is read.
    fn next(&self) -> Res<Option<Value>> {
        let mut names: Vec<String> = std::fs::read_dir(self.at("")).map_err(say("the desk's inbox"))?.flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| n.ends_with(".req")).collect();
        names.sort();
        for n in names {
            let v = self.plain(&n, 20_000).and_then(|f| serde_json::from_reader(f).map_err(say("a request")));
            // never twice, whatever comes of it
            std::fs::remove_file(self.at(&n)).map_err(say("a request"))?;
            match v {
                Ok(v) => return Ok(Some(v)),
                Err(e) => log::warn!("{e}"),
            }
        }
        Ok(None)
    }
    fn take_zip(&self, to: &Path) -> Res<()> {
        let mut f = self.plain("upload.zip", 8 << 30).map_err(|_| "The file did not arrive. Choose it again.")?;
        let mut o = pack::private_file(to)?;
        std::io::copy(&mut f, &mut o).map_err(say("no room for the zip"))?;
        let _ = std::fs::remove_file(self.at("upload.zip"));
        Ok(())
    }
    /// A file for the desk's user alone.
    fn give(&self, name: &str, text: &str) -> Res<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.') {
            return Err("a request without a name".into());
        }
        let at = self.at(name);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&at).map_err(say("an answer"))?;
        let (u, g) = system::Owners::read().ids(&format!("{0}:{0}", self.user))?;
        f.write_all(text.as_bytes()).map_err(say("an answer"))?;
        // SAFETY: a plain call on an open file; without the right to do it the file stays ours
        unsafe {
            if libc::geteuid() == 0 && libc::fchown(f.as_raw_fd(), u, g) != 0 {
                return Err("an answer could not be handed over".into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_servers_belong_to_the_market_on_its_days_only() {
        let cal = Calendar::nse();
        let at = |s: &str| chrono::DateTime::parse_from_rfc3339(&format!("{s}:00+05:30")).unwrap().timestamp();
        for (t, on) in [
            ("2026-12-28T08:44", false),
            ("2026-12-28T08:45", true),
            ("2026-12-28T15:44", true),
            ("2026-12-28T15:45", false),
            ("2026-12-28T21:00", false),
            // a Sunday, and a holiday on a weekday
            ("2026-12-27T11:00", false),
            ("2027-01-26T11:00", false),
        ] {
            assert_eq!(market_on(at(t), &cal), on, "{t}");
        }
        // an import also keeps clear of the last hour before
        assert!(market_on(at("2026-12-28T08:00") + LEAD, &cal) && !market_on(at("2026-12-28T07:59") + LEAD, &cal));
    }
}
