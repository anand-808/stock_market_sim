//! The breakout plan: the same results as the Python test it was chosen by, its states one by one, and its days.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use chrono::{Duration, FixedOffset, NaiveDate, TimeZone};
use dcore::clock::{Dt, Holidays};
use dcore::Settings;
use quant::stock_picker::DailyBar;
use recorder::plan::{self, Facts, Live, Look, Plan, State};
use recorder::{db, predlog, stocks};
use serde_json::Value;

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Tmp {
        let p = std::env::temp_dir().join(format!("recorder-plan-{tag}-{}", std::process::id()));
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

fn d(m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, m, day).unwrap()
}
fn at(day: NaiveDate, h: u32, m: u32) -> Dt {
    FixedOffset::east_opt(19_800).unwrap().from_local_datetime(&day.and_hms_opt(h, m, 0).unwrap()).unwrap()
}
fn christmas() -> Holidays {
    [d(12, 25)].into_iter().collect()
}
fn facts() -> Facts {
    Facts {
        symbol: "ABC".into(), sector: "IT".into(), rank: 1, chance: 0.31, usual: 0.12, move_pct: 7.04, close: 990.0, high: 1000.0, low: 960.0, atr: 20.0, volume_x: 2.42, high20: 1004.0,
        before: Some(970.0), ret20: Some(3.0), sector5: Some(2.4), nifty60: Some(-1.0),
    }
}
fn made() -> Plan {
    plan::plan(&facts(), d(12, 23), &christmas()).unwrap()
}
fn q(open: f64, high: f64, low: f64, last: f64) -> Look {
    Look { open, high, low, last }
}

#[test]
fn past_plans_end_as_in_python() {
    let g: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../golden/data/breakout_plan.json")).unwrap()).unwrap();
    let mut n = BTreeMap::new();
    let mut other = vec![];
    for x in &g {
        let day = |v: &Value| v.as_str().unwrap().parse::<NaiveDate>().unwrap();
        let days: Vec<NaiveDate> = x["days"].as_array().unwrap().iter().map(day).collect();
        let list_day = day(&x["list_day"]);
        let mut h = Holidays::new();
        let mut t = list_day;
        while t < days[12] {
            t += Duration::days(1);
            if !days.contains(&t) {
                h.insert(t);
            }
        }
        let f = |k: &str| x[k].as_f64().unwrap();
        let p = plan::plan(&Facts { symbol: "X".into(), close: f("close"), high: f("buy"), atr: f("atr"), high20: f("buy"), ..facts() }, list_day, &h).unwrap();
        let mut s = Live::default();
        let bars: Vec<Vec<f64>> = x["ohlc"].as_array().unwrap().iter().map(|r| r.as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect()).collect();
        let sess: Vec<usize> = x["s"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap() as usize).collect();
        let hourly = x["bars"] == "hourly";
        let mut so_far = q(0.0, 0.0, 0.0, 0.0);
        for (i, b) in bars.iter().enumerate() {
            let first = i == 0 || sess[i - 1] != sess[i];
            // what the broker shows after each hour: the day so far
            so_far = if first { q(b[0], b[1], b[2], b[3]) } else { q(so_far.open, so_far.high.max(b[1]), so_far.low.min(b[2]), b[3]) };
            let on = days[sess[i] - 1];
            if hourly {
                plan::look(&p, &mut s, on, &so_far, Some("10:15"), &h);
            }
            if !hourly || i + 1 == bars.len() || sess[i + 1] != sess[i] {
                plan::look(&p, &mut s, on, &so_far, None, &h);
            }
        }
        let want = match x["status"].as_str().unwrap() {
            "waiting" => "missed",
            w => w,
        };
        let near = |a: Option<f64>, k: &str| match (a, x[k].as_f64()) {
            (Some(a), Some(b)) => (a - b).abs() <= 0.06,
            (None, None) => true,
            _ => false,
        };
        *n.entry((hourly, want.to_string())).or_insert(0) += 1;
        if !(s.state.word() == want && near(s.entry, "entry") && near(s.exit, "exit")) {
            other.push(format!("{} {} {}: {} {:?} {:?}, Python {want} {} {}", x["bars"], x["symbol"], x["list_day"], s.state.word(), s.entry, s.exit, x["entry"], x["exit"]));
        }
    }
    println!("{n:?}; {} differ:\n{}", other.len(), other.join("\n"));
    assert!(g.len() > 200 && n.len() >= 8);
    assert!(other.iter().filter(|o| o.contains("daily")).count() == 0 && other.len() * 50 <= g.len());
}

