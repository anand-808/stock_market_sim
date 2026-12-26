//! The live movers list: a day of rounds on a made-up market, its closing prices, and the record it leaves.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use chrono::{FixedOffset, NaiveDate, TimeZone};
use dcore::clock::Dt;
use dcore::config::Settings;
use recorder::jobs::{self, Ctx, Options};
use recorder::net::{Fetch, Reply};
use recorder::{db, movers};
use serde_json::{json, Value};

struct Tmp(PathBuf);
impl Tmp {
    fn new(n: &str) -> Tmp {
        let p = std::env::temp_dir().join(format!("recorder-movers-{n}-{}", std::process::id()));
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

fn at(day: NaiveDate, h: u32, m: u32) -> Dt {
    FixedOffset::east_opt(19800).unwrap().from_local_datetime(&day.and_hms_opt(h, m, 0).unwrap()).unwrap()
}
fn d(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, day).unwrap()
}

/// A price path: percent above the last close (100) at each minute after the open.
type Path_ = fn(i64) -> f64;
struct Market {
    now: Cell<i64>,
    calls: RefCell<Vec<(i64, usize)>>,
    /// answers "too many requests" between these minutes after the open
    busy: (i64, i64),
}

// liquid ones of the seed list, one that is hardly traded, a fund, another segment and a share with a new face value
const NAMES: [(&str, &str, Path_); 9] = [
    ("RELIANCE", "INE1", |m| if m < 30 { 1.0 } else if m < 90 { 4.5 } else { 6.0 }),
    ("SUZLON", "INE2", |m| if m < 10 { 0.5 } else { 9.0 }),
    ("TATACHEM", "INE3", |m| if m < 5 { 2.0 } else if m < 120 { 8.0 } else { 3.0 }),
    ("ITC", "INE4", |_| 0.4),
    ("HARDLYTRADED", "INE5", |_| 12.0),
    ("SOMEFUND", "INF6", |_| 12.0),
    ("RELIANCE-BE", "INE7", |_| 12.0),
    ("SBIN", "INE8", |_| 400.0),
    // the broker still shows the day before for the first minutes: up 7% yesterday, down today
    ("INFY", "INE9", |_| -1.0),
];

impl Market {
    fn new(day: NaiveDate, h: u32, m: u32) -> Market {
        Market { now: Cell::new(at(day, h, m).timestamp_millis()), calls: Default::default(), busy: (0, 0) }
    }
    fn clock(&self) -> Dt {
        dcore::clock::from_timestamp(self.now.get() as f64 / 1000.0, &Settings::default())
    }
    fn minute(&self) -> i64 {
        (self.clock() - at(self.clock().date_naive(), 9, 15)).num_minutes()
    }
}

impl Fetch for Market {
    fn get(&self, url: &str, headers: &[(&str, &str)], _t: f64) -> Result<Reply, String> {
        assert_eq!(headers[0], ("Authorization", "a-token"));
        if url.contains("instruments?source=equity") {
            let mut t = "EXCH,SEGMENT,SECURITY_ID,TRADING_SYMBOL,SYMBOL_NAME,ISIN\n".to_string();
            for (i, (n, isin, _)) in NAMES.iter().enumerate() {
                let eq = if n.ends_with("-BE") { "" } else { "-EQ" };
                t += &format!("NSE,E,{},{n}{eq},{n} LTD,{isin}\nBSE,E,{},{n},{n} LTD,{isin}\n", 100 + i, 900 + i);
            }
            return Ok(Reply::ok(t + &"BSE,E,9999,FILLER,FILLER,X\n".repeat(60)));
        }
        let (_, q) = url.split_once("/market/quotes/full?scrip-codes=").expect(url);
        let m = self.minute();
        let codes: Vec<&str> = q.split(',').collect();
        self.calls.borrow_mut().push((self.now.get(), codes.len()));
        if m >= self.busy.0 && m < self.busy.1 {
            return Ok(Reply { status: 429, retry_after: Some(7.0), ..Default::default() });
        }
        let mut data = serde_json::Map::new();
        for c in codes {
            let i: usize = c.strip_prefix("NSE_").unwrap().parse::<usize>().unwrap() - 100;
            let (n, _, path) = NAMES[i];
            let (mut prev, mut last) = (100.0, 100.0 + path(m));
            if n == "INFY" && m < 3 {
                (prev, last) = (93.0, 99.5);
            }
            let best = (0..=m.max(0)).map(|k| 100.0 + path(k)).fold(last, f64::max);
            let locked = n == "SUZLON" && m > 60;
            let sell = if locked { json!({"price": 0, "quantity": 0}) } else { json!({"price": last + 0.05, "quantity": 10}) };
            data.insert(c.into(), json!({"live_price": last, "day_open": 100.0 + path(0), "day_high": best, "day_low": 99.0, "prev_close": prev, "volume": 2.0e6,
                "upper_circuit": if n == "SUZLON" { 109.0 } else { 120.0 }, "market_depth": {c: {"depth": [{"buy": {"price": last - 0.05, "quantity": 10}, "sell": sell}]}}}));
        }
        Ok(Reply::ok(json!({"status": "success", "data": data}).to_string()))
    }
    fn used(&self) -> (u64, u64) {
        (self.calls.borrow().len() as u64, 1)
    }
}

fn run(b: &Market, dir: &Path) -> Result<String, String> {
    static LOGIN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = LOGIN.lock().unwrap_or_else(|e| e.into_inner());
    let secrets = std::env::temp_dir().join(format!("recorder-movers-secrets-{}", std::process::id()));
    std::fs::create_dir_all(secrets.join("brokers")).unwrap();
    std::env::set_var(dcore::private_files::SECRETS_DIR_ENV, &secrets);
    let login = json!({"broker": "indstocks", "credentials": {"token": "a-token"}, "token_set_at": at(b.clock().date_naive(), 8, 30).to_rfc3339()});
    std::fs::write(secrets.join("brokers/desk.broker.json"), login.to_string()).unwrap();
    let cfg = Settings::default();
    let clock = || b.clock();
    let sleep = |x: f64| b.now.set(b.now.get() + (x * 1000.0).ceil() as i64);
    let o = Options { desk_db: dir.join("desk.db").to_string_lossy().into_owned(), ..Default::default() };
    jobs::run("movers", &Ctx { cfg: &cfg, o, f: b, clock: &clock, sleep: &sleep })
}

fn get<'a>(v: &'a Value, s: &str) -> &'a Value {
    v["moves"].as_array().unwrap().iter().find(|m| m["symbol"] == s).unwrap_or(&Value::Null)
}

