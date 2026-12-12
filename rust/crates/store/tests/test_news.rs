//! Port of tests/test_news.py. The evaluator, picker and backtest tests need the Simulator and the harness (other
//! crates); NewsSL is tested here against a small stand-in simulator with the same calls.
mod common;

use chrono::{Duration, NaiveTime};
use common::*;
use dcore::clock::Dt;
use dcore::model::Event;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use store::news::*;
use store::telemetry::TelemetryStore;

#[test]
fn headline_scoring() {
    let bad = score_headline("Shares plunge as oil shock hits, panic selloff", None);
    assert!(bad.topic == "global" && bad.importance == 3 && bad.sentiment < -0.5, "{bad:?}");
    let good = score_headline("Stocks surge after policy rate cut", None);
    assert!(good.topic == "rbi" && good.sentiment > 0.3 && good.importance == 3, "{good:?}");
    let dull = score_headline("Traders await data", None);
    assert_eq!(dull.to_json(), json!({"topic": "other", "importance": 1, "sentiment": 0.0, "tags": []}));
    let flipped = score_headline("Quarterly results do not miss estimates", None);
    assert!(flipped.topic == "results" && flipped.sentiment > 0.0, "{flipped:?}");
}

#[test]
fn make_item_validates_and_overrides() {
    let (cfg, now) = (cfg(), now());
    let item = make_item(&now, "Traders await data", "manual", Some(3), Some("budget"), None, &cfg).unwrap();
    assert_eq!((item.importance, item.topic.as_str()), (3, "budget"));
    assert!(make_item(&now, " ", "manual", None, None, None, &cfg).is_err());
    assert!(make_item(&now, "x", "manual", Some(4), None, None, &cfg).is_err());
    assert!(make_item(&now, "x", "manual", None, Some("weather"), None, &cfg).is_err());
    assert_eq!(NewsItem::from_dict(&item.to_dict(), &cfg).unwrap(), item);
}

#[test]
fn lexicon_extends_from_json() {
    let dir = TempDir::new("news");
    let path = dir.join("words.json");
    std::fs::write(&path, json!({"topics": {"results": ["dividend"]}, "negative": ["writedown"]}).to_string()).unwrap();
    let lex = load_lexicon(Some(&path)).unwrap();
    let s = score_headline("Big writedown hits dividend outlook", Some(&lex));
    assert!(s.topic == "results" && s.sentiment < 0.0);
    std::fs::write(&path, json!({"topics": {"weather": ["rain"]}}).to_string()).unwrap();
    assert!(load_lexicon(Some(&path)).is_err());
}

#[test]
fn load_news_from_csv_and_json_lines() {
    let dir = TempDir::new("news");
    let cfg = cfg();
    let csv_path = dir.join("news.csv");
    std::fs::write(&csv_path, "ts,headline,importance\n2026-11-30T10:05:00,Shares plunge on war fears,\n2026-11-30T09:40:00,Traders await data,2\n").unwrap();
    let items = load_news(&csv_path, None, &cfg).unwrap();
    assert_eq!(items.iter().map(|i| i.headline.as_str()).collect::<Vec<_>>(), ["Traders await data", "Shares plunge on war fears"]);
    assert_eq!((items[0].importance, items[1].importance, items[1].source.as_str()), (2, 3, "news"));
    let jl = dir.join("feed.jsonl");
    std::fs::write(&jl, json!({"ts": "2026-11-30T11:00:00", "headline": "Stocks surge", "source": "wire"}).to_string() + "\n").unwrap();
    assert_eq!(load_news(&jl, None, &cfg).unwrap()[0].source, "wire");
    std::fs::write(dir.join("bad.csv"), "ts,headline\n,Missing time\n").unwrap();
    assert!(load_news(&dir.join("bad.csv"), None, &cfg).is_err());
}

fn item(ts: Dt, text: &str) -> NewsItem {
    make_item(&ts, text, "manual", None, None, None, &cfg()).unwrap()
}

