//! Recomputes rust/golden/data/store.json (written by python/golden/gen_store.py from the Python desk) and compares,
//! and checks that databases cross both ways: Rust reads the one Python wrote (store_py.db) and Python reads one
//! written here.
mod common;

use chrono::{Duration, NaiveDate, NaiveDateTime, NaiveTime};
use common::{cfg, d, TempDir};
use dcore::clock::{combine, date_iso, dt_iso, localize_naive, parse_dt, session_bounds, Dt, Holidays};
use dcore::model::{ChainFrame, Event, Kind};
use dcore::pyjson::json_diff;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use store::history_days as hist;
use store::news::{self, NewsRules, NewsSL, NewsSim, PositionView, Shock};
use store::telemetry::{
    import_nse_chain, import_nse_daily_bars, import_nse_vix, validate_frame, Collector, Feed, FeedError, GapReport,
    TelemetryStore, CAPTURE_KINDS,
};
use store::util::zip_single;
use store::{chart_data, minute_store, option_fetch, trained_seed, watchdog};

const RTOL: f64 = 1e-9;
const ATOL: f64 = 1e-9;

fn repo() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."))
}

fn data_dir() -> PathBuf {
    repo().join("rust/golden/data")
}

static GOLDEN: Lazy<Value> = Lazy::new(|| {
    let text = std::fs::read_to_string(data_dir().join("store.json")).expect("run python/golden/gen_store.py first");
    serde_json::from_str(&text).unwrap()
});

/// Compare, and report the largest relative difference among numbers that differ at all.
fn same(mine: &Value, python: &Value, what: &str) {
    let mut diffs = vec![];
    json_diff(mine, python, RTOL, ATOL, what, &mut diffs, 20);
    assert!(diffs.is_empty(), "{what}:\n{}", diffs.join("\n"));
    let mut worst = (0.0f64, String::new());
    largest(mine, python, what, &mut worst);
    if worst.0 > 0.0 {
        eprintln!("largest difference {what}: {:.3e} at {}", worst.0, worst.1);
    }
}

fn largest(a: &Value, b: &Value, path: &str, worst: &mut (f64, String)) {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
            if x != y {
                let rel = (x - y).abs() / x.abs().max(y.abs());
                if rel > worst.0 {
                    *worst = (rel, path.to_string());
                }
            }
        }
        (Value::Object(x), Value::Object(y)) => {
            for (k, v) in x {
                if let Some(w) = y.get(k) {
                    largest(v, w, &format!("{path}.{k}"), worst);
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            for (i, (v, w)) in x.iter().zip(y).enumerate() {
                largest(v, w, &format!("{path}[{i}]"), worst);
            }
        }
        _ => {}
    }
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_else(|| panic!("not text: {v}"))
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or(f64::NAN)
}

fn i(v: &Value) -> i64 {
    v.as_i64().unwrap_or_else(|| panic!("not an integer: {v}"))
}

fn day(v: &Value) -> NaiveDate {
    dcore::clock::parse_date(s(v)).unwrap()
}

fn dt(v: &Value) -> Dt {
    parse_dt(s(v), &cfg()).unwrap()
}

fn tm(v: &Value) -> Option<NaiveTime> {
    v.as_str().map(|t| NaiveTime::parse_from_str(t, "%H:%M:%S").unwrap())
}

fn at(day: NaiveDate, h: u32, m: u32, sec: u32) -> Dt {
    common::at_day(day, h, m, sec)
}

fn the_day() -> NaiveDate {
    d(2026, 11, 30)
}

fn prev() -> NaiveDate {
    d(2026, 11, 27)
}

fn frame(rec: &Value) -> ChainFrame {
    ChainFrame::from_record(rec, &cfg()).unwrap()
}

fn kinds_of(v: &Value) -> Vec<&str> {
    v.as_array().map(|a| a.iter().map(s).collect()).unwrap_or_else(|| CAPTURE_KINDS.to_vec())
}

fn gap_json(r: &GapReport) -> Value {
    let mut out = r.to_json();
    out["text"] = json!(r.text());
    out
}

fn event_json(e: &Event) -> Value {
    json!([date_iso(e.day), e.category, e.title, e.importance, e.at.map(|t| t.format("%H:%M:%S").to_string()), e.source])
}

fn list<T>(items: &[T], to: impl Fn(&T) -> Value) -> Value {
    Value::Array(items.iter().map(to).collect())
}

fn python() -> Option<()> {
    let ok = std::process::Command::new("python3").arg("--version").output().map(|o| o.status.success());
    if ok.unwrap_or(false) {
        Some(())
    } else {
        eprintln!("python3 is missing: skipped");
        None
    }
}

// ---- telemetry: writes, reads, and the database both ways ------------------------------------------------

