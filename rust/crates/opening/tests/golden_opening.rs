//! Golden comparisons with the Python modules (python/golden/gen_opening.py -> rust/golden/data/opening.json):
//! the opening model on the Muhurat case, the stored pipeline and the shipped history; opening_auto's inputs,
//! batches, scores and a replayed morning; the trained option estimator and its clock on the shipped days;
//! the algo paper loop on synthetic minutes with the starter rules, and the shipped playbook on the shipped daily
//! history with synthetic minutes after it and the trained estimator.
mod common;

use chrono::{Duration, NaiveDate};
use common::*;
use dcore::clock::{dt_iso, localize_naive, Holidays};
use dcore::model::Kind;
use dcore::pyjson::py_float_repr;
use indexmap::IndexMap;
use misc::algo_risk::RiskLimits;
use misc::npcore::{daily_bars, from_minutes, Bars};
use opening::algo_auto::{self as aa, AlgoAuto, AlgoDesk, AlgoEngine, Quote, Row, Source};
use opening::opening::*;
use opening::opening_auto::{self as oa, OpeningAuto, Prints, Typed};
use opening::option_estimator::*;
use opening::util::PyResult;
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::Arc;
use store::history_days::BrokerGet;
use store::telemetry::TelemetryStore;

fn g(path: &[&str]) -> &'static Value {
    let mut v = golden();
    for k in path {
        v = &v[*k];
    }
    assert!(!v.is_null() || path.is_empty(), "no golden value at {path:?}");
    v
}

fn preds_json(preds: &[OpeningPrediction]) -> Value {
    Value::Array(preds.iter().map(|p| p.to_dict()).collect())
}

fn err_text<T>(r: PyResult<T>) -> Value {
    match r {
        Ok(_) => Value::Null,
        Err(e) => json!(e.described()),
    }
}

fn nan_null(v: &[f64]) -> Value {
    Value::Array(v.iter().map(|x| if x.is_finite() { json!(x) } else { Value::Null }).collect())
}

fn imap(m: &IndexMap<String, f64>) -> Value {
    Value::Object(m.iter().map(|(k, v)| (k.clone(), json!(v))).collect())
}

fn opt(x: Option<f64>) -> Value {
    x.map(|v| json!(v)).unwrap_or(Value::Null)
}

fn params(name: &str) -> OpeningParams {
    OpeningParams::from_dict(Some(&inputs()["params"][name]))
}

fn param_names() -> Vec<String> {
    inputs()["params"].as_object().unwrap().keys().cloned().collect()
}

fn report_max() {
    let m = MAX_DIFF.lock();
    eprintln!("max relative difference so far: {:e} at {}", m.0, m.1);
}

// =============================================================================================== opening

#[test]
fn golden_opening_model() {
    let o = g(&["opening"]);
    check("model_version", &json!(model_version()), &o["model_version"]);
    let spec = muhurat_case();
    check("muhurat_spec", &spec.to_dict(), &o["muhurat_spec"]);
    for name in param_names() {
        let p = params(&name);
        let preds = predict_open(&spec, &p, 4000).unwrap();
        let errors: Vec<Value> = preds.iter().map(|x| x.errors().map(|e| e.to_dict()).unwrap_or(Value::Null)).collect();
        let got = json!({"preds": preds_json(&preds), "summary": summarize(&preds), "errors": errors});
        check(&format!("muhurat.{name}"), &got, &o["muhurat"][name.as_str()]);
        check(&format!("loss.{name}"), &json!(loss(&[spec.clone()], &p).unwrap()), &o["loss"][name.as_str()]);
    }
    let mut vix_spec = muhurat_case();
    vix_spec.vix_now = Some(18.3);
    check("muhurat_vix_now", &preds_json(&predict_open(&vix_spec, &OpeningParams::default(), 1000).unwrap()), &o["muhurat_vix_now"]);
    let p = OpeningParams { k_imb: 0.1, k_oi: 0.05, ..OpeningParams::default() };
    for (i, case) in o["predict_contract"].as_array().unwrap().iter().enumerate() {
        let kw = &case["kw"];
        let kind = Kind::parse(s(&case["kind"])).unwrap();
        let pred = predict_contract(&spec, f(&case["strike"]), kind, &p, kw["n_mc"].as_u64().unwrap_or(4000) as usize,
                                    kw["seed"].as_i64().unwrap_or(7), kw["buy_qty"].as_f64(), kw["sell_qty"].as_f64(),
                                    kw["oi_chg"].as_f64().unwrap_or(0.0))
            .unwrap();
        check(&format!("predict_contract[{i}]"), &pred.to_dict(), &case["pred"]);
    }
    let (best, best_l) = calibrate(&[spec.clone()], &OpeningParams::default()).unwrap();
    check("calibrate", &json!({"params": best.to_dict(), "loss": best_l}), &o["calibrate"]);

    // the stale in-the-money close
    let mut stale = muhurat_case();
    let low = stale.ce.sorted_keys()[0];
    let fwd = stale.parity_forward(PARITY_STRIKES).unwrap();
    stale.ce.insert(low, (fwd - low - 30.0).max(1.0));
    let got = json!({"default": preds_json(&predict_open(&stale, &OpeningParams::default(), 4000).unwrap()),
                     "guide": preds_json(&predict_open(&stale, &params("guide"), 4000).unwrap())});
    check("stale_itm", &got, &o["stale_itm"]);

    // tags, parity, round trips
    let tags: Map<String, Value> = o["tags"]
        .as_object()
        .unwrap()
        .keys()
        .map(|t| {
            let (k, kind) = parse_tag(t).unwrap();
            (t.clone(), json!([k, kind.value()]))
        })
        .collect();
    check("tags", &Value::Object(tags), &o["tags"]);
    for (t, want) in o["tag_errors"].as_object().unwrap() {
        check(&format!("tag_errors.{t}"), &err_text(parse_tag(t)), want);
    }
    let ct: Vec<String> = [(24900.0, Kind::Lower), (25000.4, Kind::Upper), (24850.5, Kind::Upper), (24750.5, Kind::Lower)]
        .iter()
        .map(|(k, kind)| contract_tag(*k, *kind))
        .collect();
    check("contract_tags", &json!(ct), &o["contract_tags"]);
    for (n, want) in o["parity"].as_object().unwrap() {
        check(&format!("parity.{n}"), &opt(spec.parity_forward(n.parse().unwrap())), want);
    }
    let text = serde_json::to_string(&spec.to_dict()).unwrap();
    check("roundtrip", &OpeningSpec::from_dict(&serde_json::from_str(&text).unwrap()).unwrap().to_dict(), &o["roundtrip"]);
    let pd = OpeningParams::from_dict(Some(&json!({"gap_weekend": 0.5, "anchor": "futures", "nope": 3, "parity_strikes": 4})));
    check("params_from_dict", &pd.to_dict(), &o["params_from_dict"]);
    let none = regular_open_spec(ymd(2026, 12, 12), ymd(2026, 12, 13), naive("2026-12-11T15:30:00"), 1.0, 1.0, Book::new(), Book::new(),
                                 None, None, &Holidays::default(), vec![], &cfg(), None);
    check("no_trading_day", &err_text(none), &o["no_trading_day"]);
    report_max();
}

