//! The chart model's Rust port against the numpy one (python/tools/export_chart_live.py ->
//! rust/golden/data/chart_live.json): the inputs built from daily bars and the averaged predictions, on the last
//! 30 decision days of Nifty and Bank Nifty. The numpy network itself reproduces the training run's filter
//! savings to the rupee (the export refuses to write otherwise).

use chrono::NaiveDate;
use opening::chart_live::{self as cl, DayBar};
use serde_json::Value;

fn day(s: &str) -> NaiveDate {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").expect("a date")
}

fn close(a: f64, b: f64, tol: f64) -> bool {
    (a.is_nan() && b.is_nan()) || (a - b).abs() <= tol * (1.0 + b.abs())
}

#[test]
fn chart_model_matches_numpy() {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../golden/data/chart_live.json")).expect("golden");
    let gold: Value = serde_json::from_str(&text).expect("json");
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/trained/");
    for case in gold["cases"].as_array().expect("cases") {
        let index = case["index"].as_str().expect("index");
        let sub = if index == "nifty" { "" } else { "banknifty/" };
        let meta = std::fs::read_to_string(format!("{dir}{sub}algo_models/chart.json")).expect("chart.json");
        let npz = std::fs::read(format!("{dir}{sub}algo_models/chart.npz")).expect("chart.npz");
        let model = cl::ChartModel::from_parts(&meta, &npz).expect("model");
        let bars: Vec<DayBar> = case["bars"]
            .as_array()
            .expect("bars")
            .iter()
            .map(|b| DayBar {
                day: day(b["day"].as_str().expect("day")),
                open: b["open"].as_f64().expect("o"),
                high: b["high"].as_f64().expect("h"),
                low: b["low"].as_f64().expect("l"),
                close: b["close"].as_f64().expect("c"),
                vix: b["vix"].as_f64(),
            })
            .collect();
        let x_cols: Vec<&str> = case["x_cols"].as_array().expect("x_cols").iter().map(|v| v.as_str().expect("name")).collect();
        let days = case["days"].as_array().expect("days");
        let mut worst_x: f64 = 0.0;
        let mut worst_p: f64 = 0.0;
        for (i, d) in days.iter().enumerate() {
            let d = day(d.as_str().expect("day"));
            let next = day(case["next_days"][i].as_str().expect("next"));
            let upto = bars.iter().position(|b| b.day == d).expect("decision day in the bars") + 1;
            let (seq, xm) = cl::inputs(&bars[..upto], next).expect("inputs");
            for (j, name) in x_cols.iter().enumerate() {
                let want = case["x"][i][j].as_f64().unwrap_or(f64::NAN);
                let got = xm.get(name).copied().unwrap_or(f64::NAN);
                assert!(close(got, want, 1e-6), "{index} {d} {name}: rust {got} numpy {want}");
                if want.is_finite() {
                    worst_x = worst_x.max((got - want).abs());
                }
            }
            for (t, row) in seq.iter().enumerate() {
                for (c, got) in row.iter().enumerate() {
                    let want = case["seq"][i][t][c].as_f64().expect("seq");
                    // the numpy sequence is float32
                    assert!(close(*got, want, 1e-5), "{index} {d} seq[{t}][{c}]: rust {got} numpy {want}");
                }
            }
            let (pred, _) = cl::predict_bars(&model, &bars[..upto], next).expect("prediction");
            for (k, got) in pred.iter().enumerate() {
                let want = case["pred"][i][k].as_f64().expect("pred");
                assert!(close(*got, want, 1e-5), "{index} {d} output {k}: rust {got} numpy {want}");
                worst_p = worst_p.max((got - want).abs());
            }
        }
        eprintln!("{index}: worst input diff {worst_x:.2e}, worst prediction diff {worst_p:.2e}");
    }
}

#[test]
fn erf_matches_known_values() {
    for (x, want) in [(0.0, 0.0), (0.1, 0.1124629160182849), (0.5, 0.5204998778130465), (1.0, 0.8427007929497149), (2.5, 0.9995930479825550), (-1.3, -0.9340079449406524), (4.5, 0.9999999998033839)] {
        assert!((cl::erf(x) - want).abs() < 1e-14, "erf({x}) = {} not {want}", cl::erf(x));
    }
}

#[test]
fn advice_rules() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/trained/algo_models/");
    let model = cl::ChartModel::from_parts(&std::fs::read_to_string(format!("{dir}chart.json")).unwrap(), &std::fs::read(format!("{dir}chart.npz")).unwrap()).unwrap();
    let mut pred = vec![0.0; cl::N_OUT];
    let d = day("2026-12-18");
    // stop chances: long 0.9 (above the line), short 0.1 (below)
    pred[cl::PROB0 + 1] = 0.9;
    pred[cl::PROB0 + 4] = 0.1;
    assert_eq!(cl::advise(&model, &pred, d, 1, false).verdict, "skip");
    assert_eq!(cl::advise(&model, &pred, d, -1, true).verdict, "take");
    assert_eq!(cl::advise(&model, &pred, d, 0, false).verdict, "none");
    // widest 5-day close: up5 q95 at 9 sigma
    pred[2 * cl::NQ + 2] = 9.0;
    let a = cl::advise(&model, &pred, d, 0, true);
    assert_eq!((a.verdict, a.rule), ("skip", "short_vol"));
}
