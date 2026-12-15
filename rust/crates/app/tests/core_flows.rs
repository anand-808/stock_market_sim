//! Core desk flows on an in-memory database with a frozen clock.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

use app::state::{DeskOptions, DeskState};
use chrono::{FixedOffset, TimeZone};
use dcore::clock::Dt;
use dcore::Settings;
use serde_json::{json, Value};
use server::Desk;

/// A desk whose clock reads 2026-12-14 10:00 IST plus `minutes` (moved by the test).
fn desk(minutes: Arc<AtomicI64>) -> Arc<DeskState> {
    let ist = FixedOffset::east_opt(5 * 3600 + 1800).unwrap();
    let base: Dt = ist.with_ymd_and_hms(2026, 12, 14, 10, 0, 0).unwrap();
    let m2 = minutes.clone();
    let o = DeskOptions {
        db_path: Some(":memory:".into()),
        seed: Some(7),
        clock: Some(Arc::new(move || base + chrono::Duration::minutes(m2.load(Ordering::SeqCst)))),
        mono: Some(Arc::new(|| 1000.0)),
        wall: Some(Arc::new(|| 1_797_225_600.0)),
        skip_broker_restore: true,
        ..Default::default()
    };
    DeskState::new(&Settings::default(), o).expect("desk")
}

fn body(action: &str) -> Value {
    json!({"settings": {}, "templates": {}, "custom": null, "after_days": 1, "risk_limits": {},
           "edge_window_days": 1, "carry_sessions": 1,
           "evaluate": {"key": "short_straddle", "holding": "intraday"},
           "picker": {"rank": false, "suggest": false}, "generator": {"show": false}, "chain_expiry": null,
           "source": {"mode": "synthetic", "action": action}})
}

#[test]
fn synthetic_view_advances_the_market_clock() {
    let d = desk(Arc::new(AtomicI64::new(0)));
    let first = d.view(&body("none")).expect("view");
    assert_eq!(first["mode"], "synthetic");
    let next = d.view(&body("step")).expect("step");
    assert_ne!(next.to_string(), first.to_string(), "a step moves the synthetic market");
    // the same request twice gives the same answer
    let a = serde_json::to_string(&d.view(&body("none")).unwrap()).unwrap();
    let b = serde_json::to_string(&d.view(&body("none")).unwrap()).unwrap();
    assert_eq!(a, b);
}

#[test]
fn reset_with_a_seed_is_repeatable() {
    let d1 = desk(Arc::new(AtomicI64::new(0)));
    let d2 = desk(Arc::new(AtomicI64::new(0)));
    let mut r = body("reset");
    r["source"]["seed"] = json!(11);
    r["source"]["market"] = json!({});
    let a = d1.view(&r).unwrap();
    let b = d2.view(&r).unwrap();
    assert_eq!(serde_json::to_string(&a).unwrap(), serde_json::to_string(&b).unwrap());
    assert_eq!(d1.seed(), 11);
}

#[test]
fn bad_requests_are_400s() {
    let d = desk(Arc::new(AtomicI64::new(0)));
    let err = d.autorun_action(&json!({"action": "no-such-thing"})).unwrap_err();
    assert!(matches!(err, server::DeskError::BadRequest(_)), "{err:?}");
}

#[test]
fn autorun_status_and_background_beat() {
    let minutes = Arc::new(AtomicI64::new(0));
    let d = desk(minutes.clone());
    let st = d.autorun_status(None).unwrap();
    assert!(st.get("on").is_some(), "{st}");
    minutes.store(5, Ordering::SeqCst);
    d.background_tick().expect("beat");
    d.simlab_state(None).expect("simlab");
    d.stream_snapshot().expect("snapshot");
}

#[test]
fn session_round_trip_restores_the_market() {
    let dir = std::env::temp_dir().join(format!("app-session-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("desk.session.json");
    let d = desk(Arc::new(AtomicI64::new(0)));
    d.view(&body("step")).unwrap();
    d.view(&body("step")).unwrap();
    let before = serde_json::to_string(&d.view(&body("none")).unwrap()).unwrap();
    assert!(d.save_session(&path));
    let e = desk(Arc::new(AtomicI64::new(0)));
    assert!(e.restore_session(&path, &|_| Ok(())));
    let after = serde_json::to_string(&e.view(&body("none")).unwrap()).unwrap();
    assert_eq!(before, after);
    let _ = std::fs::remove_dir_all(&dir);
}
