//! The recorders against made-up answers in the layout of the real ones, on a clock the test moves.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{FixedOffset, NaiveDate, TimeZone};
use dcore::clock::{date_iso, tau_years, Dt};
use dcore::model::Kind;
use dcore::Settings;
use quant::pricing::black_76_value;
use recorder::flow::{self, Chain, Line};
use recorder::jobs::{self, Ctx, Options};
use recorder::net::{Fetch, Reply};
use recorder::predlog::{self, Is, Move, Prediction};
use recorder::{calendar, closes, cues, db, quotes, views};
use serde_json::json;

fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

fn at(day: NaiveDate, h: u32, m: u32) -> Dt {
    FixedOffset::east_opt(19_800).unwrap().from_local_datetime(&day.and_hms_opt(h, m, 0).unwrap()).unwrap()
}

struct Tmp(PathBuf);

impl Tmp {
    fn new(tag: &str) -> Tmp {
        let p = std::env::temp_dir().join(format!("recorder-test-{tag}-{}", std::process::id()));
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

// ---- option flow --------------------------------------------------------------------------------------------------

/// A chain priced at a known volatility: 20% at the money, puts 4 points dearer 25-delta down, calls 1 point.
fn priced(day: NaiveDate, expiry: NaiveDate, spot: f64) -> Chain {
    let cfg = Settings::default();
    let tau = tau_years(&at(day, 15, 30), expiry, &cfg);
    let fwd = spot * (cfg.carry_rate * tau).exp() * 1.001; // the market's own forward, a little above the plain one
    let sd = 0.20 * tau.sqrt();
    let mut c = Chain { spot, fut_oi: 5000.0, fut_oi_chg: -100.0, ..Default::default() };
    for k in -30..=30 {
        let strike = 1000.0 + 10.0 * k as f64;
        let z = (strike / fwd).ln() / sd / 0.6745; // about 1 at the 25-delta strikes
        let iv = 0.20 + if z < 0.0 { 0.04 * z.abs() } else { 0.01 * z };
        for kind in [Kind::Upper, Kind::Lower] {
            let price = black_76_value(fwd, strike, tau, iv, cfg.carry_rate, kind);
            let oi = if (strike, kind) == (1100.0, Kind::Upper) || (strike, kind) == (950.0, Kind::Lower) { 900.0 } else { 100.0 };
            c.lines.push(Line { expiry, strike, kind, price, volume: if kind == Kind::Upper { 10.0 } else { 20.0 }, oi, oi_chg: 5.0 });
        }
    }
    c
}

#[test]
fn flow_figures_come_back_from_a_chain_of_known_volatility() {
    let (day, expiry) = (d(2026, 12, 21), d(2027, 1, 26));
    let f = flow::measure(day, &priced(day, expiry, 1000.0), &Settings::default());
    assert_eq!(f.iv_expiry, Some(expiry));
    assert!((f.atm_iv - 0.20).abs() < 0.002, "{}", f.atm_iv);
    assert!((f.skew() - 3.0).abs() < 0.6, "{}", f.skew());
    assert_eq!((f.call_wall, f.put_wall), (1100.0, 950.0));
    assert_eq!((f.call_oi, f.put_oi, f.call_oi_chg), (6900.0, 6900.0, 305.0));
    assert!((f.pcr_oi() - 1.0).abs() < 1e-9 && (f.pcr_vol() - 2.0).abs() < 1e-9);
    // an expiry four days away is not read for IV, and options nobody traded are not priced
    assert_eq!(flow::measure(d(2027, 1, 22), &priced(day, expiry, 1000.0), &Settings::default()).iv_expiry, None);
    let mut dead = priced(day, expiry, 1000.0);
    dead.lines.iter_mut().for_each(|l| l.volume = 0.0);
    assert!(flow::measure(day, &dead, &Settings::default()).atm_iv.is_nan());
}

const UDIFF: &str = "TradDt,BizDt,Sgmt,Src,FinInstrmTp,FinInstrmId,ISIN,TckrSymb,SctySrs,XpryDt,FininstrmActlXpryDt,StrkPric,OptnTp,FinInstrmNm,OpnPric,HghPric,LwPric,ClsPric,LastPric,PrvsClsgPric,UndrlygPric,SttlmPric,OpnIntrst,ChngInOpnIntrst,TtlTradgVol,TtlTrfVal,TtlNbOfTxsExctd,SsnId,NewBrdLotQty,Rmks,Rsvd1,Rsvd2,Rsvd3,Rsvd4";

fn udiff(day: NaiveDate, names: &[&str]) -> String {
    let expiry = d(2027, 1, 26);
    let mut out = format!("{UDIFF}\n");
    for n in names {
        out += &format!("{day},{day},FO,NSE,STF,1,,{n},,{expiry},{expiry},,,{n}FUT,1,1,1,1001,1,1,1000,1001,5000,-100,40,1,1,F1,500,,,,,\n");
        for l in priced(day, expiry, 1000.0).lines {
            let k = if l.kind == Kind::Upper { "CE" } else { "PE" };
            out += &format!(
                "{day},{day},FO,NSE,STO,1,,{n},,{expiry},{expiry},{:.2},{k},{n}{k},1,1,1,{:.4},1,1,1000,1,{},{},{},1,1,F1,500,,,,,\n",
                l.strike, l.price, l.oi, l.oi_chg, l.volume
            );
        }
    }
    out
}

/// A zip file of one stored member, as the exchange's downloads are (deflated there).
fn zip_of(name: &str, data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::DeflateEncoder::new(vec![], flate2::Compression::fast());
    e.write_all(data).unwrap();
    let body = e.finish().unwrap();
    let (u2, u4) = (|x: usize| (x as u16).to_le_bytes(), |x: usize| (x as u32).to_le_bytes());
    let mut crc = flate2::Crc::new();
    crc.update(data);
    let sum = crc.sum().to_le_bytes();
    let mut z = b"PK\x03\x04".to_vec();
    for part in [&u2(20)[..], &u2(0), &u2(8), &u4(0), &sum, &u4(body.len()), &u4(data.len()), &u2(name.len()), &u2(0), name.as_bytes(), &body] {
        z.extend_from_slice(part);
    }
    let start = z.len();
    z.extend_from_slice(b"PK\x01\x02");
    for part in [&u2(20)[..], &u2(20), &u2(0), &u2(8), &u4(0), &sum, &u4(body.len()), &u4(data.len()), &u2(name.len()), &u2(0), &u2(0), &u2(0), &u2(0), &u4(0), &u4(0), name.as_bytes()] {
        z.extend_from_slice(part);
    }
    let size = z.len() - start;
    z.extend_from_slice(b"PK\x05\x06");
    for part in [&u2(0)[..], &u2(0), &u2(1), &u2(1), &u4(size), &u4(start), &u2(0)] {
        z.extend_from_slice(part);
    }
    z
}

#[test]
fn the_exchange_file_is_read_and_another_days_is_refused() {
    let day = d(2026, 12, 21);
    let text = udiff(day, &["TCS", "M&M"]);
    for raw in [text.clone().into_bytes(), zip_of("BhavCopy.csv", text.as_bytes())] {
        let m = flow::read_bhavcopy(&raw, day).unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!((m["M&M"].spot, m["M&M"].fut_oi, m["M&M"].fut_oi_chg, m["M&M"].lines.len()), (1000.0, 5000.0, -100.0, 122));
        assert!((flow::measure(day, &m["TCS"], &Settings::default()).atm_iv - 0.2).abs() < 0.002);
    }
    assert!(flow::read_bhavcopy(text.as_bytes(), d(2026, 12, 22)).unwrap_err().contains("not 2026-12-22"));
    assert!(flow::read_bhavcopy(b"<html>Access Denied</html>", day).is_err());
}

#[test]
fn a_broker_chain_uses_the_middle_price_and_never_replaces_the_exchange() {
    let e = d(2027, 1, 26);
    let body = json!({"status": "success", "data": {"underlying_ltp": 1000.0, "strikes": {
        "1000.000000": {"ce": {"last_price": 30.0, "top_bid_price": 28.0, "top_ask_price": 29.0, "oi": 500, "previous_oi": 400, "volume": 9},
                         "pe": {"last_price": 20.0, "top_bid_price": 0, "top_ask_price": 29.0, "oi": 700, "previous_oi": 800}},
        "1010.000000": {"ce": {"last_price": 21.5}, "pe": null}}}});
    let mut c = Chain::default();
    assert_eq!(flow::add_broker_chain(&mut c, body.to_string().as_bytes(), e).unwrap(), 3);
    assert_eq!((c.lines[0].price, c.lines[0].oi_chg, c.lines[1].price, c.lines[1].oi_chg), (28.5, 100.0, 20.0, -100.0));
    assert!(c.lines[2].oi_chg.is_nan(), "no earlier figure is not a change of zero");
    let t = Tmp::new("flow-save");
    let conn = db::open(&t.0).unwrap();
    let (day, cfg) = (d(2026, 12, 21), Settings::default());
    let saved = || conn.query_row("SELECT source, spot FROM flow_days", [], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))).unwrap();
    let nse = flow::measure(day, &priced(day, e, 1000.0), &cfg);
    let broker = flow::Flow { spot: 990.0, ..nse.clone() };
    for (src, x, want) in [("broker", &broker, 990.0), ("nse", &nse, 1000.0), ("broker", &broker, 1000.0)] {
        flow::save(&conn, day, "TCS", src, x, &at(day, 19, 45)).unwrap();
        assert_eq!(saved().1, want);
    }
    assert_eq!(saved().0, "nse");
}

