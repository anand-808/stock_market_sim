//! The desk on Bank Nifty: recomputes rust/golden/data/banknifty.json (python/golden/gen_banknifty.py, the Python
//! study with OPTIONSELLING_UNDERLYING=banknifty) and checks the Bank Nifty settings. This test binary runs as
//! Bank Nifty: every test calls `bank()` first, so the process's index is set before anything reads it.

use chrono::NaiveDate;
use dcore::underlyings;
use misc::live_models::{self, LiveModel};
use once_cell::sync::Lazy;
use quant::fall_response as fr;
use quant::regime as rg;
use quant::volatility as vo;
use serde_json::{json, Value};

static DATA: Lazy<Value> = Lazy::new(|| {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../golden/data/banknifty.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("run python/golden/gen_banknifty.py")).unwrap()
});

fn bank() {
    underlyings::set_active("banknifty").expect("Bank Nifty for this test binary");
    assert_eq!(underlyings::active().key, "banknifty");
}

fn check(label: &str, rust: &Value, python: &Value) {
    let mut out = vec![];
    dcore::pyjson::json_diff(rust, python, 1e-9, 1e-12, label, &mut out, 25);
    assert!(out.is_empty(), "{label} differs from Python:\n{}", out.join("\n"));
}

fn vals(v: &[f64]) -> Value {
    Value::Array(v.iter().map(|x| if x.is_finite() { json!(x) } else { Value::Null }).collect())
}

#[test]
fn bank_nifty_settings() {
    bank();
    let u = underlyings::active();
    assert_eq!((u.fo_symbol, u.lot, u.strike_step, u.index_code().as_str()), ("BANKNIFTY", 30, 100.0, "NIDX_40000003"));
    let s = dcore::config::Settings::default();
    assert_eq!((s.unit_multiple, s.strike_step), (30, 100.0));
    assert!(s.sqlite_path.contains("telemetry_banknifty"), "own database: {:?}", s.sqlite_path);
    // the algo desk sizes and widths, as algo_live.py has them on Bank Nifty
    let g = &DATA["algo_live"];
    assert_eq!(opening::algo_live::lot(), g["lot"].as_i64().unwrap());
    assert_eq!(opening::algo_live::width(), g["width"].as_f64().unwrap());
    for (name, w) in opening::algo_live::neutrals() {
        assert_eq!(w, g["neutrals"][name].as_f64().unwrap(), "{name}");
    }
    assert_eq!(opening::algo_live::min_risk_points(), 50.0);
    assert_eq!(opening::algo_auto::lot_size(), 30);
    assert_eq!(opening::algo_auto::strike_step(), 100.0);
    let plan = misc::algo_risk::TradePlan::new("algo", "short_strangle", -1, false, 100.0, 50.0, 50.0);
    assert_eq!(plan.lot_size, 30);
    // the feeds ask for Bank Nifty's chain
    let o = feeds::feeds::IndstocksOptions::default();
    assert_eq!((o.underlying.as_str(), o.underlying_id.as_str()), ("BANKNIFTY", "40000003"));
    // a setting already fixed to another index is refused
    assert!(underlyings::set_active("nifty").is_err());
}

#[test]
fn bank_nifty_trained_files() {
    bank();
    // the study's own models come from trained/banknifty/, the shared files from trained/
    for name in ["volatility", "regime", "fall", "gap", "option_estimator", "premium", "move", "ranker"] {
        let m = dcore::trained::load_model_json(name).unwrap_or_else(|| panic!("{name}.json"));
        let want: Value = serde_json::from_str(&dcore::trained::read_file_of(&underlyings::BANKNIFTY, &format!("{name}.json")).unwrap()).unwrap();
        assert_eq!(m, want, "{name}");
    }
    assert!(dcore::trained::read_file("events_history.csv").is_some(), "shared events file");
    // nothing passed the playbook gate for Bank Nifty, and there is no BTST v2 model
    assert!(dcore::trained::read_file("algo_playbook.json").is_none());
    assert!(live_models::cached("btst_v2").is_none());
    assert_eq!(DATA["btst_v2_present"], json!(false));
    // the live models are Bank Nifty's own files, not Nifty's
    let bank_intraday = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/trained/banknifty/algo_models/intraday.json")).unwrap();
    let nifty_intraday = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/trained/algo_models/intraday.json")).unwrap();
    assert_ne!(bank_intraday, nifty_intraday);
    let m = live_models::load("intraday", None).unwrap().unwrap();
    assert_eq!(m.meta(), &serde_json::from_str::<Value>(&bank_intraday).unwrap());
}

#[test]
fn golden_bank_nifty_history_and_volatility() {
    bank();
    let real = dcore::trained::history_bars();
    let g = &DATA["real"];
    assert_eq!(real.len() as i64, g["count"].as_i64().unwrap());
    assert_eq!(real[0].day, g["first"].as_str().unwrap());
    assert_eq!(real[real.len() - 1].day, g["last"].as_str().unwrap());
    let rep = vo::forecast_report(&real, Some(0.16), 4.0, "gjr_garch", None);
    check("real_report", &rep.to_json(), &g["report"]);
    let rules = vo::rule_regime_default(&real);
    let tail: Vec<Value> = rules.iter().skip(rules.len() - 300).map(|(d, r)| json!([d, r])).collect();
    check("real_rule_regime", &Value::Array(tail), &g["rule_regime_tail"]);
}

