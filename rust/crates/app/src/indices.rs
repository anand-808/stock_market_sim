//! The index selector's engines: the Nifty desk starts one engine per extra index (Bank Nifty always; Sensex, Fin
//! Nifty, Midcap Select, Next 50 when listed) and keeps it running, and its web server forwards the page's requests for that index to it
//! (`server::hosted`). One page, one address, one login.
//!
//! Each engine is this same program run as `--underlying <key> ui` on 127.0.0.1 and a free port, with:
//! * its own database next to the Nifty desk's (`telemetry_sensex.db` beside `telemetry.db`), its own footprint
//!   folder and session, so no two indices ever mix days, positions or models;
//! * the Nifty desk's broker files (`OPTIONSELLING_BROKER_STEM`): one INDstocks login for every index;
//! * no login of its own and never real orders (no `--allow-live-orders`): paper trading only; its Telegram
//!   alerts go out from the same bot and settings file as the Nifty desk's, named for its index (the day's report
//!   is the Nifty desk's, covering every index);
//! * a secret made for this run (`OPTIONSELLING_INTERNAL_KEY`), so it answers only the Nifty desk;
//! * the algo capital `$OPTIONSELLING_ALGO_CAPITAL_<KEY>` (e.g. `OPTIONSELLING_ALGO_CAPITAL_SENSEX`), else the
//!   default 2.5 lakh.
//!
//! An engine that stops is started again after a pause that grows (2 s, doubling to a minute; back to 2 s after
//! it ran 2 minutes). An engine stops when the desk stops: on SIGTERM from [`Engines::stop`], or from the kernel
//! (`PR_SET_PDEATHSIG`) if the desk dies first.
//!
//! **Engines on server 2** ([`RemoteEngines`]): with `OPTIONSELLING_ENGINES_HOST` set (the other server's private
//! address), the desk starts no engines. Each runs there as a service of its own (`--underlying <key> ui --host
//! <that address> --port <fixed port> --no-login`, deploy/engines_server2.sh) and the desk forwards to it as above.
//! Both machines read the secret from one file (`OPTIONSELLING_ENGINES_KEY_FILE`); the ports are fixed
//! ([`remote_port`], or `OPTIONSELLING_ENGINE_PORT_<KEY>`). Unset the variable and restart the desk to run the
//! engines here again.
//!
//! **An engine that fails** ([`EngineWatch`]): the desk asks each engine for its Algo page once a minute. One that
//! has not answered for five checks in a row (a crash loop, a hang, server 2 or the private link down) gets a
//! Telegram alert saying what to do; a reminder every hour while it stays down, and a message when it is back.
//! Meanwhile its page shows "starting or restarting" and the other indices carry on.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dcore::underlyings::Underlying;
use parking_lot::Mutex;
use server::hosted::{HostedDesks, HostedIndex};

/// One index's engine.
struct Engine {
    u: &'static Underlying,
    port: u16,
    db: PathBuf,
    /// the running process (0: none)
    pid: AtomicI32,
}

/// The engines started by this desk.
pub struct Engines {
    engines: Vec<Arc<Engine>>,
    stop: Arc<AtomicBool>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    pub hosted: Arc<HostedDesks>,
    /// the engines run on server 2 (nothing started here)
    remote: bool,
}

/// Checks in a row an engine may miss before the alert (a minute apart: an engine takes 1-4 minutes to answer after
/// a restart on a busy server, so a restart alone does not alert).
pub const DOWN_AFTER: u32 = 5;
/// While an engine stays down, a reminder every this many checks (an hour).
pub const REMIND_EVERY: u32 = 60;

/// One engine's health as the desk sees it.
#[derive(Clone, Debug, Default)]
struct Health {
    misses: u32,
    alerted: bool,
    since: Option<String>,
}

/// What the desk says about its engines: (Telegram key, message), from the result of each check.
pub struct EngineWatch {
    entries: Vec<HostedIndex>,
    health: Vec<Health>,
    remote: bool,
}

impl EngineWatch {
    pub fn new(entries: &[HostedIndex], remote: bool) -> EngineWatch {
        EngineWatch { entries: entries.to_vec(), health: vec![Health::default(); entries.len()], remote }
    }

