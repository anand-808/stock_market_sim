//! Port of tests/test_opening_auto.py. The SyntheticFeed chains are made in Python and stored in the golden
//! inputs; the desk (webui.DeskState) is a fake OpeningDesk. Not ported: test_the_broker_rate_limit_is_waited_out
//! (IndstocksFeed lives in the feeds crate), and the asserts on DeskState.opening_action / opening_runs (webui).
mod common;

use chrono::NaiveDate;
use common::*;
use indexmap::IndexMap;
use opening::opening::{daily_scores, error_rows, write_errors_csv};
use opening::opening_auto::*;
use serde_json::Value;
use std::sync::Arc;
use store::telemetry::TelemetryStore;

fn open() -> NaiveDate {
    ymd(2026, 12, 9) // a Wednesday
}

fn stored() -> Vec<NaiveDate> {
    vec![ymd(2026, 12, 15), ymd(2026, 12, 22), ymd(2026, 12, 29)]
}

/// The broker also has a monthly the store never saw.
fn later() -> Vec<NaiveDate> {
    let mut v = stored();
    v.push(ymd(2027, 1, 26));
    v
}

fn gather(store: &TelemetryStore, now: &dcore::clock::Dt, typed: Typed, live: Option<&str>) -> opening::util::PyResult<OpenInputs> {
    gather_inputs(store, None, now, None, &cfg(), typed, AUTO_EXPIRIES, live.map(frame))
}

#[test]
fn inputs_are_fetched_for_every_expiry() {
    let dir = TempDir::new("inputs");
    let store = store_with_close(&dir, "desk.db");
    let live = frame("auto_live");
    let mut inputs = gather(&store, &at(open(), 9, 10, 0), Typed::default(), Some("auto_live")).unwrap();
    assert_eq!(inputs.open_date, open());
    assert_eq!(inputs.books.keys().copied().collect::<Vec<_>>(), later()); // stored three + the live-only monthly
    assert_eq!(inputs.sources["closes 2026-12-15"], "stored snapshot");
    assert!(inputs.sources["closes 2027-01-26"].starts_with("live chain"));
    assert!(inputs.fut_preopen == live.futures && inputs.fut_close != inputs.fut_preopen);
    assert!(inputs.sources["fut_close"].starts_with("stored snapshot"));
    assert!(inputs.books.values().all(|(ce, pe)| ce.len() > 20 && pe.len() > 20)); // the whole chain

    let result = predict_batch(&store, &mut inputs, &at(open(), 9, 10, 0), "auto", &Default::default(), &cfg(), 200).unwrap();
    let runs: Vec<&str> = result["runs"].as_array().unwrap().iter().map(|r| s(&r["expiry"])).collect();
    let want: Vec<String> = later().iter().map(|e| e.to_string()).collect();
    assert_eq!(runs, want);
    assert_eq!(result["late"], false);
    let n: i64 = result["runs"].as_array().unwrap().iter().map(|r| r["contracts"].as_i64().unwrap()).sum();
    assert_eq!(Some(n), inputs.describe()["contracts"].as_i64());

    let first = frame("auto_first");
    let batch = result["batch_id"].as_i64().unwrap();
    let scored = score_batch(&store.conn(), batch, &prints_from_frame(&first), "test", None).unwrap();
    assert!(scored["summary"]["scored"].as_i64().unwrap() > 50);
    let listed = batches(&store.conn(), 30).unwrap();
    assert_eq!(listed[0]["batch_id"].as_i64(), Some(batch));
    assert!(listed[0]["scored_at"].is_string() && listed[0]["runs"].as_array().unwrap().len() == 4);
}

