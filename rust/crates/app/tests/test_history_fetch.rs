//! The desk parts of tests/test_history_fetch.py: fetching, keeping and deleting past days through the desk, the
//! evening fetch and the backfill, live recording labels, demo days, and the index strip. NSE and INDstocks are
//! fakes (nothing leaves the machine).

mod common;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use app::feed::DeskFeed;
use app::state::DeskState;
use chrono::{Duration, NaiveDate};
use common::*;
use dcore::clock::{day_bounds, now_local, previous_trading_days, session_bounds, Dt};
use dcore::model::ChainFrame;
use dcore::Settings;
use feeds::feeds::FeedResult;
use serde_json::{json, Value};
use server::{handle_request, Desk};
use store::history_days as hist;
use store::util::zip_single;

fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

fn expiry() -> NaiveDate {
    d(2026, 12, 15)
}

fn strikes() -> Vec<i64> {
    (0..9).map(|i| 25700 + 50 * i).collect()
}

fn udiff_file(day: NaiveDate) -> Vec<u8> {
    let (oi_base, spot) = (1000, 25900.0);
    let cols = "TradDt,TckrSymb,FinInstrmTp,XpryDt,StrkPric,OptnTp,OpnPric,HghPric,LwPric,ClsPric,SttlmPric,OpnIntrst,TtlTradgVol,UndrlygPric";
    let mut lines = vec![cols.to_string()];
    let r = |x: f64| dcore::pyjson::py_float_repr(x);
    for k in strikes() {
        for side in ["CE", "PE"] {
            let close = if side == "CE" { (spot - k as f64).max(0.0) + 50.0 } else { (k as f64 - spot).max(0.0) + 50.0 };
            lines.push(format!("{day},NIFTY,IDO,{},{k}.00,{side},{},{},{},{},{},{},5000,{}", expiry(), r(close + 5.0), r(close + 20.0), r(close - 20.0), r(close), r(close), oi_base + k / 10, r(spot)));
        }
    }
    lines.push(format!("{day},BANKNIFTY,IDO,{},50000.00,CE,1,1,1,1,1,1,1,1", expiry()));
    zip_single("file.csv", lines.join("\n").as_bytes())
}

const INDEX_FILE: &str = "Index Name,Index Date,Open Index Value,High Index Value,Low Index Value,Closing Index Value,Points Change,Change(%),Volume\n\
Nifty 50,10-12-2026,25891.15,26008,25704,25719.45,-243.9,-.94,1\n\
India VIX,10-12-2026,14.45,14.6,13.9,14.52,0.07,.48,-\n";

/// http_get for NSE: the UDiFF file for each day given, the index file for any day.
fn fake_nse(days: &[NaiveDate]) -> impl Fn(&str) -> Result<Option<Vec<u8>>, String> {
    let files: BTreeMap<NaiveDate, Vec<u8>> = days.iter().map(|x| (*x, udiff_file(*x))).collect();
    move |url: &str| {
        if url.contains("ind_close_all") {
            return Ok(Some(INDEX_FILE.as_bytes().to_vec()));
        }
        Ok(files.iter().find(|(day, _)| url.contains(&day.format("%Y%m%d").to_string())).map(|(_, raw)| raw.clone()))
    }
}

/// INDstocks' history endpoints: steady 5-minute candles for every code asked.
struct FakeIndstocks {
    day: NaiveDate,
}

impl FakeIndstocks {
    fn candles(&self, base: f64) -> Value {
        let start = session_bounds(self.day, &Settings::default()).0;
        let c: Vec<Value> = (0..75)
            .map(|i| json!({"ts": (start + Duration::minutes(5 * i)).timestamp(), "o": base + i as f64, "h": base + i as f64 + 2.0,
                            "l": base + i as f64 - 2.0, "c": base + i as f64 + 0.5, "v": 100}))
            .collect();
        json!({"candles": c})
    }
}

