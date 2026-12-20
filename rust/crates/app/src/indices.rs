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

impl Engines {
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
            entries.push(HostedIndex { key: u.key.into(), label: u.label.into(), port });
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
        Ok(Engines { engines, stop, threads: Mutex::new(threads), hosted: Arc::new(HostedDesks { entries, internal_key: secret }) })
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
