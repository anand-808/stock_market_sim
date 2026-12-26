//! The risk view across desks and the day rules' settings through the desk's routes: GET /data/portfolio_risk adds
//! this desk's books to the other desk's snapshot in the shared folder (Bank Nifty with a bank stock counted as one
//! bet), and POST /data/day_rules saves the rules both desks' algo books follow. The simulator (SimLab) follows none.

mod common;

use common::*;
use misc::portfolio_risk::{write_snapshot, BookRisk, DeskSnapshot, Exposure, FnoTotals, BANKS};
use serde_json::{json, Value};

fn short_call(d: &app::state::DeskState, sl: f64, units: i64) -> Value {
    let frame = d.market_frame();
    let e = dcore::clock::date_iso(frame.expiries()[0]);
    let strike = (frame.spot / 50.0).round() * 50.0;
    json!({"action": "execute", "title": "Short call", "source_mode": "synthetic", "sl_gd": sl, "target_gd": 1e9,
        "legs": [{"kind": "U", "side": "sell", "strike": strike, "expiry": e, "units": units}]})
}

fn other_desk() -> DeskSnapshot {
    let book = |name: &str, und: &str, spot: f64, delta: f64| BookRisk {
        source: "algo".into(),
        book: name.into(),
        underlying: und.into(),
        spot,
        exposure: Exposure { positions: 1, margin: 100_000.0, delta, gamma: 0.0, theta: -500.0, vega: -2000.0 },
    };
    DeskSnapshot {
        desk: "Bank Nifty".into(),
        written_unix: chrono::Utc::now().timestamp(),
        written_at: "now".into(),
        books: vec![book("p5i", "BANKNIFTY", 55_000.0, -30.0), book("stocks", "HDFCBANK", 1_900.0, -550.0)],
        fno: Some(FnoTotals { open: 4, closed_today: 1, today_pnl: 500.0, booked_pnl: 2_000.0, open_pnl: -300.0 }),
    }
}

#[test]
fn the_risk_view_adds_up_both_desks() {
    let dir = TmpDir::new("risk_view");
    let d = desk(&dir, 7);
    write_snapshot(&dir.join("shared"), &other_desk()).unwrap();
    let out = post(&d, "/data/simlab", &short_call(&d, -1e9, 1));
    assert!(out.get("error").is_none(), "{out}");
    let v = get(&d, "/data/portfolio_risk");
    let risk = &v["risk"];
    let desks: Vec<&str> = risk["desks"].as_array().unwrap().iter().map(|x| x["desk"].as_str().unwrap()).collect();
    assert_eq!(desks.len(), 2, "{desks:?}");
    assert!(desks.contains(&"Bank Nifty"));
    let rows = risk["rows"].as_array().unwrap();
    let lab = rows.iter().find(|r| r["book"] == "SimLab").expect("SimLab row");
    assert_eq!(lab["positions"], 1);
    assert!(lab["delta"].as_f64().unwrap() < 0.0, "{lab}"); // a sold call
    assert_eq!(risk["total"]["positions"], 3);
    let banks = risk["groups"].as_array().unwrap().iter().find(|g| g["name"] == BANKS).expect("banks group");
    let expected = -30.0 * 55_000.0 + -550.0 * 1_900.0 * 0.95;
    assert!((banks["delta_rupees"].as_f64().unwrap() - expected).abs() < 1.0, "{banks}");
    assert_eq!(banks["members"].as_array().unwrap().len(), 2);
    // this desk's own snapshot is in the shared folder now, for the other desk
    let mine = misc::portfolio_risk::read_snapshots(&dir.join("shared"));
    assert_eq!(mine.len(), 2);
    // the day rules part: off in tests, and the simulator has no row (it follows no day rules)
    assert_eq!(v["day_rules"]["enabled"], false);
    assert!(!v["day_rule_books"].as_array().unwrap().iter().any(|b| b["book"] == "SimLab"));
}

