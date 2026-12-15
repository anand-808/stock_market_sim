//! Port of tests/test_telemetry.py (the TelemetryStore, the Collector and the NSE importers).
mod common;

use chrono::{Datelike, Duration, NaiveTime};
use common::*;
use dcore::clock::{capture_grid, combine, next_operating_day, session_bounds, trading_days, Dt, Holidays};
use dcore::model::{ChainFrame, ChainRow, Event, Kind};
use serde_json::json;
use std::sync::Arc;
use store::telemetry::*;

fn fill_day(store: &TelemetryStore, day: chrono::NaiveDate, skip: &[(Dt, Dt)], seed: i64, eod: bool) {
    let cfg = cfg();
    let mut feed = SyntheticFeed::new(seed, true);
    for slot in capture_grid(day, &cfg) {
        if skip.iter().any(|(a, b)| *a <= slot && slot < *b) {
            continue;
        }
        store.save_frame(&feed.frame(&(slot + Duration::seconds(20))), "intraday").unwrap();
    }
    if eod {
        let close = session_bounds(day, &cfg).1;
        store.save_frame(&feed.frame(&(close + Duration::minutes(6))), "eod").unwrap();
    }
}

fn open_store(dir: &TempDir) -> TelemetryStore {
    TelemetryStore::open(Some(&dir.db("telemetry.db")), &cfg()).unwrap()
}

#[test]
fn save_and_replay() {
    let dir = TempDir::new("tel");
    let store = open_store(&dir);
    let now = now();
    let mut feed = SyntheticFeed::new(5, true);
    let first = feed.frame(&now);
    let second = feed.frame(&(now + Duration::minutes(3)));
    let id1 = store.save_frame(&first, "intraday").unwrap();
    let id2 = store.save_frame(&second, "intraday").unwrap();
    let hit = store.replay_chain(&(now + Duration::minutes(2)), None, &CAPTURE_KINDS).unwrap().unwrap();
    assert_eq!(hit.capture_id, id1);
    assert!((hit.staleness_seconds - 120.0).abs() <= 1.0);
    assert!((hit.frame.spot - first.spot).abs() < 1e-9);
    assert_eq!(hit.frame.rows.len(), first.rows.len());
    let saved: std::collections::HashMap<_, _> = first.rows.iter().map(|r| (r.key(), r)).collect();
    for r in &hit.frame.rows {
        let o = saved[&r.key()];
        assert_eq!((r.ltp, r.oi, r.volume, r.bid, r.ask), (o.ltp, o.oi, o.volume, o.bid, o.ask));
    }
    assert_eq!(store.replay_chain(&(now + Duration::minutes(4)), None, &CAPTURE_KINDS).unwrap().unwrap().capture_id, id2);
    assert!(store.replay_chain(&(now - Duration::minutes(1)), None, &CAPTURE_KINDS).unwrap().is_none());
    assert!(store.replay_chain(&(now + Duration::minutes(30)), Some(10.0), &CAPTURE_KINDS).unwrap().is_none());
}

#[test]
fn validation_flags() {
    let cfg = cfg();
    let now = now();
    let h = now.date_naive() + Duration::days(2);
    let mut rows = vec![];
    for i in 0..3 {
        let mut r = ChainRow::new(h, 24000.0 + 50.0 * i as f64, Kind::Upper);
        r.ltp = 10.0;
        r.bid = 11.0;
        r.ask = 10.5;
        rows.push(r);
    }
    let mut r = ChainRow::new(h, 24500.0, Kind::Lower);
    r.ltp = -1.0;
    rows.push(r);
    let mut r = ChainRow::new(h, 24500.0, Kind::Lower);
    r.ltp = 5.0;
    r.oi = -10.0;
    rows.push(r);
    let mut f = ChainFrame::new(now, 0.0);
    f.rows = rows;
    let flags = validate_frame(&f, &cfg, None);
    for flag in ["spot_missing", "crossed_quote", "negative_price", "negative_count", "duplicate_rows", "few_strikes"] {
        assert!(flags.iter().any(|x| x == flag), "{flag} missing from {flags:?}");
    }
    assert_eq!(validate_frame(&ChainFrame::new(now, 24000.0), &cfg, None)[..1], ["empty".to_string()]);
}