#[test]
fn iv_rank_needs_a_month_and_looks_back_a_year() {
    assert_eq!(flow::iv_rank(&[0.2; 19]), None);
    let up: Vec<f64> = (1..=30).map(|x| x as f64 / 100.0).collect();
    assert_eq!(flow::iv_rank(&up), Some((100.0, 100.0, 30)));
    let mut old = vec![9.0; 100]; // more than a year ago
    old.extend((0..252).map(|x| 0.1 + (x % 11) as f64 / 100.0));
    let (rank, below, n) = flow::iv_rank(&old).unwrap();
    assert!(n == 252 && (rank - 90.0).abs() < 0.2 && (70.0..95.0).contains(&below), "{rank} {below}");
}

/// The rows of 12 Nov 2026 as NSE published them.
const PARTICIPANTS: &str = "\"Participant wise Open Interest (no. of contracts) in Equity Derivatives as on Nov 12, 2026\",,,,,,,,,,,,,,\nClient Type,Future Index Long,Future Index Short,Future Stock Long,Future Stock Short       ,Option Index Call Long,Option Index Put Long,Option Index Call Short,Option Index Put Short,Option Stock Call Long,Option Stock Put Long,Option Stock Call Short,Option Stock Put Short,Total Long Contracts      ,Total Short Contracts\nClient,1,2,3,4,5,6,7,8,9,10,11,12,45,33\nDII,54372,27224,344641,4302204,2661,107306,1600,1200,2741,40248,442624,32571,551969,4807423\nFII,70744,120463,3576742,2551402,774429,1097979,982538,719084,330725,416801,446804,328820,6267420,5149111\nPro,1,2,3,4,5,6,7,8,9,10,11,12,45,33\nTOTAL,1,2,3,4,5,6,7,8,9,10,11,12,45,33\n";

