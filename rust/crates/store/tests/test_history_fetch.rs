//! Port of tests/test_history_fetch.py: NSE closing files, INDstocks 5-minute candles, labels and the keep.
//! The DeskState/webui tests of that file belong to the desk and are not ported here.
mod common;

use chrono::{Duration, NaiveDate};
use common::*;
use dcore::clock::{localize_naive, session_bounds};
use dcore::model::Kind;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use store::history_days as hist;
use store::telemetry::TelemetryStore;
use store::util::zip_single;

fn expiry() -> NaiveDate {
    d(2026, 12, 15)
}

fn strikes() -> Vec<i64> {
    (0..9).map(|i| 25700 + 50 * i).collect()
}

fn udiff_file(day: NaiveDate, oi_base: i64, spot: f64) -> Vec<u8> {
    let cols = "TradDt,TckrSymb,FinInstrmTp,XpryDt,StrkPric,OptnTp,OpnPric,HghPric,LwPric,ClsPric,SttlmPric,OpnIntrst,TtlTradgVol,UndrlygPric";
    let mut lines = vec![cols.to_string()];
    for k in strikes() {
        for side in ["CE", "PE"] {
            let close = if side == "CE" { (spot - k as f64).max(0.0) + 50.0 } else { (k as f64 - spot).max(0.0) + 50.0 };
            let r = |x: f64| dcore::pyjson::py_float_repr(x);
            lines.push(format!(
                "{},NIFTY,IDO,{},{k}.00,{side},{},{},{},{},{},{},5000,{}",
                day,
                expiry(),
                r(close + 5.0),
                r(close + 20.0),
                r(close - 20.0),
                r(close),
                r(close),
                oi_base + k / 10,
                r(spot)
            ));
        }
    }
    lines.push(format!("{day},BANKNIFTY,IDO,{},50000.00,CE,1,1,1,1,1,1,1,1", expiry()));
    zip_single("file.csv", lines.join("\n").as_bytes())
}

fn old_file() -> Vec<u8> {
    let text = "INSTRUMENT,SYMBOL,EXPIRY_DT,STRIKE_PR,OPTION_TYP,OPEN,HIGH,LOW,CLOSE,SETTLE_PR,CONTRACTS,VAL_INLAKH,OPEN_INT,CHG_IN_OI,TIMESTAMP,\n\
OPTIDX,NIFTY,28-Dec-2017,10300,CE,165.35,173.15,136.85,151.05,151.05,114298,1,3141975,0,15-DEC-2017,\n\
OPTIDX,NIFTY,28-Dec-2017,10300,PE,86.8,100.85,76.95,94.05,94.05,217946,1,3962925,0,15-DEC-2017,\n\
OPTIDX,NIFTY,28-Dec-2017,9000,PE,0,0,0,0,0.65,0,0,100,0,15-DEC-2017,\n\
FUTIDX,NIFTY,28-Dec-2017,0,XX,1,1,1,1,1,1,1,1,0,15-DEC-2017,\n";
    zip_single("file.csv", text.as_bytes())
}

const INDEX_FILE: &str = "Index Name,Index Date,Open Index Value,High Index Value,Low Index Value,Closing Index Value,Points Change,Change(%),Volume\n\
Nifty 50,10-12-2026,25891.15,26008,25704,25719.45,-243.9,-.94,1\n\
India VIX,10-12-2026,14.45,14.6,13.9,14.52,0.07,.48,-\n";

/// http_get for NSE: the UDiFF file for each day in `files`, the index file for any day.
fn fake_nse(files: BTreeMap<NaiveDate, Vec<u8>>) -> impl Fn(&str) -> Result<Option<Vec<u8>>, String> {
    move |url: &str| {
        if url.contains("ind_close_all") {
            return Ok(Some(INDEX_FILE.as_bytes().to_vec()));
        }
        for (day, raw) in &files {
            if url.contains(&day.format("%Y%m%d").to_string()) {
                return Ok(Some(raw.clone()));
            }
        }
        Ok(None)
    }
}

