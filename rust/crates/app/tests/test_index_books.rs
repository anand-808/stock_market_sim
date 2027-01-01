//! Profiles 1 to 5 on the other traded indices: each index's own trained models decide and trade through a made-up
//! afternoon and the next morning. The index is fixed for a process, so every index runs in one of its own.

use std::collections::{BTreeSet, HashMap};
use std::process::Command;
use std::sync::Arc;

use app::algo_kit::DeskRankKit;
use app::main_book::{lot_of_row, Signal};
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime};
use dcore::clock::{localize_naive, Holidays};
use dcore::model::{ChainFrame, ChainRow, Kind};
use dcore::pyrand::NpRng;
use dcore::trained::HistoryBar;
use dcore::{underlyings, Settings};
use misc::npcore::{daily_bars, to_minutes, Bars};
use opening::algo_auto::{join_today, Quote};
use opening::algo_live::{self as al, LiveSims};
use opening::option_estimator::{OptionEstimator, StrikePicker, TauClock, TradingClock};
use parking_lot::Mutex;
use rusqlite::Connection;
use serde_json::Value;

const INDEX: &str = "TEST_INDEX_BOOKS";
const MODELS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/trained");

fn child(key: &str) {
    child_of("one_index", key)
}

fn child_of(test: &str, key: &str) {
    let out = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--ignored", "--nocapture"])
        .env(INDEX, key)
        .env("OPTIONSELLING_TRAINED_DIR", MODELS)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{key}: {text}");
    println!("{text}");
}

#[test]
fn bank_nifty_books() {
    child("banknifty");
}

#[test]
fn sensex_books() {
    child("sensex");
}

#[test]
fn fin_nifty_books() {
    child("finnifty");
}

#[test]
fn midcap_select_books() {
    child("midcpnifty");
}

#[test]
fn sensex_trades_use_the_lot_of_their_expiry() {
    child_of("sensex_lots", "sensex");
}

fn t(h: u32, m: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, 0).unwrap()
}

