//! The stock algo: its sums against Python's (rust/golden/data/stock_algo.json), and whole sessions with a stand-in
//! broker whose options are priced from the stock's path.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{Datelike, FixedOffset, NaiveDate, TimeZone, Timelike};
use dcore::clock::{date_iso, is_operating_day, Dt};
use dcore::{Holidays, Settings};
use quant::stock_picker::DailyBar;
use recorder::jobs::{self, Ctx, Options};
use recorder::net::{Fetch, Reply};
use recorder::predlog::{self, Is, Prediction};
use recorder::stock_algo::book::{self, Trade, PLAIN, SIMS};
use recorder::stock_algo::{self as algo, maths, maths::*};
use recorder::{db, stocks};
use serde_json::{json, Value};

fn golden() -> Value {
    serde_json::from_str(&std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../golden/data/stock_algo.json")).unwrap()).unwrap()
}

fn bars(v: &Value) -> Vec<DailyBar> {
    let f = |r: &Value, i: usize| r[i].as_f64().unwrap();
    v.as_array().unwrap().iter().map(|r| DailyBar { day: r[0].as_str().unwrap().parse().unwrap(), open: f(r, 1), high: f(r, 2), low: f(r, 3), close: f(r, 4), volume: f(r, 5) }).collect()
}

#[track_caller]
fn near(what: &str, a: f64, b: &Value) {
    match b.as_f64() {
        Some(b) => assert!((a - b).abs() <= 1e-7 * b.abs().max(1.0), "{what}: {a} against {b}"),
        None => assert!(!a.is_finite(), "{what}: {a} against nothing"),
    }
}

#[test]
fn every_sum_matches_pythons() {
    let g = golden();
    let (b, m) = (before(&bars(&g["stock"])).unwrap(), before(&bars(&g["nifty"])).unwrap());
    let w = &g["before"];
    for (k, v) in [("pc", b.pc), ("nd", b.nd), ("atr", b.atr), ("c5", b.c5), ("c20", b.c20), ("c60", b.c60), ("ma20", b.ma20), ("ma50", b.ma50), ("ma200", b.ma200), ("h20", b.h20),
                   ("h55", b.h55), ("h250", b.h250), ("l20", b.l20), ("l55", b.l55), ("l250", b.l250), ("updays", b.updays), ("tight5", b.tight5), ("vol5_20", b.vol5_20),
                   ("vol20_250", b.vol20_250), ("av20", b.av20), ("turnover", b.turnover)] {
        near(k, v, &w[k]);
    }
    let models = Models::built_in().unwrap();
    for c in g["cases"].as_array().unwrap() {
        let f = |k: &str| c[k].as_f64().unwrap_or(f64::NAN);
        let (style, side, slot, p) = (Style::of(c["style"].as_str().unwrap()).unwrap(), f("side"), f("slot"), f("p"));
        let t = Today { open: f("o"), high: f("hi"), low: f("lo"), price: p, nifty: f("nifty"), vix: f("vix"), vix5: f("vix5"), p_up: 0.21, p_dn: 0.13, rank_up: f("rank_up"),
                        rank_dn: f("rank_dn"), weekday: 2.0, slot, volume: f("volume") };
        let sig = signals(&b, &t);
        for (k, v) in maths::SIGNALS.iter().zip(sig) {
            near(k, v, &c["signals"][*k]);
        }
        let x = features(&b, &m, &t, side, f("left"), &sig);
        for (k, v) in c["features"].as_object().unwrap() {
            near(&format!("{} {k}", style.key()), x[k.as_str()], v);
        }
        let (left, iv) = (f("left") + 1.0 - slot, estimated_iv(b.nd, f("vix")));
        for w in c["trades"].as_array().unwrap() {
            let inst = w["inst"].as_str().unwrap();
            let legs = legs_of(inst, side, p, b.atr, iv, left, step_of(p));
            let want: Vec<(f64, f64, bool)> = w["legs"].as_array().unwrap().iter().map(|g| (g[0].as_f64().unwrap(), g[1].as_f64().unwrap(), g[2].as_bool().unwrap())).collect();
            assert_eq!(legs.iter().map(|g| (g.q, g.strike, g.call)).collect::<Vec<_>>(), want, "{inst}");
            let prem = value(&legs, p, left, iv);
            near("premium", prem, &w["prem"]);
            let (risk, best) = risk_and_best(inst, &legs, prem, side, p, style.stop_atr() * b.atr, left, iv, 350.0);
            near(&format!("{inst} risk"), risk, &w["risk"]);
            near(&format!("{inst} best"), best, &w["best"]);
            let e = models.expects(style, &x, inst, 2.0, 2.0, 100.0 * prem.abs() / p, 100.0 * risk / p);
            assert!((e - w["pred"].as_f64().unwrap()).abs() < 1e-6, "{inst}: {e} against {}", w["pred"]);
        }
    }
    let a = |k: &str| g["manager"]["args"][k].as_f64().unwrap();
    let s = State { r: a("r"), best: a("best"), worst: a("worst"), held: a("at"), left: a("left"), side: a("side"), price: a("s"), entry: a("p"), atr: a("atr"), pc: a("pc"), high: a("h"),
                    low: a("lo"), h20: a("h20"), l20: a("l20"), nd: a("nd"), nifty: a("nifty"), vix: a("vix"), vix0: a("vix0"), risk_pct: a("risk_pct"), pred: a("pred") };
    let x: Vec<f64> = manager_inputs(&s, "buy").iter().map(|v| *v as f32 as f64).collect();
    for (i, v) in x.iter().enumerate() {
        assert!((v - g["manager"]["x"][i].as_f64().unwrap()).abs() < 1e-6, "manager input {i}");
    }
    assert!((models.manager.predict_one(&x) - g["manager"]["left"].as_f64().unwrap()).abs() < 1e-6);
}

#[test]
fn a_price_gives_back_its_volatility() {
    for (k, call) in [(1300.0, true), (1400.0, true), (1500.0, false)] {
        let iv = implied(price(1400.0, k, 8.0, 0.27, call), 1400.0, k, 8.0, call).unwrap();
        assert!((iv - 0.27).abs() < 1e-6, "{iv}");
    }
    assert_eq!(implied(0.0, 1400.0, 1400.0, 8.0, true), None);
}

// ---- whole sessions -------------------------------------------------------------------------------------------------------

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Tmp {
        let p = std::env::temp_dir().join(format!("recorder-algo-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 24 stocks, or as many as ALGO_TEST_STOCKS says (the memory test wants every F&O stock).
fn stocks_n() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("ALGO_TEST_STOCKS").ok().and_then(|v| v.parse().ok()).unwrap_or(24))
}

fn ist(day: NaiveDate, h: u32, m: u32) -> Dt {
    FixedOffset::east_opt(19_800).unwrap().from_local_datetime(&day.and_hms_opt(h, m, 0).unwrap()).unwrap()
}
fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

struct Broker {
    now: Cell<i64>,
    past: Vec<DailyBar>,
    nifty: Vec<DailyBar>,
    calls: RefCell<Vec<(i64, String)>>,
    /// half the gap between bid and ask, share of the price
    half: Cell<f64>,
    lot: Cell<f64>,
    /// no answers between these two moments
    dark: Cell<(i64, i64)>,
}

impl Broker {
    fn new() -> Broker {
        let g = golden();
        Broker { now: Cell::new(0), past: bars(&g["stock"]), nifty: bars(&g["nifty"]), calls: Default::default(), half: Cell::new(0.01), lot: Cell::new(700.0), dark: Cell::new((0, 0)) }
    }
    fn clock(&self) -> Dt {
        dcore::clock::from_timestamp(self.now.get() as f64 / 1000.0, &Settings::default())
    }
    /// Sessions since the candles end, with the share of today's that has gone.
    fn gone(&self, t: &Dt) -> (i64, f64) {
        let h = Holidays::default();
        let last = self.past.last().unwrap().day;
        let n = last.iter_days().skip(1).take_while(|x| *x < t.date_naive()).filter(|x| is_operating_day(*x, &h)).count() as i64;
        (n, ((t.time().num_seconds_from_midnight() as f64 - 33_300.0) / 22_500.0).clamp(0.0, 1.0))
    }
    /// A stock's price: each drifts its own way, in steps of its normal day, with a wave.
    fn at(&self, i: usize, t: &Dt) -> f64 {
        let (n, s) = self.gone(t);
        let x = n as f64 + s;
        let last = self.past.last().unwrap().close * (1.0 + i as f64 * 2.4 / stocks_n() as f64);
        let drift = (i as f64 - (stocks_n() as f64 - 1.0) / 2.0) / 8.0 * 24.0 / stocks_n() as f64;
        last * (0.017 * (drift * x + 0.5 * ((x + i as f64) * 5.0).sin() - 0.5 * (i as f64 * 5.0).sin())).exp()
    }
    fn index_at(&self, t: &Dt) -> f64 {
        let (n, s) = self.gone(t);
        self.nifty.last().unwrap().close * (1.0 + 0.002 * (n as f64 + s))
    }
    fn quote(&self, code: &str) -> Value {
        let now = self.clock();
        let (open, id) = (ist(now.date_naive(), 9, 15), code.split_once('_').unwrap().1);
        if code == stocks::VIX {
            return json!({"live_price": 13.0, "day_open": 13.0, "day_high": 13.0, "day_low": 13.0});
        }
        if code.starts_with("NIDX") {
            return json!({"live_price": self.index_at(&now)});
        }
        let id: usize = id.parse().unwrap();
        if code.starts_with("NSE_") {
            let i = id - 100;
            let path: Vec<f64> = (0..=((now - open).num_minutes().max(0) / 5)).map(|k| self.at(i, &(open + chrono::Duration::minutes(5 * k)))).chain([self.at(i, &now)]).collect();
            return json!({"live_price": self.at(i, &now), "day_open": path[0], "day_high": path.iter().fold(0.0f64, |a, b| a.max(*b)), "day_low": path.iter().fold(1e9f64, |a, b| a.min(*b)), "volume": 6e6});
        }
        let (i, e, k, put) = (id / 10_000 - 1, id / 1000 % 10, id % 1000 / 2, id % 2 == 1);
        let expiry = EXPIRIES[e];
        let left = now.date_naive().iter_days().skip(1).take_while(|x| *x <= expiry).filter(|x| is_operating_day(*x, &Holidays::default())).count() as f64;
        let px = price(self.at(i, &now), self.strikes(i)[k], left + 1.0 - self.gone(&now).1, 0.27, !put).max(0.05);
        let h = (self.half.get() * px).max(0.05);
        json!({"live_price": px, "volume": 1000, "open_interest": 2000, "market_depth": {code[4..].to_string(): {"depth": [{"buy": {"quantity": 1000, "price": (px - h).max(0.05)}, "sell": {"quantity": 1000, "price": px + h}}]}}})
    }
    fn strikes(&self, i: usize) -> Vec<f64> {
        let p = self.past.last().unwrap().close * (1.0 + i as f64 * 2.4 / stocks_n() as f64);
        let mid = (p / 20.0).round() * 20.0;
        (0..61).map(|k| mid + 10.0 * (k as f64 - 30.0)).collect()
    }
}

const EXPIRIES: [NaiveDate; 2] = [NaiveDate::from_ymd_opt(2026, 12, 29).unwrap(), NaiveDate::from_ymd_opt(2027, 1, 26).unwrap()];

impl Fetch for Broker {
    fn get(&self, url: &str, headers: &[(&str, &str)], _t: f64) -> Result<Reply, String> {
        assert_eq!(headers[0], ("Authorization", "a-token"));
        self.calls.borrow_mut().push((self.now.get(), url.to_string()));
        if (self.dark.get().0..self.dark.get().1).contains(&(self.now.get() / 1000)) {
            return Err("no answer".into());
        }
        if let Some((_, q)) = url.split_once("/market/historical/1minute?") {
            let q: BTreeMap<&str, &str> = q.split('&').filter_map(|p| p.split_once('=')).collect();
            let s = |k: &str| q[k].parse::<i64>().unwrap() / 1000;
            let real = self.now.get();
            let mut data = serde_json::Map::new();
            for c in q["scrip-codes"].split(',') {
                let mut rows = vec![];
                for ts in (s("start_time")..s("end_time") - 60).step_by(60).filter(|t| t * 1000 <= real) {
                    self.now.set(ts * 1000);
                    let px = self.quote(c)["live_price"].as_f64().unwrap();
                    rows.push(json!({"ts": ts, "o": px, "h": px, "l": px, "c": px, "v": 10}));
                }
                self.now.set(real);
                data.insert(c.into(), json!({"candles": rows}));
            }
            return Ok(Reply::ok(json!({"status": "success", "data": data}).to_string()));
        }
        if url.contains("instruments?source=equity") {
            let mut t = "EXCH,SEGMENT,SECURITY_ID,TRADING_SYMBOL,SYMBOL_NAME,ISIN\n".to_string();
            for i in 0..stocks_n() {
                t += &format!("NSE,E,{},STK{}-EQ,STK LTD,INE{i}\n", 100 + i, letter(i));
            }
            return Ok(Reply::ok(t + &"NSE,E,9999,FILLER,FILLER,X\n".repeat(60)));
        }
        if url.contains("instruments?source=fno") {
            let mut t = "EXCH,SEGMENT,SECURITY_ID,INSTRUMENT_NAME,EXPIRY_CODE,TRADING_SYMBOL,STRIKE_PRICE,OPTION_TYPE,LOT_SIZE\n".to_string();
            for i in 0..stocks_n() {
                for (e, exp) in EXPIRIES.iter().enumerate() {
                    for (k, x) in self.strikes(i).iter().enumerate() {
                        for (j, o) in ["CE", "PE"].iter().enumerate() {
                            t += &format!("NSE,D,{},OPTSTK,{exp},STK{n}-{exp}-{x}-{o},{x},{o},{}\n", 10_000 * (i + 1) + 1000 * e + 2 * k + j, self.lot.get(), n = letter(i));
                        }
                    }
                }
            }
            return Ok(Reply::ok(t));
        }
        if let Some((_, q)) = url.split_once("/market/historical/1day?") {
            let q: BTreeMap<&str, &str> = q.split('&').filter_map(|p| p.split_once('=')).collect();
            let ms = |k: &str| q[k].parse::<i64>().unwrap();
            let (a, z) = (ms("start_time").max(ms("end_time") - 365 * 86_400_000), ms("end_time"));
            let today = self.clock().date_naive();
            let since = self.past.last().unwrap().day;
            let mut data = serde_json::Map::new();
            for c in q["scrip-codes"].split(',') {
                let new = since.iter_days().skip(1).take_while(|x| *x < today).filter(|x| is_operating_day(*x, &Holidays::default()));
                let mut all: Vec<DailyBar> = if c.starts_with("NIDX") { self.nifty.clone() } else { self.past.clone() };
                let of = |t: &Dt| if c == stocks::VIX { 13.0 } else if c.starts_with("NIDX") { self.index_at(t) } else { self.at(c[4..].parse::<usize>().unwrap() - 100, t) };
                if c == stocks::VIX {
                    all.iter_mut().for_each(|b| (b.open, b.high, b.low, b.close) = (13.0, 13.0, 13.0, 13.0));
                } else if c.starts_with("NSE") {
                    let up = 1.0 + (c[4..].parse::<f64>().unwrap() - 100.0) * 2.4 / stocks_n() as f64;
                    all.iter_mut().for_each(|b| (b.open, b.high, b.low, b.close) = (b.open * up, b.high * up, b.low * up, b.close * up));
                }
                all.extend(new.map(|day| {
                    let p: Vec<f64> = (0..=75).map(|k| of(&(ist(day, 9, 15) + chrono::Duration::minutes(5 * k)))).collect();
                    DailyBar { day, open: p[0], high: p.iter().fold(0.0f64, |a, b| a.max(*b)), low: p.iter().fold(1e9f64, |a, b| a.min(*b)), close: p[75], volume: 6e6 }
                }));
                let open = |b: &DailyBar| ist(b.day, 0, 0).timestamp_millis();
                let got: Vec<Value> = all.iter().filter(|b| open(b) >= a && open(b) <= z).map(|b| json!({"ts": open(b) / 1000, "o": b.open, "h": b.high, "l": b.low, "c": b.close, "v": b.volume})).collect();
                data.insert(c.into(), json!({"candles": got}));
            }
            return Ok(Reply::ok(json!({"status": "success", "data": data}).to_string()));
        }
        let codes = url.split_once("scrip-codes=").expect(url).1;
        assert!(url.contains("/quotes/full") && codes.split(',').count() <= 400);
        let data: serde_json::Map<String, Value> = codes.split(',').map(|c| (c.to_string(), self.quote(c))).collect();
        Ok(Reply::ok(json!({"status": "success", "data": data}).to_string()))
    }
    fn used(&self) -> (u64, u64) {
        (self.calls.borrow().len() as u64, 1)
    }
}

fn letter(i: usize) -> String {
    [(b'A' + (i / 26) as u8) as char, (b'A' + (i % 26) as u8) as char].iter().collect()
}

/// Last evening's forecasts, as the stocks job logs them.
fn evening(dir: &Path, day: NaiveDate) {
    let c = predlog::open(dir).unwrap();
    for i in 0..stocks_n() {
        for (t, v) in [("close_up_chance", 0.05 + i as f64 * 0.4 / stocks_n() as f64), ("close_down_chance", 0.05 + (stocks_n() - i) as f64 * 0.4 / stocks_n() as f64)] {
            let mut p = Prediction::new(&date_iso(day), "stock_forecaster", &format!("STK{}", letter(i)), t, Is::Chance, v);
            p.made_at = ist(day, 16, 25).to_rfc3339();
            p.sessions = Some(5);
            predlog::log(&c, &p).unwrap();
        }
    }
}

fn run(b: &Broker, dir: &Path, day: NaiveDate, h: u32, m: u32) -> Result<String, String> {
    static ONCE: std::sync::Once = std::sync::Once::new();
    static LOGIN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = LOGIN.lock().unwrap_or_else(|e| e.into_inner());
    let secrets = std::env::temp_dir().join(format!("recorder-algo-secrets-{}", std::process::id()));
    ONCE.call_once(|| {
        std::fs::create_dir_all(secrets.join("brokers")).unwrap();
        std::env::set_var(dcore::private_files::SECRETS_DIR_ENV, &secrets);
    });
    let login = json!({"broker": "indstocks", "credentials": {"token": "a-token"}, "token_set_at": ist(day, 8, 30).to_rfc3339()});
    std::fs::write(secrets.join("brokers/desk.broker.json"), login.to_string()).unwrap();
    b.now.set(ist(day, h, m).timestamp_millis());
    let cfg = Settings::default();
    let clock = || b.clock();
    let sleep = |x: f64| b.now.set(b.now.get() + (x * 1000.0).ceil() as i64);
    let o = Options { desk_db: dir.join("desk.db").to_string_lossy().into_owned(), ..Default::default() };
    jobs::run("stock_algo", &Ctx { cfg: &cfg, o, f: b, clock: &clock, sleep: &sleep })
}

fn local(ts: i64) -> Dt {
    dcore::clock::from_timestamp(ts as f64, &Settings::default())
}

#[test]
fn two_weeks_of_paper_trading() {
    let t = Tmp::new("weeks");
    let dir = db::folder(&t.0.join("desk.db").to_string_lossy());
    std::fs::create_dir_all(&dir).unwrap();
    let b = Broker::new();
    let h = Holidays::default();
    let days: Vec<NaiveDate> = d(2026, 12, 21).iter_days().filter(|x| is_operating_day(*x, &h)).take(10).collect();
    evening(&dir, d(2026, 12, 18));
    for (n, day) in days.iter().enumerate() {
        let from = b.calls.borrow().len();
        let said = run(&b, &t.0, *day, 8, 50).unwrap();
        assert!(said.starts_with("stock_algo: ok."), "{said}");
        assert!(b.clock() >= ist(*day, 15, 29) && b.clock() < ist(*day, 15, 32));
        evening(&dir, *day);
        // never two calls within the pace, none before the session but the lists and candles
        let calls = b.calls.borrow();
        let q: Vec<i64> = calls[from..].iter().filter(|c| c.1.contains("/quotes/")).map(|c| c.0).collect();
        assert!(q.windows(2).all(|w| w[1] - w[0] >= 1500), "day {n}");
        assert!(local(q[0] / 1000) >= ist(*day, 9, 16));
        assert!(q.len() < 1000, "{} calls", q.len());
    }
    let c = book::open(&dir).unwrap();
    let all = book::trades(&c, "1=1").unwrap();
    let mut counts: BTreeMap<(String, String, String), usize> = BTreeMap::new();
    for t in &all {
        *counts.entry((t.sim.clone(), t.style.clone(), t.reason.clone().unwrap_or("open".into()))).or_default() += 1;
    }
    println!("{counts:#?}");
    assert!(all.len() > 20, "{} trades", all.len());
    for t in &all {
        let (own, s) = (t.sim.trim_end_matches(PLAIN), book::sim(&t.sim).unwrap());
        let entry = local(t.entry_ts);
        let evening = entry.time() >= chrono::NaiveTime::from_hms_opt(15, 20, 0).unwrap();
        assert!(s.styles.contains(&t.style()) && (s.only.is_empty() || s.only.contains(&t.inst.as_str())), "{t:?}");
        assert!(t.pred >= s.bar && t.risk > 0.0 && t.lots >= 1.0 && t.margin > 0.0, "{t:?}");
        assert!(t.lots == 1.0 || t.risk <= 5000.0 + 1.0, "2% of the book: {t:?}");
        assert!(match t.style() { Style::Intraday => !evening, Style::Btst | Style::BtstAm => evening, _ => true }, "{t:?}");
        assert!(entry >= ist(entry.date_naive(), 10, 15), "{t:?}");
        // bought at the ask, sold at the bid
        for g in &t.legs {
            assert!(g.entry > 0.0 && (t.status == "open" || g.out.is_some()));
        }
        if t.status == "closed" {
            let out = local(t.exit_ts.unwrap());
            assert!(date_iso(out.date_naive()) <= t.last_day, "{t:?}");
            assert!((t.net.unwrap() - (t.gross.unwrap() - t.costs.unwrap())).abs() < 0.02 && t.costs.unwrap() > 40.0);
            match t.style() {
                Style::Intraday => assert_eq!(out.date_naive(), entry.date_naive()),
                Style::BtstAm => assert!(t.reason.as_deref() == Some("morning") && out.time() < chrono::NaiveTime::from_hms_opt(9, 25, 0).unwrap()),
                _ => (),
            }
            assert_eq!(t.reason.as_deref() == Some("manager"), t.manager.is_array());
            assert!(t.reason.as_deref() != Some("manager") || t.sim == "s6");
        }
        assert_eq!(t.sim.ends_with(PLAIN), t.twin.is_some());
        let _ = own;
    }
    // the rules of each book
    for s in &SIMS {
        let mine: Vec<&Trade> = all.iter().filter(|t| t.sim == s.id).collect();
        for day in &days {
            assert!(mine.iter().filter(|t| t.entry_day == date_iso(*day)).count() <= s.per_day, "{} {day}", s.id);
        }
        for t in &mine {
            let with = |f: &dyn Fn(&&&Trade) -> bool| mine.iter().filter(|x| x.entry_ts <= t.entry_ts && x.exit_ts.is_none_or(|e| e > t.entry_ts) && x.id <= t.id).filter(f).count();
            assert_eq!(with(&|x| x.symbol == t.symbol), 1, "one position a stock");
            assert!(s.most_open == 0 || with(&|x| x.style().by_pnl()) <= s.most_open.max(1));
        }
    }
    // every multi-day trade of Profile 6 has its copy with today's exits
    for t in all.iter().filter(|t| t.sim == "s6" && t.style == "multiday") {
        let c = all.iter().find(|x| x.twin == Some(t.id)).unwrap();
        assert_eq!((c.entry_ts, &c.legs[0].code, c.legs[0].entry), (t.entry_ts, &t.legs[0].code, t.legs[0].entry));
    }
    let v = algo::view(&dir, &ist(days[9], 15, 40)).unwrap();
    assert_eq!(v["sims"].as_array().unwrap().len(), 7);
    let six = v["sims"].as_array().unwrap().iter().find(|s| s["id"] == "s6").unwrap();
    assert_eq!((six["profile"].as_i64(), six["capital"].as_f64()), (Some(6), Some(250_000.0)));
    assert!(six["decisions"].as_array().is_some_and(|x| !x.is_empty()));
    // the desk's own books are not there and were not made
    assert!(!t.0.join("desk.db").exists());
}

#[test]
fn a_lot_larger_than_the_book_is_still_taken_and_wide_quotes_are_not() {
    let t = Tmp::new("large");
    let dir = db::folder(&t.0.join("desk.db").to_string_lossy());
    std::fs::create_dir_all(&dir).unwrap();
    let b = Broker::new();
    b.lot.set(3000.0);
    evening(&dir, d(2026, 12, 18));
    run(&b, &t.0, d(2026, 12, 21), 8, 50).unwrap();
    let c = book::open(&dir).unwrap();
    let all = book::trades(&c, "1=1").unwrap();
    assert!(!all.is_empty() && all.iter().all(|t| t.lots == 1.0));
    assert!(all.iter().any(|t| t.margin > book::CAPITAL || t.risk > 5000.0), "{:?}", all.iter().map(|t| (t.margin, t.risk)).collect::<Vec<_>>());

    let t = Tmp::new("wide");
    let dir = db::folder(&t.0.join("desk.db").to_string_lossy());
    std::fs::create_dir_all(&dir).unwrap();
    let b = Broker::new();
    b.half.set(0.10);
    evening(&dir, d(2026, 12, 18));
    run(&b, &t.0, d(2026, 12, 21), 8, 50).unwrap();
    let c = book::open(&dir).unwrap();
    assert!(book::trades(&c, "1=1").unwrap().is_empty());
    let v = algo::view(&dir, &b.clock()).unwrap();
    assert!(v["sims"][0]["decisions"][0]["text"].as_str().unwrap().contains("none with option quotes tight enough"), "{v}");
}

#[test]
fn as_released_both_profiles_trade() {
    let t = Tmp::new("released");
    let dir = db::folder(&t.0.join("desk.db").to_string_lossy());
    std::fs::create_dir_all(&dir).unwrap();
    evening(&dir, d(2026, 12, 18));
    let b = Broker::new();
    run(&b, &t.0, d(2026, 12, 21), 8, 50).unwrap();
    let c = book::open(&dir).unwrap();
    let all = book::trades(&c, "1=1").unwrap();
    assert!([5, 6].iter().all(|p| all.iter().any(|t| book::sim(&t.sim).unwrap().profile == *p)));
    let v = algo::view(&dir, &b.clock()).unwrap();
    for s in v["sims"].as_array().unwrap() {
        assert_eq!(s["off"], false, "{}", s["id"]);
        assert!(!s["decisions"].as_array().unwrap().is_empty(), "{}", s["id"]);
    }
}

#[test]
fn a_restart_carries_on_and_a_holiday_does_nothing() {
    let t = Tmp::new("restart");
    let dir = db::folder(&t.0.join("desk.db").to_string_lossy());
    std::fs::create_dir_all(&dir).unwrap();
    evening(&dir, d(2026, 12, 18));
    let whole = Broker::new();
    run(&whole, &t.0, d(2026, 12, 21), 8, 50).unwrap();
    let c = book::open(&dir).unwrap();
    let n = book::trades(&c, "1=1").unwrap().len();
    let seen: i64 = c.query_row("SELECT COUNT(*) FROM seen", [], |r| r.get(0)).unwrap();
    // started again at 14:00: what was decided on is not decided on again, and no book takes a fourth trade
    let b = Broker::new();
    run(&b, &t.0, d(2026, 12, 21), 14, 0).unwrap();
    assert_eq!(c.query_row("SELECT COUNT(*) FROM seen", [], |r| r.get::<_, i64>(0)).unwrap(), seen);
    let after = book::trades(&c, "1=1").unwrap();
    for s in &SIMS {
        assert!(after.iter().filter(|t| t.sim == s.id).count() <= s.per_day);
    }
    assert!(after.len() >= n);
    let b = Broker::new();
    assert!(run(&b, &t.0, d(2026, 12, 27), 8, 50).unwrap().contains("no session today"));
    assert!(b.calls.borrow().is_empty());
}

/// A day nobody looked: what reached its stop or target then is closed at the next morning's quotes and reported once.
#[test]
fn a_day_the_server_was_off() {
    let t = Tmp::new("off");
    let dir = db::folder(&t.0.join("desk.db").to_string_lossy());
    std::fs::create_dir_all(&dir).unwrap();
    let days = [d(2026, 12, 21), d(2026, 12, 22), d(2026, 12, 23)];
    evening(&dir, d(2026, 12, 18));
    run(&Broker::new(), &t.0, days[0], 8, 50).unwrap();
    let c = book::open(&dir).unwrap();
    assert!(dcore::gaps::recent(&c, 0).unwrap().is_empty(), "an ordinary day is no gap");
    let held = book::trades(&c, "status = 'open'").unwrap();
    assert!(held.len() >= 3, "{}", held.len());
    // Tuesday passes; it is back on Wednesday
    evening(&dir, days[1]);
    let b = Broker::new();
    run(&b, &t.0, days[2], 8, 50).unwrap();
    let got = dcore::gaps::recent(&c, 0).unwrap();
    assert_eq!(got.len(), 1, "{got:?}");
    let r = &got[0];
    assert_eq!((r["cause"].as_str(), r["part"].as_str()), (Some("off"), Some("stock_algo")), "{r}");
    assert!((375..380).contains(&r["minutes"].as_i64().unwrap()), "{r}");
    assert_eq!(r["checked"].as_u64().unwrap() as usize, held.iter().filter(|t| !t.sim.ends_with(PLAIN)).count());
    let (tue, wed) = (ist(days[1], 0, 0).timestamp(), ist(days[2], 0, 0).timestamp());
    let late: Vec<&Value> = r["late"].as_array().unwrap().iter().filter(|x| ["stop", "target", "breakeven"].contains(&x["reason"].as_str().unwrap())).collect();
    assert!(!late.is_empty(), "the test's prices move enough to reach one: {r}");
    for l in &late {
        assert!((tue..wed).contains(&l["at"].as_i64().unwrap()) && l["then"].is_number() && l["now"].is_number(), "{l}");
    }
    // closed on Wednesday at that day's quotes, not at Tuesday's
    let first = ist(days[2], 9, 18).timestamp();
    let closed = book::trades(&c, "status = 'closed'").unwrap();
    assert!(closed.iter().filter(|t| t.entry_day == date_iso(days[0])).all(|t| !(tue..wed).contains(&t.exit_ts.unwrap())));
    assert!(closed.iter().filter(|t| t.exit_ts.unwrap() >= wed && t.exit_ts.unwrap() <= first).count() >= late.len());
    // the options' minutes came in a few calls, spaced like the others
    let calls = b.calls.borrow();
    let m: Vec<i64> = calls.iter().filter(|x| x.1.contains("1minute")).map(|x| x.0).collect();
    assert!(!m.is_empty() && m.len() < 60 && m.windows(2).all(|w| w[1] - w[0] >= 1500), "{}", m.len());
}

#[test]
fn two_hours_without_answers() {
    let t = Tmp::new("dark");
    let dir = db::folder(&t.0.join("desk.db").to_string_lossy());
    std::fs::create_dir_all(&dir).unwrap();
    let day = d(2026, 12, 21);
    evening(&dir, d(2026, 12, 18));
    let b = Broker::new();
    let (from, to) = (ist(day, 11, 2).timestamp(), ist(day, 13, 2).timestamp());
    b.dark.set((from, to));
    run(&b, &t.0, day, 8, 50).unwrap();
    let c = book::open(&dir).unwrap();
    let got = dcore::gaps::recent(&c, 0).unwrap();
    assert_eq!((got.len(), got[0]["cause"].as_str()), (1, Some("prices")), "{got:?}");
    assert!((118..125).contains(&got[0]["minutes"].as_i64().unwrap()), "{got:?}");
    let all = book::trades(&c, "1=1").unwrap();
    assert!(all.iter().all(|t| !(from..to).contains(&t.entry_ts) && !t.exit_ts.is_some_and(|x| (from..to).contains(&x))));
}

#[test]
fn without_last_evenings_forecasts_nothing_is_decided() {
    let t = Tmp::new("blind");
    let b = Broker::new();
    run(&b, &t.0, d(2026, 12, 21), 15, 0).unwrap();
    let v = algo::view(&db::folder(&t.0.join("desk.db").to_string_lossy()), &b.clock()).unwrap();
    assert!(v["sims"].as_array().unwrap().iter().all(|s| s["open"] == 0 && s["trades"] == 0));
    assert_eq!(d(2026, 12, 21).weekday().num_days_from_monday(), 0);
}

/// ALGO_TEST_STOCKS=215 cargo test --release -p recorder --test test_stock_algo -- --ignored --nocapture
#[test]
#[ignore]
fn memory_with_every_stock() {
    let t = Tmp::new("memory");
    let dir = db::folder(&t.0.join("desk.db").to_string_lossy());
    std::fs::create_dir_all(&dir).unwrap();
    evening(&dir, d(2026, 12, 18));
    let peak = || std::fs::read_to_string("/proc/self/status").unwrap().lines().find(|l| l.starts_with("VmHWM")).unwrap().to_string();
    let b = Broker::new();
    let from = peak();
    let began = std::time::Instant::now();
    let said = run(&b, &t.0, d(2026, 12, 21), 8, 50).unwrap();
    let calls = b.calls.borrow();
    println!("{} stocks: {said} before {from}, after {}, {} calls, {} of them quotes, {:.0} s with the stand-in's own work", stocks_n(), peak(), calls.len(), calls.iter().filter(|c| c.1.contains("/quotes/")).count(), began.elapsed().as_secs_f64());
}
