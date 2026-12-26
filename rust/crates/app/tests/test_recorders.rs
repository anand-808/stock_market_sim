//! The prediction log against the live simulator: every scored signal is saved after the books have decided, changes
//! no trade, and the log follows a signal to the result the simulator booked for the same trade.

use std::collections::HashMap;
use std::sync::Arc;

use app::algo_kit::DeskRankKit;
use app::state::DeskOptions;
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime};
use dcore::clock::{localize_naive, Holidays};
use dcore::model::{ChainFrame, ChainRow, Kind};
use dcore::num::{np_cumsum, py_round0};
use dcore::pyrand::NpRng;
use dcore::trained::HistoryBar;
use dcore::Settings;
use misc::npcore::{daily_bars, to_minutes, Bars, Resampled};
use once_cell::sync::Lazy;
use opening::algo_auto::{join_today, Quote};
use opening::algo_live::{self as al, LiveSims};
use opening::option_estimator::{OptionEstimator, StrikePicker, TauClock, TradingClock};
use parking_lot::Mutex;
use recorder::harvest::{self, Desk};
use recorder::predlog;
use rusqlite::{params, Connection};
use serde_json::{json, Value};

mod common;
use common::{at, desk_with, get, TestClock, TmpDir};

fn day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 14).unwrap()
}

fn t(h: u32, m: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, 0).unwrap()
}

fn sessions(n: usize, end: NaiveDate) -> Vec<NaiveDate> {
    let (mut out, mut d) = (vec![], end);
    while out.len() < n {
        if d.weekday().num_days_from_monday() < 5 {
            out.push(d);
        }
        d -= Duration::days(1);
    }
    out.reverse();
    out
}

struct Market {
    rows: Vec<HistoryBar>,
    m1: Bars,
    vix: Bars,
    daily: Resampled,
    est: OptionEstimator,
    clock: TradingClock,
}

/// A made-up market with moves large enough for stops and targets (as test_algo_live.rs, livelier).
static MARKET: Lazy<Market> = Lazy::new(|| {
    let mut rng = NpRng::new(11);
    let days = sessions(330, day() - Duration::days(1));
    let n = days.len();
    let draws = |rng: &mut NpRng, s: f64| (0..n).map(|_| rng.normal(0.0, s)).collect::<Vec<f64>>();
    let c: Vec<f64> = np_cumsum(&draws(&mut rng, 0.009)).iter().map(|x| 24000.0 * x.exp()).collect();
    let o: Vec<f64> = draws(&mut rng, 0.003).iter().zip(&c).map(|(x, c)| c * x.exp()).collect();
    let h: Vec<f64> = o.iter().zip(&c).map(|(a, b)| a.max(*b) * 1.004).collect();
    let lo: Vec<f64> = o.iter().zip(&c).map(|(a, b)| a.min(*b) * 0.996).collect();
    let rows: Vec<HistoryBar> = (0..n)
        .map(|k| HistoryBar { day: dcore::clock::date_iso(days[k]), open: o[k], high: h[k], low: lo[k], close: c[k], vix_close: Some(14.0), source: String::new() })
        .collect();
    let (mut ts, mut px) = (vec![], vec![]);
    let mut level = c[n - 30];
    for d in sessions(30, day()) {
        let start = to_minutes(&d.and_time(t(9, 15)));
        for k in 0..375 {
            level *= rng.normal(0.0, 0.0006).exp();
            ts.push(start + k);
            px.push(level);
        }
    }
    let m1 = Bars::new(ts.clone(), px.clone(), px.iter().map(|x| x * 1.0002).collect(), px.iter().map(|x| x * 0.9998).collect(), px);
    let t5: Vec<i64> = ts.iter().step_by(5).copied().collect();
    let n5 = t5.len();
    let v5 = Bars::new(t5, vec![14.0; n5], vec![14.2; n5], vec![13.8; n5], vec![14.0; n5]);
    let daily = join_today(&daily_bars(&days, o, h, lo, c), &m1);
    Market { rows, m1, vix: v5, daily, est: OptionEstimator::load().expect("the trained option estimator"), clock: TradingClock::with_days(&days) }
});

