//! The stock forecaster's Rust port against Python (python/tools/export_stock_models.py ->
//! rust/golden/data/stock_forecaster.json): inputs, forecasts, both lists, the picker's ranking and the roll-up.

use std::collections::{BTreeMap, HashMap};

use chrono::NaiveDate;
use opening::stock_forecaster::{self as sf, Market, Models};
use quant::stock_picker::DailyBar;
use serde_json::Value;

fn golden() -> Value {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../golden/data/stock_forecaster.json")).expect("golden");
    serde_json::from_str(&text).expect("json")
}

fn day(v: &Value) -> NaiveDate {
    v.as_str().expect("day").parse().expect("a date")
}

fn candles(g: &Value) -> BTreeMap<String, Vec<DailyBar>> {
    let one = |r: &Value| {
        let f = |i: usize| r[i].as_f64().expect("number");
        DailyBar { day: day(&r[0]), open: f(1), high: f(2), low: f(3), close: f(4), volume: f(5) }
    };
    g["stocks"].as_object().expect("stocks").iter().map(|(s, b)| (s.clone(), b.as_array().expect("bars").iter().map(one).collect())).collect()
}

fn line(v: &Value) -> Vec<(NaiveDate, f64)> {
    v.as_array().expect("series").iter().map(|r| (day(&r[0]), r[1].as_f64().expect("close"))).collect()
}

fn near(got: f64, want: f64, tol: f64) -> bool {
    (got.is_nan() && want.is_nan()) || (got - want).abs() <= tol * (1.0 + want.abs())
}

#[test]
fn stock_forecaster_matches_python() {
    let g = golden();
    let market = Market::new(&line(&g["nifty"]), &line(&g["vix"]));
    let models = Models::built_in().expect("models");
    let sectors: HashMap<String, String> = sf::sectors();
    let all = sf::forecast(&candles(&g), &market, &sectors, &models);
    let want = g["inputs"].as_object().expect("inputs");
    assert_eq!(all.len(), want.len());
    let mut wrong = vec![];
    for x in &all {
        for (name, v) in want[&x.row.symbol].as_object().expect("a stock's inputs") {
            let got = x.row.f.get(name.as_str()).copied().unwrap_or_else(|| panic!("{name} is missing"));
            // Python keeps its inputs as 32-bit numbers
            if !near(got, v.as_f64().unwrap_or(f64::NAN), 2e-6) {
                wrong.push(format!("{} {name}: rust {got} python {v}", x.row.symbol));
            }
        }
    }
    assert!(wrong.is_empty(), "{} inputs differ:\n{}", wrong.len(), wrong.join("\n"));
    for x in &all {
        let f = &g["forecasts"][&x.row.symbol];
        for (h, got) in sf::HEADS.iter().zip([x.p_up, x.p_dn, x.up5, x.dn5, x.ret1]) {
            assert!(near(got, f[*h].as_f64().expect("forecast"), 1e-9), "{} {h}: rust {got} python {}", x.row.symbol, f[*h]);
        }
    }
    let no_fo: Vec<&str> = g["no_fo"].as_array().expect("no_fo").iter().filter_map(Value::as_str).collect();
    let (up, down) = sf::lists(&all, &models, |s| !no_fo.contains(&s));
    for (got, want) in [(up, &g["lists"]["up"]), (down, &g["lists"]["down"])] {
        let want = want.as_array().expect("list");
        assert_eq!(got.len(), want.len());
        for (a, b) in got.iter().zip(want) {
            assert_eq!(a.symbol, b["symbol"].as_str().expect("symbol"));
            assert_eq!((a.watch_only, a.already_broken), (b["watch_only"].as_bool().expect("bool"), b["already_broken"].as_bool().expect("bool")));
            assert!(near(a.confidence, b["confidence"].as_f64().expect("n"), 1e-9));
            assert!(near(a.expected_move_pct, b["expected_move_pct"].as_f64().expect("n"), 1e-6));
            assert!(near(a.breakout_level, b["breakout_level"].as_f64().expect("n"), 1e-9));
        }
    }
    let ranked = sf::rank(&all, &models);
    let want = g["rank"].as_array().expect("rank");
    assert_eq!(ranked.len(), want.len());
    for (a, b) in ranked.iter().zip(want) {
        assert_eq!((a.symbol.as_str(), a.side as i64), (b["symbol"].as_str().expect("s"), b["side"].as_i64().expect("n")));
        assert!(near(a.score, b["score"].as_f64().expect("n"), 1e-9));
    }
    let weights = g["weights"].as_object().expect("weights").iter().map(|(s, w)| (s.clone(), w.as_f64().expect("w"))).collect();
    let r = serde_json::to_value(sf::rollup(&all, &weights).expect("covered")).expect("json");
    for (k, v) in g["rollup"].as_object().expect("rollup") {
        assert!(near(r[k].as_f64().expect("n"), v.as_f64().expect("n"), 1e-6), "roll-up {k}: rust {} python {v}", r[k]);
    }
}

