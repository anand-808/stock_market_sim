//! Port of tests/test_exit_guard.py with the real desk (DeskState._exit_guard_beat) on one side and the exit guard
//! process (sim::exit_guard::ExitGuard) on the other, sharing the desk's database.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use app::state::{DeskOptions, DeskState};
use server::Desk;
use common::*;
use dcore::clock::Dt;
use dcore::model::ChainFrame;
use dcore::Settings;
use indexmap::IndexMap;
use serde_json::{json, Value};
use sim::exit_guard::{self as eg, ExitGuard, GuardClocks, GuardError, GuardFeed, GuardOptions};

const WALL: f64 = 1_000_000.0;

fn in_session() -> Dt {
    at(2026, 12, 9, 11, 0) // a Wednesday, market open
}

fn after_close() -> Dt {
    at(2026, 12, 9, 18, 0)
}

struct FakeFeed {
    frame: ChainFrame,
    fetches: Arc<AtomicUsize>,
}

impl GuardFeed for FakeFeed {
    fn fetch_frame(&mut self, _now: &Dt) -> Result<ChainFrame, GuardError> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        Ok(self.frame.clone())
    }
}

fn new_desk(dir: &TmpDir) -> Arc<DeskState> {
    let clock = TestClock::new(in_session());
    desk_with(dir, 7, DeskOptions { skip_broker_restore: true, wall: Some(Arc::new(|| WALL)), ..clock.options() })
}

fn execute_condor(d: &DeskState) {
    let v = post_view(d, json!({"source": {"mode": "synthetic", "action": "none"}}));
    let condor = v["strategies"].as_array().unwrap().iter().find(|s| s["key"] == "iron_condor").unwrap().clone();
    let out = post(d, "/data/simlab", &json!({"action": "execute", "title": condor["title"], "legs": condor["legs"],
                                              "sl_gd": -50000.0, "target_gd": 5000.0}));
    assert!(out.get("error").is_none(), "{out}");
}

fn desk_with_position(dir: &TmpDir, sl_gd: f64) -> Arc<DeskState> {
    let d = new_desk(dir);
    execute_condor(&d);
    d.with_inner(|g| {
        g.simlab.set_live_mode(true);
        g.simlab.positions[0].sl_gd = sl_gd; // opening checks the levels at once: breach only afterwards
    });
    d
}

fn guard(dir: &TmpDir, frame: &ChainFrame) -> (ExitGuard, Arc<AtomicUsize>) {
    let broker = dir.join("desk.broker.json");
    std::fs::write(&broker, json!({"broker": "kite", "credentials": {"token": "t"}}).to_string()).unwrap();
    let fetches = Arc::new(AtomicUsize::new(0));
    let (f2, fr) = (fetches.clone(), frame.clone());
    let factory: eg::FeedFactory = Arc::new(move |_, _, _, _| Ok(Box::new(FakeFeed { frame: fr.clone(), fetches: f2.clone() }) as Box<dyn GuardFeed>));
    let g = ExitGuard::new(
        dir.join("desk.db").to_str().unwrap(),
        &Settings::default(),
        GuardOptions { feed_factory: Some(factory), broker_path: Some(broker), notifier: None, clocks: GuardClocks { wall: Arc::new(|| WALL), ..Default::default() } },
    )
    .unwrap();
    (g, fetches)
}

fn beat(d: &DeskState, now_wall: f64) {
    d.exit_guard_beat(now_wall).unwrap();
}

#[test]
fn guard_exits_and_desk_applies() {
    let dir = TmpDir::new("eg-applies");
    let state = desk_with_position(&dir, 1e9); // P and L is below this SL: SL hit
    let (mut g, _) = guard(&dir, &state.market_frame());
    beat(&state, 1.0); // publishes the book
    let book = eg::read_book(&g.conn).unwrap();
    assert!(book.len() == 1 && !book[0]["legs"].as_array().unwrap().is_empty());
    let out = g.run_once(Some(in_session())).unwrap();
    assert!(out.exits.len() == 1 && out.exits[0]["hit"] == "sl_hit");
    assert!(g.run_once(Some(in_session())).unwrap().exits.is_empty()); // recorded once, not every check
    beat(&state, 2.0);
    state.with_inner(|s| {
        let pos = &s.simlab.positions[0];
        assert!(pos.status() == "exited" && pos.sl_note.contains("exit guard"));
        let prices = &out.exits[0]["prices"];
        for leg in &pos.legs {
            assert!(approx(leg.exit_price.unwrap(), prices[&leg.leg_id].as_f64().unwrap()));
        }
        assert!(s.away_log.iter().any(|e| s_of(e).contains("closed by the exit guard")));
    });
    assert!(eg::pending_exits(&g.conn).unwrap().is_empty());
    g.close();
    state.close();
}

fn s_of(e: &Value) -> &str {
    e["text"].as_str().unwrap_or("")
}

fn status0(d: &DeskState) -> &'static str {
    d.with_inner(|s| s.simlab.positions[0].status())
}

#[test]
fn exit_recorded_while_desk_down_applies_after_restart() {
    let dir = TmpDir::new("eg-down");
    let state = desk_with_position(&dir, 1e9);
    let (mut g, _) = guard(&dir, &state.market_frame());
    beat(&state, 1.0);
    g.run_once(Some(in_session())).unwrap(); // the desk is "down": nothing applies it yet
    assert_eq!(status0(&state), "open");
    assert_eq!(eg::pending_exits(&g.conn).unwrap().len(), 1);
    beat(&state, 500.0); // the desk's next beat (after a restart)
    assert_eq!(status0(&state), "exited");
    g.close();
    state.close();
}