type Book = HashMap<(NaiveDate, u64, bool), Quote>;

fn chain(mk: &Market, now: NaiveDateTime, spot: f64) -> (Arc<ChainFrame>, Book, Vec<NaiveDate>) {
    let cfg = Settings::default();
    let expiries: Vec<NaiveDate> = (0..4).map(|k| day() + Duration::days(1 + 7 * k)).collect();
    let mut frame = ChainFrame::new(localize_naive(now, &cfg), spot);
    frame.vix = 14.0;
    let mut book = Book::new();
    let centre = py_round0(spot / 50.0) * 50.0;
    for &e in &expiries {
        let tau = mk.clock.tau(now, e);
        for k in -30..=30 {
            let strike = centre + 50.0 * k as f64;
            for call in [true, false] {
                let p = mk.est.price(spot, strike, tau, 14.0, call);
                if p >= 0.5 {
                    let mut r = ChainRow::new(e, strike, if call { Kind::Upper } else { Kind::Lower });
                    (r.ltp, r.bid, r.ask, r.volume) = (p, p * 0.995, p * 1.005, 1000.0);
                    book.insert((e, strike.to_bits(), call), Quote { mid: (r.bid + r.ask) / 2.0, bid: r.bid, ask: r.ask });
                    frame.rows.push(r);
                }
            }
        }
    }
    (Arc::new(frame), book, expiries)
}

fn step(sims: &mut LiveSims, now: NaiveDateTime, frame: &(Arc<ChainFrame>, Book, Vec<NaiveDate>)) -> al::LiveStepOut {
    let (mk, cfg) = (&*MARKET, Settings::default());
    let n = mk.m1.ts.partition_point(|x| *x <= to_minutes(&now));
    let m = &mk.m1;
    let m1 = Bars::new(m.ts[..n].to_vec(), m.o[..n].to_vec(), m.h[..n].to_vec(), m.l[..n].to_vec(), m.c[..n].to_vec());
    let book = frame.1.clone();
    let quote = move |e: NaiveDate, k: f64, c: bool| book.get(&(e, k.to_bits(), c)).copied();
    al::live_step(
        sims,
        &localize_naive(now, &cfg),
        &m1,
        Some(&mk.vix),
        Some(&mk.daily),
        Some(frame.0.clone()),
        &quote,
        Some(&frame.2),
        Some(&mk.est as &dyn StrikePicker),
        Some(&mk.clock as &dyn TauClock),
        &mk.rows,
        &[],
        &[],
        &Holidays::default(),
        &cfg,
    )
    .unwrap()
}

/// The index at the start of the minute: the last finished bar's close.
fn spot_at(now: NaiveDateTime) -> f64 {
    let m = &MARKET.m1;
    m.c[m.ts.partition_point(|x| *x < to_minutes(&now)) - 1]
}

fn new_sims(conn: Connection) -> LiveSims {
    LiveSims::new(Arc::new(Mutex::new(conn)), &Settings::default(), Holidays::default(), Some(Arc::new(DeskRankKit))).unwrap()
}

/// The desk's own database with the day's minutes and, every 5 minutes, the chain.
fn desk_db(path: &std::path::Path) -> Connection {
    let store = store::telemetry::TelemetryStore::open(Some(&path.to_string_lossy()), &Settings::default()).unwrap();
    drop(store);
    let c = Connection::open(path).unwrap();
    c.execute_batch(store::chart_data::SCHEMA).unwrap();
    let m = &MARKET.m1;
    let from = m.ts.partition_point(|x| *x < to_minutes(&day().and_time(t(9, 15))));
    for k in from..m.len() {
        c.execute("INSERT INTO chart_bars VALUES ('NIFTY', ?, ?, ?, ?, ?)", params![m.ts[k] * 60 - al::IST, m.o[k], m.h[k], m.l[k], m.c[k]]).unwrap();
    }
    c
}

