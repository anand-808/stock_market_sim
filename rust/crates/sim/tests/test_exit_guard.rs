//! tests/test_exit_guard.py: the exit guard process and its hand-off with the desk. The desk side
//! (DeskState._exit_guard_beat in webui.py, not ported here) is replicated by `Desk::beat` below.
mod common;

use common::*;
use dcore::clock::Dt;
use dcore::model::ChainFrame;
use feeds::feeds::{BrokerFeed, SyntheticFeed, SyntheticOptions};
use indexmap::IndexMap;
use quant::pricing::price_chain_arc;
use serde_json::{json, Value};
use sim::exit_guard::{self as eg, ExitGuard, GuardClocks, GuardError, GuardFeed, GuardNotifier, GuardOptions};
use sim::simlab::SimulationSession;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use strat::strategies::{build, LIBRARY};

const WALL: f64 = 1_000_000.0;

fn in_session() -> Dt {
    at(12, 9, 11, 0)
}

fn after_close() -> Dt {
    at(12, 9, 18, 0)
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

#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<(String, String)>>>);

impl GuardNotifier for Recorder {
    fn notify(&self, category: &str, text: &str) -> Result<(), String> {
        self.0.lock().unwrap().push((category.into(), text.into()));
        Ok(())
    }
}

/// The desk's side of the hand-off (webui.DeskState._exit_guard_beat), with its notes.
struct Desk {
    lab: SimulationSession,
    frame: ChainFrame,
    conn: rusqlite::Connection,
    beat_wall: f64,
    holder: Option<String>,
    running: bool,
    notes: Vec<String>,
}

impl Desk {
    fn beat(&mut self, now_wall: f64) {
        let now = in_session();
        let book = self.lab.guard_book();
        eg::publish_book(&mut self.conn, &book, &now).unwrap();
        if now_wall - self.beat_wall >= 5.0 || self.beat_wall == 0.0 {
            eg::beat(&self.conn, eg::DESK, "running", None, &now, WALL).unwrap();
            self.beat_wall = now_wall;
        }
        let watching = eg::guard_watching(&self.conn, eg::GUARD_FRESH_SECONDS, WALL).unwrap();
        let events = eg::pending_exits(&self.conn).unwrap();
        let hb = eg::heartbeat(&self.conn, eg::GUARD, WALL).unwrap();
        self.lab.guarded = watching.clone();
        self.running = hb.as_ref().is_some_and(|h| h.age <= eg::GUARD_FRESH_SECONDS);
        let mut holder = None;
        if !book.is_empty() {
            let all = book.iter().all(|p| watching.get(p["trade_id"].as_str().unwrap()).copied() == p["version"].as_i64());
            holder = Some(if all { "guard" } else { "desk" }.to_string());
        }
        if holder.is_some() {
            self.holder = holder;
        }
        for e in events {
            let outcome = self.lab.apply_guard_exit(&e);
            eg::mark_applied(&self.conn, e["event_id"].as_i64().unwrap(), &outcome, &now).unwrap();
            let tid = e["trade_id"].as_str().unwrap().to_string();
            match self.lab.positions.iter().find(|p| p.trade_id == tid) {
                Some(pos) if outcome == "applied" => {
                    let at = e.get("at").and_then(Value::as_str).unwrap_or("");
                    self.notes.push(format!("SimLab {} ({}) closed by the exit guard: {} at {}.", pos.trade_id, pos.title,
                                            e["note"].as_str().unwrap_or(""), &at[11..16]));
                }
                _ => self.notes.push(format!("Exit guard's exit of {tid} not applied: {outcome}.")),
            }
        }
    }
}

fn desk_frame() -> ChainFrame {
    let mut feed = SyntheticFeed::new(SyntheticOptions {
        spot: 24000.0,
        vix: 13.0,
        expiries: Some(vec![day(2026, 12, 16), day(2026, 12, 23)]),
        move_spot: false,
        seed: 7,
        cfg: cfg(),
        ..Default::default()
    });
    feed.fetch_frame(&in_session()).unwrap()
}

fn condor_legs(frame: &ChainFrame) -> Vec<Value> {
    let priced = price_chain_arc(Arc::new(frame.clone()), &cfg(), Some(in_session()), "black-76").unwrap();
    let b = build(&LIBRARY["iron_condor"], &priced, None, 1, None, "mid", &cfg()).unwrap();
    b.legs.iter().map(|l| l.to_dict()).collect()
}

fn new_desk(dir: &Path) -> Desk {
    let frame = desk_frame();
    let mut lab = SimulationSession::new(&cfg());
    let pinned = in_session();
    lab.clock = Some(Arc::new(move || pinned));
    Desk {
        lab,
        frame,
        conn: eg::connect(dir.join("desk.db").to_str().unwrap()).unwrap(),
        beat_wall: 0.0,
        holder: None,
        running: false,
        notes: vec![],
    }
}

fn execute_condor(desk: &mut Desk) -> String {
    let legs = condor_legs(&desk.frame);
    let frame = Arc::new(desk.frame.clone());
    desk.lab
        .execute_basket("Iron condor", &legs, Some(frame), "synthetic", None, None, Some(-50000.0), Some(5000.0), None, None, true, false)
        .unwrap()
}

fn desk_with_position(dir: &Path, sl_gd: f64) -> Desk {
    let mut desk = new_desk(dir);
    execute_condor(&mut desk);
    desk.lab.set_live_mode(true);
    desk.lab.positions[0].sl_gd = sl_gd; // opening checks the levels at once: breach only afterwards
    desk
}

fn guard(dir: &Path, frame: &ChainFrame, notifier: Option<Recorder>) -> (ExitGuard, Arc<AtomicUsize>) {
    let broker = dir.join("desk.broker.json");
    std::fs::write(&broker, json!({"broker": "kite", "credentials": {"token": "t"}}).to_string()).unwrap();
    let fetches = Arc::new(AtomicUsize::new(0));
    let (f2, fr) = (fetches.clone(), frame.clone());
    let factory: eg::FeedFactory = Arc::new(move |_, _, _, _| Ok(Box::new(FakeFeed { frame: fr.clone(), fetches: f2.clone() }) as Box<dyn GuardFeed>));
    let clocks = GuardClocks { wall: Arc::new(|| WALL), ..Default::default() };
    let g = ExitGuard::new(
        dir.join("desk.db").to_str().unwrap(),
        &cfg(),
        GuardOptions {
            feed_factory: Some(factory),
            broker_path: Some(broker),
            notifier: notifier.map(|n| Box::new(n) as Box<dyn GuardNotifier>),
            clocks,
        },
    )
    .unwrap();
    (g, fetches)
}

#[test]
fn test_guard_exits_and_desk_applies() {
    let dir = tmp_dir("eg1");
    let mut state = desk_with_position(&dir, 1e9); // P and L is below this SL: SL hit
    let (mut g, _) = guard(&dir, &state.frame, None);
    state.beat(1.0); // publishes the book
    let book = eg::read_book(&g.conn).unwrap();
    assert!(book.len() == 1 && !book[0]["legs"].as_array().unwrap().is_empty());
    let out = g.run_once(Some(in_session())).unwrap();
    assert!(out.exits.len() == 1 && out.exits[0]["hit"] == "sl_hit");
    assert!(g.run_once(Some(in_session())).unwrap().exits.is_empty()); // recorded once, not every check
    state.beat(2.0);
    let pos = &state.lab.positions[0];
    assert!(pos.status() == "exited" && pos.sl_note.contains("exit guard"));
    let prices = &out.exits[0]["prices"];
    for leg in &pos.legs {
        assert!(approx(leg.exit_price.unwrap(), prices[&leg.leg_id].as_f64().unwrap()));
    }
    assert!(eg::pending_exits(&g.conn).unwrap().is_empty());
    assert!(state.notes.iter().any(|t| t.contains("closed by the exit guard")));
    g.close();
}

#[test]
fn test_exit_recorded_while_desk_down_applies_after_restart() {
    let dir = tmp_dir("eg2");
    let mut state = desk_with_position(&dir, 1e9);
    let (mut g, _) = guard(&dir, &state.frame, None);
    state.beat(1.0);
    g.run_once(Some(in_session())).unwrap(); // the desk is "down": nothing applies it yet
    assert_eq!(state.lab.positions[0].status(), "open");
    assert_eq!(eg::pending_exits(&g.conn).unwrap().len(), 1);
    state.beat(500.0); // the desk's next beat (after a restart)
    assert_eq!(state.lab.positions[0].status(), "exited");
    g.close();
}

#[test]
fn test_trader_change_after_the_check_wins() {
    let dir = tmp_dir("eg3");
    let mut state = desk_with_position(&dir, 1e9);
    let (mut g, _) = guard(&dir, &state.frame, None);
    state.beat(1.0);
    g.run_once(Some(in_session())).unwrap();
    let tid = state.lab.positions[0].trade_id.clone();
    state.lab.auto_exit_on_levels = false; // keep the desk from exiting on its own here
    state.lab.set_position_levels(&tid, Some(-50000.0), None, None).unwrap(); // widened after the guard's check
    state.lab.auto_exit_on_levels = true;
    state.beat(2.0);
    assert_eq!(state.lab.positions[0].status(), "open");
    let outcome: String = g.conn.query_row("SELECT outcome FROM exit_events", [], |r| r.get(0)).unwrap();
    assert!(outcome.starts_with("skipped: SL/target or legs changed"));
    g.close();
}

#[test]
fn test_desk_leaves_watched_positions_to_the_guard_and_takes_over_when_it_stops() {
    let dir = tmp_dir("eg4");
    let mut state = desk_with_position(&dir, -50000.0); // far away: no exit
    let (mut g, _) = guard(&dir, &state.frame, None);
    state.beat(1.0);
    let out = g.run_once(Some(in_session())).unwrap();
    let (tid, version) = (state.lab.positions[0].trade_id.clone(), state.lab.positions[0].levels_version);
    let want: IndexMap<String, i64> = [(tid, version)].into_iter().collect();
    assert_eq!(out.watching, want);
    state.beat(2.0);
    assert!(state.running && state.holder.as_deref() == Some("guard"));
    state.lab.positions[0].sl_gd = 1e9; // breached (not a trader change: same version)
    state.lab.evaluate_levels();
    let pos = &state.lab.positions[0];
    assert!(pos.status() == "open" && pos.level_status == "sl_hit"); // the guard's job now
    eg::beat(&g.conn, eg::GUARD, "stopped", None, &in_session(), WALL).unwrap(); // the guard stops
    state.beat(3.0);
    assert_eq!(state.holder.as_deref(), Some("desk"));
    state.lab.evaluate_levels();
    assert_eq!(state.lab.positions[0].status(), "exited"); // the desk exits it itself
    g.close();
}

#[test]
fn test_guard_idle_outside_hours_and_without_quotes() {
    let dir = tmp_dir("eg5");
    let mut state = desk_with_position(&dir, 1e9);
    let (mut g, fetches) = guard(&dir, &state.frame, None);
    state.beat(1.0);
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
}

#[test]
fn test_no_broker_means_desk_keeps_exits() {
    let dir = tmp_dir("eg6");
    let mut state = desk_with_position(&dir, 1e9);
    let factory: eg::FeedFactory = Arc::new(|_, _, _, _| Err(GuardError::new("AssertionError", "never built")));
    let mut g = ExitGuard::new(
        dir.join("desk.db").to_str().unwrap(),
        &cfg(),
        GuardOptions {
            feed_factory: Some(factory),
            broker_path: Some(dir.join("missing.json")),
            notifier: None,
            clocks: GuardClocks { wall: Arc::new(|| WALL), ..Default::default() },
        },
    )
    .unwrap();
    state.beat(1.0);
    let out = g.run_once(Some(in_session())).unwrap();
    assert_eq!(out.status, "no_feed");
    assert!(eg::guard_watching(&g.conn, eg::GUARD_FRESH_SECONDS, WALL).unwrap().is_empty());
    g.close();
}

#[test]
fn test_remove_one_simlab_position() {
    let dir = tmp_dir("eg7");
    let mut state = new_desk(&dir);
    for _ in 0..2 {
        execute_condor(&mut state);
    }
    let ids: Vec<String> = state.lab.positions.iter().map(|p| p.trade_id.clone()).collect();
    let (first, second) = (ids[0].clone(), ids[1].clone());
    state.lab.exit_position(&first).unwrap(); // an exit in the undo history
    state.lab.remove_position(&first).unwrap();
    assert_eq!(state.lab.positions.iter().map(|p| p.trade_id.clone()).collect::<Vec<_>>(), vec![second.clone()]);
    assert_eq!(state.lab.undo_exit(), 0); // the removed legs cannot come back
    let removed = state.lab.remove_position(&second).unwrap(); // an open one too
    assert!(removed.is_open());
    assert!(state.lab.positions.is_empty());
}

#[test]
fn test_guard_alerts_when_desk_is_down() {
    // (not in the Python tests) the guard notifies when no fresh desk heartbeat exists
    let dir = tmp_dir("eg8");
    let state = desk_with_position(&dir, 1e9);
    let rec = Recorder::default();
    let (mut g, _) = guard(&dir, &state.frame, Some(rec.clone()));
    let mut conn = eg::connect(dir.join("desk.db").to_str().unwrap()).unwrap();
    eg::publish_book(&mut conn, &state.lab.guard_book(), &in_session()).unwrap(); // a book but no desk beat
    let out = g.run_once(Some(in_session())).unwrap();
    assert_eq!(out.exits.len(), 1);
    let sent = rec.0.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "trades");
    assert!(sent[0].1.contains("SimLab S0001 exited by the exit guard\nIron condor · ") && sent[0].1.contains("The desk is not running; it records the exit when it starts."), "{}", sent[0].1);
    g.close();
}