/// The writes gen_store.py's build_store makes, from its recorded inputs; returns the outputs it records.
fn build_store(store: &TelemetryStore, g: &Value) -> Value {
    let c = cfg();
    let (dd, pp) = (the_day(), prev());
    let mut ids = vec![];
    let mut validate = vec![];
    let mut previous: Option<ChainFrame> = None;
    for (n, save) in g["saves"].as_array().unwrap().iter().enumerate() {
        let fr = frame(&save["record"]);
        let kind = s(&save["kind"]);
        // the generator validates the session frames against the one before; the last two are not validated
        if n < g["validate"].as_array().unwrap().len() {
            validate.push(json!(validate_frame(&fr, &c, previous.as_ref())));
            previous = Some(fr.clone());
        }
        ids.push(store.save_frame(&fr, kind).unwrap());
    }
    for t in g["ticks"].as_array().unwrap() {
        store.save_tick(&dt(&t[0]), f(&t[1]), f(&t[2]), f(&t[3]), s(&t[4])).unwrap();
    }
    for e in g["events"].as_array().unwrap() {
        let ev = Event::new(day(&e[0]), s(&e[1]), s(&e[2]), i(&e[3]), e[4].as_str().map(|t| {
            NaiveTime::parse_from_str(t, "%H:%M").unwrap()
        }), s(&e[5]))
        .unwrap();
        store.add_event(&ev).unwrap();
    }
    for b in g["bars"].as_array().unwrap() {
        store.save_daily_bar(day(&b[0]), f(&b[1]), f(&b[2]), f(&b[3]), f(&b[4]), f(&b[5]), s(&b[6])).unwrap();
    }
    let set_vix = json!([store.set_vix_close(pp - Duration::days(1), 12.75).unwrap(),
                         store.set_vix_close(dd + Duration::days(9), 11.0).unwrap()]);
    let o = &g["official"];
    let official = store::telemetry::OfficialBar {
        open: f(&o["open"]),
        high: f(&o["high"]),
        low: f(&o["low"]),
        close: f(&o["close"]),
        vix_close: o["vix_close"].as_f64(),
    };
    let official_saved = json!([store.save_official_bar(dd + Duration::days(1), &official, "broker").unwrap(),
                                store.save_official_bar(pp, &official, "broker").unwrap()]);
    let built = store.build_daily_bar(dd, "own", None).unwrap().map(|b| b.to_json());
    let built_full = store.build_daily_bar(dd, "own", Some(30.0)).unwrap().map(|b| b.to_json());
    for cue in g["cues"].as_array().unwrap() {
        let ts = cue[4].as_str().map(|_| dt(&cue[4]));
        store.save_global_cue(day(&cue[0]), s(&cue[1]), f(&cue[2]), s(&cue[3]), ts.as_ref()).unwrap();
    }
    let t0 = at(dd, 10, 30, 0);
    let comps = json!([{"kind": "U", "strike": 24000, "side": "inverse"}, {"kind": "L", "strike": 24000, "side": "inverse"}]);
    store.open_sim_trade("r1", "short_straddle", &comps, 14000.0, -7000.0, 7000.0, &json!({"spot": 24010}), Some(&t0)).unwrap();
    store.change_sim_trade("r1", "sl", -7000.0, -5000.0, "tighten", &json!({"spot": 24060}), Some(&(t0 + Duration::minutes(30)))).unwrap();
    store.change_sim_trade("r1", "target", 7000.0, 8000.0, "trail", &json!({"spot": 24000}), Some(&(t0 + Duration::minutes(40)))).unwrap();
    store.close_sim_trade("r1", "target", 6000.0, 8000.0, &json!({"spot": 23990}), Some(&(t0 + Duration::hours(1)))).unwrap();
    store.open_sim_trade("r2", "iron_condor", &json!([comps[0]]), 3000.5, -1500.0, 1500.0, &json!({"spot": 24000.5}), Some(&t0)).unwrap();
    store.log_sim_action(Some("r1"), "place", &json!({"strategy": "short_straddle", "lots": 2}), Some(&t0)).unwrap();
    store.log_sim_action(None, "mode", &json!({"mode": "manual"}), Some(&(t0 + Duration::seconds(1)))).unwrap();
    store.log_sim_action(Some("r2"), "sl", &json!({"old": -1500.0, "new": -1200.0}), Some(&(t0 + Duration::seconds(2)))).unwrap();
    store.log_collector("info", "started", Some(&at(dd, 9, 0, 0))).unwrap();
    store.log_collector("error", "feed down: timeout", Some(&at(dd, 9, 16, 0))).unwrap();
    store.log_collector("warning", "slow feed", Some(&at(dd, 9, 17, 0))).unwrap();
    for (ts, text) in [
        (at(dd, 9, 40, 0), "Shares plunge as oil shock hits"),
        (at(dd, 10, 5, 0), "Traders await data"),
        (at(dd, 10, 5, 0), "Traders await data"),
        (at(dd, 11, 0, 0), "Stocks surge after policy rate cut"),
    ] {
        news::save_news(store, &news::make_item(&ts, text, "wire", None, None, None, &c).unwrap()).unwrap();
    }
    hist::register_day(store, dd, "recorded", &at(dd, 9, 15, 0), None, false).unwrap();
    let avail: Map<String, Value> =
        serde_json::from_value(json!({"interval": 5, "eod_chain": true, "expiry": "2026-12-03"})).unwrap();
    hist::register_day(store, pp, "fetched", &at(dd, 8, 0, 0), Some(&avail), true).unwrap();
    hist::set_keep(store, pp, true).unwrap();
    json!({"ids": ids, "validate": validate, "set_vix_close": set_vix, "official_saved": official_saved,
           "build_daily_bar": built, "build_daily_bar_full": built_full})
}