#[test]
fn participant_positions() {
    let (day, rows) = flow::read_participants(PARTICIPANTS).unwrap();
    assert_eq!((day, rows.len()), (d(2026, 11, 12), 4));
    assert_eq!((rows[2].0.as_str(), rows[2].1[0], rows[2].1[11]), ("FII", 70744.0, 328820.0));
    assert!(flow::read_participants("<html>").is_err());
    assert!(flow::read_participants(&PARTICIPANTS.replace("FII,70744", "FII,n/a")).is_err());
}

// ---- cues, ban list, results ---------------------------------------------------------------------------------------

#[test]
fn cues_from_each_source() {
    let g = cues::parse_gift(&json!({"giftnifty": {"LASTPRICE": 23781, "DAYCHANGE": "8.50", "PERCHANGE": " 0.04", "TIMESTMP": "04-Feb-2025 19:43"}})).unwrap();
    assert_eq!((g.value, g.change_pct, g.as_of.as_deref()), (23781.0, Some(0.04), Some("2025-02-04T19:43+05:30")));
    assert!(cues::parse_gift(&json!({"giftnifty": {"LASTPRICE": "-"}})).is_err());
    // Friday's close read on Saturday: the change is from Thursday's close, not from Friday's own bar
    let t = |day: i64| 1_766_000_000 / 86_400 * 86_400 + day * 86_400 + 14 * 3600 + 1800;
    let y = json!({"chart": {"result": [{"meta": {"regularMarketPrice": 102.0, "regularMarketTime": t(3) + 23_400, "gmtoffset": -18_000},
        "timestamp": [t(1), t(2), t(3)], "indicators": {"quote": [{"close": [99.0, 100.0, 102.0]}]}}]}});
    let c = cues::parse_yahoo("spx", y.to_string().as_bytes()).unwrap();
    assert_eq!((c.value, c.change_pct), (102.0, Some(2.0)));
    let s = cues::parse_stooq("brent", "Symbol,Date,Time,Open,High,Low,Close,Volume\nCB.F,2026-12-22,04:10:00,70,71,69,70.5,\n").unwrap();
    assert_eq!((s.value, s.as_of.as_deref()), (70.5, Some("2026-12-22")));
    assert!(cues::parse_stooq("brent", "Symbol,Date,Time,Open,High,Low,Close,Volume\nCB.F,N/D,N/D,N/D,N/D,N/D,N/D,N/D\n").is_err());
}

#[test]
fn gift_nifty_is_measured_from_its_own_price_at_the_close() {
    let t = Tmp::new("gift");
    let c = db::open(&t.0).unwrap();
    let cue = |v: f64| [cues::Cue { name: cues::GIFT.into(), value: v, change_pct: None, as_of: None, source: "nse" }];
    for (day, h, m, v) in [(21, 8, 45, 25900.0), (21, 15, 31, 26000.0), (22, 8, 0, 26100.0), (22, 8, 45, 26130.0)] {
        cues::save(&c, &at(d(2026, 12, day), h, m), &cue(v)).unwrap();
    }
    let v = views::overnight(&t.0, &Settings::default(), &at(d(2026, 12, 22), 8, 50)).unwrap();
    assert_eq!((v["cues"][0]["value"].as_f64(), v["gift_since_close"]["pct"].as_f64()), (Some(26130.0), Some(0.5)));
    // the evening reading is tomorrow's starting point, not today's cue
    let v = views::overnight(&t.0, &Settings::default(), &at(d(2026, 12, 21), 16, 0)).unwrap();
    assert_eq!((v["day"].as_str(), v["cues"][0]["value"].as_f64()), (Some("2026-12-21"), Some(25900.0)));
}

#[test]
fn the_ban_list_knows_its_day() {
    // the file of 22 Dec 2026 as NSE published it
    let (day, v) = calendar::parse_ban("Securities in Ban For Trade Date 22-DEC-2026:\n1,AMBUJACEM\n2,BANDHANBNK\n3,KAYNES\n4,MANAPPURAM\n5,SAIL\n").unwrap();
    assert_eq!((day, v.len(), v[4].as_str()), (d(2026, 12, 22), 5, "SAIL"));
    assert_eq!(calendar::parse_ban("Securities in Ban For Trade Date 23-DEC-2026: NIL").unwrap(), (d(2026, 12, 23), vec![]));
    assert!(calendar::parse_ban("<html>Access Denied</html>").is_err());
    let t = Tmp::new("ban");
    let mut c = db::open(&t.0).unwrap();
    calendar::save_ban(&mut c, d(2026, 12, 23), &[], &at(d(2026, 12, 22), 20, 0)).unwrap();
    // nothing banned and not known are different answers
    assert_eq!((calendar::banned(&c, d(2026, 12, 23)), calendar::banned(&c, d(2026, 12, 24))), (Some(vec![]), None));
}

