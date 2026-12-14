//! The credit-trade shadow against Python (python/golden/gen_rank.py, section "algo_credit"), and the ported tests
//! of tests/test_algo_credit.py.
mod common;

use chrono::{Datelike, Duration, NaiveDate};
use common::*;
use dcore::clock::Holidays;
use dcore::model::{ChainFrame, ChainRow, Kind};
use quant::util::Bar;
use rank::algo_credit::*;
use rank::ranker::{synthetic_priced, FeatureRow, RankModel, Ranker, CORE};
use rusqlite::{types::ValueRef, Connection};
use serde_json::{json, Map, Value};

fn g() -> &'static Value {
    &golden()["algo_credit"]
}

const EXP: &str = "2026-12-15";

fn exp() -> NaiveDate {
    day(EXP)
}

fn legs() -> Vec<StoredLeg> {
    vec![
        StoredLeg { kind: Kind::Upper, strike: 26000.0, expiry: exp(), side: -1, units: 1, entry: 100.0 },
        StoredLeg { kind: Kind::Lower, strike: 26000.0, expiry: exp(), side: -1, units: 1, entry: 90.0 },
    ]
}

fn legs_text() -> String {
    format!(r#"[{{"kind": "U", "strike": 26000.0, "expiry": "{EXP}", "side": -1, "units": 1, "entry": 100.0}}, {{"kind": "L", "strike": 26000.0, "expiry": "{EXP}", "side": -1, "units": 1, "entry": 90.0}}]"#)
}

fn small_frame(d: NaiveDate, spot: f64, ce: Option<f64>, pe: Option<f64>) -> ChainFrame {
    let ts = dcore::clock::combine(d, chrono::NaiveTime::from_hms_opt(15, 35, 0).unwrap(), &cfg());
    let mut f = ChainFrame::new(ts, spot);
    for (kind, px) in [(Kind::Upper, ce), (Kind::Lower, pe)] {
        if let Some(px) = px {
            let mut r = ChainRow::new(exp(), 26000.0, kind);
            r.ltp = px;
            f.rows.push(r);
        }
    }
    f
}

fn conn() -> Connection {
    let c = Connection::open_in_memory().unwrap();
    ensure_tables(&c).unwrap();
    c
}

fn add(c: &Connection, d: &str, key: &str, sl: f64, target: f64, pick: i64) {
    c.execute(
        "INSERT INTO algo_credit (day, key, pick, expected, min_edge, expiry, legs, multiple, capital, costs, sl_gd, \
         target_gd) VALUES (?, ?, ?, 0.01, 0, ?, ?, 65, 150000, 100, ?, ?)",
        rusqlite::params![d, key, pick, EXP, legs_text(), sl, target],
    )
    .unwrap();
}

fn rows(c: &Connection, sql: &str) -> Vec<Value> {
    let mut st = c.prepare(sql).unwrap();
    let names: Vec<String> = st.column_names().iter().map(|s| s.to_string()).collect();
    let mut q = st.query([]).unwrap();
    let mut out = vec![];
    while let Some(r) = q.next().unwrap() {
        let mut m = Map::new();
        for (i, n) in names.iter().enumerate() {
            let v = match r.get_ref(i).unwrap() {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(x) => json!(x),
                ValueRef::Real(x) => json!(x),
                ValueRef::Text(t) => json!(std::str::from_utf8(t).unwrap()),
                ValueRef::Blob(_) => Value::Null,
            };
            m.insert(n.clone(), v);
        }
        out.push(Value::Object(m));
    }
    out
}

fn dump(c: &Connection) -> Value {
    json!({"trades": rows(c, "SELECT * FROM algo_credit ORDER BY id"), "days": rows(c, "SELECT * FROM algo_credit_days ORDER BY day")})
}

/// tests/test_algo_credit.py `bars`: a gentle sine history before `day`.
fn sin_bars(d: NaiveDate, n: usize, spot: f64) -> Vec<Bar> {
    let mut out: Vec<Bar> = vec![];
    let mut x = d - Duration::days((n as f64 * 1.5) as i64);
    while out.len() < n {
        if x.weekday().num_days_from_monday() < 5 {
            let k = out.len() as f64;
            let c = spot * (1.0 + 0.002 * (k / 7.0).sin());
            out.push(Bar { day: dcore::clock::date_iso(x), open: c * 0.999, high: c * 1.004, low: c * 0.996, close: c,
                           vix_close: Some(13.0 + (k / 11.0).sin()), source: String::new() });
        }
        x += Duration::days(1);
    }
    out.retain(|b| b.day < dcore::clock::date_iso(d));
    out
}

/// Stands in for the trained ranker: a fixed expectation per key (Python's duck-typed `FakeRanker`).
struct FakeRanker {
    values: Map<String, Value>,
    keys: Vec<String>,
}

impl FakeRanker {
    fn new(values: &Value) -> FakeRanker {
        FakeRanker { values: values.as_object().cloned().unwrap_or_default(), keys: CORE.iter().map(|s| s.to_string()).collect() }
    }
}

impl RankModel for FakeRanker {
    fn keys(&self) -> &[String] {
        &self.keys
    }
    fn min_edge(&self) -> f64 {
        0.0
    }
    fn predict(&self, rows: &[FeatureRow]) -> Vec<f64> {
        rows.iter().map(|r| self.values.get(&r.key).and_then(Value::as_f64).unwrap_or(-1.0)).collect()
    }
}

fn decision(d: &Decision) -> Value {
    json!({"pick": d.pick, "note": d.note})
}

#[test]
fn legs_value_at_closes_and_at_expiry() {
    let d11 = day("2026-12-11");
    let got = json!([
        legs_value(&legs(), 65, &small_frame(d11, 26000.0, Some(80.0), Some(70.0)), d11),
        legs_value(&legs(), 65, &small_frame(d11, 26000.0, Some(80.0), None), d11),
        legs_value(&legs(), 65, &small_frame(exp(), 26150.0, None, None), exp()),
        legs_value(&legs(), 65, &small_frame(d11, 26000.0, Some(0.0), Some(70.0)), d11),
    ]);
    check("legs_value", &got, &g()["legs_value"]);
    assert_eq!(got[0], json!(65.0 * 40.0));
    assert_eq!(got[1], Value::Null);
}

#[test]
fn trades_close_at_target_stop_or_expiry() {
    let c = conn();
    add(&c, "2026-12-10", "short_straddle", -3000.0, 2000.0, 1);
    add(&c, "2026-12-10", "short_strangle", -500.0, 1e9, 0);
    add(&c, "2026-12-11", "iron_condor", -3000.0, 1e9, 0);
    let d11 = day("2026-12-11");
    assert_eq!(score_open(&c, d11, &small_frame(d11, 26000.0, Some(80.0), Some(70.0))).unwrap(), 1);
    let got: std::collections::HashMap<String, Value> =
        rows(&c, "SELECT * FROM algo_credit").into_iter().map(|r| (r["key"].as_str().unwrap().to_string(), r)).collect();
    assert_eq!(got["short_straddle"]["reason"], "target");
    assert!((got["short_straddle"]["pnl"].as_f64().unwrap() - 2500.0).abs() < 1e-9);
    assert_eq!(got["short_strangle"]["status"], "open");
    assert!((got["short_strangle"]["last_gd"].as_f64().unwrap() - 2500.0).abs() < 1e-9);
    assert_eq!(got["iron_condor"]["last_day"], Value::Null);
    let d14 = day("2026-12-14");
    assert_eq!(score_open(&c, d14, &small_frame(d14, 26000.0, Some(120.0), Some(100.0))).unwrap(), 1);
    assert_eq!(score_open(&c, exp(), &small_frame(exp(), 26000.0, None, None)).unwrap(), 1);
    let reasons: std::collections::BTreeMap<String, String> = rows(&c, "SELECT * FROM algo_credit")
        .into_iter()
        .map(|r| (r["key"].as_str().unwrap().to_string(), r["reason"].as_str().unwrap().to_string()))
        .collect();
    assert_eq!(reasons["short_straddle"], "target");
    assert_eq!(reasons["short_strangle"], "stop");
    assert_eq!(reasons["iron_condor"], "expiry");
    let board = scoreboard(&c).unwrap();
    let pick = board["table"].as_array().unwrap().iter().find(|r| r["name"] == "ranker pick").unwrap();
    assert_eq!(pick["closed"], 1);
    assert_eq!(pick["net"].as_f64().unwrap(), 2500.0);
}

#[test]
fn decide_records_the_six_core_trades_and_the_pick() {
    let d = day("2026-12-11");
    let priced = synthetic_priced(26000.0, 13.0, d, exp(), &cfg(), 3).unwrap();
    let c = conn();
    let fake = FakeRanker::new(&json!({"iron_condor": 0.02, "short_straddle": 0.01}));
    let out = decide(&c, d, &priced.frame, &sin_bars(d, 320, 26000.0), &[], &Holidays::new(), Some(&fake), &cfg()).unwrap();
    assert_eq!(out.pick.as_deref(), Some("iron_condor"));
    let rs = rows(&c, "SELECT * FROM algo_credit");
    assert_eq!(rs.len(), 6);
    assert_eq!(rs.iter().map(|r| r["pick"].as_i64().unwrap()).sum::<i64>(), 1);
    for r in &rs {
        assert!(r["expiry"] == EXP && r["capital"].as_f64().unwrap() > 0.0);
        assert!(r["sl_gd"].as_f64().unwrap() < 0.0 && 0.0 < r["target_gd"].as_f64().unwrap());
    }
    let c2 = conn();
    let none = decide(&c2, d, &priced.frame, &sin_bars(d, 320, 26000.0), &[], &Holidays::new(), Some(&FakeRanker::new(&json!({}))), &cfg())
        .unwrap();
    assert!(none.pick.is_none() && none.note.contains("no trade"));
    c2.execute("INSERT INTO algo_credit_days (day, pick, note) VALUES ('2026-12-08', NULL, 'expiry day: skipped')", []).unwrap();
    let board = scoreboard(&c2).unwrap();
    let nt = board["table"].as_array().unwrap().iter().find(|r| r["name"] == "no trade").unwrap();
    assert_eq!(nt["closed"], 1);
}

#[test]
fn shadow_steps_match_python() {
    let raw = dcore::trained::load_model_json("ranker").unwrap();
    let trained = Ranker::from_dict(&raw["model"]).unwrap();
    for history in ["sin", "real"] {
        let c = conn();
        let mut steps = vec![];
        for (i, s) in inputs()["algo_seq"].as_array().unwrap().iter().enumerate() {
            let d = day(s[0].as_str().unwrap());
            let (spot, vix) = (f(&s[1]), f(&s[2]));
            let frame = if d == exp() {
                small_frame(d, spot, None, None)
            } else {
                (*synthetic_priced(spot, vix, d, exp(), &cfg(), i as i64 + 3).unwrap().frame).clone()
            };
            let closed = score_open(&c, d, &frame).unwrap();
            let bars = if history == "sin" { sin_bars(d, 320, 26000.0) } else { real_bars(&dcore::clock::date_iso(d)) };
            let res = if s[3].is_null() {
                Value::Null
            } else {
                let fake = FakeRanker::new(&s[3]);
                let r: &dyn RankModel = if s[3] == "trained" { &trained } else { &fake };
                decision(&decide(&c, d, &frame, &bars, &[], &Holidays::new(), Some(r), &cfg()).unwrap())
            };
            steps.push(json!({"closed": closed, "decision": res}));
        }
        let got = json!({"steps": steps, "tables": dump(&c), "scoreboard": scoreboard(&c).unwrap()});
        let dmax = check(history, &got, &g()[history]);
        println!("{history} max rel {dmax:e}");
    }
    let c = conn();
    let d8 = day("2026-12-08");
    let p8 = synthetic_priced(26000.0, 13.0, d8, exp(), &cfg(), 0).unwrap();
    check("no_ranker", &decision(&decide(&c, d8, &p8.frame, &sin_bars(d8, 320, 26000.0), &[], &Holidays::new(), None, &cfg()).unwrap()),
          &g()["no_ranker"]);
    let d9 = day("2026-12-09");
    let p9 = synthetic_priced(26000.0, 13.0, d9, exp(), &cfg(), 0).unwrap();
    let short = sin_bars(d9, 320, 26000.0);
    let fake = FakeRanker::new(&json!({}));
    check("short_history", &decision(&decide(&c, d9, &p9.frame, &short[..100], &[], &Holidays::new(), Some(&fake), &cfg()).unwrap()),
          &g()["short_history"]);
    let mut hol = Holidays::new();
    hol.insert(day("2026-12-10"));
    check("sessions_until", &json!([sessions_until(d8, exp(), &Holidays::new()), sessions_until(d8, exp(), &hol),
                                    sessions_until(exp(), exp(), &Holidays::new())]), &g()["sessions_until"]);
}