#[test]
fn a_day_from_the_first_round_to_the_closing_prices() {
    let t = Tmp::new("day");
    let dir = db::folder(&t.0.join("desk.db").to_string_lossy());
    assert!(movers::view(&dir, 60).unwrap_err().contains("machine"));
    let b = Market::new(d(23), 9, 14);
    let said = run(&b, &t.0).unwrap();
    assert_eq!(said, "movers: ok. 150 rounds of 5 stocks, 3 were up 4% or more");
    // one call a round and one after the close, each clear of the option quotes (40 seconds past the five-minute mark)
    let calls = b.calls.borrow().clone();
    assert_eq!(calls.len(), 151);
    let secs: Vec<i64> = calls[1..150].iter().map(|c| (c.0 / 1000 + 19800) % 300).collect();
    assert!(secs.iter().all(|s| (90..95).contains(s) || (240..245).contains(s)), "{secs:?}");
    // the rounds ask for the liquid stocks only, the closing one for every share of the normal segment
    assert_eq!((calls[5].1, calls[150].1), (6, 7));

    let v = movers::view(&dir, 60).unwrap();
    let names: Vec<&str> = v["moves"].as_array().unwrap().iter().map(|m| m["symbol"].as_str().unwrap()).collect();
    assert_eq!(names, ["SUZLON", "RELIANCE", "TATACHEM"]);
    assert_eq!((v["closed"].as_bool(), v["stocks"].as_i64(), v["rounds"].as_i64()), (Some(true), Some(5), Some(150)));
    let r = get(&v, "RELIANCE");
    assert_eq!((r["at"].as_str(), r["price"].as_f64(), r["pct"].as_f64(), r["since_pct"].as_f64(), r["state"].as_str(), r["fno"].as_bool()), (Some("09:46"), Some(104.5), Some(6.0), Some(1.44), Some("high"), Some(true)));
    assert_eq!((get(&v, "SUZLON")["state"].as_str(), get(&v, "SUZLON")["top_pct"].as_f64()), (Some("locked"), Some(9.0)));
    assert_eq!((get(&v, "TATACHEM")["state"].as_str(), get(&v, "TATACHEM")["high_pct"].as_f64()), (Some("faded"), Some(8.0)));
    // all three were up 4% at 10:15 and two of them closed up 5%; buying then made +1.44%, 0% and -4.63%
    let day = &v["days"][0];
    assert_eq!((day["early"].as_i64(), day["kept"].as_i64(), day["after_pct"].as_f64()), (Some(3), Some(2), Some(-1.06)));
    assert_eq!((day["up5"].as_i64(), day["up10"].as_i64()), (Some(2), Some(0)));
    assert_eq!(v["totals"]["days"], 1);

    // the usual day's trade moved a twentieth of the way to today's; a stock that was not in the list is learned
    let c = movers::open(&dir).unwrap();
    let usual = |s: &str| c.query_row("SELECT value, days FROM usual WHERE symbol = ?", [s], |r| Ok((r.get::<_, f64>(0)?, r.get::<_, i64>(1)?))).unwrap();
    assert_eq!(usual("HARDLYTRADED"), (2.24e8, 1));
    let (now, n) = usual("RELIANCE");
    let was = 20.0 * (now - 2.12e8 / 20.0) / 19.0;
    assert!(n == 20 && was > 5e9, "{was}");

    // a later start of the timer: nothing left to do, nothing asked
    let b = Market::new(d(23), 15, 35);
    assert!(run(&b, &t.0).unwrap().starts_with("movers: idle"));
    assert!(b.calls.borrow().is_empty());
    // the next day has its own list, and the one learned last evening is on it
    let b = Market::new(d(24), 9, 14);
    assert!(run(&b, &t.0).unwrap().contains("of 6 stocks, 4 were up"));
    let v = movers::view(&dir, 60).unwrap();
    assert_eq!((v["day"].as_str(), v["days"].as_array().unwrap().len(), v["totals"]["all"]["early"].as_i64()), (Some("2026-12-24"), 2, Some(7)));
}

