//! The daily backup and the import, with the real program on two pretended servers: `root` folders of their own, a
//! `systemctl` that only writes down what runs, and a Google Drive and a Telegram on this computer.

#![cfg(unix)]
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const BIN: &str = env!("CARGO_BIN_EXE_optionselling-rs");

// ---- a pretended Google and Telegram -------------------------------------------------------------------------------------

#[derive(Clone, Default, Debug)]
struct File {
    name: String,
    body: Vec<u8>,
    props: BTreeMap<String, String>,
    folder: bool,
    foreign: bool,
}

#[derive(Default)]
struct World {
    files: BTreeMap<String, File>,
    erased: Vec<String>,
    /// the most copies that were there at one time
    most: usize,
    /// copies there when something was erased
    at_erase: Vec<usize>,
    uploads: BTreeMap<String, (File, u64)>,
    next: usize,
    asked: usize,
    /// how the next calls go wrong
    damage: bool,
    full: bool,
    drop_pieces: usize,
    no_delete: bool,
    ended: bool,
    lag: usize,
    fetched: Vec<String>,
    said: Vec<String>,
    sent: Vec<(String, Vec<u8>)>,
    calls: Vec<String>,
}
impl World {
    /// (name, size) of each box of recordings
    fn boxes(&self) -> Vec<(String, usize)> {
        self.files.values().filter(|f| f.props.get("optiondesk").is_some_and(|v| v == "recordings")).map(|f| (f.name.clone(), f.body.len())).collect()
    }
    fn newest(&self) -> &File {
        self.files.iter().filter(|(_, f)| f.props.get("optiondesk").is_some_and(|v| v == "backup")).max_by_key(|x| x.0.clone()).unwrap().1
    }
    fn copies(&self) -> usize {
        self.files.values().filter(|f| f.props.get("optiondesk").is_some_and(|v| v == "backup")).count()
    }
}

struct Net {
    url: String,
    w: Arc<Mutex<World>>,
}

fn net() -> Net {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let w = Arc::new(Mutex::new(World::default()));
    let (w2, u2) = (w.clone(), url.clone());
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let (w, u) = (w2.clone(), u2.clone());
            std::thread::spawn(move || while serve(&s, &w, &u).is_some() {});
        }
    });
    Net { url, w }
}