fn save_chain(c: &Connection, now: NaiveDateTime, f: &ChainFrame) {
    let ts = localize_naive(now, &Settings::default()).timestamp();
    c.execute("INSERT INTO snapshots (ts, ts_local, kind, spot, row_count) VALUES (?, ?, 'intraday', ?, 1)", params![ts, now.to_string(), f.spot]).unwrap();
    let id = c.last_insert_rowid();
    let mut st = c.prepare_cached("INSERT INTO chain_rows (capture_id, expiry, strike, kind, ltp, bid, ask) VALUES (?, ?, ?, ?, ?, ?, ?)").unwrap();
    for r in &f.rows {
        st.execute(params![id, dcore::clock::date_iso(r.expiry), r.strike, r.kind.value(), r.ltp, r.bid, r.ask]).unwrap();
    }
}

/// Opens each new signal as a trade of one lot, as a book would (`LiveSims::open`), so that the simulator manages
/// it to its end: what the log has to come close to.
fn shadow(c: &Connection) {
    let rows: Vec<Vec<rusqlite::types::Value>> = {
        let seen = "SELECT COUNT(*) FROM live_trades WHERE sim = 'shadow ' || c.id";
        if c.prepare("SELECT 1 FROM live_candidates").is_err() {
            return;
        }
        let mut st = c
            .prepare(&format!(
                "SELECT c.id, c.piece, c.style, c.side, c.inst, c.rule, c.legs, c.ts, c.spot, c.risk, c.pred, c.target_r, c.trail, c.expiry, \
                 c.last_ts, c.atr, c.stop_dist, c.pnl_target, c.costs FROM live_candidates c WHERE ({seen}) = 0"
            ))
            .unwrap();
        let got = st.query_map([], |r| (0..19).map(|i| r.get(i)).collect()).unwrap().map(|r| r.unwrap()).collect();
        got
    };
    for v in rows {
        let num = |i: usize| match &v[i] {
            rusqlite::types::Value::Real(x) => *x,
            rusqlite::types::Value::Integer(x) => *x as f64,
            _ => f64::NAN,
        };
        let text = |i: usize| if let rusqlite::types::Value::Text(t) = &v[i] { t.clone() } else { String::new() };
        let kind = if text(1) == "multiday" { "strategy" } else if text(2) == "neutral" { "neutral" } else { "directional" };
        let legs: Value = serde_json::from_str(&text(6)).unwrap();
        let legs = legs.as_array().unwrap();
        let (spot, side, dist, risk) = (num(8), num(3), num(16), num(9));
        let one = (kind == "directional" && legs.len() == 1).then(|| legs[0]["mid0"].as_f64().unwrap() * if legs[0]["q"].as_f64().unwrap() > 0.0 { 0.5 } else { 2.0 });
        let level = |x: f64| x.is_finite().then_some(x);
        c.execute(
            "INSERT INTO live_trades (sim, piece, style, kind, side, name, signal, legs, lots, entry_ts, spot_in, risk, margin, pred, target_r, \
             trail, expiry, last_ts, checked_ts, mark, status, best, atr, mfe, mae, stop, target, stop_dist, prem_stop, pnl_target, pnl_stop, costs_in) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,1,?9,?10,?11,0,?12,?13,?14,?15,?16,?9 - 60,0,'open',?10,?17,0,0,?18,?19,?20,?21,?22,?23,?24)",
            params![
                format!("shadow {}", num(0) as i64), v[1], v[2], kind, v[3], v[4], v[5], v[6], v[7], v[8], v[9], v[10], v[11],
                if num(12) == 1.0 { 1 } else { 0 }, v[13], v[14], v[15],
                level(spot - side * dist).filter(|_| kind == "directional"),
                level(spot + side * num(11) * dist).filter(|_| kind == "directional"),
                level(dist), one, v[17],
                if kind == "directional" { None } else { Some(-risk) },
                if kind == "strategy" { v[18].clone() } else { rusqlite::types::Value::Null }
            ],
        )
        .unwrap();
    }
}