#[test]
fn a_plan_has_its_prices_days_and_reason() {
    let p = made();
    assert_eq!((p.buy, p.late, p.stop, p.target), (1000.0, 1010.0, 970.0, 1060.0));
    // Thursday the 24th, then Monday and Tuesday: the 25th is a holiday
    assert_eq!((p.day.as_str(), p.buy_by.as_str(), p.kind.as_str()), ("2026-12-24", "2026-12-29", "breakout"));
    assert_eq!(p.why, "Closed 1.4% under its 20-day high, up 2.1% on the day with 2.4 times its usual volume. Other IT stocks are up 2.4% in 5 sessions.");
    let f = Facts { high20: 1150.0, ret20: Some(-14.2), volume_x: 1.0, sector5: None, nifty60: Some(-8.3), ..facts() };
    let b = plan::plan(&f, d(12, 23), &christmas()).unwrap();
    assert_eq!((b.kind.as_str(), b.why.as_str()), ("bounce", "Down 14% in 20 sessions, then up 2.1% on the day. Nifty is down 8.3% in 60."));
    assert_eq!(plan::why(&Facts { close: 1010.0, before: Some(1009.0), volume_x: 0.8, sector5: None, ..facts() }), "Closed above its 20-day high.");
    assert!(plan::plan(&Facts { atr: f64::NAN, ..facts() }, d(12, 23), &christmas()).is_none());
    assert_eq!(plan::session(d(12, 24), 10, &christmas()), NaiveDate::from_ymd_opt(2027, 1, 7).unwrap());
}

#[test]
fn every_way_a_plan_can_go() {
    let (p, h) = (made(), christmas());
    let go = |looks: &[(NaiveDate, Look, Option<&str>)]| {
        let mut s = Live::default();
        for (day, l, t) in looks {
            plan::look(&p, &mut s, *day, l, *t, &h);
        }
        s
    };
    let (a, b, c) = (d(12, 24), d(12, 28), d(12, 29));
    // the broker still shows the day before just after the open: its high is the price to buy above
    let s = go(&[(a, q(975.0, 1000.0, 960.0, 990.0), Some("09:15"))]);
    assert_eq!((s.state, s.seen_day), (State::Waiting, None));
    // bought between two rounds, at the price and not at the last one
    let s = go(&[(a, q(985.0, 992.0, 980.0, 990.0), Some("09:20")), (a, q(985.0, 1006.0, 980.0, 1004.0), Some("10:05"))]);
    assert_eq!((s.state, s.entry, s.entry_at.as_deref(), s.stop, s.target, s.sell_by.as_deref()), (State::Bought, Some(1000.0), Some("10:05"), Some(970.0), Some(1060.0), Some("2027-01-07")));
    // the low before it was bought is not its stop; a new low is
    let looks = [(a, q(985.0, 992.0, 965.0, 990.0), Some("09:20")), (a, q(985.0, 1006.0, 965.0, 1004.0), Some("10:05"))];
    assert_eq!(go(&looks).state, State::Bought);
    let s = go(&[&looks[..], &[(a, q(985.0, 1006.0, 960.0, 975.0), Some("11:00"))]].concat());
    assert_eq!((s.state, s.exit), (State::Stop, Some(970.0)));
    // opened past the price but not too far: that is what is paid, and the stop counts from it
    let s = go(&[(a, q(1006.0, 1008.0, 1002.0, 1007.0), Some("09:15"))]);
    assert_eq!((s.state, s.entry, s.stop, s.target), (State::Bought, Some(1006.0), Some(976.0), Some(1066.0)));
    // too far
    let s = go(&[(a, q(1012.0, 1030.0, 1008.0, 1025.0), Some("09:15")), (a, q(1012.0, 1100.0, 1008.0, 1090.0), None)]);
    assert_eq!((s.state, s.entry, s.opened), (State::Late, None, Some(1012.0)));
    // the target; a gap past it is filled at the open; a gap through the stop too
    let hold = (a, q(995.0, 1005.0, 990.0, 1003.0), None);
    let s = go(&[hold, (b, q(1010.0, 1061.0, 1008.0, 1050.0), Some("12:00"))]);
    assert_eq!((s.state, s.exit, s.exit_day.as_deref()), (State::Target, Some(1060.0), Some("2026-12-28")));
    assert_eq!(go(&[hold, (b, q(1075.0, 1080.0, 1070.0, 1078.0), Some("09:15"))]).exit, Some(1075.0));
    let s = go(&[hold, (b, q(950.0, 955.0, 940.0, 952.0), Some("09:15"))]);
    assert_eq!((s.state, s.exit), (State::Stop, Some(950.0)));
    // never reached: over at the third session's close, not before
    let quiet = q(985.0, 995.0, 980.0, 990.0);
    assert_eq!(go(&[(a, quiet, None), (b, quiet, None)]).state, State::Waiting);
    assert_eq!(go(&[(a, quiet, None), (b, quiet, None), (c, quiet, Some("15:25"))]).state, State::Waiting);
    assert_eq!(go(&[(a, quiet, None), (b, quiet, None), (c, quiet, None)]).state, State::Missed);
    // held to the last session's close
    let last = NaiveDate::from_ymd_opt(2027, 1, 7).unwrap();
    let s = go(&[hold, (last, q(1010.0, 1015.0, 1005.0, 1012.0), Some("15:25"))]);
    assert_eq!(s.state, State::Bought);
    let s = go(&[hold, (last, q(1010.0, 1015.0, 1005.0, 1012.0), Some("15:25")), (last, q(1010.0, 1016.0, 1005.0, 1013.0), None)]);
    assert_eq!((s.state, s.exit), (State::Time, Some(1013.0)));
    // a quote that cannot be right changes nothing; a finished candle like it ends the plan
    assert_eq!(go(&[hold, (b, q(200.0, 201.0, 199.0, 200.0), Some("09:20"))]).state, State::Bought);
    assert_eq!(go(&[hold, (b, q(200.0, 201.0, 199.0, 200.0), None)]).state, State::Void);
    assert_eq!(go(&[hold, (b, q(f64::NAN, 1.0, 1.0, 1000.0), Some("09:20"))]).seen_day.as_deref(), Some("2026-12-24"));
}

