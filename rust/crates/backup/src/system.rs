//! The server's own things: users, file owners, services.

use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::{say, Config, Res};

fn names(file: &str) -> Vec<(String, u32)> {
    std::fs::read_to_string(file).unwrap_or_default().lines().filter_map(|l| {
        let mut p = l.split(':');
        Some((p.next()?.to_string(), p.nth(1)?.parse().ok()?))
    }).collect()
}

/// Owners by name, since a new server may number them differently.
pub struct Owners {
    users: Vec<(String, u32)>,
    groups: Vec<(String, u32)>,
}
impl Owners {
    pub fn read() -> Owners {
        Owners { users: names("/etc/passwd"), groups: names("/etc/group") }
    }
    pub fn of(&self, m: &std::fs::Metadata) -> String {
        let name = |v: &[(String, u32)], id: u32| v.iter().find(|x| x.1 == id).map_or_else(|| id.to_string(), |x| x.0.clone());
        format!("{}:{}", name(&self.users, m.uid()), name(&self.groups, m.gid()))
    }
    pub fn ids(&self, owner: &str) -> Res<(u32, u32)> {
        let (u, g) = owner.split_once(':').ok_or("a file has no owner")?;
        let id = |v: &[(String, u32)], n: &str| v.iter().find(|x| x.0 == n).map(|x| x.1).or_else(|| n.parse().ok()).ok_or(format!("this server has no user or group {n}"));
        Ok((id(&self.users, u)?, id(&self.groups, g)?))
    }
    /// Gives a file (a link itself, not where it points) its owner and rights.
    pub fn set(&self, p: &Path, owner: &str, mode: Option<u32>) -> Res<()> {
        use std::os::unix::fs::PermissionsExt;
        let (u, g) = self.ids(owner)?;
        if unsafe { libc::geteuid() } == 0 {
            let c = std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(say(p.display()))?;
            // SAFETY: a plain call with a valid path
            if unsafe { libc::lchown(c.as_ptr(), u, g) } != 0 {
                return Err(format!("{}: {}", p.display(), std::io::Error::last_os_error()));
            }
        }
        match mode {
            Some(m) => std::fs::set_permissions(p, std::fs::Permissions::from_mode(m & 0o7777)).map_err(say(p.display())),
            None => Ok(()),
        }
    }
}