#[test]
fn day_rules_are_saved_for_both_desks_and_the_simulator_ignores_them() {
    let dir = TmpDir::new("day_rules_route");
    let d = desk(&dir, 7);
    let (code, msg) = refused(&d, "POST", "/data/day_rules", Some(&json!({"daily_loss": -5})));
    assert_eq!(code, 400, "{msg}");
    let (code, _) = refused(&d, "POST", "/data/day_rules", Some(&json!({"gap_factor": 0.5})));
    assert_eq!(code, 400);
    let saved = post(&d, "/data/day_rules", &json!({"enabled": true, "daily_loss": "2,000", "monthly_loss": 10000, "profit_stop": 3000, "gap_factor": 1.5}));
    assert_eq!(saved["day_rules"]["daily_loss"], 2000.0);
    assert_eq!(saved["day_rules"]["placeholder"], false);
    let file = misc::day_rules::load(&dir.join("shared"));
    assert!(file.enabled && file.daily_loss == 2000.0 && file.monthly_loss == 10000.0);
    let v = get(&d, "/data/portfolio_risk");
    assert_eq!(v["day_rules"]["profit_stop"], 3000.0);
    // the simulator: four lots losing Rs 4,000 at the stop go through whole, past the Rs 2,000 limit
    let out = post(&d, "/data/simlab", &short_call(&d, -4000.0, 4));
    assert!(out.get("day_rules_note").is_none(), "{out}");
    assert_eq!(out["positions"].as_array().unwrap().last().unwrap()["legs"][0]["units"], 4);
    // held overnight, and with no real stop at all: still whole, still allowed
    let mut body = short_call(&d, -4000.0, 4);
    body["holding"] = json!("btst");
    let out = post(&d, "/data/simlab", &body);
    assert_eq!(out["positions"].as_array().unwrap().last().unwrap()["legs"][0]["units"], 4);
    let out = post(&d, "/data/simlab", &short_call(&d, -1e9, 1));
    assert!(out.get("error").is_none(), "{out}");
    // as many trades as you like: ten more in a row all open
    for _ in 0..10 {
        let out = post(&d, "/data/simlab", &short_call(&d, -4000.0, 1));
        assert!(out.get("error").is_none(), "{out}");
    }
    let out = get(&d, "/data/simlab");
    assert_eq!(out["archive"]["open_count"], 13);
}

fn profile_trade(d: &app::state::DeskState, sim: &str, status: &str, mark: f64, net: f64, exit: Option<dcore::clock::Dt>) {
    let ts = at(2026, 12, 22, 10, 0).timestamp();
    let c = d.store.conn();
    c.execute(
        "INSERT INTO live_trades (sim, piece, style, kind, side, name, legs, lots, entry_ts, mark, net, status, exit_ts, expiry) \
         VALUES (?, 'multiday', 'multiday', 'strategy', 0, 'short_strangle', '[]', 1, ?, ?, ?, ?, ?, '2026-12-29')",
        rusqlite::params![sim, ts, mark, net, status, exit.map(|t| t.timestamp())],
    )
    .unwrap();
}