#[test]
fn news_features_window_and_major() {
    let now = now();
    let items = [
        item(now - Duration::hours(8), "Shares plunge as oil shock hits"),
        item(now - Duration::hours(1), "Shares plunge as oil shock hits"),
        item(now - Duration::minutes(30), "Traders await data"),
    ];
    let f = news_features(&items, &now, None);
    assert_eq!((f["count"].clone(), f["major_count"].clone()), (json!(2), json!(1)));
    assert!(f["latest_major"]["headline"].as_str().unwrap().starts_with("Shares plunge"));
    assert!(f["sentiment"].as_f64().unwrap() < 0.0);
    assert_eq!(f["topics"], json!({"global": 1, "other": 1}));
    assert!(!is_major(&items[2], None));
    assert!(news_features(&[], &now, None)["latest_major"].is_null());
}

#[test]
fn calendar_features_test() {
    let (cfg, now) = (cfg(), now());
    let ten = Some(NaiveTime::from_hms_opt(10, 0, 0).unwrap());
    let two = Some(NaiveTime::from_hms_opt(14, 0, 0).unwrap());
    let events = [
        Event::new(d(2026, 12, 1), "rbi", "Policy", 3, ten, "manual").unwrap(),
        Event::new(now.date_naive(), "results", "Minor results", 1, two, "manual").unwrap(),
        Event::new(d(2026, 12, 2), "holiday", "Closed", 1, None, "manual").unwrap(),
    ];
    let f = calendar_features(&events, &now, &cfg, &Default::default(), 24.0, 3);
    assert_eq!(f["next_major"]["title"], "Policy");
    assert!((f["next_major"]["hours"].as_f64().unwrap() - 23.5).abs() < 1e-9);
    assert_eq!((f["major_next_session"].clone(), f["major_today"].clone()), (json!(true), json!(false)));
    assert_eq!((f["events_within"].clone(), f["max_importance_within"].clone()), (json!(2), json!(3)));
    assert_eq!(f["holiday_within_3_days"], json!(true));
    assert_eq!(holidays_from_calendar(&events).into_iter().collect::<Vec<_>>(), [d(2026, 12, 2)]);
}

#[test]
fn rules_validate() {
    assert!(NewsRules { min_importance: 5, ..Default::default() }.validated().is_err());
    assert!(NewsRules { sl_keep: 0.0, ..Default::default() }.validated().is_err());
    assert!(NewsRules::default().validated().is_ok());
}

/// A stand-in simulator: positions with an SL, a mark and a journal.
#[derive(Default)]
struct FakeSim {
    positions: BTreeMap<String, PositionView>,
    journal: Vec<(String, Option<String>, Map<String, Value>)>,
    exits: Vec<(String, String)>,
}

impl FakeSim {
    fn add(&mut self, id: &str, family: &str, defined: bool, sl: f64, gd: f64) {
        self.positions.insert(
            id.into(),
            PositionView {
                trade_id: id.into(),
                status: "open".into(),
                sl_gd: sl,
                original_sl_gd: sl,
                mark_gd: Some(gd),
                family: family.into(),
                defined_risk: defined,
            },
        );
    }
}

impl NewsSim for FakeSim {
    type Priced = ();
    fn position(&self, trade_id: &str) -> Option<PositionView> {
        self.positions.get(trade_id).cloned()
    }
    fn open_positions(&self) -> Vec<PositionView> {
        self.positions.values().filter(|p| p.status == "open").cloned().collect()
    }
    fn set_sl(&mut self, trade_id: &str, sl: f64, reason: &str, _now: &Dt, widen_rule: Option<&str>) {
        self.positions.get_mut(trade_id).unwrap().sl_gd = sl;
        let mut detail = Map::new();
        detail.insert("reason".into(), json!(reason));
        if let Some(w) = widen_rule {
            detail.insert("widen_rule".into(), json!(w));
        }
        self.journal.push(("sl".into(), Some(trade_id.into()), detail));
    }
    fn exit(&mut self, trade_id: &str, reason: &str, _priced: &(), _now: &Dt) {
        self.positions.get_mut(trade_id).unwrap().status = "exited".into();
        self.exits.push((trade_id.into(), reason.into()));
    }
    fn note(&mut self, action: &str, trade_id: Option<&str>, _now: &Dt, detail: Map<String, Value>) {
        self.journal.push((action.into(), trade_id.map(str::to_string), detail));
    }
}