#[test]
fn stale_frame_flagged() {
    let dir = TempDir::new("tel");
    let store = open_store(&dir);
    let now = now();
    let frame = SyntheticFeed::new(5, false).frame(&now);
    store.save_frame(&frame, "intraday").unwrap();
    let mut again = frame.clone();
    again.ts = now + Duration::minutes(3);
    let cid = store.save_frame(&again, "intraday").unwrap();
    let hit = store.replay_chain(&(now + Duration::minutes(3)), None, &CAPTURE_KINDS).unwrap().unwrap();
    assert!(hit.flags.iter().any(|f| f == "stale"));
    assert_eq!(hit.capture_id, cid);
}

#[test]
fn gap_report() {
    let dir = TempDir::new("tel");
    let store = open_store(&dir);
    let day = session_day();
    let open_dt = session_bounds(day, &cfg()).0;
    let hole = (open_dt + Duration::minutes(60), open_dt + Duration::minutes(75));
    fill_day(&store, day, &[hole], 3, true);
    let report = store.gap_report(day).unwrap();
    assert!(report.eod_present);
    assert_eq!(report.gaps.len(), 1);
    let (start, end) = report.gaps[0];
    assert!(start < hole.0 + Duration::minutes(1) && end > hole.1);
    assert!(!report.ok());
    assert!(report.text().contains("gap"));
}

#[test]
fn missing_eod_and_empty_day() {
    let dir = TempDir::new("tel");
    let store = open_store(&dir);
    let day = session_day();
    fill_day(&store, day, &[], 3, false);
    let report = store.gap_report(day).unwrap();
    assert!(report.gaps.is_empty() && !report.eod_present && !report.ok());
    let empty = store.gap_report(day + Duration::days(1)).unwrap();
    assert!(empty.captured == 0 && empty.gaps.len() == 1);
}

#[test]
fn ten_day_clean_streak_with_holiday() {
    let dir = TempDir::new("tel");
    let store = TelemetryStore::open(Some(&dir.db("streak.db")), &cfg()).unwrap();
    let day = session_day();
    let holiday = day + Duration::days(3);
    store.add_event(&Event::new(holiday, "holiday", "Closed", 2, None, "manual").unwrap()).unwrap();
    let days: Vec<_> = trading_days(day, day + Duration::days(20), &store.holidays().unwrap()).into_iter().take(10).collect();
    assert!(!days.contains(&holiday));
    for (i, d) in days.iter().enumerate() {
        fill_day(&store, *d, &[], i as i64, true);
    }
    assert!(store.coverage(days[0], days[9]).unwrap().iter().all(|r| r.ok()));
    assert!(store.clean_streak(days[9], 10).unwrap());
}

#[test]
fn collector_schedule() {
    let dir = TempDir::new("tel");
    let store = Arc::new(open_store(&dir));
    let cfg = cfg();
    let day = session_day();
    let mut c = Collector::new(SyntheticFeed::new(9, true), store.clone(), Some(&cfg), None, Some(Box::new(|_| {}))).unwrap();
    let at = |h, m, s| at_day(day, h, m, s);
    assert_eq!(c.step(Some(&at(9, 0, 0))).unwrap(), "idle");
    assert_eq!(c.step(Some(&at(9, 15, 5))).unwrap(), "captured");
    assert_eq!(c.step(Some(&at(9, 16, 0))).unwrap(), "waiting");
    assert_eq!(c.step(Some(&at(9, 18, 2))).unwrap(), "captured");
    assert_eq!(c.step(Some(&at(15, 32, 0))).unwrap(), "idle");
    assert_eq!(c.step(Some(&at(15, 36, 0))).unwrap(), "eod");
    assert_eq!(c.step(Some(&at(15, 40, 0))).unwrap(), "idle");
    // a restart does not repeat the end-of-day capture
    let mut again = Collector::new(SyntheticFeed::new(9, true), store.clone(), Some(&cfg), None, None).unwrap();
    assert_eq!(again.step(Some(&at(16, 0, 0))).unwrap(), "idle");
    let saturday = day + Duration::days(((5 - day.weekday().num_days_from_monday() as i64) % 7 + 7) % 7);
    assert_eq!(c.step(Some(&at_day(saturday, 10, 0, 0))).unwrap(), "idle");
}

struct Flaky {
    attempts: usize,
}

impl Feed for Flaky {
    fn fetch_frame(&mut self, _now: &Dt) -> Result<ChainFrame, FeedError> {
        self.attempts += 1;
        Err(FeedError::Other("feed down".into()))
    }
}

