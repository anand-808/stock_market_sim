//! Option chains of F&O stocks: the stock list from the instrument master, a live chain from INDstocks
//! (`segment=EQUITY` with the stock's own scrip id), and the simulated chain and its contract codes.
mod common;

use std::sync::Arc;

use common::*;
use dcore::clock::Dt;
use dcore::model::Kind;
use feeds::feeds::*;
use feeds::http::HttpResponse;
use feeds::stock_chain::*;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};

type Seen = Arc<Mutex<Vec<Vec<(String, Value)>>>>;

/// A master with RELIANCE (two expiries, lot 500), TCS (one expiry), a Nifty index option and an F&O-less
/// stock, and an option-chain answer for RELIANCE only.
fn stock_http(seen: Seen) -> Arc<dyn IndstocksHttp> {
    let index_csv = "EXCH,SEGMENT,SECURITY_ID\nNSE,NIFTY 50,40000001\nNSE,India VIX,40000107\n".to_string();
    let equity_csv = "EXCH,SEGMENT,SECURITY_ID,TRADING_SYMBOL,SYMBOL_NAME\nNSE,E,2885,RELIANCE,RELIANCE INDUSTRIES LTD\n\
                      NSE,E,99885,RELIANCE-BE,RELIANCE INDUSTRIES LTD BE\nNSE,E,11536,TCS,TATA CONSULTANCY SERVICES LTD\n\
                      NSE,E,777,NOFNO,NO OPTIONS LTD\nNSE,E,16669,BAJAJ-AUTO,BAJAJ AUTO LIMITED\n"
        .to_string();
    let mut fno = vec!["EXCH,SEGMENT,SECURITY_ID,INSTRUMENT_NAME,EXPIRY_CODE,TRADING_SYMBOL,STRIKE_PRICE,OPTION_TYPE,LOT_SIZE".to_string()];
    let mut strikes = Map::new();
    let mut sid = 80000;
    for exp in ["2026-12-29", "2027-01-26"] {
        for i in -3..=3 {
            let k = 2960 + i * 20;
            for opt in ["CE", "PE"] {
                fno.push(format!("NSE,D,{sid},OPTSTK,{exp},RELIANCE-{exp}-{k}-{opt},{k},{opt},500"));
                if exp == "2026-12-29" {
                    let leg = if opt == "CE" { "ce" } else { "pe" };
                    let e = strikes.entry(k.to_string()).or_insert_with(|| json!({}));
                    let ltp = if opt == "CE" { (2955.0 - k as f64).max(0.0) + 30.0 } else { (k as f64 - 2955.0).max(0.0) + 30.0 };
                    e[leg] = json!({"security_id": sid.to_string(), "last_price": ltp, "previous_close_price": ltp + 5.0, "oi": 4000,
                                    "previous_oi": 3000, "volume": 900, "top_bid_price": ltp - 0.5, "top_ask_price": ltp + 0.5, "iv": 24.0});
                }
                sid += 1;
            }
        }
    }
    fno.push("NSE,D,90001,OPTSTK,2026-12-29,TCS-2026-12-29-3400-CE,3400,CE,175".to_string());
    fno.push("NSE,D,90004,OPTSTK,2026-12-29,BAJAJ-AUTO-2026-12-29-9000-CE,9000,CE,75".to_string());
    fno.push("NSE,D,90002,OPTIDX,2026-12-29,NIFTY-2026-12-29-24000-CE,24000,CE,75".to_string());
    fno.push("NSE,D,90003,OPTSTK,2026-11-24,TCS-2026-11-24-3400-CE,3400,CE,175".to_string()); // expired
    let fno_csv = fno.join("\n") + "\n";
    Arc::new(move |url: &str, _h: &[(String, String)], params: &[(String, Value)], _t: f64| -> Result<HttpResponse, String> {
        let p = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or(Value::Null);
        if url.ends_with("/market/instruments") {
            let text = match p("source").as_str() {
                Some("index") => &index_csv,
                Some("equity") => &equity_csv,
                Some("fno") => &fno_csv,
                _ => return Ok(HttpResponse::new(404, "not found")),
            };
            return Ok(HttpResponse::new(200, text.clone()));
        }
        if url.ends_with("/market/option-chain") {
            seen.lock().push(params.to_vec());
            if p("segment") != "EQUITY" || p("underlying-scrip") != "2885" || p("expiry") != "2026-12-29" {
                return Ok(HttpResponse::new(400, "bad request"));
            }
            return Ok(HttpResponse::json(200, &json!({"status": "success", "data": {"underlying_ltp": 2955.0, "expiry": "2026-12-29", "strikes": strikes}})));
        }
        Ok(HttpResponse::new(404, "not found"))
    })
}