/// A made-up Monday and the next morning on one index, `lots` being what the contract list says at each look.
fn play(u: &underlyings::Underlying, seed: u64, lots: &dyn Fn(NaiveDateTime) -> HashMap<NaiveDate, i64>) -> LiveSims {
    let level0 = match u.key { "sensex" => 83_000.0, "banknifty" => 62_000.0, "finnifty" => 28_400.0, _ => 14_300.0 };
    let (monday, tuesday) = (NaiveDate::from_ymd_opt(2026, 12, 14).unwrap(), NaiveDate::from_ymd_opt(2026, 12, 15).unwrap());
    let mut days = vec![];
    let mut d = monday - Duration::days(1);
    while days.len() < 330 {
        if d.weekday().num_days_from_monday() < 5 {
            days.push(d);
        }
        d -= Duration::days(1);
    }
    days.reverse();
    let cfg = Settings::default();
    let mut rng = NpRng::new(seed);
    let (mut o, mut h, mut lo, mut c, mut last) = (vec![], vec![], vec![], vec![], level0);
    for _ in &days {
        let (a, b) = (last * rng.normal(0.0, 0.003).exp(), last * rng.normal(0.0, 0.009).exp());
        o.push(a);
        c.push(b);
        h.push(a.max(b) * 1.004);
        lo.push(a.min(b) * 0.996);
        last = b;
    }
    let rows: Vec<HistoryBar> = (0..days.len())
        .map(|k| HistoryBar {
            day: dcore::clock::date_iso(days[k]), open: o[k], high: h[k], low: lo[k], close: c[k], vix_close: Some(14.0), source: String::new(),
        })
        .collect();
    let (mut ts, mut px, mut level) = (vec![], vec![], last);
    for d in days[days.len() - 29..].iter().chain([&monday, &tuesday]) {
        for k in 0..375 {
            level *= rng.normal(0.0, 0.0005).exp();
            ts.push(to_minutes(&d.and_time(t(9, 15))) + k);
            px.push(level);
        }
    }
    let m1 = Bars::new(ts.clone(), px.clone(), px.iter().map(|x| x * 1.0002).collect(), px.iter().map(|x| x * 0.9998).collect(), px);
    let t5: Vec<i64> = ts.iter().step_by(5).copied().collect();
    let n5 = t5.len();
    let vix = Bars::new(t5, vec![14.0; n5], vec![14.2; n5], vec![13.8; n5], vec![14.0; n5]);
    let est = OptionEstimator::load().expect("the index's option estimator");
    let clock = TradingClock::with_days(&days);
    let conn = Arc::new(Mutex::new(Connection::open_in_memory().unwrap()));
    let mut sims = LiveSims::new(conn, &cfg, Holidays::default(), Some(Arc::new(DeskRankKit))).unwrap();
    let mut looks: Vec<NaiveDateTime> = [(9, 21), (10, 16), (11, 1), (13, 1), (14, 16), (15, 1), (15, 16), (15, 21), (15, 26)].iter().map(|&(a, b)| monday.and_time(t(a, b))).collect();
    looks.extend([(9, 16), (9, 21), (9, 31), (14, 46)].iter().map(|&(a, b)| tuesday.and_time(t(a, b))));
    for now in looks {
        let n = m1.ts.partition_point(|x| *x <= to_minutes(&now));
        let seen = Bars::new(m1.ts[..n].to_vec(), m1.o[..n].to_vec(), m1.h[..n].to_vec(), m1.l[..n].to_vec(), m1.c[..n].to_vec());
        let spot = seen.c[n - 1];
        let daily = join_today(&daily_bars(&days, o.clone(), h.clone(), lo.clone(), c.clone()), &seen);
        // Sensex expires every Thursday, the others on the month's last Tuesday
        let expiries: Vec<NaiveDate> = if u.key == "sensex" {
            (0..4).map(|k| tuesday + Duration::days(7 * k + 2)).collect()
        } else {
            [(2026, 12, 29), (2027, 1, 25)].iter().map(|&(y, m, d)| NaiveDate::from_ymd_opt(y, m, d).unwrap()).collect()
        };
        let mut frame = ChainFrame::new(localize_naive(now, &cfg), spot);
        frame.vix = 14.0;
        let mut book: HashMap<(NaiveDate, u64, bool), Quote> = HashMap::new();
        for &e in &expiries {
            let tau = clock.tau(now, e);
            for k in -40..=40 {
                let strike = u.round_strike(spot) + k as f64 * u.strike_step;
                for call in [true, false] {
                    let p = est.price(spot, strike, tau, 14.0, call);
                    if p >= 0.5 {
                        let mut r = ChainRow::new(e, strike, if call { Kind::Upper } else { Kind::Lower });
                        (r.ltp, r.bid, r.ask, r.volume) = (p, p * 0.995, p * 1.005, 1000.0);
                        book.insert((e, strike.to_bits(), call), Quote { mid: p, bid: r.bid, ask: r.ask });
                        frame.rows.push(r);
                    }
                }
            }
        }
        let quote = move |e: NaiveDate, k: f64, c: bool| book.get(&(e, k.to_bits(), c)).copied();
        sims.lots = lots(now);
        al::live_step(
            &mut sims, &localize_naive(now, &cfg), &seen, Some(&vix), Some(&daily), Some(Arc::new(frame)), &quote, Some(&expiries),
            Some(&est as &dyn StrikePicker), Some(&clock as &dyn TauClock), &rows, &[], &[], &Holidays::default(), &cfg,
        )
        .unwrap();
    }
    sims
}