/// gen_store.py's `reads`: what a program reads back, from either side's database.
fn reads(store: &TelemetryStore, g: &Value) -> Value {
    let c = cfg();
    let (dd, pp) = (the_day(), prev());
    let mut out = Map::new();
    let mut replays = vec![];
    for r in g["replays"].as_array().unwrap() {
        let when = dt(&r["at"]);
        let kinds = kinds_of(&r["kinds"]);
        let hit = store.replay_chain(&when, r["max"].as_f64(), &kinds).unwrap();
        let result = hit.map(|h| {
            json!({"capture_id": h.capture_id, "kind": h.kind, "staleness_seconds": h.staleness_seconds,
                   "flags": h.flags, "frame": h.frame.to_record()})
        });
        replays.push(json!({"at": r["at"], "max": r["max"], "kinds": r["kinds"], "result": result}));
    }
    out.insert("replays".into(), json!(replays));
    out.insert("load_frame".into(), json!([1, 2, 40].iter().map(|id| store.load_frame(*id).unwrap().to_record()).collect::<Vec<_>>()));
    let caps = store.captures_between(&at(pp, 0, 0, 0), &at(dd, 23, 0, 0), &CAPTURE_KINDS).unwrap();
    out.insert("captures".into(), list(&caps, |c| c.to_json()));
    let caps = store.captures_between(&at(dd, 0, 0, 0), &at(dd, 23, 0, 0), &["eod", "post_open"]).unwrap();
    out.insert("captures_eod".into(), list(&caps, |c| c.to_json()));
    out.insert("capture_days".into(), json!(store.capture_days().unwrap().iter().map(|x| date_iso(*x)).collect::<Vec<_>>()));
    out.insert("latest".into(), json!(dt_iso(&store.latest_capture_time().unwrap().unwrap())));
    out.insert("has".into(), json!([store.has_capture_kind(dd, "post_open").unwrap(), store.has_capture_kind(dd, "import").unwrap(),
                                    store.has_eod(dd).unwrap(), store.has_eod(pp).unwrap()]));
    out.insert("gap_report".into(), gap_json(&store.gap_report(dd).unwrap()));
    out.insert("gap_report_prev".into(), gap_json(&store.gap_report(pp).unwrap()));
    out.insert("coverage".into(), list(&store.coverage(pp, dd + Duration::days(1)).unwrap(), gap_json));
    out.insert("clean_streak".into(), json!([store.clean_streak(dd, 1).unwrap(), store.clean_streak(dd, 3).unwrap()]));
    out.insert("ticks".into(), list(&store.ticks_between(&at(dd, 9, 0, 0), &at(dd, 12, 0, 0)).unwrap(), |t| t.to_json()));
    out.insert("events".into(), list(&store.events_between(dd, dd + Duration::days(10), None).unwrap(), event_json));
    out.insert("events_rbi".into(), json!(store.events_between(dd, dd + Duration::days(10), Some(&["rbi"])).unwrap().len()));
    out.insert("holidays".into(), json!(store.holidays().unwrap().iter().map(|x| date_iso(*x)).collect::<Vec<_>>()));
    out.insert("daily_bars".into(), list(&store.daily_bars(None, None).unwrap(), |b| b.to_json()));
    out.insert("daily_bars_range".into(), list(&store.daily_bars(Some(pp), Some(pp)).unwrap(), |b| b.to_json()));
    let mut cues = Map::new();
    for x in [pp, dd] {
        cues.insert(date_iso(x), json!(store.global_cues(x).unwrap()));
    }
    out.insert("global_cues".into(), Value::Object(cues));
    out.insert("session_gap".into(), store.session_gap(dd).unwrap().map(|x| x.to_json()).unwrap_or(Value::Null));
    out.insert("session_gap_none".into(), store.session_gap(dd + Duration::days(30)).unwrap().map(|x| x.to_json()).unwrap_or(Value::Null));
    out.insert("journal".into(), json!({"r1": store.sim_trade_journal("r1").unwrap(), "r2": store.sim_trade_journal("r2").unwrap()}));
    out.insert("has_sim_trade".into(), json!([store.has_sim_trade("r1").unwrap(), store.has_sim_trade("zz").unwrap()]));
    out.insert("sim_actions".into(), json!(store.sim_actions(None).unwrap()));
    out.insert("sim_actions_r2".into(), json!(store.sim_actions(Some("r2")).unwrap()));
    out.insert("collector_messages".into(), list(&store.collector_messages(None).unwrap(), |m| m.to_json()));
    out.insert("collector_errors".into(), list(&store.collector_messages(Some("error")).unwrap(), |m| m.to_json()));
    let items = news::news_between(store, &at(dd, 9, 0, 0), &at(dd, 12, 0, 0)).unwrap();
    out.insert("news".into(), list(&items, |x| x.to_dict()));
    out.insert("day_list".into(), json!(hist::day_list(store, &at(dd, 19, 0, 0), &c).unwrap()));
    Value::Object(out)
}

fn compare_reads(mine: &Value, python: &Value, what: &str) {
    for (k, v) in python.as_object().unwrap() {
        same(&mine[k], v, &format!("{what}.{k}"));
    }
}

#[test]
fn telemetry_writes_and_reads() {
    let g = &GOLDEN["telemetry"];
    let tmp = TempDir::new("golden-telemetry");
    let store = TelemetryStore::open(Some(&tmp.db("rust.db")), &cfg()).unwrap();
    let got = build_store(&store, g);
    for k in ["ids", "validate", "set_vix_close", "official_saved", "build_daily_bar", "build_daily_bar_full"] {
        same(&got[k], &g[k], &format!("telemetry.{k}"));
    }
    compare_reads(&reads(&store, &g["reads"]), &g["reads"], "telemetry.reads");
}

#[test]
fn python_database_read_by_rust() {
    let g = &GOLDEN["telemetry"]["reads"];
    let tmp = TempDir::new("golden-pydb");
    let path = tmp.join("store_py.db");
    std::fs::copy(data_dir().join("store_py.db"), &path).unwrap();
    let store = TelemetryStore::open(Some(path.to_str().unwrap()), &cfg()).unwrap();
    compare_reads(&reads(&store, g), g, "python_db");
    // the Rust side keeps writing to it: one more snapshot reads back the same
    let rec = &GOLDEN["telemetry"]["saves"][0]["record"];
    let mut fr = frame(rec);
    fr.ts = at(d(2026, 12, 1), 9, 20, 0);
    let id = store.save_frame(&fr, "intraday").unwrap();
    let sorted = |mut rec: Value| {
        rec["rows"].as_array_mut().unwrap().sort_by_key(|r| (r["expiry"].to_string(), (f(&r["strike"]) * 1000.0) as i64, r["kind"].to_string()));
        rec
    };
    same(&sorted(store.load_frame(id).unwrap().to_record()), &sorted(fr.to_record()), "python_db.appended");
}

#[test]
fn rust_database_read_by_python() {
    if python().is_none() {
        return;
    }
    let g = &GOLDEN["telemetry"];
    let tmp = TempDir::new("golden-rustdb");
    let path = tmp.db("rust.db");
    {
        let store = TelemetryStore::open(Some(&path), &cfg()).unwrap();
        build_store(&store, g);
        store.close();
    }
    let out = std::process::Command::new("python3")
        .args(["-I", "python/golden/gen_store.py", "--read", &path])
        .current_dir(repo())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let python_reads: Value = serde_json::from_slice(&out.stdout).unwrap();
    compare_reads(&python_reads, &g["reads"], "rust_db_by_python");
}

// ---- the collector over a whole day ---------------------------------------------------------------------

struct ReplayFeed {
    frames: VecDeque<ChainFrame>,
    cues: VecDeque<Vec<(String, f64)>>,
}

impl Feed for ReplayFeed {
    fn name(&self) -> String {
        "synthetic".into()
    }
    fn fetch_frame(&mut self, _now: &Dt) -> Result<ChainFrame, FeedError> {
        self.frames.pop_front().ok_or_else(|| FeedError::Other("no more recorded frames".into()))
    }
    fn fetch_global_cues(&mut self, _now: &Dt) -> Option<Vec<(String, f64)>> {
        self.cues.pop_front()
    }
}

