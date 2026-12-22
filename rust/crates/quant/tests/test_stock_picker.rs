//! The stock options picker: the scan against the Python module (rust/golden/data/stock_picker.json, written by
//! python/golden/gen_stock_picker.py) at a relative tolerance of 1e-9, then the option chooser, sizing and the
//! risk book.

use std::collections::BTreeMap;

use chrono::NaiveDate;
use dcore::model::Kind;
use quant::pricing::black_scholes_value;
use quant::stock_picker::*;
use serde_json::{json, Value};

fn golden() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../golden/data/stock_picker.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("run python3 -I python/golden/gen_stock_picker.py")).unwrap()
}

fn bars_of(v: &Value) -> Vec<DailyBar> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|r| DailyBar {
            day: NaiveDate::parse_from_str(r[0].as_str().unwrap(), "%Y-%m-%d").unwrap(),
            open: r[1].as_f64().unwrap(),
            high: r[2].as_f64().unwrap(),
            low: r[3].as_f64().unwrap(),
            close: r[4].as_f64().unwrap(),
            volume: r[5].as_f64().unwrap(),
        })
        .collect()
}

fn close(a: f64, b: f64, what: &str) {
    assert!((a - b).abs() <= 1e-9 * b.abs().max(1.0), "{what}: rust {a} python {b}");
}