#[test]
fn the_widget_adds_up_the_fno_books_of_every_index_and_no_stocks() {
    use server::Desk;
    let dir = TmpDir::new("widget_fno");
    let clock = TestClock::new(at(2026, 12, 24, 11, 0));
    let d = desk_with(&dir, 7, app::state::DeskOptions { skip_broker_restore: true, ..clock.options() });
    // nothing written yet: no numbers, and no guess
    assert_eq!(d.widget_status().unwrap().fno, None);

    // the simulator: one open, one closed; a Bank Nifty option closed at Rs 10 a unit; a share, which is not F&O
    get(&d, "/data/algo"); // makes the books' tables
    let one = post(&d, "/data/simlab", &short_call(&d, -1e9, 1));
    let first = one["positions"][0]["trade_id"].clone();
    post(&d, "/data/simlab", &short_call(&d, -1e9, 2));
    post(&d, "/data/simlab", &json!({"action": "exit_position", "trade_id": first}));
    let trade = |inst: Value, qty: i64| post(&d, "/data/simlab", &json!({"action": "outright_execute", "instrument": inst, "side": "buy", "qty": qty, "price": 100.0}))["trade_id"].clone();
    let bank = json!({"name": "BANKNIFTY 55000 PE", "symbol": "BANKNIFTY", "exchange": "NFO", "kind": "option", "strike": 55000, "option_type": "PE", "expiry": "2026-12-29"});
    let share = json!({"name": "RELIANCE", "symbol": "RELIANCE", "exchange": "NSE", "kind": "stock"});
    let (bank, share) = (trade(bank, 30), trade(share, 1000));
    for id in [&bank, &share] {
        post(&d, "/data/simlab", &json!({"action": "outright_exit", "trade_id": id, "price": 110.0}));
    }
    // the profile books: one open, one closed today, one yesterday, and the trade manager's copy, which is no book's
    let sim = get(&d, "/data/algo")["live"]["sims"][0]["id"].as_str().unwrap().to_string();
    profile_trade(&d, &sim, "open", 700.0, 0.0, None);
    profile_trade(&d, &sim, "closed", 0.0, -250.0, Some(at(2026, 12, 24, 0, 0)));
    profile_trade(&d, &sim, "closed", 0.0, 4000.0, Some(at(2026, 12, 23, 23, 59)));
    profile_trade(&d, "p6~plain", "open", 9e6, 0.0, None);

    let mine = |d: &app::state::DeskState| {
        d.write_risk_snapshot(true);
        d.widget_status().unwrap().fno
    };
    let got = mine(&d).expect("this desk's own numbers");
    let (algo, lab) = (get(&d, "/data/algo"), get(&d, "/data/simlab"));
    let sum = |k: &str| algo["live"]["sims"].as_array().unwrap().iter().map(|s| s[k].as_f64().unwrap()).sum::<f64>();
    assert_eq!((sum("open"), sum("today"), sum("net"), sum("open_pnl")), (1.0, -250.0, 3750.0, 700.0));
    // the same numbers as the pages': the simulator's, the profiles' and 30 x Rs 10
    let total = lab["total_pnl"].as_f64().unwrap() + sum("net") + sum("open_pnl") + 300.0;
    let closed_lab = lab["archive"]["active_realized_pnl"].as_f64().unwrap();
    assert!((got.total_pnl as f64 - total).abs() <= 1.0, "{got:?} {total}");
    assert!((got.today_pnl as f64 - (closed_lab - 250.0 + 300.0)).abs() <= 1.0, "{got:?} {closed_lab}");
    assert_eq!((got.open_positions, got.closed_today), (2, 3));

    // with Bank Nifty behind this desk: nothing until its numbers are there, then both together
    let entry = server::hosted::HostedIndex { key: "banknifty".into(), label: "Bank Nifty".into(), host: "127.0.0.1".into(), port: 1 };
    *d.hosted.lock() = Some(std::sync::Arc::new(server::hosted::HostedDesks { entries: vec![entry], internal_key: "k".repeat(32) }));
    assert_eq!(d.widget_status().unwrap().fno, None);
    let mut other = other_desk();
    other.written_unix = clock.now().timestamp();
    write_snapshot(&dir.join("shared"), &other).unwrap();
    let both = d.widget_status().unwrap().fno.unwrap();
    assert_eq!((both.open_positions, both.closed_today), (6, 4));
    assert!((both.total_pnl - got.total_pnl - 1700).abs() <= 1 && (both.today_pnl - got.today_pnl - 500).abs() <= 1, "{both:?}");

    // the other desk stops writing: no numbers rather than half of them, and the rest of the answer stays
    clock.advance_minutes(6);
    d.write_risk_snapshot(true);
    let s = d.widget_status().unwrap();
    assert_eq!((s.fno, s.market_open), (None, true));
}