#[test]
fn collector_day() {
    let g = &GOLDEN["collector"];
    let tmp = TempDir::new("golden-collector");
    let store = Arc::new(TelemetryStore::open(Some(&tmp.db("collector.db")), &cfg()).unwrap());
    let feed = ReplayFeed {
        frames: g["frames"].as_array().unwrap().iter().map(frame).collect(),
        cues: g["cues"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c.as_object().unwrap().iter().map(|(k, v)| (k.clone(), f(v))).collect())
            .collect(),
    };
    let mut collector = Collector::new(feed, store.clone(), Some(&cfg()), None, Some(Box::new(|_| {}))).unwrap();
    let mut steps = vec![];
    for st in g["steps"].as_array().unwrap() {
        let when = dt(&st[0]);
        steps.push(json!([st[0], collector.step(Some(&when)).unwrap()]));
    }
    same(&json!(steps), &g["steps"], "collector.steps");
    assert!(collector.feed.frames.is_empty() && collector.feed.cues.is_empty(), "the collector asked less often");
    let dd = the_day();
    same(&list(&store.captures_between(&at(dd, 0, 0, 0), &at(dd, 23, 59, 0), &CAPTURE_KINDS).unwrap(), |c| c.to_json()),
         &g["captures"], "collector.captures");
    same(&list(&store.daily_bars(None, None).unwrap(), |b| b.to_json()), &g["daily_bars"], "collector.daily_bars");
    same(&json!(store.global_cues(dd).unwrap()), &g["global_cues"], "collector.global_cues");
    same(&gap_json(&store.gap_report(dd).unwrap()), &g["gap_report"], "collector.gap_report");
    same(&list(&store.collector_messages(None).unwrap(), |m| m.to_json()), &g["messages"], "collector.messages");
}

// ---- the NSE importers ------------------------------------------------------------------------------------

#[test]
fn nse_imports() {
    let g = &GOLDEN["imports"];
    let tmp = TempDir::new("golden-imports");
    let store = TelemetryStore::open(Some(&tmp.db("imports.db")), &cfg()).unwrap();
    for (name, text) in g["files"].as_object().unwrap() {
        std::fs::write(tmp.join(&format!("{name}.csv")), s(text)).unwrap();
    }
    let bars = import_nse_daily_bars(&store, &tmp.join("bars.csv"), None, "nse").unwrap();
    let vix = import_nse_vix(&store, &tmp.join("vix.csv"), None).unwrap();
    let chain = import_nse_chain(
        &store,
        &tmp.join("chain.csv"),
        Some(&[("spot", Some("Spot")), ("ltp", Some("Last")), ("iv", Some("iv"))]),
        Some(&[("CE", "U"), ("PE", "L")]),
        "nse",
    )
    .unwrap();
    same(&json!(bars), &g["bars_count"], "imports.bars_count");
    same(&json!([vix.0, vix.1]), &g["vix_counts"], "imports.vix_counts");
    same(&json!(chain), &g["chain_frames"], "imports.chain_frames");
    same(&list(&store.daily_bars(None, None).unwrap(), |b| b.to_json()), &g["daily_bars"], "imports.daily_bars");
    let caps = store.captures_between(&at(d(2026, 1, 1), 0, 0, 0), &at(d(2026, 1, 10), 0, 0, 0), &CAPTURE_KINDS).unwrap();
    same(&list(&caps, |c| c.to_json()), &g["captures"], "imports.captures");
    same(&list(&caps, |c| store.load_frame(c.capture_id).unwrap().to_record()), &g["frames"], "imports.frames");
}

// ---- headlines and the news rules ---------------------------------------------------------------------

struct NoSim;

impl NewsSim for NoSim {
    type Priced = ();
    fn position(&self, _: &str) -> Option<PositionView> {
        None
    }
    fn open_positions(&self) -> Vec<PositionView> {
        vec![]
    }
    fn set_sl(&mut self, _: &str, _: f64, _: &str, _: &Dt, _: Option<&str>) {}
    fn exit(&mut self, _: &str, _: &str, _: &(), _: &Dt) {}
    fn note(&mut self, _: &str, _: Option<&str>, _: &Dt, _: Map<String, Value>) {}
}

