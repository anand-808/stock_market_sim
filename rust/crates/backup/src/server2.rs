//! The engines' server. It answers server 1 only, over the key the two already share, and only these words
//! (deploy/engines_server2/sync_recv.sh passes them on). It keeps no zip, no key and no Drive login.

use std::io::{BufReader, BufWriter, Read, Write};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::pack::{self, Zip};
use crate::stream::{self, About, Sender};
use crate::swap::Swap;
use crate::system::Services;
use crate::{plan, say, Config, Res};

pub const WORDS: [&str; 10] = ["backup-files", "backup-stage", "backup-stop", "backup-swap", "backup-start", "backup-back", "backup-again", "backup-have", "backup-state", "backup-clear"];

/// How long the engines may take to come up: they need about six minutes on that small server.
pub const SETTLE: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub about: About,
    pub undo: Option<i64>,
    pub half_done: bool,
    pub units: Vec<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SwapAsk {
    pub about: About,
    pub before: Vec<String>,
    pub small: bool,
    pub at: i64,
}

/// What is there now: open trades and the program.
pub fn state(cfg: &Config) -> Res<State> {
    let swap = Swap::new(cfg);
    let mut s = State { undo: swap.has_undo(), half_done: swap.half_done(), units: Services::new(cfg).running()?, ..Default::default() };
    s.about = open_now(cfg)?;
    Ok(s)
}

/// When server 2 starts: an import it was in the middle of is taken back, so that no half desk trades.
pub fn boot(cfg: &Config) -> Res<()> {
    let swap = Swap::new(cfg);
    if swap.half_done() {
        log::warn!("an import was cut off; the engines from before it come back");
        swap.stop()?;
        let units = swap.back()?;
        return Services::new(cfg).start(&units);
    }
    // half a stage from before the restart is of no use
    swap.clear_stage()
}

/// The open trades of the databases in place.
pub fn open_now(cfg: &Config) -> Res<About> {
    let mut a = About { server: cfg.server, root: cfg.root.display().to_string(), ..Default::default() };
    for (p, link) in plan::walk(&cfg.root, false)? {
        let at = cfg.root.join(&p);
        if !link && p.ends_with(".db") && pack::is_db(&at) {
            if let Some(name) = pack::counts(cfg, &p) {
                let (open, real) = pack::open_trades(&at);
                if let Some(n) = open {
                    a.open.insert(name, n);
                    a.real += real;
                }
            }
        }
    }
    let program = cfg.root.join(pack::PROGRAM);
    if program.is_file() {
        a.program = crate::sha256_file(&program)?.1.chars().take(16).collect();
    }
    Ok(a)
}

/// Server 2's side of one word.
pub fn answer(cfg: &Config, word: &str, from: &mut dyn Read, to: &mut dyn Write) -> Res<()> {
    if cfg.server != 2 {
        return Err("this is not the engines' server".into());
    }
    let swap = Swap::new(cfg);
    let ran = cfg.work.join("ran.json");
    let mut reply = |v: &dyn erased::Json| -> Res<()> { writeln!(to, "{}", v.text()?).map_err(say("server 1")) };
    match word {
        "backup-files" => {
            crate::system::be_gentle();
            let mut s = Sender::new(BufWriter::with_capacity(1 << 17, to));
            let about = pack::own_files(cfg, &|_, _| true, |i, known, r| s.file(i, known, r))?;
            s.end(Some(about))
        }
        "backup-stage" => {
            swap.clear_stage()?;
            stream::receive(&mut BufReader::with_capacity(1 << 17, from), |i, known, r| swap.stage(i, r, known.as_deref(), false))?;
            reply(&true)
        }
        // which recordings of a copy this server still has
        "backup-have" => {
            let mut t = String::new();
            from.take(1 << 24).read_to_string(&mut t).map_err(say("server 1"))?;
            let want: Vec<(String, String)> = serde_json::from_str(&t).map_err(say("server 1"))?;
            reply(&crate::keepsake::missing(cfg, &want))
        }
        "backup-clear" => {
            swap.clear_stage()?;
            reply(&true)
        }
        "backup-stop" => {
            let s = Services::new(cfg);
            let units = s.running()?;
            crate::write_private(&ran, &serde_json::to_string(&units).map_err(say("a note"))?)?;
            s.stop(&units)?;
            reply(&units)
        }
        // nothing was swapped here: what ran before the stop runs again
        "backup-again" => {
            swap.clear_stage()?;
            let units: Vec<String> = std::fs::read_to_string(&ran).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
            let s = Services::new(cfg);
            s.start(&units)?;
            s.healthy(&units, SETTLE)?;
            let _ = std::fs::remove_file(&ran);
            reply(&true)
        }
        "backup-swap" => {
            let mut t = String::new();
            from.take(1 << 20).read_to_string(&mut t).map_err(say("server 1"))?;
            let a: SwapAsk = serde_json::from_str(&t).map_err(say("server 1"))?;
            swap.swap(&a.about, a.before, a.small, a.at)?;
            reply(&open_now(cfg)?)
        }
        "backup-start" => {
            let units = swap.start()?;
            Services::new(cfg).healthy(&units, SETTLE)?;
            let _ = std::fs::remove_file(&ran);
            reply(&true)
        }
        "backup-back" => {
            swap.stop()?;
            let units = swap.back()?;
            let s = Services::new(cfg);
            s.start(&units)?;
            s.healthy(&units, SETTLE)?;
            reply(&true)
        }
        "backup-state" => {
            swap.forget(crate::now() - crate::UNDO_DAYS * 86400)?;
            reply(&state(cfg)?)
        }
        _ => Err("unknown word".into()),
    }
}

