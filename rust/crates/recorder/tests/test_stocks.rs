//! The stock models' evening job on real candles (rust/golden/data/stock_forecaster.json), from a stand-in broker with
//! the real one's limits: five codes and a year a call.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{FixedOffset, NaiveDate, TimeZone};
use dcore::clock::{date_iso, Dt};
use dcore::Settings;
use opening::stock_forecaster as sf;
use quant::stock_picker::{self as sp, DailyBar};
use recorder::jobs::{self, Ctx, Options};
use recorder::net::{Fetch, Reply};
use recorder::{db, predlog, stocks};
use serde_json::{json, Value};

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Tmp {
        let p = std::env::temp_dir().join(format!("recorder-stocks-{tag}-{}", std::process::id()));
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

struct Broker {
    now: Cell<i64>,
    names: Vec<String>,
    /// by quote code
    bars: BTreeMap<String, Vec<DailyBar>>,
    calls: RefCell<Vec<String>>,
    /// the last day it gives candles for
    upto: Cell<NaiveDate>,
}

fn ist(day: NaiveDate, h: u32, m: u32) -> Dt {
    FixedOffset::east_opt(19_800).unwrap().from_local_datetime(&day.and_hms_opt(h, m, 0).unwrap()).unwrap()
}

impl Broker {
    fn new() -> Broker {
        let g: Value = serde_json::from_str(&std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../golden/data/stock_forecaster.json")).unwrap()).unwrap();
        let day = |v: &Value| v.as_str().unwrap().parse::<NaiveDate>().unwrap();
        let mut bars = BTreeMap::new();
        let mut names = vec![];
        for (i, (s, b)) in g["stocks"].as_object().unwrap().iter().enumerate() {
            names.push(s.clone());
            let f = |r: &Value, i: usize| r[i].as_f64().unwrap();
            bars.insert(format!("NSE_{}", 100 + i), b.as_array().unwrap().iter().map(|r| DailyBar { day: day(&r[0]), open: f(r, 1), high: f(r, 2), low: f(r, 3), close: f(r, 4), volume: f(r, 5) }).collect());
        }
        let flat = |v: &Value| -> Vec<DailyBar> { v.as_array().unwrap().iter().map(|r| { let x = r[1].as_f64().unwrap(); DailyBar { day: day(&r[0]), open: x, high: x, low: x, close: x, volume: 0.0 } }).collect() };
        let nifty = dcore::underlyings::all().iter().find(|u| u.key == "nifty").unwrap().index_code();
        bars.insert(nifty, flat(&g["nifty"]));
        bars.insert(stocks::VIX.into(), flat(&g["vix"]));
        Broker { now: Cell::new(0), names, bars, calls: Default::default(), upto: Cell::new(NaiveDate::MAX) }
    }
    fn clock(&self) -> Dt {
        dcore::clock::from_timestamp(self.now.get() as f64 / 1000.0, &Settings::default())
    }
    fn stock(&self, s: &str) -> &Vec<DailyBar> {
        &self.bars[&format!("NSE_{}", 100 + self.names.iter().position(|n| n == s).unwrap())]
    }
    fn days(&self) -> Vec<NaiveDate> {
        // the days every series has
        let all: Vec<Vec<NaiveDate>> = self.bars.values().map(|b| b.iter().map(|x| x.day).collect()).collect();
        all[0].iter().copied().filter(|d| all.iter().all(|a| a.binary_search(d).is_ok())).collect()
    }
}

impl Fetch for Broker {
    fn get(&self, url: &str, headers: &[(&str, &str)], _t: f64) -> Result<Reply, String> {
        assert_eq!(headers[0], ("Authorization", "a-token"));
        self.calls.borrow_mut().push(url.to_string());
        if url.contains("instruments?source=equity") {
            let mut t = "EXCH,SEGMENT,SECURITY_ID,TRADING_SYMBOL,SYMBOL_NAME,ISIN\n".to_string();
            for (i, n) in self.names.iter().enumerate() {
                t += &format!("NSE,E,{},{n}-EQ,{n} LTD,INE{i}\n", 100 + i);
            }
            return Ok(Reply::ok(t + &"NSE,E,9999,FILLER,FILLER,X\n".repeat(60)));
        }
        if url.contains("instruments?source=fno") {
            let mut t = "EXCH,SEGMENT,SECURITY_ID,INSTRUMENT_NAME,EXPIRY_CODE,TRADING_SYMBOL,STRIKE_PRICE,OPTION_TYPE,LOT_SIZE\n".to_string();
            let exp = self.clock().date_naive() + chrono::Duration::days(25);
            for (i, n) in self.names.iter().enumerate() {
                for k in 0..21 {
                    t += &format!("NSE,D,{},OPTSTK,{exp},{n}-{exp}-{}-CE,{},CE,500\n", 10_000 * (i + 1) + k, 900 + 10 * k, 900 + 10 * k);
                }
            }
            return Ok(Reply::ok(t));
        }
        let q: BTreeMap<&str, &str> = url.split_once("/market/historical/1day?").expect(url).1.split('&').filter_map(|p| p.split_once('=')).collect();
        let codes: Vec<&str> = q["scrip-codes"].split(',').collect();
        if codes.len() > 5 {
            return Ok(Reply { status: 400, body: b"at most 5".to_vec(), ..Default::default() });
        }
        let ms = |k: &str| q[k].parse::<i64>().unwrap();
        let (a, z) = (ms("start_time").max(ms("end_time") - 365 * 86_400_000), ms("end_time"));
        let mut data = serde_json::Map::new();
        for c in codes {
            let open = |b: &DailyBar| ist(b.day, 0, 0).timestamp_millis();
            let got: Vec<Value> = self.bars[c].iter().filter(|b| open(b) >= a && open(b) <= z && b.day <= self.upto.get())
                .map(|b| json!({"ts": open(b) / 1000, "o": b.open, "h": b.high, "l": b.low, "c": b.close, "v": b.volume})).collect();
            data.insert(c.into(), json!({"candles": got}));
        }
        Ok(Reply::ok(json!({"status": "success", "data": data}).to_string()))
    }
    fn used(&self) -> (u64, u64) {
        (self.calls.borrow().len() as u64, 1)
    }
}

/// Runs the job at 16:25 (or `h`) of `day`, on a login made that morning.
fn run(b: &Broker, dir: &Path, day: NaiveDate, h: u32) -> Result<String, String> {
    static ONCE: std::sync::Once = std::sync::Once::new();
    static LOGIN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = LOGIN.lock().unwrap_or_else(|e| e.into_inner());
    let secrets = std::env::temp_dir().join(format!("recorder-stocks-secrets-{}", std::process::id()));
    ONCE.call_once(|| {
        std::fs::create_dir_all(secrets.join("brokers")).unwrap();
        std::env::set_var(dcore::private_files::SECRETS_DIR_ENV, &secrets);
    });
    let login = json!({"broker": "indstocks", "credentials": {"token": "a-token"}, "token_set_at": ist(day, 8, 30).to_rfc3339()});
    std::fs::write(secrets.join("brokers/desk.broker.json"), login.to_string()).unwrap();
    b.now.set(ist(day, h, 25).timestamp_millis());
    let cfg = Settings::default();
    let clock = || b.clock();
    let sleep = |x: f64| b.now.set(b.now.get() + (x * 1000.0).ceil() as i64);
    let o = Options { desk_db: dir.join("desk.db").to_string_lossy().into_owned(), ..Default::default() };
    jobs::run("stocks", &Ctx { cfg: &cfg, o, f: b, clock: &clock, sleep: &sleep })
}

#[test]
fn an_evening_is_logged_once_and_scored_five_sessions_later() {
    let t = Tmp::new("log");
    let b = Broker::new();
    let days = b.days();
    let (made, later) = (days[days.len() - 6], days[days.len() - 1]);
    let said = run(&b, &t.0, made, 16).unwrap();
    assert!(said.starts_with("stocks: ok. 0 earlier predictions scored"), "{said}");
    // 14 codes, five a call, two calls a group for the 645 days
    assert_eq!(b.calls.borrow().iter().filter(|u| u.contains("historical")).count(), 3 * 2);

    let dir = db::folder(&t.0.join("desk.db").to_string_lossy());
    let c = predlog::open(&dir).unwrap();
    let count = |w: &str| c.query_row(&format!("SELECT COUNT(*) FROM predictions WHERE {w}"), [], |r| r.get::<_, i64>(0)).unwrap();
    // what the desk's own code says on the same closes
    let upto = |v: &Vec<DailyBar>| v.iter().filter(|x| x.day <= made).cloned().collect::<Vec<_>>();
    let bars: BTreeMap<String, Vec<DailyBar>> = b.names.iter().map(|s| (s.clone(), upto(b.stock(s)))).collect();
    let line = |code: &str| upto(&b.bars[code]).iter().map(|x| (x.day, x.close)).collect::<Vec<_>>();
    let nifty = b.bars.keys().find(|k| k.starts_with("NIDX") && *k != stocks::VIX).unwrap().clone();
    let m = sf::Models::built_in().unwrap();
    let all = sf::forecast(&bars, &sf::Market::new(&line(&nifty), &line(stocks::VIX)), &sf::sectors(), &m);
    let ranked = sf::rank(&all, &m);
    assert!(all.len() >= 10 && !ranked.is_empty());
    assert_eq!(count("model = 'stock_forecaster'"), 4 * all.len() as i64);
    assert_eq!(count("model = 'picker_learned'"), ranked.len().min(stocks::TOP) as i64);
    let one = &all[0];
    let (v, base, version): (f64, f64, String) = c
        .query_row("SELECT value, baseline, version FROM predictions WHERE target = 'close_up_chance' AND instrument = ?", [&one.row.symbol], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap();
    assert!((v - one.p_up).abs() < 1e-6 && (base - m.base_up).abs() < 1e-6 && version == m.version && !version.is_empty());

    // again the same evening: nothing to do, nothing asked of the broker
    let n = b.calls.borrow().len();
    assert!(run(&b, &t.0, made, 18).unwrap().contains("logged already"));
    assert_eq!(b.calls.borrow().len(), n);

    let before = stocks::view(&dir).unwrap();
    assert_eq!((before["day"].as_str(), before["learned"][0]["symbol"].as_str()), (Some(date_iso(made).as_str()), Some(ranked[0].symbol.as_str())));
    assert_eq!(before["learned"][0]["result_r"], Value::Null);
    let open = count("status = 'open'");

    let said = run(&b, &t.0, later, 16).unwrap();
    assert!(said.contains(&format!("{open} earlier predictions scored")), "{said}");
    assert_eq!(count(&format!("status = 'open' AND day = '{}'", date_iso(made))), 0);
    // each outcome from the closes that followed
    for x in &all {
        let v = sf::join_breaks(b.stock(&x.row.symbol));
        let i = v.iter().position(|q| q.day == made).unwrap();
        let moves: Vec<f64> = v[i + 1..=i + 5].iter().map(|q| (q.close / v[i].close).ln() / x.row.normal_day).collect();
        let big = moves.iter().any(|m| *m >= sf::BIG);
        let got: f64 = c.query_row("SELECT actual FROM predictions WHERE target = 'close_up_chance' AND instrument = ? AND day = ?", [&x.row.symbol, &date_iso(made)], |r| r.get(0)).unwrap();
        assert_eq!(got, big as i64 as f64, "{}", x.row.symbol);
        let best: f64 = c.query_row("SELECT actual FROM predictions WHERE target = 'up5_pct' AND instrument = ? AND day = ?", [&x.row.symbol, &date_iso(made)], |r| r.get(0)).unwrap();
        let want = v[i + 1..=i + 5].iter().map(|q| (q.close / v[i].close - 1.0) * 100.0).fold(f64::NEG_INFINITY, f64::max);
        assert!((best - want).abs() < 1e-5, "{best} {want}");
    }
    let r = &ranked[0];
    let v = sf::join_breaks(b.stock(&r.symbol));
    let i = v.iter().position(|q| q.day == made).unwrap();
    let want = sp::standard_trade_r(&v, i, r.side, sp::measures_at(&v, i).unwrap().atr, &Default::default()).unwrap();
    let got: f64 = c.query_row("SELECT actual FROM predictions WHERE model = 'picker_learned' AND instrument = ? AND day = ?", [&r.symbol, &date_iso(made)], |r| r.get(0)).unwrap();
    assert!((got - want).abs() < 1e-5);
    let after = stocks::view(&dir).unwrap();
    assert_eq!(after["day"].as_str(), Some(date_iso(later).as_str()));
    assert_eq!(after["so_far"]["picker_learned"][0]["days"], 1);
    assert_eq!(after["lists"]["up"]["n"].as_u64(), Some(all.len() as u64));
}

#[test]
fn nothing_is_logged_on_candles_that_are_late_or_short() {
    let t = Tmp::new("short");
    let b = Broker::new();
    let days = b.days();
    let day = days[days.len() - 1];
    // today's candles are not out: no forecast, and the evening's second run makes it
    b.upto.set(days[days.len() - 2]);
    let said = run(&b, &t.0, day, 16).unwrap();
    assert!(said.starts_with("stocks: partly") && said.contains("have their candle"), "{said}");
    let c = predlog::open(&db::folder(&t.0.join("desk.db").to_string_lossy())).unwrap();
    assert!(!stocks::logged(&c, day));
    b.upto.set(NaiveDate::MAX);
    assert!(run(&b, &t.0, day, 18).unwrap().starts_with("stocks: ok"));
    assert!(stocks::logged(&c, day));
    // during a session it leaves the day alone
    let next = day + chrono::Duration::days(if chrono::Datelike::weekday(&day).num_days_from_monday() == 4 { 3 } else { 1 });
    let t2 = Tmp::new("session");
    assert!(run(&b, &t2.0, next, 11).unwrap().contains("the session is on"));

    let bars: BTreeMap<String, Vec<DailyBar>> = b.names.iter().map(|s| (s.clone(), { let v: Vec<DailyBar> = b.stock(s).iter().filter(|x| x.day <= day).cloned().collect(); v[v.len().saturating_sub(140)..].to_vec() })).collect();
    let cut = |v: &Vec<DailyBar>| v.iter().filter(|x| x.day <= day).cloned().collect::<Vec<_>>();
    let n = b.bars.keys().find(|k| k.starts_with("NIDX") && *k != stocks::VIX).unwrap().clone();
    let e = stocks::evening(&bars, &cut(&b.bars[&n]), &cut(&b.bars[stocks::VIX]), day, &sf::Models::built_in().unwrap());
    assert!(e.err().unwrap().contains("sessions of candles"));
}
