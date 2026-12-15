//! tests/test_session_backfill.py, the session parts of tests/test_background.py and tests/test_desk_merge.py,
//! with a small desk standing in for DeskState (the desk crate owns the real one).
mod common;

use common::*;
use dcore::clock::{dt_iso, parse_dt, Dt};
use feeds::desk_merge::{self, MergeDesk};
use feeds::session_store::{self, SessionState};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use store::telemetry::TelemetryStore;

/// A desk: a clock, a SimLab with positions, and the paper-trading simulator over a trade store.
struct Desk {
    clock: String,
    simlab: Value,
    positions: Map<String, Value>,
    actions: Vec<Value>,
    store: Option<TelemetryStore>,
    db_path: String,
    session_path: Option<PathBuf>,
    dirty: bool,
}

const ATTRS: [&str; 3] = ["clock", "simlab", "sim"];

impl Desk {
    fn new(db: &Path) -> Desk {
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        Desk {
            clock: "2026-12-04T09:15:00+05:30".into(),
            simlab: json!({"sim_spot": 24000.0, "auto_exit_on_levels": true, "positions": []}),
            positions: Map::new(),
            actions: vec![],
            store: Some(TelemetryStore::open(Some(db.to_str().unwrap()), &cfg()).unwrap()),
            db_path: db.to_string_lossy().into_owned(),
            session_path: None,
            dirty: false,
        }
    }

    /// The simulator's "place" (a short strangle opened now as R0001, R0002, ...).
    fn place(&mut self, at: Dt) -> String {
        let id = format!("R{:04}", self.positions.len() + 1);
        self.store
            .as_ref()
            .unwrap()
            .open_sim_trade(&id, "short_strangle", &json!([{"kind": "U"}, {"kind": "L"}]), 150.0, 300.0, 75.0, &json!("calm"), Some(&at))
            .unwrap();
        self.positions.insert(id.clone(), json!({"trade_id": id, "opened_at": dt_iso(&at), "status": "open", "title": "Short strangle"}));
        self.actions.push(json!({"ts": dt_iso(&at), "trade_id": id, "action": "open"}));
        id
    }
}

impl SessionState for Desk {
    fn session_values(&self, attrs: &[&str]) -> Result<Map<String, Value>, String> {
        let mut m = Map::new();
        for a in attrs {
            match *a {
                "clock" => m.insert("clock".into(), json!(self.clock)),
                "simlab" => m.insert("simlab".into(), self.simlab.clone()),
                "sim" => m.insert("sim".into(), json!({"positions": self.positions, "actions": self.actions})),
                _ => None,
            };
        }
        Ok(m)
    }