#[test]
fn news_rules() {
    let g = &GOLDEN["news"];
    let c = cfg();
    for sc in g["scores"].as_array().unwrap() {
        same(&news::score_headline(s(&sc[0]), None).to_json(), &sc[1], &format!("news.score {}", sc[0]));
    }
    let now = at(the_day(), 10, 30, 0);
    let mut items = vec![];
    for it in g["items"].as_array().unwrap() {
        let ts = dt(&it["ts"]);
        items.push(news::make_item(&ts, s(&it["headline"]), "wire", None, None, None, &c).unwrap());
    }
    same(&list(&items, |x| x.to_dict()), &g["items"], "news.items");
    let feats: Vec<Value> = [0, 90, 360].iter().map(|m| news::news_features(&items, &(now + Duration::minutes(*m)), None)).collect();
    same(&json!(feats), &g["features"], "news.features");
    let rules = NewsRules { min_importance: 2, min_sentiment: 0.1, window_hours: 10.0, ..NewsRules::default() };
    same(&news::news_features(&items, &now, Some(&rules)), &g["features_rules"], "news.features_rules");
    let events: Vec<Event> = g["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| Event::new(day(&e[0]), s(&e[1]), s(&e[2]), i(&e[3]), tm(&e[4]), "manual").unwrap())
        .collect();
    let none = Holidays::new();
    let cal: Vec<Value> =
        [0, 14, 30, 80].iter().map(|h| news::calendar_features(&events, &(now + Duration::hours(*h)), &c, &none, 24.0, 3)).collect();
    same(&json!(cal), &g["calendar"], "news.calendar");
    let hols: Holidays = [d(2026, 12, 3)].into_iter().collect();
    same(&news::calendar_features(&events, &now, &c, &hols, 72.0, 1), &g["calendar_wide"], "news.calendar_wide");

    let tmp = TempDir::new("golden-news");
    for (name, key) in [("news.csv", "load_csv"), ("news.jsonl", "load_jsonl")] {
        std::fs::write(tmp.join(name), s(&g[key]["text"])).unwrap();
        let got = news::load_news(&tmp.join(name), None, &c).unwrap();
        same(&list(&got, |x| x.to_dict()), &g[key]["items"], &format!("news.{key}"));
    }

    let mut sl = NewsSL::new(items.clone(), None, &c);
    let alerts: Vec<Value> =
        [-400, -50, 0, 30, 200].iter().map(|m| json!(sl.on_capture::<NoSim>(None, &(), &(now + Duration::minutes(*m))))).collect();
    same(&json!(alerts), &g["sl_alerts"], "news.sl_alerts");
    same(&json!({"paused_until": sl.paused_until.map(|t| dt_iso(&t)), "alert_today": sl.alert_today(&now)}), &g["sl_state"],
         "news.sl_state");

    for syn in g["synthetic"].as_array().unwrap() {
        let days: Vec<NaiveDate> = syn["days"].as_array().unwrap().iter().map(day).collect();
        let history: Vec<Dt> =
            days.iter().flat_map(|x| (0..6).map(move |h| at(*x, 9 + h, 15, 0))).collect();
        let shocks: Vec<(usize, Shock)> = syn["shocks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|sh| (i(&sh[0]) as usize, Shock { size: f(&sh[1]), category: s(&sh[2]).into(), at: tm(&sh[3]) }))
            .collect();
        let seed = i(&syn["seed"]);
        let got = news::synthetic_news(&history, &shocks, &c, seed, (0.0, 40.0), 1.5, 0.03, 0.15).unwrap();
        same(&list(&got, |x| x.to_dict()), &syn["items"], &format!("news.synthetic[{seed}]"));
        let times: Map<String, Value> =
            news::shock_times(&history, &shocks, &c).iter().map(|(k, v)| (date_iso(*k), json!(dt_iso(v)))).collect();
        same(&Value::Object(times), &syn["shock_times"], &format!("news.shock_times[{seed}]"));
    }
}

// ---- history days ---------------------------------------------------------------------------------------

/// NSE files from the recorded texts (gen_store.py's RecordingNse), with every URL asked recorded.
struct Nse {
    texts: Vec<(NaiveDate, String)>,
    index: String,
    calls: Mutex<Vec<String>>,
}

impl Nse {
    fn new(g: &Value) -> Nse {
        Nse {
            texts: g["udiff"].as_object().unwrap().iter().map(|(k, v)| (dcore::clock::parse_date(k).unwrap(), s(v).to_string())).collect(),
            index: s(&g["index"]).to_string(),
            calls: Mutex::new(vec![]),
        }
    }

    fn get(&self, url: &str) -> Result<Option<Vec<u8>>, String> {
        self.calls.lock().push(url.to_string());
        let text = if url.contains("ind_close_all") {
            Some(self.index.clone())
        } else {
            self.texts.iter().filter(|(x, _)| url.contains(&x.format("%Y%m%d").to_string())).map(|(_, t)| t.clone()).last()
        };
        Ok(text.map(|t| if url.contains("zip") { zip_single("file.csv", t.as_bytes()) } else { t.into_bytes() }))
    }
}

/// INDstocks answers replayed from the recorded calls, in any order; unmatched requests are failures.
struct Broker {
    calls: Vec<(String, BTreeMap<String, String>, Value)>,
    asked: Mutex<Vec<String>>,
    missed: Mutex<Vec<String>>,
}

impl hist::BrokerGet for Broker {
    fn get_json(&self, path: &str, params: &[(&str, String)], _timeout: f64) -> Result<Value, String> {
        let want: BTreeMap<String, String> = params.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        self.asked.lock().push(path.to_string());
        match self.calls.iter().find(|(p, q, _)| p == path && *q == want) {
            Some((_, _, r)) => Ok(r.clone()),
            None => {
                self.missed.lock().push(format!("{path} {want:?}"));
                Err("not recorded".into())
            }
        }
    }
}

fn fetched_json(got: &hist::FetchedDay) -> Value {
    json!({"frames": got.frames.iter().map(|(fr, k)| json!([fr.to_record(), k])).collect::<Vec<_>>(),
           "available": got.available, "notes": got.notes, "describe": hist::describe(&got.available),
           "index_bar": got.index_bar.as_ref().map(|b| b.to_json()), "summary": got.summary()})
}

fn rows_json(rows: &[hist::EodRow]) -> Value {
    list(rows, |r| {
        let j = r.to_json();
        json!([j["expiry"], j["strike"], j["kind"], j["open"], j["high"], j["low"], j["close"], j["volume"], j["oi"], j["underlying"]])
    })
}

#[test]
fn history_days_fetch_and_rotate() {
    let g = &GOLDEN["history"];
    let c = cfg();
    let nse = Nse::new(g);
    let get = |u: &str| nse.get(u);
    let udiff = zip_single("file.csv", s(&g["udiff"]["2026-12-09"]).as_bytes());
    same(&rows_json(&hist::parse_bhavcopy(&udiff, "NIFTY").unwrap()), &g["parse_udiff"], "history.parse_udiff");
    same(&rows_json(&hist::parse_bhavcopy(s(&g["old"]).as_bytes(), "NIFTY").unwrap()), &g["parse_old"], "history.parse_old");
    same(&hist::nse_index_close(d(2026, 12, 9), &get).unwrap().to_json(), &g["index_close"], "history.index_close");

    for case in g["cases"].as_array().unwrap() {
        let name = s(&case["name"]);
        let nse = Nse::new(g);
        let get = |u: &str| nse.get(u);
        let broker = case["broker_calls"].as_array().map(|calls| Broker {
            calls: calls
                .iter()
                .map(|c| {
                    let params = c["params"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), s(v).to_string())).collect();
                    (s(&c["path"]).to_string(), params, c["response"].clone())
                })
                .collect(),
            asked: Mutex::new(vec![]),
            missed: Mutex::new(vec![]),
        });
        let feed = broker.as_ref().map(|b| b as &dyn hist::BrokerGet);
        let got = hist::fetch_day(day(&case["day"]), feed, &c, &get, Some(day(&case["today"])), None, case["each"].as_i64()).unwrap();
        let mine = fetched_json(&got);
        for k in ["frames", "available", "notes", "describe", "index_bar", "summary"] {
            same(&mine[k], &case[k], &format!("history.{name}.{k}"));
        }
        let asked: BTreeSet<String> = nse.calls.lock().iter().cloned().collect();
        let recorded: BTreeSet<String> = case["nse_calls"].as_object().unwrap().keys().cloned().collect();
        assert_eq!(asked, recorded, "{name}: NSE URLs");
        if let Some(b) = &broker {
            assert!(b.missed.lock().is_empty(), "{name}: unrecorded requests {:?}", b.missed.lock());
            assert_eq!(b.asked.lock().len(), b.calls.len(), "{name}: broker requests");
        }
    }

    // saved days, the list, the keep and rotation
    let tmp = TempDir::new("golden-hist");
    let store = TelemetryStore::open(Some(&tmp.db("hist.db")), &c).unwrap();
    let t0 = localize_naive(d(2026, 12, 1).and_hms_opt(19, 0, 0).unwrap(), &c);
    let got = hist::fetch_day(d(2026, 12, 9), None, &c, &get, Some(d(2026, 12, 10)), None, None).unwrap();
    hist::save_fetched(&store, &got, &t0).unwrap();
    let mut lists = vec![json!(hist::day_list(&store, &t0, &c).unwrap())];
    for x in [d(2026, 11, 20), d(2026, 11, 27), d(2026, 10, 15)] {
        let got = hist::fetch_day(d(2026, 12, 8), None, &c, &get, Some(d(2026, 12, 10)), None, None).unwrap();
        let mut fr = got.frames.last().unwrap().0.clone();
        fr.ts = combine(x, NaiveTime::from_hms_opt(15, 35, 0).unwrap(), &c);
        fr.source = "indstocks".into();
        store.save_frame(&fr, "eod").unwrap();
    }
    hist::register_day(&store, d(2026, 11, 20), "recorded", &(t0 - Duration::days(11)), None, false).unwrap();
    hist::register_day(&store, d(2026, 10, 15), "fetched", &t0, None, false).unwrap();
    lists.push(json!(hist::day_list(&store, &t0, &c).unwrap()));
    let mut rot = vec![json!(hist::rotate(&store, &t0, &c).unwrap())];
    hist::set_keep(&store, d(2026, 11, 27), true).unwrap();
    let later = |dd: NaiveDate| localize_naive(dd.and_hms_opt(8, 0, 0).unwrap(), &c);
    rot.push(json!(hist::rotate(&store, &later(d(2026, 12, 2)), &c).unwrap()));
    rot.push(json!(hist::rotate(&store, &later(d(2026, 12, 18)), &c).unwrap()));
    lists.push(json!(hist::day_list(&store, &later(d(2026, 12, 18)), &c).unwrap()));
    let mine = json!({
        "lists": lists, "rotate": rot,
        "days": store.capture_days().unwrap().iter().map(|x| date_iso(*x)).collect::<Vec<_>>(),
        "daily_bars": list(&store.daily_bars(None, None).unwrap(), |b| b.to_json()),
        "recent": hist::recent_days(d(2026, 12, 1), &c, &Holidays::new()).iter().map(|x| date_iso(*x)).collect::<Vec<_>>(),
    });
    same(&mine, &g["store"], "history.store");
    let describes: Vec<Value> = [json!({}), json!({"interval": 5, "options_wanted": 0}),
        json!({"interval": null, "nifty_intraday": true, "options_wanted": 4, "options_intraday": 3,
               "start_oi_from": "2026-12-08", "expiry": "2026-12-15"})]
    .iter()
    .map(|a| json!(hist::describe(a.as_object().unwrap())))
    .collect();
    same(&json!(describes), &g["describe"], "history.describe");
}