#[test]
fn the_log_follows_signals_to_the_simulators_own_results() {
    let dir = TmpDir::new("recorders-signals");
    let conn = desk_db(&dir.join("desk.db"));
    let mut sims = new_sims(conn);
    let mut now = day().and_time(t(9, 16));
    while now.time() <= t(15, 28) {
        let frame = chain(&MARKET, now, spot_at(now));
        if now.format("%M").to_string().parse::<u32>().unwrap() % 5 == 0 {
            sims.conn.lock().execute_batch("BEGIN").unwrap();
            save_chain(&sims.conn.lock(), now, &frame.0);
            sims.conn.lock().execute_batch("COMMIT").unwrap();
        }
        step(&mut sims, now, &frame);
        shadow(&sims.conn.lock());
        now += Duration::minutes(1);
    }
    let cfg = Settings::default();
    let conn = sims.conn.lock();
    let after = localize_naive(day().and_time(t(16, 10)), &cfg);
    let desk = Desk::read(&conn, &cfg, "NIFTY", after).unwrap();
    let mut log = predlog::open(&dir.join("recorder")).unwrap();
    let (tally, why) = harvest::all(&desk, &mut log, None, 0);
    assert!(why.is_empty(), "{why:?}");
    let count = |sql: &str| -> i64 { log.query_row(sql, [], |r| r.get(0)).unwrap() };
    let signals = count("SELECT COUNT(*) FROM predictions WHERE target IN ('signal_r', 'choice_r')");
    assert_eq!(signals, conn.query_row("SELECT COUNT(*) FROM live_candidates", [], |r| r.get::<_, i64>(0)).unwrap());
    assert!(signals > 20 && tally.scored > 10, "{signals} signals, {tally:?}");
    // intraday signals are over by the close; none was given up
    assert_eq!(count("SELECT COUNT(*) FROM predictions WHERE status = 'lost'"), 0);
    assert_eq!(count("SELECT COUNT(*) FROM predictions WHERE status = 'open' AND target = 'signal_r' AND json_extract(extra, '$.style') = 'intraday'"), 0);
    // the same trade in a book and in the log: the minutes decide the exit in both, the price differs only by the
    // 5-minute chain and the shape of the book's slippage
    let mut st = conn.prepare("SELECT r, reason, CAST(substr(sim, 8) AS INTEGER), kind, name FROM live_trades WHERE status = 'closed' AND sim LIKE 'shadow %'").unwrap();
    let both: Vec<(f64, String, i64, String, String)> =
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).unwrap().map(|r| r.unwrap()).collect();
    let mut off = vec![];
    let mut same = 0;
    let mut kinds = std::collections::BTreeSet::new();
    for (r, reason, id, kind, name) in &both {
        let (got, how): (Option<f64>, Option<String>) =
            log.query_row("SELECT actual, note FROM predictions WHERE ref = ?", [format!("signal {id}")], |x| Ok((x.get(0)?, x.get(1)?))).unwrap();
        let (got, how) = (got.unwrap_or(f64::NAN), how.unwrap_or_default().replace(' ', "_"));
        println!("signal {id} {kind} {name}: log {got:.3} {how}, book {r:.3} {reason}");
        if !got.is_finite() {
            continue; // a leg fell out of the made-up chain: it waits for a price
        }
        off.push((got - r).abs());
        same += (how == *reason) as usize;
        kinds.insert(kind.clone());
    }
    let n = off.len();
    off.sort_by(f64::total_cmp);
    println!("{n} closed trades: same ending {same}, median difference {:.3}R, nine in ten under {:.3}R", off[n / 2], off[n * 9 / 10]);
    assert!(n >= 30 && kinds.contains("directional"), "{n} closed trades of {kinds:?}");
    assert!(n + 2 >= both.len(), "{n} of {} scored", both.len());
    assert!(same * 10 >= n * 9, "{same} of {n} ended the same way");
    assert!(off[n / 2] < 0.05 && off[n * 9 / 10] < 0.3, "{off:?}");
    // the trades' own predictions, scored with the books' own results
    let wrong = count("SELECT COUNT(*) FROM predictions WHERE target = 'trade_r' AND status = 'scored' AND ABS(error - (value - actual)) > 1e-5");
    assert!(wrong == 0 && count("SELECT COUNT(*) FROM predictions WHERE target = 'trade_r' AND status = 'scored'") > 0);
    // a second run adds and rescores nothing
    let before: String = log.query_row("SELECT group_concat(id || status || COALESCE(actual, '')) FROM predictions", [], |r| r.get(0)).unwrap();
    let (again, _) = harvest::all(&desk, &mut log, None, 0);
    assert_eq!((again.logged, again.scored, again.lost), (0, 0, 0));
    assert_eq!(before, log.query_row("SELECT group_concat(id || status || COALESCE(actual, '')) FROM predictions", [], |r| r.get::<_, String>(0)).unwrap());
}

