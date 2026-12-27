//! Old recordings, stored in Google Drive once. A day's recorded prices never change after that day, and they are most of
//! what the desk weighs; five copies of them would fill his Drive. So each night the recordings Drive doesn't have yet go
//! into a zip of their own, a box, and the night's zip only says which box holds what, by each file's SHA-256.
//!
//! A box is deleted when none of the copies in Drive needs it. What is in which box is written down in the work folder; if
//! that note is lost, or somebody deletes a box, the recordings simply go up again the next night.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::drive::Copy;
use crate::pack::{Entry, Manifest};
use crate::{say, Config, Res};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Boxed {
    pub id: String,
    pub sha256: String,
    pub size: u64,
    pub made: i64,
    /// the SHA-256 of each file in it
    pub files: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Index {
    /// by name
    pub boxes: BTreeMap<String, Boxed>,
    /// each copy in Drive (its id) and the boxes it needs
    pub needs: BTreeMap<String, BTreeSet<String>>,
}

fn at(cfg: &Config) -> PathBuf {
    cfg.work.join("recordings.json")
}

impl Index {
    pub fn load(cfg: &Config) -> Index {
        std::fs::read_to_string(at(cfg)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }
    pub fn save(&self, cfg: &Config) -> Res<()> {
        crate::write_private(&at(cfg), &serde_json::to_string(self).map_err(say("the list of recordings"))?)
    }
    /// Forgets boxes that are not in Drive any more, or not as they were.
    pub fn compare(&mut self, there: &[Copy]) {
        self.boxes.retain(|_, b| there.iter().any(|c| c.id == b.id && c.size == b.size && (c.sha256.is_empty() || c.sha256.eq_ignore_ascii_case(&b.sha256))));
    }
    pub fn holds(&self, sha256: &str) -> Option<&String> {
        self.boxes.iter().find(|(_, b)| b.files.contains(sha256)).map(|(n, _)| n)
    }
    /// Boxes in Drive that no copy there needs. None unless every copy's needs are known.
    pub fn unneeded(&mut self, copies: &[Copy], boxes: &[Copy]) -> Vec<Copy> {
        self.needs.retain(|id, _| copies.iter().any(|c| c.id == *id));
        if copies.is_empty() || !copies.iter().all(|c| self.needs.contains_key(&c.id)) {
            return vec![];
        }
        let used: BTreeSet<&String> = self.needs.values().flatten().collect();
        boxes.iter().filter(|c| !used.contains(&c.name)).cloned().collect()
    }
}

/// The boxes a zip's files are in.
pub fn needed(list: &Manifest) -> BTreeSet<String> {
    list.files.iter().filter_map(|e| e.kept.clone()).collect()
}

pub fn kept(list: &Manifest, server: u8) -> impl Iterator<Item = &Entry> {
    list.files.iter().filter(move |e| e.server == server && e.kept.is_some())
}

/// Which of these files (path, SHA-256) this server doesn't have in their place.
pub fn missing(cfg: &Config, want: &[(String, String)]) -> Vec<String> {
    want.iter().filter(|(p, s)| !crate::plan::recording(p) || !crate::sha256_file(&cfg.root.join(p)).is_ok_and(|(_, x)| x == *s)).map(|(_, s)| s.clone()).collect()
}