#[test]
fn typed_values_win_and_a_missing_preopen_is_explained() {
    let dir = TempDir::new("typed");
    let store = store_with_close(&dir, "desk.db");
    let typed = Typed { fut_preopen: Some(24111.0), fut_close: Some(24001.0), vix_now: Some(14.0) };
    let inputs = gather(&store, &at(open(), 8, 0, 0), typed, None).unwrap();
    assert_eq!((inputs.fut_preopen, inputs.fut_close, inputs.vix_now), (24111.0, 24001.0, Some(14.0)));
    assert_eq!(inputs.books.keys().copied().collect::<Vec<_>>(), stored());
    let err = gather(&store, &at(open(), 8, 0, 0), Typed::default(), None).unwrap_err();
    assert_eq!(err.kind, "ValueError");
    assert!(err.msg.contains("pre-open"));
}

#[test]
fn the_desk_predicts_at_910_and_scores_after_the_open() {
    let dir = TempDir::new("desk");
    let store = store_with_close(&dir, "desk.db");
    let feed = Arc::new(FrameFeed::new(&[("09:10:05", "replay_0910"), ("09:15:25", "replay_0915")]));
    let desk = FakeOpeningDesk::new(store, Some(feed), false);
    let auto = OpeningAuto::new(cfg(), None);
    let store = &desk.store;
    assert_eq!(auto.due(store, &at(open(), 9, 5, 0), false).unwrap(), None); // too early
    let now = at(open(), 9, 10, 5);
    assert_eq!(auto.due(store, &now, false).unwrap(), Some("predict"));
    auto.run(&desk, "predict", &now);
    assert_eq!(auto.status()["state"], "predicted", "{}", auto.status());
    assert_eq!(auto.due(store, &now, false).unwrap(), None); // once a day
    let now = at(open(), 9, 15, 25);
    assert_eq!(auto.due(store, &now, false).unwrap(), Some("score"));
    auto.run(&desk, "score", &now);
    assert_eq!(auto.status()["state"], "scored", "{}", auto.status());
    assert_eq!(auto.due(store, &now, false).unwrap(), None);
    assert!(desk.notes.lock().iter().any(|e| e[0] == "opening"));
    // (DeskState.opening_action / opening_runs are webui: the batch itself is checked here instead)
    let listed = batches(&store.conn(), 30).unwrap();
    assert_eq!(listed[0]["source"], "auto");
    assert_eq!(listed[0]["runs"].as_array().unwrap().len(), 4);
    let shown = daily_scores(&store.conn(), 120).unwrap();
    assert!(!shown.is_empty() && shown[0]["contracts"].as_i64().unwrap() > 0);
}

#[test]
fn no_run_on_a_holiday_or_weekend() {
    let dir = TempDir::new("weekend");
    let store = store_with_close(&dir, "desk.db");
    let auto = OpeningAuto::new(cfg(), None);
    assert_eq!(auto.due(&store, &at(ymd(2026, 12, 12), 9, 11, 0), false).unwrap(), None); // Saturday
}

#[test]
fn demo_history_never_meets_a_real_preopen() {
    let dir = TempDir::new("demo");
    let store = store_with_close(&dir, "desk.db"); // the stored close is synthetic demo data
    let typed = Typed { fut_close: Some(24050.0), ..Typed::default() };
    let inputs = gather(&store, &at(open(), 9, 10, 0), typed, Some("auto_live_real")).unwrap();
    assert!(inputs.sources.iter().filter(|(k, _)| k.starts_with("closes")).all(|(_, v)| v.starts_with("live chain")));
    assert!(inputs.warnings.iter().any(|w| w.contains("demo (synthetic)")));
}

#[test]
fn the_evening_before_the_live_price_is_the_close() {
    let dir = TempDir::new("evening");
    let store = TelemetryStore::open(Some(&dir.db("desk.db")), &cfg()).unwrap();
    let evening = at(ymd(2026, 12, 8), 21, 0, 0);
    let live = frame("auto_evening");
    let err = gather(&store, &evening, Typed::default(), Some("auto_evening")).unwrap_err();
    assert_eq!(err.kind, "ValueError");
    assert!(err.msg.contains("9:08"), "{}", err.msg);
    let inputs = gather(&store, &evening, Typed { fut_preopen: Some(24100.0), ..Typed::default() }, Some("auto_evening")).unwrap();
    assert!(inputs.open_date == open() && inputs.fut_close == live.futures);
    assert!(inputs.sources["fut_close"].contains("the last close"));
}

