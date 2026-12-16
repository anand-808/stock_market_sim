//! Port of tests/test_background.py and tests/test_session_backfill.py: server-side auto step without a page,
//! the away log, and the session carried over a restart (and over a new build).

mod common;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use app::desk_impl::server_session_attrs;
use app::helpers::autorun_interval;
use app::session::SessionView;
use app::state::DeskOptions;
use common::*;
use feeds::session_store::{backfill, restore_session, save_session, SessionState};
use serde_json::{json, Value};
use server::{handle_request, session_works, BackgroundRunner, Desk};

fn mono_options(mono: Arc<AtomicU64>) -> DeskOptions {
    DeskOptions {
        skip_broker_restore: true,
        mono: Some(Arc::new(move || f64::from_bits(mono.load(Ordering::SeqCst)))),
        ..Default::default()
    }
}

fn state_of(d: &app::state::DeskState, attr: &str) -> Value {
    SessionView(d).session_values(&[attr]).unwrap().remove(attr).unwrap()
}

#[test]
fn autorun_needs_the_server_runner() {
    let dir = TmpDir::new("bg-runner");
    let d = desk(&dir, 7);
    let (status, err) = refused(&d, "POST", "/data/autorun", Some(&json!({"on": true})));
    assert!(status == 400 && err.contains("server"), "{err}");
    let st = get(&d, "/data/autorun");
    assert_eq!(st["available"], false);
}

#[test]
fn background_steps_log_trades_and_survive_a_restart() {
    let dir = TmpDir::new("bg-steps");
    let mono = Arc::new(AtomicU64::new(1000f64.to_bits()));
    let d = desk_with(&dir, 7, mono_options(mono.clone()));
    let session = dir.join("desk.session.pickle");
    // beats driven by hand
    let runner = BackgroundRunner::new(d.clone(), Some(session.clone()), Duration::from_secs(3600));
    runner.start();
    assert_eq!(post(&d, "/data/autorun", &json!({"on": true, "pace": "fast"}))["on"], true);
    assert_eq!(call(&d, "POST", "/data/autorun", Some(&json!({"pace": "hourly"}))).0, 400);
    post_view(&d, json!({"source": {"mode": "synthetic", "action": "none"}, "simulator": {"action": "place", "key": "short_strangle"}}));
    let start_clock = d.market_clock();
    let t0 = 1000.0; // the monotonic clock when auto step was switched on
    let gap = autorun_interval("fast").unwrap();
    assert_eq!(d.background_tick_at(Some(t0 + gap / 2.0)).unwrap(), 0); // not due yet
    // a millisecond over each gap: exactly gap apart can round to a hair under it on a large clock
    let steps: i64 = (0..150).map(|i| d.background_tick_at(Some(t0 + (gap + 0.001) * (i + 1) as f64)).unwrap()).sum();
    assert!(steps == 150 && d.market_clock() > start_clock);
    runner.stop(); // saves the session

    let payload = get(&d, "/data/autorun?since=0");
    assert!(eqn(&payload["steps"], 150.0));
    let kinds: Vec<&str> = payload["events"].as_array().unwrap().iter().map(|e| s(&e["kind"])).collect();
    assert!(kinds[0] == "autorun" && kinds.contains(&"trade"), "{kinds:?}"); // the paper trade's exit happened in the background
    assert!(eqn(&payload["events_total"], kinds.len() as f64));
    let seq = payload["seq"].as_i64().unwrap();
    assert_eq!(get(&d, &format!("/data/autorun?since={seq}"))["events"], json!([]));

    let again = desk(&dir, 7);
    assert!(again.restore_session(&session, &|_| Ok(())));
    assert_eq!(again.market_clock(), d.market_clock());
    assert_eq!(state_of(&again, "autorun")["on"], true);
    assert_eq!(state_of(&again, "autorun_steps"), json!(150));
    assert_eq!(state_of(&again, "away_seq"), json!(seq));
    // and everything else the session holds (the closed paper trade and its journal among it)
    let attrs = server_session_attrs();
    assert_eq!(SessionView(&again).session_values(&attrs).unwrap(), SessionView(&d).session_values(&attrs).unwrap());
    d.close();
    again.close();
}