#[test]
#[ignore = "run by the tests above, one process an index"]
fn one_index() {
    let Ok(key) = std::env::var(INDEX) else { return };
    let u = underlyings::set_active(&key).unwrap();
    assert_eq!(u.key, key);
    for piece in ["intraday", "btst", "btst2", "multiday"] {
        assert!(al::has_model(piece), "{key} has no {piece} model");
    }
    let (mut pieces, mut opened, mut closed) = (BTreeSet::new(), 0, 0);
    for seed in 1..=6u64 {
        let sims = play(u, seed, &|_| HashMap::new());
        {
            let c = sims.conn.lock();
            let mut st = c.prepare("SELECT piece FROM live_decisions").unwrap();
            pieces.extend(st.query_map([], |r| r.get::<_, String>(0)).unwrap().map(|x| x.unwrap()));
        }
        for r in sims.rows("1=1", &[]).unwrap() {
            opened += 1;
            pieces.insert(r["piece"].as_str().unwrap().to_string());
            let legs: Vec<Value> = match &r["legs"] { Value::String(x) => serde_json::from_str(x).unwrap(), v => v.as_array().unwrap().clone() };
            for g in &legs {
                let (q, x) = (g["q"].as_i64().unwrap(), g["x"].as_f64().unwrap());
                assert!(q != 0 && q % u.lot == 0, "{key}: {q} is not in lots of {}", u.lot);
                assert_eq!(x % u.strike_step, 0.0, "{key}: strike {x}");
            }
            let said = format!("{} {}", r["why_in"].as_str().unwrap_or(""), r["why_out"].as_str().unwrap_or(""));
            assert!(said.contains(&format!("{} ", u.spoken())), "{key}: {said}");
            assert!(!said.replace(u.spoken(), "").contains("Nifty"), "{key}: {said}");
            if r["status"] != "open" {
                closed += 1;
                assert!(r["net"].as_f64().unwrap().is_finite());
            }
            // BTST v2 is out by 09:30 the next session
            assert!(!(r["piece"] == "btst2" && r["status"] == "open"), "{key}: {r:?}");
        }
    }
    println!("{key}: {opened} trades opened, {closed} closed; decided: {pieces:?}");
    for piece in ["intraday", "btst", "btst2", "multiday"] {
        assert!(pieces.contains(piece), "{key}: no {piece} decision in {pieces:?}");
    }
    assert!(opened > 0 && closed > 0, "{key}: {opened} opened, {closed} closed");
}

/// A book's rows as the Main algo is given them; `list`: the contract list's lot of their expiry.
fn for_main(r: &opening::algo_auto::Row, list: i64) -> Value {
    let mut v = Value::Object(r.clone());
    v["legs"] = serde_json::from_str(r["legs"].as_str().unwrap()).unwrap();
    v["real_lot"] = serde_json::json!(list as f64 / lot_of_row(&v).unwrap() as f64);
    v
}