pub fn run(cmd: &str, args: &[&str], limit: Duration) -> Res<String> {
    let mut c = Command::new(cmd).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(say(cmd))?;
    let end = Instant::now() + limit;
    loop {
        match c.try_wait().map_err(say(cmd))? {
            Some(_) => break,
            None if Instant::now() > end => {
                let _ = c.kill();
                let _ = c.wait();
                return Err(format!("{cmd} {} took too long", args.join(" ")));
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    let o = c.wait_with_output().map_err(say(cmd))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).to_string())
    } else {
        Err(format!("{cmd} {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim()))
    }
}

/// The desk's services on this server, and nobody else's.
pub struct Services<'a> {
    cfg: &'a Config,
}
impl<'a> Services<'a> {
    pub fn new(cfg: &'a Config) -> Self {
        Services { cfg }
    }
    fn ctl(&self, args: &[&str]) -> Res<String> {
        // a restart may wait for a program that saves its session
        run(&self.cfg.systemctl, args, Duration::from_secs(180))
    }
    fn mine(name: &str) -> bool {
        crate::plan::system(&format!("/etc/systemd/system/{name}"))
    }
    /// Units that are running or waiting for their time.
    pub fn running(&self) -> Res<Vec<String>> {
        let t = self.ctl(&["list-units", "--plain", "--no-legend", "--full", "--state=active,activating", "optionselling-*", "optiondesk-*"])?;
        Ok(t.lines().filter_map(|l| l.split_whitespace().next()).filter(|n| Self::mine(n)).map(str::to_string).collect())
    }
    pub fn enabled(&self) -> Res<Vec<String>> {
        let t = self.ctl(&["list-unit-files", "--no-legend", "--full", "--state=enabled", "optionselling-*", "optiondesk-*"])?;
        Ok(t.lines().filter_map(|l| l.split_whitespace().next()).filter(|n| Self::mine(n)).map(str::to_string).collect())
    }
    /// Timers first, so that nothing starts a job again behind our back.
    pub fn stop(&self, units: &[String]) -> Res<()> {
        for last in [false, true] {
            let some: Vec<&str> = units.iter().map(String::as_str).filter(|u| u.ends_with(".service") == last).collect();
            if !some.is_empty() {
                self.ctl(&[&["stop"], &some[..]].concat())?;
            }
        }
        Ok(())
    }
    pub fn reload(&self) -> Res<()> {
        self.ctl(&["daemon-reload"]).map(|_| ())
    }
    /// Starts those that exist; services before timers.
    pub fn start(&self, units: &[String]) -> Res<()> {
        for first in [true, false] {
            let some: Vec<&str> = units.iter().map(String::as_str).filter(|u| u.ends_with(".service") == first && self.cfg.sys("/etc/systemd/system").join(u).exists())
                // a recorder's job is started by its timer, not by us
                .filter(|u| !(first && self.cfg.sys("/etc/systemd/system").join(u.replace(".service", ".timer")).exists())).collect();
            if !some.is_empty() {
                self.ctl(&[&["start"], &some[..]].concat())?;
            }
        }
        Ok(())
    }
    pub fn enable(&self, units: &[String]) -> Res<()> {
        let some: Vec<&str> = units.iter().map(String::as_str).filter(|u| self.cfg.sys("/etc/systemd/system").join(u).exists()).collect();
        if some.is_empty() {
            return Ok(());
        }
        self.ctl(&[&["enable"], &some[..]].concat()).map(|_| ())
    }
    /// Where the running desks of this server answer (their start line's --host and --port, or the desk's usual ones).
    fn doors(&self, units: &[String]) -> Vec<(String, String)> {
        let mut out = vec![];
        for u in units.iter().filter(|u| u.ends_with(".service")) {
            let Ok(t) = self.ctl(&["show", u, "-p", "ExecStart", "--value"]) else { continue };
            let w: Vec<&str> = t.split_whitespace().collect();
            if !w.contains(&"ui") {
                continue;
            }
            let arg = |n: &str| w.iter().position(|x| *x == n).and_then(|i| w.get(i + 1)).map(|x| x.to_string()).or_else(|| w.iter().find_map(|x| x.strip_prefix(&format!("{n}=")).map(str::to_string)));
            let host = arg("--host").filter(|h| h != "0.0.0.0").unwrap_or_else(|| "127.0.0.1".into());
            out.push((u.clone(), format!("{host}:{}", arg("--port").unwrap_or_else(|| "8765".into()))));
        }
        out
    }
    /// Waits until every service runs and every desk takes calls.
    pub fn healthy(&self, units: &[String], limit: Duration) -> Res<()> {
        let end = Instant::now() + limit;
        let doors = self.doors(units);
        let services: Vec<&String> = units.iter().filter(|u| u.ends_with(".service") && !self.cfg.sys("/etc/systemd/system").join(u.replace(".service", ".timer")).exists() && self.cfg.sys("/etc/systemd/system").join(u).exists()).collect();
        loop {
            let down = services.iter().find(|u| self.ctl(&["is-active", u]).is_err()).map(|u| u.to_string());
            let shut = down.or_else(|| doors.iter().find(|(_, a)| !answers(a)).map(|(u, _)| u.clone()));
            match shut {
                None => return Ok(()),
                Some(u) if Instant::now() > end => return Err(format!("{} did not come up", u.trim_end_matches(".service"))),
                Some(_) => std::thread::sleep(Duration::from_secs(1)),
            }
        }
    }
}

fn answers(addr: &str) -> bool {
    use std::net::ToSocketAddrs;
    addr.to_socket_addrs().ok().and_then(|mut a| a.next()).is_some_and(|a| std::net::TcpStream::connect_timeout(&a, Duration::from_secs(3)).is_ok())
}

/// The lowest turn at the processor and the disk: the desk comes first.
pub fn be_gentle() {
    // SAFETY: plain calls on this process; a refusal changes nothing
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS as _, 0, 15);
        #[cfg(target_os = "linux")]
        libc::syscall(libc::SYS_ioprio_set, 1, 0, 3 << 13);
    }
}

pub fn free_bytes(p: &Path) -> Option<u64> {
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
    // SAFETY: a zeroed statvfs filled by the call
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(c.as_ptr(), &mut s) == 0).then(|| s.f_bavail as u64 * s.f_frsize as u64)
    }
}