impl hist::BrokerGet for FakeIndstocks {
    fn get_json(&self, path: &str, params: &[(&str, String)], _timeout: f64) -> Result<Value, String> {
        let p = |k: &str| params.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone()).unwrap_or_default();
        let sides = ["CE", "PE"];
        if path == "/market/instruments/expired/contracts" {
            let rows: Vec<Value> = strikes().iter().flat_map(|k| sides.iter().map(move |s| json!({"trading_symbol": format!("NIFTY26DEC15{k}{s}"), "strike_price": k, "option_type": s}))).collect();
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
            let data: serde_json::Map<String, Value> = p("trading-symbols").split(',').map(|s| (s.to_string(), self.candles(40.0))).collect();
            return Ok(json!({"data": data}));
        }
        if path.starts_with("/market/historical/") {
            let data: serde_json::Map<String, Value> = p("scrip-codes")
                .split(',')
                .map(|c| {
                    let base = match c {
                        "NIDX_40000001" => 25900.0,
                        "NIDX_40000107" => 14.0,
                        _ => 40.0,
                    };
                    (c.to_string(), self.candles(base))
                })
                .collect();
            return Ok(json!({"data": data}));
        }
        if path.ends_with("expiries") {
            return Ok(json!({"data": [expiry().to_string()]}));
        }
        panic!("{path}")
    }
}

fn local(y: i32, m: u32, day: u32, h: u32, mi: u32) -> Dt {
    at(y, m, day, h, mi)
}

fn fetched_frame(day: NaiveDate) -> ChainFrame {
    let nse = fake_nse(&[day]);
    hist::fetch_day(day, None, &Settings::default(), &nse, Some(day + Duration::days(1)), None, None).unwrap().frames.remove(0).0
}

fn store_with_day(state: &DeskState, day: NaiveDate, source: &str) {
    let mut frame = fetched_frame(day);
    frame.source = match source {
        "demo" => "synthetic".into(),
        "fetched" => hist::SOURCE_EOD.into(),
        _ => "indstocks".into(),
    };
    state.fresh_store().unwrap().save_frame(&frame, "eod").unwrap();
}

fn day_info(view: &Value) -> HashMap<String, Value> {
    view["day_info"].as_array().unwrap().iter().map(|x| (s(&x["day"]).to_string(), x.clone())).collect()
}

fn history(state: &DeskState, body: Value, offline: bool) -> (u16, Value) {
    let (status, p) = handle_request(state, "POST", "/data/history", &serde_json::to_vec(&body).unwrap(), offline);
    (status, p.json().cloned().unwrap())
}

#[test]
fn desk_fetch_keep_delete_and_offline_refusal() {
    let dir = TmpDir::new("hist-desk");
    let state = desk(&dir, 7);
    let day = d(2026, 12, 9);
    let nse = fake_nse(&[day]);
    let out = state.history_fetch(day, Some(&nse)).unwrap();
    assert!(out["saved"] == 1 && s(&out["describe"]).contains("NSE closing chain ✓"), "{out}");

    let view = get(&state, "/data/captures?day=2026-12-09");
    assert!(day_info(&view)["2026-12-09"]["label"] == "Fetched" && view["can_fetch"] == true);

    let (status, view) = history(&state, json!({"action": "keep", "day": "2026-12-09"}), false);
    assert!(status == 200 && day_info(&view)["2026-12-09"]["keep"] == true);

    let (status, view) = history(&state, json!({"action": "fetch", "day": "2026-12-08"}), true);
    assert!(status == 400 && s(&view["error"]).contains("desk server"), "{view}");
    let (_, p) = handle_request(&*state, "GET", "/data/captures", &[], true);
    assert_eq!(p.json().unwrap()["can_fetch"], false);

    let (status, view) = history(&state, json!({"action": "delete", "day": "2026-12-09"}), false);
    assert!(status == 200 && !day_info(&view).contains_key("2026-12-09"));
    state.close();
}