fn files(days: &[(NaiveDate, i64)]) -> BTreeMap<NaiveDate, Vec<u8>> {
    days.iter().map(|(d, oi)| (*d, udiff_file(*d, *oi, 25900.0))).collect()
}

/// Answers the INDstocks history endpoints with steady 5-minute candles for every code asked.
struct FakeIndstocks {
    day: NaiveDate,
    missing: HashSet<String>,
    paths: Mutex<Vec<String>>,
}

impl FakeIndstocks {
    fn new(day: NaiveDate) -> Self {
        FakeIndstocks { day, missing: HashSet::new(), paths: Mutex::new(vec![]) }
    }

    fn candles(&self, base: f64) -> Value {
        let start = session_bounds(self.day, &cfg()).0;
        let c: Vec<Value> = (0..75)
            .map(|i| {
                let i = i as f64;
                json!({"ts": (start + Duration::minutes(5 * i as i64)).timestamp(), "o": base + i, "h": base + i + 2.0,
                       "l": base + i - 2.0, "c": base + i + 0.5, "v": 100})
            })
            .collect();
        json!({"candles": c})
    }
}

impl hist::BrokerGet for FakeIndstocks {
    fn get_json(&self, path: &str, params: &[(&str, String)], _timeout: f64) -> Result<Value, String> {
        self.paths.lock().push(path.to_string());
        let p = |k: &str| params.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone()).unwrap_or_default();
        let sides = ["CE", "PE"];
        if path == "/market/instruments/expired/contracts" {
            let rows: Vec<Value> = strikes()
                .iter()
                .flat_map(|k| sides.iter().map(move |s| json!({"trading_symbol": format!("NIFTY26DEC15{k}{s}"), "strike_price": k, "option_type": s})))
                .collect();
            return Ok(json!({"data": rows}));
        }
        if path == "/market/instruments/search" {
            let rows: Vec<Value> = strikes()
                .iter()
                .flat_map(|k| sides.iter().map(move |s| (*k, *s)))
                .enumerate()
                .map(|(i, (k, s))| json!({"security_id": (1000 + i).to_string(), "strike_price": k, "option_type": s}))
                .collect();
            return Ok(json!({"data": {"count": rows.len(), "instruments": rows}}));
        }
        if path.starts_with("/market/historical/expired/") {
            let syms = p("trading-symbols");
            let syms: Vec<&str> = syms.split(',').collect();
            assert!(syms.len() <= hist::EXPIRED_BATCH);
            let mut data = serde_json::Map::new();
            for s in syms.into_iter().filter(|s| !self.missing.contains(*s)) {
                data.insert(s.into(), self.candles(40.0));
            }
            return Ok(json!({"data": data}));
        }
        if path.starts_with("/market/historical/") {
            let codes = p("scrip-codes");
            let codes: Vec<&str> = codes.split(',').collect();
            assert!(codes.len() <= hist::LIVE_BATCH);
            let mut data = serde_json::Map::new();
            for c in codes.into_iter().filter(|c| !self.missing.contains(*c)) {
                let base = match c {
                    "NIDX_40000001" => 25900.0,
                    "NIDX_40000107" => 14.0,
                    _ => 40.0,
                };
                data.insert(c.into(), self.candles(base));
            }
            return Ok(json!({"data": data}));
        }
        if path.ends_with("expiries") {
            return Ok(json!({"data": [expiry().to_string()]}));
        }
        panic!("{path}")
    }
}

fn local(y: i32, m: u32, dd: u32, h: u32, mi: u32) -> dcore::clock::Dt {
    localize_naive(d(y, m, dd).and_hms_opt(h, mi, 0).unwrap(), &cfg())
}