#[test]
fn errors_are_saved_every_day_with_their_features() {
    let dir = TempDir::new("errors");
    let store = store_with_close(&dir, "desk.db");
    let mut inputs = gather(&store, &at(open(), 9, 10, 0), Typed::default(), Some("auto_live")).unwrap();
    let result = predict_batch(&store, &mut inputs, &at(open(), 9, 10, 0), "auto", &Default::default(), &cfg(), 100).unwrap();
    let batch = result["batch_id"].as_i64().unwrap();
    let first = prints_from_frame(&frame("auto_first"));
    score_batch(&store.conn(), batch, &first, "test", None).unwrap();

    let scores = daily_scores(&store.conn(), 120).unwrap();
    assert_eq!(scores.len(), 4);
    let mut exp: Vec<String> = scores.iter().map(|s| s["expiry"].as_str().unwrap().to_string()).collect();
    exp.sort();
    assert_eq!(exp, later().iter().map(|e| e.to_string()).collect::<Vec<_>>());
    let sc = &scores[0];
    assert!(sc["open_date"] == "2026-12-09" && sc["contracts"].as_i64().unwrap() > 0 && f(&sc["mae_model"]) >= 0.0);
    assert!(sc["in_band"].as_i64() <= sc["contracts"].as_i64());
    assert!((f(&sc["gap"]) - (inputs.fut_preopen - inputs.fut_close)).abs() < 1e-9);

    let (names, rows) = error_rows(&store.conn(), None).unwrap();
    let total: i64 = scores.iter().map(|x| x["contracts"].as_i64().unwrap()).sum();
    assert_eq!(rows.len() as i64, total);
    let row: IndexMap<&str, &Value> = names.iter().map(|n| n.as_str()).zip(rows[0].iter()).collect();
    for column in ["error", "abs_error", "prev_close_error", "in_band", "delta", "iv_ref", "var_minutes", "days_to_expiry", "moneyness",
                   "gap", "vix_ref"] {
        assert!(!row[column].is_null(), "{column}");
    }
    assert!((f(row["error"]) - (f(row["point"]) - f(row["actual"]))).abs() < 1e-9);

    let out = dir.join("errors.csv");
    assert_eq!(write_errors_csv(&store.conn(), &out, None).unwrap(), rows.len());
    let text = std::fs::read_to_string(&out).unwrap();
    assert_eq!(text.lines().count() - 1, rows.len()); // header + one line per row (no field holds a newline)

    // Scoring again replaces the day's summary instead of adding a second one.
    score_batch(&store.conn(), batch, &first, "again", None).unwrap();
    assert_eq!(daily_scores(&store.conn(), 120).unwrap().len(), 4);
}