#[test]
fn news_sl_tightens_pauses_and_restores() {
    let cfg = cfg();
    let t1 = at_day(session_day(), 10, 30, 0);
    let mut sim = FakeSim::default();
    sim.add("r1", "selling", false, -3000.0, 1000.0);
    let alert = item(t1 - Duration::minutes(5), "Shares plunge as oil shock hits, panic selloff");
    let noise = item(t1 - Duration::minutes(10), "Traders await data");
    let mut sl = NewsSL::new(vec![alert.clone(), noise], Some(NewsRules::default()), &cfg);
    let raised = sl.on_capture(Some(&mut sim), &(), &t1);
    assert_eq!(raised.len(), 1);
    assert_eq!(raised[0]["lag_minutes"], json!(5.0));
    assert_eq!(sim.positions["r1"].sl_gd, 1000.0 - 0.5 * (1000.0 + 3000.0));
    assert!(sl.paused(&(t1 + Duration::minutes(90))) && !sl.paused(&(t1 + Duration::minutes(121))));
    assert_eq!(sl.alert_today(&t1).as_deref(), Some(alert.headline.as_str()));
    let last: Vec<&str> = sim.journal.iter().rev().take(2).rev().map(|j| j.0.as_str()).collect();
    assert_eq!(last, ["sl", "news_alert"]);
    sl.add(item(t1 + Duration::minutes(20), "Shares plunge as oil shock hits again"));
    let t2 = t1 + Duration::minutes(30);
    let tight = sim.positions["r1"].sl_gd;
    sl.on_capture(Some(&mut sim), &(), &t2);
    assert_eq!(sim.positions["r1"].sl_gd, tight); // tightened once a session
    let t3 = t2 + Duration::hours(3);
    sl.on_capture(Some(&mut sim), &(), &t3);
    assert_eq!(sim.positions["r1"].sl_gd, -3000.0); // window over: back to the SL before the alert
    assert!(sim.journal.last().unwrap().2["widen_rule"].as_str().unwrap().starts_with("news alert window over"));
    // without a simulator only the alert is kept
    let mut plain = NewsSL::new(vec![item(t1, "Shares plunge as oil shock hits")], None, &cfg);
    assert_eq!(plain.on_capture::<FakeSim>(None, &(), &t1).len(), 1);
}

#[test]
fn news_sl_can_exit_open_risk_only() {
    let cfg = cfg();
    let t0 = at_day(session_day(), 10, 0, 0);
    let mut sim = FakeSim::default();
    sim.add("strangle", "selling", false, -3000.0, 100.0);
    sim.add("condor", "selling", true, -3000.0, 100.0);
    let rules = NewsRules { exit_open_risk: true, ..Default::default() };
    let mut sl = NewsSL::new(vec![item(t0, "Shares plunge as oil shock hits")], Some(rules), &cfg);
    sl.on_capture(Some(&mut sim), &(), &(t0 + Duration::minutes(1)));
    assert_eq!(sim.exits, [("strangle".to_string(), "news".to_string())]);
    assert_eq!(sim.positions["condor"].status, "open");
}

