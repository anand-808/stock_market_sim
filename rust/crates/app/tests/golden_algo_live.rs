//! The profiles' live simulators against Python: python/golden/gen_algo_live.py runs the real LiveSims (exported
//! models, trained estimator) through four seeded synthetic sessions around a holiday, one of them with no
//! chain, once with the real models and once with stand-in linear models that take trades in every piece. This
//! test replays the same bars, daily rows and chains (rebuilt from the stored prices) and compares what each
//! step did, view() and report() after each day and the final tables (values at rtol 1e-9, key order too).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use app::algo_kit::DeskRankKit;
use chrono::{NaiveDate, NaiveDateTime, Timelike};
use dcore::clock::{localize_naive, parse_date, Holidays};
use dcore::model::{ChainFrame, ChainRow, Kind};
use dcore::trained::HistoryBar;
use dcore::Settings;
use misc::npcore::{daily_bars, to_minutes, Bars};
use opening::algo_auto::{join_today, Quote, Row};
use opening::algo_live::{self as al, LiveSims, Models, Scorer};
use opening::option_estimator::{OptionEstimator, StrikePicker, TauClock, TradingClock, OVERNIGHT_SHARE, WEEKEND_WEIGHT};
use parking_lot::Mutex;
use rusqlite::Connection;
use serde_json::{json, Map, Value};

const RTOL: f64 = 1e-9;
const ATOL: f64 = 1e-9;

fn golden() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../golden/data/algo_live.json");
    let text = std::fs::read_to_string(&path).expect("golden/data/algo_live.json (run python/golden/gen_algo_live.py)");
    serde_json::from_str(&text).expect("golden json")
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or(f64::NAN)
}

fn day(v: &Value) -> NaiveDate {
    parse_date(v.as_str().unwrap()).unwrap()
}

/// gen_algo_live.py's Fake: a linear score of named columns.
struct Fake {
    base: f64,
    weights: Vec<f64>,
    n_terms: usize,
    features: Vec<String>,
}

impl Fake {
    fn new(spec: &Value) -> Fake {
        let terms: Vec<(String, f64)> =
            spec["terms"].as_array().unwrap().iter().map(|t| (t[0].as_str().unwrap().to_string(), f(&t[1]))).collect();
        let mut features: Vec<String> = terms.iter().map(|t| t.0.clone()).collect();
        for e in spec["extra"].as_array().unwrap() {
            let e = e.as_str().unwrap();
            if !terms.iter().any(|t| t.0 == e) {
                features.push(e.to_string());
            }
        }
        Fake { base: f(&spec["base"]), weights: terms.iter().map(|t| t.1).collect(), n_terms: terms.len(), features }
    }
}

impl Scorer for Fake {
    fn features(&self) -> &[String] {
        &self.features
    }
    fn predict(&self, x: &[f64]) -> Vec<f64> {
        let w = self.features.len();
        x.chunks(w)
            .map(|row| {
                let mut acc = self.base;
                for (w, x) in self.weights.iter().zip(&row[..self.n_terms]) {
                    acc += w * x;
                }
                for v in &row[self.n_terms..] {
                    acc += 1e-5 * al::nan_to_num(*v);
                }
                acc
            })
            .collect()
    }
    fn meta(&self) -> Value {
        json!({})
    }
}

struct Market {
    m1: Bars,
    v5: Bars,
    rows: Vec<HistoryBar>,
    est: OptionEstimator,
    clock: TradingClock,
    holidays: Holidays,
}