#[test]
fn golden_opening_clock() {
    let o = g(&["opening"]);
    let segs: HashMap<String, Vec<Segment>> = inputs()["segments"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), parse_segments(v.as_array().unwrap()).unwrap()))
        .collect();
    let mut got = vec![];
    for case in o["clock"].as_array().unwrap() {
        let ss = &segs[s(&case["segs"])];
        let p = params(s(&case["params"]));
        let now = naive(s(&case["now"]));
        let reflects = case["reflects"].as_bool().unwrap();
        let mut c = case.as_object().unwrap().clone();
        c.insert("var".into(), json!(remaining_var_minutes(now, ss, &p, reflects)));
        c.insert("tau".into(), json!(tau_years(now, ss, &p, reflects)));
        got.push(Value::Object(c));
    }
    check("clock", &Value::Array(got), &o["clock"]);
    let week = make_segments_default(&[ymd(2026, 12, 4), ymd(2026, 12, 7), ymd(2026, 12, 8), ymd(2026, 12, 10)]);
    let early = make_segments(&[ymd(2026, 12, 8), ymd(2026, 12, 9)], "weekend", hms(9, 0, 0), hms(15, 0, 0));
    check("make_segments", &json!({"week": week, "early": early}), &o["make_segments"]);
    check("ushape", &json!(ushape_cum()), &o["ushape"]);
    let hist: Vec<f64> = dcore::trained::history_bars().iter().map(|b| b.close).collect();
    let got = json!({"muhurat": ewma_vol_annual(&MUHURAT_CLOSES, 0.94), "short": ewma_vol_annual(&MUHURAT_CLOSES[..11], 0.94),
                     "twelve": ewma_vol_annual(&MUHURAT_CLOSES[..12], 0.94), "lam": ewma_vol_annual(&MUHURAT_CLOSES, 0.8),
                     "history": ewma_vol_annual(&hist[hist.len() - 300..], 0.94)});
    check("ewma", &got, &o["ewma"]);
    report_max();
}

#[test]
fn golden_opening_store() {
    let so = g(&["opening", "store"]);
    let dir = TempDir::new("gstore");
    let store = TelemetryStore::open(Some(&dir.db("desk.db")), &cfg()).unwrap();
    store.save_frame(&frame("store_fri"), "intraday").unwrap();
    store.save_frame(&frame("store_mon"), "intraday").unwrap();
    let d7 = ymd(2026, 12, 7);
    for (name, side) in [("three", Some(3)), ("six", Some(6)), ("all", None)] {
        let vix = if side == Some(6) { Some(13.5) } else { None };
        let sp = spec_from_store(&store, d7, 24060.0, vix, None, None, side, &cfg()).unwrap();
        check(&format!("spec_{name}"), &sp.to_dict(), &so[format!("spec_{name}").as_str()]);
    }
    let errs = json!({
        "no_snapshot": err_text(spec_from_store(&store, ymd(2026, 11, 7), 1.0, None, None, None, None, &cfg())),
        "no_expiry": err_text(spec_from_store(&store, d7, 1.0, None, None, Some(ymd(2027, 1, 1)), None, &cfg())),
    });
    check("spec_errors", &errs, &so["spec_errors"]);
    let spec3 = spec_from_store(&store, d7, 24060.0, None, None, None, Some(3), &cfg()).unwrap();
    let preds3 = predict_open(&spec3, &OpeningParams::default(), 4000).unwrap();
    check("store.preds", &preds_json(&preds3), &so["preds"]);
    let run_id = log_run(&store.conn(), &spec3, &preds3, &OpeningParams::default(), naive("2026-12-07T09:10:00"), None).unwrap();
    check("runs", &json!(runs(&store.conn()).unwrap()), &so["runs"]);
    let (prints, source) = first_prints_from_store(&store, d7, 3.0, &cfg(), None).unwrap();
    check("prints", &json!({"prints": imap(&prints), "source": source}), &so["prints"]);
    let (p2, s2) = first_prints_from_store(&store, ymd(2026, 12, 8), 3.0, &cfg(), None).unwrap();
    check("prints_none", &json!([imap(&p2), s2]), &so["prints_none"]);
    let scored = score_run(&store.conn(), run_id, &prints, &source).unwrap();
    check("scored", &preds_json(&scored), &so["scored"]);
    check("scored_summary", &summarize(&scored), &so["scored_summary"]);
    let (again, p, meta) = load_run(&store.conn(), run_id).unwrap();
    check("load_run", &json!({"spec": again.to_dict(), "params": p.to_dict(), "meta": meta}), &so["load_run"]);
    check("stored", &preds_json(&stored_predictions(&store.conn(), run_id).unwrap()), &so["stored"]);
    let saved = save_score(&store.conn(), run_id, &again, &scored, "again", Some(naive("2026-12-07T09:20:00"))).unwrap();
    check("save_score", &json!(saved), &so["save_score"]);
    check("daily_scores", &strip(&json!(daily_scores(&store.conn(), 120).unwrap()), "scored_at"), &strip(&so["daily_scores"], "scored_at"));
    let (names, rows) = error_rows(&store.conn(), None).unwrap();
    check("error_rows", &json!({"names": names, "rows": rows}), &so["error_rows"]);
    let csv = dir.join("errors.csv");
    check("csv_rows", &json!(write_errors_csv(&store.conn(), &csv, None).unwrap()), &so["csv_rows"]);
    let text = std::fs::read_to_string(&csv).unwrap();
    if text != s(&so["csv"]) {
        std::fs::write("/tmp/rust_errors.csv", &text).unwrap();
        std::fs::write("/tmp/py_errors.csv", s(&so["csv"])).unwrap();
    }
    assert_eq!(text, s(&so["csv"]), "the errors CSV text differs");
    let (best, best_l) = calibrate(&[again], &OpeningParams::default()).unwrap();
    check("store.calibrate", &json!({"params": best.to_dict(), "loss": best_l}), &so["calibrate"]);
    let some: IndexMap<String, f64> = so["rescore_prints"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), f(v))).collect();
    check("rescored", &preds_json(&score_run(&store.conn(), run_id, &some, "partial").unwrap()), &so["rescored"]);
    check("rescored_daily", &strip(&json!(daily_scores(&store.conn(), 120).unwrap()), "scored_at"), &so["rescored_daily"]);
    let stale = [is_stale_print(10.0, Some(10.0)), is_stale_print(10.0, Some(10.1)), is_stale_print(10.0, None),
                 is_stale_print(10.0, Some(f64::NAN))];
    check("is_stale", &json!(stale), &so["is_stale"]);
    report_max();
}

