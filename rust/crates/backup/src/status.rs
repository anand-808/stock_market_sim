//! What the page shows. Root writes it after every step; the desk's user can only read it.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::drive::Copy;
use crate::{say, Config, Res};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    pub updated: i64,
    pub keep: usize,
    pub drive: bool,
    pub telegram: bool,
    pub key_saved: bool,
    /// room left in Drive, in bytes
    pub room: Option<u64>,
    pub last: Option<Last>,
    pub copies: Vec<Copy>,
    /// old recordings, in Drive once: how many zips, and their size
    pub recordings: Option<(usize, u64)>,
    /// the code to type on Google's page
    pub connect: Option<Connect>,
    pub job: Option<Job>,
    pub check: Option<Check>,
    pub undo: Option<Undo>,
    /// the last thing that went wrong or right, until the next request
    pub said: Option<Said>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Last {
    pub made: i64,
    pub size: u64,
    pub drive: bool,
    pub telegram: bool,
    /// read back from beginning to end after it was made
    pub checked: bool,
    pub problem: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Connect {
    pub code: String,
    pub url: String,
    pub until: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    /// "backup", "check", "import", "undo"
    pub kind: String,
    pub started: i64,
    /// the copy it is about
    pub made: i64,
    pub steps: Vec<Step>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Step {
    pub text: String,
    /// "wait", "now", "ok", "bad"
    pub state: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Check {
    pub id: String,
    pub name: String,
    pub made: i64,
    pub size: u64,
    pub ok: bool,
    pub problem: Option<String>,
    pub small: bool,
    /// why it can't go in right now, though nothing is wrong with it
    pub blocked: Option<String>,
    pub open_now: i64,
    pub open_then: i64,
    pub program_same: bool,
    pub sha256: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Undo {
    pub imported: i64,
    pub made: i64,
    pub until: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Said {
    pub at: i64,
    pub good: bool,
    pub text: String,
}

fn file(cfg: &Config) -> PathBuf {
    cfg.public.join("status.json")
}

pub fn read(cfg: &Config) -> Status {
    let mut s: Status = std::fs::read_to_string(file(cfg)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    s.keep = crate::KEEP;
    s
}

pub fn write(cfg: &Config, s: &mut Status) -> Res<()> {
    s.updated = crate::now();
    let p = file(cfg);
    let tmp = p.with_extension("new");
    std::fs::create_dir_all(&cfg.public).map_err(say(cfg.public.display()))?;
    dcore::private_files::write_private(&tmp, &serde_json::to_string(s).map_err(say("the status"))?).map_err(say(tmp.display()))?;
    crate::system::Owners::read().set(&tmp, &format!("root:{}", cfg.user), Some(0o640)).or_else(|e| if unsafe { libc::geteuid() } == 0 { Err(e) } else { Ok(()) })?;
    std::fs::rename(&tmp, &p).map_err(say(p.display()))
}

impl Status {
    pub fn say(&mut self, good: bool, text: impl Into<String>) {
        self.said = Some(Said { at: crate::now(), good, text: text.into() });
    }
    pub fn begin(&mut self, kind: &str, made: i64, steps: &[&str]) {
        self.said = None;
        self.job = Some(Job { kind: kind.into(), started: crate::now(), made, steps: steps.iter().map(|t| Step { text: t.to_string(), state: "wait".into() }).collect() });
    }
    /// Step `i` is on; those before it are done.
    pub fn at(&mut self, i: usize) {
        if let Some(j) = &mut self.job {
            for (k, s) in j.steps.iter_mut().enumerate() {
                s.state = if k < i { "ok" } else if k == i { "now" } else { "wait" }.into();
            }
        }
    }
}