    /// Takes one round of checks (`Err`: why that engine did not answer) at wall time `now` ("HH:MM") and returns
    /// the messages to send.
    pub fn round(&mut self, results: &[Result<(), String>], now: &str) -> Vec<(String, String)> {
        let mut out = vec![];
        for ((h, st), r) in self.entries.iter().zip(self.health.iter_mut()).zip(results) {
            match r {
                Ok(()) => {
                    if st.alerted {
                        out.push((
                            format!("engine-{}", h.key),
                            format!("✅ {} desk answers again ({}:{}), down since {}.", h.label, h.host, h.port, st.since.as_deref().unwrap_or("?")),
                        ));
                    }
                    *st = Health::default();
                }
                Err(why) => {
                    st.misses += 1;
                    if st.misses == 1 {
                        st.since = Some(now.to_string());
                    }
                    let first = st.misses == DOWN_AFTER;
                    let remind = st.misses > DOWN_AFTER && (st.misses - DOWN_AFTER) % REMIND_EVERY == 0;
                    if first || remind {
                        st.alerted = true;
                        let what = if self.remote {
                            format!(
                                "It runs on server 2 ({}:{}). On server 2: sudo systemctl restart optiondesk-engine-{}. If server 2 is down, run the engines on server 1 again: sudo /usr/local/sbin/engines-switch-back (on server 1).",
                                h.host, h.port, h.key
                            )
                        } else {
                            "It runs inside this desk, which restarts it by itself; if it keeps failing, restart the desk.".to_string()
                        };
                        out.push((
                            format!("engine-{}", h.key),
                            format!(
                                "⚠️ {} desk not answering since {} ({} checks a minute apart): {}. Its page shows \"starting\"; the other indices carry on. {}",
                                h.label,
                                st.since.as_deref().unwrap_or(now),
                                st.misses,
                                why,
                                what
                            ),
                        ));
                    }
                }
            }
        }
        out
    }
}

/// Asks one engine for its Algo page: Ok when it answers 200 in time.
fn check(h: &HostedIndex, key: &str) -> Result<(), String> {
    match server::hosted::fetch(&h.host, h.port, "GET", "/data/algo", &[], b"", key) {
        Ok(up) if up.status == 200 => Ok(()),
        Ok(up) => Err(format!("it answered {}", up.status)),
        Err(e) => Err(format!("{e}")),
    }
}

/// A new random secret (hex) from the system's random source.
pub fn new_secret() -> String {
    let mut b = [0u8; 24];
    let ok = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_ok();
    if !ok {
        // no /dev/urandom: time and process id (the engines listen on 127.0.0.1 only in any case)
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        let mixed = t ^ ((std::process::id() as u128) << 64);
        b[..16].copy_from_slice(&mixed.to_le_bytes());
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A port free on 127.0.0.1 now.
fn free_port() -> std::io::Result<u16> {
    let l = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    Ok(l.local_addr()?.port())
}

/// The engine's database: `<stem>_<key>.db` next to the desk's own.
pub fn engine_db(desk_db: &str, key: &str) -> PathBuf {
    let p = Path::new(desk_db);
    let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "telemetry".into());
    p.parent().unwrap_or(Path::new("")).join(format!("{stem}_{key}.db"))
}

/// The algo capital of an index's engine: `$OPTIONSELLING_ALGO_CAPITAL_<KEY>`, else 2.5 lakh.
pub fn engine_capital(key: &str) -> f64 {
    let var = format!("OPTIONSELLING_ALGO_CAPITAL_{}", key.to_ascii_uppercase());
    std::env::var(var)
        .ok()
        .and_then(|v| v.trim().replace(',', "").parse::<f64>().ok())
        .filter(|x| x.is_finite() && *x > 0.0)
        .unwrap_or(dcore::underlyings::DEFAULT_ALGO_CAPITAL)
}

/// The fixed port of an index's engine on server 2: `$OPTIONSELLING_ENGINE_PORT_<KEY>`, else 8771 (Bank Nifty),
/// 8772 (Fin Nifty), 8773 (Midcap Select), 8774 (Next 50), 8775 (Sensex), 8779 for any other index.
pub fn remote_port(key: &str) -> u16 {
    let var = format!("OPTIONSELLING_ENGINE_PORT_{}", key.to_ascii_uppercase());
    if let Some(p) = std::env::var(var).ok().and_then(|v| v.trim().parse::<u16>().ok()).filter(|p| *p > 0) {
        return p;
    }
    match key {
        "banknifty" => 8771,
        "finnifty" => 8772,
        "midcpnifty" => 8773,
        "niftynxt50" => 8774,
        "sensex" => 8775,
        _ => 8779,
    }
}

/// "Engines on server 2": where the engines run and the secret they expect.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteEngines {
    pub host: String,
    pub key: String,
}