fn feed_at(dir: &TempDir, now: Dt, seen: Seen) -> IndstocksFeed {
    IndstocksFeed::new(IndstocksOptions {
        token: Some("tok-stock-chain".into()),
        token_set_at: Some(now),
        clock: Some(Arc::new(move || now)),
        cache_dir: dir.path().to_path_buf(),
        cfg: cfg(),
        http_get: Some(stock_http(seen)),
        auto_stream: false,
        ..IndstocksOptions::default()
    })
    .unwrap()
}

#[test]
fn fno_stocks_come_from_the_master_without_indices() {
    let dir = TempDir::new("fno-stocks");
    let feed = feed_at(&dir, at(d(2026, 12, 21), 10, 0, 0), Arc::default());
    let stocks = feed.fno_stocks().unwrap();
    let names: Vec<&str> = stocks.iter().map(|s| s.symbol.as_str()).collect();
    assert_eq!(names, ["BAJAJ-AUTO", "RELIANCE", "TCS"]);
    assert_eq!(stocks[0].key, "BAJAJ", "the master keys BAJAJ-AUTO's contracts as BAJAJ");
    let rel = &stocks[1];
    assert_eq!(rel.equity.ws_code(), "NSE:2885", "the plain equity row, not the BE one");
    assert_eq!(rel.lot_size, Some(500.0));
    assert_eq!(rel.expiries.len(), 2);
    let tcs = rel.to_json();
    assert_eq!(tcs["name"], "RELIANCE INDUSTRIES LTD");
    assert_eq!(stocks[2].expiries.len(), 1, "the expired TCS contract is left out");
}

