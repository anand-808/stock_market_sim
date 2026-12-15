//! Port of tests/test_desk_merge.py: trades from one desk (the phone) carried to another (the laptop), with the
//! saved session files that go with them.

mod common;

use std::collections::BTreeSet;

use app::merge::MergeView;
use app::session::SessionView;
use app::state::DeskState;
use common::*;
use feeds::desk_merge::{bundle_from_json, export_bundle, import_bundle};
use feeds::session_store::{restore_session, save_session, SESSION_ATTRS};
use serde_json::json;
use server::Desk;

fn place(d: &DeskState) -> Vec<String> {
    let (status, payload) = call(d, "POST", "/data/view", Some(&json!({"source": {"mode": "synthetic", "action": "none"}, "simulator": {"action": "place", "key": "short_strangle"}})));
    assert_eq!(status, 200, "{payload}");
    d.with_inner(|g| g.sim.positions.keys().cloned().collect())
}

fn ids(d: &DeskState) -> BTreeSet<String> {
    d.with_inner(|g| g.sim.positions.keys().cloned().collect())
}

#[test]
fn phone_trades_move_to_the_laptop_once() {
    let (pdir, ldir) = (TmpDir::new("merge-phone"), TmpDir::new("merge-laptop"));
    let phone = desk(&pdir, 7);
    let laptop = desk(&ldir, 7);
    let phone_ids = place(&phone);
    let laptop_ids = place(&laptop);
    assert!(phone_ids == laptop_ids && phone_ids == ["R0001"]); // the clash the prefix avoids

    let exported = get(&phone, "/data/export?source=phone");
    let bundle = bundle_from_json(&serde_json::to_string(&exported).unwrap()).unwrap();
    assert_eq!(bundle["summary"]["open"], 1);
    let (status, report) = call(&laptop, "POST", "/data/import", Some(&json!({"bundle": bundle})));
    assert_eq!(status, 200, "{report}");
    assert!(report["trades_added"] == 1 && report["positions_added"] == 1 && report["open_added"] == 1, "{report}");
    assert_eq!(ids(&laptop), ["R0001", "P-R0001"].iter().map(|s| s.to_string()).collect());
    laptop.with_inner(|g| {
        assert!(g.sim.store.as_ref().unwrap().has_sim_trade("P-R0001").unwrap());
        assert!(g.sim.actions.iter().any(|a| a["trade_id"] == "P-R0001"));
    });

    let again = import_bundle(&mut MergeView(&laptop), &bundle, "P-").unwrap();
    assert!(again["trades_added"] == 0 && again["positions_added"] == 0);
    assert!(again["trades_skipped"] == 1 && again["positions_skipped"] == 1);

    let history = get(&laptop, "/data/trades");
    let traded: BTreeSet<String> = history["trades"].as_array().unwrap().iter().map(|t| s(&t["trade_id"]).to_string()).collect();
    assert!(traded == ["R0001", "P-R0001"].iter().map(|s| s.to_string()).collect() && history["open"] == 2);

    post_view(&laptop, json!({"source": {"mode": "synthetic", "action": "step"}}));
    assert!(laptop.with_inner(|g| g.sim.positions["P-R0001"].last_mark.is_some())); // marked here from now on
    phone.close();
    laptop.close();
}

#[test]
fn a_session_that_cannot_be_used_is_kept_and_exported() {
    let folder = TmpDir::new("merge-kept");
    let phone = desk(&folder, 7);
    place(&phone);
    let session = folder.join("session.pickle");
    assert!(save_session(&SessionView(&phone), &session, &SESSION_ATTRS, &[]));

    // The app was updated and the old session does not work with it.
    let broken = |_: &mut SessionView| -> Result<(), String> { Err("RuntimeError: does not fit this version".into()) };
    let extra = [std::path::PathBuf::from(file!())];
    assert!(!restore_session(&mut SessionView(&phone), &session, &SESSION_ATTRS, &extra, Some(&broken)));
    let kept: Vec<String> = std::fs::read_dir(folder.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("session.pickle.set-aside-"))
        .collect();
    assert!(kept.len() == 1 && !session.exists());

    phone.with_inner(|g| g.sim.positions.clear()); // the updated app started fresh
    phone.set_session_path(Some(session.clone()));
    let bundle = export_bundle(&MergeView(&phone), "phone").unwrap();
    assert!(bundle["sims"].as_array().unwrap().iter().any(|x| s(&x["name"]).starts_with("session.pickle.set-aside-")));
    phone.close();

    let ldir = TmpDir::new("merge-kept-laptop");
    let laptop = desk(&ldir, 7);
    let report = import_bundle(&mut MergeView(&laptop), &bundle, "P-").unwrap();
    assert!(report["positions_added"] == 1 && ids(&laptop).contains("P-R0001"), "{report}");
    laptop.close();
}

#[test]
fn rejects_other_files() {
    let dir = TmpDir::new("merge-reject");
    let laptop = desk(&dir, 7);
    let (status, payload) = call(&laptop, "POST", "/data/import", Some(&json!({"bundle": {"format": "something-else"}})));
    assert!(status == 400 && s(&payload["error"]).contains("not a desk export"), "{payload}");
    laptop.close();
}