#[test]
fn results_dates_from_three_sources() {
    let known: BTreeSet<String> = ["TCS", "INFY", "M&M", "ALOKTEXT"].iter().map(|s| s.to_string()).collect();
    let bse = HashMap::from([("532540".to_string(), "TCS".to_string())]);
    let body = json!([{"scrip_Code": "532540", "short_name": "TCS LTD", "meeting_date": "09 Jan 2027"},
                      {"scrip_Code": 521070, "short_name": "ALOKTEXT", "meeting_date": "23 Oct 2026"},
                      {"scrip_Code": "1", "short_name": "NOBODY", "meeting_date": "09 Jan 2027"}]);
    let got = calendar::parse_bse_results(body.to_string().as_bytes(), &bse, &known).unwrap();
    assert_eq!(got.iter().map(|m| (m.symbol.as_str(), m.day)).collect::<Vec<_>>(), [("TCS", d(2027, 1, 9)), ("ALOKTEXT", d(2026, 10, 23))]);
    let nse = json!([{"symbol": "INFY", "purpose": "Financial Results/Dividend", "date": "14-Jan-2027"}, {"symbol": "TCS", "purpose": "Fund Raising", "date": "14-Jan-2027"}]);
    assert_eq!(calendar::parse_nse_events(&nse, &known).unwrap().len(), 1);
    // whatever separates the fields; a line that goes on in the next one is not another meeting
    for sep in ["|", ",", "\t", ";"] {
        let txt = ["MAHINDRA & MAHINDRA", "M&M", "15-Jan-2027", "To consider Financial Results\nand other business"].join(sep) + "\n" + &["TCS", "TCS", "15-Jan-2027", "Buyback"].join(sep);
        let v = calendar::parse_board_meetings(&txt, &known);
        assert_eq!(v.iter().map(|m| (m.symbol.as_str(), m.day)).collect::<Vec<_>>(), [("M&M", d(2027, 1, 15))], "{sep:?}");
    }
    // a date that a source no longer names was moved
    let t = Tmp::new("results");
    let mut c = db::open(&t.0).unwrap();
    let m = |s: &str, day| calendar::Meeting { symbol: s.into(), day, purpose: "Results".into() };
    calendar::save_results(&mut c, "bse", &[m("TCS", d(2027, 1, 9)), m("INFY", d(2027, 1, 12))], &at(d(2026, 12, 21), 20, 0), true).unwrap();
    calendar::save_results(&mut c, "nse", &[m("INFY", d(2027, 1, 12))], &at(d(2026, 12, 21), 20, 0), true).unwrap();
    calendar::save_results(&mut c, "bse", &[m("TCS", d(2027, 1, 16)), m("INFY", d(2027, 1, 12))], &at(d(2026, 12, 22), 20, 0), true).unwrap();
    let up = calendar::upcoming(&c, d(2026, 12, 22), d(2027, 2, 1));
    assert_eq!(up, vec![("INFY".into(), d(2027, 1, 12), vec!["bse".into(), "nse".into()]), ("TCS".into(), d(2027, 1, 16), vec!["bse".into()])]);
}

// ---- the prediction log --------------------------------------------------------------------------------------------------

#[test]
fn the_first_prediction_stands_and_is_scored_once() {
    let t = Tmp::new("log");
    let c = predlog::open(&t.0).unwrap();
    let mut p = Prediction::new("2026-12-21", "gap", "NIFTY", "gap_pct", Is::Number, 0.30);
    (p.lo, p.hi, p.band, p.baseline) = (-0.5, 0.9, 0.9, 0.0);
    assert!(predlog::log(&c, &p).unwrap());
    p.value = 0.55; // "improved" afterwards
    assert!(!predlog::log(&c, &p).unwrap());
    let o = predlog::open_ones(&c, "1", &[]).unwrap().remove(0);
    predlog::score(&c, &o, 1.0, None, "2026-12-22T16:10:00+05:30").unwrap();
    predlog::score(&c, &o, 5.0, None, "2026-12-23T16:10:00+05:30").unwrap();
    let r = &predlog::rows(&c, &Default::default(), None, 10).unwrap()[0];
    assert_eq!((r["value"].as_f64(), r["actual"].as_f64(), r["error"].as_f64(), r["inside"].as_bool(), r["baseline_error"].as_f64()), (Some(0.3), Some(1.0), Some(-0.7), Some(false), Some(-1.0)));
    let s = &predlog::summary(&c, &Default::default()).unwrap()[0]["scored"];
    assert_eq!((s["mae"].as_f64(), s["baseline_mae"].as_f64(), s["skill"].as_f64(), s["in_range"].as_f64()), (Some(0.7), Some(1.0), Some(0.3), Some(0.0)));
}