fn plain(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (vec![], 0);
    while i < b.len() {
        if b[i] == b'%' {
            out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(if b[i] == b'+' { b' ' } else { b[i] });
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

fn serve(s: &TcpStream, w: &Mutex<World>, url: &str) -> Option<()> {
    let mut r = BufReader::new(s.try_clone().ok()?);
    let mut first = String::new();
    r.read_line(&mut first).ok().filter(|n| *n > 0)?;
    let mut p = first.split_whitespace();
    let (method, path) = (p.next()?.to_string(), p.next()?.to_string());
    let (mut len, mut range, mut auth) = (0usize, String::new(), String::new());
    loop {
        let mut h = String::new();
        r.read_line(&mut h).ok()?;
        let Some((k, v)) = h.trim().split_once(':') else { break };
        match k.to_lowercase().as_str() {
            "content-length" => len = v.trim().parse().unwrap(),
            "content-range" => range = v.trim().into(),
            "authorization" => auth = v.trim().into(),
            _ => {}
        }
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).ok()?;
    let (status, head, answer) = one(&mut w.lock().unwrap(), url, &method, &path, &range, &auth, body)?;
    let mut o = s;
    write!(o, "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n{head}\r\n", answer.len()).ok()?;
    o.write_all(&answer).ok()
}

/// None: the line goes dead.
fn one(w: &mut World, url: &str, method: &str, path: &str, range: &str, auth: &str, body: Vec<u8>) -> Option<(u16, String, Vec<u8>)> {
    let j = |s: u16, v: Value| Some((s, "Content-Type: application/json\r\n".to_string(), v.to_string().into_bytes()));
    let (at, query) = path.split_once('?').unwrap_or((path, ""));
    let q: BTreeMap<String, String> = query.split('&').filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), plain(v))).collect();
    w.calls.push(format!("{method} {at}"));
    if at.starts_with("/botTOKEN/") {
        if at.ends_with("sendDocument") {
            let text = String::from_utf8_lossy(&body).to_string();
            let name = text.split("filename=\"").nth(1).unwrap().split('"').next().unwrap().to_string();
            let from = body.windows(4).enumerate().filter(|(_, x)| x == b"\r\n\r\n").nth(3).unwrap().0 + 4;
            let to = body.len() - "\r\n------optiondesk7f3a91c2--\r\n".len();
            w.said.push(text.split("name=\"caption\"\r\n\r\n").nth(1).unwrap().split("\r\n").next().unwrap().to_string());
            w.sent.push((name, body[from..to].to_vec()));
        } else {
            w.said.push(serde_json::from_slice::<Value>(&body).unwrap()["text"].as_str().unwrap().to_string());
        }
        return j(200, json!({"ok": true}));
    }
    let form: BTreeMap<String, String> = String::from_utf8_lossy(&body).split('&').filter_map(|p| p.split_once('=')).filter(|_| at.starts_with("/token") || at.starts_with("/device")).map(|(k, v)| (k.to_string(), plain(v))).collect();
    if at == "/device/code" {
        assert_eq!(form["scope"], "https://www.googleapis.com/auth/drive.file");
        return j(200, json!({"device_code": "DEV", "user_code": "ABCD-EFGH", "verification_url": "https://www.google.com/device", "expires_in": 1800, "interval": 1}));
    }
    if at == "/token" {
        assert_eq!((form["client_id"].as_str(), form["client_secret"].as_str()), ("ID", "SECRET"));
        if w.ended {
            return j(400, json!({"error": "invalid_grant"}));
        }
        if form["grant_type"] == "refresh_token" {
            assert_eq!(form["refresh_token"], "REFRESH");
            return j(200, json!({"access_token": "ACCESS", "expires_in": 3599}));
        }
        w.asked += 1;
        return if w.asked < 3 { j(428, json!({"error": "authorization_pending"})) } else { j(200, json!({"access_token": "ACCESS", "refresh_token": "REFRESH", "scope": "https://www.googleapis.com/auth/drive.file"})) };
    }
    if at == "/revoke" {
        return j(200, json!({}));
    }
    if at.starts_with("/session/") {
        // the address of an upload is its own permission
        let id = at.trim_start_matches("/session/").to_string();
        let (f, size) = w.uploads.get_mut(&id).unwrap();
        *size = range.rsplit('/').next().unwrap().parse().unwrap();
        if !range.starts_with("bytes */") {
            let from: usize = range.trim_start_matches("bytes ").split('-').next().unwrap().parse().unwrap();
            assert_eq!(from, f.body.len(), "a piece in the wrong place");
            assert!(body.len() % (256 << 10) == 0 || from + body.len() == *size as usize);
            f.body.extend(&body);
            if w.drop_pieces > 0 {
                // the piece arrived, the answer doesn't
                w.drop_pieces -= 1;
                return None;
            }
        }
        if f.body.len() as u64 == *size {
            let mut f = f.clone();
            if w.damage {
                f.body[10] ^= 1;
            }
            w.files.insert(id.clone(), f);
            return j(200, json!({"id": id}));
        }
        return Some((308, if f.body.is_empty() { String::new() } else { format!("Range: bytes=0-{}\r\n", f.body.len() - 1) }, vec![]));
    }
    assert_eq!(auth, "Bearer ACCESS", "{at}");
    if at == "/drive/v3/about" {
        return j(200, json!({"storageQuota": {"limit": "16106127360", "usage": "1106127360"}}));
    }
    if at == "/upload/drive/v3/files" || (at == "/drive/v3/files" && method == "POST") {
        if w.full && at.starts_with("/upload") {
            return j(403, json!({"error": {"errors": [{"reason": "storageQuotaExceeded"}]}}));
        }
        let v: Value = serde_json::from_slice(&body).unwrap();
        w.next += 1;
        let id = format!("f{:03}", w.next);
        let f = File { name: v["name"].as_str().unwrap().into(), folder: v["mimeType"] == "application/vnd.google-apps.folder", props: serde_json::from_value(v["appProperties"].clone()).unwrap(), ..Default::default() };
        if f.folder {
            w.files.insert(id.clone(), f);
            return j(200, json!({"id": id}));
        }
        assert!(w.files[v["parents"][0].as_str().unwrap()].folder);
        w.uploads.insert(id.clone(), (f, 0));
        return Some((200, format!("Location: {url}/session/{id}\r\n"), vec![]));
    }
    if at == "/drive/v3/files" {
        let want = q["q"].split("value='").nth(1).unwrap().split('\'').next().unwrap().to_string();
        assert!(q["q"].contains("trashed=false"));
        let mut v: Vec<Value> = w.files.iter().filter(|(_, f)| f.props.get("optiondesk") == Some(&want)).map(|(id, f)| shown(id, f)).collect();
        if want == "backup" && w.lag > 0 {
            w.lag -= 1;
            v.pop();
        }
        return j(200, json!({"files": v}));
    }
    let id = at.trim_start_matches("/drive/v3/files/").to_string();
    let Some(f) = w.files.get(&id).cloned() else { return j(404, json!({"error": {"errors": [{"reason": "notFound"}]}})) };
    assert!(!f.foreign, "a file that is not the desk's was touched");
    match method {
        "DELETE" if w.no_delete => j(403, json!({"error": {"errors": [{"reason": "insufficientFilePermissions"}]}})),
        "DELETE" => {
            if f.props["optiondesk"] == "backup" {
                w.at_erase.push(w.copies());
            }
            w.files.remove(&id);
            w.erased.push(f.name);
            Some((204, String::new(), vec![]))
        }
        "PATCH" => {
            let v: Value = serde_json::from_slice(&body).unwrap();
            for (k, x) in v["appProperties"].as_object().unwrap() {
                w.files.get_mut(&id).unwrap().props.insert(k.clone(), x.as_str().unwrap().into());
            }
            w.most = w.most.max(w.copies());
            j(200, json!({"id": id}))
        }
        _ if q.get("alt").is_some_and(|a| a == "media") => {
            w.fetched.push(f.name);
            Some((200, String::new(), f.body))
        }
        _ => j(200, shown(&id, &f)),
    }
}

fn shown(id: &str, f: &File) -> Value {
    let sum: String = Sha256::digest(&f.body).iter().map(|b| format!("{b:02x}")).collect();
    json!({"id": id, "name": f.name, "size": f.body.len().to_string(), "sha256Checksum": sum, "appProperties": f.props, "trashed": false})
}

// ---- two pretended servers -----------------------------------------------------------------------------------------------

struct Desk {
    dir: PathBuf,
    net: Net,
}
impl Drop for Desk {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

fn put(p: &Path, text: impl AsRef<[u8]>) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn database(p: &Path, open: i64, real: i64) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    let _ = std::fs::remove_file(p);
    let c = rusqlite::Connection::open(p).unwrap();
    c.execute_batch("PRAGMA journal_mode=wal; CREATE TABLE live_trades(id INTEGER PRIMARY KEY, status TEXT); CREATE TABLE real_trades(id INTEGER PRIMARY KEY, open INTEGER);").unwrap();
    for _ in 0..open {
        c.execute("INSERT INTO live_trades(status) VALUES('open')", []).unwrap();
    }
    c.execute("INSERT INTO live_trades(status) VALUES('closed')", []).unwrap();
    for _ in 0..real {
        c.execute("INSERT INTO real_trades(open) VALUES(1)", []).unwrap();
    }
}