// ---- minute bars ------------------------------------------------------------------------------------------

fn bars_from(t: &Value) -> minute_store::MinuteBars {
    let mut out = minute_store::MinuteBars::default();
    let col = |k: &str| t[k].as_array().unwrap().iter().map(f).collect::<Vec<f64>>();
    let (o, h, l, c, v) = (col("open"), col("high"), col("low"), col("close"), col("volume"));
    for (n, ts) in t["ts"].as_array().unwrap().iter().enumerate() {
        let ts = NaiveDateTime::parse_from_str(s(ts), "%Y-%m-%dT%H:%M:%S").unwrap();
        out.push(ts, o[n], h[n], l[n], c[n], v[n]);
    }
    out
}

fn bars_json(b: &minute_store::MinuteBars) -> Value {
    let col = |x: &[f64]| x.iter().map(|v| dcore::pyjson::fnum(*v)).collect::<Vec<_>>();
    json!({"ts": b.ts.iter().map(|t| t.format("%Y-%m-%dT%H:%M:%S").to_string()).collect::<Vec<_>>(),
           "open": col(&b.open), "high": col(&b.high), "low": col(&b.low), "close": col(&b.close), "volume": col(&b.volume)})
}

#[test]
fn minute_timeframes() {
    let g = &GOLDEN["minute"];
    let bars = bars_from(&g["bars"]);
    for (m, want) in g["resample"].as_object().unwrap() {
        same(&bars_json(&minute_store::resample(&bars, m.parse().unwrap())), want, &format!("minute.resample[{m}]"));
    }
    same(&bars_json(&minute_store::daily(&bars)), &g["daily"], "minute.daily");
    let mut vix = bars.clone();
    for col in [&mut vix.open, &mut vix.high, &mut vix.low, &mut vix.close] {
        for x in col.iter_mut() {
            *x /= 1500.0;
        }
    }
    let classes = json!([minute_store::classify_series(&bars), minute_store::classify_series(&vix),
                         minute_store::classify_series(&minute_store::resample(&bars, 5)),
                         minute_store::classify_series(&minute_store::resample(&bars, 60))]);
    same(&classes, &g["classify"], "minute.classify");
    let tmp = TempDir::new("golden-minute");
    let ms = minute_store::MinuteStore::new(tmp.path());
    ms.merge("nifty_1m", &bars).unwrap();
    let cov: Vec<Value> = ms
        .coverage("nifty_1m")
        .unwrap()
        .iter()
        .map(|c| json!([date_iso(c.day), c.bars, c.first.format("%H:%M:%S").to_string(), c.last.format("%H:%M:%S").to_string(), c.full]))
        .collect();
    same(&json!(cov), &g["coverage"], "minute.coverage");
    let iso = |x: BTreeSet<NaiveDate>| json!(x.iter().map(|d| date_iso(*d)).collect::<Vec<_>>());
    same(&iso(minute_store::full_days(&ms, "nifty_1m").unwrap()), &g["full_days"], "minute.full_days");
    same(&iso(minute_store::session_days(&ms, "nifty_1m").unwrap()), &g["session_days"], "minute.session_days");
}