#[test]
fn trader_change_after_the_check_wins() {
    let dir = TmpDir::new("eg-trader");
    let state = desk_with_position(&dir, 1e9);
    let (mut g, _) = guard(&dir, &state.market_frame());
    beat(&state, 1.0);
    g.run_once(Some(in_session())).unwrap();
    state.with_inner(|s| {
        let tid = s.simlab.positions[0].trade_id.clone();
        s.simlab.auto_exit_on_levels = false; // keep the desk from exiting on its own here
        s.simlab.set_position_levels(&tid, Some(-50000.0), None, None).unwrap(); // widened after the guard's check
        s.simlab.auto_exit_on_levels = true;
    });
    beat(&state, 2.0);
    assert_eq!(status0(&state), "open");
    let outcome: String = g.conn.query_row("SELECT outcome FROM exit_events", [], |r| r.get(0)).unwrap();
    assert!(outcome.starts_with("skipped: SL/target or legs changed"), "{outcome}");
    g.close();
    state.close();
}

#[test]
fn desk_leaves_watched_positions_to_the_guard_and_takes_over_when_it_stops() {
    let dir = TmpDir::new("eg-hand");
    let state = desk_with_position(&dir, -50000.0); // far away: no exit
    let (mut g, _) = guard(&dir, &state.market_frame());
    beat(&state, 1.0);
    let out = g.run_once(Some(in_session())).unwrap();
    let want: IndexMap<String, i64> = state.with_inner(|s| [(s.simlab.positions[0].trade_id.clone(), s.simlab.positions[0].levels_version)].into_iter().collect());
    assert_eq!(out.watching, want);
    beat(&state, 2.0);
    state.with_inner(|s| {
        assert!(s.guard_info["running"] == true && s.guard_holder.as_deref() == Some("guard"));
        s.simlab.positions[0].sl_gd = 1e9; // breached (not a trader change: same version)
        s.simlab.evaluate_levels();
        let pos = &s.simlab.positions[0];
        assert!(pos.status() == "open" && pos.level_status == "sl_hit"); // the guard's job now
    });
    eg::beat(&g.conn, eg::GUARD, "stopped", None, &in_session(), WALL).unwrap(); // the guard stops
    beat(&state, 3.0);
    state.with_inner(|s| {
        assert_eq!(s.guard_holder.as_deref(), Some("desk"));
        s.simlab.evaluate_levels();
        assert_eq!(s.simlab.positions[0].status(), "exited"); // the desk exits it itself
    });
    g.close();
    state.close();
}

#[test]
fn guard_idle_outside_hours_and_without_quotes() {
    let dir = TmpDir::new("eg-idle");
    let state = desk_with_position(&dir, 1e9);
    let (mut g, fetches) = guard(&dir, &state.market_frame());
    beat(&state, 1.0);
    let out = g.run_once(Some(after_close())).unwrap();
    assert!(out.status == "closed" && fetches.load(Ordering::SeqCst) == 0 && out.watching.is_empty());
    let mut book = eg::read_book(&g.conn).unwrap();
    book[0]["legs"][0]["strike"] = json!(1.0); // a leg the chain has no quote for
    eg::publish_book(&mut g.conn, &book, &in_session()).unwrap();
    let out = g.run_once(Some(in_session())).unwrap();
    assert!(out.exits.is_empty() && out.watching.is_empty()); // left to the desk
    let hb = eg::heartbeat(&g.conn, eg::GUARD, WALL).unwrap().unwrap();
    assert_eq!(hb.detail["unpriced"], json!([book[0]["trade_id"]]));
    g.close();
    state.close();
}

#[test]
fn no_broker_means_desk_keeps_exits() {
    let dir = TmpDir::new("eg-nobroker");
    let state = desk_with_position(&dir, 1e9);
    let factory: eg::FeedFactory = Arc::new(|_, _, _, _| Err(GuardError::new("AssertionError", "never built")));
    let mut g = ExitGuard::new(
        dir.join("desk.db").to_str().unwrap(),
        &Settings::default(),
        GuardOptions {
            feed_factory: Some(factory),
            broker_path: Some(dir.join("missing.json")),
            notifier: None,
            clocks: GuardClocks { wall: Arc::new(|| WALL), ..Default::default() },
        },
    )
    .unwrap();
    beat(&state, 1.0);
    let out = g.run_once(Some(in_session())).unwrap();
    assert_eq!(out.status, "no_feed");
    assert!(eg::guard_watching(&g.conn, eg::GUARD_FRESH_SECONDS, WALL).unwrap().is_empty());
    g.close();
    state.close();
}

#[test]
fn remove_one_simlab_position() {
    let dir = TmpDir::new("eg-remove");
    let state = new_desk(&dir);
    execute_condor(&state);
    execute_condor(&state);
    let (first, second) = state.with_inner(|s| (s.simlab.positions[0].trade_id.clone(), s.simlab.positions[1].trade_id.clone()));
    state.with_inner(|s| s.simlab.exit_position(&first).map(|_| ())).unwrap(); // an exit in the undo history
    post(&state, "/data/simlab", &json!({"action": "remove_position", "trade_id": first}));
    state.with_inner(|s| {
        assert_eq!(s.simlab.positions.iter().map(|p| p.trade_id.clone()).collect::<Vec<_>>(), vec![second.clone()]);
        assert_eq!(s.simlab.undo_exit(), 0); // the removed legs cannot come back
    });
    post(&state, "/data/simlab", &json!({"action": "remove_position", "trade_id": second})); // an open one too
    state.with_inner(|s| {
        assert!(s.simlab.positions.is_empty());
        assert!(s.away_log.iter().any(|e| s_of(e).contains("removed while open")));
    });
    state.close();
}