fn open_in(p: &Path) -> i64 {
    rusqlite::Connection::open(p).unwrap().query_row("SELECT count(*) FROM live_trades WHERE status='open'", [], |r| r.get(0)).unwrap()
}

/// Bytes no packer makes smaller, the same every time.
fn noise(n: usize, seed: u32) -> Vec<u8> {
    let mut x = seed.wrapping_mul(2654435761).max(1);
    (0..n).map(|_| { x ^= x << 13; x ^= x >> 17; x ^= x << 5; x as u8 }).collect()
}

/// A finished recording: packed, and not written to since yesterday.
fn recording(p: &Path, seed: u32) {
    put(p, noise(900_000, seed));
    std::fs::File::options().write(true).open(p).unwrap().set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(86400)).unwrap();
}

const CTL: &str = r#"#!/bin/sh
# SYS/run holds a file for every unit that runs
S=__SYS__; w=$1; shift; echo "$w $*" >> $S/log
case $w in
  list-units) ls $S/run | while read u; do echo "$u loaded active running x"; done;;
  list-unit-files) ls $S/run | while read u; do echo "$u enabled enabled"; done;;
  stop) for u in "$@"; do rm -f $S/run/$u; done;;
  start) for u in "$@"; do grep -q BROKEN $S/etc/systemd/system/$u && { echo "$u failed" >&2; exit 1; }; touch $S/run/$u; done;;
  is-active) test -e $S/run/$1;;
  show) sed -n 's/^ExecStart=//p' $S/etc/systemd/system/$1;;
  daemon-reload|enable) :;;
  *) exit 1;;
esac
"#;