#[test]
fn saving_the_signals_changes_no_trade() {
    let run = |broken: bool| -> Vec<Value> {
        let c = Connection::open_in_memory().unwrap();
        if broken {
            // something in the way of the table: every insert fails
            c.execute_batch("CREATE VIEW live_candidates AS SELECT 1 AS ts").unwrap();
        }
        let mut sims = new_sims(c);
        for (h, m) in [(9, 21), (10, 16), (10, 31), (11, 1), (15, 21)] {
            let now = day().and_time(t(h, m));
            step(&mut sims, now, &chain(&MARKET, now, spot_at(now)));
        }
        sims.rows("1=1", &[]).unwrap().into_iter().map(Value::Object).collect()
    };
    let (with, without) = (run(false), run(true));
    assert!(!with.is_empty());
    assert_eq!(with, without);
}

#[test]
fn the_desk_gives_out_what_the_recorders_saved() {
    let dir = TmpDir::new("recorders-routes");
    let db = dir.join("desk.db");
    let desk = desk_with(&dir, 1, DeskOptions { skip_broker_restore: true, ..TestClock::new(at(2026, 12, 22, 8, 50)).options() });
    // nothing recorded yet: an answer that says so, never an error
    for what in ["costs", "flow", "participants", "cues", "calendar", "predictions", "prediction_rows", "breakout_plan", "movers"] {
        let v = get(&desk, &format!("/data/recorder/{what}"));
        assert!(v["ready"] == false && v["why"].as_str().unwrap().contains("machine"), "{what}: {v}");
    }
    assert_eq!(get(&desk, "/data/recorder")["here"]["ready"], false);
    let folder = recorder::db::folder(&db.to_string_lossy());
    let mut c = recorder::db::open(&folder).unwrap();
    let now = at(2026, 12, 22, 8, 10);
    recorder::calendar::save_ban(&mut c, NaiveDate::from_ymd_opt(2026, 12, 22).unwrap(), &["SAIL".into(), "KAYNES".into()], &now).unwrap();
    let m = |s: &str, d: u32| recorder::calendar::Meeting { symbol: s.into(), day: NaiveDate::from_ymd_opt(2026, 12, d).unwrap(), purpose: "Results".into() };
    recorder::calendar::save_results(&mut c, "bse", &[m("TCS", 24), m("INFY", 31)], &now, true).unwrap();
    let v = get(&desk, "/data/recorder/calendar?days=5");
    assert_eq!((&v["banned"], &v["results_soon"]), (&json!(["KAYNES", "SAIL"]), &json!(["TCS"])));
    assert_eq!(v["results"][0], json!({"symbol": "TCS", "day": "2026-12-24", "days_away": 2, "sources": ["bse"]}));
    let log = predlog::open(&folder).unwrap();
    for (day, value) in [("2026-12-18", 0.4), ("2026-12-21", -0.2)] {
        let mut p = predlog::Prediction::new(day, "stock_day", "RELIANCE", "move_pct", predlog::Is::Number, value);
        p.sessions = Some(1);
        predlog::log(&log, &p).unwrap();
    }
    let o = &predlog::open_ones(&log, "1", &[]).unwrap()[0];
    predlog::score(&log, o, 1.0, None, "2026-12-21T16:10:00+05:30").unwrap();
    let v = get(&desk, "/data/recorder/predictions?instrument=reliance");
    let one = &v["models"][0];
    assert_eq!((one["predictions"].as_i64(), one["open"].as_i64(), one["scored"]["mae"].as_f64()), (Some(2), Some(1), Some(0.6)));
    let v = get(&desk, "/data/recorder/prediction_rows?model=stock_day&status=open");
    assert_eq!((v["rows"].as_array().unwrap().len(), &v["rows"][0]["day"]), (1, &json!("2026-12-21")));
}