#[test]
fn golden_bank_nifty_regime() {
    bank();
    let real = dcore::trained::history_bars();
    let g = &DATA["regime_real"];
    let (days, x) = rg::regime_observations(&real);
    let model = rg::trained_regime_model(&real).expect("trained Bank Nifty regime model");
    let probs = model.filter(&x);
    let calls = model.calls(&x);
    let n = x.len();
    let rust = json!({
        "days_count": days.len(), "first_day": days[0],
        "X_tail": Value::Array(x[n - 50..].iter().map(|r| vals(r)).collect()),
        "filter_tail": Value::Array(probs[(n - 200) * model.k..].chunks(model.k).map(vals).collect()),
        "calls_tail": Value::Array(calls[n - 200..].iter().map(rg::probs_json).collect()),
        "view": rg::regime_view(&real).unwrap().unwrap().to_json(), "describe": model.describe(),
    });
    check("regime_real", &rust, g);
}

#[test]
fn golden_bank_nifty_fall_table() {
    bank();
    let real = dcore::trained::history_bars();
    let table = fr::trained_fall_table(&real).expect("trained Bank Nifty fall table");
    let mut rust = vec![];
    for m in [-0.8, -1.5, -2.5, -3.5, 0.5] {
        for r in [None, Some("calm"), Some("stressed")] {
            rust.push(json!({"move": m, "regime": r, "summary": table.lookup(m, r).summary()}));
        }
    }
    check("fall_real", &Value::Array(rust), &DATA["fall_real"]);
}

#[test]
fn golden_bank_nifty_expiries() {
    bank();
    let days: Vec<NaiveDate> = dcore::trained::history_bars().iter().map(|b| NaiveDate::parse_from_str(&b.day, "%Y-%m-%d").unwrap()).collect();
    let cal = underlyings::banknifty_expiry_calendar(&days, Some(days[0]), Some(days[days.len() - 1]));
    let g = &DATA["calendar"];
    assert_eq!(cal.len() as i64, g["count"].as_i64().unwrap());
    let iso = |v: &[NaiveDate]| json!(v.iter().map(|d| d.format("%Y-%m-%d").to_string()).collect::<Vec<_>>());
    assert_eq!(iso(&cal[..20]), g["head"]);
    assert_eq!(iso(&cal[cal.len() - 20..]), g["tail"]);
    let idx: Vec<Value> = (0..days.len()).step_by(7).map(|t| json!(rank::ranker::expiry_index(&days, t))).collect();
    assert_eq!(Value::Array(idx), g["expiry_index_every_7th"]);
}

#[test]
fn golden_bank_nifty_live_models() {
    bank();
    for name in ["intraday", "btst", "multiday"] {
        let g = &DATA["live_models"][name];
        let m = live_models::load(name, None).unwrap().unwrap_or_else(|| panic!("Bank Nifty {name} model"));
        assert_eq!(m.meta()["kind"], g["kind"], "{name}");
        assert_eq!(json!(m.features()), g["features"], "{name}");
        assert!(matches!((&m, g["kind"].as_str().unwrap()), (LiveModel::Tree(_), "tree") | (LiveModel::Mlp(_), "mlp")));
        let x: Vec<f64> = g["rows"].as_array().unwrap().iter().flat_map(|r| r.as_array().unwrap().iter().map(|v| v.as_f64().unwrap_or(f64::NAN))).collect();
        let pred = m.predict(&x);
        let want: Vec<f64> = g["pred"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
        assert_eq!(pred.len(), want.len(), "{name}");
        for (i, (a, b)) in pred.iter().zip(&want).enumerate() {
            assert!((a - b).abs() <= 1e-12 * b.abs().max(1e-3), "{name} row {i}: {a} vs {b}");
        }
    }
}

#[test]
fn bank_nifty_desk_reads_the_nifty_desks_token() {
    // deploy/server_side.sh keeps the Bank Nifty database beside the Nifty one as <stem>_banknifty.db: without
    // OPTIONSELLING_BROKER_STEM the desk still reads the Nifty desk's broker files, so one token covers both
    bank();
    if std::env::var("OPTIONSELLING_BROKER_STEM").is_ok() {
        return;
    }
    assert_eq!(dcore::private_files::shared_stem("telemetry_banknifty"), "telemetry");
    assert_eq!(dcore::private_files::shared_stem("telemetry"), "telemetry");
    assert_eq!(dcore::private_files::shared_stem("_banknifty"), "_banknifty");
    let dir = std::env::temp_dir().join(format!("bn-stem-{}", std::process::id()));
    std::env::set_var(dcore::private_files::SECRETS_DIR_ENV, &dir);
    let nifty = dcore::private_files::broker_file("/srv/desk/telemetry.db", "broker").unwrap();
    let bank_file = dcore::private_files::broker_file("/srv/desk/telemetry_banknifty.db", "broker").unwrap();
    assert_eq!(nifty, bank_file);
    assert_eq!(bank_file, dir.join("brokers").join("telemetry.broker.json"));
}