impl RemoteEngines {
    /// The setting from the environment: None when `OPTIONSELLING_ENGINES_HOST` is unset or empty (engines run
    /// here); an error when it is set but the secret file is missing, unreadable or too short.
    pub fn from_env() -> Result<Option<RemoteEngines>, String> {
        let host = std::env::var("OPTIONSELLING_ENGINES_HOST").unwrap_or_default();
        let file = std::env::var("OPTIONSELLING_ENGINES_KEY_FILE").unwrap_or_default();
        Self::from_settings(&host, &file)
    }

    pub fn from_settings(host: &str, key_file: &str) -> Result<Option<RemoteEngines>, String> {
        let host = host.trim();
        if host.is_empty() {
            return Ok(None);
        }
        if host.contains(|c: char| c.is_whitespace() || c == '/' || c == '@') {
            return Err(format!("OPTIONSELLING_ENGINES_HOST={host:?} is not an address"));
        }
        if key_file.trim().is_empty() {
            return Err("OPTIONSELLING_ENGINES_HOST is set but OPTIONSELLING_ENGINES_KEY_FILE (the engines' secret) is not".into());
        }
        let key = std::fs::read_to_string(key_file.trim()).map_err(|e| format!("the engines' secret file {key_file}: {e}"))?;
        let key = key.trim().to_string();
        if key.len() < 32 || key.contains(char::is_whitespace) {
            return Err(format!("the engines' secret in {key_file} must be one word of at least 32 characters"));
        }
        Ok(Some(RemoteEngines { host: host.to_string(), key }))
    }
}