#[test]
fn parse_both_nse_formats() {
    let new = hist::parse_bhavcopy(&udiff_file(d(2026, 12, 10), 1000, 25900.0), "NIFTY").unwrap();
    assert_eq!(new.len(), strikes().len() * 2);
    assert!(new.iter().all(|r| r.expiry == expiry()));
    let call = new.iter().find(|r| r.strike == 25800.0 && r.kind == Kind::Upper).unwrap();
    assert_eq!((call.close, call.oi, call.underlying), (150.0, 1000.0 + 2580.0, 25900.0));

    let old = hist::parse_bhavcopy(&old_file(), "NIFTY").unwrap();
    let mut keys: Vec<(i64, &str)> = old.iter().map(|r| (r.strike as i64, r.kind.value())).collect();
    keys.sort();
    assert_eq!(keys, [(9000, "L"), (10300, "L"), (10300, "U")]);
    assert_eq!(old.iter().find(|r| r.strike == 9000.0).unwrap().close, 0.65);
    assert_eq!(old.iter().find(|r| r.kind == Kind::Upper).unwrap().oi, 3141975.0);
}

#[test]
fn old_days_use_the_old_file_url() {
    let seen = Mutex::new(vec![]);
    let get = |url: &str| -> Result<Option<Vec<u8>>, String> {
        seen.lock().push(url.to_string());
        Ok(None)
    };
    hist::nse_bhavcopy(d(2017, 12, 15), &get).unwrap();
    assert_eq!(
        *seen.lock(),
        ["https://nsearchives.nseindia.com/content/historical/DERIVATIVES/2017/DEC/fo15DEC2017bhav.csv.zip"]
    );
    seen.lock().clear();
    hist::nse_bhavcopy(d(2026, 12, 9), &get).unwrap();
    assert!(seen.lock()[0].ends_with("BhavCopy_NSE_FO_0_0_0_20261209_F_0000.csv.zip"));
}

#[test]
fn without_indstocks_a_day_is_the_closing_chain_only() {
    let day = d(2026, 12, 9);
    let nse = fake_nse(files(&[(day, 1000)]));
    let got = hist::fetch_day(day, None, &cfg(), &nse, Some(d(2026, 12, 10)), None, None).unwrap();
    assert_eq!(got.frames.iter().map(|(_, k)| k.as_str()).collect::<Vec<_>>(), ["eod"]);
    let frame = &got.frames[0].0;
    assert_eq!((frame.spot, frame.vix, frame.rows.len()), (25719.45, 14.52, strikes().len() * 2));
    assert_eq!(got.available["eod_chain"], json!(true));
    assert_eq!(got.available["nifty_intraday"], json!(false));
    assert_eq!(got.available["options_intraday"], json!(0));
    assert!(got.notes.iter().any(|n| n.contains("INDstocks is not connected")));
    assert!(hist::describe(&got.available).contains("NSE closing chain ✓"));
}

#[test]
fn expired_day_full_replay_with_previous_day_oi() {
    let (day, prev) = (d(2026, 12, 9), d(2026, 12, 8));
    let feed = FakeIndstocks::new(day);
    let nse = fake_nse(files(&[(day, 5000), (prev, 1000)]));
    let got = hist::fetch_day(day, Some(&feed), &cfg(), &nse, Some(d(2026, 12, 20)), None, Some(3)).unwrap();
    let kinds: Vec<&str> = got.frames.iter().map(|(_, k)| k.as_str()).collect();
    assert_eq!(kinds.iter().filter(|k| **k == "intraday").count(), 76);
    assert_eq!(*kinds.last().unwrap(), "eod");
    let first = &got.frames[0].0;
    let last_intra = &got.frames[got.frames.len() - 2].0;
    assert_eq!(first.ts, local(2026, 12, 9, 9, 15));
    assert_eq!(first.spot, 25900.0);
    assert_eq!(last_intra.ts, local(2026, 12, 9, 15, 30));
    assert_eq!(first.rows.len(), 14);
    assert_eq!(first.lookup(expiry(), 25900.0, Kind::Upper).unwrap().oi, 1000.0 + 2590.0);
    assert_eq!(last_intra.lookup(expiry(), 25900.0, Kind::Upper).unwrap().volume, 75.0 * 100.0);
    assert_eq!(got.frames.last().unwrap().0.lookup(expiry(), 25900.0, Kind::Upper).unwrap().oi, 5000.0 + 2590.0);
    assert_eq!(got.available["options_intraday"], json!(14));
    assert_eq!(got.available["start_oi_from"], json!("2026-12-08"));
    let paths = feed.paths.lock();
    assert!(paths.iter().any(|p| p == "/market/instruments/expired/contracts"));
    assert!(paths.iter().any(|p| p.starts_with("/market/historical/expired/")));
}