    fn apply_session_values(&mut self, values: Map<String, Value>) -> Result<(), String> {
        for (k, v) in values {
            match k.as_str() {
                "clock" => self.clock = v.as_str().ok_or("clock is not text")?.to_string(),
                "simlab" => self.simlab = v,
                "sim" => {
                    self.positions = v["positions"].as_object().cloned().ok_or("no positions")?;
                    self.actions = v["actions"].as_array().cloned().ok_or("no actions")?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// SimLab positions sit in a list: each takes the fields of a fresh position (Python: the dataclass defaults).
    fn backfill_value(&self, name: &str, saved: &mut Value, fresh: Option<&Value>) {
        session_store::backfill(saved, fresh);
        if name == "simlab" {
            let template = json!({"auto_exit_armed": true});
            if let Some(list) = saved.get_mut("positions").and_then(Value::as_array_mut) {
                for p in list {
                    session_store::backfill(p, Some(&template));
                }
            }
        }
    }
}

impl MergeDesk for Desk {
    fn has_sim(&self) -> bool {
        true
    }
    fn sim_json(&self) -> Option<Value> {
        Some(json!({"positions": self.positions, "actions": self.actions}))
    }
    fn sim_store(&self) -> Option<&TelemetryStore> {
        self.store.as_ref()
    }
    fn session_path(&self) -> Option<PathBuf> {
        self.session_path.clone()
    }
    fn db_path(&self) -> String {
        self.db_path.clone()
    }
    fn position_counts(&self) -> (usize, usize) {
        (self.positions.len(), self.positions.values().filter(|p| p["status"] == "open").count())
    }
    fn position_opened_at(&self, id: &str) -> Option<Dt> {
        self.positions.get(id).and_then(|p| p["opened_at"].as_str()).and_then(|t| parse_dt(t, &cfg()))
    }
    fn add_position(&mut self, id: &str, position: Value) -> Result<(), String> {
        self.positions.insert(id.into(), position);
        Ok(())
    }
    fn finish_import(&mut self, new_actions: Vec<Value>) {
        self.actions.extend(new_actions);
        desk_merge::sort_actions(&mut self.actions);
        self.dirty = true;
    }
}

fn set_aside_files(folder: &Path, name: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(folder)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(&format!("{name}.set-aside-")))
        .collect();
    v.sort();
    v
}

fn this_file() -> Vec<PathBuf> {
    vec![PathBuf::from(file!()).canonicalize().unwrap_or_else(|_| Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/test_sessions.rs"))]
}

// ---- tests/test_session_backfill.py ----------------------------------------------------------------------------------

#[test]
fn frozen_settings_from_an_older_session_get_the_new_field() {
    let fresh = json!({"cfg": {"timezone": "Asia/Kolkata", "record_interval_minutes": 5, "carry_rate": 0.065}});
    let mut old = json!({"cfg": {"timezone": "Asia/Kolkata", "carry_rate": 0.07}});
    session_store::backfill(&mut old, Some(&fresh));
    assert_eq!(old["cfg"]["record_interval_minutes"], 5);
    assert_eq!(old["cfg"]["carry_rate"], 0.07); // what the session had stays
}

// ---- tests/test_background.py (the restore half) -----------------------------------------------------------------

#[test]
fn a_session_survives_a_restart() {
    let tmp = TempDir::new("restart");
    let session = tmp.path().join("desk.session.pickle");
    let mut old = Desk::new(&tmp.path().join("desk.db"));
    old.clock = "2026-12-04T11:45:00+05:30".into();
    old.place(at(d(2026, 12, 4), 9, 20, 0));
    assert!(session_store::save_session(&old, &session, &ATTRS, &[]));
    assert!(session.exists() && !tmp.path().join("desk.session.tmp").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&session).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let mut again = Desk::new(&tmp.path().join("desk.db"));
    assert!(session_store::restore_session(&mut again, &session, &ATTRS, &[], None));
    assert_eq!(again.clock, old.clock);
    assert_eq!(again.positions, old.positions);
    assert_eq!(again.actions, old.actions);
    assert!(session_store::restore_session(&mut again, &session, &ATTRS, &[], None)); // the file stays usable
    assert!(!session_store::restore_session(&mut again, &tmp.path().join("none.pickle"), &ATTRS, &[], None));
}

#[test]
fn a_session_from_older_code_is_carried_over() {
    let tmp = TempDir::new("older");
    let session = tmp.path().join("desk.session.pickle");
    let mut old = Desk::new(&tmp.path().join("desk.db"));
    // as if `auto_exit_armed` and `auto_exit_on_levels` came with newer code
    old.simlab = json!({"sim_spot": 24100.0, "positions": [{"title": "Short call"}]});
    assert!(session_store::save_session(&old, &session, &ATTRS, &[]));

    let mut new = Desk::new(&tmp.path().join("desk.db"));
    let check = |d: &mut Desk| -> Result<(), String> {
        if d.simlab["positions"][0]["auto_exit_armed"] == true {
            Ok(())
        } else {
            Err("position without auto_exit_armed".into())
        }
    };
    // extra_files changes the fingerprint, like a deploy of new code
    assert!(session_store::restore_session(&mut new, &session, &ATTRS, &this_file(), Some(&check)));
    assert_eq!(new.simlab["positions"][0]["title"], "Short call");
    assert_eq!(new.simlab["positions"][0]["auto_exit_armed"], true);
    assert_eq!(new.simlab["auto_exit_on_levels"], true);
    assert_eq!(new.simlab["sim_spot"], 24100.0);
    assert!(session.exists() && set_aside_files(tmp.path(), "desk.session.pickle").is_empty());
}

#[test]
fn a_session_that_fails_the_check_leaves_a_fresh_desk() {
    let tmp = TempDir::new("fails");
    let session = tmp.path().join("desk.session.pickle");
    let mut old = Desk::new(&tmp.path().join("desk.db"));
    old.simlab["sim_spot"] = json!(12345.0);
    assert!(session_store::save_session(&old, &session, &ATTRS, &[]));
    let mut new = Desk::new(&tmp.path().join("desk.db"));
    let fresh_lab = new.simlab.clone();
    let broken = |_: &mut Desk| -> Result<(), String> { Err("no".into()) };
    assert!(!session_store::restore_session(&mut new, &session, &ATTRS, &[], Some(&broken)));
    assert_eq!(new.simlab, fresh_lab);
    assert_eq!(set_aside_files(tmp.path(), "desk.session.pickle").len(), 1);
    assert!(!session.exists());
}

#[test]
fn a_python_pickle_is_set_aside_and_only_the_newest_twenty_are_kept() {
    let tmp = TempDir::new("pickle");
    let session = tmp.path().join("desk.session.pickle");
    for i in 0..22 {
        std::fs::write(tmp.path().join(format!("desk.session.pickle.set-aside-20261101-0000{i:02}")), b"old").unwrap();
    }
    std::fs::write(&session, b"\x80\x04\x95pickled").unwrap();
    let mut desk = Desk::new(&tmp.path().join("desk.db"));
    let before = desk.session_values(&ATTRS).unwrap();
    assert!(!session_store::restore_session(&mut desk, &session, &ATTRS, &[], None));
    assert_eq!(desk.session_values(&ATTRS).unwrap(), before);
    let kept = set_aside_files(tmp.path(), "desk.session.pickle");
    assert_eq!(kept.len(), session_store::KEEP_SET_ASIDE);
    assert!(!kept.iter().any(|p| p.ends_with("desk.session.pickle.set-aside-20261101-000000")));
    assert_eq!(std::fs::read(kept.last().unwrap()).unwrap(), b"\x80\x04\x95pickled"); // the newest is the pickle
    assert_eq!(session_store::code_fingerprint(&[]).len(), 16);
    assert_ne!(session_store::code_fingerprint(&[]), session_store::code_fingerprint(&this_file()));
}

// ---- tests/test_desk_merge.py ----------------------------------------------------------------------------------

#[test]
fn phone_trades_move_to_the_laptop_once() {
    let tmp = TempDir::new("phone-laptop");
    let mut phone = Desk::new(&tmp.path().join("phone/desk.db"));
    let mut laptop = Desk::new(&tmp.path().join("laptop/desk.db"));
    assert_eq!(phone.place(at(d(2026, 12, 4), 9, 20, 0)), "R0001");
    assert_eq!(laptop.place(at(d(2026, 12, 4), 9, 25, 0)), "R0001"); // the clash the prefix avoids

    let bundle = desk_merge::export_bundle(&phone, "phone").unwrap();
    let bundle = desk_merge::bundle_from_json(&serde_json::to_string(&bundle).unwrap()).unwrap();
    assert_eq!(bundle["summary"]["open"], 1);
    let report = desk_merge::import_bundle(&mut laptop, &bundle, "P-").unwrap();
    assert_eq!((report["trades_added"].clone(), report["positions_added"].clone(), report["open_added"].clone()), (json!(1), json!(1), json!(1)));
    let ids: Vec<&String> = laptop.positions.keys().collect();
    assert_eq!(ids, vec!["R0001", "P-R0001"]);
    assert!(laptop.store.as_ref().unwrap().has_sim_trade("P-R0001").unwrap());
    assert!(laptop.actions.iter().any(|a| a["trade_id"] == "P-R0001"));
    assert!(laptop.dirty);

    let again = desk_merge::import_bundle(&mut laptop, &bundle, "").unwrap();
    assert_eq!((again["trades_added"].clone(), again["positions_added"].clone()), (json!(0), json!(0)));
    assert_eq!((again["trades_skipped"].clone(), again["positions_skipped"].clone()), (json!(1), json!(1)));
    let journal: i64 = laptop
        .store
        .as_ref()
        .unwrap()
        .conn()
        .query_row("SELECT COUNT(*) FROM sim_trades WHERE trade_id IN ('R0001', 'P-R0001')", [], |r| r.get(0))
        .unwrap();
    assert_eq!(journal, 2);
}

#[test]
fn a_session_that_cannot_be_used_is_kept_and_exported() {
    let tmp = TempDir::new("kept");
    let folder = tmp.path().join("phone");
    let mut phone = Desk::new(&folder.join("desk.db"));
    phone.place(at(d(2026, 12, 4), 9, 20, 0));
    let session = folder.join("session.pickle");
    assert!(session_store::save_session(&phone, &session, &ATTRS, &[]));
    let broken = |_: &mut Desk| -> Result<(), String> { Err("does not fit this version".into()) };
    // the app was updated and the old session does not work with it
    assert!(!session_store::restore_session(&mut phone, &session, &ATTRS, &this_file(), Some(&broken)));
    assert_eq!(set_aside_files(&folder, "session.pickle").len(), 1);
    assert!(!session.exists());

    phone.positions.clear(); // the updated app started fresh
    phone.session_path = Some(session);
    let bundle = desk_merge::export_bundle(&phone, "phone").unwrap();
    assert!(bundle["sims"].as_array().unwrap().iter().any(|s| s["name"].as_str().unwrap().starts_with("session.pickle.set-aside-")));

    let mut laptop = Desk::new(&tmp.path().join("laptop/desk.db"));
    let report = desk_merge::import_bundle(&mut laptop, &bundle, "P-").unwrap();
    assert_eq!(report["positions_added"], 1);
    assert!(laptop.positions.contains_key("P-R0001"));
    assert_eq!(report["unreadable"], json!([]));
}

#[test]
fn rejects_other_files() {
    let tmp = TempDir::new("reject");
    let mut laptop = Desk::new(&tmp.path().join("desk.db"));
    let err = desk_merge::import_bundle(&mut laptop, &json!({"format": "something-else"}), "").unwrap_err();
    assert!(err.contains("not a desk export"), "{err}");
    assert!(desk_merge::bundle_from_json("{not json").unwrap_err().contains("not a desk export"));
    laptop.store = None;
    let ok_format = json!({"format": desk_merge::FORMAT, "version": 1});
    assert_eq!(desk_merge::import_bundle(&mut laptop, &ok_format, "").unwrap_err(), "this desk has no trade store to import into");
}
