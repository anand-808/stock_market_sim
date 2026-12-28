//! tests/test_algo_live.py: the profiles' live simulators (algo_live) on made-up bars and a made-up chain priced
//! by the estimator. (test_live_engine_needs_no_pandas has no Rust counterpart: there is no pandas to import.)

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use app::algo_kit::DeskRankKit;
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime};
use dcore::clock::{combine, localize_naive, Holidays};
use dcore::model::{ChainFrame, ChainRow, Kind};
use dcore::num::{np_cumsum, py_round0};
use dcore::pyrand::NpRng;
use dcore::trained::HistoryBar;
use dcore::Settings;
use misc::npcore::{daily_bars, to_minutes, Bars, Resampled};
use once_cell::sync::Lazy;
use opening::algo_auto::{join_today, Quote};
use opening::algo_live::{self as al, Cand, Ctx, LiveSims, Models, Scorer, Sim};
use opening::option_estimator::{OptionEstimator, StrikePicker, TauClock, TradingClock};
use parking_lot::Mutex;
use rusqlite::Connection;
use serde_json::{json, Value};

/// a Monday; weekly expiry on Tuesdays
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

static MARKET: Lazy<Market> = Lazy::new(|| {
    let mut rng = NpRng::new(5);
    let days = sessions(330, day() - Duration::days(1));
    let n = days.len();
    let draws = |rng: &mut NpRng, s: f64| (0..n).map(|_| rng.normal(0.0, s)).collect::<Vec<f64>>();
    let c: Vec<f64> = np_cumsum(&draws(&mut rng, 0.009)).iter().map(|x| 24000.0 * x.exp()).collect();
    let o: Vec<f64> = draws(&mut rng, 0.003).iter().zip(&c).map(|(x, c)| c * x.exp()).collect();
    let h: Vec<f64> = o.iter().zip(&c).map(|(a, b)| a.max(*b) * 1.004).collect();
    let lo: Vec<f64> = o.iter().zip(&c).map(|(a, b)| a.min(*b) * 0.996).collect();
    let vix: Vec<f64> = np_cumsum(&draws(&mut rng, 0.3)).iter().map(|x| 13.0 + x.abs() % 6.0).collect();
    let rows: Vec<HistoryBar> = (0..n)
        .map(|k| HistoryBar {
            day: dcore::clock::date_iso(days[k]),
            open: o[k],
            high: h[k],
            low: lo[k],
            close: c[k],
            vix_close: Some(vix[k]),
            source: String::new(),
        })
        .collect();
    let (mut ts, mut px) = (vec![], vec![]);
    let mut level = c[n - 30];
    for d in sessions(30, day()) {
        let start = to_minutes(&d.and_time(t(9, 15)));
        for k in 0..375 {
            level *= rng.normal(0.0, 0.0004).exp();
            ts.push(start + k);
            px.push(level);
        }
    }
    let m1 = Bars::new(ts.clone(), px.clone(), px.iter().map(|x| x * 1.0002).collect(), px.iter().map(|x| x * 0.9998).collect(), px);
    let t5: Vec<i64> = ts.iter().step_by(5).copied().collect();
    let n5 = t5.len();
    let v5 = Bars::new(t5, vec![14.0; n5], vec![14.2; n5], vec![13.8; n5], vec![14.0; n5]);
    let daily = join_today(&daily_bars(&days, o, h, lo, c), &m1);
    Market {
        rows,
        m1,
        vix: v5,
        daily,
        est: OptionEstimator::load().expect("the trained option estimator"),
        clock: TradingClock::with_days(&days),
    }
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
        let mut strike = centre - 2000.0;
        while strike < centre + 2050.0 {
            for call in [true, false] {
                let p = mk.est.price(spot, strike, tau, 14.0, call);
                if p >= 0.5 {
                    let mut r = ChainRow::new(e, strike, if call { Kind::Upper } else { Kind::Lower });
                    r.ltp = p;
                    r.bid = p * 0.995;
                    r.ask = p * 1.005;
                    r.volume = 1000.0;
                    book.insert((e, strike.to_bits(), call), Quote { mid: (r.bid + r.ask) / 2.0, bid: r.bid, ask: r.ask });
                    frame.rows.push(r);
                }
            }
            strike += 50.0;
        }
    }
    (Arc::new(frame), book, expiries)
}

fn cut(m1: &Bars, now: NaiveDateTime) -> Bars {
    let n = m1.ts.partition_point(|x| *x <= to_minutes(&now));
    Bars::new(m1.ts[..n].to_vec(), m1.o[..n].to_vec(), m1.h[..n].to_vec(), m1.l[..n].to_vec(), m1.c[..n].to_vec())
}

fn new_sims() -> LiveSims {
    let conn = Arc::new(Mutex::new(Connection::open_in_memory().unwrap()));
    LiveSims::new(conn, &Settings::default(), Holidays::default(), Some(Arc::new(DeskRankKit))).unwrap()
}