#[test]
fn collector_retries_and_logs() {
    let dir = TempDir::new("tel");
    let store = Arc::new(open_store(&dir));
    let cfg = cfg();
    let mut c = Collector::new(Flaky { attempts: 0 }, store.clone(), Some(&cfg), None, Some(Box::new(|_| {}))).unwrap();
    assert_eq!(c.step(Some(&at_day(session_day(), 11, 0, 0))).unwrap(), "failed");
    assert_eq!(c.feed.attempts as i64, cfg.capture_retries);
    assert_eq!(store.collector_messages(Some("error")).unwrap().len() as i64, cfg.capture_retries);
}

#[test]
fn sim_trade_journal() {
    let dir = TempDir::new("tel");
    let store = open_store(&dir);
    let now = now();
    let comps = json!([{"kind": "U", "strike": 24000, "side": "inverse"}, {"kind": "L", "strike": 24000, "side": "inverse"}]);
    store.open_sim_trade("r1", "short_straddle", &comps, 14000.0, -7000.0, 7000.0, &json!({"spot": 24010}), Some(&now)).unwrap();
    store.change_sim_trade("r1", "sl", -7000.0, -5000.0, "tighten", &json!({"spot": 24060}), Some(&(now + Duration::minutes(30)))).unwrap();
    store.change_sim_trade("r1", "target", 7000.0, 8000.0, "trail", &json!({"spot": 24000}), Some(&(now + Duration::minutes(40)))).unwrap();
    store.close_sim_trade("r1", "target", 6000.0, 8000.0, &json!({"spot": 23990}), Some(&(now + Duration::hours(1)))).unwrap();
    let j = store.sim_trade_journal("r1").unwrap();
    assert_eq!(j["status"], "exited");
    assert_eq!(j["exit_reason"], "target");
    assert_eq!(j["sl"], json!(-5000.0));
    assert_eq!(j["target"], json!(8000.0));
    let fields: Vec<_> = j["changes"].as_array().unwrap().iter().map(|c| c["field"].as_str().unwrap().to_string()).collect();
    assert_eq!(fields, ["sl", "target"]);
    assert_eq!(j["changes"][0]["market_state"], json!({"spot": 24060}));
    assert_eq!(j["legs"], comps);
    assert!(matches!(store.close_sim_trade("r1", "again", 0.0, 0.0, &json!({}), None), Err(store::util::StoreError::Key(_))));
}

#[test]
fn events_between() {
    let dir = TempDir::new("tel");
    let store = open_store(&dir);
    let day = session_day();
    let ten = Some(NaiveTime::from_hms_opt(10, 0, 0).unwrap());
    store.add_event(&Event::new(day, "rbi", "Policy", 3, ten, "manual").unwrap()).unwrap();
    store.add_event(&Event::new(day, "rbi", "Policy", 3, ten, "manual").unwrap()).unwrap();
    store.add_event(&Event::new(day + Duration::days(1), "budget", "Budget day", 2, None, "manual").unwrap()).unwrap();
    let titles: Vec<_> = store.events_between(day, day + Duration::days(5), None).unwrap().into_iter().map(|e| e.title).collect();
    assert_eq!(titles, ["Policy", "Budget day"]);
    assert!(store.events_between(day, day, Some(&["budget"])).unwrap().is_empty());
}