// ---- chart data ---------------------------------------------------------------------------------------------

#[test]
fn chart_markers_levels_and_series() {
    let g = &GOLDEN["chart"];
    let c = cfg();
    let tmp = TempDir::new("golden-chart");
    let store = TelemetryStore::open(Some(&tmp.db("chart.db")), &c).unwrap();
    store.conn().execute_batch(s(&g["sql"])).unwrap();
    for t in g["ticks"].as_array().unwrap() {
        store.save_tick(&dt(&t[0]), f(&t[1]), f64::NAN, 13.0, "test").unwrap();
    }
    let none = || -> chart_data::FeedGetter { Box::new(|| None) };
    let bars = chart_data::ChartBars::nifty(store.shared_conn(), none(), &c, Holidays::new()).unwrap();
    let vix = chart_data::ChartBars::new(store.shared_conn(), none(), &c, Holidays::new(), "VIX", chart_data::VIX_CODE, 5).unwrap();
    let open_ts = session_bounds(the_day(), &c).0.timestamp();
    {
        let conn = store.conn();
        for k in 0..5i64 {
            conn.execute(
                "INSERT INTO chart_bars (symbol, ts, o, h, l, c) VALUES (?, ?, ?, ?, ?, ?)",
                rusqlite::params!["NIFTY", open_ts - 86400 * 3 + 60 * k, 100 + k, 101 + k, 99 + k, 100.5 + k as f64],
            )
            .unwrap();
        }
    }
    let now = at(the_day(), 11, 0, 0);
    let (series, sources) = bars.series(3, Some(&now)).unwrap();
    let iso = |x: Vec<NaiveDate>| json!(x.iter().map(|d| date_iso(*d)).collect::<Vec<_>>());
    let mine = json!({
        "markers": bars.markers(Some(0)), "markers_since": bars.markers(Some(1250)), "levels": bars.levels(),
        "series": list(&series, |b| b.to_json()), "sources": sources,
        "vix_series": list(&vix.series(2, Some(&now)).unwrap().0, |b| b.to_json()),
        "days": iso(bars.days(5, &now)), "days_early": iso(bars.days(5, &at(the_day(), 8, 0, 0))),
        "full_day": [bars.full_day, vix.full_day],
    });
    for k in ["markers", "markers_since", "levels", "series", "sources", "vix_series", "days", "days_early", "full_day"] {
        same(&mine[k], &g[k], &format!("chart.{k}"));
    }
    let path = tmp.join("bt.json");
    std::fs::write(&path, g["backtest_file"].to_string()).unwrap();
    let cases: [(Option<i64>, Option<&str>); 5] =
        [(Some(1000), Some("ema_cross_5m")), (Some(0), Some("orb_15m")), (None, Some("orb_15m")), (Some(0), None), (Some(0), Some("nope"))];
    let got: Vec<Value> = cases
        .iter()
        .map(|(since, rule)| {
            let (rules, built, trades) = chart_data::backtest_trades(*since, *rule, &path);
            json!([rules, built, trades])
        })
        .collect();
    same(&json!(got), &g["backtest"], "chart.backtest");
}

// ---- expired option minutes ---------------------------------------------------------------------------------

struct FakeHist {
    expiries: Vec<NaiveDate>,
}

impl hist::HistorySource for FakeHist {
    fn json(&self, _path: &str, params: &[(&str, String)]) -> Result<Value, String> {
        let p = |k: &str| dcore::clock::parse_date(&params.iter().find(|(n, _)| *n == k).unwrap().1).unwrap();
        let (lo, hi) = (p("expiry_from"), p("expiry_to"));
        Ok(json!({"data": self.expiries.iter().filter(|e| lo <= **e && **e <= hi).map(|e| date_iso(*e)).collect::<Vec<_>>()}))
    }

    fn contracts(&self, expiry: NaiveDate, _today: NaiveDate) -> Result<hist::Contracts, String> {
        let mut out = hist::Contracts::new();
        for k in [23000.0, 24000.0, 24500.0, 25000.0, 26500.0] {
            for kind in [Kind::Upper, Kind::Lower] {
                out.insert((store::telemetry::skey(k), kind), (k, format!("N{}{}{}", expiry.format("%m%d"), k as i64, kind.value())));
            }
        }
        Ok(out)
    }

    fn expired_candles(&self, symbols: &[String], _day: NaiveDate, _interval: i64) -> Result<hist::Candles, String> {
        let mut out = hist::Candles::new();
        for sym in symbols.iter().filter(|x| !x.ends_with("26500L")) {
            let n = 1 + sym.len() % 3;
            let candles = (0..n as i64)
                .map(|k| json!({"ts": 1700000000 + 60 * k, "o": 10 + k, "h": 11.5, "l": 9, "c": 10.25 + k as f64, "v": k * 5}))
                .collect();
            out.insert(sym.clone(), candles);
        }
        Ok(out)
    }
}

