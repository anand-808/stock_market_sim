//! The trade manager through the desk's own minute step (opening::master_watch): the same day is run twice, with the
//! switch off and on. Every trade of Profiles 1 to 5 must come out the same: only its own file and
//! GET /data/master_manager differ. What it does on Profile 6 is in test_algo_live.rs.

mod common;

use app::background::AlgoAdapter;
use chrono::{Duration, NaiveDate, NaiveDateTime};
use common::*;
use misc::npcore::{to_minutes, Bars};
use opening::algo_auto::{AlgoDesk, Quote};
use opening::master_watch::{log_path, MasterWatch};
use opening::option_estimator::{OptionEstimator, TradingClock};
use std::sync::Arc;

const SWITCH: &str = "OPTIONDESK_MASTER_WATCH";

fn day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 14).unwrap()
}

/// Nifty minutes and VIX five-minute bars of three sessions, the last one `day`.
fn feed() -> (Bars, Bars) {
    let (mut ts, mut px) = (vec![], vec![]);
    for (n, back) in [4, 3, 0].into_iter().enumerate() {
        let start = to_minutes(&(day() - Duration::days(back)).and_hms_opt(9, 15, 0).unwrap());
        for k in 0..375 {
            ts.push(start + k);
            let x = (n as i64 * 375 + k) as f64;
            px.push(25_900.0 + 60.0 * (x / 70.0).sin() + 25.0 * (x / 13.0).cos());
        }
    }
    let t5: Vec<i64> = ts.iter().step_by(5).copied().collect();
    let v = |x: f64| vec![x; t5.len()];
    let vix = Bars::new(t5.clone(), v(14.0), v(14.2), v(13.8), v(14.1));
    (Bars::new(ts, px.clone(), px.iter().map(|x| x + 4.0).collect(), px.iter().map(|x| x - 4.0).collect(), px), vix)
}

fn cut(b: &Bars, now: NaiveDateTime) -> Bars {
    let n = b.ts.partition_point(|x| *x <= to_minutes(&now));
    Bars::new(b.ts[..n].to_vec(), b.o[..n].to_vec(), b.h[..n].to_vec(), b.l[..n].to_vec(), b.c[..n].to_vec())
}

fn dump(ad: &AlgoAdapter) -> Vec<String> {
    let c = ad.store().unwrap().conn();
    let mut st = c.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'live_%' ORDER BY name").unwrap();
    let tables: Vec<String> = st.query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
    assert!(tables.iter().any(|t| t == "live_trades"), "{tables:?}");
    let mut out = vec![];
    for t in tables {
        let mut st = c.prepare(&format!("SELECT * FROM {t}")).unwrap();
        let n = st.column_count();
        let mut rows = st.query([]).unwrap();
        while let Some(r) = rows.next().unwrap() {
            out.push(format!("{t}|{}", (0..n).map(|i| format!("{:?}", r.get::<_, rusqlite::types::Value>(i).unwrap())).collect::<Vec<_>>().join("|")));
        }
    }
    out
}

/// A desk's day from 10:00 to 15:30 with three sold strangles open: one runs on, one reaches its stop, one its target.
fn run_day(dir: &TmpDir) -> (Arc<app::state::DeskState>, Vec<String>) {
    let d = desk(dir, 7);
    let ad = AlgoAdapter(d.clone());
    let (m1, vix) = feed();
    let expiry = day() + Duration::days(8);
    let step = |now: NaiveDateTime| {
        let k = (now - day().and_hms_opt(10, 0, 0).unwrap()).num_minutes() as f64;
        let quote = move |_: NaiveDate, x: f64, _: bool| {
            let p = match x as i64 {
                26_500 => 90.0 + 0.25 * k,  // against the seller
                26_600 => 90.0 - 0.28 * k,  // for the seller
                _ => 90.0 + 5.0 * (k / 20.0).sin(),
            };
            Some(Quote { mid: p, bid: p - 0.2, ask: p + 0.2 })
        };
        let t = at(2026, 12, 14, 0, 0) + (now - day().and_hms_opt(0, 0, 0).unwrap());
        d.algo_auto.live_step(&ad, &t, &cut(&m1, now), Some(&vix), None, &quote, Some(&[expiry]));
        let s = d.algo_auto.live_status();
        assert_eq!(s["state"], "running", "{s}");
    };
    step(day().and_hms_opt(10, 0, 0).unwrap());
    let e = dcore::clock::date_iso(expiry);
    let (entry, last) = (at(2026, 12, 14, 10, 0).timestamp(), at(2026, 12, 22, 15, 27).timestamp());
    for (sim, x) in [("p2", 26_400), ("p4", 26_500), ("p5m", 26_600)] {
        let legs = serde_json::json!([
            {"q": -65, "k": "CE", "x": x as f64, "e": e, "in": 89.8, "mid0": 90.0, "mult": 65},
            {"q": -65, "k": "PE", "x": 25_300.0, "e": e, "in": 89.8, "mid0": 90.0, "mult": 65}
        ]);
        ad.store()
            .unwrap()
            .conn()
            .execute(
                "INSERT INTO live_trades (sim, piece, style, kind, side, name, legs, lots, entry_ts, spot_in, risk, margin, target_r, \
                 trail, expiry, last_ts, checked_ts, mark, status, best, mfe, mae, vix_in, pnl_target, pnl_stop, costs_in) VALUES \
                 (?, 'multiday', 'multiday', 'strategy', 0, 'short_strangle', ?, 1, ?, 25900, 2500, 150000, 2, 0, ?, ?, ?, 0, 'open', \
                 25900, 0, 0, 14, 5000, -2500, 100)",
                rusqlite::params![sim, legs.to_string(), entry, e, last, entry],
            )
            .unwrap();
    }
    for k in 1..=330 {
        step(day().and_hms_opt(10, 0, 0).unwrap() + Duration::minutes(k));
    }
    let out = dump(&ad);
    (d, out)
}