impl Desk {
    fn new(name: &str) -> Desk {
        let dir = std::env::temp_dir().join(format!("test-backup-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let net = net();
        let me = Command::new("id").arg("-un").output().unwrap();
        let me = String::from_utf8(me.stdout).unwrap().trim().to_string();
        let d = Desk { dir, net };
        for s in [1, 2] {
            let sys = d.sys(s);
            put(&sys.join("ctl"), CTL.replace("__SYS__", sys.to_str().unwrap()));
            std::fs::set_permissions(sys.join("ctl"), std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::create_dir_all(sys.join("run")).unwrap();
            let at = |x: &str| d.dir.join(format!("{x}{s}"));
            let c = json!({"server": s, "root": d.root(s), "db": d.root(1).join("data/desk.db"), "user": me, "secrets": at("secrets"), "work": at("work"), "public": at("public"),
                "ssh": if s == 1 { json!(["env", format!("OPTIONDESK_BACKUP_CONFIG={}", d.dir.join("config2.json").display()), BIN, "backup"]) } else { json!([]) },
                "telegram": d.dir.join("telegram.json"), "sysroot": sys, "systemctl": sys.join("ctl"), "urls": {"oauth": d.net.url, "api": d.net.url, "telegram": d.net.url}});
            put(&d.dir.join(format!("config{s}.json")), c.to_string());
            std::fs::create_dir_all(d.root(s).join("data/backup-in")).unwrap();
        }
        put(&d.dir.join("telegram.json"), json!({"token": "TOKEN", "chat_id": "42"}).to_string());
        std::fs::set_permissions(d.dir.join("telegram.json"), std::fs::Permissions::from_mode(0o600)).unwrap();
        d.fill();
        d
    }
    fn root(&self, s: u8) -> PathBuf {
        self.dir.join(format!("root{s}"))
    }
    fn sys(&self, s: u8) -> PathBuf {
        self.dir.join(format!("sys{s}"))
    }
    /// The desk as it is today: everything a real one has a kind of.
    fn fill(&self) {
        let (one, two) = (self.root(1), self.root(2));
        // the tests may run while the market is open
        let days: Vec<Value> = (-1..3).map(|i| json!({"day": (chrono::Utc::now() + chrono::Duration::days(i)).format("%Y-%m-%d").to_string(), "kind": "closed", "name": "test"})).collect();
        put(&one.join("data/shared/market_calendar.json"), json!({"days": days}).to_string());
        put(&one.join("data/shared/brokers/token.json"), "secret-token");
        std::fs::set_permissions(one.join("data/shared/brokers/token.json"), std::fs::Permissions::from_mode(0o600)).unwrap();
        database(&one.join("data/desk.db"), 3, 0);
        // server 1's old copy of an index that trades on server 2
        database(&one.join("data/desk_sensex.db"), 9, 0);
        put(&one.join("data/desk.logins.jsonl"), "login 1\n");
        put(&one.join("data/instruments/today.csv"), "again tomorrow");
        put(&one.join("data/desk.db.bak-1"), "old");
        put(&one.join("backup-dec/desk.db"), "old");
        put(&one.join("users/bharat/data/b.db"), "his");
        put(&one.join("trained/model.json"), noise(300_000, 7));
        put(&one.join("history/2024/chain.csv.gz"), noise(5_000_000, 1));
        for (d, n) in [("16", 21), ("17", 22), ("18", 23)] {
            recording(&one.join(format!("data/footprint/footprint-2026-12-{d}.jsonl.gz")), n);
            // the same day on both servers, from before the engines moved
            recording(&two.join(format!("data/footprint_sensex/footprint-2026-12-{d}.jsonl.gz")), if d == "16" { 21 } else { n + 10 });
        }
        put(&one.join("data/footprint/footprint-2026-12-19.jsonl"), "today");
        put(&one.join("optionselling-rs"), noise(1_200_000, 2));
        put(&one.join("current/readme"), "x");
        let _ = symlink("current", one.join("link"));
        put(&self.sys(1).join("etc/systemd/system/optionselling-web.service"), "ExecStart=/opt/optionselling/optionselling-rs live --allow-live-orders\n");
        put(&self.sys(1).join("etc/systemd/system/optionselling-web.service.d/80-login-guard.conf"), "guard");
        put(&self.sys(1).join("etc/systemd/system/optionselling-bharat.service"), "his");
        put(&self.sys(1).join("etc/caddy/Caddyfile"), "the web address");
        put(&self.sys(2).join("usr/local/sbin/engines-sync-recv"), "how server 1 comes in");
        database(&two.join("data/desk_sensex.db"), 2, 0);
        database(&two.join("data/stock_book.db"), 4, 0);
        put(&two.join("trained/model.json"), noise(300_000, 7));
        put(&two.join("optionselling-rs"), noise(1_200_000, 2));
        put(&self.sys(2).join("etc/systemd/system/optiondesk-sensex.service"), "ExecStart=/opt/engines/optionselling-rs live\n");
        put(&self.sys(2).join("etc/systemd/system/optiondesk-recorder.service"), "ExecStart=x\n");
        put(&self.sys(2).join("etc/systemd/system/optiondesk-recorder.timer"), "x\n");
        for (s, u) in [(1, "optionselling-web.service"), (1, "optionselling-bharat.service"), (2, "optiondesk-sensex.service"), (2, "optiondesk-recorder.timer")] {
            put(&self.sys(s).join("run").join(u), "");
        }
    }
    fn run(&self, words: &[&str]) -> (bool, String) {
        let o = Command::new(BIN).arg("backup").args(words).env("OPTIONDESK_BACKUP_CONFIG", self.dir.join("config1.json")).output().unwrap();
        (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    }
    fn ask(&self, q: Value) -> Value {
        put(&self.root(1).join("data/backup-in/1.req"), q.to_string());
        let (ok, t) = self.run(&["serve"]);
        assert!(ok, "{t}");
        self.status()
    }
    fn status(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.dir.join("public1/status.json")).unwrap()).unwrap()
    }
    fn connect(&self) {
        let s = self.ask(json!({"action": "connect", "client_id": "ID", "client_secret": "SECRET"}));
        assert_eq!((s["drive"].as_bool(), s["said"]["good"].as_bool()), (Some(true), Some(true)), "{s}");
    }
    fn key(&self) -> String {
        std::fs::read_to_string(self.dir.join("secrets1/recovery.key")).unwrap().trim().to_string()
    }
    /// Every file of both desks that an import may change, with its rights.
    fn picture(&self) -> BTreeMap<String, (Vec<u8>, u32)> {
        fn go(top: &Path, d: &Path, out: &mut BTreeMap<String, (Vec<u8>, u32)>) {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let (p, t) = (e.path(), e.file_type().unwrap());
                let name = p.strip_prefix(top).unwrap().to_str().unwrap().to_string();
                if name.contains(".undo") {
                    continue;
                }
                if t.is_symlink() {
                    out.insert(name, (std::fs::read_link(&p).unwrap().to_str().unwrap().into(), 0));
                } else if t.is_dir() {
                    go(top, &p, out);
                } else if name.ends_with(".db") && !name.contains("users/") && !name.contains("backup-") {
                    out.insert(name, (format!("{} open", open_in(&p)).into_bytes(), std::fs::metadata(&p).unwrap().permissions().mode()));
                } else if !name.contains("-wal") && !name.contains("-shm") && !name.ends_with("/log") {
                    out.insert(name, (std::fs::read(&p).unwrap(), std::fs::metadata(&p).unwrap().permissions().mode()));
                }
            }
        }
        let mut out = BTreeMap::new();
        for d in ["root1", "root2", "sys1", "sys2"] {
            go(&self.dir, &self.dir.join(d), &mut out);
        }
        out
    }
    /// Days later: trades, files and the program have changed.
    fn live_on(&self) {
        database(&self.root(1).join("data/desk.db"), 5, 0);
        database(&self.root(2).join("data/stock_book.db"), 1, 0);
        put(&self.root(1).join("data/desk.logins.jsonl"), "login 1\nlogin 2\n");
        put(&self.root(1).join("data/new-list.json"), "new");
        put(&self.root(1).join("optionselling-rs"), noise(1_300_000, 3));
        std::fs::remove_file(self.root(2).join("trained/model.json")).unwrap();
        put(&self.sys(2).join("etc/systemd/system/optiondesk-new.service"), "ExecStart=x\n");
        put(&self.sys(2).join("run/optiondesk-new.service"), "");
    }
}

fn same(a: &BTreeMap<String, (Vec<u8>, u32)>, b: &BTreeMap<String, (Vec<u8>, u32)>, but: &[&str]) {
    let names: std::collections::BTreeSet<&String> = a.keys().chain(b.keys()).collect();
    let off: Vec<&String> = names.into_iter().filter(|n| !but.contains(&n.as_str()) && a.get(*n) != b.get(*n)).collect();
    assert!(off.is_empty(), "different: {off:?}");
}

// ---- the tests -----------------------------------------------------------------------------------------------------------

/// Eight evenings: never more than five copies stay, the oldest goes, for good, and only once the new one is there.
#[test]
fn five_copies_stay_in_drive_and_the_oldest_goes() {
    let d = Desk::new("five");
    d.connect();
    {
        // his own files in the same Drive
        let mut w = d.net.w.lock().unwrap();
        w.files.insert("his".into(), File { name: "OptionDesk-2020-01-01-2100.zip".into(), foreign: true, ..Default::default() });
    }
    // seven older copies' worth of evenings: their dates are moved back so that they differ
    for i in 0..8 {
        let (ok, t) = d.run(&["run"]);
        assert!(ok, "{t}");
        let mut w = d.net.w.lock().unwrap();
        assert_eq!(w.copies(), (i + 1).min(5), "evening {i}");
        let newest = w.files.iter().filter(|(_, f)| f.props.get("optiondesk").is_some_and(|v| v == "backup")).max_by_key(|(id, _)| id.to_string()).unwrap().0.clone();
        let f = w.files.get_mut(&newest).unwrap();
        f.name = format!("evening {i}");
        f.props.insert("made".into(), (1_700_000_000 + i * 86400).to_string());
    }
    let w = d.net.w.lock().unwrap();
    assert_eq!(w.erased, ["evening 0", "evening 1", "evening 2"]);
    assert!(w.files.contains_key("his"));
    assert_eq!((w.most, &w.at_erase[..]), (6, &[6, 6, 6][..]), "the new one was there before the old one went");
    assert!(!w.calls.iter().any(|c| c.contains("trash")));
    // one zip stays on the server
    assert_eq!(std::fs::read_dir(d.dir.join("work1/here")).unwrap().count(), 1);
    let s = d.status();
    assert_eq!((s["copies"].as_array().unwrap().len(), s["last"]["drive"].as_bool(), s["last"]["telegram"].as_bool(), s["last"]["checked"].as_bool()), (5, Some(true), Some(true), Some(true)));
    assert_eq!(s["last"]["problem"], Value::Null);
}

/// Old recordings go up once, however many copies there are; new ones in a box of their own; and a box goes when no copy
/// needs it any more.
#[test]
fn old_recordings_are_stored_once() {
    let d = Desk::new("once");
    d.connect();
    let night = |i: i64| {
        let (ok, t) = d.run(&["run"]);
        assert!(ok, "{t}");
        assert_eq!(d.status()["last"]["problem"], Value::Null);
        // an evening later
        let mut w = d.net.w.lock().unwrap();
        for f in w.files.values_mut().filter(|f| f.props.get("made").is_some_and(|m| m.parse::<i64>().unwrap() > 1_750_000_000)) {
            f.props.insert("made".into(), (1_700_000_000 + i * 86400).to_string());
        }
    };
    night(0);
    {
        let w = d.net.w.lock().unwrap();
        let b = w.boxes();
        // five different files of 0.9 MB: the one both servers have is in it once
        assert!(b.len() == 1 && (4_500_000..4_700_000).contains(&b[0].1), "{b:?}");
        assert!(w.newest().body.len() < 7_500_000, "the copy itself holds none of them");
    }
    night(1);
    assert_eq!(d.net.w.lock().unwrap().boxes().len(), 1, "nothing new, no new box");
    // the next day's
    recording(&d.root(2).join("data/recorder/quotes/quotes-2026-12-19.csv.gz"), 50);
    night(2);
    {
        let w = d.net.w.lock().unwrap();
        let mut b = w.boxes();
        b.sort_by_key(|x| x.1);
        assert!(b.len() == 2 && b[0].1 < 1_000_000, "{b:?}");
        assert_eq!((w.copies(), d.status()["recordings"][0].as_i64()), (3, Some(2)));
    }
    // somebody deletes that box from his Drive: the recording goes up again
    {
        let mut w = d.net.w.lock().unwrap();
        let id = w.files.iter().find(|(_, f)| f.props["optiondesk"] == "recordings" && f.body.len() < 1_000_000).unwrap().0.clone();
        w.files.remove(&id);
    }
    night(3);
    assert_eq!(d.net.w.lock().unwrap().boxes().len(), 2);
    // that day's recording is not on the server any more: its box goes once five copies without it are there
    std::fs::remove_file(d.root(2).join("data/recorder/quotes/quotes-2026-12-19.csv.gz")).unwrap();
    for i in 4..8 {
        night(i);
            assert_eq!(d.net.w.lock().unwrap().boxes().len(), 2, "evening {i}");
    }
    night(8);
    let w = d.net.w.lock().unwrap();
    assert_eq!((w.boxes().len(), w.copies()), (1, 5));
}

/// An import takes recordings from the servers while they are there, and from Drive when they are lost.
#[test]
fn an_import_finds_the_old_recordings() {
    let d = Desk::new("lost");
    d.connect();
    let then = d.picture();
    assert!(d.run(&["run"]).0);
    let id = d.ask(json!({"action": "refresh"}))["copies"][0]["id"].as_str().unwrap().to_string();
    let fetched = |d: &Desk| d.net.w.lock().unwrap().fetched.clone();
    let but = ["sys1/etc/systemd/system/optionselling-web.service"];
    for lost in [false, true] {
        d.live_on();
        let _ = std::fs::remove_file(d.sys(2).join("run/optiondesk-new.service"));
        if lost {
            std::fs::remove_file(d.root(1).join("data/footprint/footprint-2026-12-17.jsonl.gz")).unwrap();
            put(&d.root(2).join("data/footprint_sensex/footprint-2026-12-18.jsonl.gz"), "damaged on the disk");
        }
        std::fs::remove_dir_all(d.dir.join("work1/here")).unwrap_or(());
        d.net.w.lock().unwrap().fetched.clear();
        let c = d.ask(json!({"action": "check", "id": id}))["check"].clone();
        assert_eq!(c["ok"], true, "{c}");
        assert_eq!(fetched(&d).iter().filter(|n| n.contains("recordings")).count(), usize::from(lost), "{:?}", fetched(&d));
        let s = d.ask(json!({"action": "import", "id": id}));
        assert_eq!(s["said"]["good"], true, "{s}");
        same(&then, &d.picture(), &[but[0], "root1/data/desk.logins.jsonl"]);
        assert!(!d.dir.join("work1/import-recordings").exists());
    }
    // what came back is known for what it is: the next copy is as small as the first
    assert!(d.run(&["run"]).0);
    {
        let w = d.net.w.lock().unwrap();
        assert!(w.boxes().len() == 1 && w.newest().body.len() < 7_500_000, "{:?} {}", w.boxes(), w.newest().body.len());
    }
    // lost here and in Drive: said before anything is touched
    std::fs::remove_file(d.root(1).join("data/footprint/footprint-2026-12-17.jsonl.gz")).unwrap();
    let now = d.picture();
    d.net.w.lock().unwrap().files.retain(|_, f| f.props.get("optiondesk").is_none_or(|v| v != "recordings"));
    let c = d.ask(json!({"action": "check", "id": id}))["check"].clone();
    assert!(c["problem"].as_str().unwrap().contains("not in Google Drive any more"), "{c}");
    same(&now, &d.picture(), &[]);
}

/// Whatever goes wrong on the way to Drive, no older copy is lost.
#[test]
fn a_failed_upload_costs_no_older_copy() {
    let d = Desk::new("fails");
    d.connect();
    for _ in 0..5 {
        assert!(d.run(&["run"]).0);
    }
    let before: Vec<String> = d.net.w.lock().unwrap().files.keys().cloned().collect();
    let still = |what: &str| {
        let w = d.net.w.lock().unwrap();
        assert_eq!(w.files.keys().cloned().collect::<Vec<_>>(), before, "{what}");
        let s = d.status();
        assert_eq!(s["last"]["drive"], false, "{what}");
        assert!(w.said.iter().any(|t| t.contains("not everywhere")), "{what}: he is told");
        s["last"]["problem"].as_str().unwrap().to_string()
    };
    d.net.w.lock().unwrap().damage = true;
    d.run(&["run"]);
    assert!(still("damaged").contains("not the same"));
    {
        let mut w = d.net.w.lock().unwrap();
        (w.damage, w.full) = (false, true);
    }
    d.run(&["run"]);
    assert!(still("full").contains("full"));
    {
        let mut w = d.net.w.lock().unwrap();
        (w.full, w.ended) = (false, true);
    }
    d.run(&["run"]);
    assert!(still("access ended").contains("Connect it again"));
    // answers that get lost are made good, and a list that lags behind doesn't cost the wrong copy
    {
        let mut w = d.net.w.lock().unwrap();
        (w.ended, w.drop_pieces, w.lag) = (false, 2, 1);
    }
    let (ok, t) = d.run(&["run"]);
    assert!(ok, "{t}");
    let s = d.status();
    assert_eq!((s["last"]["drive"].as_bool(), &s["last"]["problem"]), (Some(true), &Value::Null), "{s}");
    assert_eq!(d.net.w.lock().unwrap().copies(), 5);
    // an old one that can't go is said, and goes the next time
    d.net.w.lock().unwrap().no_delete = true;
    d.run(&["run"]);
    assert_eq!(d.net.w.lock().unwrap().copies(), 6);
    assert!(d.status()["last"]["problem"].as_str().unwrap().contains("could not be deleted"));
    d.net.w.lock().unwrap().no_delete = false;
    d.run(&["run"]);
    assert_eq!(d.net.w.lock().unwrap().copies(), 5);
}

/// The way back: both desks as they were, and one step further back.
#[test]
fn an_import_brings_both_desks_back_and_undo_takes_it_away_again() {
    let d = Desk::new("import");
    d.connect();
    let then = d.picture();
    let (ok, t) = d.run(&["run"]);
    assert!(ok, "{t}");
    same(&then, &d.picture(), &[]);
    d.live_on();
    let now = d.picture();

    let id = d.ask(json!({"action": "refresh"}))["copies"][0]["id"].as_str().unwrap().to_string();
    // from Google Drive, not from this server's own copy
    std::fs::remove_dir_all(d.dir.join("work1/here")).unwrap();
    // nothing goes in unchecked
    assert_eq!(d.ask(json!({"action": "import", "id": id}))["said"]["good"], false);
    let c = d.ask(json!({"action": "check", "id": id}))["check"].clone();
    assert_eq!((c["ok"].as_bool(), c["open_then"].as_i64(), c["open_now"].as_i64(), c["program_same"].as_bool()), (Some(true), Some(9), Some(8), Some(false)), "{c}");
    same(&now, &d.picture(), &[]);
    let s = d.ask(json!({"action": "import", "id": id}));
    assert_eq!(s["said"]["good"], true, "{s}");
    let got = d.picture();
    // the one difference: real orders stay off. The logins of these days stay too.
    let web = "sys1/etc/systemd/system/optionselling-web.service";
    same(&then, &got, &[web, "root1/data/desk.logins.jsonl", "sys2/run/optiondesk-new.service"]);
    assert_eq!(got[web].0, b"ExecStart=/opt/optionselling/optionselling-rs live\n");
    assert_eq!(got["root1/data/desk.logins.jsonl"].0, b"login 1\nlogin 2\n");
    assert!(!got.contains_key("sys2/run/optiondesk-new.service"), "a program from later doesn't run on");
    assert!(d.net.w.lock().unwrap().said.iter().any(|t| t.contains("Import done")));

    let s = d.ask(json!({"action": "undo"}));
    assert_eq!((s["said"]["good"].as_bool(), &s["undo"]), (Some(true), &Value::Null), "{s}");
    same(&now, &d.picture(), &[]);
    assert_eq!(d.ask(json!({"action": "undo"}))["said"]["good"], false);
}

/// A server that doesn't come up brings the desk from before back on both.
#[test]
fn an_import_that_fails_puts_everything_back() {
    let d = Desk::new("back");
    d.connect();
    for (s, unit) in [(1u8, "optionselling-web.service"), (2, "optiondesk-sensex.service")] {
        let at = d.sys(s).join("etc/systemd/system").join(unit);
        let good = std::fs::read(&at).unwrap();
        put(&at, "ExecStart=BROKEN\n");
        assert!(d.run(&["run"]).0);
        put(&at, good);
        d.live_on();
        let now = d.picture();
        let id = d.ask(json!({"action": "refresh"}))["copies"][0]["id"].as_str().unwrap().to_string();
        assert_eq!(d.ask(json!({"action": "check", "id": id}))["check"]["ok"], true);
        let r = d.ask(json!({"action": "import", "id": id}));
        let said = r["said"]["text"].as_str().unwrap();
        assert!(said.contains("back as it was before"), "{said}");
        same(&now, &d.picture(), &[]);
        d.fill();
        for u in ["etc/systemd/system/optiondesk-new.service", "run/optiondesk-new.service"] {
            std::fs::remove_file(d.sys(2).join(u)).unwrap();
        }
    }
}

/// A real position, a zip of somebody else's, a wrong key, a damaged one: nothing on the desk moves.
#[test]
fn what_an_import_refuses() {
    let d = Desk::new("refuse");
    d.connect();
    assert!(d.run(&["run"]).0);
    let zip = std::fs::read_dir(d.dir.join("work1/here")).unwrap().next().unwrap().unwrap().path();
    let whole = std::fs::read(&zip).unwrap();
    let id = d.ask(json!({"action": "refresh"}))["copies"][0]["id"].as_str().unwrap().to_string();
    let upload = |b: &[u8]| {
        put(&d.root(1).join("data/backup-in/upload.zip"), b);
        d.ask(json!({"action": "check", "id": "file"}))["check"].clone()
    };
    assert_eq!(upload(&whole)["ok"], true);
    let mut hurt = whole.clone();
    let mid = hurt.len() / 2;
    hurt[mid] ^= 1;
    assert_eq!(upload(&hurt)["ok"], false);
    assert_eq!(upload(&whole[..mid])["ok"], false);
    assert_eq!(upload(b"no zip at all")["ok"], false);
    // another desk's zip, even with the same key
    let other = Desk::new("refuse-other");
    std::fs::create_dir_all(other.dir.join("secrets1")).unwrap();
    std::fs::write(other.dir.join("secrets1/recovery.key"), d.key()).unwrap();
    assert!(other.run(&["run"]).0);
    let z = std::fs::read(std::fs::read_dir(other.dir.join("work1/here")).unwrap().next().unwrap().unwrap().path()).unwrap();
    let c = upload(&z);
    assert!(c["problem"].as_str().unwrap().contains("did not make it"), "{c}");
    // a real trade on either server
    for s in [1u8, 2] {
        d.fill();
        assert_eq!(d.ask(json!({"action": "check", "id": id}))["check"]["ok"], true);
        database(&d.root(s).join(if s == 1 { "data/desk.db" } else { "data/stock_book.db" }), 1, 1);
        let now = d.picture();
        let r = d.ask(json!({"action": "import", "id": id}));
        assert!(r["said"]["text"].as_str().unwrap().contains("real trade is open"), "{r}");
        same(&now, &d.picture(), &[]);
    }
    // an open market
    d.fill();
    let day = |i: i64| (chrono::Utc::now() + chrono::Duration::days(i)).format("%Y-%m-%d").to_string();
    put(&d.root(1).join("data/shared/market_calendar.json"), json!({"days": [{"day": day(0), "kind": "special", "open": "00:30", "close": "23:30"}, {"day": day(1), "kind": "special", "open": "00:30", "close": "23:30"}]}).to_string());
    assert!(!d.run(&["run"]).0);
    assert_eq!(d.ask(json!({"action": "check", "id": id}))["check"]["ok"], true);
    assert!(d.ask(json!({"action": "import", "id": id}))["said"]["text"].as_str().unwrap().contains("market day"));
}

/// The server goes down in the middle of an import: the next start brings the desk from before back.
#[test]
fn an_import_cut_off_by_a_power_cut() {
    let d = Desk::new("cut");
    d.connect();
    assert!(d.run(&["run"]).0);
    d.live_on();
    let now = d.picture();
    let id = d.ask(json!({"action": "refresh"}))["copies"][0]["id"].as_str().unwrap().to_string();
    for (s, word) in [(1u8, "stop"), (2, "stop"), (2, "daemon-reload"), (2, "start"), (1, "daemon-reload"), (1, "start")] {
        assert_eq!(d.ask(json!({"action": "check", "id": id}))["check"]["ok"], true);
        // the whole job dies at that moment
        let ctl = d.sys(s).join("ctl");
        let good = std::fs::read_to_string(&ctl).unwrap();
        put(&ctl, good.replace("case $w in", &format!("test $w = {word} && {{ pkill -9 -f {} ; sleep 1; exit 1; }}\ncase $w in", d.dir.join("config2.json").display())).replace("pkill -9 -f", &format!("kill -9 $(cat {}/pid);: ", d.dir.display())));
        put(&d.root(1).join("data/backup-in/1.req"), json!({"action": "import", "id": id}).to_string());
        let mut c = Command::new(BIN).args(["backup", "serve"]).env("OPTIONDESK_BACKUP_CONFIG", d.dir.join("config1.json")).stderr(std::process::Stdio::null()).spawn().unwrap();
        put(&d.dir.join("pid"), c.id().to_string());
        assert!(!c.wait().unwrap().success(), "it was killed at {word} on server {s}");
        std::thread::sleep(std::time::Duration::from_millis(1500));
        std::fs::write(&ctl, &good).unwrap();
        // the services a power cut leaves are those that are switched on
        let (ok, t) = d.run(&["serve"]);
        assert!(ok, "{t}");
        let said = d.status()["said"]["text"].as_str().unwrap().to_string();
        assert!(said.contains("back as it was before"), "{word} on {s}: {said}");
        same(&now, &d.picture(), &[]);
    }
}

/// Both halves on two new servers that hold nothing: the same desks, with the web address, the scripts between them, and a
/// new private address where the old one stood.
#[test]
fn a_new_pair_of_servers() {
    let d = Desk::new("old");
    d.connect();
    put(&d.sys(1).join("etc/iptables/rules.v4"), "-s 10.0.0.165 -j ACCEPT");
    assert!(d.run(&["run"]).0);
    let zip = std::fs::read_dir(d.dir.join("work1/here")).unwrap().next().unwrap().unwrap().path();
    // the folder as it comes out of his Drive
    let boxes = d.dir.join("from-drive");
    for f in d.net.w.lock().unwrap().files.values().filter(|f| f.name.contains("recordings")) {
        put(&boxes.join(&f.name), &f.body);
    }
    let n = Desk::new("new");
    for s in [1, 2] {
        for x in [n.root(s), n.sys(s).join("etc"), n.sys(s).join("usr"), n.sys(s).join("run")] {
            let _ = std::fs::remove_dir_all(x);
        }
        std::fs::create_dir_all(n.root(s).join("data/backup-in")).unwrap();
        std::fs::create_dir_all(n.sys(s).join("run")).unwrap();
        let go = |key: &str, with: &[&str]| {
            let mut c = Command::new(BIN).args(["backup", "new-server", zip.to_str().unwrap(), &s.to_string(), "10.0.0.165=10.0.0.7"]).args(with).env("OPTIONDESK_BACKUP_CONFIG", n.dir.join(format!("config{s}.json")))
                .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
            c.stdin.take().unwrap().write_all(format!("{key}\n").as_bytes()).unwrap();
            let o = c.wait_with_output().unwrap();
            (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
        };
        let with = ["--recordings", boxes.to_str().unwrap()];
        assert!(!go("ABCD-EFGH-JKLM-NPQR-STUV-WXYZ", &with).0, "a wrong key");
        let (ok, t) = go(&d.key(), &[]);
        assert!(!ok && t.contains("OptionDesk-recordings-"), "{t}");
        let (ok, t) = go(&d.key().to_lowercase(), &with);
        assert!(ok, "{t}");
        assert!(t.contains(if s == 1 { "3 open paper trades" } else { "6 open paper trades" }), "{t}");
        // never over a desk that is there
        assert!(!go(&d.key(), &with).0);
    }
    let (a, b) = (d.picture(), n.picture());
    for (k, v) in &a {
        let left = k.contains("/run/") || k.contains("/users/") || k.contains("backup-") || k.contains("instruments") || k.contains(".bak-") || k.ends_with("/ctl") || k.contains("bharat");
        if left {
        } else if k.ends_with("rules.v4") {
            assert_eq!(b[k].0, b"-s 10.0.0.7 -j ACCEPT");
        } else if k.ends_with("optionselling-web.service") {
            assert!(!String::from_utf8_lossy(&b[k].0).contains("live-orders"));
        } else {
            assert_eq!(Some(v), b.get(k), "{k}");
        }
    }
    assert_eq!(n.key(), d.key());
}

/// The small zip from Telegram brings trades and settings back and leaves the rest alone.
#[test]
fn the_small_zip_from_telegram() {
    let d = Desk::new("small");
    assert!(d.run(&["run"]).0);
    let (name, zip) = d.net.w.lock().unwrap().sent[0].clone();
    assert!(name.starts_with("OptionDesk-small-") && zip.len() < 1_500_000, "{name} {}", zip.len());
    let then = d.picture();
    d.live_on();
    let now = d.picture();
    put(&d.root(1).join("data/backup-in/upload.zip"), &zip);
    let c = d.ask(json!({"action": "check", "id": "file"}))["check"].clone();
    assert_eq!((c["ok"].as_bool(), c["small"].as_bool(), c["open_then"].as_i64()), (Some(true), Some(true), Some(9)), "{c}");
    let s = d.ask(json!({"action": "import", "id": "file"}));
    assert_eq!(s["said"]["good"], true, "{s}");
    let got = d.picture();
    for f in ["root1/data/desk.db", "root2/data/stock_book.db", "root2/trained/model.json"] {
        assert_eq!(got[f], then[f], "{f}");
    }
    for f in ["root1/data/new-list.json", "root1/optionselling-rs", "sys2/run/optiondesk-new.service", "root1/history/2024/chain.csv.gz"] {
        assert_eq!(got[f], now[f], "{f}");
    }
    assert_eq!(d.ask(json!({"action": "undo"}))["said"]["good"], true);
    same(&now, &d.picture(), &[]);
}

/// No secret is where it doesn't belong, and the recovery key goes to the desk once, in a file of its own.
#[test]
fn secrets_stay_where_they_belong() {
    let d = Desk::new("secrets");
    d.connect();
    assert!(d.run(&["run"]).0);
    let key = d.key();
    let zip = std::fs::read(std::fs::read_dir(d.dir.join("work1/here")).unwrap().next().unwrap().unwrap().path()).unwrap();
    assert!(!zip.windows(12).any(|w| w == b"secret-token"));
    let w = d.net.w.lock().unwrap();
    for text in w.said.iter().chain(std::iter::once(&d.status().to_string())) {
        assert!(![key.as_str(), "SECRET", "REFRESH", "ACCESS", "TOKEN"].iter().any(|s| text.contains(s)), "{text}");
    }
    drop(w);
    for (f, m) in [("secrets1/recovery.key", 0o600), ("secrets1/drive.json", 0o600), ("secrets1/seal", 0o600), ("secrets1", 0o700), ("work1", 0o700)] {
        assert_eq!(std::fs::metadata(d.dir.join(f)).unwrap().permissions().mode() & 0o777, m, "{f}");
    }
    assert!(!d.dir.join("secrets2").exists(), "server 2 holds no key");
    d.ask(json!({"action": "key", "nonce": "abc123", "at": chrono::Utc::now().timestamp()}));
    let at = d.root(1).join("data/backup-in/key-abc123.json");
    assert_eq!(serde_json::from_str::<Value>(&std::fs::read_to_string(&at).unwrap()).unwrap()["key"], key.as_str());
    assert_eq!(std::fs::metadata(&at).unwrap().permissions().mode() & 0o777, 0o600);
    d.ask(json!({"action": "key", "nonce": "../../x", "at": chrono::Utc::now().timestamp()}));
    assert!(!d.root(1).join("x.json").exists());
    // a link in the inbox is not followed
    std::fs::remove_file(&at).unwrap();
    symlink(d.dir.join("secrets1/recovery.key"), d.root(1).join("data/backup-in/upload.zip")).unwrap();
    assert_eq!(d.ask(json!({"action": "check", "id": "file"}))["check"]["ok"], false);
}