#[test]
fn option_minutes_fetch() {
    let g = &GOLDEN["option_fetch"];
    let fake = FakeHist { expiries: g["expiries"].as_array().unwrap().iter().map(day).collect() };
    let ranges: Vec<(NaiveDate, f64, f64)> = g["ranges"].as_array().unwrap().iter().map(|r| (day(&r[0]), f(&r[1]), f(&r[2]))).collect();
    let tmp = TempDir::new("golden-options");
    let folder = tmp.join("opt");
    let nap = |_: f64| {};
    let runs = vec![
        option_fetch::fetch_missing(&fake, &ranges, &folder, d(2025, 4, 18), Some(2), &nap).unwrap().to_json(),
        option_fetch::fetch_missing(&fake, &ranges, &folder, d(2025, 4, 18), None, &nap).unwrap().to_json(),
        option_fetch::fetch_missing(&fake, &ranges, &folder, d(2026, 2, 1), None, &nap).unwrap().to_json(),
    ];
    same(&json!(runs), &g["runs"], "option_fetch.runs");
    let mut files = Map::new();
    let mut names: Vec<PathBuf> = std::fs::read_dir(&folder).unwrap().map(|e| e.unwrap().path()).collect();
    names.sort();
    for p in names.iter().filter(|p| p.to_string_lossy().ends_with(".csv.gz")) {
        let mut text = String::new();
        flate2::read::GzDecoder::new(std::fs::File::open(p).unwrap()).read_to_string(&mut text).unwrap();
        files.insert(p.file_name().unwrap().to_string_lossy().into_owned(), json!(text));
    }
    same(&Value::Object(files), &g["files"], "option_fetch.files");
    same(&json!(std::fs::read_to_string(folder.join("index.json")).unwrap()), &g["index"], "option_fetch.index");
    let expired = option_fetch::expired_expiries(&fake, d(2025, 4, 10), &nap).unwrap();
    same(&json!(expired.iter().map(|x| date_iso(*x)).collect::<Vec<_>>()), &g["expired"], "option_fetch.expired");
    let have: BTreeMap<NaiveDate, i64> = [(d(2025, 4, 1), 1)].into_iter().collect();
    let complete: Vec<Value> = option_fetch::complete_days(&ranges, &fake.expiries, &have, option_fetch::EXPIRIES)
        .iter()
        .map(|(x, lo, hi, picks)| json!([date_iso(*x), lo, hi, picks.iter().map(|p| date_iso(*p)).collect::<Vec<_>>()]))
        .collect();
    same(&json!(complete), &g["complete"], "option_fetch.complete");
}

// ---- the watchdog over the Python database --------------------------------------------------------------

#[test]
fn watchdog_on_python_database() {
    let g = &GOLDEN["watchdog"];
    let c = cfg();
    let tmp = TempDir::new("golden-watchdog");
    let db = tmp.join("store_py.db");
    std::fs::copy(data_dir().join("store_py.db"), &db).unwrap();
    let health = |h: watchdog::Health, label: &Value| {
        json!({"at": label, "ok": h.ok, "in_session": h.in_session, "reason": h.reason,
               "last_capture": h.last_capture.map(|t| dt_iso(&t)), "silence_minutes": h.silence_minutes})
    };
    let mut got = vec![];
    for case in g.as_array().unwrap() {
        if case["at"] == "strict" {
            let rules = watchdog::WatchdogRules { max_silence_minutes: 3.0, grace_after_open_minutes: 1.0, ..Default::default() };
            got.push(health(watchdog::check(&db, Some(&at(the_day(), 10, 25, 0)), &c, &rules), &case["at"]));
        } else {
            got.push(health(watchdog::check(&db, Some(&dt(&case["at"])), &c, &Default::default()), &case["at"]));
        }
    }
    same(&json!(got), g, "watchdog");
}

// ---- seeding from the shipped history -------------------------------------------------------------------------

fn query(store: &TelemetryStore, sql: &str) -> Vec<Value> {
    let conn = store.conn();
    let mut st = conn.prepare(sql).unwrap();
    let n = st.column_count();
    let rows = st
        .query_map([], |r| Ok((0..n).map(|k| store::util::sql_to_json(r.get_ref(k).unwrap())).collect::<Vec<_>>()))
        .unwrap();
    rows.map(|r| json!(r.unwrap())).collect()
}

#[test]
fn seeding_from_shipped_history() {
    let g = &GOLDEN["seed"];
    let tmp = TempDir::new("golden-seed");
    let store = TelemetryStore::open(Some(&tmp.db("seed.db")), &cfg()).unwrap();
    store.save_daily_bar(d(2024, 1, 2), 1.0, 2.0, 0.5, 1.5, f64::NAN, "own").unwrap();
    store.save_daily_bar(d(2024, 1, 3), 1.0, 2.0, 0.5, 1.5, f64::NAN, "nse").unwrap();
    store.save_global_cue(d(2024, 1, 4), "us_close", 1.0, "manual", None).unwrap();
    let first = trained_seed::seed_daily_bars(&store).unwrap();
    let again = trained_seed::seed_daily_bars(&store).unwrap();
    let ev = trained_seed::seed_events_and_cues(&store).unwrap();
    let ev2 = trained_seed::seed_events_and_cues(&store).unwrap();
    let bars = store.daily_bars(None, None).unwrap();
    let cues = query(&store, "SELECT day, value, ts, ts_local, source FROM global_cues ORDER BY day");
    let events = query(&store, "SELECT day, at, category, title, importance, source FROM events ORDER BY day, title");
    let mut close_sum = 0.0;
    for b in &bars {
        close_sum += b.close.unwrap_or(f64::NAN);
    }
    let mut cue_sum = 0.0;
    for c in &cues {
        cue_sum += f(&c[1]);
    }
    let mine = json!({
        "seeded": [first, again], "events_cues": [[ev.0, ev.1], [ev2.0, ev2.1]], "bars_count": bars.len(),
        "bars_head": list(&bars[..3], |b| b.to_json()), "bars_tail": list(&bars[bars.len() - 3..], |b| b.to_json()),
        "bar_2024_01_02": list(&store.daily_bars(Some(d(2024, 1, 2)), Some(d(2024, 1, 3))).unwrap(), |b| b.to_json()),
        "close_sum": close_sum, "vix_count": bars.iter().filter(|b| b.vix_close.is_some()).count(),
        "cues_count": cues.len(), "cues_head": cues[..3], "cue_sum": cue_sum,
        "events_count": events.len(), "events_head": events[..5],
    });
    same(&mine, g, "seed");
}