fn market(inp: &Value) -> Market {
    let ts: Vec<i64> = inp["m1_ts"].as_array().unwrap().iter().map(|v| v.as_i64().unwrap()).collect();
    let c: Vec<f64> = inp["m1_c"].as_array().unwrap().iter().map(f).collect();
    let h: Vec<f64> = c.iter().map(|x| x * 1.0002).collect();
    let l: Vec<f64> = c.iter().map(|x| x * 0.9998).collect();
    let m1 = Bars::new(ts.clone(), c.clone(), h, l, c);
    let t5: Vec<i64> = ts.iter().step_by(5).copied().collect();
    let n5 = t5.len();
    let v5 = Bars::new(t5, vec![14.0; n5], vec![14.2; n5], vec![13.8; n5], vec![14.0; n5]);
    let rows = inp["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| HistoryBar {
            day: r["day"].as_str().unwrap().to_string(),
            open: f(&r["open"]),
            high: f(&r["high"]),
            low: f(&r["low"]),
            close: f(&r["close"]),
            vix_close: r["vix_close"].as_f64(),
            source: r["source"].as_str().unwrap_or("").to_string(),
        })
        .collect();
    let holiday = day(&inp["holiday"]);
    let clock_days: Vec<NaiveDate> = inp["clock_days"].as_array().unwrap().iter().map(day).collect();
    Market {
        m1,
        v5,
        rows,
        est: OptionEstimator::load().expect("the trained option estimator"),
        clock: TradingClock::new(&clock_days, WEEKEND_WEIGHT, OVERNIGHT_SHARE, &[holiday]),
        holidays: [holiday].into_iter().collect(),
    }
}

type Chain = (Option<Arc<ChainFrame>>, HashMap<(NaiveDate, u64, bool), Quote>, Option<Vec<NaiveDate>>);

/// The stored chain: its frame, quotes and expiries.
fn chain(stored: &Value, now: NaiveDateTime, spot: f64, cfg: &Settings) -> Chain {
    if stored.is_null() {
        return (None, HashMap::new(), None);
    }
    let lo = f(&stored["lo"]);
    let mut frame = ChainFrame::new(localize_naive(now, cfg), spot);
    frame.vix = 14.0;
    let mut book = HashMap::new();
    let mut expiries = vec![];
    for e in stored["expiries"].as_array().unwrap() {
        let expiry = day(&e["expiry"]);
        expiries.push(expiry);
        for (key, call) in [("ce", true), ("pe", false)] {
            for (j, p) in e[key].as_array().unwrap().iter().enumerate() {
                let Some(p) = p.as_f64() else { continue };
                let strike = lo + 50.0 * j as f64;
                let mut r = ChainRow::new(expiry, strike, if call { Kind::Upper } else { Kind::Lower });
                r.ltp = p;
                r.bid = p * 0.995;
                r.ask = p * 1.005;
                r.volume = 1000.0;
                book.insert((expiry, strike.to_bits(), call), Quote { mid: (r.bid + r.ask) / 2.0, bid: r.bid, ask: r.ask });
                frame.rows.push(r);
            }
        }
    }
    (Some(Arc::new(frame)), book, Some(expiries))
}

fn closed_list(rows: &[Row]) -> Value {
    Value::Array(rows.iter().map(|r| json!([r["id"], r["reason"], r["net"]])).collect())
}