#[test]
fn live_stock_chain_asks_for_the_equity_segment_and_carries_contracts() {
    let dir = TempDir::new("stock-chain");
    let seen: Seen = Arc::default();
    let feed = feed_at(&dir, at(d(2026, 12, 21), 10, 0, 0), seen.clone());
    let v = feed.stock_chain("reliance", None, 15).unwrap();
    let asked = seen.lock()[0].clone();
    let p = |k: &str| asked.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap();
    assert_eq!((p("exchange"), p("segment"), p("underlying-scrip"), p("strike_count")), (json!("NSE"), json!("EQUITY"), json!("2885"), json!(15)));
    assert_eq!(v["symbol"], "RELIANCE");
    assert_eq!(v["expiry"], "2026-12-29");
    assert_eq!(v["expiries"], json!(["2026-12-29", "2027-01-26"]));
    assert_eq!(v["source"], "indstocks");
    assert!(approx(v["spot"].as_f64().unwrap(), 2955.0));
    assert_eq!(v["atm_strike"], 2960.0);
    assert_eq!(v["strike_step"], 20.0);
    let rows = v["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 7);
    let atm = rows.iter().find(|r| r["strike"] == 2960.0).unwrap();
    let ce = &atm["ce"];
    assert!(approx(ce["ltp"].as_f64().unwrap(), 30.0) && approx(ce["change"].as_f64().unwrap(), -5.0) && approx(ce["oi_change"].as_f64().unwrap(), 1000.0), "{ce}");
    assert!(approx(ce["iv"].as_f64().unwrap(), 0.24));
    assert_eq!(ce["instrument"]["option_type"], "CE");
    assert_eq!(ce["instrument"]["lot_size"], 500.0);
    assert!(ce["instrument"]["ws_code"].as_str().unwrap().starts_with("NFO:"), "{}", ce["instrument"]);
    assert_eq!(atm["pe"]["instrument"]["option_type"], "PE");

    // another expiry the master knows is asked for; an unknown stock is an error
    let _ = feed.stock_chain("RELIANCE", Some(d(2027, 1, 26)), 15);
    assert_eq!(seen.lock()[1].iter().find(|(n, _)| n == "expiry").unwrap().1, json!("2027-01-26"));
    let err = feed.stock_chain("NOFNO", None, 10).unwrap_err();
    assert!(err.message().contains("no running stock options"), "{err:?}");
}

#[test]
fn simulated_chain_and_its_codes() {
    assert_eq!(sim_monthly_expiries(d(2026, 12, 20), 3), [d(2026, 12, 29), d(2027, 1, 26), d(2027, 2, 23)]);
    assert_eq!(sim_monthly_expiries(d(2026, 12, 30), 1), [d(2027, 1, 26)]);
    assert_eq!(sim_strike_step(2955.0), 50.0);
    assert_eq!(sim_strike_step(1450.0), 20.0);
    assert_eq!(strike_step_of(&[100.0, 110.0, 120.0, 140.0, 130.0]), Some(10.0));

    let code = sim_code("RELIANCE", d(2026, 12, 29), 2960.0, Kind::Upper, 2955.5, 0.3);
    assert_eq!(code, "SIMSTK:RELIANCE:2026-12-29:2960:CE:2955.5:0.3");
    assert_eq!(parse_sim_code(&code), Some(("RELIANCE".into(), d(2026, 12, 29), 2960.0, Kind::Upper, 2955.5, 0.3)));
    assert_eq!(parse_sim_code("SIMSTK:RELIANCE:2026-12-29:2960:XX:2955.5:0.3"), None);
    assert_eq!(parse_sim_code("NSE:2885"), None);

    let c = cfg();
    let now = at(d(2026, 12, 21), 10, 0, 0);
    let expiries = [d(2026, 12, 29), d(2027, 1, 26)];
    let args = SimChainArgs { symbol: "RELIANCE", name: "Reliance", spot: 2955.0, iv: 0.3, expiry: expiries[0], expiries: &expiries, each_side: 10, step: 20.0, lot_size: Some(500.0) };
    let v = simulated_chain(&args, &now, &c);
    assert_eq!(v["source"], "simulated");
    let rows = v["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 21);
    assert_eq!(v["atm_strike"], 2960.0);
    // calls fall and puts rise with the strike; every price is on the 0.05 tick and at least one tick
    let ce: Vec<f64> = rows.iter().map(|r| r["ce"]["ltp"].as_f64().unwrap()).collect();
    let pe: Vec<f64> = rows.iter().map(|r| r["pe"]["ltp"].as_f64().unwrap()).collect();
    assert!(ce.windows(2).all(|w| w[1] <= w[0]) && pe.windows(2).all(|w| w[1] >= w[0]), "{ce:?} {pe:?}");
    assert!(ce.iter().chain(&pe).all(|x| *x >= 0.05 && ((x * 20.0).round() - x * 20.0).abs() < 1e-6));
    // put-call parity holds roughly at the money (rate carry over eight days)
    let atm = rows.iter().find(|r| r["strike"] == 2960.0).unwrap();
    let (c0, p0) = (atm["ce"]["ltp"].as_f64().unwrap(), atm["pe"]["ltp"].as_f64().unwrap());
    assert!((c0 - p0 - (2955.0 - 2960.0)).abs() < 6.0, "{c0} {p0}");
    // a contract's quote repriced from its code matches the chain, and decays later
    let inst = &atm["ce"]["instrument"];
    assert_eq!(inst["lot_size"], 500.0);
    let q = sim_quote(inst["ws_code"].as_str().unwrap(), &now, &c).unwrap();
    assert_eq!(q["ltp"].as_f64().unwrap(), c0);
    let later = sim_quote(inst["ws_code"].as_str().unwrap(), &at(d(2026, 12, 28), 10, 0, 0), &c).unwrap();
    assert!(later["ltp"].as_f64().unwrap() < c0);
    let expired = sim_quote(inst["ws_code"].as_str().unwrap(), &at(d(2026, 12, 30), 10, 0, 0), &c).unwrap();
    assert_eq!(expired["ltp"].as_f64().unwrap(), 0.05, "an out-of-the-money call ends at the smallest tick");
}