#[test]
fn weights_follow_prices_from_the_last_list() {
    let list = sf::last_list("banknifty").expect("a list");
    assert_eq!(list.1.len(), 14);
    let bar = |d: NaiveDate, c: f64| DailyBar { day: d, open: c, high: c, low: c, close: c, volume: 1.0 };
    let next = list.0.succ_opt().expect("a day");
    let stocks: BTreeMap<String, Vec<DailyBar>> =
        list.1.keys().map(|s| (s.clone(), vec![bar(list.0, 100.0), bar(next, if s == "HDFCBANK" { 110.0 } else { 100.0 })])).collect();
    let w = sf::weights_now(&list, &stocks);
    let h = list.1["HDFCBANK"];
    let total: f64 = list.1.values().sum();
    assert!((w["HDFCBANK"] - h * 1.1 / (total + h * 0.1)).abs() < 1e-12);
    assert!((w.values().sum::<f64>() - 1.0).abs() < 1e-12);
}

#[test]
fn results_nights_only_cut() {
    assert_eq!(sf::results_night_size(0.25, 0.2, 0.5), 0.5);
    assert_eq!(sf::results_night_size(0.10, 0.2, 0.5), 1.0);
    assert_eq!(sf::results_night_size(0.25, 0.2, 1.5), 1.0);
}

fn resident_mb() -> f64 {
    let s = std::fs::read_to_string("/proc/self/statm").unwrap_or_default();
    s.split_whitespace().nth(1).and_then(|x| x.parse::<f64>().ok()).map_or(0.0, |p| p * 4096.0 / 1e6)
}

/// What a whole evening run costs a server: `cargo test --release -p opening --test golden_stock_forecaster -- --ignored --nocapture`.
#[test]
#[ignore = "prints the time and memory of a full 220-stock run"]
fn load_of_a_full_run() {
    let g = golden();
    let few = candles(&g);
    let market = Market::new(&line(&g["nifty"]), &line(&g["vix"]));
    drop(g);
    let m0 = resident_mb();
    let models = Models::built_in().expect("models");
    let m1 = resident_mb();
    let names: Vec<&String> = few.keys().collect();
    let stocks: BTreeMap<String, Vec<DailyBar>> = (0..220).map(|i| (format!("S{i:03}"), few[names[i % names.len()]].clone())).collect();
    let m2 = resident_mb();
    let t = std::time::Instant::now();
    let all = sf::forecast(&stocks, &market, &sf::sectors(), &models);
    let (up, down) = sf::lists(&all, &models, |_| true);
    let ranked = sf::rank(&all, &models);
    println!(
        "{} stocks: {:.0} ms on one core; models {:.1} MB, candles {:.1} MB, peak extra while running {:.1} MB; {} up, {} down, {} ranked",
        all.len(), t.elapsed().as_secs_f64() * 1e3, m1 - m0, m2 - m1, resident_mb() - m2, up.len(), down.len(), ranked.len()
    );
}