#[test]
fn live_expiry_uses_the_live_endpoint_in_batches_of_five() {
    let day = d(2026, 12, 10);
    let feed = FakeIndstocks::new(day);
    let nse = fake_nse(BTreeMap::new());
    let got = hist::fetch_day(day, Some(&feed), &cfg(), &nse, Some(day), None, Some(2)).unwrap();
    assert!(got.notes.iter().any(|n| n.contains("not out yet")));
    assert!(!got.frames.is_empty() && got.frames.last().unwrap().1 == "eod");
    let paths = feed.paths.lock();
    assert!(paths.iter().any(|p| p == "/market/instruments/search"));
    assert!(!paths.iter().any(|p| p.contains("expired")));
}

#[test]
fn missing_option_candles_are_reported_not_invented() {
    let day = d(2026, 12, 9);
    let mut feed = FakeIndstocks::new(day);
    for k in strikes() {
        for s in ["CE", "PE"] {
            feed.missing.insert(format!("NIFTY26DEC15{k}{s}"));
        }
    }
    let nse = fake_nse(files(&[(day, 1000)]));
    let got = hist::fetch_day(day, Some(&feed), &cfg(), &nse, Some(d(2026, 12, 20)), None, None).unwrap();
    assert_eq!(got.frames.iter().map(|(_, k)| k.as_str()).collect::<Vec<_>>(), ["eod"]);
    assert_eq!(got.available["nifty_intraday"], json!(true));
    assert_eq!(got.available["options_intraday"], json!(0));
    assert!(got.notes.iter().any(|n| n.contains("no 5-minute option prices")));
}

#[test]
fn weekend_and_future_days_are_refused() {
    let nse = fake_nse(BTreeMap::new());
    let err = hist::fetch_day(d(2026, 12, 5), None, &cfg(), &nse, Some(d(2026, 12, 10)), None, None).unwrap_err();
    assert!(err.contains("Saturday"), "{err}");
    let err = hist::fetch_day(d(2026, 12, 11), None, &cfg(), &nse, Some(d(2026, 12, 10)), None, None).unwrap_err();
    assert!(err.contains("not happened"));
}

fn store_with_day(store: &TelemetryStore, day: NaiveDate, source: &str) {
    let nse = fake_nse(files(&[(day, 1000)]));
    let mut frame = hist::fetch_day(day, None, &cfg(), &nse, Some(day + Duration::days(1)), None, None).unwrap().frames.remove(0).0;
    frame.source = match source {
        "demo" => "synthetic".into(),
        "fetched" => hist::SOURCE_EOD.into(),
        _ => "indstocks".into(),
    };
    store.save_frame(&frame, "eod").unwrap();
}