#[test]
fn a_morning_is_written_once_and_never_after_its_open() {
    let (t, h, cfg) = (Tmp::new("days"), christmas(), Settings::default());
    let dir = db::folder(&t.0.join("desk.db").to_string_lossy());
    assert!(plan::view(&dir, 30).unwrap_err().contains("no breakout plan"));
    // from the logs of the evening: the prediction log and the stocks' own day
    let l = predlog::open(&dir).unwrap();
    for (s, v, rank) in [("ABC", 0.31, 1), ("LOW", 0.24, 2)] {
        let mut p = predlog::Prediction::new("2026-12-23", stocks::FORECASTER, s, "close_up_chance", predlog::Is::Chance, v);
        p.baseline = 0.12;
        p.extra = serde_json::json!({"rank": rank, "sector": "IT", "close": 990.0, "atr": 20.0, "breakout": 1004.0, "broken": false, "volume_x": 2.42, "move_pct": 7.04, "against": 0.1});
        predlog::log(&l, &p).unwrap();
    }
    // no high of the day saved: said, and nothing written
    let e = plan::ensure(&dir, &h, &at(d(12, 23), 20, 0), &cfg).unwrap_err();
    assert!(e.contains("ABC"), "{e}");
    db::open(&dir).unwrap().execute("INSERT INTO stock_days (day, symbol, open, high, low, close, prev_close) VALUES ('2026-12-23', 'ABC', 975, 1000, 960, 990, 970)", []).unwrap();
    assert_eq!(plan::ensure(&dir, &h, &at(d(12, 24), 9, 15), &cfg).unwrap(), None);
    assert_eq!(plan::ensure(&dir, &h, &at(d(12, 24), 8, 10), &cfg).unwrap().unwrap(), "breakout plan for 2026-12-24: 1 stocks");
    assert_eq!(plan::ensure(&dir, &h, &at(d(12, 24), 8, 11), &cfg).unwrap(), None);
    let v = plan::view(&dir, 30).unwrap();
    let p = &v["plans"][0];
    assert_eq!((v["day"].as_str(), p["symbol"].as_str(), p["buy"].as_f64(), p["state"].as_str(), p["why"].as_str()),
        (Some("2026-12-24"), Some("ABC"), Some(1000.0), Some("waiting"), Some("Closed 1.4% under its 20-day high, up 2.1% on the day with 2.4 times its usual volume.")));

    // written before the holiday was known: it moves to the next session, with its prices and its last day to buy
    let closed: Holidays = h.iter().copied().chain([d(12, 24)]).collect();
    let other = Tmp::new("closed-day");
    let moved = db::folder(&other.0.join("desk.db").to_string_lossy());
    std::fs::create_dir_all(&moved).unwrap();
    for f in std::fs::read_dir(&dir).unwrap().flatten().filter(|f| f.path().is_file()) {
        std::fs::copy(f.path(), moved.join(f.file_name())).unwrap();
    }
    let said = plan::ensure(&moved, &closed, &at(d(12, 28), 8, 10), &cfg).unwrap().unwrap();
    assert!(said.contains("written for 2026-12-24, a closed day, is now for 2026-12-28"), "{said}");
    assert_eq!(plan::ensure(&moved, &closed, &at(d(12, 28), 8, 11), &cfg).unwrap(), None);
    let m = plan::view(&moved, 30).unwrap();
    assert_eq!((&m["day"], &m["plans"][0]["day"], &m["plans"][0]["buy"], &m["plans"][0]["buy_by"]), (&serde_json::json!("2026-12-28"), &serde_json::json!("2026-12-28"), &p["buy"], &serde_json::json!("2026-12-30")));

    // the day's rounds, then the evening's candle and the next list
    let round = |l: Look| HashMap::from([("ABC".to_string(), l), ("OTHER".to_string(), l)]);
    assert_eq!(plan::follow(&dir, d(12, 24), "09:20", &round(q(985.0, 992.0, 980.0, 990.0)), &h).unwrap(), 0);
    assert_eq!(plan::follow(&dir, d(12, 24), "10:05", &round(q(985.0, 1006.0, 980.0, 1004.0)), &h).unwrap(), 1);
    let v = plan::view(&dir, 30).unwrap();
    assert_eq!((v["read_at"].as_str(), v["plans"][0]["state"].as_str(), v["plans"][0]["result_pct"].as_f64(), v["plans"][0]["day_pct"].as_f64()), (Some("2026-12-24T10:05"), Some("bought"), Some(0.3), Some(1.41)));
    let c = plan::open(&dir).unwrap();
    let bar = |day, o: Look| DailyBar { day, open: o.open, high: o.high, low: o.low, close: o.last, volume: 1.0 };
    let bars: stocks::ByCode = [("ABC".to_string(), vec![bar(d(12, 23), q(975.0, 1000.0, 960.0, 990.0)), bar(d(12, 24), q(985.0, 1008.0, 980.0, 1002.0))])].into();
    assert_eq!(plan::settle(&c, &bars, d(12, 24), &h).unwrap(), 0);
    // it is held, so the new list gives it no second plan; another stock gets one, and a newer one replaces that
    let xyz = Facts { symbol: "XYZ".into(), ..facts() };
    assert_eq!(plan::write(&c, d(12, 24), &[facts(), xyz.clone()], &h, "now").unwrap(), Some(1));
    assert_eq!(plan::write(&c, d(12, 24), &[facts()], &h, "now").unwrap(), None);
    assert_eq!(plan::write(&c, d(12, 28), &[Facts { high: 1020.0, ..xyz }], &h, "now").unwrap(), Some(1));
    let v = plan::view(&dir, 30).unwrap();
    let states = |v: &Value| v["days"].as_array().unwrap().iter().map(|x| x["plans"][0]["state"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!((states(&v), v["running"][0]["symbol"].as_str(), v["totals"]["plans"].as_i64()), (vec!["waiting".into(), "renewed".into(), "bought".into()], Some("ABC"), Some(2)));
    // the prices were restated: the plan's no longer mean anything
    let half: stocks::ByCode = [("ABC".to_string(), vec![bar(d(12, 23), q(487.0, 500.0, 480.0, 495.0)), bar(d(12, 28), q(500.0, 505.0, 495.0, 500.0))])].into();
    assert_eq!(plan::settle(&c, &half, d(12, 28), &h).unwrap(), 1);
    assert_eq!(states(&plan::view(&dir, 30).unwrap())[2], "void");
}