#[test]
fn nse_imports() {
    let dir = TempDir::new("tel");
    let store = open_store(&dir);
    let day = session_day();
    let bars = dir.join("bars.csv");
    std::fs::write(&bars, format!("Date,Open,High,Low,Close,VIX\n{},23900,24100,23850,24050,13.1\n", day.format("%d-%b-%Y"))).unwrap();
    let cols = [("day", Some("Date")), ("open", Some("Open")), ("high", Some("High")), ("low", Some("Low")), ("close", Some("Close")), ("vix_close", Some("VIX"))];
    assert_eq!(import_nse_daily_bars(&store, &bars, Some(&cols), "nse").unwrap(), 1);
    assert_eq!(store.daily_bars(None, None).unwrap()[0].close, Some(24050.0));

    let eod = dir.join("eod.csv");
    let h = day + Duration::days(2);
    let mut lines = vec!["Day,Expiry,Strike,Kind,Last,Volume,OI".to_string()];
    for i in 0..12 {
        let k = 23700 + 50 * i;
        lines.push(format!("{day},{h},{k},X,{},{},{}", 10 + i, 1000 * i, 5000 + i));
        lines.push(format!("{day},{h},{k},Y,{},{},{}", 20 + i, 900 * i, 4000 + i));
        lines.push(format!("{day},{h},{k},Z,1,1,1"));
    }
    std::fs::write(&eod, lines.join("\n") + "\n").unwrap();
    let cols = [
        ("day", Some("Day")), ("expiry", Some("Expiry")), ("strike", Some("Strike")), ("kind", Some("Kind")),
        ("ltp", Some("Last")), ("volume", Some("Volume")), ("oi", Some("OI")), ("spot", None),
    ];
    let frames = import_nse_chain(&store, &eod, Some(&cols), Some(&[("X", "U"), ("Y", "L")]), "nse").unwrap();
    assert_eq!(frames, 1);
    let close = session_bounds(day, &store.cfg).1;
    let hit = store.replay_chain(&close, None, &CAPTURE_KINDS).unwrap().unwrap();
    assert_eq!(hit.kind, "import");
    assert_eq!(hit.frame.spot, 24050.0);
    assert_eq!(hit.frame.rows.len(), 24);
    assert!(store.gap_report(day).unwrap().eod_present);
}

#[test]
fn bar_import_reads_exported_files_and_merges_closing_vix() {
    let dir = TempDir::new("tel");
    let store = open_store(&dir);
    let bars = dir.join("bars.csv");
    std::fs::write(
        &bars,
        "\u{feff}Date ,Open ,High ,Low ,Close ,Units \n05 Jan 2026,\"24,000.50\",\"24,180.00\",\"23,910.25\",\"24,150.75\",123\n06 Jan 2026,24140,24160,23880,23900,99\n",
    )
    .unwrap();
    assert_eq!(import_nse_daily_bars(&store, &bars, None, "nse").unwrap(), 2);
    let first = store.daily_bars(None, None).unwrap()[0].clone();
    assert_eq!(first.day, "2026-01-05");
    assert_eq!(first.open, Some(24000.5));
    assert_eq!(first.close, Some(24150.75));
    assert!(first.vix_close.is_none());

    let vix = dir.join("vix.csv");
    std::fs::write(
        &vix,
        "\u{feff}Date ,Open ,High ,Low ,Close ,Prev. Close \n05-Jan-2026,13.0,14.2,12.9,14.0,13.1\n06-Jan-2026,14.0,14.5,13.0,13.25,14.0\n07-Jan-2026,13.2,13.4,12.4,12.5,13.25\n08-Jan-2026,,,,-,\n",
    )
    .unwrap();
    assert_eq!(import_nse_vix(&store, &vix, None).unwrap(), (2, 1));
    let closes: Vec<_> = store.daily_bars(None, None).unwrap().iter().map(|b| b.vix_close).collect();
    assert_eq!(closes, [Some(14.0), Some(13.25)]);
    assert!(!store.set_vix_close(d(2026, 1, 9), 11.0).unwrap());

    let named = dir.join("named.csv");
    std::fs::write(&named, "When,Shut\n2026-01-06,15.5\n").unwrap();
    assert_eq!(import_nse_vix(&store, &named, Some(&[("day", Some("When")), ("vix_close", Some("Shut"))])).unwrap(), (1, 0));
    assert_eq!(store.daily_bars(None, None).unwrap()[1].vix_close, Some(15.5));
    assert!(matches!(import_nse_vix(&store, &named, None), Err(store::util::StoreError::Value(_))));
}

#[test]
fn parquet_export_is_not_available() {
    // test_parquet_export is skipped in Python without pyarrow; the Rust store has no Parquet writer.
    let dir = TempDir::new("tel");
    let store = open_store(&dir);
    assert!(store.export_day_parquet(session_day(), None).is_none());
}

fn trade_collector_day(store: &Arc<TelemetryStore>, day: chrono::NaiveDate, seed: i64) {
    let cfg = cfg();
    let mut c = Collector::new(SyntheticFeed::new(seed, true), store.clone(), Some(&cfg), None, Some(Box::new(|_| {}))).unwrap();
    let (open_dt, close_dt) = session_bounds(day, &cfg);
    let mut t = open_dt + Duration::seconds(5);
    while t <= close_dt + Duration::minutes(10) {
        c.step(Some(&t)).unwrap();
        t += Duration::minutes(1);
    }
}