fn run(g: &Value, inp: &Value, mk: &Market, fake: bool) -> Value {
    let cfg = Settings::default();
    let kit: Arc<dyn al::RankKit> = Arc::new(DeskRankKit);
    let conn = Arc::new(Mutex::new(Connection::open_in_memory().unwrap()));
    let mut sims = LiveSims::new(conn.clone(), &cfg, mk.holidays.clone(), Some(kit.clone())).unwrap();
    if fake {
        let mut models = Models::new(Some(kit));
        let fk = &inp["fakes"];
        models.intraday = Some(Arc::new(Fake::new(&fk["intraday"])));
        models.btst = Some(Arc::new(Fake::new(&fk["btst"])));
        models.btst2 = Some(Arc::new(Fake::new(&fk["btst2"])));
        sims.models = Some(models);
    }
    let est: &dyn StrikePicker = &mk.est;
    let clock: &dyn TauClock = &mk.clock;
    let mut steps = vec![];
    let mut after_day = Map::new();
    let stored_steps = g["steps"].as_array().unwrap();
    let mut k = 0;
    for d in inp["days"].as_array().unwrap().iter().map(day) {
        let before: Vec<HistoryBar> = mk.rows.iter().filter(|r| r.day.as_str() < dcore::clock::date_iso(d).as_str()).cloned().collect();
        while k < stored_steps.len() && stored_steps[k]["now"].as_str().unwrap().starts_with(&dcore::clock::date_iso(d)) {
            let want = &stored_steps[k];
            k += 1;
            let now = NaiveDateTime::parse_from_str(want["now"].as_str().unwrap(), "%Y-%m-%dT%H:%M:%S").unwrap();
            let upto = mk.m1.ts.partition_point(|t| *t <= to_minutes(&now.with_second(0).unwrap()));
            let m1 = Bars::new(mk.m1.ts[..upto].to_vec(), mk.m1.o[..upto].to_vec(), mk.m1.h[..upto].to_vec(), mk.m1.l[..upto].to_vec(), mk.m1.c[..upto].to_vec());
            let mut rec = Map::new();
            rec.insert("now".into(), want["now"].clone());
            if now.second() != 0 {
                let spot = m1.c[m1.len() - 1];
                let (frame, book, _) = chain(&want["chain"], now, spot, &cfg);
                let quote = move |e: NaiveDate, x: f64, c: bool| book.get(&(e, x.to_bits(), c)).copied();
                rec.insert("kind".into(), json!("half"));
                rec.insert("spot".into(), json!(spot));
                rec.insert("chain".into(), want["chain"].clone());
                match frame {
                    None => {
                        rec.insert("closed".into(), json!("no frame"));
                    }
                    Some(fr) => {
                        let got = al::exit_check(&sims, &localize_naive(now, &cfg), spot, Some(fr), &quote, Some(est), Some(clock), &mk.holidays, &cfg).unwrap();
                        rec.insert("closed".into(), closed_list(&got));
                    }
                }
            } else {
                let days: Vec<NaiveDate> = before.iter().map(|r| parse_date(&r.day).unwrap()).collect();
                let col = |g: fn(&HistoryBar) -> f64| before.iter().map(g).collect::<Vec<f64>>();
                let daily = join_today(&daily_bars(&days, col(|r| r.open), col(|r| r.high), col(|r| r.low), col(|r| r.close)), &m1);
                let cut = m1.ts.partition_point(|t| *t < to_minutes(&now));
                let spot = m1.c[cut - 1];
                let (frame, book, expiries) = chain(&want["chain"], now, spot, &cfg);
                let quote = move |e: NaiveDate, x: f64, c: bool| book.get(&(e, x.to_bits(), c)).copied();
                let out = al::live_step(
                    &mut sims,
                    &localize_naive(now, &cfg),
                    &m1,
                    Some(&mk.v5),
                    Some(&daily),
                    frame,
                    &quote,
                    expiries.as_deref(),
                    Some(est),
                    Some(clock),
                    &before,
                    &[],
                    &[],
                    &mk.holidays,
                    &cfg,
                )
                .unwrap();
                rec.insert("kind".into(), json!("step"));
                rec.insert("spot".into(), json!(spot));
                rec.insert("chain".into(), want["chain"].clone());
                rec.insert("skipped".into(), json!(out.skipped));
                rec.insert(
                    "opened".into(),
                    Value::Array(out.opened.iter().map(|r| json!([r["id"], r["sim"], r["name"], r["lots"]])).collect()),
                );
                rec.insert("closed".into(), closed_list(&out.closed));
                rec.insert("status".into(), sims.status.clone());
            }
            steps.push(Value::Object(rec));
        }
        let mut events = Map::new();
        events.insert(dcore::clock::date_iso(d), json!(["Golden event"]));
        events.insert("2026-12-01".into(), json!(["Not a session"]));
        let mut reports = Map::new();
        for s in inp["reports"].as_array().unwrap() {
            let s = s.as_str().unwrap();
            reports.insert(s.into(), sims.report(s, &events, d).unwrap());
        }
        after_day.insert(dcore::clock::date_iso(d), json!({"view": sims.view(d).unwrap(), "reports": reports}));
    }
    let (dec, state) = {
        let c = conn.lock();
        let mut st = c.prepare("SELECT ts, sim, piece, text FROM live_decisions ORDER BY rowid").unwrap();
        let dec: Vec<Value> = st
            .query_map([], |r| Ok(json!([r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?])))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let mut st = c.prepare("SELECT key, value FROM live_state ORDER BY key").unwrap();
        let state: Vec<Value> = st
            .query_map([], |r| Ok(json!([r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?])))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        (dec, state)
    };
    let trades: Vec<Value> = sims.rows("1=1", &[]).unwrap().into_iter().map(Value::Object).collect();
    json!({"steps": steps, "after_day": after_day, "trades": trades, "decisions": dec, "state": state,
           "sims": al::sims().iter().map(|s| s.to_json()).collect::<Vec<_>>(),
           "rules": al::sims().iter().map(al::rules_text).collect::<Vec<_>>()})
}

