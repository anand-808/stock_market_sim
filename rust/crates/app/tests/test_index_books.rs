//! Profiles 1 to 5 on the other traded indices: each index's own trained models decide and trade through a made-up
//! afternoon and the next morning. The index is fixed for a process, so every index runs in one of its own.

use std::collections::{BTreeSet, HashMap};
use std::process::Command;
use std::sync::Arc;

use app::algo_kit::DeskRankKit;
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
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["one_index", "--exact", "--ignored", "--nocapture"])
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

fn t(h: u32, m: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, 0).unwrap()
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
    let (mut pieces, mut opened, mut closed) = (BTreeSet::new(), 0, 0);
    for seed in 1..=6u64 {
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
            al::live_step(
                &mut sims, &localize_naive(now, &cfg), &seen, Some(&vix), Some(&daily), Some(Arc::new(frame)), &quote, Some(&expiries),
                Some(&est as &dyn StrikePicker), Some(&clock as &dyn TauClock), &rows, &[], &[], &Holidays::default(), &cfg,
            )
            .unwrap();
        }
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
