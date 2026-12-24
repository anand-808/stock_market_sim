//! Keeps all of this machine's calls to INDstocks inside the login's limit, whichever process makes them.
//!
//! INDstocks allows a login 5 calls a second for its data (instrument lists, candles, option chains) and 5 a second
//! for quotes, and answers HTTP 429 above that. The desk, the index engines, the exit guards and the recorders are
//! processes of their own on two servers with one login, and most of them work at the same second of the minute. So
//! each call takes its turn from a small file that the machine's processes share, one file a login and kind of call.
//!
//! The servers do not talk to each other about it: each has a fixed share, in calls a second, in the file
//! [`SHARE_FILE`] of the desk's shared folder ([`DEFAULT_SHARE`] without it). The shares of all the machines that use
//! one login must add up to 5 or less.
//!
//! Nothing is paced until [`share_in`] names the folder: tests and tools that never call it are as before.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use once_cell::sync::OnceCell;
use parking_lot::Mutex;
use sha2::{Digest, Sha256};

/// The broker's own limit, a second, of each kind of call (api-docs.indstocks.com/conventions, read 24 Dec 2026).
pub const BROKER_LIMIT: u32 = 5;
/// Calls a second of a machine whose shared folder does not say: two such machines stay inside the limit.
pub const DEFAULT_SHARE: u32 = 2;
pub const SHARE_FILE: &str = "indstocks_share";
/// A second as it is counted here: the calls of one share are spread over a little more, for the time a call takes on
/// its way varies.
const SECOND: f64 = 1.12;
/// A turn further away than this is not believed (the machine's clock was set back).
const FARTHEST: f64 = 60.0;
/// The shortest and longest pause for everyone after a 429, in seconds.
const HOLD: (f64, f64) = (1.0, 10.0);

const HOST: &str = "https://api.indstocks.com/";

/// The two kinds of call the broker counts apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Data,
    Quotes,
}

/// The kind of an INDstocks address; None for one that is not the broker's market data.
pub fn kind_of(url: &str) -> Option<Kind> {
    let path = url.strip_prefix(HOST)?;
    if path.starts_with("market/quotes") {
        Some(Kind::Quotes)
    } else if path.starts_with("market/") {
        Some(Kind::Data)
    } else {
        None
    }
}

/// When the next turn is and until when nobody calls (after a 429), both in seconds since 1970.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Turns {
    next: f64,
    hold: f64,
}

impl Turns {
    fn read(f: &mut File) -> Turns {
        let mut b = [0u8; 16];
        if f.seek(SeekFrom::Start(0)).is_err() || f.read_exact(&mut b).is_err() {
            return Turns::default(); // a new file
        }
        let at = |i: usize| f64::from_le_bytes(b[i..i + 8].try_into().expect("8 bytes"));
        Turns { next: at(0), hold: at(8) }
    }

    fn write(&self, f: &mut File) -> std::io::Result<()> {
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&self.next.to_le_bytes());
        b[8..].copy_from_slice(&self.hold.to_le_bytes());
        f.seek(SeekFrom::Start(0))?;
        f.write_all(&b)
    }

    /// Drops times that cannot be right.
    fn checked(self, now: f64) -> Turns {
        let ok = |t: f64| if t.is_finite() && t <= now + FARTHEST { t } else { 0.0 };
        Turns { next: ok(self.next), hold: ok(self.hold) }
    }

    /// Takes the next turn: when it is.
    fn take(&mut self, now: f64, gap: f64) -> f64 {
        let at = now.max(self.next).max(self.hold);
        self.next = at + gap;
        at
    }
}

/// The turns of one machine.
pub struct Pace {
    dir: PathBuf,
    /// where the folder cannot be written, this process at least keeps its own calls apart
    own: Mutex<HashMap<String, Turns>>,
}

impl Pace {
    pub fn new(dir: &Path) -> Pace {
        Pace { dir: dir.to_path_buf(), own: Mutex::new(HashMap::new()) }
    }

    /// This machine's calls a second of each kind.
    pub fn share(&self) -> u32 {
        std::fs::read_to_string(self.dir.join(SHARE_FILE)).ok().and_then(|t| t.trim().parse().ok()).filter(|n| (1..=BROKER_LIMIT).contains(n)).unwrap_or(DEFAULT_SHARE)
    }