#[test]
fn store_and_collector_keep_headlines() {
    let dir = TempDir::new("news");
    let (cfg, now) = (cfg(), now());
    let store = Arc::new(TelemetryStore::open(Some(&dir.db("news.db")), &cfg).unwrap());
    let it = item(now, "Shares plunge as oil shock hits");
    assert!(save_news(&store, &it).unwrap() && !save_news(&store, &it).unwrap());
    assert_eq!(news_between(&store, &(now - Duration::hours(1)), &(now + Duration::hours(1))).unwrap(), [it]);

    let wire = |seed: i64| {
        let mut f = SyntheticFeed::new(seed, true);
        f.feed_name = "wire".into();
        f.news = Some(Box::new(|when: &Dt| {
            vec![json!({"ts": dcore::clock::dt_iso(when), "headline": "Stocks surge after policy rate cut"}), json!({"headline": ""})]
        }));
        f
    };
    assert_eq!(collect_feed_news(&mut wire(7), &store, &(now + Duration::minutes(5)), &cfg, None).unwrap(), 1);
    assert_eq!(collect_feed_news(&mut SyntheticFeed::new(7, true), &store, &now, &cfg, None).unwrap(), 0);
    let kept: Vec<String> = news_between(&store, &now, &(now + Duration::hours(1))).unwrap().into_iter().map(|i| i.headline).collect();
    assert_eq!(kept, ["Shares plunge as oil shock hits", "Stocks surge after policy rate cut"]);
    let mut collector = news_collector(wire(4), store.clone(), Some(&cfg), None, Some(Box::new(|_| {}))).unwrap();
    let open_at = at_day(session_day(), 11, 0, 0);
    assert_eq!(collector.step(Some(&open_at)).unwrap(), "captured");
    assert_eq!(news_between(&store, &(open_at - Duration::minutes(1)), &(open_at + Duration::minutes(1))).unwrap().len(), 1);
}

#[test]
fn synthetic_news_is_late_and_noisy() {
    let cfg = cfg();
    // 40 sessions of hourly snapshots and a shock every 5 days, half of them overnight
    let days = dcore::clock::trading_days(d(2025, 1, 6), d(2025, 3, 31), &Default::default());
    let history: Vec<Dt> = days.iter().take(40).flat_map(|day| (0..6).map(move |h| at_day(*day, 9 + h, 15, 0))).collect();
    let shocks: Vec<(usize, Shock)> = (10..40)
        .step_by(5)
        .map(|i| {
            let at = if i % 10 == 0 { None } else { Some(NaiveTime::from_hms_opt(12, 30, 0).unwrap()) };
            (i, Shock { size: if i % 3 == 0 { 3.0 } else { -3.0 }, category: "global".into(), at })
        })
        .collect();
    let items = synthetic_news(&history, &shocks, &cfg, 3, (0.0, 40.0), 1.5, 0.03, 0.15).unwrap();
    let hits = shock_times(&history, &shocks, &cfg);
    let majors: Vec<&NewsItem> = items.iter().filter(|i| is_major(i, None)).collect();
    assert!(majors.len() >= shocks.len() && items.len() > 2 * shocks.len());
    let day_list: Vec<_> = days.iter().take(40).copied().collect();
    for (day, when) in &hits {
        let reports: Vec<_> = majors.iter().filter(|i| i.ts.date_naive() == *day).collect();
        assert!(!reports.is_empty());
        let idx = day_list.iter().position(|x| x == day).unwrap();
        if shocks.iter().find(|(i, _)| *i == idx).unwrap().1.at.is_some() {
            assert!(reports.iter().all(|i| i.ts >= *when));
        }
    }
}

struct Trade(Dt, Option<Dt>, f64);

impl TradeSpan for Trade {
    fn opened_at(&self) -> Dt {
        self.0
    }
    fn exited_at(&self) -> Option<Dt> {
        self.1
    }
    fn gd(&self) -> f64 {
        self.2
    }
}

#[test]
fn event_day_loss_counts_trades_open_on_shock_days() {
    let day = session_day();
    let t = |dd: i64| at_day(day + Duration::days(dd), 10, 0, 0);
    let trades = [Trade(t(0), Some(t(2)), -500.0), Trade(t(3), None, 200.0), Trade(t(5), Some(t(5)), -100.0)];
    let out = event_day_loss(&trades, &[day + Duration::days(1), day + Duration::days(3)]);
    assert_eq!(out, json!({"trades": 2, "loss": 500.0, "gd": -300.0}));
}