// =============================================================================================== opening_auto

fn open() -> NaiveDate {
    ymd(2026, 12, 9)
}

fn prints_json(p: &Prints) -> Value {
    Value::Object(p.iter().map(|(e, m)| (e.to_string(), imap(m))).collect())
}

fn book_json(b: &Book) -> Value {
    Value::Object(b.iter().map(|(k, v)| (py_float_repr(k), json!(v))).collect())
}

fn pending_json(conn: &Connection, now: &dcore::clock::Dt) -> Value {
    Value::Array(oa::pending_scores(conn, now, oa::CATCH_UP_DAYS).unwrap().iter().map(|b| b.to_json()).collect())
}

#[test]
fn golden_opening_auto_batches() {
    let a = g(&["opening_auto"]);
    let dir = TempDir::new("gauto");
    let store = store_with_close(&dir, "auto.db");
    let mut inputs = oa::gather_inputs(&store, None, &at(open(), 9, 10, 0), None, &cfg(), Typed::default(), oa::AUTO_EXPIRIES,
                                       Some(frame("auto_live")))
        .unwrap();
    check("inputs", &inputs.describe(), &a["inputs"]);
    let books: Map<String, Value> = inputs.books.iter().map(|(e, (ce, pe))| (e.to_string(), json!([book_json(ce), book_json(pe)]))).collect();
    check("inputs_books", &Value::Object(books), &a["inputs_books"]);
    let result = oa::predict_batch(&store, &mut inputs, &at(open(), 9, 10, 0), "auto", &OpeningParams::default(), &cfg(), 200).unwrap();
    check("predict_batch", &result, &a["predict_batch"]);
    let first = oa::prints_from_frame(&frame("auto_first"));
    check("prints_first", &prints_json(&first), &a["prints_first"]);
    check("prints_live", &prints_json(&oa::prints_from_frame(&frame("auto_live"))), &a["prints_live"]);
    let bid = result["batch_id"].as_i64().unwrap();
    let scored = oa::score_batch(&store.conn(), bid, &first, "test", Some(naive("2026-12-09T09:16:00"))).unwrap();
    check("score_batch", &scored, &a["score_batch"]);
    check("batches", &json!(oa::batches(&store.conn(), 30).unwrap()), &a["batches"]);
    check("auto.daily_scores", &strip(&json!(daily_scores(&store.conn(), 120).unwrap()), "scored_at"), &a["daily_scores"]);
    let (names, rows) = error_rows(&store.conn(), None).unwrap();
    check("auto.error_rows", &json!({"names": names, "n": rows.len(), "first": rows[0], "last": rows[rows.len() - 1]}), &a["error_rows"]);
    let run1 = result["runs"][0]["run_id"].as_i64().unwrap();
    check("preds_run1", &preds_json(&stored_predictions(&store.conn(), run1).unwrap()), &a["preds_run1"]);
    let manual = oa::predict_batch(&store, &mut inputs, &at(open(), 9, 12, 0), "manual", &OpeningParams::default(), &cfg(), 50).unwrap();
    check("manual", &manual, &a["manual"]);
    for (label, when) in [("before", at(open(), 9, 15, 0)), ("after", at(open(), 9, 16, 0)), ("evening", at(open(), 15, 40, 0)),
                          ("later", at(ymd(2026, 12, 15), 10, 0, 0)), ("too_late", at(ymd(2026, 12, 20), 10, 0, 0))] {
        check(&format!("pending.{label}"), &pending_json(&store.conn(), &when), &a["pending"][label]);
    }
    check("clear_score", &json!(oa::clear_score(&store.conn(), bid).unwrap()), &a["clear_score"]);
    check("batches_cleared", &json!(oa::batches(&store.conn(), 1).unwrap()), &a["batches_cleared"]);
    check("fmt_summary", &json!([oa::fmt_summary(&json!({"scored": 0})), oa::fmt_summary(&scored["summary"])]), &a["fmt_summary"]);
    let open_time = open().and_time(hms(9, 15, 0));
    let mut timing = Map::new();
    for (label, when) in [("early1", at(open(), 9, 11, 4)), ("early2", at(open(), 9, 15, 17)), ("day_before", at(ymd(2026, 12, 8), 16, 0, 0)),
                          ("live", at(open(), 9, 15, 20)), ("live_end", at(open(), 9, 45, 0)), ("stored", at(open(), 9, 50, 0)),
                          ("next_day", at(ymd(2026, 12, 10), 9, 20, 0))] {
        let v = match oa::score_timing(open_time, &when) {
            Ok(x) => json!(x),
            Err(e) => json!(e.described()),
        };
        timing.insert(label.into(), v);
    }
    check("score_timing", &Value::Object(timing), &a["score_timing"]);
    report_max();
}