#[test]
fn stock_predictions_are_scored_across_a_split_and_not_on_missing_days() {
    let days = [
        Move { day: "2026-12-22".into(), high: 4.0, low: -1.0, close: 2.0 },
        Move { day: "2026-12-23".into(), high: 1.0, low: -6.0, close: -5.0 }, // the exchange's previous close is the split one
        Move { day: "2026-12-24".into(), high: 3.0, low: 0.0, close: 3.0 },
    ];
    let end = (1.02f64 * 0.95 * 1.03 - 1.0) * 100.0;
    let got = |t: &str, level: f64| predlog::move_outcome(t, level, &days).unwrap();
    assert!((got("move_pct", f64::NAN) - end).abs() < 1e-9);
    assert!((got("max_up_pct", f64::NAN) - 4.0).abs() < 1e-9 && (got("max_down_pct", f64::NAN) - (1.02 * 0.94 - 1.0) * 100.0).abs() < 1e-9);
    assert_eq!((got("up_chance", 0.0), got("up_chance", 2.0), got("touch_up_chance", 4.0), got("touch_down_chance", -5.0)), (0.0, 0.0, 1.0, 0.0));
    let t = Tmp::new("moves");
    let c = predlog::open(&t.0).unwrap();
    for (day, k) in [("2026-12-21", 1), ("2026-12-21", 3), ("2026-12-21", 4), ("2026-12-18", 1)] {
        let line = json!({"day": day, "made_at": format!("{day}T16:30:00+05:30"), "model": "stock_day", "instrument": "TCS", "target": "up_chance", "kind": "chance",
                          "value": 0.7, "level": 0.5, "sessions": k});
        assert!(predlog::log(&c, &Prediction::from_json(&line).unwrap()).unwrap());
    }
    // 21 Dec was not recorded: the prediction of the 18th must not be scored on the 22nd
    let (scored, lost) = predlog::score_moves(&c, "TCS", &days, "2026-12-24", Some(&Default::default()), "x").unwrap();
    assert_eq!((scored, lost), (2, 1));
    assert_eq!(c.query_row("SELECT group_concat(actual) FROM predictions WHERE status = 'scored'", [], |r| r.get::<_, String>(0)).unwrap(), "1.0,0.0");
    assert_eq!(predlog::open_ones(&c, "1", &[]).unwrap().len(), 1);
    for bad in [json!({"day": "21-12-2026", "model": "m", "instrument": "X", "target": "t", "value": 1, "made_at": "x"}),
                json!({"day": "2026-12-21", "model": "m", "instrument": "X", "target": "t", "kind": "chance", "value": 70, "made_at": "x"}),
                json!({"day": "2026-12-21", "model": "m", "instrument": "X", "target": "t", "made_at": "x"})] {
        assert!(Prediction::from_json(&bad).is_err(), "{bad}");
    }
}

// ---- whole jobs ------------------------------------------------------------------------------------------------------------

