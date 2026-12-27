//! The copies in the owner's Google Drive.
//!
//! The desk gets the narrowest right Google has for this (`drive.file`): it sees and changes only files it made itself, and
//! nothing else in his Drive. He gives it once, by typing a short code on Google's own page. A new copy is uploaded, compared
//! with Google's own SHA-256 of it, and only then does the oldest go, for good and not into the bin, so the space is free.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{say, Config, Res, KEEP};

const SCOPE: &str = "https://www.googleapis.com/auth/drive.file";
const FOLDER: &str = "Option Desk backups";
/// Google wants multiples of 256 KB; each piece is held in memory once.
const PIECE: u64 = 4 << 20;
const FILE: &str = "drive.json";

/// What Google gave, kept in root's own folder.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Login {
    client_id: String,
    client_secret: String,
    refresh_token: String,
    folder: String,
    /// while the owner types the code; the login in use stays until the new one works
    new_id: String,
    new_secret: String,
    device_code: String,
    interval: u64,
    until: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Copy {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub made: i64,
    pub trades: i64,
    #[serde(default)]
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Code {
    pub code: String,
    pub url: String,
    pub until: i64,
}

pub enum Turn {
    Waiting,
    Connected,
}

pub struct Drive<'a> {
    cfg: &'a Config,
    login: Login,
    token: Option<String>,
    web: ureq::Agent,
    /// how long to wait before trying again
    pub patience: Duration,
}

struct Answer {
    status: u16,
    head: Vec<(String, String)>,
    body: Vec<u8>,
}
impl Answer {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
    fn head(&self, n: &str) -> Option<&str> {
        self.head.iter().find(|h| h.0.eq_ignore_ascii_case(n)).map(|h| h.1.as_str())
    }
    fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    /// Google's answer in words a person can use.
    fn why(&self) -> String {
        let v = self.json();
        let reason = v["error"]["errors"][0]["reason"].as_str().or(v["error"].as_str()).unwrap_or("").to_string();
        match reason.as_str() {
            "storageQuotaExceeded" => "Google Drive is full. Free some space, then press Back up now.".into(),
            "invalid_grant" | "authError" => "Google ended the desk's access to Drive. Connect it again in Settings, Backups.".into(),
            "invalid_client" | "unauthorized_client" => "Google doesn't know this client ID and secret. Check both in Settings, Backups.".into(),
            "accessNotConfigured" => "The Google Drive API is not switched on in your Google project.".into(),
            _ => format!("Google Drive answered with an error ({}{}).", self.status, if reason.is_empty() { String::new() } else { format!(", {reason}") }),
        }
    }
}

fn web(cfg: &Config) -> ureq::Agent {
    let mut b = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(20)).timeout_read(Duration::from_secs(120)).timeout_write(Duration::from_secs(120)).redirects(0).user_agent("option-desk-backup");
    if let Some(p) = ["https_proxy", "HTTPS_PROXY"].iter().find_map(|n| std::env::var(n).ok()).filter(|p| !p.is_empty() && cfg.urls.api.starts_with("https")) {
        if let Ok(p) = ureq::Proxy::new(p) {
            b = b.proxy(p);
        }
    }
    b.build()
}

fn read_answer(r: Result<ureq::Response, ureq::Error>) -> Res<Answer> {
    let r = match r {
        Ok(r) | Err(ureq::Error::Status(_, r)) => r,
        Err(ureq::Error::Transport(t)) => return Err(format!("Google Drive could not be reached ({}).", t.kind())),
    };
    let head = r.headers_names().into_iter().filter_map(|n| r.header(&n).map(|v| (n.clone(), v.to_string()))).collect();
    let status = r.status();
    let mut body = vec![];
    r.into_reader().take(8 << 20).read_to_end(&mut body).map_err(say("Google Drive stopped answering"))?;
    Ok(Answer { status, head, body })
}