#[test]
fn every_model_has_its_card_on_the_desk() {
    let dir = TmpDir::new("model-cards");
    let desk = desk_with(&dir, 1, DeskOptions { skip_broker_restore: true, ..TestClock::new(at(2026, 12, 22, 8, 50)).options() });
    let folder = recorder::db::folder(&dir.join("desk.db").to_string_lossy());
    // before the recorders have run: every model, on the scores built from past data
    let list = get(&desk, "/data/models/list");
    let all = list["models"].as_array().unwrap().clone();
    assert!(all.len() >= 14);
    for m in &all {
        let one = get(&desk, &format!("/data/models/one?key={}", m["key"].as_str().unwrap()));
        assert_eq!(one["name"], m["name"]);
        assert!(!one["indices"].as_array().unwrap().is_empty(), "{}", m["key"]);
    }
    assert_eq!(get(&desk, "/data/models/says")["says"], json!([]));
    assert!(common::refused(&desk, "GET", "/data/models/one?key=nothing", None).1.contains("no such model"));
    assert!(common::refused(&desk, "GET", "/data/models/one", None).1.contains("key is needed"));
    assert!(common::refused(&desk, "GET", "/data/models/other", None).1.contains("no such model data"));

    // a weekly check moves a card
    let log = predlog::open(&folder).unwrap();
    for (k, day) in sessions(130, NaiveDate::from_ymd_opt(2026, 12, 18).unwrap()).into_iter().enumerate() {
        let day = dcore::clock::date_iso(day);
        let mut p = predlog::Prediction::new(&day, "gap", "NIFTY", "gap_pct", predlog::Is::Number, 0.05);
        (p.lo, p.hi, p.band, p.version) = (-0.6, 0.7, 0.9, "2026-12-10".into());
        predlog::log(&log, &p).unwrap();
        let o = predlog::open_ones(&log, "target = 'gap_pct'", &[]).unwrap();
        predlog::score(&log, &o[0], if k % 2 == 0 { 0.1 } else { 1.4 }, None, &day).unwrap();
    }
    let now = localize_naive(NaiveDate::from_ymd_opt(2026, 12, 19).unwrap().and_time(t(7, 30)), &Settings::default());
    recorder::models::check_all(&folder, &now).unwrap().unwrap();
    let list = get(&desk, "/data/models/list");
    let gap = list["models"].as_array().unwrap().iter().find(|m| m["key"] == "gap").unwrap().clone();
    assert_eq!((gap["state"].as_str(), gap["score"]["text"].as_str()), (Some("watch"), Some("50%")));
    let one = get(&desk, "/data/models/one?key=gap");
    assert_eq!(one["checks"].as_array().unwrap().len(), 1, "{}", one["checks"]);
    assert_eq!(get(&desk, "/data/models/here")["checks"].as_array().unwrap().len(), 1);
}