/// A short call in SimLab through the route (Python calls simlab.seed and execute_basket directly).
fn short_call(d: &app::state::DeskState) {
    let frame = d.market_frame();
    let e = frame.expiries()[0];
    let strike = (frame.spot / 50.0).round() * 50.0;
    let out = post(d, "/data/simlab", &json!({"action": "execute", "title": "Short call", "source_mode": "synthetic",
        "legs": [{"kind": "U", "side": "sell", "strike": strike, "expiry": dcore::clock::date_iso(e), "units": 1}]}));
    assert!(out.get("error").is_none(), "{out}");
}

#[test]
fn a_session_from_older_code_is_carried_over() {
    // A deploy changes the code fingerprint: the simulation (SimLab positions, paper trades) must survive it.
    let dir = TmpDir::new("bg-older");
    let session = dir.join("desk.session.pickle");
    let old = desk(&dir, 7);
    short_call(&old);
    assert!(old.save_session(&session));
    old.close();
    // as if these fields came with newer code
    let mut doc: Value = serde_json::from_slice(&std::fs::read(&session).unwrap()).unwrap();
    doc["attrs"]["simlab"]["positions"][0].as_object_mut().unwrap().shift_remove("auto_exit_armed");
    doc["attrs"]["simlab"].as_object_mut().unwrap().shift_remove("auto_exit_on_levels");
    std::fs::write(&session, serde_json::to_vec(&doc).unwrap()).unwrap();

    let new = desk(&dir, 7);
    let check = |s: &mut SessionView| session_works(s.0).map_err(|e| e.to_string());
    // extra_files changes the fingerprint, like a deploy of new code
    let this_file = std::path::PathBuf::from(file!());
    let extra = [std::env::current_dir().unwrap().join("../..").join(&this_file)];
    assert!(restore_session(&mut SessionView(&new), &session, &server_session_attrs(), &extra, Some(&check)));
    let lab = state_of(&new, "simlab");
    let titles: Vec<&str> = lab["positions"].as_array().unwrap().iter().map(|p| s(&p["title"])).collect();
    assert_eq!(titles, ["Short call"]);
    assert!(lab["positions"][0]["auto_exit_armed"] == true && lab["auto_exit_on_levels"] == true);
    let state = get(&new, "/data/simlab");
    assert_eq!(state["positions"].as_array().unwrap().len(), 1);
    assert!(session.exists());
    let set_aside = std::fs::read_dir(dir.path()).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().contains(".set-aside-")).count();
    assert_eq!(set_aside, 0);
    new.close();
}

#[test]
fn a_session_that_fails_the_check_leaves_a_fresh_desk() {
    let dir = TmpDir::new("bg-check");
    let session = dir.join("desk.session.pickle");
    let old = desk(&dir, 7);
    short_call(&old);
    post(&old, "/data/simlab", &json!({"action": "set_market", "spot": 12345.0}));
    assert_eq!(state_of(&old, "simlab")["sim_spot"], 12345.0);
    assert!(old.save_session(&session));
    old.close();
    let new = desk(&dir, 7);
    let fresh_lab = state_of(&new, "simlab");
    let broken = |_: &mut SessionView| -> Result<(), String> { Err("RuntimeError: no".into()) };
    assert!(!restore_session(&mut SessionView(&new), &session, &server_session_attrs(), &[], Some(&broken)));
    assert_eq!(state_of(&new, "simlab"), fresh_lab);
    assert_ne!(state_of(&new, "simlab")["sim_spot"], 12345.0);
    let set_aside = std::fs::read_dir(dir.path())
        .unwrap()
        .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with("desk.session.pickle.set-aside-"))
        .count();
    assert_eq!(set_aside, 1);
    new.close();
}

#[test]
fn frozen_settings_from_an_older_session_get_the_new_field() {
    // test_session_backfill.py: a saved Settings without a newer field takes the default
    let dir = TmpDir::new("bg-backfill");
    let d = desk(&dir, 7);
    let fresh = state_of(&d, "simlab");
    let mut old = fresh.clone();
    old["cfg"].as_object_mut().unwrap().shift_remove("record_interval_minutes");
    backfill(&mut old, Some(&fresh));
    assert_eq!(old["cfg"]["record_interval_minutes"], json!(dcore::Settings::default().record_interval_minutes));
    let _: sim::simlab::SimulationSession = store::persist::from_value(&old).expect("reads back");
    d.close();
}

