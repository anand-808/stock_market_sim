//! The daily backup of the whole desk and the way back.
//!
//! Every evening server 1 packs both servers' files into one zip locked with the owner's recovery key, reads it back,
//! puts it in his Google Drive (five copies, the oldest goes when a new one is safely there; old recordings once, [`keepsake`])
//! and sends a small one to
//! Telegram. Importing a copy checks all of it first, keeps the desk of that moment for seven days, and swaps the files on
//! both servers. All of it runs as root in jobs of its own; the desk only drops a request file and reads the status file.
//!
//! What goes in is everything in the desk's folder but a short list ([`plan`]), so a new kind of file is never forgotten.

pub mod cli;
pub mod drive;
pub mod job;
pub mod keepsake;
pub mod key;
pub mod pack;
pub mod plan;
pub mod server2;
pub mod status;
pub mod stream;
pub mod swap;
pub mod system;
pub mod telegram;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Errors are sentences for the page and Telegram: what happened, in plain words, never a secret.
pub type Res<T> = Result<T, String>;

pub const CONFIG_ENV: &str = "OPTIONDESK_BACKUP_CONFIG";
pub const CONFIG_FILE: &str = "/etc/optiondesk-backup/config.json";
/// Copies kept in Google Drive.
pub const KEEP: usize = 5;
/// Zips kept on the server itself: the newest one, so that it can be imported without a download.
pub const KEEP_HERE: usize = 1;
/// How long the desk from before an import stays.
pub const UNDO_DAYS: i64 = 7;

/// Written by deploy/backup/install_backup.sh. No secret is in it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Config {
    /// 1: the web desk's server, which makes the zip; 2: the engines' server
    pub server: u8,
    /// the desk's folder: /opt/optionselling, /opt/engines
    pub root: PathBuf,
    /// server 1: the desk's own database, whose name the others follow
    #[serde(default)]
    pub db: Option<PathBuf>,
    /// the user the desk runs as
    pub user: String,
    /// key, Drive login and seal
    pub secrets: PathBuf,
    /// zips, half-made files and what an import needs (root only)
    pub work: PathBuf,
    /// the status file, which the desk reads
    pub public: PathBuf,
    /// server 1: how to run a command on server 2 (the words before it), empty with one server
    #[serde(default)]
    pub ssh: Vec<String>,
    #[serde(default)]
    pub telegram: Option<PathBuf>,
    /// put before every path outside the desk's folder (tests)
    #[serde(default)]
    pub sysroot: PathBuf,
    #[serde(default = "systemctl")]
    pub systemctl: String,
    #[serde(default)]
    pub urls: Urls,
}
fn systemctl() -> String {
    "systemctl".into()
}

/// Google's and Telegram's addresses; the tests put their own here.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Urls {
    pub oauth: String,
    pub api: String,
    pub telegram: String,
}
impl Default for Urls {
    fn default() -> Self {
        Urls { oauth: "https://oauth2.googleapis.com".into(), api: "https://www.googleapis.com".into(), telegram: misc::notify::TELEGRAM_BASE.into() }
    }
}

impl Config {
    pub fn load() -> Res<Config> {
        let p = std::env::var(CONFIG_ENV).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| CONFIG_FILE.into());
        let text = std::fs::read_to_string(&p).map_err(|e| format!("the backup is not set up here ({p}: {e})"))?;
        serde_json::from_str(&text).map_err(|e| format!("{p}: {e}"))
    }
    /// A path outside the desk's folder.
    pub fn sys(&self, abs: &str) -> PathBuf {
        if self.sysroot.as_os_str().is_empty() {
            PathBuf::from(abs)
        } else {
            self.sysroot.join(abs.trim_start_matches('/'))
        }
    }
    /// Where the desk leaves its requests (and a zip somebody uploads).
    pub fn inbox(&self) -> PathBuf {
        self.root.join("data").join(plan::INBOX)
    }
}

pub(crate) fn say<E: std::fmt::Display>(what: impl std::fmt::Display) -> impl FnOnce(E) -> String {
    move |e| format!("{what}: {e}")
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn sha256_file(p: &Path) -> Res<(u64, String)> {
    let mut f = std::fs::File::open(p).map_err(say(p.display()))?;
    let mut h = Sha256::new();
    let n = std::io::copy(&mut f, &mut h).map_err(say(p.display()))?;
    Ok((n, hex(&h.finalize())))
}

/// Seconds since 1970.
pub fn now() -> i64 {
    dcore::clock::wall_time() as i64
}

pub(crate) fn ist(ts: i64) -> chrono::DateTime<chrono::FixedOffset> {
    let z = chrono::FixedOffset::east_opt(19800).expect("a time zone");
    chrono::DateTime::from_timestamp(ts, 0).unwrap_or_default().with_timezone(&z)
}

/// A file only root reads, whole or not at all.
pub fn write_private(p: &Path, text: &str) -> Res<()> {
    if let Some(d) = p.parent() {
        private_dir(d)?;
    }
    let tmp = p.with_extension("new");
    dcore::private_files::write_private(&tmp, text).and_then(|_| std::fs::rename(&tmp, p)).map_err(say(p.display()))
}

pub fn private_dir(d: &Path) -> Res<()> {
    use std::os::unix::fs::PermissionsExt;
    if !d.is_dir() {
        std::fs::create_dir_all(d).map_err(say(d.display()))?;
        std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700)).map_err(say(d.display()))?;
    }
    Ok(())
}
