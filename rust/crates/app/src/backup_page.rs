//! Settings, Backups: the desk's side of the daily backup. The work is root's (the `backup` crate); the desk may only
//! drop a request into its inbox, `data/backup-in/`, and read the status file that comes back. It is there on a desk whose
//! service names that file in `OPTIONDESK_BACKUP` (deploy/backup/install_backup.sh).

use std::io::{Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{json, Value};
use server::DeskError;

use crate::state::DeskState;

pub const STATUS_ENV: &str = "OPTIONDESK_BACKUP";
/// A piece of an uploaded zip, before base64 (a request may hold 1 MB).
const PIECE: usize = 700_000;
const MOST: u64 = 8 << 30;
/// Wrong passwords before the recovery key stays shut for a while.
const TRIES: usize = 5;
const SHUT: Duration = Duration::from_secs(15 * 60);

static WRONG: Mutex<Vec<Instant>> = Mutex::new(Vec::new());
static UPLOAD: Mutex<()> = Mutex::new(());

fn bad(s: impl Into<String>) -> DeskError {
    DeskError::bad(s.into())
}

fn text(b: &Value, k: &str, most: usize) -> Result<String, DeskError> {
    let t = b[k].as_str().unwrap_or("").trim().to_string();
    if t.len() > most || t.chars().any(char::is_control) {
        return Err(bad("That can't be read."));
    }
    Ok(t)
}

fn private(p: &Path, new: bool) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).mode(0o600).custom_flags(libc::O_NOFOLLOW);
    if new { o.create_new(true) } else { o.create(true) };
    o.open(p)
}

impl DeskState {
    fn backup_status_file() -> Option<PathBuf> {
        std::env::var(STATUS_ENV).ok().filter(|v| !v.trim().is_empty()).map(PathBuf::from)
    }
    fn backup_inbox(&self) -> PathBuf {
        Path::new(&self.db_path).parent().unwrap_or(Path::new(".")).join("backup-in")
    }

    /// Whole or not at all: root reads the folder the moment a `.req` is in it.
    fn backup_request(&self, mut q: Value) -> Result<(), DeskError> {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        q["at"] = json!(dcore::clock::wall_time() as i64);
        let dir = self.backup_inbox();
        let name = format!("{:013}-{}", (dcore::clock::wall_time() * 1000.0) as u64, N.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        let tmp = dir.join(format!("{name}.tmp"));
        private(&tmp, true).and_then(|mut f| f.write_all(q.to_string().as_bytes())).and_then(|_| std::fs::rename(&tmp, dir.join(format!("{name}.req")))).map_err(|e| {
            log::error!("a request to the backup could not be written: {e}");
            bad("The backup can't be reached from the desk.")
        })
    }
    fn backup_waiting(&self) -> bool {
        std::fs::read_dir(self.backup_inbox()).into_iter().flatten().flatten().any(|e| e.path().extension().is_some_and(|x| x == "req"))
    }

    pub(crate) fn backup_view(&self) -> Value {
        let Some(p) = Self::backup_status_file().filter(|_| !Self::is_engine()) else { return json!({"on": false}) };
        let status = std::fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or(Value::Null);
        json!({"on": true, "now": dcore::clock::wall_time() as i64, "waiting": self.backup_waiting(), "piece": PIECE, "status": status})
    }

    pub(crate) fn backup_action(&self, b: &Value) -> Result<Value, DeskError> {
        if Self::backup_status_file().is_none() || Self::is_engine() {
            return Err(bad("The backup is not set up on this desk."));
        }
        let action = text(b, "action", 20)?;
        match action.as_str() {
            "run" | "refresh" | "undo" | "disconnect" | "key_saved" | "forget_check" => self.backup_request(json!({"action": action}))?,
            "check" | "import" => {
                let id = text(b, "id", 200)?;
                if id.is_empty() {
                    return Err(bad("Pick a backup."));
                }
                self.backup_request(json!({"action": action, "id": id}))?;
            }
            "connect" => {
                let (id, secret) = (text(b, "client_id", 300)?, text(b, "client_secret", 300)?);
                if !id.ends_with(".apps.googleusercontent.com") || secret.is_empty() {
                    return Err(bad("Paste the client ID (it ends in .apps.googleusercontent.com) and the client secret from Google."));
                }
                self.backup_request(json!({"action": "connect", "client_id": id, "client_secret": secret}))?;
            }
            "key" => return self.backup_key(b),
            "upload" => return self.backup_upload(b),
            _ => return Err(bad("no such step")),
        }
        Ok(self.backup_view())
    }

    /// The recovery key, for whoever knows the desk's password: a page left open is not enough.
    fn backup_key(&self, b: &Value) -> Result<Value, DeskError> {
        let mut wrong = WRONG.lock();
        wrong.retain(|t| t.elapsed() < SHUT);
        if wrong.len() >= TRIES {
            return Err(bad("Too many wrong passwords. Try again in 15 minutes."));
        }
        let login = misc::desk_login::load_login(None, None).ok().flatten().ok_or_else(|| bad("This desk has no password, so it can't show the key."))?;
        if !login.check(&login.username, b["password"].as_str().unwrap_or("")) {
            wrong.push(Instant::now());
            return Err(bad("That is not the desk's password."));
        }
        wrong.clear();
        drop(wrong);
        let dir = self.backup_inbox();
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            if e.file_name().to_string_lossy().starts_with("key-") {
                let _ = std::fs::remove_file(e.path());
            }
        }
        let nonce: String = misc::util::random_bytes(16).iter().map(|x| format!("{x:02x}")).collect();
        self.backup_request(json!({"action": "key", "nonce": nonce}))?;
        let at = dir.join(format!("key-{nonce}.json"));
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end {
            // it is written in one go, but may be seen between its making and its text
            if let Some(v) = std::fs::read_to_string(&at).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
                let _ = std::fs::remove_file(&at);
                return Ok(json!({"key": v["key"]}));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Err(bad("The backup is busy with something else. Try again when it is done."))
    }

    /// A zip from the owner's computer, piece by piece in their order: `at` says where a piece belongs, `last` that it is whole.
    fn backup_upload(&self, b: &Value) -> Result<Value, DeskError> {
        let _one = UPLOAD.lock();
        let (part, whole) = (self.backup_inbox().join("upload.part"), self.backup_inbox().join("upload.zip"));
        let at = b["at"].as_u64().ok_or_else(|| bad("The upload lost its place."))?;
        let data = feeds::desk_merge::b64decode_loose(b["data"].as_str().unwrap_or("")).map_err(|_| bad("The upload was damaged."))?;
        if data.len() > PIECE || at + data.len() as u64 > MOST {
            return Err(bad("That file is too big."));
        }
        if at == 0 {
            let _ = std::fs::remove_file(&part);
            let _ = std::fs::remove_file(&whole);
        }
        let mut f = private(&part, at == 0).map_err(|_| bad("The upload lost its place. Choose the file again."))?;
        // a piece that is sent twice (its answer got lost) lands where it was
        if f.metadata().map_or(0, |m| m.size()) < at {
            return Err(bad("The upload lost its place. Choose the file again."));
        }
        f.seek(SeekFrom::Start(at)).and_then(|_| f.write_all(&data)).map_err(|_| bad("The server has no room for this file."))?;
        if dcore::pyjson::truthy(&b["last"]) {
            drop(f);
            std::fs::rename(&part, &whole).map_err(|_| bad("The upload lost its place. Choose the file again."))?;
            self.backup_request(json!({"action": "check", "id": "file"}))?;
        }
        Ok(json!({"got": at + data.len() as u64}))
    }
}