#[test]
fn a_restart_goes_on_and_a_refusal_waits() {
    let t = Tmp::new("restart");
    let dir = db::folder(&t.0.join("desk.db").to_string_lossy());
    // it starts again at 11:12 with the morning's rows there: the time a stock was first seen stays
    let c = movers::open(&dir).unwrap();
    let w = vec![movers::Watch { symbol: "SUZLON".into(), code: "NSE_101".into(), name: "SUZLON LTD".into(), fno: true, usual: 1e9 }];
    let seen = |prev, last| [("NSE_101".to_string(), movers::Seen { prev, open: prev, high: last, last, value: 1e8, top: f64::NAN, locked: false })].into();
    // yesterday's prices first, then the day's own
    assert_eq!(movers::write(&c, &at(d(23), 9, 16), &w, &seen(93.0, 99.5)).unwrap(), 1);
    assert_eq!(movers::write(&c, &at(d(23), 9, 19), &w, &seen(100.0, 101.0)).unwrap(), 0);
    assert_eq!(movers::write(&c, &at(d(23), 9, 26), &w, &seen(100.0, 104.0)).unwrap(), 1);
    let mut b = Market::new(d(23), 11, 12);
    b.busy = (200, 206);
    let said = run(&b, &t.0).unwrap();
    assert!(said.contains("partly") && said.contains("too many requests"), "{said}");
    let v = movers::view(&dir, 60).unwrap();
    assert_eq!((get(&v, "SUZLON")["at"].as_str(), get(&v, "SUZLON")["price"].as_f64()), (Some("09:26"), Some(104.0)));
    assert_eq!(v["closed"], true);
    // no price at 10:15 that day, so it says nothing about the early ones
    assert_eq!((v["days"][0]["early"].as_i64(), v["days"][0]["after_pct"].is_null()), (Some(0), true));

    // stopped before the close: a start just after it still saves the closing prices
    let c = movers::open(&dir).unwrap();
    c.execute("UPDATE days SET closed = 0", []).unwrap();
    assert!(run(&Market::new(d(23), 15, 31), &t.0).unwrap().contains("closing prices, after a run that was cut short"));
    // a holiday
    assert!(run(&Market::new(d(26), 9, 14), &t.0).unwrap().contains("no session today"));
}

#[test]
fn what_a_quote_says() {
    let q = |v: Value| recorder::quotes::parse_quotes(json!({"data": {"A": v}}).to_string().as_bytes()).unwrap().remove("A").unwrap();
    let s = movers::Seen::of(&q(json!({"live_price": 110, "prev_close": "100", "day_open": 102, "day_high": 109, "volume": 1000}))).unwrap();
    assert!((s.pct() - 10.0).abs() < 1e-9 && s.high == 110.0 && s.value == 110_000.0 && !s.locked);
    // nothing traded, no last close, a share that was consolidated
    assert_eq!(movers::Seen::of(&q(json!({"live_price": 0, "prev_close": 100}))), None);
    assert_eq!(movers::Seen::of(&q(json!({"live_price": 10}))), None);
    assert_eq!(movers::Seen::of(&q(json!({"live_price": 500, "prev_close": 100, "day_open": 498}))), None);
}