#[test]
fn evening_housekeeping_fetches_the_day_once() {
    let dir = TmpDir::new("hist-evening");
    let state = desk(&dir, 7);
    let nse = fake_nse(&[d(2026, 12, 9)]);
    let early = state.history_housekeeping_with(Some(local(2026, 12, 9, 17, 0)), Some(&nse)).unwrap();
    assert!(early.get("fetched").is_none());
    let done = state.history_housekeeping_with(Some(local(2026, 12, 9, 18, 50)), Some(&nse)).unwrap();
    assert_eq!(done["fetched"]["saved"], 1);
    let again = state.history_housekeeping_with(Some(local(2026, 12, 9, 19, 30)), Some(&nse)).unwrap();
    assert!(again.get("fetched").is_none());
    state.close();
}

#[test]
fn live_recording_every_five_minutes_and_labelled() {
    let dir = TmpDir::new("hist-live");
    let state = desk(&dir, 7);
    let store = state.fresh_store().unwrap();
    let mut frame = fetched_frame(d(2026, 12, 9));
    let mut saved = vec![];
    for minute in [0, 3, 5, 9, 10] {
        frame.ts = local(2026, 12, 9, 10, minute);
        saved.push(state.record_live(&frame, &store));
    }
    assert_eq!(saved, [true, false, true, false, true]);
    assert_eq!(hist::day_list(&store, &local(2026, 12, 9, 12, 0), &Settings::default()).unwrap()[0]["label"], "Recorded");
    state.close();
}

fn backfill_all(state: &DeskState, now: Dt, nse: hist::HttpGet) -> BTreeMap<String, i64> {
    let mut seen = BTreeMap::new();
    for i in 0..20 {
        let out = state.history_housekeeping_with(Some(now + Duration::minutes(i)), Some(nse)).unwrap();
        match out.get("backfill") {
            None | Some(Value::Null) => return seen,
            Some(b) => {
                seen.insert(s(&b["day"]).to_string(), b["saved"].as_i64().unwrap());
            }
        }
    }
    panic!("the backfill did not finish")
}

#[test]
fn backfill_replaces_demo_days_and_fills_missing_ones_newest_first() {
    let dir = TmpDir::new("hist-backfill");
    let state = desk(&dir, 7);
    let t0 = local(2026, 12, 11, 9, 0);
    for day in [d(2026, 12, 9), d(2026, 12, 10)] {
        // what --fill-days used to leave behind
        store_with_day(&state, day, "demo");
        hist::register_day(&state.fresh_store().unwrap(), day, "demo", &t0, None, true).unwrap();
    }
    let days: Vec<NaiveDate> = [4, 8, 9, 10].iter().map(|x| d(2026, 12, *x)).collect(); // 7 Dec: no NSE file
    let nse = fake_nse(&days);
    let now = local(2026, 12, 11, 10, 0);
    let done: Vec<Option<Value>> = (0..6)
        .map(|i| state.history_housekeeping_with(Some(now + Duration::minutes(i)), Some(&nse)).unwrap().get("backfill").cloned().filter(|v| !v.is_null()))
        .collect();
    let got: Vec<(String, i64)> = done.iter().flatten().map(|b| (s(&b["day"]).to_string(), b["saved"].as_i64().unwrap())).collect();
    let want: Vec<(String, i64)> = [("2026-12-10", 1), ("2026-12-09", 1), ("2026-12-08", 1), ("2026-12-07", 0)].iter().map(|(a, b)| (a.to_string(), *b)).collect();
    assert_eq!(got, want);
    assert!(done[4].is_none() && done[5].is_none()); // 7 Dec is not asked for again today; 4 Dec is past the window
    let labels: BTreeMap<String, String> = hist::day_list(&state.fresh_store().unwrap(), &now, &Settings::default())
        .unwrap()
        .iter()
        .map(|x| (s(&x["day"]).to_string(), s(&x["label"]).to_string()))
        .collect();
    let want: BTreeMap<String, String> = [("2026-12-10", "Fetched"), ("2026-12-09", "Fetched"), ("2026-12-08", "Fetched")].iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
    assert_eq!(labels, want);
    let next_day = local(2026, 12, 12, 10, 0); // a new day: 7 Dec is tried once more
    assert!(backfill_all(&state, next_day, &nse).contains_key("2026-12-07"));
    state.close();
}

