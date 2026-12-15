//! Port of tests/test_option_fetch.py.
mod common;

use chrono::NaiveDate;
use common::*;
use dcore::model::Kind;
use flate2::read::GzDecoder;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Read;
use store::history_days::{Candles, Contracts, HistorySource};
use store::option_fetch::*;

struct FakeHist {
    expiries: Vec<NaiveDate>,
    asked: Mutex<Vec<(NaiveDate, Vec<String>)>>,
}

impl HistorySource for FakeHist {
    fn json(&self, _path: &str, params: &[(&str, String)]) -> Result<Value, String> {
        let p = |k: &str| params.iter().find(|(n, _)| *n == k).unwrap().1.clone();
        let lo = dcore::clock::parse_date(&p("expiry_from")).unwrap();
        let hi = dcore::clock::parse_date(&p("expiry_to")).unwrap();
        Ok(json!({"data": self.expiries.iter().filter(|e| lo <= **e && **e <= hi).map(|e| e.to_string()).collect::<Vec<_>>()}))
    }

    fn contracts(&self, expiry: NaiveDate, _today: NaiveDate) -> Result<Contracts, String> {
        let mut out = Contracts::new();
        for k in [24000.0, 24500.0, 25000.0, 26500.0] {
            for kind in [Kind::Upper, Kind::Lower] {
                out.insert((dcore::model::strike_key(k), kind), (k, format!("N{}{}{}", expiry.format("%m%d"), k as i64, kind.value())));
            }
        }
        Ok(out)
    }

    fn expired_candles(&self, symbols: &[String], day: NaiveDate, _interval: i64) -> Result<Candles, String> {
        let mut s = symbols.to_vec();
        s.sort();
        self.asked.lock().push((day, s));
        Ok(symbols.iter().map(|s| (s.clone(), vec![json!({"ts": 1, "o": 10, "h": 11, "l": 9, "c": 10.5, "v": 5})])).collect())
    }
}

#[test]
fn a_day_waits_until_its_expiries_have_expired() {
    let expired = [d(2025, 4, 3), d(2025, 4, 9)];
    let ranges = [(d(2025, 4, 1), 24400.0, 24600.0), (d(2025, 4, 7), 24400.0, 24600.0)];
    let todo = complete_days(&ranges, &expired, &BTreeMap::new(), EXPIRIES);
    assert_eq!(todo.iter().map(|(day, _, _, p)| (*day, p.clone())).collect::<Vec<_>>(), [(d(2025, 4, 1), expired.to_vec())]);
    assert!(complete_days(&ranges, &expired, &BTreeMap::from([(d(2025, 4, 1), 2)]), EXPIRIES).is_empty());
    assert_eq!(complete_days(&ranges, &expired, &BTreeMap::from([(d(2025, 4, 1), 1)]), EXPIRIES).len(), 1);
}

#[test]
fn fetch_writes_complete_days_and_the_index() {
    let dir = TempDir::new("optfetch");
    let hist = FakeHist { expiries: vec![d(2025, 4, 3), d(2025, 4, 9), d(2025, 4, 17)], asked: Mutex::new(vec![]) };
    let ranges = [(d(2025, 4, 1), 24400.0, 24600.0), (d(2025, 4, 7), 24400.0, 24600.0), (d(2025, 4, 15), 24400.0, 24600.0)];
    let no_sleep = |_: f64| {};
    let res = fetch_missing(&hist, &ranges, dir.path(), d(2025, 4, 18), Some(1), &no_sleep).unwrap();
    assert_eq!(res, FetchCounts { days: 1, candles: 12, waiting: 1, stored: 1 });
    {
        let asked = hist.asked.lock();
        assert_eq!(asked[0].1[0], "N040324000L");
        assert_eq!(asked[0].1.len(), 6);
    }
    let res = fetch_missing(&hist, &ranges, dir.path(), d(2025, 4, 18), None, &no_sleep).unwrap();
    assert_eq!((res.days, res.stored), (1, 2));
    assert_eq!(day_index(dir.path()).unwrap(), BTreeMap::from([(d(2025, 4, 1), 2), (d(2025, 4, 7), 2)]));
    let mut text = String::new();
    GzDecoder::new(std::fs::File::open(dir.join("2025-04-07.csv.gz")).unwrap()).read_to_string(&mut text).unwrap();
    let mut lines = text.lines();
    assert_eq!(lines.next().unwrap(), "expiry,strike,kind,ts,open,high,low,close,volume");
    assert_eq!(lines.next().unwrap(), "2025-04-09,24000.0,U,1,10,11,9,10.5,5");
    assert_eq!(std::fs::read_to_string(dir.join("index.json")).unwrap(), "{\n\"2025-04-01\": 2,\n\"2025-04-07\": 2\n}");
}

#[test]
fn old_files_join_the_index() {
    let dir = TempDir::new("optfetch");
    let line = OptionLine {
        expiry: "2025-03-27".into(),
        strike: 23000.0,
        kind: "U".into(),
        values: [json!(1), json!(1), json!(1), json!(1), json!(1), json!(0)],
    };
    write_day(&dir.join("2025-03-24.csv.gz"), &[line]).unwrap();
    assert_eq!(day_index(dir.path()).unwrap(), BTreeMap::from([(d(2025, 3, 24), 1)]));
    assert!(dir.join("index.json").exists());
}

#[test]
fn retries_back_off_then_give_up() {
    struct Failing(Mutex<usize>);
    impl HistorySource for Failing {
        fn json(&self, _: &str, _: &[(&str, String)]) -> Result<Value, String> {
            *self.0.lock() += 1;
            Err("HTTP 429 Too Many Requests".into())
        }
        fn contracts(&self, _: NaiveDate, _: NaiveDate) -> Result<Contracts, String> {
            unreachable!()
        }
        fn expired_candles(&self, _: &[String], _: NaiveDate, _: i64) -> Result<Candles, String> {
            unreachable!()
        }
    }
    let waits = Mutex::new(vec![]);
    let sleep = |s: f64| waits.lock().push(s);
    let f = Failing(Mutex::new(0));
    assert!(expired_expiries(&f, d(2025, 4, 18), &sleep).is_err());
    assert_eq!(*f.0.lock(), 5);
    assert_eq!(*waits.lock(), [23.0, 26.0, 29.0, 32.0]);
}