#[test]
fn the_books_trade_the_same_with_the_manager_watching() {
    let (off, on) = (TmpDir::new("watch_off"), TmpDir::new("watch_on"));
    std::env::remove_var(SWITCH);
    let (d, plain) = run_day(&off);
    assert!(!log_path(&off.join("shared")).exists(), "switched off, it writes nothing");
    let v = get(&d, "/data/master_manager");
    assert_eq!((v["watching"].as_bool(), v["looks"].as_u64()), (Some(false), Some(0)));

    std::env::set_var(SWITCH, "1");
    let (d, watched) = run_day(&on);
    assert_eq!(plain, watched);
    let closed = watched.iter().filter(|r| r.starts_with("live_trades|") && r.contains("closed")).count();
    assert!(closed >= 2, "the day holds a stop and a target: {closed}");

    let v = get(&d, "/data/master_manager");
    std::env::remove_var(SWITCH);
    assert_eq!((v["changes_trades"].as_bool(), v["mode"].as_str()), (Some(true), Some("acts on Profile 6, watches the others")));
    assert!(v["looks"].as_u64().unwrap() > 100, "{v}");
    assert_eq!(v["open"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["closed"]["trades"], 2, "{v}");
    assert_eq!(v["books"].as_object().unwrap().keys().collect::<Vec<_>>(), ["p4", "p5m"]);
    assert!(v["books"]["p4"]["today_r"].as_f64().unwrap() < -0.9 && v["books"]["p5m"]["today_r"].as_f64().unwrap() > 1.5, "{v}");
}

/// What it costs inside a desk, with the shipped estimator and history:
/// `cargo test --release -p app --test test_master_watch cost -- --ignored --nocapture`
#[test]
#[ignore]
fn cost() {
    let kb = || {
        let s = std::fs::read_to_string("/proc/self/status").unwrap();
        s.lines().find_map(|l| l.strip_prefix("VmRSS:")).and_then(|v| v.trim().split(' ').next()?.parse::<i64>().ok()).unwrap()
    };
    let cfg = dcore::Settings::default();
    let conn = Arc::new(parking_lot::Mutex::new(rusqlite::Connection::open_in_memory().unwrap()));
    let sims = opening::algo_live::LiveSims::new(conn, &cfg, Default::default(), None).unwrap();
    let e = "2026-12-22";
    let legs = format!(
        r#"[{{"q":-65,"k":"CE","x":26400.0,"e":"{e}","mid0":90.0}},{{"q":-65,"k":"PE","x":25300.0,"e":"{e}","mid0":90.0}}]"#
    );
    let entry = at(2026, 12, 14, 9, 21).timestamp();
    for _ in 0..12 {
        let sql = "INSERT INTO live_trades (sim, piece, kind, legs, entry_ts, spot_in, risk, expiry, mark, status, mfe, mae, vix_in, \
                   pnl_target, pnl_stop) VALUES ('p5m', 'multiday', 'strategy', ?, ?, 25900, 2500, ?, 100, 'open', 0, 0, 14, 5000, -2500)";
        sims.conn.lock().execute(sql, rusqlite::params![legs, entry, e]).unwrap();
    }
    let (m1, vix) = feed();
    let _ = (OptionEstimator::load().unwrap(), dcore::trained::history_bars().len());
    let clock = TradingClock::with_days(&[]);
    let dir = TmpDir::new("watch_cost");
    let a = kb();
    let mut w = MasterWatch::load(&log_path(dir.path())).unwrap();
    let (mut spent, mut most, mut n) = (std::time::Duration::ZERO, std::time::Duration::ZERO, 0);
    for k in 0..375 {
        let now = at(2026, 12, 14, 9, 15) + Duration::minutes(k);
        let seen = cut(&m1, now.naive_local());
        let t0 = std::time::Instant::now();
        n += w.step(&sims, &now, &seen, Some(&vix), &[], &clock, &Default::default()).unwrap();
        spent += t0.elapsed();
        most = most.max(t0.elapsed());
    }
    let bytes = std::fs::metadata(log_path(dir.path())).unwrap().len();
    println!("12 trades, one day: {n} looks, {spent:?} in all, longest {most:?}, {} KB more memory, {bytes} bytes written", kb() - a);
}