#[test]
#[ignore = "run by sensex_trades_use_the_lot_of_their_expiry"]
fn sensex_lots() {
    if std::env::var(INDEX).is_err() {
        return;
    }
    let u = underlyings::set_active("sensex").unwrap();
    let expiries = [(2026, 12, 17), (2026, 12, 24), (2026, 12, 31), (2027, 1, 7)].map(|(y, m, d)| NaiveDate::from_ymd_opt(y, m, d).unwrap());
    let all = |lot: i64| expiries.iter().map(|e| (*e, lot)).collect::<HashMap<_, _>>();
    let tuesday = NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
    let rows = |s: &LiveSims| s.rows("1=1", &[]).unwrap();
    let close = |a: f64, b: f64| (a.is_nan() && b.is_nan()) || (a - b).abs() <= 1e-6 * a.abs().max(1.0);
    let num = |r: &opening::algo_auto::Row, k: &str| r[k].as_f64().unwrap_or(f64::NAN);
    let (mut followed, mut held, mut by_expiry, mut changed) = (0, 0, BTreeSet::new(), 0);
    for seed in 1..=6u64 {
        let old = play(u, seed, &|_| HashMap::new());
        let new = play(u, seed, &|_| all(25));
        // a list that says 20 for every expiry changes nothing
        assert_eq!(rows(&old), rows(&play(u, seed, &|_| all(20))));

        // the quantities, the risk and the margin are a real lot's
        for r in rows(&new) {
            let v = for_main(&r, 25);
            assert_eq!(lot_of_row(&v), Some(25), "{r:?}");
            assert!(v["legs"].as_array().unwrap().iter().all(|g| g["q"].as_i64().unwrap() % (25 * r["lots"].as_i64().unwrap()) == 0), "{r:?}");
            let (_, said) = al::alert_trade(&r);
            assert!(v["legs"][0].get("mult").is_some() || said.contains(&format!(" {} × SENSEX", r["lots"])), "{said}");
        }
        // what the models are asked does not move, so Profile 5 takes the same trades, a quarter larger a lot; and the
        // Main algo, which follows it, gets the very same signals from both
        let p5 = |s: &LiveSims| rows(s).into_iter().filter(|r| r["sim"].as_str().unwrap().starts_with("p5")).collect::<Vec<_>>();
        let (a, b) = (p5(&old), p5(&new));
        assert_eq!(a.len(), b.len(), "seed {seed}");
        for (x, y) in a.iter().zip(&b) {
            for k in ["sim", "piece", "name", "side", "entry_ts", "expiry", "status", "exit_ts", "reason"] {
                assert_eq!(x[k], y[k], "{k}: {x:?}\n{y:?}");
            }
            assert!(close(num(x, "pred"), num(y, "pred")), "{x:?}\n{y:?}");
            let a_lot = |r: &opening::algo_auto::Row, k: &str| num(r, k) / r["lots"].as_f64().unwrap();
            for k in ["risk", "margin", "gross"] {
                assert!(close(1.25 * a_lot(x, k), a_lot(y, k)), "{k}: {x:?}\n{y:?}");
            }
            let (s, z) = (Signal::from("sensex", &for_main(x, 25)), Signal::from("sensex", &for_main(y, 25)));
            let (Some(s), Some(z)) = (s, z) else { continue };
            followed += 1;
            assert_eq!(s.legs.iter().map(|l| (l.q, l.key())).collect::<Vec<_>>(), z.legs.iter().map(|l| (l.q, l.key())).collect::<Vec<_>>());
            assert!(close(s.score, z.score) && close(s.risk1, z.risk1) && close(s.margin1, z.margin1) && close(s.target1, z.target1), "{s:?}\n{z:?}");
        }
        changed += (rows(&old).len() != rows(&new).len()) as i32;

        // Monday's trades, opened on 20, run to their end as they were when the list says 25 on Tuesday
        let half = play(u, seed, &|now| if now.date() < tuesday { all(20) } else { all(25) });
        let (was, is) = (rows(&old), rows(&half));
        let monday = |r: &opening::algo_auto::Row| r["entry_ts"].as_i64().unwrap() < tuesday.and_time(t(0, 0)).and_utc().timestamp() - 19_800;
        for r in was.iter().filter(|r| monday(r)) {
            held += (r["status"] == "closed" && r["exit_ts"].as_i64() > r["entry_ts"].as_i64().map(|e| e + 40_000)) as i32;
            assert_eq!(Some(r), is.iter().find(|x| x["id"] == r["id"]));
        }
        assert!(is.iter().filter(|r| !monday(r)).all(|r| lot_of_row(&for_main(r, 25)) == Some(25)));

        // two lots in one list: a trade has its own expiry's, not the next one's
        for (near, later) in [(20, 25), (25, 20)] {
            let two: HashMap<_, _> = expiries.iter().map(|e| (*e, if *e == expiries[0] { near } else { later })).collect();
            for r in rows(&play(u, seed, &|_| two.clone())) {
                let e = dcore::clock::parse_date(r["expiry"].as_str().unwrap()).unwrap();
                assert_eq!(lot_of_row(&for_main(&r, 25)), Some(two[&e]), "{r:?}");
                by_expiry.insert(two[&e]);
            }
        }
    }
    println!("sensex: {followed} signals the same for the Main algo, {held} trades held over the change, lots {by_expiry:?}, {changed} of 6 days with other trades in Profiles 1 to 4 and 6");
    assert!(followed > 5 && held > 0 && by_expiry.len() == 2, "{followed} {held} {by_expiry:?}");
}
