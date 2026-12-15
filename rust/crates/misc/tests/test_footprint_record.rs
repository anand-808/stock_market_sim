//! Footprint recording: closed one-minute bars go to a day file, come back after a restart, and older days
//! are gzipped.

use chrono::{FixedOffset, NaiveDate, TimeZone};
use dcore::pyrand::PyRandom;
use misc::footprint::*;
use serde_json::Value;
use std::io::Read;
use std::path::PathBuf;

fn ist() -> FixedOffset {
    FixedOffset::east_opt(5 * 3600 + 1800).unwrap()
}

fn day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 15).unwrap()
}

/// Seconds after 9:15 IST on the test day.
fn at(secs: i64) -> Stamp {
    Stamp::aware(&ist().from_local_datetime(&day().and_hms_opt(9, 15, 0).unwrap()).unwrap()).add_micros(secs * 1_000_000)
}

fn tmp_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("fp-rec-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn lines(dir: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(day_file(dir, day()))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// Three minutes of ticks on two instruments: X trades every minute, Y only in the first.
fn feed(book: &FootprintBook) {
    book.add_tick("X", at(0), Some(100.0), Some(99.95), Some(100.05), Some(1000.0), "NIFTY FUT");
    book.add_tick("X", at(5), Some(100.05), Some(99.95), Some(100.05), Some(1300.0), ""); // 300 bought
    book.add_tick("X", at(9), Some(99.95), Some(99.95), Some(100.05), Some(1500.0), ""); // 200 sold
    book.add_tick("Y", at(10), Some(50.0), Some(49.95), Some(50.05), Some(10.0), "NIFTY 25000 CE");
    book.add_tick("Y", at(20), Some(50.05), Some(49.95), Some(50.05), Some(85.0), ""); // 75 bought
    book.add_tick("X", at(65), Some(100.10), Some(100.05), Some(100.10), Some(1600.0), ""); // minute 2: 100 bought
    book.add_tick("X", at(70), Some(100.05), Some(100.05), Some(100.10), Some(1650.0), ""); // 50 sold
    book.add_tick("X", at(125), Some(100.15), Some(100.10), Some(100.15), Some(1750.0), ""); // minute 3: 100 bought
}

#[test]
fn closed_bars_are_written_once_with_their_numbers() {
    let dir = tmp_dir("write");
    let book = FootprintBook::new();
    assert_eq!(book.record_to(&dir, day()), 0);
    feed(&book);
    // X's first two minutes closed when the next began; Y's only minute and X's third are still open
    let got = lines(&dir);
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(got[0]["code"], "X");
    assert_eq!(got[0]["symbol"], "NIFTY FUT");
    assert_eq!(got[0]["t"], "2026-12-15T09:15:00+05:30");
    assert_eq!((got[0]["buy"].as_f64(), got[0]["sell"].as_f64(), got[0]["delta"].as_f64()), (Some(300.0), Some(200.0), Some(100.0)));
    assert_eq!(got[0]["vol"], 500);
    assert_eq!(got[0]["cum_delta"], 100);
    assert_eq!(got[0]["levels"], serde_json::json!([[99.95, 200, 0], [100.05, 0, 300]]));
    assert_eq!(got[0]["poc"].as_f64(), Some(100.05));
    assert_eq!((got[0]["o"].as_f64(), got[0]["h"].as_f64(), got[0]["l"].as_f64(), got[0]["c"].as_f64()), (Some(100.05), Some(100.05), Some(99.95), Some(99.95))); // the baseline tick has no volume, so the bar opens at the first trade
    assert_eq!(got[1]["t"], "2026-12-15T09:16:00+05:30");
    assert_eq!(got[1]["delta"], 50);
    assert_eq!(got[1]["cum_delta"], 150); // the day's running delta
    // a minute after the end of their minutes (plus grace), the open bars are flushed, each once
    assert_eq!(book.flush_closed(&at(30), 5), 0); // Y's minute is not over yet
    assert_eq!(book.flush_closed(&at(190), 5), 2);
    assert_eq!(book.flush_closed(&at(250), 5), 0);
    let got = lines(&dir);
    assert_eq!(got.len(), 4);
    let y: Vec<&Value> = got.iter().filter(|v| v["code"] == "Y").collect();
    assert_eq!(y.len(), 1);
    assert_eq!((y[0]["buy"].as_f64(), y[0]["delta"].as_f64(), y[0]["cum_delta"].as_f64()), (Some(75.0), Some(75.0), Some(75.0)));
    // every record's levels add up to its volume, and the tab's 1-minute candle says the same
    for v in &got {
        let lv: f64 = v["levels"].as_array().unwrap().iter().map(|l| l[1].as_f64().unwrap() + l[2].as_f64().unwrap()).sum();
        assert_eq!(lv, v["vol"].as_f64().unwrap());
    }
    let view = book.view("X", 1, Some(0.05), 10, 3.0, 3);
    assert_eq!(view.candles.len(), 3);
    for (c, v) in view.candles.iter().zip(got.iter().filter(|v| v["code"] == "X")) {
        assert_eq!(c.t, v["t"].as_str().unwrap());
        assert_eq!(c.delta, v["delta"].as_f64().unwrap());
        assert_eq!(c.poc, v["poc"].as_f64());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_restart_loads_the_day_back_without_counting_volume_twice() {
    let dir = tmp_dir("reload");
    let book = FootprintBook::new();
    book.record_to(&dir, day());
    feed(&book);
    book.flush_closed(&at(190), 5);
    let before = book.view("X", 1, Some(0.05), 10, 3.0, 3).to_value();

    let again = FootprintBook::new();
    assert_eq!(again.record_to(&dir, day()), 4);
    let after = again.view("X", 1, Some(0.05), 10, 3.0, 3).to_value();
    assert_eq!(before["candles"], after["candles"]);
    assert_eq!(again.instruments().len(), 2);
    assert_eq!(again.last_price("X"), Some(100.15));

    // the first tick after the restart only sets the volume baseline; the next counts
    again.add_tick("X", at(185), Some(100.20), Some(100.15), Some(100.20), Some(9000.0), "");
    again.add_tick("X", at(190), Some(100.20), Some(100.15), Some(100.20), Some(9040.0), "");
    let c = again.view("X", 1, Some(0.05), 10, 3.0, 3);
    let last = c.candles.last().unwrap();
    assert_eq!(last.t, "2026-12-15T09:18:00+05:30");
    assert_eq!(last.volume, 40.0);
    // and the next bar closed carries on the day's running delta (150 + 100 on X so far, then +40)
    again.flush_closed(&at(300), 5);
    let got = lines(&dir);
    let x_last = got.iter().filter(|v| v["code"] == "X").last().unwrap();
    assert_eq!(x_last["t"], "2026-12-15T09:18:00+05:30");
    assert_eq!(x_last["cum_delta"], 290);
    // nothing written twice
    let mut ts: Vec<String> = got.iter().map(|v| format!("{}{}", v["code"], v["t"])).collect();
    let n = ts.len();
    ts.dedup();
    assert_eq!(ts.len(), n);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn earlier_days_are_gzipped_and_a_torn_last_line_is_skipped() {
    let dir = tmp_dir("gzip");
    let yesterday = day().pred_opt().unwrap();
    let text = "{\"code\":\"X\",\"t\":\"2026-12-14T09:15:00+05:30\"}\n";
    std::fs::write(day_file(&dir, yesterday), text).unwrap();
    // today's file ends with half a line, as after a crash mid-write
    let book = FootprintBook::new();
    book.record_to(&dir, day());
    feed(&book);
    drop(book);
    let mut today = std::fs::read_to_string(day_file(&dir, day())).unwrap();
    today.push_str("{\"code\":\"X\",\"t\":\"2026-12-");
    std::fs::write(day_file(&dir, day()), today).unwrap();

    let again = FootprintBook::new();
    assert_eq!(again.record_to(&dir, day()), 2);
    assert!(!day_file(&dir, yesterday).exists());
    let gz = day_file(&dir, yesterday).with_extension("jsonl.gz");
    let mut out = String::new();
    flate2::read::MultiGzDecoder::new(std::fs::File::open(&gz).unwrap()).read_to_string(&mut out).unwrap();
    assert_eq!(out, text);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Roughly how much a busy instrument takes a day: a Nifty-future-like walk, about one trade a second for a
/// full session (375 minutes). Prints the plain and gzipped sizes.
#[test]
fn disk_use_of_a_full_session() {
    let dir = tmp_dir("size");
    let book = FootprintBook::new();
    book.record_to(&dir, day());
    let mut rng = PyRandom::new(11);
    let (mut price, mut cum) = (24000.0f64, 0.0f64);
    for s in 0..(375 * 60) {
        price = ((price + rng.gauss(0.0, 0.8)) / TICK).round() * TICK;
        let spread = TICK * 2.0;
        let (bid, ask) = (price - spread / 2.0, price + spread / 2.0);
        let trade = if rng.random() < 0.5 { ask } else { bid };
        cum += 75.0 * (1 + (rng.random() * 10.0) as i64) as f64;
        book.add_tick("FUT", at(s), Some(trade), Some(bid), Some(ask), Some(cum), "NIFTY FUT");
    }
    book.flush_closed(&at(375 * 60 + 120), 5);
    let path = day_file(&dir, day());
    let plain = std::fs::metadata(&path).unwrap().len();
    assert_eq!(lines(&dir).len(), 375);
    compact_old_days(&dir, day().succ_opt().unwrap());
    let gz = std::fs::metadata(path.with_extension("jsonl.gz")).unwrap().len();
    eprintln!("one busy instrument, one session: {plain} bytes plain, {gz} bytes gzipped");
    assert!(gz < plain / 2);
    let _ = std::fs::remove_dir_all(&dir);
}