mod erased {
    use crate::{say, Res};
    /// Anything that can be written as one line of JSON.
    pub trait Json {
        fn text(&self) -> Res<String>;
    }
    impl<T: serde::Serialize> Json for T {
        fn text(&self) -> Res<String> {
            serde_json::to_string(self).map_err(say("an answer"))
        }
    }
}

// ---- server 1's side ----------------------------------------------------------------------------------------------------

fn start(cfg: &Config, word: &str) -> Res<Child> {
    let (cmd, args) = cfg.ssh.split_first().ok_or("there is no second server")?;
    Command::new(cmd).args(args).arg(word).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(say("server 2"))
}

fn end(mut c: Child) -> Res<()> {
    let mut err = String::new();
    if let Some(e) = c.stderr.take() {
        let _ = e.take(20_000).read_to_string(&mut err);
    }
    let s = c.wait().map_err(say("server 2"))?;
    if s.success() {
        return Ok(());
    }
    if s.code() == Some(255) {
        // ssh's own trouble, not the program's
        return Err("Server 2 can't be reached.".into());
    }
    let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no answer").trim().trim_start_matches("backup: ").to_string();
    Err(format!("Server 2: {last}"))
}

/// Server 2's files, one after the other.
pub fn files(cfg: &Config, take: impl FnMut(&stream::Item, Option<String>, &mut dyn Read) -> Res<()>) -> Res<About> {
    let mut c = start(cfg, "backup-files")?;
    drop(c.stdin.take());
    let out = c.stdout.take().ok_or("server 2: no answer")?;
    let r = stream::receive(&mut BufReader::with_capacity(1 << 17, out), take);
    match r {
        Ok(a) => end(c).and_then(|_| a.ok_or_else(|| "Server 2 said nothing of itself.".into())),
        Err(e) => {
            // its own words say more than "it stopped"
            let _ = c.kill();
            let its = end(c).err().filter(|x| !x.ends_with("no answer"));
            Err(if e.contains("stopped in the middle") { its.unwrap_or(e) } else { e })
        }
    }
}

/// Sends server 2 its half of a zip, which it checks file by file. `near`: recordings it has in their place.
pub fn stage(cfg: &Config, zip: &mut Zip, near: &std::collections::BTreeSet<String>) -> Res<()> {
    let mut c = start(cfg, "backup-stage")?;
    let mut s = Sender::new(BufWriter::with_capacity(1 << 17, c.stdin.take().ok_or("server 2: no answer")?));
    let mut sent = Ok(());
    for e in zip.list.files.clone().iter().filter(|e| e.server == 2 && !plan::bare(&e.item.path)) {
        sent = if e.kept.is_some() && near.contains(&e.sha256) {
            s.file(&stream::Item { here: true, ..e.item.clone() }, Some(e.sha256.clone()), &mut std::io::empty())
        } else {
            zip.read(e, |r| s.file(&e.item, e.item.link.is_none().then(|| e.sha256.clone()), r))
        };
        if sent.is_err() {
            break;
        }
    }
    let sent = sent.and_then(|_| s.end(None));
    match end(c) {
        Ok(()) => sent,
        Err(e) => Err(e),
    }
}

/// One word and its answer.
pub fn ask<T: serde::de::DeserializeOwned>(cfg: &Config, word: &str, with: Option<&SwapAsk>) -> Res<T> {
    ask_with(cfg, word, with)
}
pub fn ask_with<T: serde::de::DeserializeOwned>(cfg: &Config, word: &str, with: Option<&(impl Serialize + ?Sized)>) -> Res<T> {
    let mut c = start(cfg, word)?;
    if let Some(mut i) = c.stdin.take() {
        if let Some(w) = with {
            i.write_all(serde_json::to_string(w).map_err(say("server 2"))?.as_bytes()).map_err(say("server 2"))?;
        }
    }
    let mut t = String::new();
    c.stdout.take().ok_or("server 2: no answer")?.take(1 << 22).read_to_string(&mut t).map_err(say("server 2"))?;
    end(c)?;
    serde_json::from_str(t.trim()).map_err(|_| "Server 2 gave no clear answer.".into())
}