    /// Seconds between two calls of one kind.
    pub fn gap(&self) -> f64 {
        SECOND / f64::from(self.share())
    }

    fn name(token: &str, kind: Kind) -> String {
        // the login is told apart by a digest: the token itself is written nowhere
        let id: String = Sha256::digest(token.as_bytes())[..6].iter().map(|b| format!("{b:02x}")).collect();
        format!("indstocks_turns_{id}_{}", if kind == Kind::Quotes { "quotes" } else { "data" })
    }

    /// Runs `f` on the turns of a login and kind, with no other process in between.
    fn with<T>(&self, token: &str, kind: Kind, now: f64, f: impl FnOnce(&mut Turns) -> T) -> T {
        let name = Self::name(token, kind);
        let opened = std::fs::create_dir_all(&self.dir)
            .and_then(|_| std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(self.dir.join(&name)))
            .and_then(|file| file.lock().map(|_| file));
        match opened {
            Ok(mut file) => {
                let mut t = Turns::read(&mut file).checked(now);
                let out = f(&mut t);
                if let Err(e) = t.write(&mut file) {
                    log::warn!("INDstocks turns not saved: {e}");
                }
                out // closing the file lets the next one in
            }
            Err(e) => {
                log::warn!("INDstocks turns not shared with the other processes: {e}");
                let mut own = self.own.lock();
                let t = own.entry(name).or_default();
                *t = t.checked(now);
                f(t)
            }
        }
    }

    /// Seconds from `now` to this call's turn, which is taken by it.
    pub fn take(&self, token: &str, kind: Kind, now: f64) -> f64 {
        let gap = self.gap();
        self.with(token, kind, now, |t| t.take(now, gap)) - now
    }

    /// The broker said 429: nobody on this machine makes a call of this kind for `asked` seconds (1 to 10).
    pub fn refused(&self, token: &str, kind: Kind, now: f64, asked: Option<f64>) {
        let wait = asked.filter(|x| x.is_finite()).unwrap_or(HOLD.0).clamp(HOLD.0, HOLD.1);
        self.with(token, kind, now, |t| t.hold = t.hold.max(now + wait));
    }

    /// Seconds from `now` to the end of a pause after a 429 (0: there is none).
    fn held(&self, token: &str, kind: Kind, now: f64) -> f64 {
        self.with(token, kind, now, |t| (t.hold - now).max(0.0))
    }

    /// Waits for this call's turn.
    pub fn wait(&self, token: &str, kind: Kind, clock: &dyn Fn() -> f64, sleep: &dyn Fn(f64)) {
        loop {
            let s = self.take(token, kind, clock());
            if s <= 0.0 {
                return;
            }
            sleep(s);
            // another call was refused while this one waited: it takes a new turn after the pause
            if self.held(token, kind, clock()) <= 0.0 {
                return;
            }
        }
    }
}

static PACE: OnceCell<Pace> = OnceCell::new();

/// From here on this process takes turns with the machine's other processes that name the same folder.
pub fn share_in(dir: &Path) {
    let _ = PACE.set(Pace::new(dir));
}

/// Before a GET: waits until it may be sent. Only INDstocks' market data waits.
pub fn before(url: &str, token: &str) {
    if let (Some(p), Some(kind)) = (PACE.get(), kind_of(url)) {
        p.wait(token, kind, &dcore::clock::wall_time, &|s| std::thread::sleep(Duration::from_secs_f64(s)));
    }
}

/// After its answer: a 429 makes the machine's other calls of that kind wait too.
pub fn after(url: &str, token: &str, status: u16, retry_after: Option<f64>) {
    if status != 429 {
        return;
    }
    if let (Some(p), Some(kind)) = (PACE.get(), kind_of(url)) {
        // the journal (this binary sets up no logger): which process and call it was
        eprintln!("INDstocks: too many requests (429) at {}", url.split('?').next().unwrap_or(url));
        p.refused(token, kind, dcore::clock::wall_time(), retry_after);
    }
}