#[test]
fn backfill_gets_5_minute_prices_once_indstocks_connects() {
    let dir = TmpDir::new("hist-ind");
    let state = desk(&dir, 7);
    let day = d(2026, 12, 9);
    let nse = fake_nse(&[day]);
    let now = local(2026, 12, 10, 10, 0);
    assert_eq!(backfill_all(&state, now, &nse)["2026-12-09"], 1); // closing chain only
    assert!(backfill_all(&state, now, &nse).is_empty()); // each day is tried once a day
    *state.history_feed_override.lock() = Some(Arc::new(FakeIndstocks { day })); // INDstocks connects
    let again = backfill_all(&state, now + Duration::minutes(30), &nse);
    assert!(again["2026-12-09"] > 70, "{again:?}"); // the full 5-minute day
    assert!(backfill_all(&state, now + Duration::hours(1), &nse).is_empty());
    state.close();
}

#[test]
fn demo_days_start_at_the_real_nifty_of_that_day() {
    let dir = TmpDir::new("hist-demo");
    let state = desk(&dir, 7);
    let cfg = Settings::default();
    let store = state.fresh_store().unwrap();
    let day = previous_trading_days(now_local(&cfg).date_naive() - Duration::days(1), 1, &store.holidays().unwrap())[0];
    store.save_daily_bar(day, 25891.15, 26008.0, 25704.0, 25719.45, 14.52, "test").unwrap();
    assert_eq!(state.fill_demo(1).unwrap()["written_days"], json!([dcore::clock::date_iso(day)]));
    let (a, b) = day_bounds(day, &cfg);
    let first = store.captures_between(&a, &b, &["intraday", "eod"]).unwrap()[0].clone();
    let spot = store.load_frame(first.capture_id).unwrap().spot;
    assert!((spot - 25891.15).abs() < 150.0, "{spot}");
    state.close();
}

#[test]
fn nse_index_file_gives_the_whole_day_and_a_fetch_stores_it() {
    let dir = TmpDir::new("hist-index");
    let state = desk(&dir, 7);
    let day = d(2026, 12, 9);
    let nse = fake_nse(&[day]);
    state.history_fetch(day, Some(&nse)).unwrap();
    let bar = state.fresh_store().unwrap().daily_bars(Some(day), Some(day)).unwrap()[0].clone();
    assert_eq!((bar.open, bar.high, bar.low, bar.close, bar.source.as_deref().unwrap()), (Some(25891.15), Some(26008.0), Some(25704.0), Some(25719.45), "nse"));
    state.close();
}

#[test]
fn history_strip_shows_the_days_figures_and_the_snapshots_price() {
    let dir = TmpDir::new("hist-strip");
    let state = desk(&dir, 7);
    let store = state.fresh_store().unwrap();
    store.save_daily_bar(d(2026, 12, 9), 25937.9, 26041.85, 25840.2, 25963.35, 14.45, "nse").unwrap();
    store.save_daily_bar(d(2026, 12, 10), 25891.15, 26008.0, 25704.0, 25719.45, 14.52, "nse").unwrap();
    let strip = state.index_strip(&json!({"mode": "stored", "ts": "2026-12-10T10:00:00+05:30", "spot": 25800.0})).unwrap();
    let nifty = &strip["items"][0];
    assert!(strip["history"] == true && strip["items"].as_array().unwrap().len() == 1);
    assert_eq!(
        [&nifty["prev_close"], &nifty["open"], &nifty["high"], &nifty["low"], &nifty["close"]].map(f),
        [25963.35, 25891.15, 26008.0, 25704.0, 25719.45]
    );
    assert!(f(&nifty["ltp"]) == 25800.0 && (f(&nifty["change"]) - (25800.0 - 25963.35)).abs() < 1e-6);
    assert!(s(&strip["note"]).contains("Thu 10 Dec 2026") && s(&strip["note"]).contains("NSE"), "{strip}");
    let empty = state.index_strip(&json!({"mode": "stored", "ts": "2017-12-15T15:35:00+05:30", "spot": 10333.25})).unwrap();
    assert!(empty["items"][0]["open"].is_null() && s(&empty["note"]).contains("no open"));
    state.close();
}