#[test]
fn golden_opening_auto_gather() {
    let cases = g(&["opening_auto", "gather"]);
    let dir = TempDir::new("ggather");
    let store = store_with_close(&dir, "auto.db");
    let empty = TelemetryStore::open(Some(&dir.db("empty.db")), &cfg()).unwrap();
    let typed = |pre: Option<f64>, close: Option<f64>, vix: Option<f64>| Typed { fut_preopen: pre, fut_close: close, vix_now: vix };
    let d8 = ymd(2026, 12, 8);
    #[allow(clippy::type_complexity)]
    let runs: Vec<(&str, &TelemetryStore, dcore::clock::Dt, Option<NaiveDate>, Typed, i64, Option<&str>)> = vec![
        ("typed", &store, at(open(), 8, 0, 0), None, typed(Some(24111.0), Some(24001.0), Some(14.0)), 6, None),
        ("missing_preopen", &store, at(open(), 8, 0, 0), None, Typed::default(), 6, None),
        ("demo_history", &store, at(open(), 9, 10, 0), None, typed(None, Some(24050.0), None), 6, Some("auto_live_real")),
        ("early_live", &store, at(open(), 9, 5, 0), None, Typed::default(), 6, Some("auto_live_early")),
        ("one_expiry", &store, at(open(), 9, 10, 0), None, Typed::default(), 1, Some("auto_live")),
        ("open_date_given", &store, at(open(), 9, 10, 0), Some(ymd(2026, 12, 10)), typed(Some(24090.0), None, None), 6, Some("auto_live")),
        ("after_open", &store, at(open(), 10, 0, 0), None, typed(Some(24090.0), None, None), 6, Some("auto_live")),
        ("weekend", &store, at(ymd(2026, 12, 12), 11, 0, 0), None, typed(Some(24090.0), None, None), 6, Some("auto_live")),
        ("evening", &empty, at(d8, 21, 0, 0), None, Typed::default(), 6, Some("auto_evening")),
        ("evening_typed", &empty, at(d8, 21, 0, 0), None, typed(Some(24100.0), None, None), 6, Some("auto_evening")),
        ("nothing", &empty, at(open(), 9, 10, 0), None, typed(Some(24100.0), Some(24000.0), None), 6, None),
        ("no_close", &empty, at(open(), 9, 10, 0), None, typed(Some(24100.0), None, None), 6, None),
    ];
    assert_eq!(runs.len(), cases.as_object().unwrap().len());
    for (label, st, now, od, ty, n, live) in runs {
        let got = match oa::gather_inputs(st, None, &now, od, &cfg(), ty, n, live.map(frame)) {
            Ok(i) => json!({"describe": i.describe()}),
            Err(e) => json!({"error": e.described()}),
        };
        check(&format!("gather.{label}"), &got, &cases[label]);
    }
    report_max();
}

#[test]
fn golden_opening_auto_replayed_morning() {
    let r = g(&["opening_auto", "replay"]);
    let dir = TempDir::new("greplay");
    let store = store_with_close(&dir, "replay.db");
    let feed = Arc::new(FrameFeed::new(&[("09:10:05", "replay_0910"), ("09:15:25", "replay_0915")]));
    let desk = FakeOpeningDesk::new(store, Some(feed.clone()), true);
    let auto = OpeningAuto::new(cfg(), None);
    let mut steps = vec![];
    for (label, when, job) in [("too_early", at(open(), 9, 5, 0), None), ("predict", at(open(), 9, 10, 5), Some("predict")),
                               ("predict_late", at(open(), 9, 14, 31), None), ("score_too_early", at(open(), 9, 15, 10), None),
                               ("score", at(open(), 9, 15, 25), Some("score")), ("after", at(open(), 9, 30, 0), None),
                               ("weekend", at(ymd(2026, 12, 12), 9, 11, 0), None)] {
        let mut rec = json!({"label": label, "now": dt_iso(&when), "due": auto.due(&desk.store, &when, false).unwrap()});
        if let Some(job) = job {
            auto.run(&desk, job, &when);
            rec["status"] = auto.status();
            rec["due_after"] = json!(auto.due(&desk.store, &when, false).unwrap());
        }
        steps.push(rec);
    }
    check("replay.steps", &Value::Array(steps), &r["steps"]);
    check("replay.feed_asked", &Value::Array(feed.asked.lock().clone()), &r["feed_asked"]);
    check("replay.batches", &json!(oa::batches(&desk.store.conn(), 30).unwrap()), &r["batches"]);
    check("replay.daily_scores", &strip(&json!(daily_scores(&desk.store.conn(), 120).unwrap()), "scored_at"), &r["daily_scores"]);
    // no broker: the 9:10 run fails and says why
    *desk.feed.lock() = None;
    let auto2 = OpeningAuto::new(cfg(), None);
    auto2.run(&desk, "predict", &at(ymd(2026, 12, 10), 9, 10, 5));
    check("replay.no_broker", &auto2.status(), &r["no_broker"]);
    // (the Python lists of notes and messages were read at the end, so they hold the failure too)
    let notes = desk.notes.lock().clone();
    assert_eq!(notes.len(), r["notes"].as_array().unwrap().len());
    assert_eq!(notes.iter().map(|n| n[0].clone()).collect::<Vec<_>>(), r["notes"].as_array().unwrap().iter().map(|n| n[0].clone()).collect::<Vec<_>>());
    assert!(notes.iter().all(|n| !n[1].as_str().unwrap_or("").contains('<')), "{notes:?}");
    // the Telegram texts are the desk's own layout now (HTML, key fact first); what is sent, when and under which
    // key still matches Python
    let sent = desk.sent.lock().clone();
    let no_text = |v: &[Value]| Value::Array(v.iter().map(|m| json!([m[0], m[2], m[3]])).collect());
    check("replay.sent", &no_text(&sent), &no_text(r["sent"].as_array().unwrap()));
    let t0 = sent[0][1].as_str().unwrap();
    assert!(t0.starts_with("🌅 <b>Opening gap +177.8</b> · futures 24089.9 → 24267.7"), "{t0}");
    assert!(sent[1][1].as_str().unwrap().starts_with("🎯 <b>Opening model scored</b>\n322 contracts"), "{}", sent[1][1]);
    assert!(sent[2][1].as_str().unwrap().starts_with("⚠️ <b>Opening model: predict failed</b>"), "{}", sent[2][1]);
    report_max();
}