fn compare(a: &Value, b: &Value, path: &str, out: &mut Vec<String>, worst: &mut f64) {
    if out.len() >= 40 {
        return;
    }
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
            let d = (x - y).abs();
            let scale = x.abs().max(y.abs());
            let rel = if scale > 1.0 { d / scale } else { d };
            if rel > *worst {
                *worst = rel;
            }
            if d > ATOL + RTOL * scale {
                out.push(format!("{path}: python {x} != rust {y}"));
            }
        }
        (Value::Object(x), Value::Object(y)) => {
            let kx: Vec<&String> = x.keys().collect();
            // keys the Rust desk adds on top of the Python one (such as a leg's leg_spec, Profile 6's trade manager or the time of a trade's last price)
            // are not compared
            let ours = |k: &str| dcore::pyjson::is_extension_key(k) || k == "manager" || k == "twin" || k == "priced_ts";
            let ky: Vec<&String> = y.keys().filter(|k| x.contains_key(*k) || !ours(k)).collect();
            if kx != ky {
                out.push(format!("{path}: keys python {kx:?} != rust {ky:?}"));
                return;
            }
            for (k, v) in x {
                compare(v, &y[k], &format!("{path}.{k}"), out, worst);
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            if x.len() != y.len() {
                out.push(format!("{path}: length python {} != rust {}", x.len(), y.len()));
                return;
            }
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                compare(p, q, &format!("{path}[{i}]"), out, worst);
            }
        }
        // the legs column: JSON text, compared as values
        (Value::String(x), Value::String(y)) if x != y && (x.starts_with('[') || x.starts_with('{')) => {
            match (serde_json::from_str::<Value>(x), serde_json::from_str::<Value>(y)) {
                (Ok(p), Ok(q)) => compare(&p, &q, path, out, worst),
                _ => out.push(format!("{path}: python {x} != rust {y}")),
            }
        }
        _ => {
            if a != b {
                out.push(format!("{path}: python {a} != rust {b}"));
            }
        }
    }
}

/// serde's NaN-free JSON of the Rust side, as Python's clean() made it (NaN and infinities null).
fn cleaned(v: Value) -> Value {
    serde_json::from_str(&serde_json::to_string(&v).unwrap()).unwrap()
}

#[test]
fn golden_algo_live() {
    // recorded from the Python desk, before Profile 5 books sized on their own
    opening::algo_live::PYTHON_SIZING.store(true, std::sync::atomic::Ordering::Relaxed);
    let all = golden();
    let inp = &all["inputs"];
    let mk = market(inp);
    let mut problems = vec![];
    for scenario in ["real", "fake"] {
        let want = &all["golden"][scenario];
        let got = cleaned(run(want, inp, &mk, scenario == "fake"));
        let (mut out, mut worst) = (vec![], 0.0);
        compare(want, &got, scenario, &mut out, &mut worst);
        eprintln!("{scenario}: {} trades, worst difference {worst:e}", got["trades"].as_array().unwrap().len());
        problems.extend(out);
    }
    assert!(problems.is_empty(), "{} differences:\n{}", problems.len(), problems.join("\n"));
}