#[test]
fn live_strip_waits_for_the_open_and_the_close() {
    let dir = TmpDir::new("hist-livestrip");
    let state = desk(&dir, 7);
    let strip = json!({"live": true, "items": [{"key": "NIFTY", "name": "Nifty 50", "ltp": 25900.0, "prev_close": 25719.45,
                                                 "open": 25800.0, "high": 25880.0, "low": 25750.0}]});
    let pre = state.live_session(&strip, Some(local(2026, 12, 11, 8, 50)));
    assert!(pre["session"] == "pre" && pre["items"][0]["open"].is_null() && pre["items"][0]["close"].is_null());
    let live = state.live_session(&strip, Some(local(2026, 12, 11, 11, 0)))["items"][0].clone();
    assert!(live["open"] == 25800.0 && live["close"].is_null() && live["high"] == 25900.0); // the price now counts
    let closed = state.live_session(&strip, Some(local(2026, 12, 11, 15, 31)))["items"][0].clone();
    assert_eq!(closed["close"], 25900.0);
    let weekend = state.live_session(&strip, Some(local(2026, 12, 12, 11, 0)));
    assert!(weekend["session"] == "closed" && weekend["items"][0]["close"] == 25900.0);
    state.close();
}

/// A broker that only gives the three indices.
struct IndexFeed;

impl DeskFeed for IndexFeed {
    fn name(&self) -> String {
        "kite".into()
    }
    fn fetch_frame(&self, _now: &Dt) -> FeedResult<ChainFrame> {
        unreachable!()
    }
    fn status(&self) -> Value {
        json!({})
    }
    fn fetch_indices(&self) -> Option<FeedResult<Vec<Value>>> {
        Some(Ok([("NIFTY", "Nifty 50"), ("BANKNIFTY", "Bank Nifty"), ("SENSEX", "Sensex")]
            .iter()
            .map(|(k, n)| json!({"key": k, "name": n, "ltp": 100.0, "prev_close": 99.0, "change": 1.0, "change_pct": 1.0, "open": 99.5, "high": 100.5, "low": 99.0}))
            .collect()))
    }
}

#[test]
fn simulation_tab_gets_the_same_three_indices() {
    let dir = TmpDir::new("hist-simlab-idx");
    let state = desk(&dir, 7);
    let strip = get(&state, "/data/indices?for=simlab");
    let keys: Vec<&str> = strip["items"].as_array().unwrap().iter().map(|i| s(&i["key"])).collect();
    assert_eq!(keys, ["NIFTY", "BANKNIFTY", "SENSEX"]);
    assert!(strip["live"] == false && f(&strip["items"][0]["ltp"]) == state.with_inner(|g| g.simlab.sim_spot)); // no broker: the sim's Nifty
    assert!(s(&strip["note"]).contains("simulation's"));

    state.with_inner(|g| {
        g.live_feed = Some(Arc::new(IndexFeed)); // a broker: the same live box as the market page
        g.index_cache = None;
    });
    let strip = get(&state, "/data/indices?for=simlab");
    assert!(strip["live"] == true && strip["items"].as_array().unwrap().len() == 3 && strip.get("session").is_some());
    assert_eq!(strip["note"], "Live index prices; the positions below are the simulation's.");
    assert_eq!(call(&state, "GET", "/data/indices?for=market", None).0, 400);
    state.with_inner(|g| g.live_feed = None);
    state.close();
}