fn quote(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

impl<'a> Drive<'a> {
    pub fn new(cfg: &'a Config) -> Self {
        let login = std::fs::read_to_string(cfg.secrets.join(FILE)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        Drive { cfg, login, token: None, web: web(cfg), patience: Duration::from_secs(5) }
    }
    pub fn connected(&self) -> bool {
        !self.login.refresh_token.is_empty()
    }
    pub fn waiting(&self) -> bool {
        !self.login.device_code.is_empty() && self.login.until > crate::now()
    }
    fn keep(&self) -> Res<()> {
        crate::write_private(&self.cfg.secrets.join(FILE), &serde_json::to_string(&self.login).map_err(say("the login"))?)
    }

    // ---- the owner's yes ----------------------------------------------------------------------------------------------

    fn form(&self, path: &str, pairs: &[(&str, &str)]) -> Res<Answer> {
        read_answer(self.web.post(&format!("{}{path}", self.cfg.urls.oauth)).send_form(pairs))
    }

    /// Asks Google for a code the owner types on its page.
    pub fn connect(&mut self, client_id: &str, client_secret: &str) -> Res<Code> {
        let a = self.form("/device/code", &[("client_id", client_id), ("scope", SCOPE)])?;
        if !a.ok() {
            return Err(a.why());
        }
        let v = a.json();
        let text = |k: &str| v[k].as_str().unwrap_or("").to_string();
        let url = if text("verification_url").is_empty() { text("verification_uri") } else { text("verification_url") };
        // it is shown to the owner as a link, so it can only be Google's own
        if text("device_code").is_empty() || text("user_code").is_empty() || !(url.starts_with("https://www.google.com/") || url.starts_with("https://google.com/")) {
            return Err("Google sent no code.".into());
        }
        let until = crate::now() + v["expires_in"].as_i64().unwrap_or(1800);
        self.login.device_code = text("device_code");
        self.login.interval = v["interval"].as_u64().unwrap_or(5);
        self.login.until = until;
        self.login.new_id = client_id.into();
        self.login.new_secret = client_secret.into();
        self.keep()?;
        Ok(Code { code: text("user_code"), url, until })
    }

    /// One look whether the code was typed.
    pub fn turn(&mut self) -> Res<Turn> {
        let l = self.login.clone();
        let a = self.form("/token", &[("client_id", &l.new_id), ("client_secret", &l.new_secret), ("device_code", &l.device_code), ("grant_type", "urn:ietf:params:oauth:grant-type:device_code")])?;
        let v = a.json();
        if a.ok() {
            let r = v["refresh_token"].as_str().unwrap_or("");
            if r.is_empty() || !v["scope"].as_str().unwrap_or(SCOPE).contains("drive.file") {
                return Err("Google gave no lasting access to Drive. Connect again and tick the box for Drive.".into());
            }
            // looked for again: it may be another account now
            self.login = Login { client_id: l.new_id, client_secret: l.new_secret, refresh_token: r.into(), ..Default::default() };
            self.token = v["access_token"].as_str().map(str::to_string);
            self.keep()?;
            return Ok(Turn::Connected);
        }
        match v["error"].as_str() {
            Some("authorization_pending") => Ok(Turn::Waiting),
            Some("slow_down") => {
                self.login.interval += 5;
                Ok(Turn::Waiting)
            }
            other => {
                self.login.device_code.clear();
                self.keep()?;
                Err(match other {
                    Some("access_denied") => "You said no on Google's page, so nothing is connected.".into(),
                    Some("expired_token") => "The code ran out. Ask for a new one.".into(),
                    _ => a.why(),
                })
            }
        }
    }
    pub fn interval(&self) -> Duration {
        Duration::from_secs(self.login.interval.clamp(1, 60))
    }

    /// Gives the access back to Google and forgets it. The copies stay in Drive.
    pub fn disconnect(&mut self) -> Res<()> {
        if self.connected() {
            let _ = self.form("/revoke", &[("token", &self.login.refresh_token)]);
        }
        self.login = Login::default();
        self.token = None;
        self.keep()
    }

    fn token(&mut self) -> Res<String> {
        if let Some(t) = &self.token {
            return Ok(t.clone());
        }
        if !self.connected() {
            return Err("Google Drive is not connected yet.".into());
        }
        let l = self.login.clone();
        let a = self.form("/token", &[("client_id", &l.client_id), ("client_secret", &l.client_secret), ("refresh_token", &l.refresh_token), ("grant_type", "refresh_token")])?;
        match a.json()["access_token"].as_str() {
            Some(t) if a.ok() => {
                self.token = Some(t.to_string());
                Ok(t.to_string())
            }
            _ => Err(a.why()),
        }
    }

    // ---- calls ------------------------------------------------------------------------------------------------------

    fn call(&mut self, method: &str, url: &str, body: Option<&Value>) -> Res<Answer> {
        let mut tries = 0;
        loop {
            let t = self.token()?;
            let r = self.web.request(method, url).set("Authorization", &format!("Bearer {t}"));
            let a = read_answer(match body {
                Some(b) => r.set("Content-Type", "application/json; charset=UTF-8").send_bytes(b.to_string().as_bytes()),
                None => r.call(),
            });
            tries += 1;
            match a {
                Ok(a) if a.status == 401 && tries < 3 => self.token = None,
                Ok(a) if (a.status == 429 || a.status >= 500) && tries < 5 => std::thread::sleep(self.patience * tries),
                Err(_) if tries < 5 => std::thread::sleep(self.patience * tries),
                a => return a,
            }
        }
    }
    fn api(&self, path: &str) -> String {
        format!("{}/drive/v3{path}", self.cfg.urls.api)
    }

    fn folder(&mut self) -> Res<String> {
        if !self.login.folder.is_empty() {
            let a = self.call("GET", &self.api(&format!("/files/{}?fields=id,trashed", quote(&self.login.folder))), None)?;
            if a.ok() && a.json()["trashed"] == json!(false) {
                return Ok(self.login.folder.clone());
            }
            if !a.ok() && a.status != 404 {
                return Err(a.why());
            }
        }
        // one made before (a new server, a new connection), else a new one
        let q = "appProperties has { key='optiondesk' and value='folder' } and trashed=false";
        let a = self.call("GET", &self.api(&format!("/files?pageSize=10&orderBy=createdTime&fields=files(id)&q={}", quote(q))), None)?;
        if !a.ok() {
            return Err(a.why());
        }
        let id = match a.json()["files"][0]["id"].as_str() {
            Some(id) => id.to_string(),
            None => {
                let b = json!({"name": FOLDER, "mimeType": "application/vnd.google-apps.folder", "appProperties": {"optiondesk": "folder"}});
                let a = self.call("POST", &self.api("/files?fields=id"), Some(&b))?;
                a.json()["id"].as_str().filter(|_| a.ok()).map(str::to_string).ok_or_else(|| a.why())?
            }
        };
        self.login.folder = id.clone();
        self.keep()?;
        Ok(id)
    }

    /// The desk's copies, newest first. Files he puts in the folder himself are not the desk's and are never listed or touched.
    pub fn copies(&mut self) -> Res<Vec<Copy>> {
        self.list("backup")
    }
    fn list(&mut self, what: &str) -> Res<Vec<Copy>> {
        let q = format!("appProperties has {{ key='optiondesk' and value='{what}' }} and trashed=false");
        let mut out = vec![];
        let mut page = String::new();
        for _ in 0..20 {
            let more = if page.is_empty() { String::new() } else { format!("&pageToken={}", quote(&page)) };
            let a = self.call("GET", &self.api(&format!("/files?pageSize=100&fields=nextPageToken,files(id,name,size,sha256Checksum,appProperties)&q={}{more}", quote(&q))), None)?;
            if !a.ok() {
                return Err(a.why());
            }
            let v = a.json();
            for f in v["files"].as_array().into_iter().flatten() {
                let p = |k: &str| f["appProperties"][k].as_str().unwrap_or("").to_string();
                out.push(Copy {
                    id: f["id"].as_str().unwrap_or("").into(),
                    name: f["name"].as_str().unwrap_or("").into(),
                    size: f["size"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0),
                    made: p("made").parse().unwrap_or(0),
                    trades: p("trades").parse().unwrap_or(0),
                    sha256: f["sha256Checksum"].as_str().unwrap_or("").into(),
                });
            }
            match v["nextPageToken"].as_str() {
                Some(t) => page = t.into(),
                None => {
                    out.sort_by(|a, b| b.made.cmp(&a.made).then(b.id.cmp(&a.id)));
                    return Ok(out);
                }
            }
        }
        Err("Google Drive's list has no end.".into())
    }

    /// Room left, when Google says (an account without a limit has none to say).
    pub fn room(&mut self) -> Option<u64> {
        let v = self.call("GET", &self.api("/about?fields=storageQuota"), None).ok().filter(Answer::ok)?.json();
        let n = |k: &str| v["storageQuota"][k].as_str().and_then(|s| s.parse::<u64>().ok());
        Some(n("limit")?.saturating_sub(n("usage")?))
    }

    // ---- a new copy ---------------------------------------------------------------------------------------------------

    /// Uploads a zip, compares it, and only then lets the oldest copies go until five are left. The second answer: what went
    /// wrong with the old ones, when the new copy itself is safe.
    pub fn store(&mut self, zip: &Path, name: &str, sha256: &str, made: i64, trades: i64) -> Res<(Vec<Copy>, Option<String>)> {
        let new = self.put("backup", zip, name, sha256, made, trades)?;
        Ok(match self.trim(&new.id) {
            Ok(r) => r,
            Err(e) => (vec![new], Some(format!("The new copy is in Google Drive, but the old ones could not be tidied up: {e}"))),
        })
    }

    /// The boxes of recordings (keepsake.rs). They are not copies: the rule of five passes them by.
    pub fn boxes(&mut self) -> Res<Vec<Copy>> {
        self.list("recordings")
    }
    pub fn store_box(&mut self, zip: &Path, name: &str, sha256: &str, made: i64) -> Res<Copy> {
        self.put("recordings", zip, name, sha256, made, 0)
    }
    pub fn erase_box(&mut self, c: &Copy) -> Res<()> {
        self.erase(&c.id)
    }

    /// Uploads one zip and compares it with Google's own checksum; it counts as a `kind` only after that.
    fn put(&mut self, kind: &str, zip: &Path, name: &str, sha256: &str, made: i64, trades: i64) -> Res<Copy> {
        let folder = self.folder()?;
        // left over from an upload that was cut off: never counted as a copy, and in the way of nothing but space
        for c in self.list("uploading")? {
            let _ = self.erase(&c.id);
        }
        let id = self.upload(zip, &json!({
            "name": name, "parents": [folder], "mimeType": "application/zip",
            "appProperties": {"optiondesk": "uploading", "made": made.to_string(), "trades": trades.to_string()},
        }))?;
        let size = std::fs::metadata(zip).map_err(say(zip.display()))?.len();
        // Google works its sums out a moment after the last byte
        let mut good = false;
        for i in 0..6 {
            let a = self.call("GET", &self.api(&format!("/files/{}?fields=size,sha256Checksum", quote(&id))), None)?;
            let v = a.json();
            if let Some(s) = v["sha256Checksum"].as_str() {
                good = s.eq_ignore_ascii_case(sha256) && v["size"].as_str() == Some(&size.to_string());
                break;
            }
            std::thread::sleep(self.patience * (i + 1));
        }
        if !good {
            let _ = self.erase(&id);
            return Err("The copy in Google Drive was not the same as the zip, so it was taken away again. The older copies are untouched.".into());
        }
        // from here on it counts
        let a = self.call("PATCH", &self.api(&format!("/files/{}?fields=id", quote(&id))), Some(&json!({"appProperties": {"optiondesk": kind}})))?;
        if !a.ok() {
            let _ = self.erase(&id);
            return Err(a.why());
        }
        Ok(Copy { id, name: name.into(), size, made, trades, sha256: sha256.into() })
    }

    /// Keeps the newest five. `new`: the copy just made, which stays whatever its date says.
    fn trim(&mut self, new: &str) -> Res<(Vec<Copy>, Option<String>)> {
        let mut tries = 0;
        let (mut keep, others): (Vec<Copy>, Vec<Copy>) = loop {
            let (mine, others): (Vec<Copy>, Vec<Copy>) = self.copies()?.into_iter().partition(|c| c.id == new);
            tries += 1;
            if !mine.is_empty() {
                break (mine, others);
            }
            // its list can lag behind for a moment
            if tries == 5 {
                return Err("Google Drive doesn't list the new copy yet, so no older one was taken away.".into());
            }
            std::thread::sleep(self.patience * tries);
        };
        let mut trouble = None;
        for c in others {
            if keep.len() < KEEP {
                keep.push(c);
            } else if let Err(e) = self.erase(&c.id) {
                trouble = Some(format!("An old copy could not be deleted from Google Drive; the next backup tries again. {e}"));
                keep.push(c);
            }
        }
        keep.sort_by(|a, b| b.made.cmp(&a.made));
        Ok((keep, trouble))
    }

    /// For good: this call doesn't use Drive's bin, where the file would go on taking space.
    fn erase(&mut self, id: &str) -> Res<()> {
        let a = self.call("DELETE", &self.api(&format!("/files/{}", quote(id))), None)?;
        if a.ok() || a.status == 404 { Ok(()) } else { Err(a.why()) }
    }

    fn upload(&mut self, zip: &Path, about: &Value) -> Res<String> {
        let mut f = std::fs::File::open(zip).map_err(say(zip.display()))?;
        let size = f.metadata().map_err(say(zip.display()))?.len();
        let a = self.call("POST", &format!("{}/upload/drive/v3/files?uploadType=resumable&fields=id", self.cfg.urls.api), Some(about))?;
        let to = a.head("Location").filter(|_| a.ok()).map(str::to_string).ok_or_else(|| a.why())?;
        if !to.starts_with(&self.cfg.urls.api) {
            return Err("Google sent the upload to an address that is not Google's.".into());
        }
        let (mut at, mut fails) = (0u64, 0u32);
        let mut piece = vec![0u8; PIECE as usize];
        loop {
            let n = PIECE.min(size - at) as usize;
            f.seek(SeekFrom::Start(at)).and_then(|_| f.read_exact(&mut piece[..n])).map_err(say(zip.display()))?;
            let r = read_answer(self.web.put(&to).set("Content-Range", &format!("bytes {at}-{}/{size}", at + n as u64 - 1)).send_bytes(&piece[..n]));
            // where Google is: after a failure it is asked, since it may have taken the piece all the same
            let r = match r {
                Ok(a) if a.status < 500 && a.status != 429 => Ok(a),
                other => {
                    fails += 1;
                    if fails > 8 {
                        return Err(other.map_or_else(|e| e, |a| a.why()));
                    }
                    std::thread::sleep(self.patience * fails);
                    read_answer(self.web.put(&to).set("Content-Range", &format!("bytes */{size}")).send_bytes(&[]))
                }
            };
            match r {
                Ok(a) if a.ok() => return a.json()["id"].as_str().map(str::to_string).ok_or_else(|| "Google Drive did not name the new copy.".into()),
                Ok(a) if a.status == 308 => {
                    let next = a.head("Range").and_then(|r| r.rsplit('-').next()).and_then(|r| r.parse::<u64>().ok()).map_or(0, |x| x + 1);
                    if next > at {
                        fails = 0;
                    }
                    at = next.min(size.saturating_sub(1));
                }
                Ok(a) if a.status >= 500 || a.status == 429 => {}
                Ok(a) => return Err(a.why()),
                Err(_) => {}
            }
        }
    }

    pub fn download(&mut self, c: &Copy, to: &Path) -> Res<()> {
        let mut last = String::new();
        for i in 0..4 {
            let t = self.token()?;
            let r = self.web.get(&self.api(&format!("/files/{}?alt=media", quote(&c.id)))).set("Authorization", &format!("Bearer {t}")).call();
            match r {
                Ok(r) => {
                    let mut f = crate::pack::private_file(to)?;
                    let done = std::io::copy(&mut r.into_reader().take(c.size + 1), &mut f).and_then(|n| f.flush().map(|_| n));
                    match done {
                        Ok(n) if n == c.size => {
                            let (_, sum) = crate::sha256_file(to)?;
                            if c.sha256.is_empty() || sum.eq_ignore_ascii_case(&c.sha256) {
                                return Ok(());
                            }
                            last = "The download was damaged.".into();
                        }
                        _ => last = "The download stopped early.".into(),
                    }
                }
                Err(ureq::Error::Status(401, _)) => self.token = None,
                Err(ureq::Error::Status(404, _)) => return Err("That copy is not in Google Drive any more.".into()),
                e => last = read_answer(e).map_or_else(|e| e, |a| a.why()),
            }
            std::thread::sleep(self.patience * (i + 1));
        }
        let _ = std::fs::remove_file(to);
        Err(last)
    }
}