/// Three stocks and the indices at the broker, the exchange's files, on a clock that only sleeping moves.
struct Sites {
    now: Cell<i64>,
    calls: RefCell<Vec<(i64, String)>>,
    /// refuse a call whose address holds this
    refuse: RefCell<Vec<(&'static str, u16)>>,
    nse_out: Cell<bool>,
}

const DAY: (i32, u32, u32) = (2026, 12, 21);
const NAMES: [&str; 3] = ["TCS", "M&M", "360ONE"];

impl Sites {
    fn at(h: u32, m: u32) -> Sites {
        Sites { now: Cell::new(at(d(DAY.0, DAY.1, DAY.2), h, m).timestamp_millis()), calls: Default::default(), refuse: Default::default(), nse_out: Cell::new(false) }
    }
    fn clock(&self) -> Dt {
        dcore::clock::from_timestamp(self.now.get() as f64 / 1000.0, &Settings::default())
    }
    fn count(&self, part: &str) -> usize {
        self.calls.borrow().iter().filter(|c| c.1.contains(part)).count()
    }
}

impl Fetch for Sites {
    fn get(&self, url: &str, headers: &[(&str, &str)], _t: f64) -> Result<Reply, String> {
        self.calls.borrow_mut().push((self.now.get(), url.to_string()));
        if let Some(r) = self.refuse.borrow().iter().find(|r| url.contains(r.0)) {
            return Ok(Reply { status: r.1, retry_after: Some(7.0), ..Default::default() });
        }
        let today = self.clock().date_naive();
        if url.contains("api.indstocks.com") {
            assert_eq!(headers[0], ("Authorization", "a-token"));
        } else {
            assert!(headers.iter().all(|h| h.0 != "Authorization"), "the broker's token went to {url}");
        }
        if url.contains("instruments?source=equity") {
            let mut t = "EXCH,SEGMENT,SECURITY_ID,TRADING_SYMBOL,SYMBOL_NAME,ISIN\n".to_string();
            for (i, n) in NAMES.iter().enumerate() {
                t += &format!("NSE,E,{},{n}-EQ,{n} LTD,INE{i}\nBSE,E,{},{n},{n} LTD,INE{i}\n", 100 + i, 500100 + i);
            }
            return Ok(Reply::ok(t + &"NSE,E,9999,FILLER,FILLER,X\n".repeat(60)));
        }
        if url.contains("instruments?source=fno") {
            let mut t = "EXCH,SEGMENT,SECURITY_ID,INSTRUMENT_NAME,EXPIRY_CODE,TRADING_SYMBOL,STRIKE_PRICE,OPTION_TYPE,LOT_SIZE\n".to_string();
            for (i, n) in NAMES.iter().enumerate() {
                for (e, exp) in [d(2026, 12, 29), d(2027, 1, 26)].iter().enumerate() {
                    for k in 0..21 {
                        for (j, o) in ["CE", "PE"].iter().enumerate() {
                            t += &format!("NSE,D,{},OPTSTK,{exp},{n}-{exp}-{}-{o},{},{o},500\n", 10_000 * (i + 1) + 1000 * e + 2 * k + j, 900 + 10 * k, 900 + 10 * k);
                        }
                    }
                }
            }
            t += "NSE,D,77001,OPTIDX,2026-12-22,NIFTY-2026-12-22-26000-CE,26000,CE,65\nNSE,D,77002,OPTIDX,2026-12-29,NIFTY-2026-12-29-26000-CE,26000,CE,65\n";
            return Ok(Reply::ok(t));
        }
        if let Some((_, codes)) = url.split_once("scrip-codes=") {
            let mut data = serde_json::Map::new();
            for c in codes.split(',') {
                let id: usize = c[4..].parse().unwrap();
                let v = if c.starts_with("NSE_") {
                    json!({"live_price": 1003.0, "day_open": 1000.0, "day_high": 1010.0, "day_low": 990.0, "prev_close": 1001.0, "volume": 5})
                } else {
                    // only calls have an offer
                    let sell = if id % 2 == 0 { json!({"quantity": 500, "price": 20.4}) } else { json!({"quantity": 0, "price": 0}) };
                    json!({"live_price": 20.0, "volume": 1000, "open_interest": 2000, "market_depth": {c[4..].to_string(): {"depth": [{"buy": {"quantity": 1000, "price": 19.6}, "sell": sell}]}}})
                };
                data.insert(c.into(), v);
            }
            return Ok(Reply::ok(json!({"status": "success", "data": data}).to_string()));
        }
        if url.contains("/market/option-chain") {
            let e = dcore::clock::parse_date(&url.split("expiry=").nth(1).unwrap()[..10]).unwrap();
            let mut s = serde_json::Map::new();
            for l in priced(today, e, 1000.0).lines {
                let leg = json!({"last_price": l.price, "oi": l.oi, "previous_oi": l.oi - 5.0, "volume": l.volume});
                s.entry(format!("{:.6}", l.strike)).or_insert(json!({})).as_object_mut().unwrap().insert(if l.kind == Kind::Upper { "ce" } else { "pe" }.into(), leg);
            }
            return Ok(Reply::ok(json!({"data": {"underlying_ltp": 1000.0, "strikes": s}}).to_string()));
        }
        let in_name = |f: &str| url.split(['_', '.']).find_map(|p| NaiveDate::parse_from_str(p, f).ok().filter(|_| p.len() == 8));
        if url.contains("BhavCopy_NSE_FO") {
            let day = in_name("%Y%m%d").unwrap();
            if day == today && !self.nse_out.get() {
                return Ok(Reply { status: 404, ..Default::default() });
            }
            return Ok(Reply::ok(zip_of("x.csv", udiff(day, &["TCS", "M&M", "NIFTY"]).as_bytes())));
        }
        if url.contains("BhavCopy_BSE_FO") {
            return Ok(Reply::ok(udiff(in_name("%Y%m%d").unwrap(), &["BSX"])));
        }
        if url.contains("fao_participant_oi_") {
            let day = in_name("%d%m%Y").unwrap();
            if day == today && !self.nse_out.get() {
                return Ok(Reply { status: 404, ..Default::default() });
            }
            return Ok(Reply::ok(PARTICIPANTS.replace("Nov 12, 2026", &day.format("%b %d, %Y").to_string())));
        }
        Ok(Reply { status: 404, ..Default::default() })
    }
    fn used(&self) -> (u64, u64) {
        (self.calls.borrow().len() as u64, 1)
    }
}

/// Runs a job at the sites' time in `dir`, whose desk is signed in to the broker.
fn run(job: &str, s: &Sites, dir: &Path, o: Options) -> Result<String, String> {
    static ONCE: std::sync::Once = std::sync::Once::new();
    let secrets = std::env::temp_dir().join(format!("recorder-test-secrets-{}", std::process::id()));
    ONCE.call_once(|| {
        std::fs::create_dir_all(secrets.join("brokers")).unwrap();
        std::env::set_var(dcore::private_files::SECRETS_DIR_ENV, &secrets);
        let set = at(d(DAY.0, DAY.1, DAY.2), 8, 30).to_rfc3339();
        let b = json!({"broker": "indstocks", "credentials": {"token": "a-token"}, "token_set_at": set});
        std::fs::write(secrets.join("brokers/desk.broker.json"), b.to_string()).unwrap();
    });
    let cfg = Settings::default();
    let clock = || s.clock();
    let sleep = |x: f64| s.now.set(s.now.get() + (x * 1000.0).ceil() as i64);
    let c = Ctx { cfg: &cfg, o: Options { desk_db: dir.join("desk.db").to_string_lossy().into_owned(), ..o }, f: s, clock: &clock, sleep: &sleep };
    jobs::run(job, &c)
}

#[test]
fn a_day_of_quotes() {
    let t = Tmp::new("quotes");
    let s = Sites::at(9, 14);
    let said = run("quotes", &s, &t.0, Options::default()).unwrap();
    assert!(said.starts_with("quotes: ok. 75 rounds"), "{said}");
    assert_eq!(s.clock().format("%H:%M").to_string(), "15:31");
    // a round is one call for the prices and one for up to 400 contracts, on time, never two within the pace
    let quotes_calls: Vec<i64> = s.calls.borrow().iter().filter(|c| c.1.contains("/quotes/")).map(|c| c.0).collect();
    assert_eq!(quotes_calls.len(), 75 * 2 + 1);
    assert!(quotes_calls.windows(2).all(|w| w[1] - w[0] >= 1500));
    let first = dcore::clock::from_timestamp(quotes_calls[0] as f64 / 1000.0, &Settings::default());
    assert!(first >= at(d(DAY.0, DAY.1, DAY.2), 9, 15) && first < at(d(DAY.0, DAY.1, DAY.2), 9, 17));
    // near-the-money strikes: five each side of the nearest, of the nearest expiry alone until its last week
    let dir = db::folder(&t.0.join("desk.db").to_string_lossy());
    let gz = std::fs::File::open(quotes::day_file(&dir, d(DAY.0, DAY.1, DAY.2)).with_extension("csv.gz")).unwrap();
    let text = std::io::read_to_string(flate2::read::GzDecoder::new(gz)).unwrap();
    let per_round = text.lines().count() - 1;
    assert_eq!(per_round, 75 * 3 * 22);
    assert!(text.lines().any(|l| l.starts_with("09:15,360ONE,2026-12-29,1000,CE,1003,20,19.6,20.4,1000,500,1000,2000")), "{}", text.lines().nth(1).unwrap());
    let v = views::quote_costs(&dir, None, 5).unwrap();
    let one = &v["stocks"][0];
    assert_eq!((v["stocks"].as_array().unwrap().len(), one["quoted_pct"].as_f64(), one["atm_spread_pct"].as_f64(), one["cost_per_lot"].as_f64()), (3, Some(50.0), Some(4.0), Some(400.0)));
    let c = db::open(&dir).unwrap();
    let day: (i64, f64, f64) = c.query_row("SELECT COUNT(*), MAX(close), MAX(prev_close) FROM stock_days", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    assert_eq!(day, (3, 1003.0, 1001.0));
    // the timer's second start after the close is no failure, and the day's run stays the last good one
    for job in ["quotes", "stock_algo"] {
        assert_eq!(run(job, &s, &t.0, Options::default()).unwrap(), format!("{job}: idle. the session is over"));
    }
}

#[test]
fn a_refused_token_or_limit_costs_rounds_not_the_day() {
    let t = Tmp::new("refused");
    let s = Sites::at(15, 14);
    s.refuse.borrow_mut().push(("/quotes/full", 429));
    let e = run("quotes", &s, &t.0, Options::default()).unwrap_err();
    assert!(e.contains("rounds missed: the broker said too many requests"), "{e}");
    // one refusal ends the round, with no second try within it (the last call is for the stocks' own day)
    assert_eq!((s.count("/quotes/full"), s.count("/quotes/ltp")), (3 + 1, 0));
    let v = views::status(&db::folder(&t.0.join("desk.db").to_string_lossy())).unwrap();
    assert_eq!((v["jobs"][0]["status"].as_str(), v["jobs"][0]["last_good"].is_null()), (Some("failed"), true));
}

#[test]
fn flow_from_the_broker_in_the_afternoon_and_the_exchange_in_the_evening() {
    let t = Tmp::new("flow-job");
    let dir = db::folder(&t.0.join("desk.db").to_string_lossy());
    let s = Sites::at(15, 40);
    let said = run("flow", &s, &t.0, Options { backfill: 30, ..Default::default() }).unwrap();
    assert!(said.contains("underlyings from the broker"), "{said}");
    let day = date_iso(d(DAY.0, DAY.1, DAY.2));
    let c = db::open(&dir).unwrap();
    let src = |sym: &str| c.query_row("SELECT source FROM flow_days WHERE day = ? AND symbol = ?", [&day, sym], |r| r.get::<_, String>(0)).ok();
    assert_eq!((src("TCS").as_deref(), src("NIFTY").as_deref(), src("SENSEX")), (Some("broker"), Some("broker"), None));
    // the past days are there from the first run, so the IV rank is as well
    let v = views::flows(&dir, Some("tcs"), 40).unwrap();
    assert!(v["days"].as_array().unwrap().len() == 30 && v["days"][0]["iv_days"] == 30, "{}", v["days"][0]);
    // Nifty's expiry the next day is too close for IV: its second one is read as well
    assert_eq!(s.calls.borrow().iter().filter(|c| c.1.contains("segment=INDEX")).count(), 2);
    let asked = s.count("BhavCopy_NSE");
    s.nse_out.set(true);
    s.now.set(at(d(DAY.0, DAY.1, DAY.2), 19, 45).timestamp_millis());
    let said = run("flow", &s, &t.0, Options::default()).unwrap();
    assert!(said.contains("3 underlyings from NSE") || said.contains("4 underlyings from NSE"), "{said}");
    assert_eq!((src("TCS").as_deref(), src("SENSEX").as_deref(), s.count("BhavCopy_NSE")), (Some("nse"), Some("nse"), asked + 1));
    assert_eq!(views::participant_days(&dir, 1).unwrap()["days"][0]["who"]["fii"]["fut_index_net"], json!(70744.0 - 120463.0));
    // all there: nothing is asked again
    let n = s.calls.borrow().len();
    assert!(run("flow", &s, &t.0, Options::default()).unwrap().contains("idle"));
    assert_eq!(s.calls.borrow().len(), n);
}

#[test]
fn a_closed_day_asks_nobody() {
    let t = Tmp::new("closed");
    let s = Sites::at(9, 14);
    s.now.set(at(d(2026, 12, 20), 9, 14).timestamp_millis()); // a Sunday
    for job in ["quotes", "cues"] {
        assert!(run(job, &s, &t.0, Options::default()).unwrap().contains("no session today"));
    }
    assert!(s.calls.borrow().is_empty());
}

// ---- the overseas closes for BTST v2 -------------------------------------------------------------------------------

/// Yahoo's daily bars: (day, close) at the exchange's opening time, and the session it names as the current one.
fn bars(offset: i64, open: i64, end: i64, days: &[(NaiveDate, Option<f64>)], session: NaiveDate) -> String {
    let at = |d: NaiveDate, s: i64| d.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp() + s - offset;
    json!({"chart": {"result": [{
        "meta": {"gmtoffset": offset, "currentTradingPeriod": {"regular": {"start": at(session, open), "end": at(session, end)}}},
        "timestamp": days.iter().map(|x| at(x.0, open)).collect::<Vec<_>>(),
        "indicators": {"quote": [{"close": days.iter().map(|x| x.1).collect::<Vec<_>>()}]}}]}})
    .to_string()
}

#[test]
fn only_finished_sessions_count_as_closes() {
    let (mon, tue, wed) = (d(2026, 12, 21), d(2026, 12, 22), d(2026, 12, 23));
    let ny = |session, days: &[(NaiveDate, Option<f64>)]| bars(-18_000, 34_200, 57_600, days, session); // 9:30 to 16:00 in New York
    let days = [(mon, Some(7000.0)), (tue, Some(7070.123_456))];
    let read = |body: String, now: Dt| closes::parse(body.as_bytes(), now.timestamp()).unwrap().into_iter().map(|x| x.0).collect::<Vec<_>>();
    // Tuesday's session: running at 22:00 IST, over at 02:30 IST on Wednesday, taken a quarter of an hour later
    assert_eq!(read(ny(tue, &days), at(tue, 22, 0)), ["2026-12-21"]);
    assert_eq!(read(ny(tue, &days), at(wed, 2, 35)), ["2026-12-21"]);
    assert_eq!(read(ny(tue, &days), at(wed, 7, 45)), ["2026-12-21", "2026-12-22"]);
    // the source already names Wednesday's session as the current one, before it has begun
    assert_eq!(read(ny(wed, &days), at(wed, 7, 45)), ["2026-12-21", "2026-12-22"]);
    // a day without a close is left out, and prices are kept to four decimals
    assert_eq!(closes::parse(ny(wed, &[(mon, None), (tue, Some(7070.123_456))]).as_bytes(), at(wed, 7, 45).timestamp()).unwrap(), [("2026-12-22".to_string(), 7070.1235)]);
    // Tokyo: 9:00 to 15:30, which is 12:00 IST
    let tokyo = bars(32_400, 32_400, 55_800, &[(mon, Some(60_000.0)), (tue, Some(61_000.0))], tue);
    assert_eq!(read(tokyo.clone(), at(tue, 11, 50)), ["2026-12-21"]);
    assert_eq!(read(tokyo, at(tue, 12, 20)), ["2026-12-21", "2026-12-22"]);
    assert!(closes::parse(b"<html>", 0).is_err() && closes::parse(b"{\"chart\":{\"result\":null}}", 0).is_err());
}

/// Yahoo with three of the four markets, and a fourth that does not answer.
struct Yahoo {
    spx: f64,
    nikkei: bool,
}

impl Fetch for Yahoo {
    fn get(&self, url: &str, _h: &[(&str, &str)], _t: f64) -> Result<Reply, String> {
        assert!(url.contains("finance.yahoo.com/v8/finance/chart/%5E"), "{url}");
        let days = |x: f64| [(d(2026, 12, 23), Some(x)), (d(2026, 12, 24), Some(x * 1.01))];
        let ny = |x: f64| Ok(Reply::ok(bars(-18_000, 34_200, 46_800, &days(x), d(2026, 12, 24)))); // a half day
        match url {
            u if u.contains("GSPC") => ny(self.spx),
            u if u.contains("NDX") => ny(26_000.0),
            u if u.contains("VIX") => ny(18.0),
            _ if self.nikkei => Ok(Reply::ok(bars(32_400, 32_400, 55_800, &[(d(2026, 12, 25), Some(60_000.0)), (d(2026, 12, 28), Some(61_200.0))], d(2026, 12, 28)))),
            _ => Ok(Reply { status: 429, ..Default::default() }),
        }
    }
    fn used(&self) -> (u64, u64) {
        (0, 0)
    }
}

#[test]
fn the_closes_job_adds_to_its_file_and_keeps_what_it_had() {
    let t = Tmp::new("closes");
    let mon = d(2026, 12, 28);
    let go = |f: &Yahoo, now: Dt| {
        let (cfg, clock) = (Settings::default(), move || now);
        let c = Ctx { cfg: &cfg, o: Options { desk_db: t.0.join("desk.db").to_string_lossy().into(), ..Default::default() }, f, clock: &clock, sleep: &|_| {} };
        jobs::run("closes", &c)
    };
    // Monday 7:45: New York's last session was Thursday's half day; Tokyo does not answer
    let said = go(&Yahoo { spx: 7000.0, nikkei: false }, at(mon, 7, 45)).unwrap();
    assert!(said.contains("partly") && said.contains("S&P 500 to 2026-12-24") && said.contains("Nikkei 225: Yahoo HTTP 429"), "{said}");
    let shared = t.0.join("shared");
    assert_eq!(std::fs::read_to_string(shared.join("world_closes.csv")).unwrap(), "day,spx,ndx,us_vix,nikkei\n2026-12-23,7000,26000,18,\n2026-12-24,7070,26260,18.18,\n");
    // 12:20: Tokyo has closed too, and the desk reads both beside the packaged days
    assert!(go(&Yahoo { spx: 7001.0, nikkei: true }, at(mon, 12, 20)).unwrap().contains("ok."));
    let rows = dcore::trained::global_daily_with(&shared);
    let get = |day: &str, k: &str| rows.iter().find(|r| r.0 == day).and_then(|r| r.1.iter().find(|x| x.0 == k)?.1);
    assert_eq!((get("2026-12-23", "spx"), get("2026-12-28", "nikkei"), get("2026-12-28", "spx")), (Some(7001.0), Some(61_200.0), None));
    assert!(get("2026-12-09", "spx").is_some());
}