#[test]
fn golden_opening_auto_catch_up_from_candles() {
    let c = g(&["opening_auto", "candles"]);
    let dir = TempDir::new("gcandles");
    let store = store_with_close(&dir, "candles.db");
    let mut inputs = oa::gather_inputs(&store, None, &at(open(), 9, 10, 0), None, &cfg(), Typed::default(), oa::AUTO_EXPIRIES,
                                       Some(frame("candle_live")))
        .unwrap();
    let result = oa::predict_batch(&store, &mut inputs, &at(open(), 9, 10, 0), "auto", &OpeningParams::default(), &cfg(), 100).unwrap();
    check("candles.predict_batch", &result, &c["predict_batch"]);
    let bid = result["batch_id"].as_i64().unwrap();
    oa::score_batch(&store.conn(), bid, &oa::prints_from_frame(&frame("auto_late")), "live chain at 09:21:51",
                    Some(naive("2026-12-09T09:22:00")))
        .unwrap();
    let auto = OpeningAuto::new(cfg(), None);
    let now = at(open(), 15, 40, 0);
    check("candles.pending", &pending_json(&store.conn(), &now), &c["pending"]);
    check("candles.due_plain", &json!(auto.due(&store, &now, false).unwrap()), &c["due_plain"]);
    check("candles.due_candles", &json!(auto.due(&store, &now, true).unwrap()), &c["due_candles"]);
    let wanted = oa::wanted_contracts(&store.conn(), bid).unwrap();
    let wj: Map<String, Value> = wanted.iter().map(|(e, v)| (e.to_string(), json!(v.iter().collect::<Vec<_>>()))).collect();
    check("candles.wanted", &Value::Object(wj), &c["wanted"]);
    let broker = Arc::new(CandleBroker::from_inputs());
    let prints = oa::prints_from_candles(broker.as_ref() as &dyn BrokerGet, open(), &wanted, &cfg(), Some(open())).unwrap();
    check("candles.prints", &prints_json(&prints), &c["prints"]);
    let desk = FakeOpeningDesk::new(store, Some(Arc::new(CandleBroker::from_inputs())), false);
    auto.run(&desk, "catch_up", &now);
    check("candles.status", &auto.status(), &c["status"]);
    check("candles.due_after", &json!(auto.due(&desk.store, &now, true).unwrap()), &c["due_after"]);
    check("candles.notes", &Value::Array(desk.notes.lock().clone()), &c["notes"]);
    check("candles.daily_scores", &strip(&json!(daily_scores(&desk.store.conn(), 120).unwrap()), "scored_at"), &c["daily_scores"]);
    check("candles.batches", &json!(oa::batches(&desk.store.conn(), 30).unwrap()), &c["batches"]);
    report_max();
}

// =============================================================================================== option_estimator

fn hist_days() -> Vec<NaiveDate> {
    dcore::trained::history_bars().iter().map(|b| day(&b.day)).collect()
}