#[test]
fn scoring_waits_for_the_open_and_skips_untraded_contracts() {
    let open_time = open().and_time(hms(9, 15, 0));
    for early in [at(open(), 9, 11, 4), at(open(), 9, 15, 17), at(ymd(2026, 12, 8), 16, 0, 0)] {
        let err = score_timing(open_time, &early).unwrap_err();
        assert!(err.kind == "ValueError" && err.msg.contains("too early"));
    }
    assert_eq!(score_timing(open_time, &at(open(), 9, 15, 20)).unwrap(), "live");
    assert_eq!(score_timing(open_time, &at(open(), 9, 50, 0)).unwrap(), "stored");
    assert_eq!(score_timing(open_time, &at(ymd(2026, 12, 10), 9, 20, 0)).unwrap(), "stored"); // never the next day's chain

    let dir = TempDir::new("waits");
    let store = store_with_close(&dir, "desk.db");
    let mut inputs = gather(&store, &at(open(), 9, 10, 0), Typed::default(), Some("auto_live")).unwrap();
    let result = predict_batch(&store, &mut inputs, &at(open(), 9, 10, 0), "manual", &Default::default(), &cfg(), 100).unwrap();
    let batch = result["batch_id"].as_i64().unwrap();
    let run = &result["runs"][0];
    let closes: Vec<(String, f64)> = {
        let conn = store.conn();
        let mut st = conn.prepare("SELECT contract, prev_close FROM opening_predictions WHERE run_id = ?").unwrap();
        let rows = st.query_map([run["run_id"].as_i64().unwrap()], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        rows.map(|r| r.unwrap()).collect()
    };
    let expiry = day(s(&run["expiry"]));

    // Before the open the broker shows yesterday's closes: nothing may count as a first print.
    let mut stale: Prints = IndexMap::new();
    stale.insert(expiry, closes.iter().cloned().collect());
    let got = score_batch(&store.conn(), batch, &stale, "pre-open", None).unwrap();
    assert_eq!(got["summary"]["scored"].as_i64().unwrap_or(0), 0);
    assert!(daily_scores(&store.conn(), 120).unwrap().is_empty());

    // Half the contracts traded: only those are scored, the rest stay at the close and are skipped.
    let mut tags: Vec<&(String, f64)> = closes.iter().collect();
    tags.sort_by(|a, b| a.0.cmp(&b.0));
    let mixed: IndexMap<String, f64> =
        tags.iter().enumerate().map(|(i, (t, c))| (t.clone(), if i % 2 == 1 { c * 1.1 } else { *c })).collect();
    let mut prints: Prints = IndexMap::new();
    prints.insert(expiry, mixed);
    score_batch(&store.conn(), batch, &prints, "live", None).unwrap();
    let scores = daily_scores(&store.conn(), 120).unwrap();
    assert_eq!(scores.len(), 1);
    assert_eq!(scores[0]["contracts"].as_u64(), Some((tags.len() / 2) as u64));
    assert!(f(&scores[0]["mae_prev_close"]) > 0.0);

    // A bad score can be removed: first prints, daily errors and the batch's scored time.
    assert_eq!(clear_score(&store.conn(), batch).unwrap(), 1);
    assert!(daily_scores(&store.conn(), 120).unwrap().is_empty());
    let n: i64 = store.conn().query_row("SELECT COUNT(*) FROM opening_predictions WHERE actual IS NOT NULL", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
    assert!(batches(&store.conn(), 30).unwrap()[0]["scored_at"].is_null());
}

/// The chain read at 09:21 shows six minutes of trading, not the open: the 09:15 candle's open is the first
/// trade. A batch scored from a late chain (or never scored) is scored again from the candles.
#[test]
fn first_trades_come_from_the_0915_candles_and_late_chains_are_rescored() {
    let dir = TempDir::new("candles");
    let store = store_with_close(&dir, "desk.db");
    let mut inputs = gather(&store, &at(open(), 9, 10, 0), Typed::default(), Some("candle_live")).unwrap();
    let result = predict_batch(&store, &mut inputs, &at(open(), 9, 10, 0), "auto", &Default::default(), &cfg(), 100).unwrap();
    let bid = result["batch_id"].as_i64().unwrap();
    // every contract's first trade 2% over its prediction, the first tag of each expiry untraded
    let mut preds: IndexMap<NaiveDate, IndexMap<String, f64>> = IndexMap::new();
    for run in result["runs"].as_array().unwrap() {
        let conn = store.conn();
        let mut st = conn.prepare("SELECT contract, point FROM opening_predictions WHERE run_id = ?").unwrap();
        let rows = st.query_map([run["run_id"].as_i64().unwrap()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))).unwrap();
        preds.insert(day(s(&run["expiry"])), rows.map(|r| r.unwrap()).collect());
    }
    let mut first: IndexMap<NaiveDate, IndexMap<String, Option<f64>>> = IndexMap::new();
    for (e, rows) in &preds {
        let mut m: IndexMap<String, Option<f64>> = rows.iter().map(|(t, px)| (t.clone(), Some(dcore::num::py_round(px * 1.02, 2)))).collect();
        let lowest = m.keys().min().unwrap().clone();
        m[&lowest] = None;
        first.insert(*e, m);
    }
    score_batch(&store.conn(), bid, &prints_from_frame(&frame("auto_late")), "live chain at 09:21:51", None).unwrap();
    let auto = OpeningAuto::new(cfg(), None);
    let now = at(open(), 15, 40, 0);
    let pend = pending_scores(&store.conn(), &now, CATCH_UP_DAYS).unwrap();
    assert_eq!(pend.iter().map(|b| b.batch_id).collect::<Vec<_>>(), [bid]);
    assert!(pend[0].scored);
    assert_eq!(auto.due(&store, &now, false).unwrap(), None); // a plain feed has no candles
    assert_eq!(auto.due(&store, &now, true).unwrap(), Some("catch_up"));
    let broker = Arc::new(CandleBroker::new(first.clone()));
    let desk = FakeOpeningDesk::new(store, Some(broker), false);
    auto.run(&desk, "catch_up", &now);
    assert_eq!(auto.status()["state"], "scored", "{}", auto.status());
    let store = &desk.store;
    assert_eq!(auto.due(store, &now, true).unwrap(), None);
    let scores = daily_scores(&store.conn(), 120).unwrap();
    assert!(scores.iter().all(|x| x["source"] == CANDLE_SOURCE));
    for sc in &scores {
        let rows = &first[&day(s(&sc["expiry"]))];
        let traded: Vec<f64> = rows.values().filter_map(|x| *x).filter(|x| *x != 0.0).collect();
        let want: f64 = traded.iter().sum();
        assert_eq!(sc["contracts"].as_u64(), Some(traded.len() as u64));
        assert!((f(&sc["pct_model"]) - (f(&sc["mae_model"]) * f(&sc["contracts"])) / want).abs() < 1e-9);
        assert!(0.019 < f(&sc["pct_median"]) && f(&sc["pct_median"]) < 0.0205); // every contract off by 2%
        assert!(f(&sc["bias_model"]) < 0.0);
    }
    // The candle's open, not the later minute, and the saved prediction, not a re-run.
    let e0 = later()[0];
    let (tag, px) = first[&e0].iter().find_map(|(t, v)| v.map(|v| (t.clone(), v))).unwrap();
    let got: (f64, f64) = store
        .conn()
        .query_row(
            "SELECT p.actual, p.point FROM opening_predictions p JOIN opening_runs r USING (run_id) \
             WHERE r.batch_id = ? AND r.expiry = ? AND p.contract = ?",
            rusqlite::params![bid, e0.to_string(), tag],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(got, (px, preds[&e0][&tag]));
}

#[test]
fn the_page_lists_one_batch_per_open_preferring_the_automatic_one() {
    let dir = TempDir::new("page");
    let store = store_with_close(&dir, "desk.db");
    let mut inputs = gather(&store, &at(open(), 9, 10, 0), Typed::default(), Some("auto_live")).unwrap();
    let auto = predict_batch(&store, &mut inputs, &at(open(), 9, 10, 0), "auto", &Default::default(), &cfg(), 100).unwrap();
    let manual = predict_batch(&store, &mut inputs, &at(open(), 9, 12, 0), "manual", &Default::default(), &cfg(), 100).unwrap();
    let first = prints_from_frame(&frame("auto_first"));
    score_batch(&store.conn(), manual["batch_id"].as_i64().unwrap(), &first, "test", None).unwrap();
    let ids = |store: &TelemetryStore| -> Vec<i64> {
        let mut v: Vec<i64> = daily_scores(&store.conn(), 120).unwrap().iter().map(|x| x["batch_id"].as_i64().unwrap()).collect();
        v.sort();
        v.dedup();
        v
    };
    assert_eq!(ids(&store), [manual["batch_id"].as_i64().unwrap()]);
    score_batch(&store.conn(), auto["batch_id"].as_i64().unwrap(), &first, "test", None).unwrap();
    assert_eq!(ids(&store), [auto["batch_id"].as_i64().unwrap()]);
}

/// The candles of a whole chain take minutes to read at the login's pace. Begun at 9:15:20, the nearest expiry was
/// asked for before its candle was there and the later ones after it: the day was saved without the nearest expiry
/// and never read again.
#[test]
fn the_nearest_expiry_is_never_left_without_its_first_trades() {
    let dir = TempDir::new("nearest");
    let store = store_with_close(&dir, "desk.db");
    let mut inputs = gather(&store, &at(open(), 9, 10, 0), Typed::default(), Some("candle_live")).unwrap();
    let result = predict_batch(&store, &mut inputs, &at(open(), 9, 10, 0), "auto", &Default::default(), &cfg(), 100).unwrap();
    let bid = result["batch_id"].as_i64().unwrap();
    let mut all: IndexMap<NaiveDate, IndexMap<String, Option<f64>>> = IndexMap::new();
    for (e, tags) in wanted_contracts(&store.conn(), bid).unwrap() {
        all.insert(e, tags.into_iter().map(|t| (t, Some(123.45))).collect());
    }
    let near = *all.keys().min().unwrap();
    let mut early = all.clone();
    early[&near].values_mut().for_each(|v| *v = None);

    // with candles the score waits until the 9:15 minute is over; a plain feed is read at once, as before
    let auto = OpeningAuto::new(cfg(), None);
    assert_eq!(auto.due(&store, &at(open(), 9, 15, 25), false).unwrap(), Some("score"));
    assert_eq!(auto.due(&store, &at(open(), 9, 15, 25), true).unwrap(), None);
    assert_eq!(auto.due(&store, &at(open(), 9, 16, 5), true).unwrap(), Some("score"));

    // the nearest expiry not in yet: nothing is saved, and it is tried again
    let desk = FakeOpeningDesk::new(store, Some(Arc::new(CandleBroker::new(early.clone()))), false);
    auto.run(&desk, "score", &at(open(), 9, 16, 5));
    assert_eq!(auto.status()["state"], "error", "{}", auto.status());
    assert!(desk.notes.lock().is_empty() && batches(&desk.store.conn(), 1).unwrap()[0]["scored_at"].is_null());
    *desk.feed.lock() = Some(Arc::new(CandleBroker::new(all.clone())));
    auto.run(&desk, "score", &at(open(), 9, 17, 5));
    assert_eq!(auto.status()["state"], "scored", "{}", auto.status());
    assert!(!nearest_missing(&desk.store.conn(), bid).unwrap());
    assert_eq!(auto.due(&desk.store, &at(open(), 9, 30, 0), true).unwrap(), None);

    // a day saved without it (as 28 Dec 2026 looked) is read again, and given up when it stays that way
    let some = prints_from_candles(&CandleBroker::new(early.clone()), open(), &wanted_contracts(&desk.store.conn(), bid).unwrap(), &cfg(), Some(open())).unwrap();
    opening::opening_auto::clear_score(&desk.store.conn(), bid).unwrap(); // a score keeps the first trades of an expiry it got none for
    score_batch(&desk.store.conn(), bid, &some, CANDLE_SOURCE, None).unwrap();
    let evening = at(open(), 16, 0, 0);
    assert!(nearest_missing(&desk.store.conn(), bid).unwrap());
    *desk.feed.lock() = Some(Arc::new(CandleBroker::new(early)));
    for _ in 0..GIVE_UP_TRIES {
        assert_eq!(auto.due(&desk.store, &evening, true).unwrap(), Some("catch_up"));
        auto.run(&desk, "catch_up", &evening);
    }
    assert_eq!(auto.due(&desk.store, &evening, true).unwrap(), None);
    *desk.feed.lock() = Some(Arc::new(CandleBroker::new(all)));
    let auto = OpeningAuto::new(cfg(), None); // the desk started again
    assert_eq!(auto.due(&desk.store, &evening, true).unwrap(), Some("catch_up"));
    auto.run(&desk, "catch_up", &evening);
    assert!(!nearest_missing(&desk.store.conn(), bid).unwrap());
    assert_eq!(auto.due(&desk.store, &evening, true).unwrap(), None);
}