fn step(mk: &Market, sims: &mut LiveSims, now: NaiveDateTime) -> al::LiveStepOut {
    let cfg = Settings::default();
    let m1 = cut(&mk.m1, now);
    let (frame, book, expiries) = chain(mk, now, m1.c[m1.len() - 1]);
    let quote = move |e: NaiveDate, k: f64, c: bool| book.get(&(e, k.to_bits(), c)).copied();
    al::live_step(
        sims,
        &localize_naive(now, &cfg),
        &m1,
        Some(&mk.vix),
        Some(&mk.daily),
        Some(frame),
        &quote,
        Some(&expiries),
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

fn legs(r: &al::LiveStepOut) -> usize {
    r.opened.len()
}

fn leg_list(row: &serde_json::Map<String, Value>) -> Vec<Value> {
    serde_json::from_str::<Value>(row["legs"].as_str().unwrap()).unwrap().as_array().unwrap().clone()
}

fn test_sim() -> Sim {
    Sim { id: "t".into(), profile: 0, name: "t".into(), pieces: Default::default(), per_day: None, md_open: None, user_limits: false }
}

/// A bought at-the-money call on the first expiry at 10:00, its stop 40 points below.
fn open_test_call(mk: &Market, sims: &LiveSims) -> (serde_json::Map<String, Value>, f64) {
    let cfg = Settings::default();
    let now = day().and_time(t(10, 0));
    let m1 = cut(&mk.m1, now);
    let spot = m1.c[m1.len() - 1];
    let (frame, book, expiries) = chain(mk, now, spot);
    let quote = move |e: NaiveDate, k: f64, c: bool| book.get(&(e, k.to_bits(), c)).copied();
    let hol = Holidays::default();
    let ctx = Ctx::new(
        localize_naive(now, &cfg),
        Some(&m1),
        None,
        m1.len() - 1,
        spot,
        &quote,
        Some(&expiries),
        Some(frame),
        Some(&mk.est),
        Some(&mk.clock),
        None,
        &mk.rows,
        &[],
        &hol,
        &cfg,
        &[],
    );
    let (e, tau) = ctx.expiry(1.0).unwrap();
    let mut v = al::directional_variants(&ctx, 1, 40.0, e, tau)
        .into_iter()
        .find(|x| x.inst == "buy" && x.trail == Some(false))
        .unwrap();
    v.pred = 0.3;
    let c = Cand {
        rule: "test".into(),
        side: 1,
        style: "intraday".into(),
        stop_atr: 1.0,
        atr: 40.0,
        piece: "intraday",
        variants: vec![],
        last_ts: ctx.at(day(), t(15, 15)),
        slot: None,
    };
    let pos = sims.open(&test_sim(), &c, &v, 1, &ctx, "", 0).unwrap();
    (pos, spot)
}

#[test]
fn test_profiles_and_books() {
    let ids: Vec<String> = al::sims().into_iter().map(|s| s.id).collect();
    let plain: Vec<&str> = ids.iter().filter(|i| !i.contains('v')).map(|s| s.as_str()).collect();
    // Profile 6 (the chart model's filter) runs on Nifty, which has a chart model
    assert_eq!(plain, ["p1", "p2", "p3", "p4", "p5i", "p5b", "p5m", "p5d", "p5s", "p5n", "p6"]);
    let v2: BTreeSet<&str> = ids.iter().filter(|i| i.contains('v')).map(|s| s.as_str()).collect();
    assert_eq!(v2, ["p5v", "p2v2", "p3v2", "p4v2", "p6v2"].into_iter().collect()); // BTST v2 beside them
    for s in al::sims() {
        assert!(!al::rules_text(&s).is_empty());
    }
}

#[test]
fn test_steps_take_and_manage_trades() {
    let mk = &*MARKET;
    let mut sims = new_sims();
    // 09:21: the multi-day model's first slot; 15:21: the daily rules, the BTST model, condor / butterfly
    for now in [day().and_time(t(9, 21)), day().and_time(t(15, 21))] {
        step(mk, &mut sims, now);
    }
    let pieces: BTreeSet<String> = {
        let c = sims.conn.lock();
        let mut st = c.prepare("SELECT piece FROM live_decisions").unwrap();
        let got = st.query_map([], |r| r.get::<_, String>(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        got
    };
    assert!(pieces.contains("multiday") && pieces.contains("btst"), "{pieces:?}");
    let trades = sims.rows("1=1", &[]).unwrap();
    let of = |sid: &str| trades.iter().filter(|r| r["sim"] == sid).collect::<Vec<_>>();
    // every book keeps to its own kind of trade
    for r in of("p5s") {
        let g = leg_list(r);
        assert!(g.len() == 1 && g[0]["q"].as_i64().unwrap() < 0);
    }
    for r in of("p5n") {
        let g = leg_list(r);
        assert!(g.len() == 1 && g[0]["q"].as_i64().unwrap() > 0);
    }
    for (sid, piece) in [("p5b", "btst"), ("p5m", "multiday"), ("p5i", "intraday"), ("p5d", "intraday")] {
        for r in of(sid) {
            assert_eq!(r["piece"], piece);
        }
    }
    for sid in ["p2", "p3", "p4"] {
        let s = al::sims().into_iter().find(|x| x.id == sid).unwrap();
        assert!(of(sid).len() as i64 <= s.per_day.unwrap());
    }
    // Margin stays within the book's capital, except in Profile 5's independent books, which are never held back
    // by margin or capital (each sizes at 2% of its own Rs 2.5 lakh, at least one lot).
    let independent: Vec<String> = al::sims().into_iter().filter(|s| al::is_independent(s)).map(|s| s.id.clone()).collect();
    assert!(!independent.is_empty());
    for r in &trades {
        assert!(r["lots"].as_i64().unwrap() >= 1);
        let sid = r["sim"].as_str().or_else(|| r["sim_id"].as_str()).unwrap_or("");
        if !independent.iter().any(|i| i == sid) {
            assert!(r["margin"].as_f64().unwrap() <= al::CAPITAL + 1e-6, "{r:?}");
        }
    }
    // the page
    let view = sims.view(day()).unwrap();
    let books = view["sims"].as_array().unwrap();
    assert_eq!(books.len(), al::sims().len());
    assert!(books.iter().all(|s| s.get("rules").is_some()));
}

#[test]
fn test_directional_stop_and_time_exit() {
    let mk = &*MARKET;
    let cfg = Settings::default();
    let sims = new_sims();
    let (pos, spot) = open_test_call(mk, &sims);
    assert!((pos["stop"].as_f64().unwrap() - (spot - 40.0)).abs() < 1e-6);
    // the next minutes: Nifty falls through the stop
    let later = day().and_time(t(10, 5));
    let m2 = cut(&mk.m1, later);
    let mut low = m2.l.clone();
    let n = low.len();
    for x in low[n - 3..].iter_mut() {
        *x = spot - 100.0;
    }
    let m2 = Bars::new(m2.ts.clone(), m2.o.clone(), m2.h.clone(), low, m2.c.clone());
    let (frame, book, expiries) = chain(mk, later, m2.c[n - 1]);
    let quote = move |e: NaiveDate, k: f64, c: bool| book.get(&(e, k.to_bits(), c)).copied();
    let hol = Holidays::default();
    let ctx2 = Ctx::new(
        localize_naive(later, &cfg),
        Some(&m2),
        None,
        n - 1,
        m2.c[n - 1],
        &quote,
        Some(&expiries),
        Some(frame),
        Some(&mk.est),
        Some(&mk.clock),
        None,
        &mk.rows,
        &[],
        &hol,
        &cfg,
        &[],
    );
    let id = pos["id"].clone();
    let row = sims.rows("id = ?", std::slice::from_ref(&id)).unwrap().remove(0);
    let got = sims.manage(&row, &ctx2).unwrap().expect("closed");
    assert_eq!(got["reason"], "stop");
    let row = sims.rows("id = ?", &[id]).unwrap().remove(0);
    assert!(row["status"] == "closed" && row["costs"].as_f64().unwrap() > 0.0);

    // fill tracking: the bought call's entry and its stop exit, each against the chain's bid and ask
    let fills = dcore::fills::load(&sims.conn.lock(), Some("t"), None).unwrap();
    assert_eq!(fills.len(), 2, "{fills:?}");
    let (entry, exit) = (&fills[0], &fills[1]);
    let leg = &leg_list(&row)[0];
    assert_eq!((entry.phase.as_str(), entry.side, entry.source.as_str()), ("entry", 1, "paper"));
    assert_eq!(entry.trade, row["id"].to_string());
    assert_eq!(entry.qty, leg["q"].as_i64().unwrap());
    assert!((entry.expected - leg["mid0"].as_f64().unwrap()).abs() < 1e-9);
    assert!((entry.filled - leg["in"].as_f64().unwrap()).abs() < 1e-9);
    assert!(entry.slip() > 0.0 && (entry.slip() - entry.model_slip).abs() < 1e-9); // the model's slippage, paid
    assert!(entry.ask > entry.bid && (entry.touch() - entry.ask).abs() < 1e-12);
    assert!((entry.touch_slip() - (entry.ask - entry.mid)).abs() < 1e-9);
    assert_eq!((exit.phase.as_str(), exit.side, exit.reason.as_str(), exit.stop), ("exit", -1, "stop", true));
    assert!((exit.filled - leg["out"].as_f64().unwrap()).abs() < 1e-9);
    assert!(exit.filled < exit.expected); // a stop sold below the mid
    assert!((exit.touch() - exit.bid).abs() < 1e-12);
    let s = dcore::fills::summary(&fills);
    assert_eq!(s["all"]["n"], 2);
    assert_eq!(s["all"]["with_quote"], 2);
}

#[test]
fn test_report_has_every_trade_detail() {
    let mk = &*MARKET;
    let mut sims = new_sims();
    for (h, m) in [(9, 21), (11, 1), (13, 1), (14, 30), (15, 21), (15, 27), (15, 28)] {
        step(mk, &mut sims, day().and_time(t(h, m)));
    }
    let iso = dcore::clock::date_iso(day());
    let mut events = serde_json::Map::new();
    events.insert(iso.clone(), json!(["Test event"]));
    let rep = sims.report("p5m", &events, day()).unwrap();
    assert_eq!(rep["sessions"], json!([iso]));
    assert_eq!(rep["events"], json!({iso.clone(): ["Test event"]}));
    assert!(!rep["decisions"][&iso].as_array().unwrap().is_empty());
    assert_eq!(rep["books"].as_array().unwrap().len(), al::sims().len());
    for tr in rep["trades"].as_array().unwrap() {
        assert!(!tr["why_in"].as_str().unwrap().is_empty() && !tr["legs"].as_array().unwrap().is_empty());
        assert!(tr["choices"].as_i64().unwrap() >= 1 && tr["day"] == json!(iso));
        if tr["status"] == "closed" {
            assert!(!tr["why_out"].as_str().unwrap().is_empty());
            assert!(tr["legs"].as_array().unwrap().iter().all(|g| !g["out"].is_null()));
            assert!(tr["mae"].as_f64().unwrap() <= tr["gross"].as_f64().unwrap().min(0.0) + 1e-6);
        }
    }
    let err = sims.report("nope", &serde_json::Map::new(), day()).unwrap_err();
    assert_eq!(err.kind, "ValueError");
}

#[test]
fn test_every_book_uses_the_current_lot() {
    let mk = &*MARKET;
    let mut sims = new_sims();
    let mut opened = 0;
    for (h, m) in [(9, 21), (15, 21), (15, 27)] {
        opened += legs(&step(mk, &mut sims, day().and_time(t(h, m))));
    }
    let rows = sims.rows("1=1", &[]).unwrap();
    assert!(!rows.is_empty() && opened == rows.len());
    for r in &rows {
        for g in leg_list(r) {
            assert_eq!(g["q"].as_i64().unwrap().abs() % al::lot(), 0, "{} {g}", r["name"]);
        }
    }
}

#[test]
fn test_half_minute_exit_check() {
    let mk = &*MARKET;
    let cfg = Settings::default();
    let sims = new_sims();
    let (pos, spot) = open_test_call(mk, &sims);
    let half = day().and_time(NaiveTime::from_hms_opt(10, 0, 30).unwrap());
    let hol = Holidays::default();
    let check = |px: f64| {
        let (frame, book, _) = chain(mk, half, px);
        let quote = move |e: NaiveDate, k: f64, c: bool| book.get(&(e, k.to_bits(), c)).copied();
        al::exit_check(&sims, &localize_naive(half, &cfg), px, Some(frame), &quote, Some(&mk.est), Some(&mk.clock), &hol, &cfg).unwrap()
    };
    let id = pos["id"].clone();
    assert!(check(spot - 10.0).is_empty()); // inside the stop: stays open
    assert_eq!(sims.rows("id = ?", std::slice::from_ref(&id)).unwrap()[0]["status"], "open");
    let got = check(spot - 60.0); // through the stop between two candles
    assert!(got.len() == 1 && got[0]["reason"] == "stop");
    let row = sims.rows("id = ?", &[id]).unwrap().remove(0);
    assert!(row["status"] == "closed" && row["why_out"].as_str().unwrap().contains("half-minute check"));
    assert!(row["net"].as_f64().unwrap() < 0.0);
}

/// Stands in for the exported BTST v2 network: expects a profit from every choice, most from the least risk.
struct FakeV2(Vec<String>);

impl Scorer for FakeV2 {
    fn features(&self) -> &[String] {
        &self.0
    }
    fn predict(&self, x: &[f64]) -> Vec<f64> {
        let w = self.0.len();
        assert!(x.len().is_multiple_of(w) && x.iter().all(|v| v.is_finite()));
        x.chunks(w).map(|r| 0.5 - 0.01 * r[w - 1]).collect()
    }
}

#[test]
fn test_btst_v2_books() {
    let mk = &*MARKET;
    let mut sims = new_sims();
    let mut models = Models::new(Some(Arc::new(DeskRankKit)));
    let feats = ["side", "day_move", "v2_lh_ret", "v2_lh_ret_s", "v2_room_dist", "slot_1500", "slot_1525", "risk_pct"];
    models.btst2 = Some(Arc::new(FakeV2(feats.iter().map(|s| s.to_string()).collect())));
    sims.models = Some(models);
    let v2rows = |sims: &LiveSims| sims.rows("piece = 'btst2'", &[]).unwrap();
    step(mk, &mut sims, day().and_time(t(15, 0))); // the 14:59 bar: not a v2 slot
    assert!(v2rows(&sims).is_empty());
    step(mk, &mut sims, day().and_time(t(15, 1))); // the 15:00 bar
    let v2 = v2rows(&sims);
    let books: BTreeSet<&str> = v2.iter().map(|r| r["sim"].as_str().unwrap()).collect();
    assert!(["p5v", "p2v2", "p4v2"].iter().all(|s| books.contains(s)), "{books:?}");
    let out_by = combine(day() + Duration::days(1), t(9, 30), &Settings::default()).timestamp();
    for r in &v2 {
        assert!(r["style"] == "btst_am" && r["last_ts"].as_i64() == Some(out_by));
        assert!(r["why_in"].as_str().unwrap().contains("BTST v2 model"));
    }
    step(mk, &mut sims, day().and_time(t(15, 16)));
    let again = v2rows(&sims);
    let count = |s: &str| again.iter().filter(|r| r["sim"] == s).count();
    assert_eq!(count("p2v2"), 1); // one BTST a day in a profile's book
    assert!(count("p5v") >= 2); // Profile 5: no count rules
    assert!(!again.iter().any(|r| r["sim"] == "p2" || r["sim"] == "p4"));
}

/// Keeps the overnight readings BTST v2 was asked with.
struct Overnight(Vec<String>, Mutex<Vec<Vec<f64>>>);

impl Scorer for Overnight {
    fn features(&self) -> &[String] {
        &self.0
    }
    fn predict(&self, x: &[f64]) -> Vec<f64> {
        let w = self.0.len();
        self.1.lock().push(x[..w].to_vec());
        vec![-1.0; x.len() / w]
    }
}

#[test]
fn btst_v2_reads_the_closes_since_its_training() {
    let mk = &*MARKET;
    let dir = watch_dir("closes");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(dcore::trained::WORLD_CLOSES);
    let model = Arc::new(Overnight(["v2_us_ret1", "v2_us_vix", "v2_nk_ret1"].map(String::from).to_vec(), Default::default()));
    let mut sims = new_sims();
    let mut models = Models::new(Some(Arc::new(DeskRankKit)));
    models.btst2 = Some(model.clone());
    models.closes_dir = Some(dir.clone());
    sims.models = Some(models);
    let before = "day,spx,ndx,us_vix,nikkei\n2026-12-10,7000,26000,18,60000\n2026-12-11,7070,26000,19,60000\n";
    std::fs::write(&file, before).unwrap();
    step(mk, &mut sims, day().and_time(t(15, 1)));
    // Tokyo's close of the day comes in between: the next look has it
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(&file, format!("{before}2026-12-14,,,,61200\n")).unwrap();
    step(mk, &mut sims, day().and_time(t(15, 16)));
    let seen = model.1.lock().clone();
    std::fs::remove_dir_all(&dir).unwrap();
    let (first, last) = (&seen[0], seen.last().unwrap());
    assert!((first[0] - 0.01).abs() < 1e-9 && first[1] == 19.0 && first[2] == 0.0, "{first:?}");
    assert!((last[0] - 0.01).abs() < 1e-9 && (last[2] - 0.02).abs() < 1e-9, "{last:?}");
    assert!(!sims.models.as_ref().unwrap().no_overnight);
}

#[test]
fn after_the_last_order_open_trades_are_valued_and_nothing_else() {
    let mk = &*MARKET;
    let cfg = Settings::default();
    let sims = new_sims();
    let (pos, spot) = open_test_call(mk, &sims);
    let now = localize_naive(day().and_time(t(15, 40)), &cfg);
    let value = |px: f64, today: NaiveDate| {
        let (frame, book, _) = chain(mk, day().and_time(t(15, 40)), px);
        let quote = move |e: NaiveDate, k: f64, c: bool| book.get(&(e, k.to_bits(), c)).copied();
        let hol = Holidays::default();
        let mut ctx = Ctx::new(now, None, None, 0, px, &quote, None, Some(frame), Some(&mk.est), Some(&mk.clock), None, &[], &[], &hol, &cfg, &[]);
        ctx.today = today;
        sims.revalue(&ctx).unwrap()
    };
    let row = || sims.rows("id = ?", &[pos["id"].clone()]).unwrap().remove(0);
    let before = row();
    assert_eq!(value(spot - 200.0, day()), 1); // far through its stop
    let after = row();
    assert!(after["status"] == "open" && after["mark"].as_f64().unwrap() < before["mark"].as_f64().unwrap_or(f64::MAX) - 50.0, "{after:?}");
    for (k, v) in &before {
        assert!(["mark", "legs", "priced_ts"].contains(&k.as_str()) || after[k] == *v, "{k}: {v} became {}", after[k]);
    }
    // the option's own price and the time of the look are kept with it, and nothing else of the leg changes
    assert_eq!(after["priced_ts"], json!(now.timestamp()));
    let leg = |r: &serde_json::Map<String, Value>| serde_json::from_str::<Value>(r["legs"].as_str().unwrap()).unwrap()[0].as_object().unwrap().clone();
    let (mut a, b) = (leg(&after), leg(&before));
    assert!(a.remove("now").is_some_and(|x| x.as_f64().unwrap() > 0.0));
    assert!(b.iter().filter(|x| x.0 != "now").all(|(k, v)| a[k] == *v), "{a:?} {b:?}");
    // an option of the day itself has no price after 15:30: it keeps the last one
    assert_eq!(value(spot + 200.0, day() + Duration::days(1)), 0);
    assert_eq!(row()["mark"], after["mark"]);
}

#[test]
fn test_profile_5_books_are_independent() {
    // every Profile 5 book sizes on its own capital, with no margin or capital checks and nothing shared
    let sims = al::sims();
    let p5: Vec<_> = sims.iter().filter(|s| s.profile == 5).collect();
    assert!(!p5.is_empty());
    for s in &p5 {
        assert!(al::is_independent(s), "{} should be independent", s.id);
        assert!(al::rules_text(s).contains("independent book"), "{}", al::rules_text(s));
    }
    // the other profiles keep their limits
    for s in sims.iter().filter(|s| s.profile != 5) {
        assert!(!al::is_independent(s), "{} should keep its limits", s.id);
    }
}

/// A sold strangle (65 each side at 33 and 35) like the one of 14 Dec 2026, held to the first expiry.
fn open_strangle(mk: &Market, sims: &LiveSims) -> serde_json::Map<String, Value> {
    let (pos, _) = open_test_call(mk, sims);
    let e = dcore::clock::date_iso(day() + Duration::days(1));
    let legs = json!([
        {"q": -65, "k": "CE", "x": 26200.0, "e": e, "in": 33.0, "mid0": 33.0, "mult": 65},
        {"q": -65, "k": "PE", "x": 25700.0, "e": e, "in": 35.0, "mid0": 35.0, "mult": 65}
    ]);
    let last = combine(day() + Duration::days(1), al::close_step(), &Settings::default()).timestamp();
    sims.conn
        .lock()
        .execute(
            "UPDATE live_trades SET kind = 'strategy', piece = 'multiday', style = 'multiday', legs = ?, expiry = ?, \
             risk = 1625, pnl_stop = -1625, pnl_target = 3250, prem_stop = NULL, costs_in = 100, last_ts = ? WHERE id = ?",
            rusqlite::params![legs.to_string(), e, last, pos["id"].as_i64().unwrap()],
        )
        .unwrap();
    sims.rows("id = ?", &[pos["id"].clone()]).unwrap().remove(0)
}

/// The open trades checked at `now` with the call at `ce` and the put at `pe`: every half minute or the minute step.
fn check_at(mk: &Market, sims: &LiveSims, now: NaiveDateTime, ce: f64, pe: f64, minute: bool) -> Option<serde_json::Map<String, Value>> {
    let cfg = Settings::default();
    let hol = Holidays::default();
    let quote = move |_: NaiveDate, _: f64, c: bool| {
        let p = if c { ce } else { pe };
        Some(Quote { mid: p, bid: p, ask: p })
    };
    if !minute {
        return al::exit_check(sims, &localize_naive(now, &cfg), 25950.0, None, &quote, Some(&mk.est), Some(&mk.clock), &hol, &cfg)
            .unwrap()
            .pop();
    }
    let m1 = cut(&mk.m1, now);
    let ctx = Ctx::new(
        localize_naive(now, &cfg), Some(&m1), None, m1.len() - 1, 25950.0, &quote, None, None, Some(&mk.est), Some(&mk.clock), None,
        &mk.rows, &[], &hol, &cfg, &[],
    );
    let row = sims.rows("status = 'open'", &[]).unwrap().pop()?;
    sims.manage(&row, &ctx).unwrap()
}

#[test]
fn test_multiday_takes_its_profit_target_during_the_day() {
    let mk = &*MARKET;
    for minute in [false, true] {
        let sims = new_sims();
        let pos = open_strangle(mk, &sims);
        let at = day().and_time(t(11, 0));
        assert!(check_at(mk, &sims, at, 10.0, 9.0, minute).is_none()); // Rs 3,185: not yet
        let got = check_at(mk, &sims, at, 9.0, 8.0, minute).expect("out at the target"); // Rs 3,315
        assert_eq!(got["reason"], "target");
        let row = sims.rows("id = ?", &[pos["id"].clone()]).unwrap().remove(0);
        assert!((row["gross"].as_f64().unwrap() - 3315.0).abs() < 1e-6 && (row["net"].as_f64().unwrap() - 3215.0).abs() < 1e-6);
        assert!(row["why_out"].as_str().unwrap().contains("reached its target of Rs 3,250"));
    }
}

#[test]
fn test_time_exit_only_when_neither_level_was_reached() {
    let mk = &*MARKET;
    let sims = new_sims();
    open_strangle(mk, &sims);
    let tue = day() + Duration::days(1);
    assert!(check_at(mk, &sims, tue.and_time(t(15, 26)), 20.0, 15.0, true).is_none());
    let got = check_at(mk, &sims, tue.and_time(t(15, 27)), 20.0, 15.0, true).expect("out at the close");
    assert_eq!(got["reason"], "expiry");
    assert!((got["net"].as_f64().unwrap() - (33.0 * 65.0 - 100.0)).abs() < 1e-6); // at the mids, not at zero
}

#[test]
fn test_no_option_is_held_below_one_rupee() {
    let mk = &*MARKET;
    for minute in [false, true] {
        let sims = new_sims();
        let pos = open_strangle(mk, &sims);
        // a target out of reach, so only the Rs 1 rule can close it
        sims.conn.lock().execute("UPDATE live_trades SET pnl_target = 4400", []).unwrap();
        let at = day().and_time(t(11, 0));
        assert!(check_at(mk, &sims, at, 0.4, 6.0, minute).is_none()); // one side still has value: the basket goes on
        let got = check_at(mk, &sims, at, 0.4, 1.0, minute).expect("out at Rs 1");
        assert_eq!(got["reason"], "one_rupee");
        let row = sims.rows("id = ?", &[pos["id"].clone()]).unwrap().remove(0);
        assert!(leg_list(&row).iter().all(|g| g["out"].as_f64().unwrap() == 1.0)); // never booked below Rs 1
        assert!((row["gross"].as_f64().unwrap() - 66.0 * 65.0).abs() < 1e-6);
    }
}

#[test]
fn test_one_btst_lot_may_risk_three_percent() {
    let mk = &*MARKET;
    // the book's own sizing, with the day rules off; then with the placeholder day rules on
    let dir = std::env::temp_dir().join(format!("btst_three_percent_{}", std::process::id()));
    let off = dir.join("off");
    let on = dir.join("on");
    misc::day_rules::save(&off, &misc::day_rules::DayRules { enabled: false, ..Default::default() }).unwrap();
    let book_as = |risk: f64, rules: &std::path::Path, profile: i64| {
        let mut sims = new_sims();
        sims.shared_dir = Some(rules.to_path_buf());
        let mut models = Models::new(Some(Arc::new(DeskRankKit)));
        models.btst2 = Some(Arc::new(FakeV2(["side", "risk_pct"].iter().map(|s| s.to_string()).collect())));
        sims.models = Some(models);
        let cfg = Settings::default();
        let now = day().and_time(t(15, 1));
        let m1 = cut(&mk.m1, now);
        let spot = m1.c[m1.len() - 1];
        let (frame, quotes, expiries) = chain(mk, now, spot);
        let quote = move |e: NaiveDate, k: f64, c: bool| quotes.get(&(e, k.to_bits(), c)).copied();
        let hol = Holidays::default();
        let ctx = Ctx::new(
            localize_naive(now, &cfg), Some(&m1), None, m1.len() - 1, spot, &quote, Some(&expiries), Some(frame), Some(&mk.est),
            Some(&mk.clock), None, &mk.rows, &[], &hol, &cfg, &[],
        );
        let (e, tau) = ctx.expiry(1.0).unwrap();
        let mut v = al::directional_variants(&ctx, 1, 40.0, e, tau).into_iter().find(|x| x.inst == "sell").unwrap();
        v.risk = risk;
        let c = Cand {
            rule: "btst".into(), side: 1, style: "btst".into(), stop_atr: 0.5, atr: 80.0, piece: "btst", variants: vec![],
            last_ts: ctx.at(day(), t(15, 15)), slot: None,
        };
        let p2 = al::sims().into_iter().find(|s| s.id == "p2").unwrap();
        sims.size(&Sim { profile, ..p2 }, &c, &v, &ctx).unwrap()
    };
    let book_with = |risk: f64, rules: &std::path::Path| book_as(risk, rules, 2);
    let book = |risk: f64| book_with(risk, &off);
    assert!((1..=2).contains(&book(2400.0).0)); // sized at 2%: two lots when the margin allows, never three
    assert_eq!(book(5600.0), (1, String::new())); // over 2%, within 3%: one lot
    let (lots, why) = book(7600.0);
    assert!(lots == 0 && why == "one lot would risk Rs 7,600, over the Rs 7,500 (3%) limit", "{why}");
    // the placeholder day rules (Rs 7,500 a day, 1.5x overnight), on Profile 2's rules in a book they apply to
    // (profile 0): a 2% lot fits on a flat day, a 3% one does not
    assert_eq!(book_as(4900.0, &on, 0).0, 1);
    let (lots, why) = book_as(5600.0, &on, 0);
    assert!(lots == 0 && why.starts_with("day rules: one lot loses"), "{why}");
    // Profile 2 itself is not held to them (Profiles 1 to 5 trade by their own rules): its one lot stands
    assert_eq!(book_with(5600.0, &on), (1, String::new()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_nothing_trades_after_1528() {
    let mk = &*MARKET;
    // exits: the target is reached at 15:29 on a day before the expiry: it waits for the next session
    for minute in [false, true] {
        let sims = new_sims();
        open_strangle(mk, &sims);
        for m in [29, 30] {
            assert!(check_at(mk, &sims, day().and_time(t(15, m)), 5.0, 5.0, minute).is_none());
        }
        assert!(check_at(mk, &sims, day().and_time(t(15, 28)), 5.0, 5.0, minute).is_some());
    }
    // the planned time is over and no price came before: still closed
    let sims = new_sims();
    open_strangle(mk, &sims);
    let late = (day() + Duration::days(1)).and_time(t(15, 29));
    assert_eq!(check_at(mk, &sims, late, 20.0, 15.0, true).expect("closed late")["reason"], "expiry");
    // entries: the multi-day "close" entry is looked at in the 15:27 step, and never after 15:28
    let slots = |h: u32, m: u32| {
        let mut sims = new_sims();
        step(mk, &mut sims, day().and_time(t(h, m)));
        let done = sims.state(&format!("md_{}_close", dcore::clock::date_iso(day())), None).unwrap().is_some();
        (done, sims.rows("1=1", &[]).unwrap().len())
    };
    assert!(slots(15, 27).0);
    assert_eq!(slots(15, 28), (false, 0));
    assert_eq!(slots(15, 29), (false, 0));
}

#[test]
fn test_every_book_runs_the_new_multiday_model() {
    let models = Models::new(Some(Arc::new(DeskRankKit)));
    let model = models.multiday.as_ref().expect("the multi-day model");
    let meta = model.meta();
    assert!(meta["model"].as_str().unwrap().contains("second version") && meta["seeds"] == 10);
    // it reads the same inputs as the first one, and answers with usable numbers
    let first = misc::live_models::cached("multiday").unwrap();
    assert_eq!(model.features(), first.features());
    let x: Vec<f64> = vec![0.5; model.features().len()];
    assert!((model.predict(&x)[0] + 0.157_296_437_592_756_74).abs() < 1e-9); // as Python reads the same file
    assert!(model.predict(&x)[0].is_finite() && model.predict(&x) != first.predict(&x));
    for s in al::sims() {
        if let Some(c) = s.pieces.get("multiday") {
            let want = if matches!(s.profile, 2 | 4 | 6) { al::MULTIDAY_BAR } else { 0.0 };
            assert_eq!(c["bar"].as_f64().unwrap(), want, "{}", s.id);
            assert!(al::rules_text(&s).contains("new model (15 Dec 2026)"));
        }
    }
    // a day of multi-day entries: no book outside Profile 5 is offered a lot over 2%, and a book that can trade within 2% does
    let mk = &*MARKET;
    let mut sims = new_sims();
    for (h, m) in [(9, 21), (11, 1), (13, 1), (15, 27)] {
        step(mk, &mut sims, day().and_time(t(h, m)));
    }
    let c = sims.conn.lock();
    let mut st = c.prepare("SELECT text FROM live_decisions WHERE piece = 'multiday' AND sim IN ('p2', 'p4')").unwrap();
    let said = st.query_map([], |r| r.get::<_, String>(0)).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
    assert!(!said.is_empty() && said.iter().all(|x| !x.contains("one lot would risk")), "{said:?}");
}

/// The day rules on a book: a flat day lets the trade through, a loss today that leaves less room than one lot's
/// loss at the stop blocks it, a smaller loss sizes it down, and the profit stop ends new trades. Also the book's
/// greeks for the risk view across desks.
#[test]
fn test_day_rules_cap_the_books() {
    let mk = &*MARKET;
    let cfg = Settings::default();
    let mut sims = new_sims();
    let dir = std::env::temp_dir().join(format!("algo_day_rules_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    sims.shared_dir = Some(dir.clone());
    sims.sims = vec![test_sim()];
    let now = day().and_time(t(10, 0));
    let m1 = cut(&mk.m1, now);
    let spot = m1.c[m1.len() - 1];
    let (frame, book, expiries) = chain(mk, now, spot);
    let quote = move |e: NaiveDate, k: f64, c: bool| book.get(&(e, k.to_bits(), c)).copied();
    let hol = Holidays::default();
    let ctx = Ctx::new(
        localize_naive(now, &cfg),
        Some(&m1),
        None,
        m1.len() - 1,
        spot,
        &quote,
        Some(&expiries),
        Some(frame.clone()),
        Some(&mk.est),
        Some(&mk.clock),
        None,
        &mk.rows,
        &[],
        &hol,
        &cfg,
        &[],
    );
    let (e, tau) = ctx.expiry(1.0).unwrap();
    let mut v = al::directional_variants(&ctx, 1, 40.0, e, tau).into_iter().find(|x| x.inst == "buy" && x.trail == Some(false)).unwrap();
    v.pred = 0.3;
    let c = Cand {
        rule: "test".into(),
        side: 1,
        style: "intraday".into(),
        stop_atr: 1.0,
        atr: 40.0,
        piece: "intraday",
        variants: vec![],
        last_ts: ctx.at(day(), t(15, 15)),
        slot: None,
    };
    let s = test_sim();
    assert!(v.risk > 0.0);
    // room for 2.5 lots: the book's own sizing stands (capped at 2)
    misc::day_rules::save(&dir, &misc::day_rules::DayRules { daily_loss: v.risk * 2.5, monthly_loss: 0.0, profit_stop: 0.0, ..Default::default() }).unwrap();
    let (lots0, why0) = sims.size(&s, &c, &v, &ctx).unwrap();
    assert!(lots0 >= 1, "{why0}");
    // a loss of 2 lots' stop today leaves half a lot: blocked
    let pos = sims.open(&s, &c, &v, 1, &ctx, "", 0).unwrap();
    let id = pos["id"].as_i64().unwrap();
    let exit = ctx.at(day(), t(9, 50));
    sims.conn.lock().execute("UPDATE live_trades SET status = 'closed', net = ?, exit_ts = ? WHERE id = ?", rusqlite::params![-2.0 * v.risk, exit, id]).unwrap();
    let pnl = sims.book_pnl("t", day()).unwrap();
    assert!((pnl.day + 2.0 * v.risk).abs() < 1e-6 && (pnl.month - pnl.day).abs() < 1e-6, "{pnl:?}");
    let (lots, why) = sims.size(&s, &c, &v, &ctx).unwrap();
    assert_eq!(lots, 0);
    assert!(why.starts_with("day rules: one lot loses"), "{why}");
    // Profiles 1 to 5 trade by their own rules only: the same day leaves their sizing as the book's own
    let blocking = misc::day_rules::DayRules { daily_loss: v.risk * 2.5, monthly_loss: 0.0, profit_stop: 0.0, ..Default::default() };
    for n in 1..=5 {
        let p = Sim { profile: n, ..test_sim() };
        // its own sizing (Profile 5 sizes its own way): as with the day rules switched off
        misc::day_rules::save(&dir, &misc::day_rules::DayRules { enabled: false, ..blocking.clone() }).unwrap();
        let own = sims.size(&p, &c, &v, &ctx).unwrap();
        misc::day_rules::save(&dir, &blocking).unwrap();
        let (lots, why) = sims.size(&p, &c, &v, &ctx).unwrap();
        assert!(lots >= 1 && (lots, why.clone()) == own, "profile {n}: {lots} {why} vs {own:?}");
    }
    assert_eq!(sims.size(&s, &c, &v, &ctx).unwrap().0, 0); // the day rules still block the other books
    assert!(!al::day_rules_apply(1) && !al::day_rules_apply(5) && al::day_rules_apply(6) && al::day_rules_apply(0));
    // a gain since: the day is up past the profit stop, no new trades
    sims.conn.lock().execute("UPDATE live_trades SET net = ? WHERE id = ?", rusqlite::params![3000.0, id]).unwrap();
    misc::day_rules::save(&dir, &misc::day_rules::DayRules { profit_stop: 2500.0, ..Default::default() }).unwrap();
    let (lots, why) = sims.size(&s, &c, &v, &ctx).unwrap();
    assert_eq!(lots, 0);
    assert!(why.contains("profit stop"), "{why}");
    // switched off: the book's own sizing again
    misc::day_rules::save(&dir, &misc::day_rules::DayRules { enabled: false, profit_stop: 2500.0, ..Default::default() }).unwrap();
    assert_eq!(sims.size(&s, &c, &v, &ctx).unwrap().0, lots0);
    // the risk view: one open bought call, delta positive
    sims.open(&s, &c, &v, 1, &ctx, "", 0).unwrap();
    let books = sims.risk_books(&ctx.now, spot, Some(&frame), 13.0).unwrap();
    assert_eq!(books.len(), 1);
    let ex = books[0].exposure;
    assert_eq!(ex.positions, 1);
    assert!(ex.delta > 0.0 && ex.gamma > 0.0 && ex.vega > 0.0 && ex.theta < 0.0, "{ex:?}");
    assert_eq!(books[0].source, "algo");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A BTST held overnight: its stop is first crossed in the 15:28 or 15:29 minute, and the next morning opens back
/// above it. No exit is decided on those late bars (the strategy reviewer's last fill is 15:27), so the trade is
/// still open the next morning; a stop crossed again in the morning closes it there.
#[test]
fn test_no_stop_is_taken_on_the_late_bars() {
    let mk = &*MARKET;
    let cfg = Settings::default();
    let hol = Holidays::default();
    let next = day() + Duration::days(1);
    let base = cut(&mk.m1, day().and_time(t(15, 29)));
    let n = base.len();
    let late_low = base.l[n - 2].min(base.l[n - 1]);
    let before_low = base.l[..n - 2].iter().rev().take(30).copied().fold(f64::INFINITY, f64::min);
    // a stop below every bar to 15:27 and above one of the last two minutes' lows
    let stop = late_low + 0.5;
    let mut l = base.l.clone();
    if before_low <= stop {
        // keep the earlier bars clear of the stop (only the last two minutes cross it)
        for x in l[..n - 2].iter_mut() {
            *x = x.max(stop + 1.0);
        }
    }
    let morning = |low: f64| {
        let (mut ts, mut o, mut h, mut lo, mut c) = (base.ts.clone(), base.o.clone(), base.h.clone(), l.clone(), base.c.clone());
        let start = to_minutes(&next.and_time(t(9, 15)));
        for k in 0..6 {
            ts.push(start + k);
            o.push(stop + 60.0);
            h.push(stop + 70.0);
            lo.push(if k == 5 { low } else { stop + 50.0 });
            c.push(stop + 60.0);
        }
        Bars::new(ts, o, h, lo, c)
    };
    let run = |bars: &Bars| {
        let sims = new_sims();
        let (pos, _) = open_test_call(mk, &sims);
        let checked = combine(day(), t(15, 27), &cfg).timestamp();
        let last = combine(next, t(9, 30), &cfg).timestamp();
        sims.conn
            .lock()
            .execute(
                "UPDATE live_trades SET style = 'btst_am', piece = 'btst', stop = ?, target = ?, checked_ts = ?, last_ts = ?, \
                 prem_stop = NULL, trail = 0 WHERE id = ?",
                rusqlite::params![stop, stop + 10_000.0, checked, last, pos["id"].as_i64().unwrap()],
            )
            .unwrap();
        let now = next.and_time(t(9, 21));
        let spot = bars.c[bars.len() - 1];
        let quote = move |_: NaiveDate, _: f64, _: bool| Some(Quote { mid: 150.0, bid: 149.0, ask: 151.0 });
        let ctx = Ctx::new(
            localize_naive(now, &cfg), Some(bars), None, bars.len() - 1, spot, &quote, None, None, Some(&mk.est), Some(&mk.clock),
            None, &mk.rows, &[], &hol, &cfg, &[],
        );
        let row = sims.rows("status = 'open'", &[]).unwrap().pop().unwrap();
        sims.manage(&row, &ctx).unwrap()
    };
    // the morning stays above the stop: the late cross alone closes nothing
    assert!(run(&morning(stop + 50.0)).is_none());
    // the morning's 09:20 minute crosses it: closed there as a stop
    let got = run(&morning(stop - 5.0)).expect("stopped in the morning");
    assert_eq!(got["reason"], "stop");
}

#[test]
fn test_chart_advice_is_logged_and_only_profile_6_acts_on_it() {
    let mk = &*MARKET;
    let mut sims = new_sims();
    for now in [day().and_time(t(9, 21)), day().and_time(t(11, 1)), day().and_time(t(15, 21))] {
        step(mk, &mut sims, now);
    }
    let trades = sims.rows("1=1", &[]).unwrap();
    assert!(!trades.is_empty());
    let advice: Vec<(String, i64, Option<i64>, String, String)> = {
        let c = sims.conn.lock();
        let mut st = c.prepare("SELECT sim, profile, trade_id, verdict, acted FROM live_advice ORDER BY id").unwrap();
        let got = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        got
    };
    // every trade on every profile has its advice beside it (Nifty has a chart model)
    for r in &trades {
        let id = r["id"].as_i64().unwrap();
        assert!(r["advice"].as_str().unwrap_or("").starts_with("chart model:"), "trade {id} has no advice");
        let a = advice.iter().find(|a| a.2 == Some(id)).expect("the trade's advice row");
        assert_eq!(a.0, r["sim"].as_str().unwrap());
        if a.1 == 6 {
            assert_eq!(a.4, "taken");
            assert_ne!(a.3, "skip", "Profile 6 opened a trade its filter skips");
        } else {
            // Profiles 1 to 5: advice only, even when it says skip
            assert_eq!(a.4, "logged only");
        }
    }
    // Profile 6's skips are logged without a trade
    for a in advice.iter().filter(|a| a.4 == "skipped") {
        assert_eq!((a.1, a.2, a.3.as_str()), (6, None, "skip"));
    }
    eprintln!("advice rows {}, profile 6 skipped {}, taken {}", advice.len(), advice.iter().filter(|a| a.4 == "skipped").count(), advice.iter().filter(|a| a.4 == "taken").count());
    assert!(advice.iter().any(|a| a.1 == 6), "Profile 6 saw no trade in the test day");
    assert!(advice.iter().any(|a| a.1 != 6));
    // the book's report carries its advice for review
    let rep = sims.report("p6", &serde_json::Map::new(), day()).unwrap();
    assert!(rep["advice"].as_array().is_some_and(|a| !a.is_empty()));
    assert!(al::rules_text(&al::sims().into_iter().find(|s| s.id == "p6").unwrap()).contains("chart model skips"));
}

#[test]
fn test_profile_6_skips_what_its_filter_rates_worst_and_profile_4_still_trades() {
    // the same chart model with both skip lines at zero: every directional trade and every sold position is skipped
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/trained/algo_models/");
    let mut meta: Value = serde_json::from_str(&std::fs::read_to_string(format!("{dir}chart.json")).unwrap()).unwrap();
    meta["thresholds"] = json!({"trend": 0.0, "short_vol": -100.0});
    let npz = std::fs::read(format!("{dir}chart.npz")).unwrap();
    let strict = opening::chart_live::ChartModel::from_parts(&meta.to_string(), &npz).unwrap();
    let mk = &*MARKET;
    let mut sims = new_sims();
    sims.chart_model = Some(Arc::new(strict));
    for now in [day().and_time(t(9, 21)), day().and_time(t(11, 1)), day().and_time(t(15, 21))] {
        step(mk, &mut sims, now);
    }
    let trades = sims.rows("1=1", &[]).unwrap();
    let skipped: Vec<(String, String)> = {
        let c = sims.conn.lock();
        let mut st = c.prepare("SELECT sim, verdict FROM live_advice WHERE acted = 'skipped'").unwrap();
        let got = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        got
    };
    assert!(!skipped.is_empty(), "Profile 6 skipped nothing");
    assert!(skipped.iter().all(|(sim, v)| sim.starts_with("p6") && v == "skip"));
    // Profile 6 opened only what has no rule (bought non-directional positions); Profile 4, with the same rules
    // and no filter, still traded, and its trades carry the same skip advice without being stopped
    for r in trades.iter().filter(|r| r["sim"].as_str().unwrap().starts_with("p6")) {
        assert!(r["advice"].as_str().unwrap().starts_with("chart model: no rule"), "{:?}", r["advice"]);
    }
    let p4: Vec<_> = trades.iter().filter(|r| r["sim"] == "p4").collect();
    assert!(!p4.is_empty());
    assert!(p4.iter().any(|r| r["advice"].as_str().unwrap().starts_with("chart model: skip")));
    let dec: Vec<String> = {
        let c = sims.conn.lock();
        let mut st = c.prepare("SELECT text FROM live_decisions WHERE sim = 'p6' AND text LIKE '%skipped: chart model%'").unwrap();
        let got = st.query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        got
    };
    assert!(!dec.is_empty());
}

// ---- the master manager, watch only (opening::master_watch) -----------------------------------------------------

/// Everything in every table of a book's database.
fn dump(sims: &LiveSims) -> String {
    let c = sims.conn.lock();
    let mut st = c.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name").unwrap();
    let tables: Vec<String> = st.query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
    let mut out = String::new();
    for t in tables {
        let mut st = c.prepare(&format!("SELECT * FROM \"{t}\"")).unwrap();
        let n = st.column_count();
        let mut rows = st.query([]).unwrap();
        while let Some(r) = rows.next().unwrap() {
            let cells: Vec<String> = (0..n).map(|i| format!("{:?}", r.get::<_, rusqlite::types::Value>(i).unwrap())).collect();
            out.push_str(&format!("{t}|{}\n", cells.join("|")));
        }
    }
    out
}

fn watch_dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("master-watch-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn test_master_manager_watches_and_changes_nothing() {
    use opening::master_watch::{log_path, view, MasterWatch};
    let mk = &*MARKET;
    let cfg = Settings::default();
    let sims = new_sims();
    let pos = open_strangle(mk, &sims);
    let dir = watch_dir("day");
    let mut w = MasterWatch::load(&log_path(&dir)).unwrap();
    let look = |w: &mut MasterWatch, h, m| {
        let now = day().and_time(t(h, m));
        w.step(&sims, &localize_naive(now, &cfg), &cut(&mk.m1, now), Some(&mk.vix), &mk.rows, &mk.clock, &Holidays::default()).unwrap()
    };
    let before = dump(&sims);
    // every minute from the entry to the close: one look a finished five-minute bar, none after 15:25
    let n: usize = (0..330).map(|k| look(&mut w, 10 + k / 60, k % 60)).sum();
    assert_eq!(n, 65, "10:05 to 15:25");
    assert_eq!(dump(&sims), before, "a look must leave every table as it was");
    let v = view(&dir);
    assert_eq!((v["changes_trades"].as_bool(), v["looks"].as_u64(), v["open"].as_array().unwrap().len()), (Some(false), Some(65), 1));
    let o = &v["open"][0];
    assert_eq!((o["trade"].as_i64(), o["at"].as_str(), o["stop"].as_f64()), (pos["id"].as_i64(), Some("2026-12-14 15:25"), Some(-1625.0)));
    for k in ["chance_big_loss", "chance_stop_30_min", "chance_target"] {
        assert!((-0.2..=1.2).contains(&o[k].as_f64().unwrap()), "{k}: {o}");
    }
    // the trade closes: its end is written once, and the route compares it with the advice
    let exit = localize_naive(day().and_time(t(15, 26)), &cfg).timestamp();
    sims.conn
        .lock()
        .execute("UPDATE live_trades SET status = 'closed', net = -1700, exit_ts = ?, reason = 'stop' WHERE id = ?", rusqlite::params![exit, pos["id"].as_i64()])
        .unwrap();
    look(&mut w, 15, 27);
    look(&mut w, 15, 28);
    let v = view(&dir);
    assert_eq!((v["open"].as_array().unwrap().len(), v["closed"]["trades"].as_u64()), (0, Some(1)));
    assert!((v["closed"]["today_r"].as_f64().unwrap() + 1700.0 / 1625.0).abs() < 1e-3);
    assert_eq!(std::fs::read_to_string(log_path(&dir)).unwrap().matches("\nend\t").count(), 1);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn test_master_manager_leaves_out_what_it_was_not_trained_on() {
    use opening::master_watch::{log_path, view, MasterWatch};
    let mk = &*MARKET;
    let cfg = Settings::default();
    let sims = new_sims();
    open_test_call(mk, &sims); // an intraday call
    let two = open_strangle(mk, &sims);
    let legs = two["legs"].as_str().unwrap().replacen("2026-12-15", "2026-12-22", 1); // legs of two expiries
    sims.conn.lock().execute("UPDATE live_trades SET legs = ? WHERE id = ?", rusqlite::params![legs, two["id"].as_i64()]).unwrap();
    let dir = watch_dir("others");
    let mut w = MasterWatch::load(&log_path(&dir)).unwrap();
    let now = day().and_time(t(11, 5));
    let got = w.step(&sims, &localize_naive(now, &cfg), &cut(&mk.m1, now), Some(&mk.vix), &mk.rows, &mk.clock, &Holidays::default());
    assert_eq!(got.unwrap(), 0);
    assert_eq!(view(&dir)["looks"], 0);
    // and it is off unless it is switched on
    assert!(!opening::master_watch::wanted());
    std::fs::remove_dir_all(&dir).unwrap();
}

// ---- the trade manager acting on Profile 6 -----------------------------------------------------------------------

/// The strangle of `open_strangle` in Profile 6's book, with the copy that keeps today's exits: (trade, copy).
fn managed_strangle(mk: &Market, sims: &LiveSims) -> (i64, i64) {
    let id = open_strangle(mk, sims)["id"].as_i64().unwrap();
    let c = sims.conn.lock();
    c.execute("UPDATE live_trades SET sim = 'p6' WHERE id = ?", [id]).unwrap();
    c.execute(
        "INSERT INTO live_trades (sim, twin, piece, style, kind, side, name, signal, legs, lots, entry_ts, spot_in, risk, margin, pred, \
         target_r, trail, expiry, last_ts, checked_ts, mark, status, best, atr, mfe, mae, vix_in, pnl_target, pnl_stop, costs_in) \
         SELECT 'p6~plain', id, piece, style, kind, side, name, signal, legs, lots, entry_ts, spot_in, risk, margin, pred, target_r, \
         trail, expiry, last_ts, checked_ts, mark, status, best, atr, mfe, mae, vix_in, pnl_target, pnl_stop, costs_in FROM live_trades WHERE id = ?",
        [id],
    )
    .unwrap();
    (id, c.last_insert_rowid())
}

fn look_at(trade: i64, act: master::Act) -> master::watch::Look {
    master::watch::Look { trade, book: "p6".into(), minute: 0, pnl: 1700.0, floor: -1625.0, goal: 3250.0, risk: 1625.0, chances: [0.2, 0.1, 0.5], act }
}

fn one(sims: &LiveSims, id: i64) -> serde_json::Map<String, Value> {
    sims.rows("id = ?", &[json!(id)]).unwrap().remove(0)
}

#[test]
fn test_the_manager_moves_profile_6s_levels_and_never_widens_a_stop() {
    use master::Act;
    let mk = &*MARKET;
    let mut sims = new_sims();
    let (id, copy) = managed_strangle(mk, &sims);
    let now = localize_naive(day().and_time(t(11, 0)), &Settings::default());
    let levels = |s: &LiveSims, id: i64| (one(s, id)["pnl_stop"].as_f64().unwrap(), one(s, id)["pnl_target"].as_f64().unwrap());
    // the desk has the manager off: nothing is done
    assert!(!sims.act(&look_at(id, Act::Stop(0.0)), &now).unwrap());
    sims.manager = true;
    // another profile's trade is only watched
    let mut other = look_at(id, Act::Stop(0.0));
    other.book = "p4".into();
    assert!(!sims.act(&other, &now).unwrap());
    assert!(!sims.act(&look_at(copy, Act::Exit), &now).unwrap(), "a copy is never managed");
    assert_eq!(levels(&sims, id), (-1625.0, 3250.0));

    assert!(sims.act(&look_at(id, Act::Stop(-812.0)), &now).unwrap());
    assert_eq!(levels(&sims, id), (-812.0, 3250.0));
    assert!(!sims.act(&look_at(id, Act::Stop(-1000.0)), &now).unwrap(), "a stop never moves down");
    assert!(!sims.act(&look_at(id, Act::Target(5000.0)), &now).unwrap(), "a target never moves away on its own");
    // let it run: the target one risk further, the stop at a locked profit
    assert!(sims.act(&look_at(id, Act::Run(2000.0)), &now).unwrap());
    assert_eq!(levels(&sims, id), (2000.0, 4875.0));
    assert_eq!(levels(&sims, copy), (-1625.0, 3250.0), "the copy keeps today's levels");

    // premiums fall: the copy takes today's target (3,250), the managed trade runs on, then leaves at its locked stop
    let closed = |s: &LiveSims| check_at(mk, s, day().and_time(t(11, 1)), 8.0, 9.0, false);
    assert!(closed(&sims).is_none(), "a copy's exit is not reported as a trade");
    assert_eq!((one(&sims, copy)["status"].as_str(), one(&sims, copy)["reason"].as_str()), (Some("closed"), Some("target")));
    assert_eq!(one(&sims, id)["status"], "open");
    let got = check_at(mk, &sims, day().and_time(t(11, 2)), 18.0, 20.0, false).expect("closed at the locked stop");
    assert_eq!((got["id"].as_i64(), got["reason"].as_str()), (Some(id), Some("stop")));
    assert!(got["net"].as_f64().unwrap() > 1500.0);

    // the page: no book lists the copy, the card says how the trade would have gone without the manager
    let v = sims.view(day()).unwrap();
    let books = v["sims"].as_array().unwrap();
    assert!(books.iter().all(|b| !b["id"].as_str().unwrap().contains('~')));
    let p6 = books.iter().find(|b| b["id"] == "p6").unwrap();
    assert_eq!((p6["trades"].as_i64(), p6["closed"].as_array().unwrap().len()), (Some(1), 1));
    assert_eq!((p6["closed"][0]["plain"]["reason"].as_str(), p6["closed"][0]["manager"].as_array().unwrap().len()), (Some("target"), 2));
    assert_eq!((p6["manager"]["trades"].as_i64(), p6["manager"]["changed"].as_i64()), (Some(1), Some(1)));
    assert!(p6["manager"]["without"].as_f64().unwrap() > p6["manager"]["with"].as_f64().unwrap());
    let rep = sims.report("p6", &serde_json::Map::new(), day()).unwrap();
    assert_eq!((rep["trades"].as_array().unwrap().len(), rep["trades"][0]["plain"]["status"].as_str()), (1, Some("closed")));
    // a copy has no orders
    let n: i64 = sims.conn.lock().query_row("SELECT COUNT(*) FROM fills WHERE book LIKE '%~plain'", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
}

#[test]
fn test_the_managers_close_is_filled_at_the_next_check_of_the_same_day() {
    use master::Act;
    let mk = &*MARKET;
    let mut sims = new_sims();
    sims.manager = true;
    let (id, copy) = managed_strangle(mk, &sims);
    let now = |d: NaiveDate, h, m| localize_naive(d.and_time(t(h, m)), &Settings::default());
    assert!(sims.act(&look_at(id, Act::Exit), &now(day(), 11, 0)).unwrap());
    assert_eq!(one(&sims, id)["status"], "open", "it closes at the next check, at that moment's prices");
    let got = check_at(mk, &sims, day().and_time(t(11, 1)), 30.0, 31.0, false).expect("closed");
    assert_eq!((got["id"].as_i64(), got["reason"].as_str()), (Some(id), Some("manager")));
    assert!(one(&sims, id)["why_out"].as_str().unwrap().contains("The trade manager closed it at a P and L of Rs 455"), "{}", one(&sims, id)["why_out"]);
    assert_eq!(one(&sims, copy)["status"], "open");

    // before a night, through the minute step; a request from an earlier day is dropped
    let mut sims = new_sims();
    sims.manager = true;
    let (id, copy) = managed_strangle(mk, &sims);
    sims.conn.lock().execute("UPDATE live_trades SET status = 'closed' WHERE id = ?", [copy]).unwrap();
    assert!(sims.act(&look_at(id, Act::ExitForTheNight), &now(day() - Duration::days(3), 15, 20)).unwrap());
    assert!(check_at(mk, &sims, day().and_time(t(9, 20)), 30.0, 31.0, true).is_none(), "Friday's request does not close Monday's open");
    assert!(sims.act(&look_at(id, Act::ExitForTheNight), &now(day(), 15, 20)).unwrap());
    let got = check_at(mk, &sims, day().and_time(t(15, 21)), 30.0, 31.0, true).expect("closed before the night");
    assert_eq!(got["reason"], "manager_night");
    assert_eq!(dcore::tgfmt::reason_words("manager_night"), "Closed by the trade manager before the night");
}

#[test]
fn test_the_managers_locked_stop_stays_above_cost_after_a_close_at_one_and_a_half_r() {
    let mk = &*MARKET;
    let sims = new_sims();
    let (id, copy) = managed_strangle(mk, &sims);
    sims.conn.lock().execute("UPDATE live_trades SET status = 'closed' WHERE id = ?", [copy]).unwrap();
    // armed at +1.5R with the manager's stop at a profit of 1,000: it leaves there, not at cost
    sims.conn.lock().execute("UPDATE live_trades SET armed = 1, moved = 1, pnl_stop = 1000 WHERE id = ?", [id]).unwrap();
    let got = check_at(mk, &sims, day().and_time(t(11, 1)), 26.0, 27.0, true).expect("closed");
    assert_eq!(got["reason"], "stop");
    assert!(one(&sims, id)["why_out"].as_str().unwrap().contains("where the trade manager had moved it"));
}

#[test]
fn test_profiles_1_to_5_trade_the_same_with_the_manager_on_profile_6() {
    let mk = &*MARKET;
    let run = |manager: bool| {
        let mut sims = new_sims();
        sims.manager = manager;
        for now in [day().and_time(t(9, 21)), day().and_time(t(11, 1)), day().and_time(t(13, 1)), day().and_time(t(15, 21)), day().and_time(t(15, 28))] {
            step(mk, &mut sims, now);
        }
        let rows = sims.rows("1=1", &[]).unwrap();
        let of = |keep: fn(&str) -> bool| -> Vec<String> {
            rows.iter()
                .filter(|r| keep(r["sim"].as_str().unwrap()))
                .map(|r| {
                    let mut r = r.clone();
                    r.remove("id");
                    Value::Object(r).to_string()
                })
                .collect()
        };
        let copies: Vec<_> = rows.iter().filter(|r| r["sim"].as_str().unwrap().ends_with(al::TWIN)).cloned().collect();
        let multi: Vec<_> = rows.iter().filter(|r| r["kind"] == "strategy" && matches!(r["sim"].as_str(), Some("p6" | "p6v2"))).cloned().collect();
        (of(|s| !s.starts_with("p6")), of(|s| s.starts_with("p6") && !s.ends_with('n')), copies, multi)
    };
    let (off, on) = (run(false), run(true));
    assert!(!off.0.is_empty());
    assert_eq!(off.0, on.0, "Profiles 1 to 5");
    assert_eq!(off.1, on.1, "Profile 6 opens the same trades");
    assert!(off.2.is_empty());
    assert_eq!(on.2.len(), on.3.len(), "one copy for each multi-day trade of Profile 6");
    for (c, m) in on.2.iter().zip(&on.3) {
        assert_eq!((&c["twin"], &c["legs"], &c["pnl_stop"], &c["pnl_target"]), (&m["id"], &m["legs"], &m["pnl_stop"], &m["pnl_target"]));
    }
    eprintln!("Profile 6 multi-day trades with a copy: {}", on.3.len());
}

/// Expects the same half R from every choice, so every signal is taken.
struct Eager(Vec<String>);

impl Scorer for Eager {
    fn features(&self) -> &[String] {
        &self.0
    }
    fn predict(&self, x: &[f64]) -> Vec<f64> {
        vec![0.5; x.len()]
    }
}

fn book_of(id: &str) -> Sim {
    al::sims().into_iter().find(|s| s.id == id).unwrap()
}

/// Profile 5's intraday book as it was until 28 Dec 2026: everything its model takes.
fn one_book() -> Sim {
    let mut s = book_of("p5i");
    s.pieces["intraday"]["styles"] = json!(al::STYLES);
    s
}

#[test]
fn test_held_trades_have_their_own_book() {
    let (day_book, held) = (book_of("p5i"), book_of("p5d"));
    assert_eq!(day_book.pieces["intraday"]["styles"], json!(["intraday"]));
    assert_eq!(held.pieces["intraday"]["styles"], json!(["btst", "swing", "neutral"]));
    assert_eq!(held.name, "Profile 5 · Multi-day (daily signals)");
    assert!(al::is_independent(&day_book) && al::is_independent(&held) && al::is_independent(&one_book()));
    assert!(al::rules_text(&day_book).contains("out the same day") && al::rules_text(&held).contains("held to the next day"));

    // the same two weeks with the two books and with the one there was: the same trades, entries and exits
    let mk = &*MARKET;
    let run = |books: Vec<Sim>| {
        let mut sims = new_sims();
        let mut models = Models::new(Some(Arc::new(DeskRankKit)));
        models.intraday = Some(Arc::new(Eager(vec!["risk_pct".into()])));
        sims.models = Some(models);
        sims.sims = books;
        for d in sessions(12, day()) {
            for (h, m) in [(9, 31), (9, 46), (10, 16), (11, 1), (12, 1), (13, 16), (14, 16), (14, 46), (15, 16), (15, 21), (15, 27)] {
                step(mk, &mut sims, d.and_time(t(h, m)));
            }
        }
        sims
    };
    let (two, one) = (run(vec![book_of("p5i"), book_of("p5d")]), run(vec![one_book()]));
    let what = |sims: &LiveSims| {
        let mut out: Vec<String> = sims
            .rows("1=1", &[])
            .unwrap()
            .into_iter()
            .map(|mut r| {
                r.shift_remove("id");
                r.shift_remove("sim");
                Value::Object(r).to_string()
            })
            .collect();
        out.sort();
        out
    };
    assert_eq!(what(&two), what(&one));
    let (mine, later) = (two.rows("sim = 'p5i'", &[]).unwrap(), two.rows("sim = 'p5d'", &[]).unwrap());
    println!("same-day {}, held {}", mine.len(), later.len());
    assert!(!mine.is_empty() && !later.is_empty());
    let day_of = |r: &serde_json::Map<String, Value>, k: &str| r[k].as_i64().map(|x| (x + 19_800).div_euclid(86_400));
    for r in &mine {
        assert!(r["style"] == "intraday" && day_of(r, "last_ts") == day_of(r, "entry_ts"), "{r:?}");
        assert!(r["status"] == "closed" && day_of(r, "exit_ts") == day_of(r, "entry_ts"), "{r:?}");
    }
    for r in &later {
        assert!(r["style"] != "intraday" && day_of(r, "last_ts") > day_of(r, "entry_ts"), "{r:?}");
    }
    let rep = two.report("p5d", &Default::default(), day()).unwrap();
    assert_eq!(rep["trades"].as_array().unwrap().len(), later.len());
    assert!(!rep["decisions"].as_object().unwrap().is_empty());
}

#[test]
fn test_older_held_trades_move_to_their_book() {
    let conn = Arc::new(Mutex::new(Connection::open_in_memory().unwrap()));
    let open = || LiveSims::new(conn.clone(), &Settings::default(), Holidays::default(), Some(Arc::new(DeskRankKit))).unwrap();
    let sims = open();
    // (book, model, style, status): 3 of Profile 5's intraday book were held; its naked book and Profile 1 keep theirs
    let rows = [
        ("p5i", "intraday", "intraday", "closed"),
        ("p5i", "intraday", "btst", "closed"),
        ("p5i", "intraday", "swing", "open"),
        ("p5i", "intraday", "neutral", "open"),
        ("p5s", "intraday", "swing", "open"),
        ("p1", "intraday", "swing", "open"),
        ("p5m", "multiday", "multiday", "open"),
    ];
    {
        let c = conn.lock();
        for (i, (sim, piece, style, status)) in rows.iter().enumerate() {
            let id = i as i64 + 1;
            c.execute(
                "INSERT INTO live_trades (id, sim, piece, style, legs, entry_ts, last_ts, stop, target, mark, net, status) \
                 VALUES (?, ?, ?, ?, '[]', 1000, 2000, 25100.5, 25900.25, 77.5, 12.25, ?)",
                rusqlite::params![id, sim, piece, style, status],
            )
            .unwrap();
            c.execute("INSERT INTO live_advice (ts, sim, piece, trade_id) VALUES (1000, ?, ?, ?)", rusqlite::params![sim, piece, id]).unwrap();
            c.execute(
                "INSERT INTO fills (ts, book, source, trade, phase, side, qty, filled) VALUES (1000, ?, 'paper', ?, 'entry', -1, 65, 100.5)",
                rusqlite::params![sim, id.to_string()],
            )
            .unwrap();
        }
        for (sim, text) in [
            ("p5i", "bb_squeeze_15m up: opened Sell option 2R, 1 lot, expects +0.10R"),
            ("p5i", "bb_squeeze_d down (next-day hold): opened Sell option 2R, 1 lot, expects +0.10R"),
            ("p5i", "ema_cross_d down (multi-day hold): best Buy option 2R expects -0.10R, under the 0R bar"),
            ("p5i", "neutral: best Iron condor 2R expects -0.20R, under the 0R bar"),
            ("p5s", "ema_cross_d down (multi-day hold): opened Sell option 2R, 1 lot, expects +0.10R"),
        ] {
            c.execute("INSERT INTO live_decisions VALUES (1000, ?, 'intraday', ?)", [sim, text]).unwrap();
        }
    }
    let plain = |sims: &LiveSims| {
        let mut r = sims.rows("1=1", &[]).unwrap();
        r.iter_mut().for_each(|r| {
            r.shift_remove("sim");
        });
        r
    };
    let before = plain(&sims);
    drop(sims);
    for _ in 0..2 {
        // the second start finds nothing left to move
        let sims = open();
        assert_eq!(plain(&sims), before, "only the book's name may change");
        let list = |sql: &str| -> Vec<String> {
            let c = conn.lock();
            let mut st = c.prepare(sql).unwrap();
            let got = st.query_map([], |r| r.get::<_, String>(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
            got
        };
        let moved = ["p5i", "p5d", "p5d", "p5d", "p5s", "p1", "p5m"];
        assert_eq!(list("SELECT sim FROM live_trades ORDER BY id"), moved);
        assert_eq!(list("SELECT sim FROM live_advice ORDER BY id"), moved);
        assert_eq!(list("SELECT book FROM fills ORDER BY id"), moved);
        assert_eq!(list("SELECT sim FROM live_decisions ORDER BY rowid"), ["p5i", "p5d", "p5d", "p5d", "p5s"]);
    }
}