#[test]
fn golden_option_estimator() {
    let e = g(&["option_estimator"]);
    let est = OptionEstimator::load().unwrap();
    let dir = TempDir::new("gest");
    let path = dir.join("est.json");
    est.save(&path).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    if text != s(&e["save_text"]) {
        std::fs::write("/tmp/rust_est.json", &text).unwrap();
        std::fs::write("/tmp/py_est.json", s(&e["save_text"])).unwrap();
    }
    assert_eq!(text, s(&e["save_text"]), "the saved estimator text differs");
    check("x_grid", &json!(x_grid()), &e["x_grid"]);
    let mut rows = vec![];
    for r in e["grid"].as_array().unwrap() {
        let (spot, strike, tau, vix, call) = (f(&r[0]), f(&r[1]), f(&r[2]), f(&r[3]), r[4].as_bool().unwrap());
        rows.push(json!([spot, strike, tau, vix, call, est.atm_iv(tau, vix), est.iv(spot, strike, tau, vix),
                         est.price(spot, strike, tau, vix, call), est.delta(spot, strike, tau, vix, call)]));
    }
    check("grid", &Value::Array(rows), &e["grid"]);
    let sr: Vec<Value> = e["smile_ratio"].as_array().unwrap().iter().map(|r| json!([r[0], r[1], est.smile_ratio(f(&r[0]), f(&r[1]))])).collect();
    check("smile_ratio", &Value::Array(sr), &e["smile_ratio"]);
    check("forward", &json!([est.forward(24000.0, 0.0), est.forward(24000.0, 0.01), est.forward(24000.0, 0.1)]), &e["forward"]);
    let sfd: Vec<Value> = e["strike_for_delta"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let k = est.strike_for_delta(f(&r[0]), f(&r[1]), f(&r[2]), r[3].as_bool().unwrap(), f(&r[4]), f(&r[5]));
            json!([r[0], r[1], r[2], r[3], r[4], r[5], k])
        })
        .collect();
    check("strike_for_delta", &Value::Array(sfd), &e["strike_for_delta"]);

    let days = hist_days();
    let clock = TradingClock::with_days(&days);
    let cr: Vec<Value> = e["clock"].as_array().unwrap().iter().map(|r| json!([r[0], r[1], clock.tau_at(naive(s(&r[0])), day(s(&r[1])))])).collect();
    check("clock", &Value::Array(cr), &e["clock"]);
    let arr = clock.tau_many(&[naive("2026-12-01T09:15:00"), naive("2026-12-01T12:22:00"), naive("2026-12-01T15:30:00")], ymd(2026, 12, 9));
    check("clock_array", &json!(arr), &e["clock_array"]);
    let tc: Vec<Value> = e["tau_at_close"].as_array().unwrap().iter().map(|r| json!([r[0], r[1], clock.tau_at_close(day(s(&r[0])), day(s(&r[1])))])).collect();
    check("tau_at_close", &Value::Array(tc), &e["tau_at_close"]);
    let hol = TradingClock::new(&days, 0.3, 0.25, &[ymd(2026, 12, 25), ymd(2027, 1, 26)]);
    let ch: Vec<Value> = e["clock_holidays"].as_array().unwrap().iter().map(|r| json!([r[0], r[1], hol.tau_at(naive(s(&r[0])), day(s(&r[1])))])).collect();
    check("clock_holidays", &Value::Array(ch), &e["clock_holidays"]);
    let cal = expiry_calendar(&days, None, None);
    check("calendar", &json!(cal.iter().map(|d| d.to_string()).collect::<Vec<_>>()), &e["calendar"]);
    let win = expiry_calendar(&days, Some(ymd(2025, 8, 1)), Some(ymd(2025, 10, 1)));
    check("calendar_window", &json!(win.iter().map(|d| d.to_string()).collect::<Vec<_>>()), &e["calendar_window"]);
    let ne: Vec<Value> = e["next_expiries"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let n = [1, 2, 5][i % 3];
            json!([r[0], next_expiries(&cal, naive(s(&r[0])), n).iter().map(|d| d.to_string()).collect::<Vec<_>>()])
        })
        .collect();
    check("next_expiries", &Value::Array(ne), &e["next_expiries"]);
    let iv: Vec<Value> = e["implied_vol"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let v = opening::option_estimator::implied_vol(f(&r[0]), f(&r[1]), f(&r[2]), f(&r[3]), r[4].as_bool().unwrap(), RATE, 64);
            json!([r[0], r[1], r[2], r[3], r[4], if v.is_finite() { json!(v) } else { Value::Null }])
        })
        .collect();
    check("implied_vol", &Value::Array(iv), &e["implied_vol"]);

    // the synthetic estimator of the Python tests
    let mut syn = OptionEstimator::default();
    syn.atm_a = vec![0.0; syn.dte_edges.len()];
    syn.atm_b = vec![1.0; syn.dte_edges.len()];
    let grid = syn.x_grid.clone();
    syn.smile = syn.smile_groups.iter().map(|_| grid.iter().map(|x| 1.0 + 0.02 * x.powi(2) - 0.03 * x).collect()).collect();
    syn.carry = 0.07;
    check("synthetic_smile", &json!(syn.smile[0]), &e["synthetic_smile"]);
    let sp: Vec<Value> = e["synthetic_prices"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, r)| json!([r[0], syn.price(24000.0, f(&r[0]), 3.0 / 252.0, 14.0, i % 2 == 0)]))
        .collect();
    check("synthetic_prices", &Value::Array(sp), &e["synthetic_prices"]);

    // anchored surfaces, built by hand
    let mut surf = HashMap::new();
    for v in inputs()["surfaces"].as_array().unwrap() {
        let sf = Surface { day: day(s(&v["day"])), expiry: day(s(&v["expiry"])), atm: f(&v["atm"]), vix: f(&v["vix"]), tau: f(&v["tau"]),
                           carry: f(&v["carry"]), smile: fl(&v["smile"]) };
        surf.insert((sf.day, sf.expiry), sf);
    }
    let cs = ChainSurfaces::new(est.clone(), surf, Some(TradingClock::with_days(&days)));
    let an: Vec<Value> = e["anchor"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let got = cs.anchor(day(s(&r[0])), day(s(&r[1]))).map(|x| json!([x.day.to_string(), x.expiry.to_string()]));
            json!([r[0], r[1], got.unwrap_or(Value::Null)])
        })
        .collect();
    check("anchor", &Value::Array(an), &e["anchor"]);
    let ts: Vec<_> = e["ts_path"].as_array().unwrap().iter().map(|t| naive(s(t))).collect();
    let pp: Vec<Value> = e["price_path"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let got = cs.price_path(day(s(&r[0])), day(s(&r[1])), &ts, &[24010.0, 23980.0, 24100.0, 24120.0], &[13.5, 14.1, 13.0, 12.9],
                                    f(&r[2]), r[3].as_bool().unwrap());
            json!([r[0], r[1], r[2], r[3], nan_null(&got)])
        })
        .collect();
    check("price_path", &Value::Array(pp), &e["price_path"]);
    report_max();
}

// =============================================================================================== algo_auto

#[test]
fn golden_algo_synthetic_minutes() {
    let syn = g(&["algo_auto", "synthetic"]);
    let (m4, m3) = (minutes("m4"), minutes("m3"));
    for name in ["ema_cross_5m", "orb_15m", "rsi_reversal_5m", "supertrend_15m", "vwap_pullback", "bb_squeeze_15m"] {
        for passed in [false, true] {
            let m = if name == "ema_cross_5m" { &m4 } else { &m3 };
            let eng = run_engine(m, source_for(name, passed, 0.3), None, &[], None);
            let key = format!("{name}|{}", if passed { "True" } else { "False" });
            check(&key, &engine_dump(&eng), &syn[key.as_str()]);
        }
    }
    let src = source_for("ema_cross_5m", true, 0.3);
    let tight = RiskLimits { max_daily_loss: 0.0001, ..RiskLimits::default() };
    check("ema_cross_5m|tight", &engine_dump(&run_engine(&m3, src.clone(), Some(tight), &[], None)), &syn["ema_cross_5m|tight"]);
    let ev = event(s(&inputs()["event_at"]), "RBI policy", 3);
    check("ema_cross_5m|event", &engine_dump(&run_engine(&m3, src, None, &[ev], None)), &syn["ema_cross_5m|event"]);
    let off = naive(s(&inputs()["off_at"]));
    check("ema_cross_5m|off", &engine_dump(&run_engine(&m3, source_for("ema_cross_5m", false, 0.0), None, &[], Some(off))),
          &syn["ema_cross_5m|off"]);
    report_max();
}

struct ViewDesk {
    store: TelemetryStore,
    db: String,
}

impl AlgoDesk for ViewDesk {
    fn store(&self) -> Option<&TelemetryStore> {
        Some(&self.store)
    }
    fn background(&self) -> bool {
        true
    }
    fn history_feed(&self) -> Option<Arc<dyn BrokerGet + Send + Sync>> {
        None
    }
    fn live_frame(&self) -> PyResult<Option<dcore::model::ChainFrame>> {
        Ok(None)
    }
    fn notify(&self, _kind: &str, _text: &str, _key: &str) -> Result<(), String> {
        Ok(())
    }
    fn db_path(&self) -> Option<String> {
        Some(self.db.clone())
    }
}

