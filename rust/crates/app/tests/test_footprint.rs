//! tests/test_footprint.py::test_desk_records_live_ticks: ticks from the live feed build the footprint.

mod common;

use chrono::Duration;
use common::*;
use serde_json::json;
use server::Desk;

#[test]
fn desk_records_live_ticks() {
    let dir = TmpDir::new("footprint");
    let d = desk(&dir, 7);
    let t0 = chrono::NaiveDate::from_ymd_opt(2026, 12, 9).unwrap().and_hms_opt(9, 15, 0).unwrap();
    for (i, (px, vol)) in [(120.0, 1000), (120.5, 1450), (120.0, 1600)].into_iter().enumerate() {
        let ts = (t0 + Duration::seconds(i as i64)).format("%Y-%m-%dT%H:%M:%S").to_string();
        d.on_live_tick(&json!({"id": "42", "ws_code": "NSE_FO:42", "symbol": "NIFTY 24000 CE", "ltp": px,
                               "bid": 120.0, "ask": 120.5, "volume": vol, "ts": ts}));
    }
    let body = get(&d, "/data/footprint?tf=1");
    assert!(body["code"] == "NSE_FO:42" && body["live"] == true, "{body}");
    assert_eq!(f(&body["candles"][0]["volume"]), 600.0);
    let demo = get(&d, "/data/footprint?code=DEMO&tf=15&row=auto");
    assert!(!demo["candles"].as_array().unwrap().is_empty() && demo["live"] == false);
    d.close();
}
