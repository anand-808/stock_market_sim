//! The weekly check of the models: the same numbers as Python's (golden/gen_bench.py), marks that come only at the
//! second bad week, and the cards the desk's routes give.

use std::path::{Path, PathBuf};

use chrono::{Duration, NaiveDate};
use dcore::clock::{date_iso, localize_naive, Dt};
use dcore::Settings;
use recorder::bench::{self, Bench, Metric, Row, Usual};
use recorder::predlog::{self, Is, Prediction};
use recorder::{jobs, models};
use rusqlite::Connection;
use serde_json::{json, Value};

struct Tmp(PathBuf);
impl Tmp {
    fn new(name: &str) -> Tmp {
        let p = std::env::temp_dir().join(format!("models-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

fn at(day: NaiveDate) -> Dt {
    localize_naive(day.and_hms_opt(7, 30, 0).unwrap(), &Settings::default())
}

fn x(v: &Value) -> f64 {
    v.as_f64().unwrap_or(f64::NAN)
}

fn same(a: Option<f64>, b: &Value) -> bool {
    match (a, b.as_f64()) {
        (None, None) => true,
        (Some(a), Some(b)) => (a - b).abs() <= 2e-6,
        _ => false,
    }
}

#[test]
fn golden_bench() {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../golden/data/bench.json");
    let g: Value = serde_json::from_str(&std::fs::read_to_string(p).expect("bench.json (run python/golden/gen_bench.py)")).unwrap();
    let mut states = std::collections::BTreeSet::new();
    for c in g["cases"].as_array().unwrap() {
        let b = Bench { own: c["bench"]["reference"]["kind"] == "own", ..models::bench_of(&c["bench"]).unwrap() };
        let rows = c["rows"].as_array().unwrap().iter().map(|r| {
            let t = |i: usize| r[i].as_str().unwrap_or("").to_string();
            Row {
                id: r[0].as_i64().unwrap(),
                day: t(1),
                made_at: t(2),
                live: r[3] == "live",
                version: t(4),
                target: t(5),
                label: t(6),
                value: x(&r[7]),
                actual: x(&r[8]),
                baseline: x(&r[9]),
                inside: r[10].as_i64().map(|v| v != 0),
            }
        });
        let use_ = bench::usable(rows.collect());
        assert_eq!(json!(use_.iter().map(|r| r.id).collect::<Vec<_>>()), c["usable"]);
        let s = bench::stretches(&use_, &b, bench::STEP);
        let want = c["stretches"].as_array().unwrap();
        assert_eq!(s.len(), want.len());
        assert!(s.iter().zip(want).all(|(a, w)| w[0] == a.0.as_str() && (a.1 - x(&w[1])).abs() < 1e-8));
        for k in c["checks"].as_array().unwrap() {
            let got = bench::check(&use_, &b, models::usual_of(&k["reference"]), k["before"] == true);
            let w = &k["check"];
            assert!(same(got.value, &w["value"]) && same(got.middle, &w["middle"]) && same(got.line, &w["line"]) && same(got.floor, &w["floor"]), "{got:?}\n{w}");
            assert_eq!((json!(got.n), json!(got.results), json!(got.live), json!(got.state)), (w["n"].clone(), w["results"].clone(), w["live"].clone(), w["state"].clone()));
            states.insert(got.state);
        }
    }
    assert_eq!(states.len(), 5, "{states:?}");
}

#[test]
fn every_entry_can_be_checked_and_has_its_facts() {
    let facts = models::facts();
    let all = models::entries();
    assert!(all.len() >= 14);
    for e in &all {
        let key = e["key"].as_str().unwrap();
        assert!(facts[key].is_object(), "{key}: run tools/build_model_benchmarks.py");
        for b in e["benchmarks"].as_array().unwrap() {
            assert!(models::bench_of(b).is_some(), "{key} {}", b["id"]);
        }
    }
    for key in ["volatility", "regime", "gap", "fall", "chart"] {
        assert!(matches!(models::usual_of(&facts[key]["NIFTY"]["benchmarks"][main_bench(&all, key)]["reference"]), Some(Usual::Stretches { .. })), "{key}");
    }
    assert!(matches!(models::usual_of(&facts["btst"]["NIFTY"]["benchmarks"]["per_trade"]["reference"]), Some(Usual::Trades { .. })));
}

fn main_bench<'a>(all: &'a [Value], key: &str) -> &'a str {
    let e = all.iter().find(|e| e["key"] == key).unwrap();
    e["benchmarks"].as_array().unwrap().iter().find(|b| b["main"] != false).unwrap()["id"].as_str().unwrap()
}

/// `n` weekdays to `end`, oldest first.
fn weekdays(n: usize, end: NaiveDate) -> Vec<NaiveDate> {
    use chrono::Datelike;
    let mut out: Vec<NaiveDate> = (0..).map(|k| end - Duration::days(k)).filter(|d| d.weekday().num_days_from_monday() < 5).take(n).collect();
    out.reverse();
    out
}

/// Scored next-open predictions: `held` says whether day k's open fell in the range.
fn gaps(c: &Connection, days: &[NaiveDate], version: &str, held: impl Fn(usize) -> bool) {
    for (k, day) in days.iter().enumerate() {
        let day = date_iso(*day);
        let mut p = Prediction::new(&day, "gap", "NIFTY", "gap_pct", Is::Number, 0.05);
        (p.version, p.lo, p.hi, p.band, p.baseline) = (version.into(), -0.6, 0.7, 0.9, 0.0);
        predlog::log(c, &p).unwrap();
        let o = predlog::open_ones(c, "target = 'gap_pct'", &[]).unwrap();
        predlog::score(c, &o[0], if held(k) { 0.1 } else { 1.4 }, None, &day).unwrap();
    }
}

fn states(dir: &Path) -> Vec<(String, String)> {
    let v = models::local(dir);
    v["checks"].as_array().unwrap().iter().map(|c| (c["bench"].as_str().unwrap().to_string(), c["state"].as_str().unwrap().to_string())).collect()
}

#[test]
fn a_model_that_breaks_is_watched_then_marked_as_drifted() {
    let t = Tmp::new("drift");
    let sat = d(2026, 12, 26);
    assert_eq!(models::check_all(&t.0, &at(sat)).unwrap(), None, "no log yet");
    let log = predlog::open(&t.0).unwrap();
    // nine in ten held for half a year, then half of them for the last half
    let days = weekdays(240, d(2026, 12, 25));
    gaps(&log, &days, "2026-12-10T17:28:55+00:00", |k| if k < 120 { k % 10 != 0 } else { k % 2 == 0 });
    let first = models::check_all(&t.0, &at(sat)).unwrap().unwrap();
    assert_eq!((first.models, first.drifted.len(), first.watch.clone()), (1, 0, vec!["Overnight gap on Nifty 50".to_string()]));
    // the same weekend again is not a second week
    assert_eq!(models::check_all(&t.0, &at(sat + Duration::days(1))).unwrap().unwrap().drifted.len(), 0);
    let next = models::check_all(&t.0, &at(sat + Duration::days(7))).unwrap().unwrap();
    assert_eq!(next.drifted, ["Overnight gap on Nifty 50"]);
    assert_eq!(states(&t.0), [("held".to_string(), "drifted".to_string())]);
    assert!(models::done_text(&next).ends_with("drifted: Overnight gap on Nifty 50"));

    // the card says so, and every past check is there
    let part = models::local(&t.0);
    let list = models::list(&[part.clone()]);
    let gap = list["models"].as_array().unwrap().iter().find(|m| m["key"] == "gap").unwrap().clone();
    assert_eq!((gap["state"].as_str(), gap["score"]["text"].as_str(), gap["score"]["basis"].as_str()), (Some("drifted"), Some("50%"), Some("live")));
    let one = models::one("gap", &[part], models::past_checks(&t.0, "gap")).unwrap();
    assert_eq!(one["checks"].as_array().unwrap().len(), 3);
    assert_eq!(one["indices"][0]["usual_is_older"], false);

    // a retrained model starts afresh: its own days only, no mark carried over
    gaps(&log, &weekdays(20, d(2027, 1, 8)), "2027-01-01T00:00:00+00:00", |_| false);
    models::check_all(&t.0, &at(d(2027, 1, 9))).unwrap();
    assert_eq!(states(&t.0), [("held".to_string(), "few".to_string())]);
    let list = models::list(&[models::local(&t.0)]);
    let gap = list["models"].as_array().unwrap().iter().find(|m| m["key"] == "gap").unwrap().clone();
    assert_eq!(gap["score"]["basis"], "past", "too few live days: the check on past data stands in");
}

#[test]
fn the_cards_hold_every_model_before_anything_is_logged() {
    let list = models::list(&[json!({"checks": [], "says": []})]);
    let all = list["models"].as_array().unwrap();
    let get = |k: &str| all.iter().find(|m| m["key"] == k).unwrap();
    assert_eq!(all.len(), models::entries().len());
    assert_eq!((get("volatility")["state"].as_str(), get("volatility")["score"]["basis"].as_str()), (Some("steady"), Some("past")));
    assert_eq!((get("premium")["state"].as_str(), get("premium")["used"].as_bool()), (Some("off"), Some(false)));
    assert!(get("premium")["why"].as_str().unwrap().len() > 10);
    assert_eq!(get("chart")["review"], "failed");
    assert_eq!((get("option_estimator")["state"].as_str(), get("option_estimator")["score"].is_null()), (Some("none"), true));
    assert_eq!(get("opening")["state"], "few");
    // the ranker leads on Nifty only
    let on: Vec<&str> = get("ranker")["indices"].as_array().unwrap().iter().filter(|i| i["used"] == true).map(|i| i["label"].as_str().unwrap()).collect();
    assert_eq!(on, ["Nifty 50"]);
    let vol = models::one("volatility", &[], vec![]).unwrap();
    let n = &vol["indices"][0];
    assert_eq!(n["trained_on"], "4,648 trading days, 3 Mar 2008 to 10 Dec 2026");
    assert!(n["benchmarks"][0]["path"].as_array().unwrap().len() > 10);
    assert!(models::one("nothing", &[], vec![]).is_none());
}

#[test]
fn both_servers_checks_make_one_card() {
    let check = |ix: &str, state: &str| {
        json!({"day": "2026-12-26", "at": "2026-12-26T07:30:00+05:30", "model": "gap", "instrument": ix, "bench": "held", "version": "2026-12-10T17:28:55",
               "value": 0.6, "n": 120, "results": 120, "live": 30, "from_day": "2026-06-20", "to_day": "2026-12-24", "middle": 0.88, "line": 0.77, "floor": 0.7,
               "under_floor": 1, "state": state})
    };
    let (a, b) = (json!({"checks": [check("NIFTY", "steady")], "says": []}), json!({"checks": [check("SENSEX", "drifted")], "says": []}));
    let list = models::list(&[a, b]);
    let gap = list["models"].as_array().unwrap().iter().find(|m| m["key"] == "gap").unwrap();
    assert_eq!(gap["state"], "drifted");
    let of = |ix: &str| gap["indices"].as_array().unwrap().iter().find(|i| i["instrument"] == ix).unwrap()["state"].clone();
    assert_eq!((of("NIFTY"), of("SENSEX"), of("BANKNIFTY")), (json!("steady"), json!("drifted"), json!("steady")));
    assert_eq!(list["checked_at"], "2026-12-26T07:30:00+05:30");
}

#[test]
fn what_the_models_say_is_plain_and_a_fall_is_told_only_on_its_day() {
    let t = Tmp::new("says");
    let log = predlog::open(&t.0).unwrap();
    let put = |day: &str, model: &str, target: &str, is: Is, value: f64, more: &dyn Fn(&mut Prediction)| {
        let mut p = Prediction::new(day, model, "NIFTY", target, is, value);
        more(&mut p);
        predlog::log(&log, &p).unwrap();
    };
    put("2026-12-21", "volatility", "vol_to_expiry", Is::Number, 14.8, &|p| p.sessions = Some(4));
    put("2026-12-21", "regime", "regime", Is::Class, 0.97, &|p| (p.label, p.confidence) = (Some("calm".into()), 0.97));
    put("2026-12-21", "gap", "gap_pct", Is::Number, 0.03, &|p| (p.lo, p.hi) = (-0.57, 0.54));
    put("2026-12-21", "gap", "gap_half_chance", Is::Chance, 0.17, &|_| {});
    put("2026-12-18", "fall", "fall_vol", Is::Number, 1.3, &|_| {});
    let texts = |v: Value| -> Vec<(String, String)> {
        v["says"].as_array().unwrap().iter().map(|x| (x["name"].as_str().unwrap().into(), x["text"].as_str().unwrap().into())).collect()
    };
    assert_eq!(
        texts(models::says(&[models::local(&t.0)])),
        [
            ("Volatility forecast".to_string(), "A usual move by the expiry is 1.9% either way (4 trading days).".to_string()),
            ("Market regime".to_string(), "Calm, 97% sure.".to_string()),
            ("Overnight gap".to_string(), "The next open should land between -0.6% and +0.5%, nine times in ten. A gap over 0.5% has a 17% chance.".to_string()),
        ]
    );
    put("2026-12-21", "fall", "fall_vol", Is::Number, 1.3, &|_| {});
    assert!(texts(models::says(&[models::local(&t.0)])).iter().any(|x| x.1 == "After falls like this one, usually a rougher day than before the fall."));
}

#[test]
fn a_benchmark_reads_only_its_own_rows() {
    // a trade several books took counts once, and the ranking needs winners and losers
    let row = |id: i64, v: f64, a: f64| Row { id, day: format!("2026-12-{:02}", 1 + id % 20), value: v, actual: a, baseline: f64::NAN, target: "signal_r".into(), ..Default::default() };
    let rows: Vec<Row> = (0..40).map(|i| row(i, i as f64, if i >= 20 { 1.0 } else { -1.0 })).collect();
    let b = Bench { metric: Metric::Ranking, group: String::new(), window: 60, results: false, least: 1, own: false };
    assert_eq!(bench::measure(&bench::usable(rows.clone()), &b), Some(1.0));
    assert_eq!(bench::measure(&rows[..20], &b), None);
    assert!(jobs::JOBS.contains(&"benchmarks"));
}