#[test]
fn collector_tags_post_open_and_pre_close() {
    let dir = TempDir::new("tel");
    let store = Arc::new(open_store(&dir));
    let cfg = cfg();
    let day = session_day();
    trade_collector_day(&store, day, 4);
    let (start, end) = session_bounds(day, &cfg);
    let caps = store.captures_between(&(start - Duration::hours(1)), &(end + Duration::hours(2)), &CAPTURE_KINDS).unwrap();
    let count = |k: &str| caps.iter().filter(|c| c.kind == k).count();
    assert_eq!((count("post_open"), count("pre_close"), count("eod")), (1, 1, 1));
    let post = caps.iter().find(|c| c.kind == "post_open").unwrap();
    let pre = caps.iter().find(|c| c.kind == "pre_close").unwrap();
    assert!(start.timestamp() + cfg.post_open_minutes * 60 <= post.ts && post.ts <= start.timestamp() + 6 * 60);
    let pre_due = combine(day, cfg.pre_close_time, &cfg).timestamp();
    assert!(pre_due <= pre.ts && pre.ts <= pre_due + cfg.capture_interval_minutes * 60);
    let report = store.gap_report(day).unwrap();
    assert!(report.ok() && report.captured >= capture_grid(day, &cfg).len() as i64 - 1);
}

#[test]
fn daily_bar_and_cues_at_end_of_day() {
    let dir = TempDir::new("tel");
    let store = Arc::new(open_store(&dir));
    let day = session_day();
    trade_collector_day(&store, day, 4);
    let bar = store.daily_bars(Some(day), Some(day)).unwrap()[0].clone();
    let (o, h, l, c) = (bar.open.unwrap(), bar.high.unwrap(), bar.low.unwrap(), bar.close.unwrap());
    assert_eq!(bar.source.as_deref(), Some("own"));
    assert!(l <= o && o <= h && l <= c && c <= h);
    let cues = store.global_cues(day).unwrap();
    assert_eq!(cues.keys().cloned().collect::<Vec<_>>(), ["gift_nifty", "us_close"]);
    store.save_daily_bar(day, 1.0, 2.0, 0.5, 1.5, f64::NAN, "nse").unwrap();
    store.build_daily_bar(day, "own", None).unwrap();
    assert_eq!(store.daily_bars(Some(day), Some(day)).unwrap()[0].source.as_deref(), Some("nse"));
    assert!(store.save_global_cue(day, "weather", 1.0, "manual", None).is_err());
}

#[test]
fn session_gap() {
    let dir = TempDir::new("tel");
    let store = open_store(&dir);
    let cfg = cfg();
    let day = session_day();
    let nxt = next_operating_day(day, &Holidays::new());
    store.save_daily_bar(day, 24000.0, 24100.0, 23900.0, 24050.0, f64::NAN, "nse").unwrap();
    store.save_global_cue(day, "gift_nifty", 24120.0, "manual", None).unwrap();
    store.save_global_cue(day, "us_close", 6100.0, "manual", None).unwrap();
    let open_dt = session_bounds(nxt, &cfg).0;
    let frame = SyntheticFeed::new(1, false).with_spot(24160.0).frame(&(open_dt + Duration::minutes(3)));
    store.save_frame(&frame, "post_open").unwrap();
    let gap = store.session_gap(nxt).unwrap().unwrap();
    assert_eq!(gap.prev_close, 24050.0);
    assert!((gap.open - frame.spot).abs() < 1e-9);
    assert!((gap.gap_points - (frame.spot - 24050.0)).abs() < 1e-9);
    assert_eq!((gap.gift_nifty, gap.us_close), (24120.0, 6100.0));
    assert!(store.session_gap(nxt + Duration::days(30)).unwrap().is_none());
}

#[test]
fn sim_journal_roundtrip() {
    let dir = TempDir::new("tel");
    let store = open_store(&dir);
    let now = now();
    store.log_sim_action(Some("R1"), "place", &json!({"strategy": "x"}), Some(&now)).unwrap();
    store.log_sim_action(None, "mode", &json!({"mode": "manual"}), Some(&(now + Duration::seconds(1)))).unwrap();
    let actions: Vec<_> = store.sim_actions(None).unwrap().iter().map(|a| a["action"].as_str().unwrap().to_string()).collect();
    assert_eq!(actions, ["place", "mode"]);
    assert_eq!(store.sim_actions(Some("R1")).unwrap()[0]["detail"], json!({"strategy": "x"}));
}