#[test]
fn scan_matches_python() {
    let g = golden();
    let s = PickerSettings::default();
    for k in ["min_price", "min_turnover", "vol_ratio", "range_atr", "gap_atr", "move_atr", "stop_atr", "target_atr", "cost_frac"] {
        let rust = serde_json::to_value(&s).unwrap()[k].as_f64().unwrap();
        close(rust, g["settings"][k].as_f64().unwrap(), k);
    }
    assert_eq!(s.hold_days, g["settings"]["hold_days"].as_i64().unwrap());
    assert_eq!(s.top_n as i64, g["settings"]["top_n"].as_i64().unwrap());

    let mut universe = BTreeMap::new();
    for (name, case) in g["cases"].as_object().unwrap() {
        let bars = bars_of(&case["bars"]);
        let m = measures(&bars);
        if case["measures"].is_null() {
            assert!(m.is_none(), "{name}");
            universe.insert(name.clone(), bars);
            continue;
        }
        let m = m.unwrap_or_else(|| panic!("{name}: no measures"));
        let want = &case["measures"];
        assert_eq!(m.day.to_string(), want["day"].as_str().unwrap());
        for (k, v) in serde_json::to_value(&m).unwrap().as_object().unwrap() {
            if k == "day" {
                continue;
            }
            close(v.as_f64().unwrap(), want[k].as_f64().unwrap(), &format!("{name}.{k}"));
        }
        let filtered: Vec<&str> = case["filtered"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
        assert_eq!(filter_reasons(&m, &s, false, false), filtered, "{name}");
        let moving: Vec<&str> = case["moving"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
        assert_eq!(movement_reasons(&m, &s), moving, "{name}");
        let sig = score_v0(&m);
        assert_eq!(sig.direction as i64, case["signal"]["direction"].as_i64().unwrap(), "{name}");
        close(sig.expected_move_atr, case["signal"]["expected_move_atr"].as_f64().unwrap(), name);
        close(sig.confidence, case["signal"]["confidence"].as_f64().unwrap(), name);
        close(sig.score, case["signal"]["score"].as_f64().unwrap(), name);
        universe.insert(name.clone(), bars);
    }
    let res = scan(&universe, &s, &[], &[]);
    let want = &g["scan"];
    assert_eq!(res.scanned as i64, want["scanned"].as_i64().unwrap());
    assert_eq!(res.filtered as i64, want["filtered"].as_i64().unwrap());
    assert_eq!(res.moving as i64, want["moving"].as_i64().unwrap());
    assert_eq!(serde_json::to_value(&res.short_history).unwrap(), want["short_history"]);
    let picks: Vec<&str> = res.picks.iter().map(|r| r.symbol.as_str()).collect();
    assert_eq!(serde_json::to_value(&picks).unwrap(), want["picks"]);
    assert!(why(&res.picks[0].measures, res.picks[0].signal.as_ref().unwrap()).contains("ATR today"));

    // a banned stock and one reporting results drop out
    let res = scan(&universe, &s, &["up_break".into()], &["down_break".into()]);
    assert!(res.picks.iter().all(|r| r.symbol != "up_break" && r.symbol != "down_break"));

    // the standard trade's labels
    let long = bars_of(&g["label_bars"]);
    for l in g["labels"].as_array().unwrap() {
        let t = l["t"].as_u64().unwrap() as usize;
        let m = measures_at(&long, t).unwrap();
        close(m.atr, l["atr"].as_f64().unwrap(), "label atr");
        let r = standard_trade_r(&long, t, l["direction"].as_i64().unwrap() as i32, m.atr, &s).unwrap();
        close(r, l["r"].as_f64().unwrap(), &format!("label t={t}"));
    }
}

/// A Black-Scholes chain around `spot`, every 10 rupees, at `iv`.
fn bs_chain(spot: f64, iv: f64, tau: f64, lot: f64) -> StockChain {
    let mut calls = vec![];
    let mut puts = vec![];
    let mut k = (spot / 10.0).round() * 10.0 - 150.0;
    while k <= spot + 150.0 {
        for (kind, out) in [(Kind::Upper, &mut calls), (Kind::Lower, &mut puts)] {
            let px = black_scholes_value(spot, k, tau, iv, 0.065, 0.0, kind);
            out.push(OptQuote { strike: k, kind: Some(kind), ltp: (px * 20.0).round() / 20.0, iv: Some(iv), instrument: json!({"strike": k}), ..Default::default() });
        }
        k += 10.0;
    }
    StockChain { spot, expiry: None, tau, lot, simulated: true, calls, puts }
}

#[test]
fn chooser_buys_in_the_direction_and_spreads_when_iv_is_high() {
    let s = PickerSettings::default();
    let (spot, atr) = (1000.0, 20.0); // stock vol ~ 20/1.6/1000*sqrt(252) = 19.8%
    let cheap = bs_chain(spot, 0.20, 30.0 / 365.0, 250.0);
    let up = choose_option(&cheap, 1, atr, 0.9, 0.065, &s);
    assert_eq!(up.trade, "long_call", "{up:?}");
    assert_eq!(up.legs.len(), 1);
    assert_eq!((up.legs[0].option_type, up.legs[0].strike), ("CE", 1000.0));
    assert!(up.legs[0].at_target > up.legs[0].price && up.legs[0].at_stop < up.legs[0].price);
    assert!(up.ev_per_lot > 0.0 && up.edge >= s.min_edge && up.liquidity == "simulated");
    assert!(!up.iv_high && up.considered.iter().any(|c| c.contains("not high")));
    let dn = choose_option(&cheap, -1, atr, 0.9, 0.065, &s);
    assert_eq!((dn.trade, dn.legs[0].option_type), ("long_put", "PE"));

    // rich options: the debit spread out to the target (1040) is considered and wins on value per rupee at risk
    let rich = bs_chain(spot, 0.45, 30.0 / 365.0, 250.0);
    let c = choose_option(&rich, 1, atr, 0.9, 0.065, &s);
    assert!(c.iv_high);
    assert!(c.considered.iter().any(|x| x.starts_with("call_debit_spread")), "{c:?}");
    if c.trade == "call_debit_spread" {
        assert_eq!((c.legs[0].side, c.legs[0].strike, c.legs[1].side, c.legs[1].strike), ("buy", 1000.0, "sell", 1040.0));
        assert!((c.debit - (c.legs[0].price - c.legs[1].price)).abs() < 1e-9);
    }

    // no confidence on rich options: nothing clears the bar
    let weak = choose_option(&rich, 1, atr, 0.0, 0.065, &s);
    assert_eq!(weak.trade, "none", "{weak:?}");
    assert!(weak.reason.contains("bar"));
    // an expired chain and no direction
    assert_eq!(choose_option(&bs_chain(spot, 0.2, 0.0, 250.0), 1, atr, 0.9, 0.065, &s).trade, "none");
    assert_eq!(choose_option(&cheap, 0, atr, 0.9, 0.065, &s).trade, "none");
}

#[test]
fn chooser_checks_live_liquidity_and_reads_volatility_from_prices() {
    let s = PickerSettings::default();
    let mut live = bs_chain(1000.0, 0.20, 30.0 / 365.0, 250.0);
    live.simulated = false;
    for q in live.calls.iter_mut().chain(live.puts.iter_mut()) {
        q.iv = None; // a broker chain without IV: solved from the price
        q.oi = Some(100.0 * 250.0);
        q.bid = Some(q.ltp * 0.99);
        q.ask = Some(q.ltp * 1.01);
    }
    let c = choose_option(&live, 1, 20.0, 0.9, 0.065, &s);
    assert_eq!((c.trade, c.liquidity), ("long_call", "ok"));
    assert!((c.atm_iv - 0.20).abs() < 0.01, "{}", c.atm_iv);
    assert!((c.legs[0].price - live.calls.iter().find(|q| q.strike == 1000.0).unwrap().ask.unwrap()).abs() < 1e-9, "bought at the ask");
    for q in live.calls.iter_mut() {
        q.oi = Some(10.0 * 250.0);
    }
    let thin = choose_option(&live, 1, 20.0, 0.9, 0.065, &s);
    assert_eq!(thin.trade, "none");
    assert!(thin.considered.iter().any(|x| x.contains("thin")));
}

#[test]
fn size_and_book() {
    let s = PickerSettings::default(); // Rs 2.5 lakh, 0.5% (Rs 1,250) per trade, 5 open
    let chain = bs_chain(1000.0, 0.20, 30.0 / 365.0, 25.0);
    let c = choose_option(&chain, 1, 20.0, 0.9, 0.065, &s);
    let z = size(&c, &s);
    assert!((z.risk_budget - 1250.0).abs() < 1e-9);
    assert!(z.lots >= 1 && z.risk <= 1250.0 + 1e-9 && z.outlay <= 50_000.0 + 1e-9, "{z:?} {c:?}");
    // a big lot does not fit 0.5%: no lots, and the share one lot needs is given
    let big = choose_option(&bs_chain(1000.0, 0.20, 30.0 / 365.0, 1000.0), 1, 20.0, 0.9, 0.065, &s);
    let zb = size(&big, &s);
    assert_eq!(zb.lots, 0);
    assert!(zb.needs_pct.unwrap() > 0.5);

    let open = |sym: &str, sec: &str| OpenPick { symbol: sym.into(), sector: sec.into(), outlay: 10_000.0 };
    assert!(book_blocks(&[], "SBIN", "Banks", 10_000.0, &s).is_empty());
    let b = book_blocks(&[open("SBIN", "Banks")], "SBIN", "Banks", 10_000.0, &s);
    assert!(b[0].contains("already open"));
    let b = book_blocks(&[open("SBIN", "Banks"), open("PNB", "Banks")], "AXISBANK", "Banks", 10_000.0, &s);
    assert!(b.iter().any(|x| x.contains("per sector")), "{b:?}");
    // a spread's two legs are one trade
    let five: Vec<OpenPick> = ["A", "A", "B", "C", "D", "E"].iter().map(|x| open(x, UNKNOWN_SECTOR)).collect();
    assert!(book_blocks(&five, "F", UNKNOWN_SECTOR, 1.0, &s).iter().any(|x| x.contains("5 stock trades")));
    assert!(book_blocks(&five[..4], "F", UNKNOWN_SECTOR, 1.0, &s).is_empty());
    assert!(book_blocks(&[open("X", "IT")], "Y", "Banks", 245_000.0, &s).iter().any(|x| x.contains("bucket")));

    assert_eq!((sector_of("HDFCBANK"), sector_of("TCS"), sector_of("NOTASTOCK")), ("Banks", "IT", UNKNOWN_SECTOR));
}

#[test]
fn expiry_leaves_room_to_close_before_expiry_week() {
    let s = PickerSettings::default(); // 5 sessions (7 days) + 7 days
    let d = |m, day| NaiveDate::from_ymd_opt(2026, m, day).unwrap();
    let today = d(12, 21);
    assert_eq!(choose_expiry(&[d(12, 29), d(1, 26).with_year_2027()], today, &s), Some(d(1, 26).with_year_2027()));
    assert_eq!(choose_expiry(&[d(12, 29)], d(12, 10), &s), Some(d(12, 29)));
    assert_eq!(choose_expiry(&[d(12, 29)], today, &s), None);
}

trait Y {
    fn with_year_2027(self) -> NaiveDate;
}
impl Y for NaiveDate {
    fn with_year_2027(self) -> NaiveDate {
        use chrono::Datelike;
        self.with_year(2027).unwrap()
    }
}