#[test]
fn last_five_trading_days_stay_and_fetched_days_go_the_next_day() {
    let dir = TempDir::new("hist");
    let cfg = cfg();
    let store = TelemetryStore::open(Some(&dir.db("h.db")), &cfg).unwrap();
    let t0 = local(2026, 12, 1, 19, 0); // Tuesday evening
    let (old, on_demand) = (d(2026, 11, 20), d(2026, 10, 15));
    for day in [old, d(2026, 11, 27), d(2026, 11, 30), d(2026, 12, 1), on_demand] {
        store_with_day(&store, day, "recorded");
    }
    hist::register_day(&store, old, "recorded", &(t0 - Duration::days(11)), None, false).unwrap();
    hist::register_day(&store, on_demand, "fetched", &t0, None, false).unwrap();
    let want: Vec<NaiveDate> = [25, 26, 27, 30].iter().map(|x| d(2026, 11, *x)).chain([d(2026, 12, 1)]).collect();
    assert_eq!(hist::recent_days(t0.date_naive(), &cfg, &Default::default()), want);
    let listed: BTreeMap<String, Value> =
        hist::day_list(&store, &t0, &cfg).unwrap().into_iter().map(|x| (x["day"].as_str().unwrap().to_string(), x)).collect();
    assert_eq!(listed["2026-12-01"]["recent"], json!(true));
    assert_eq!(listed["2026-12-01"]["expires"], json!("2026-12-08"));
    assert_eq!(listed["2026-11-27"]["expires"], json!("2026-12-04"));
    assert_eq!(listed["2026-10-15"]["recent"], json!(false));
    assert_eq!(listed["2026-10-15"]["expires"], json!("2026-12-02"));

    assert_eq!(hist::rotate(&store, &t0, &cfg).unwrap(), ["2026-11-20"]);
    assert!(store.capture_days().unwrap().contains(&on_demand));
    hist::set_keep(&store, d(2026, 11, 30), true).unwrap();

    assert_eq!(hist::rotate(&store, &local(2026, 12, 2, 8, 0), &cfg).unwrap(), ["2026-10-15"]);
    assert_eq!(hist::rotate(&store, &local(2026, 12, 8, 8, 0), &cfg).unwrap(), ["2026-12-01", "2026-11-27"]);
    assert_eq!(store.capture_days().unwrap(), [d(2026, 11, 30)]);
    let rows: i64 = store.conn().query_row("SELECT COUNT(*) FROM chain_rows", [], |r| r.get(0)).unwrap();
    assert_eq!(rows as usize, strikes().len() * 2);
    assert!(hist::set_keep(&store, d(2026, 1, 1), true).is_err());
}

#[test]
fn legacy_days_are_labelled_from_their_snapshots() {
    let dir = TempDir::new("hist");
    let cfg = cfg();
    let store = TelemetryStore::open(Some(&dir.db("h.db")), &cfg).unwrap();
    store_with_day(&store, d(2026, 12, 7), "demo");
    store_with_day(&store, d(2026, 12, 8), "fetched");
    let labels: BTreeMap<String, String> = hist::day_list(&store, &local(2026, 12, 10, 9, 0), &cfg)
        .unwrap()
        .into_iter()
        .map(|x| (x["day"].as_str().unwrap().to_string(), x["label"].as_str().unwrap().to_string()))
        .collect();
    assert_eq!(labels["2026-12-07"], "Demo");
    assert_eq!(labels["2026-12-08"], "Fetched");
    assert_eq!(labels.len(), 2);
}

#[test]
fn nse_index_file_gives_the_whole_day_and_a_fetch_stores_it() {
    let day = d(2026, 12, 9);
    let idx = hist::nse_index_close(day, &fake_nse(BTreeMap::new())).unwrap();
    let n = idx.nifty.clone().unwrap();
    assert_eq!((n.high, n.low), (26008.0, 25704.0));
    assert!((n.prev_close - 25963.35).abs() < 1e-6);
    // the save half of the Python test goes through DeskState.history_fetch, which calls save_fetched:
    let dir = TempDir::new("hist");
    let cfg = cfg();
    let store = TelemetryStore::open(Some(&dir.db("desk.db")), &cfg).unwrap();
    let got = hist::fetch_day(day, None, &cfg, &fake_nse(files(&[(day, 1000)])), Some(d(2026, 12, 10)), None, None).unwrap();
    assert_eq!(hist::save_fetched(&store, &got, &local(2026, 12, 10, 9, 0)).unwrap(), 1);
    let bar = store.daily_bars(Some(day), Some(day)).unwrap()[0].clone();
    assert_eq!(
        (bar.open, bar.high, bar.low, bar.close, bar.source.as_deref()),
        (Some(25891.15), Some(26008.0), Some(25704.0), Some(25719.45), Some("nse"))
    );
    let listed = hist::day_list(&store, &local(2026, 12, 10, 9, 0), &cfg).unwrap();
    assert_eq!(listed[0]["label"], json!("Fetched"));
    assert!(listed[0]["describe"].as_str().unwrap().contains("NSE closing chain ✓"));
    assert_eq!(hist::delete_day(&store, day).unwrap(), 1);
    assert!(hist::day_list(&store, &local(2026, 12, 10, 9, 0), &cfg).unwrap().is_empty());
}