impl Engines {
    /// The engines run on another server (see [`RemoteEngines`]): nothing is started here, the desk only forwards.
    pub fn remote(indices: &[&'static Underlying], r: &RemoteEngines) -> Engines {
        let entries = indices
            .iter()
            .map(|u| {
                let port = remote_port(u.key);
                println!("index selector: {} desk on {}:{} (engines on server 2)", u.label, r.host, port);
                HostedIndex { key: u.key.into(), label: u.label.into(), host: r.host.clone(), port }
            })
            .collect();
        Engines {
            engines: vec![],
            stop: Arc::new(AtomicBool::new(false)),
            threads: Mutex::new(vec![]),
            hosted: Arc::new(HostedDesks { entries, internal_key: r.key.clone() }),
            remote: true,
        }
    }

    /// Watches the engines (see [`EngineWatch`]) until the desk stops; `send(key, text)` sends one message.
    pub fn watch(&self, send: impl Fn(&str, &str) + Send + 'static) {
        let hosted = self.hosted.clone();
        let stop = self.stop.clone();
        let mut w = EngineWatch::new(&hosted.entries, self.remote);
        let t = std::thread::Builder::new().name("engine-watch".into()).spawn(move || {
            loop {
                let until = Instant::now() + Duration::from_secs(60);
                while Instant::now() < until {
                    if stop.load(Ordering::SeqCst) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
                let results: Vec<Result<(), String>> = hosted.entries.iter().map(|h| check(h, &hosted.internal_key)).collect();
                for (h, r) in hosted.entries.iter().zip(&results) {
                    if let Err(e) = r {
                        // the journal (println: this binary sets up no logger, so log:: lines go nowhere)
                        println!("engine watch: the {} desk ({}:{}) did not answer: {e}", h.label, h.host, h.port);
                    }
                }
                let now = chrono::Local::now().format("%H:%M").to_string();
                for (key, text) in w.round(&results, &now) {
                    println!("engine watch: {text}");
                    send(&key, &text);
                }
            }
        });
        match t {
            Ok(t) => self.threads.lock().push(t),
            Err(e) => eprintln!("engine watch: could not start: {e}"),
        }
    }

    /// Starts an engine for each of `indices` behind the desk whose database is `desk_db`.
    pub fn start(indices: &[&'static Underlying], desk_db: &str, config: Option<&str>, telegram: &[String]) -> std::io::Result<Engines> {
        let exe = std::env::current_exe()?;
        let secret = new_secret();
        let broker_stem = std::env::var("OPTIONSELLING_BROKER_STEM")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| Path::new(desk_db).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default());
        let list: Vec<&str> = indices.iter().map(|u| u.key).collect();
        let stop = Arc::new(AtomicBool::new(false));
        let mut engines = vec![];
        let mut entries = vec![];
        let mut threads = vec![];
        for u in indices {
            let port = free_port()?;
            let e = Arc::new(Engine { u, port, db: engine_db(desk_db, u.key), pid: AtomicI32::new(0) });
            entries.push(HostedIndex { key: u.key.into(), label: u.label.into(), host: "127.0.0.1".into(), port });
            println!("index selector: {} desk on 127.0.0.1:{} (database {})", u.label, port, e.db.display());
            let spec = Spawn {
                exe: exe.clone(),
                config: config.map(str::to_string),
                secret: secret.clone(),
                broker_stem: broker_stem.clone(),
                indices: list.join(","),
                telegram: telegram.to_vec(),
            };
            let (e2, s2) = (e.clone(), stop.clone());
            threads.push(std::thread::Builder::new().name(format!("engine-{}", u.key)).spawn(move || keep_running(&e2, &spec, &s2))?);
            engines.push(e);
        }
        Ok(Engines { engines, stop, threads: Mutex::new(threads), hosted: Arc::new(HostedDesks { entries, internal_key: secret }), remote: false })
    }

    /// Stops every engine (SIGTERM, so each saves its session; SIGKILL after 15 s) and waits for them.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        for e in &self.engines {
            signal(&e.pid, SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline && self.engines.iter().any(|e| e.pid.load(Ordering::SeqCst) != 0) {
            std::thread::sleep(Duration::from_millis(100));
        }
        for e in &self.engines {
            signal(&e.pid, SIGKILL);
        }
        for t in self.threads.lock().drain(..) {
            let _ = t.join();
        }
    }
}

#[cfg(not(unix))]
const SIGTERM: i32 = 15;
#[cfg(not(unix))]
const SIGKILL: i32 = 9;
#[cfg(unix)]
use libc::{SIGKILL, SIGTERM};

/// Windows (laptop preview only): taskkill ends the engine.
#[cfg(not(unix))]
fn signal(pid: &AtomicI32, _sig: i32) {
    let p = pid.load(Ordering::SeqCst);
    if p > 0 {
        let _ = Command::new("taskkill").args(["/PID", &p.to_string(), "/T", "/F"]).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
}

#[cfg(unix)]
fn signal(pid: &AtomicI32, sig: i32) {
    let p = pid.load(Ordering::SeqCst);
    if p > 0 {
        // SAFETY: kill(2) on a child this desk started and has not yet reaped.
        unsafe {
            libc::kill(p, sig);
        }
    }
}

struct Spawn {
    exe: PathBuf,
    config: Option<String>,
    secret: String,
    broker_stem: String,
    indices: String,
    /// Telegram arguments passed on from the desk (`--no-telegram`, or `--telegram-file PATH`)
    telegram: Vec<String>,
}

/// The command line and environment of one engine.
fn command(e: &Engine, s: &Spawn) -> Command {
    let mut c = Command::new(&s.exe);
    c.arg("--underlying").arg(e.u.key);
    if let Some(cfg) = &s.config {
        c.arg("--config").arg(cfg);
    }
    c.arg("--algo-capital").arg(format!("{}", engine_capital(e.u.key)));
    c.args(["ui", "--host", "127.0.0.1", "--port"]).arg(e.port.to_string());
    c.arg("--db").arg(&e.db);
    c.arg("--no-login");
    c.args(&s.telegram);
    c.env_remove("PORT")
        .env_remove("OPTIONSELLING_ALGO_CAPITAL")
        .env("OPTIONSELLING_UNDERLYING", e.u.key)
        .env("OPTIONSELLING_INTERNAL_KEY", &s.secret)
        .env("OPTIONSELLING_BROKER_STEM", &s.broker_stem)
        .env("OPTIONSELLING_INDICES", &s.indices)
        .stdin(Stdio::null());
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: prctl only, in the child between fork and exec: the engine gets SIGTERM if the desk dies.
        unsafe {
            c.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
    }
    c
}

fn keep_running(e: &Engine, s: &Spawn, stop: &AtomicBool) {
    let mut pause = Duration::from_secs(2);
    while !stop.load(Ordering::SeqCst) {
        let started = Instant::now();
        match command(e, s).spawn() {
            Ok(mut child) => {
                e.pid.store(child.id() as i32, Ordering::SeqCst);
                let status = child.wait();
                e.pid.store(0, Ordering::SeqCst);
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                log::warn!("index selector: the {} desk stopped ({status:?}); starting it again in {} s", e.u.label, pause.as_secs());
            }
            Err(err) => log::error!("index selector: could not start the {} desk: {err}", e.u.label),
        }
        if started.elapsed() > Duration::from_secs(120) {
            pause = Duration::from_secs(2);
        }
        let until = Instant::now() + pause;
        while Instant::now() < until && !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(200));
        }
        pause = (pause * 2).min(Duration::from_secs(60));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_files_and_capital() {
        assert_eq!(engine_db("data/telemetry.db", "sensex"), PathBuf::from("data/telemetry_sensex.db"));
        assert_eq!(engine_db("/srv/desk/live.db", "finnifty"), PathBuf::from("/srv/desk/live_finnifty.db"));
        assert_eq!(engine_capital("nosuchindex"), dcore::underlyings::DEFAULT_ALGO_CAPITAL);
        let a = new_secret();
        assert_eq!(a.len(), 48);
        assert_ne!(a, new_secret());
    }

    #[test]
    fn engines_on_server_2() {
        assert_eq!(RemoteEngines::from_settings("", "/nowhere"), Ok(None));
        assert_eq!(RemoteEngines::from_settings("  ", ""), Ok(None));
        assert!(RemoteEngines::from_settings("10.0.0.244", "").unwrap_err().contains("OPTIONSELLING_ENGINES_KEY_FILE"));
        assert!(RemoteEngines::from_settings("10.0.0.244", "/no/such/file").is_err());
        assert!(RemoteEngines::from_settings("ubuntu@10.0.0.244", "/x").is_err());
        let dir = std::env::temp_dir().join(format!("engines_key_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("engines.key");
        std::fs::write(&f, "short\n").unwrap();
        assert!(RemoteEngines::from_settings("10.0.0.244", f.to_str().unwrap()).unwrap_err().contains("32"));
        let secret = new_secret();
        std::fs::write(&f, format!("{secret}\n")).unwrap();
        let r = RemoteEngines::from_settings(" 10.0.0.244 ", f.to_str().unwrap()).unwrap().unwrap();
        assert_eq!(r, RemoteEngines { host: "10.0.0.244".into(), key: secret.clone() });
        let _ = std::fs::remove_dir_all(&dir);

        let list: Vec<&'static Underlying> =
            ["banknifty", "finnifty", "midcpnifty", "niftynxt50", "sensex"].iter().map(|k| dcore::underlyings::get(k).unwrap()).collect();
        let e = Engines::remote(&list, &r);
        let got: Vec<(String, String, u16)> = e.hosted.entries.iter().map(|h| (h.key.clone(), h.host.clone(), h.port)).collect();
        assert_eq!(
            got,
            vec![
                ("banknifty".into(), "10.0.0.244".into(), 8771),
                ("finnifty".into(), "10.0.0.244".into(), 8772),
                ("midcpnifty".into(), "10.0.0.244".into(), 8773),
                ("niftynxt50".into(), "10.0.0.244".into(), 8774),
                ("sensex".into(), "10.0.0.244".into(), 8775),
            ]
        );
        assert_eq!(e.hosted.internal_key, secret);
        e.stop(); // nothing was started here: returns at once
        assert_eq!(remote_port("nosuchindex"), 8779);
    }

    #[test]
    fn a_failed_engine_alerts_once_reminds_hourly_and_says_when_it_is_back() {
        let e = |k: &str, l: &str, p: u16| HostedIndex { key: k.into(), label: l.into(), host: "10.0.0.244".into(), port: p };
        let mut w = EngineWatch::new(&[e("banknifty", "Bank Nifty", 8771), e("sensex", "Sensex", 8775)], true);
        let ok = || Ok(());
        let down = || Err("connection refused".to_string());
        // a restart that takes four minutes: no alert
        for _ in 0..4 {
            assert!(w.round(&[down(), ok()], "09:20").is_empty());
        }
        assert!(w.round(&[ok(), ok()], "09:24").is_empty());
        // down for five checks: one alert, naming the index, since when, why and what to run
        assert!(w.round(&[down(), ok()], "10:00").is_empty());
        for _ in 0..3 {
            assert!(w.round(&[down(), ok()], "10:01").is_empty());
        }
        let got = w.round(&[down(), ok()], "10:04");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, "engine-banknifty");
        let t = &got[0].1;
        assert!(t.contains("Bank Nifty desk not answering since 10:00") && t.contains("connection refused"), "{t}");
        assert!(t.contains("sudo systemctl restart optiondesk-engine-banknifty") && t.contains("engines-switch-back"), "{t}");
        // no repeat until an hour later
        for _ in 0..(REMIND_EVERY - 1) {
            assert!(w.round(&[down(), ok()], "10:30").is_empty());
        }
        let again = w.round(&[down(), ok()], "11:04");
        assert_eq!(again.len(), 1);
        assert!(again[0].1.contains("since 10:00"), "{}", again[0].1);
        // back: one message, then quiet
        let back = w.round(&[ok(), ok()], "11:05");
        assert_eq!(back.len(), 1);
        assert!(back[0].1.contains("Bank Nifty desk answers again") && back[0].1.contains("down since 10:00"), "{}", back[0].1);
        assert!(w.round(&[ok(), ok()], "11:06").is_empty());
        // engines started by this desk: the advice is about this desk
        let mut local = EngineWatch::new(&[e("sensex", "Sensex", 40000)], false);
        let mut last = vec![];
        for _ in 0..DOWN_AFTER {
            last = local.round(&[Err("it answered 503".into())], "12:00");
        }
        assert!(last[0].1.contains("runs inside this desk") && !last[0].1.contains("server 2"), "{}", last[0].1);
    }

    /// The watch's real check against an engine that answers and one that is not there.
    #[test]
    fn the_check_asks_the_engine_for_its_algo_page() {
        use std::io::{BufRead, BufReader, Write};
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut first = String::new();
            BufReader::new(s.try_clone().unwrap()).read_line(&mut first).unwrap();
            let mut s = s;
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}").unwrap();
            first
        });
        let h = HostedIndex { key: "sensex".into(), label: "Sensex".into(), host: "127.0.0.1".into(), port };
        assert_eq!(check(&h, "k"), Ok(()));
        assert!(t.join().unwrap().starts_with("GET /data/algo "));
        let gone = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
        let h2 = HostedIndex { port: gone, ..h };
        assert!(check(&h2, "k").is_err());
    }

    #[test]
    fn engines_send_telegram_unless_the_desk_does_not() {
        let u = dcore::underlyings::get("banknifty").unwrap();
        let e = Engine { u, port: 1234, db: PathBuf::from("/tmp/t_banknifty.db"), pid: AtomicI32::new(0) };
        let spec = |telegram: Vec<String>| Spawn {
            exe: PathBuf::from("/bin/true"),
            config: None,
            secret: "s".into(),
            broker_stem: "t".into(),
            indices: "banknifty".into(),
            telegram,
        };
        let args = |s: &Spawn| command(&e, s).get_args().map(|a| a.to_string_lossy().to_string()).collect::<Vec<_>>();
        let plain = args(&spec(vec![]));
        assert!(plain.contains(&"--no-login".to_string()) && !plain.contains(&"--no-telegram".to_string()), "{plain:?}");
        let file = args(&spec(vec!["--telegram-file".into(), "/x/tg.json".into()]));
        assert!(file.ends_with(&["--telegram-file".to_string(), "/x/tg.json".to_string()]), "{file:?}");
        assert!(args(&spec(vec!["--no-telegram".into()])).contains(&"--no-telegram".to_string()));
    }
}
