//! Recomputes rust/golden/data/misc.json (written by python/golden/gen_misc.py from the Python desk) and compares.
mod common;

use chrono::{FixedOffset, NaiveDate, NaiveDateTime};
use common::{bars, check_summary, fl, golden};
use dcore::pyjson::json_diff;
use misc::algo_risk::{choose, AlgoRiskBook, EventTime, RiskLimits, TradePlan};
use misc::footprint::{self, demo_book, timedelta_seconds_us};
use misc::{desk_login, notify, npcore, nprules};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

const RTOL: f64 = 1e-9;

fn assert_same(a: &Value, b: &Value, rtol: f64, what: &str) {
    let mut diffs = vec![];
    json_diff(a, b, rtol, 1e-9, what, &mut diffs, 20);
    assert!(diffs.is_empty(), "{what}:\n{}", diffs.join("\n"));
}

// ---- desk login ------------------------------------------------------------------------------------

#[test]
fn login_hashes_files_and_texts() {
    let g = &golden()["login"];
    for h in g["hashes"].as_array().unwrap() {
        let salt = misc::util::from_hex(h["salt"].as_str().unwrap()).unwrap();
        let pw = h["password"].as_str().unwrap();
        let mine = desk_login::hash_password(pw, h["iterations"].as_u64().unwrap() as u32, Some(&salt)).unwrap();
        assert_eq!(mine, h["hash"].as_str().unwrap());
        assert!(desk_login::verify_password(pw, &mine));
    }
    // a login file written by the Python desk
    let dir = std::env::temp_dir().join(format!("misc-golden-login-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("py_login.json");
    std::fs::write(&path, g["python_file"].as_str().unwrap()).unwrap();
    let none = HashMap::new();
    let login = desk_login::load_login(Some(&path), Some(&none)).unwrap().unwrap();
    assert!(login.username == "Desk_User" && login.check("Desk_User", g["python_file_password"].as_str().unwrap()));
    assert!(!login.check("Desk_User", "another password"));
    for case in g["verify_cases"].as_array().unwrap() {
        let (pw, stored) = (case[0].as_str().unwrap(), case[1].as_str().unwrap());
        assert_eq!(desk_login::verify_password(pw, stored), case[2].as_bool().unwrap(), "{stored}");
    }
    for case in g["say"].as_array().unwrap() {
        assert_eq!(desk_login::say(case[0].as_f64().unwrap()), case[1].as_str().unwrap());
    }
    for case in g["cookies"].as_array().unwrap() {
        assert_eq!(desk_login::cookie_token(case[0].as_str()).as_deref(), case[1].as_str(), "{}", case[0]);
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn login_file_written_by_rust_is_read_by_python() {
    let python = std::process::Command::new("python3").arg("--version").output();
    if python.map(|o| !o.status.success()).unwrap_or(true) {
        eprintln!("python3 is missing: skipped");
        return;
    }
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python");
    let dir = std::env::temp_dir().join(format!("misc-golden-rust-login-{}", std::process::id()));
    let path = dir.join("rust_login.json");
    let password = "rust wrote this ünïcode";
    desk_login::save_login(" rust_user ", password, Some(&path), Some(&HashMap::new()), 2000).unwrap();
    let code = "import sys; sys.path.insert(0, sys.argv[1]); from optionselling.desk_login import load_login; \
                l = load_login(sys.argv[2], env={}); \
                print(l.username, l.check('rust_user', sys.argv[3]), l.check('rust_user', sys.argv[3] + 'x'))";
    let out = std::process::Command::new("python3").args(["-I", "-c", code, root, path.to_str().unwrap(), password]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "rust_user True False");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("{\n  \"username\": \"rust_user\",\n  \"password_hash\": \"pbkdf2_sha256$2000$") && text.ends_with("\"\n}\n"));
    let _ = std::fs::remove_dir_all(dir);
}

// ---- notifications ---------------------------------------------------------------------------------

#[derive(Default)]
struct Recording(std::sync::Mutex<Vec<String>>);
impl notify::Transport for Recording {
    fn post_json(&self, _: &str, body: &[u8], _: f64) -> Result<(u16, Vec<u8>), notify::TransportError> {
        self.0.lock().unwrap().push(String::from_utf8(body.to_vec()).unwrap());
        Ok((200, br#"{"ok": true, "result": []}"#.to_vec()))
    }
}

struct Silent;
impl notify::Transport for Silent {
    fn post_json(&self, _: &str, _: &[u8], _: f64) -> Result<(u16, Vec<u8>), notify::TransportError> {
        Ok((200, br#"{"ok": true, "result": {}}"#.to_vec()))
    }
}

#[test]
fn notify_messages_payloads_and_files() {
    let g = &golden()["notify"];
    // the message texts are the Rust desk's own Telegram layout now (HTML, key fact first): the category and the
    // dedupe key still match Python's, and a record Python does not send is not sent
    for case in g["describe"].as_array().unwrap() {
        let got = notify::describe(&case[0]).map(|(c, _t, k)| json!([c, k]));
        let mut want = if case[1].is_null() { Value::Null } else { json!([case[1][0], case[1][2]]) };
        // an exit-manager alert goes once a trade and reason now (Python keyed it by its text)
        if case[0]["action"] == "alert" && !want.is_null() {
            want[1] = json!(format!("alert-{}-{}", misc::util::py_str(&case[0]["trade_id"]), misc::util::py_str(&case[0]["detail"]["reason"])));
        }
        assert_eq!(got.unwrap_or(Value::Null), want, "{}", case[0]);
    }
    for case in g["n"].as_array().unwrap() {
        assert_eq!(notify::fmt_n(Some(&case[0]), case[1].as_str().unwrap()), case[2].as_str().unwrap(), "{}", case[0]);
    }
    let rec = Arc::new(Recording::default());
    let client = notify::TelegramClient::with_transport("1:X", "fake://", 10.0, rec.clone()).unwrap();
    client.send_message("77", "Option selling desk · héllo \"quoted\" \u{2013} ok").unwrap();
    client.get_updates(Some(12), 25).unwrap();
    let bodies = rec.0.lock().unwrap().clone();
    let want: Vec<String> = g["payloads"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
    // sendMessage now names Telegram's HTML mode; otherwise the same bytes as Python's
    let with_mode: Value = serde_json::from_str(&bodies[0]).unwrap();
    let mut py: Value = serde_json::from_str(&want[0]).unwrap();
    py["parse_mode"] = json!("HTML");
    assert_eq!(with_mode, py);
    assert_eq!(bodies[1..], want[1..]);
    let dir = std::env::temp_dir().join(format!("misc-golden-tg-{}", std::process::id()));
    let path = dir.join("telegram.json");
    notify::save_telegram("123:ABC", "-100987654321", Some(&path), Some(&HashMap::new()), Some(&["trades", "news", "algo"])).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), g["settings_file"].as_str().unwrap());
    let _ = std::fs::remove_dir_all(dir);

    let client = notify::TelegramClient::with_transport("1:X", "fake://", 10.0, Arc::new(Silent)).unwrap();
    let opts = notify::NotifierOptions { sync: true, ..Default::default() };
    let n = notify::Notifier::new(client, "-100987654321", Some(&["trades", "alerts"]), opts).unwrap();
    n.notify("trades", "one", None, None).unwrap();
    let mut st = n.status();
    st["last_sent_at"] = Value::Null;
    assert_same(&st, &g["status"], 0.0, "status");
}

// ---- footprint --------------------------------------------------------------------------------------

#[test]
fn footprint_demo_sessions_and_views() {
    let g = &golden()["footprint"];
    let ist = FixedOffset::east_opt(5 * 3600 + 30 * 60).unwrap();
    let day = NaiveDate::from_ymd_opt(2026, 12, 9).unwrap();
    for case in g["views"].as_array().unwrap() {
        let tz = if case["tz"].as_bool().unwrap() { Some(ist) } else { None };
        let seed = case["seed"].as_i64().unwrap();
        let book = demo_book(day, tz, seed, case["minutes"].as_i64().unwrap(), 24000.0);
        let listed = Value::Array(book.instruments().iter().map(|i| i.to_value()).collect());
        assert_same(&listed, &case["instruments"], RTOL, &format!("seed {seed} instruments"));
        assert_eq!(book.last_price(footprint::DEMO_CODE), case["last"].as_f64());
        for v in case["views"].as_array().unwrap() {
            let a = &v["args"];
            let view = book.view(
                footprint::DEMO_CODE,
                a[0].as_i64().unwrap(),
                a[1].as_f64(),
                a[2].as_i64().unwrap(),
                a[3].as_f64().unwrap(),
                a[4].as_i64().unwrap(),
            );
            assert_same(&view.to_value(), &v["view"], RTOL, &format!("seed {seed} view {a}"));
        }
    }
    for case in g["td"].as_array().unwrap() {
        assert_eq!(timedelta_seconds_us(case[0].as_f64().unwrap()), case[1].as_i64().unwrap(), "timedelta({})", case[0]);
    }
    for case in g["auto_row"].as_array().unwrap() {
        assert_eq!(footprint::auto_row(&fl(&case[0]), &fl(&case[1]), 12.0, 100.0), case[2].as_f64().unwrap());
    }
    for c in g["classify"].as_array().unwrap() {
        let got = footprint::classify(c[0].as_f64().unwrap(), c[1].as_f64(), c[2].as_f64(), c[3].as_f64(), c[4].as_i64().unwrap() as i32);
        assert_eq!(got as i64, c[5].as_i64().unwrap(), "{c}");
    }
}

// ---- algo risk -----------------------------------------------------------------------------------------

fn parse_naive(s: &str) -> NaiveDateTime {
    dcore::clock::parse_naive(s).unwrap()
}

fn plan_of(j: &Value) -> TradePlan {
    TradePlan {
        source: j["source"].as_str().unwrap().into(),
        style: j["style"].as_str().unwrap().into(),
        side: j["side"].as_i64().unwrap(),
        buying: j["buying"].as_bool().unwrap(),
        premium: j["premium"].as_f64().unwrap(),
        loss_per_unit: j["loss_per_unit"].as_f64().unwrap(),
        gain_per_unit: j["gain_per_unit"].as_f64().unwrap(),
        lot_size: j["lot_size"].as_i64().unwrap(),
        margin_per_lot: j["margin_per_lot"].as_f64().unwrap(),
        expected_r: j["expected_r"].as_f64().unwrap(),
        until: j["until"].as_str().map(parse_naive),
    }
}

fn replay_steps(mut book: AlgoRiskBook, steps: &Value) {
    let events = [
        EventTime::new(parse_naive("2026-12-16T14:00:00"), "RBI policy", 3),
        EventTime::new(parse_naive("2026-12-18T00:30:00"), "FOMC", 3),
        EventTime::new(parse_naive("2026-12-17T11:00:00"), "CPI", 2),
    ];
    for (i, s) in steps.as_array().unwrap().iter().enumerate() {
        let now = parse_naive(s["now"].as_str().unwrap());
        let p = plan_of(&s["plan"]);
        let res = book.check(&p, now, &events);
        assert_eq!(res.is_ok(), s["ok"].as_bool().unwrap(), "step {i}: {res:?} vs {}", s["why"]);
        assert_eq!(res.err().unwrap_or_default(), s["why"].as_str().unwrap(), "step {i}");
        assert_eq!(book.lots(&p), s["lots"].as_i64().unwrap(), "step {i}");
        if let Some(o) = s.get("opened") {
            book.opened(&p, now, o[0].as_i64());
        }
        if let Some(c) = s.get("closed") {
            book.closed_trade(c[0].as_str().unwrap(), c[1].as_f64().unwrap(), now);
        }
        assert_eq!(book.equity(), s["equity"].as_f64().unwrap(), "step {i}");
        assert_eq!(book.peak, s["peak"].as_f64().unwrap(), "step {i}");
        assert_eq!(book.open_margins, fl(&s["open_margins"]), "step {i}");
    }
}

#[test]
fn algo_risk_replay_with_more_open() {
    // two intraday and two BTST positions may be open together (max_intraday_open, max_btst_open)
    let g = &golden()["algo_risk"];
    let limits = RiskLimits {
        capital: 500_000.0,
        max_intraday_trades: 8,
        max_btst_trades: 3,
        max_intraday_open: 2,
        max_btst_open: 2,
        max_multiday_open: 2,
        max_daily_loss: 0.2,
        max_weekly_loss: 0.4,
        pause_drawdown: 0.5,
        max_total_margin_share: 3.0,
        ..Default::default()
    };
    assert_same(&limits.to_dict(), &g["wide_limits"], 0.0, "wide limits");
    let keys: Vec<&String> = g["wide_limits"].as_object().unwrap().keys().collect();
    let mine = limits.to_dict();
    assert_eq!(mine.as_object().unwrap().keys().collect::<Vec<_>>(), keys, "key order");
    replay_steps(AlgoRiskBook::new(limits), &g["wide_steps"]);
}

#[test]
fn algo_risk_replay() {
    let g = &golden()["algo_risk"];
    let limits = RiskLimits { capital: 300_000.0, max_daily_loss: 0.025, ..Default::default() };
    assert_same(&limits.to_dict(), &g["limits"], 0.0, "limits");
    replay_steps(AlgoRiskBook::new(limits), &g["steps"]);
    for c in g["choose"].as_array().unwrap() {
        let plans: Vec<TradePlan> = c["plans"].as_array().unwrap().iter().map(plan_of).collect();
        let mut bk = AlgoRiskBook::default();
        let (best, reasons) = choose(&plans, &mut bk, parse_naive("2026-12-14T10:00:00"), &[]);
        assert_eq!(best.map(|b| b.source.as_str()), c["best"].as_str());
        assert_eq!(json!(reasons.iter().map(|(a, b)| json!([a, b])).collect::<Vec<_>>()), c["reasons"]);
    }
}

// ---- numpy rule core ---------------------------------------------------------------------------------

fn check_panel(what: &str, cols: &[(&str, Vec<f64>)], want: &Value, rtol: f64) -> f64 {
    let mut worst = 0.0f64;
    let mut errors = vec![];
    for (name, v) in cols {
        if let Some(s) = want.get(*name) {
            match check_summary(name, v, s, rtol) {
                Ok(w) => worst = worst.max(w),
                Err(e) => errors.push(e),
            }
        }
    }
    let n = want.as_object().unwrap().len();
    let seen = cols.iter().filter(|(n, _)| want.get(*n).is_some()).count();
    assert_eq!(seen, n, "{what}: columns missing");
    assert!(errors.is_empty(), "{what}:\n{}", errors.join("\n"));
    eprintln!("{what}: largest relative difference {worst:.2e}");
    worst
}

fn panel_cols(p: &npcore::Panel) -> Vec<(&str, Vec<f64>)> {
    p.iter().map(|(k, v)| (k, v.to_vec())).collect()
}

fn input_cols(x: &[(String, Vec<f32>)]) -> Vec<(&str, Vec<f64>)> {
    x.iter().map(|(k, v)| (k.as_str(), v.iter().map(|&e| e as f64).collect())).collect()
}

fn check_signals(what: &str, p: &npcore::Panel, b: &npcore::Bars, want: &Value) {
    let names: Vec<&str> = nprules::signals().iter().map(|(n, _)| *n).collect();
    assert_eq!(names, want.as_object().unwrap().keys().map(|k| k.as_str()).collect::<Vec<_>>());
    for (name, rule) in nprules::signals() {
        let (lo, sh) = rule.signal(p, b);
        let idx = |v: &[bool]| v.iter().enumerate().filter(|(_, &x)| x).map(|(i, _)| i as i64).collect::<Vec<_>>();
        assert_eq!(idx(&lo), common::il(&want[name][0]), "{what} {name} long");
        assert_eq!(idx(&sh), common::il(&want[name][1]), "{what} {name} short");
    }
}

#[test]
fn npcore_synthetic_minutes_with_vix() {
    let g = &golden()["npcore"]["A"];
    let b = bars(&g["bars"]);
    let vix = bars(&g["vix"]);
    let p = npcore::feature_panel(&b, Some(&vix), &[5, 15], None);
    assert_eq!(p.names().to_vec(), g["columns"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect::<Vec<_>>());
    check_panel("A panel", &panel_cols(&p), &g["panel"], RTOL);
    let dl = fl(&g["days_left"]);
    let days_left = dcore::num::np_linspace(dl[0], dl[1], b.len());
    let x = npcore::model_inputs(&p, &b, Some(&days_left));
    assert_eq!(x.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), g["input_columns"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect::<Vec<_>>());
    // float32 outputs: a last-bit difference of the float64 value can round to the neighbouring float32
    check_panel("A model inputs", &input_cols(&x), &g["inputs"], 2e-7);
    check_signals("A", &p, &b, &g["signals"]);
}

fn history() -> Vec<dcore::trained::HistoryBar> {
    dcore::trained::history_bars()
}

fn day_of(s: &str) -> NaiveDate {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
}

fn daily_of(h: &[dcore::trained::HistoryBar]) -> npcore::Resampled {
    npcore::daily_bars(
        &h.iter().map(|x| day_of(&x.day)).collect::<Vec<_>>(),
        h.iter().map(|x| x.open).collect(),
        h.iter().map(|x| x.high).collect(),
        h.iter().map(|x| x.low).collect(),
        h.iter().map(|x| x.close).collect(),
    )
}

#[test]
fn npcore_minutes_with_the_real_daily_history() {
    let g = &golden()["npcore"]["B"];
    let b = bars(&g["bars"]);
    let before = g["history_before"].as_str().unwrap();
    let hist: Vec<_> = history().into_iter().filter(|h| h.day.as_str() < before).collect();
    let p = npcore::feature_panel(&b, None, &[5, 15], Some(&daily_of(&hist)));
    assert_eq!(p.names().len(), g["columns"].as_array().unwrap().len());
    check_panel("B daily columns", &panel_cols(&p), &g["panel"], RTOL);
    check_signals("B", &p, &b, &g["signals"]);
}

#[test]
fn npcore_indicators_on_the_real_daily_history() {
    let g = &golden()["npcore"]["C"];
    let hist = history();
    assert_eq!(hist.len() as u64, g["n"].as_u64().unwrap());
    let set = npcore::indicator_set(&daily_of(&hist), "d");
    let cols: Vec<(&str, Vec<f64>)> = set.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    check_panel("C indicators", &cols, &g["indicators"], RTOL);
}

#[test]
fn npcore_and_rules_on_daily_bars_as_minutes() {
    let g = &golden()["npcore"]["D"];
    let hist = history();
    let ts: Vec<i64> = hist.iter().map(|h| npcore::to_days(day_of(&h.day)) * 1440 + npcore::OPEN_MIN).collect();
    let b = npcore::Bars::new(
        ts,
        hist.iter().map(|x| x.open).collect(),
        hist.iter().map(|x| x.high).collect(),
        hist.iter().map(|x| x.low).collect(),
        hist.iter().map(|x| x.close).collect(),
    );
    let p = npcore::feature_panel(&b, None, &[5, 15], None);
    assert_eq!(p.names().len(), g["columns"].as_array().unwrap().len());
    check_panel("D panel", &panel_cols(&p), &g["panel"], RTOL);
    let x = npcore::model_inputs(&p, &b, None);
    check_panel("D model inputs", &input_cols(&x), &g["inputs"], 2e-7);
    check_signals("D", &p, &b, &g["signals"]);
}

#[test]
fn npcore_small_pieces() {
    let g = &golden()["npcore"];
    let xg = [f64::NAN, 1.0, 2.0, f64::NAN, f64::NAN, 5.0, 4.0, f64::NAN, 3.0];
    let got: Vec<Value> = npcore::ewm_alpha(&xg, 0.3, 2).iter().map(|&v| dcore::pyjson::fnum(v)).collect();
    assert_same(&Value::Array(got), &g["ewm_gaps"], 0.0, "ewm gaps");
    let rq = [3.0, f64::NAN, 1.0, 4.0, 1.0, 5.0, f64::NAN, 9.0, 2.0, 6.0, 5.0, 3.0, 5.0];
    let got: Vec<Value> = npcore::rolling_quantile(&rq, 5, 2, 0.3).iter().map(|&v| dcore::pyjson::fnum(v)).collect();
    assert_same(&Value::Array(got), &g["rolling_quantile"], 0.0, "rolling quantile");
}

// ---- wilder and supertrend, every value ------------------------------------------------------------------

fn opt_list(v: &Value) -> Vec<f64> {
    v.as_array().unwrap().iter().map(|x| x.as_f64().unwrap_or(f64::NAN)).collect()
}

fn same_bits(what: &str, a: &[f64], b: &[f64]) {
    assert_eq!(a.len(), b.len(), "{what}: length");
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        assert!(x.to_bits() == y.to_bits() || (x.is_nan() && y.is_nan()), "{what}[{i}]: {x} vs {y}");
    }
}

#[test]
fn npcore_wilder_and_supertrend_exact() {
    let g = &golden()["npcore"]["exact"];
    let c = opt_list(&g["c"]);
    let (h, l) = (fl(&g["h"]), fl(&g["l"]));
    same_bits("wilder", &npcore::wilder(&c, 14), &opt_list(&g["wilder"]));
    let gap: Vec<f64> = c.iter().enumerate().map(|(i, &v)| if i == 7 { f64::NAN } else { v }).collect();
    same_bits("wilder_gap", &npcore::wilder(&gap, 14), &opt_list(&g["wilder_gap"]));
    let cc: Vec<f64> = c.iter().zip(&h).map(|(&v, &hh)| if v.is_nan() { hh } else { v }).collect();
    for (k, v) in npcore::supertrend(&h, &l, &cc, 10, 3.0) {
        same_bits(&k, &v, &opt_list(&g["supertrend"][k.as_str()]));
    }
}

// ---- live models ------------------------------------------------------------------------------------------

fn model_value(v: &Value) -> f64 {
    match v {
        Value::Null => f64::NAN,
        Value::String(s) if s == "inf" => f64::INFINITY,
        Value::String(s) if s == "-inf" => f64::NEG_INFINITY,
        x => x.as_f64().unwrap(),
    }
}

#[test]
fn live_models_predict_like_numpy() {
    use misc::live_models::{self, LiveModel};
    let mut report = vec![];
    for name in live_models::NAMES {
        let g = &golden()["live_models"][name];
        let m = live_models::load(name, None).unwrap().unwrap();
        assert_eq!(m.meta()["kind"], g["kind"], "{name}");
        assert_eq!(json!(m.features()), g["features"], "{name}");
        assert!(matches!((&m, g["kind"].as_str().unwrap()), (LiveModel::Tree(_), "tree") | (LiveModel::Mlp(_), "mlp")));
        let x: Vec<f64> = g["rows"].as_array().unwrap().iter().flat_map(|r| r.as_array().unwrap().iter().map(model_value)).collect();
        let pred = m.predict(&x);
        let want = fl(&g["pred"]);
        assert_eq!(pred.len(), want.len());
        let mut worst = 0.0f64;
        for (i, (a, b)) in pred.iter().zip(&want).enumerate() {
            let rel = (a - b).abs() / b.abs().max(1e-300);
            assert!(rel <= 1e-12 || (a - b).abs() <= 1e-15, "{name} row {i}: {a} vs {b} (rel {rel:e})");
            worst = worst.max(rel);
        }
        for (i, b) in fl(&g["one_row"]).iter().enumerate() {
            let a = pred[i];
            assert!((a - b).abs() <= 1e-12 * b.abs().max(1e-3), "{name} one row {i}: {a} vs {b}");
        }
        report.push(format!("{name}: max rel {worst:.2e}"));
    }
    eprintln!("{}", report.join("; "));
    // loaded once and shared
    let a = live_models::cached("btst").unwrap();
    let b = live_models::cached("btst").unwrap();
    assert!(std::sync::Arc::ptr_eq(&a, &b));
    assert!(live_models::cached("no_such_model").is_none());
}

#[test]
fn live_models_from_a_folder_and_npz_parts() {
    use misc::live_models;
    // a folder without the files: not exported
    let dir = std::env::temp_dir().join(format!("misc-live-models-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    assert!(live_models::load("intraday", Some(&dir)).unwrap().is_none());
    // the same files on disk read the same as the built-in copy
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../python/optionselling/trained/algo_models");
    for ext in ["json", "npz"] {
        std::fs::copy(src.join(format!("intraday.{ext}")), dir.join(format!("intraday.{ext}"))).unwrap();
    }
    let disk = live_models::load("intraday", Some(&dir)).unwrap().unwrap();
    assert_eq!(disk, live_models::load("intraday", None).unwrap().unwrap());
    let arrays = live_models::read_npz(&std::fs::read(src.join("intraday.npz")).unwrap()).unwrap();
    let names: Vec<&str> = arrays.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(names, ["feat", "thr", "left", "right", "dleft", "miss", "leaf", "roots"]);
    assert_eq!(arrays[0].1.shape, [4740]);
    let mlp = live_models::read_npz(&std::fs::read(src.join("btst.npz")).unwrap()).unwrap();
    let w0 = &mlp.iter().find(|(k, _)| k == "0_w0").unwrap().1;
    assert_eq!(w0.shape, [128, 97]);
    std::fs::remove_dir_all(&dir).ok();
}