#[test]
fn a_saved_session_holds_the_whole_desk_and_a_restart_changes_nothing() {
    // The Rust side of Python's pickle: every attribute of SERVER_SESSION_ATTRS is written, and a new desk that
    // restores it answers every page exactly as the old one, and goes on exactly as the old one would.
    let dir = TmpDir::new("bg-whole");
    let clock = TestClock::new(at(2026, 12, 14, 10, 0));
    let session = dir.join("desk.session.pickle");
    let mk = || desk_with(&dir, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    let a = mk();
    post_view(&a, json!({"exit_manager": {"on": true}}));
    post_view(&a, json!({"simulator": {"action": "place", "key": "iron_condor"}}));
    post_view(&a, json!({"simulator": {"action": "place", "key": "long_call", "holding": "btst"}}));
    post_view(&a, json!({"news": {"headline": "Shares plunge as oil shock hits, panic selloff"}}));
    post_view(&a, json!({"generator": {"show": true, "sizing": "fixed_fraction", "max_open": 3}}));
    post_view(&a, step());
    post_view(&a, step());
    post_view(&a, json!({"simulator": {"action": "apply_overnight"}}));
    short_call(&a);
    post(&a, "/data/simlab", &json!({"action": "set_levels", "trade_id": "S0001", "sl_gd": -3000.0, "target_gd": 1500.0, "trailing_sl": true}));
    let frame = a.market_frame();
    let e = dcore::clock::date_iso(frame.expiries()[0]);
    let strike = (frame.spot / 50.0).round() * 50.0;
    post(&a, "/data/simlab", &json!({"action": "place_gtt", "title": "GTT", "trigger_type": "spot_above", "trigger_value": frame.spot + 300.0,
        "legs": [{"kind": "L", "side": "inverse", "strike": strike - 100.0, "expiry": e, "units": 1}]}));
    post(&a, "/data/simlab", &json!({"action": "set_market", "spot": frame.spot - 60.0}));
    let attrs = server_session_attrs();
    let saved = SessionView(&a).session_values(&attrs).unwrap();
    for name in ["sim", "simlab", "generator", "news", "overnight"] {
        assert!(saved.contains_key(name), "{name} is saved");
    }
    assert_eq!(saved["simlab"]["gtts"].as_array().unwrap().len(), 1);
    assert!(!saved["sim"]["positions"].as_object().unwrap().is_empty());
    assert!(!saved["news"]["items"].as_array().unwrap().is_empty());
    assert!(save_session(&SessionView(&a), &session, &attrs, &[]));
    // the restarted desk opens a copy of the database: both desks go on writing, as the one desk would have
    let dir_b = TmpDir::new("bg-whole-b");
    for entry in std::fs::read_dir(dir.path()).unwrap() {
        let entry = entry.unwrap();
        if entry.path().is_dir() {
            continue; // the folder the desks share (day rules) is not part of the database
        }
        std::fs::copy(entry.path(), dir_b.join(&entry.file_name().to_string_lossy())).unwrap();
    }
    let b = desk_with(&dir_b, 7, DeskOptions { skip_broker_restore: true, ..clock.options() });
    assert!(b.restore_session(&session, &|d| session_works(d).map_err(|e| e.to_string())));
    assert_eq!(SessionView(&b).session_values(&attrs).unwrap(), saved);
    // the same pages, then the same next steps
    let pages: Vec<(&str, &str, Value)> = vec![
        ("GET", "/data/simlab", Value::Null),
        ("GET", "/data/trades", Value::Null),
        ("POST", "/data/view", json!({"generator": {"show": true}})),
        ("POST", "/data/view", step()),
        ("POST", "/data/simlab", json!({"action": "set_market", "spot": frame.spot + 400.0})),
        ("POST", "/data/view", json!({"simulator": {"action": "generator_place"}})),
        ("POST", "/data/view", step()),
        ("POST", "/data/simlab", json!({"action": "undo_all_exits"})),
        ("POST", "/data/view", json!({"simulator": {"action": "exit_all"}})),
    ];
    for (method, path, body) in pages {
        let raw = if body.is_null() { vec![] } else { serde_json::to_vec(&body).unwrap() };
        let ra = handle_request(&*a, method, path, &raw, false);
        let rb = handle_request(&*b, method, path, &raw, false);
        assert_eq!(ra.0, rb.0, "{method} {path} {body} {:?}", rb.1.json());
        let (va, vb) = (ra.1.json().cloned().unwrap(), rb.1.json().cloned().unwrap());
        assert_eq!(serde_json::to_string(&va).unwrap(), serde_json::to_string(&vb).unwrap(), "{method} {path} {body}");
    }
    assert_eq!(SessionView(&b).session_values(&attrs).unwrap(), SessionView(&a).session_values(&attrs).unwrap());
    a.close();
    b.close();
}