/// The shipped playbook (four sources marked passed) over three days of synthetic minutes after the shipped daily
/// history, with the trained estimator, the trading clock of the shipped days, VIX bars and two events.
#[test]
fn golden_algo_shipped_playbook_on_the_shipped_history() {
    let l = g(&["algo_auto", "live"]);
    let playbook = aa::load_playbook().unwrap();
    check("playbook", &json!(playbook.iter().map(|s| s.to_json()).collect::<Vec<_>>()), g(&["algo_auto", "playbook"]));
    let passed: Vec<usize> = inputs()["live_passed"].as_array().unwrap().iter().map(|x| x.as_u64().unwrap() as usize).collect();
    let er = [0.3, 0.2, 0.25, 0.4];
    let sources: Vec<Source> = playbook
        .iter()
        .enumerate()
        .map(|(k, s)| Source { passed: passed.contains(&k), expected_r: er[k % 4], ..s.clone() })
        .collect();
    let hist = dcore::trained::history_bars();
    let days = hist_days();
    let est = Arc::new(OptionEstimator::load().unwrap());
    let clock = Arc::new(TradingClock::with_days(&days));
    let dir = TempDir::new("glive");
    let db = dir.db("algo.db");
    let astore = TelemetryStore::open(Some(&db), &cfg()).unwrap();
    let limits = RiskLimits { min_reward_risk: f(&inputs()["live_min_reward_risk"]), ..RiskLimits::default() };
    let mut eng = AlgoEngine::new(astore.shared_conn(), &cfg(), Some(sources.clone()), Some(limits), Some(est.clone()), Some(clock.clone()),
                                  Holidays::default())
        .unwrap();
    let m = minutes("live_minutes");
    let vix = &inputs()["live_vix"];
    let vc = fl(&vix["c"]);
    let vbars = Bars::new(il(&vix["ts"]), vc.clone(), vc.iter().map(|x| x + 0.05).collect(), vc.iter().map(|x| x - 0.05).collect(), vc.clone());
    let events = [event("2026-12-14T13:00:00", "Fed decision", 3), event("2026-12-15T11:00:00", "CPI", 2)];
    let mut steps = vec![];
    for j in 1..m.ts.len() {
        let start = from_minutes(m.ts[j]);
        let now = localize_naive(start + Duration::seconds(4), &cfg());
        let b = bars_at(&m, j);
        let today = now.date_naive();
        let lo = today - Duration::days(aa::DAILY_DAYS);
        let rows: Vec<_> = hist.iter().filter(|r| {
            let d = day(&r.day);
            lo <= d && d <= today - Duration::days(1)
        }).collect();
        let daily = daily_bars(&rows.iter().map(|r| day(&r.day)).collect::<Vec<_>>(), rows.iter().map(|r| r.open).collect(),
                               rows.iter().map(|r| r.high).collect(), rows.iter().map(|r| r.low).collect(),
                               rows.iter().map(|r| r.close).collect());
        let daily = aa::join_today(&daily, &b);
        let spot = m.o[j];
        let wall = now.naive_local();
        let (est2, clock2) = (est.clone(), clock.clone());
        let quote = move |e: NaiveDate, k: f64, is_call: bool| {
            if k % 100.0 == 50.0 && k > spot + 300.0 {
                return None; // a strike without a live price
            }
            Some(Quote::mid(est2.price(spot, k, clock2.tau_at(wall, e), 14.0, is_call)))
        };
        let out = eng.step(&now, &b, Some(&vbars), Some(&daily), &quote, None, None, &events, j <= 2 * 375 + 200).unwrap();
        if !out.opened.is_empty() || !out.closed.is_empty() || out.skipped.is_some() {
            steps.push(json!({"j": j, "now": dt_iso(&now), "out": out.to_json()}));
        }
    }
    let mut dump = engine_dump(&eng);
    dump["steps"] = Value::Array(steps);
    for key in ["rows", "decisions", "events", "scoreboard", "steps"] {
        check(&format!("live.{key}"), &dump[key], &l[key]);
    }
    for d in ["2026-12-11", "2026-12-14", "2026-12-15"] {
        check(&format!("live.day_summary.{d}"), &eng.day_summary(day(d)).unwrap(), &l["day_summary"][d]);
    }
    let book_now = localize_naive(naive("2026-12-15T15:40:00"), &cfg());
    let bk = eng.book(&book_now).unwrap();
    let book = json!({"closed": bk.closed.iter().map(|c| json!([c.day.to_string(), c.net, c.style])).collect::<Vec<_>>(),
                      "open_styles": bk.open_styles, "opened_today": bk.opened_today, "peak": bk.peak, "equity": bk.equity(),
                      "today_net": bk.pnl_since(book_now.date_naive())});
    check("live.book", &book, &l["book"]);
    let exps: [Option<Vec<NaiveDate>>; 4] =
        [None, Some(vec![ymd(2026, 12, 15)]), Some(vec![ymd(2026, 12, 15), ymd(2026, 12, 22)]), Some(vec![ymd(2026, 12, 1)])];
    let ef: Vec<Value> = l["expiry_for"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let src = sources.iter().find(|x| x.name == s(&r[0])).unwrap();
            let now = localize_naive(naive(s(&r[1])), &cfg());
            let got = eng.expiry_for(&now, src, exps[i % 4].as_deref()).map(|(d, t)| json!([d.to_string(), t]));
            json!([r[0], r[1], got.unwrap_or(Value::Null)])
        })
        .collect();
    check("live.expiry_for", &Value::Array(ef), &l["expiry_for"]);
    let lt: Vec<Value> = l["last_ts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let src = sources.iter().find(|x| x.name == s(&r[0])).unwrap();
            json!([r[0], r[1], eng.last_ts(&localize_naive(naive(s(&r[1])), &cfg()), src)])
        })
        .collect();
    check("live.last_ts", &Value::Array(lt), &l["last_ts"]);
    // the page's view of the same book
    let auto = AlgoAuto::new(cfg(), Some(Box::new(move || book_now)));
    *auto.engine.lock() = Some(eng);
    let desk = ViewDesk { store: astore, db };
    let mut view = auto.view(&desk).unwrap();
    let ev: Vec<Value> = view["events"].as_array().unwrap().iter().take(5).cloned().collect();
    view["events"] = Value::Array(ev);
    check("live.view", &view, &l["view"]);
    report_max();
}

fn row(v: &Value) -> Row {
    v.as_object().unwrap().clone()
}

#[test]
fn golden_algo_helpers() {
    let h = g(&["algo_auto", "helpers"]);
    let conn = parking_lot::Mutex::new(Connection::open_in_memory().unwrap());
    let auto = AlgoAuto::new(cfg(), None);
    check("settings_default", &auto.settings(&conn.lock()).unwrap(), &h["settings_default"]);
    for (i, step) in h["save_settings"].as_array().unwrap().iter().enumerate() {
        let kw = &step["kw"];
        let limits = kw.get("limits").and_then(|v| v.as_object());
        if limits.is_some_and(|m| m.values().any(|v| v.is_null())) {
            continue; // a NaN limit (JSON has no NaN): Python refuses it, and the state stays as it was
        }
        let got = auto.save_settings(&conn, kw.get("enabled").and_then(|v| v.as_bool()), limits, kw.get("approve").and_then(|v| v.as_bool()));
        match got {
            Ok(v) => check(&format!("save_settings[{i}]"), &v, &step["out"]),
            Err(e) => check(&format!("save_settings[{i}]"), &json!(e.described()), &step["error"]),
        }
    }
    let text: String = conn.lock().query_row("SELECT value FROM algo_settings", [], |r| r.get(0)).unwrap();
    assert_eq!(text, s(&h["settings_saved_text"]));
    let sample: Vec<Row> = inputs()["sample_rows"].as_array().unwrap().iter().map(row).collect();
    check("row_view", &json!(sample.iter().map(aa::row_view).collect::<Vec<_>>()), &h["row_view"]);
    // entry and exit messages: the desk's own Telegram layout (Python's texts are in the golden file for reference)
    let entries: Vec<String> = sample.iter().map(aa::entry_text).collect();
    assert_eq!(entries.len(), h["entry_text"].as_array().unwrap().len());
    assert!(entries.iter().all(|t| t.starts_with("📥 <b>") && t.contains(" NIFTY ") && t.contains("<i>Algo paper · ")), "{entries:?}");
    let exits: Vec<String> = sample.iter().filter(|r| r.get("prem_out").is_some_and(|v| !v.is_null())).map(aa::exit_text).collect();
    assert_eq!(exits.len(), h["exit_text"].as_array().unwrap().len());
    for (r, t) in sample.iter().filter(|r| r.get("prem_out").is_some_and(|v| !v.is_null())).zip(&exits) {
        let net = r.get("net").and_then(Value::as_f64).unwrap_or(f64::NAN);
        assert!(t.starts_with(&format!("{} <b>{}</b> · NIFTY ", dcore::tgfmt::dot(net), dcore::tgfmt::rs_signed(net))), "{t}");
    }
    check("stats", &aa::stats(&sample.iter().collect::<Vec<_>>()), &h["stats"]);
    check("by_source", &aa::by_source(&sample), &h["by_source"]);
    let cand: Vec<aa::CandleRow> = inputs()["candle_rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r[0].as_i64().unwrap(), r[1].as_f64(), r[2].as_f64(), r[3].as_f64(), r[4].as_f64()))
        .collect();
    let bf = aa::bars_from(&cand).unwrap();
    check("bars_from", &json!({"ts": bf.ts, "o": nan_null(&bf.o), "h": nan_null(&bf.h), "l": nan_null(&bf.l), "c": nan_null(&bf.c)}),
          &h["bars_from"]);
    let hist = dcore::trained::history_bars();
    let dr = &hist[hist.len() - 30..];
    let dd = daily_bars(&dr.iter().map(|r| day(&r.day)).collect::<Vec<_>>(), dr.iter().map(|r| r.open).collect(),
                        dr.iter().map(|r| r.high).collect(), dr.iter().map(|r| r.low).collect(), dr.iter().map(|r| r.close).collect());
    let m = minutes("live_minutes");
    let lb = Bars::new(m.ts[..400].to_vec(), m.o[..400].to_vec(), m.h[..400].to_vec(), m.l[..400].to_vec(), m.c[..400].to_vec());
    let jt = aa::join_today(&dd, &lb);
    check("join_today", &json!({"label": jt.label, "o": nan_null(&jt.o), "h": nan_null(&jt.h), "l": nan_null(&jt.l), "c": nan_null(&jt.c),
                                "shown_from": jt.shown_from}), &h["join_today"]);
    let playbook = aa::load_playbook().unwrap();
    let rt: Vec<Value> = playbook[..3].iter().map(|s| Source::from_json(&s.to_json()).unwrap().to_json()).collect();
    check("source_round_trip", &json!(rt), &h["source_round_trip"]);
    let minimal = Source::from_json(&json!({"name": "orb_15m", "window": ["09:20", "11:00:00"], "target_r": null})).unwrap();
    check("source_minimal", &minimal.to_json(), &h["source_minimal"]);
    let report = aa::report_text(&inputs()["day_summary"], &localize_naive(naive("2026-12-14T15:36:00"), &cfg()));
    assert_eq!(report, s(&h["report"]));
    // the day's report as sent: the same day summary, one index, no profile books
    let sum = &inputs()["day_summary"];
    let day = aa::IndexDay::from_view("Nifty 50", sum, &json!({"sims": []}), 0);
    let text = aa::day_report_text(&[day.clone()], "Mon 14 Dec");
    let book_net = sum["book"]["net"].as_f64().unwrap_or(0.0);
    assert_eq!(day.book_net, book_net);
    assert_eq!(day.book_trades, sum["book"]["trades"].as_i64().unwrap_or(0));
    assert!(text.contains(&format!("Algo book {}", dcore::tgfmt::rs_signed(book_net))), "{text}");
    report_max();
}

#[test]
fn golden_file_is_small() {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../golden/data/opening.json");
    assert!(std::fs::metadata(p).unwrap().len() < 4_000_000);
}
