//! Port of tests/test_footprint.py.
//!
//! Not ported here: test_desk_records_live_ticks (drives the desk's DeskState, in another crate).

use chrono::{NaiveDate, NaiveDateTime};
use misc::footprint::*;

fn t0() -> NaiveDateTime {
    NaiveDate::from_ymd_opt(2026, 12, 9).unwrap().and_hms_opt(9, 15, 0).unwrap()
}

fn at(secs: f64) -> Stamp {
    Stamp::naive(t0() + chrono::Duration::microseconds(timedelta_seconds_us(secs)))
}

fn tick(book: &FootprintBook, ts: Stamp, ltp: f64, bid: f64, ask: f64, cum: f64) {
    book.add_tick("X", ts, Some(ltp), Some(bid), Some(ask), Some(cum), "");
}

#[test]
fn test_classify_quote_rule_then_tick_rule() {
    assert_eq!(classify(100.5, Some(100.0), Some(100.5), None, 0), 1); // at the ask: buyer
    assert_eq!(classify(100.0, Some(100.0), Some(100.5), None, 0), -1); // at the bid: seller
    assert_eq!(classify(100.4, Some(100.0), Some(100.5), None, 0), 1); // above mid
    assert_eq!(classify(100.25, Some(100.0), Some(100.5), Some(100.3), 0), -1); // at mid: tick rule, down
    assert_eq!(classify(100.0, None, None, Some(99.0), 0), 1); // no quote: up tick
    assert_eq!(classify(100.0, None, None, Some(100.0), -1), -1); // unchanged: keeps the last side
}

#[test]
fn test_volume_is_the_change_in_cumulative_volume_at_the_last_price() {
    let book = FootprintBook::new();
    tick(&book, at(0.0), 100.0, 99.95, 100.05, 1000.0); // baseline only
    tick(&book, at(5.0), 100.05, 99.95, 100.05, 1300.0); // 300 bought at the ask
    tick(&book, at(9.0), 99.95, 99.95, 100.05, 1500.0); // 200 sold at the bid
    tick(&book, at(12.0), 99.95, 99.95, 100.05, 1500.0); // no new volume
    let v = book.view("X", 1, Some(0.05), 12, 3.0, 3);
    assert_eq!(v.candles.len(), 1);
    let c = &v.candles[0];
    let by = |p: f64| c.levels.iter().find(|lv| lv.p == p).map(|lv| (lv.sell, lv.buy)).unwrap();
    assert_eq!(by(100.05), (0.0, 300.0));
    assert_eq!(by(99.95), (200.0, 0.0));
    assert!(c.volume == 500.0 && c.delta == 100.0);
    // The baseline tick traded before counting began, so the candle opens at the first counted trade.
    assert_eq!((c.o, c.h, c.l, c.c), (100.05, 100.05, 99.95, 99.95));
}

#[test]
fn test_cumulative_reset_starts_a_new_baseline() {
    let book = FootprintBook::new();
    tick(&book, at(0.0), 50.0, 49.9, 50.0, 5000.0);
    tick(&book, at(1.0), 50.0, 49.9, 50.0, 5100.0);
    tick(&book, at(2.0), 50.0, 49.9, 50.0, 40.0); // new session count
    tick(&book, at(3.0), 50.0, 49.9, 50.0, 90.0);
    assert_eq!(book.view("X", 1, None, 12, 3.0, 3).candles[0].volume, 150.0);
}

#[test]
fn test_timeframes_merge_from_the_open_and_rows_group_prices() {
    let book = FootprintBook::new();
    let mut cum = 0.0;
    for m in 0..10 {
        for (s, (px, side_buy)) in [(200.0 + m as f64, true), (199.5 + m as f64, false)].into_iter().enumerate() {
            cum += 100.0;
            let (bid, ask) = if side_buy { (px - 0.05, px) } else { (px, px + 0.05) };
            tick(&book, at((m * 60 + s as i64 * 10) as f64), px, bid, ask, cum);
        }
    }
    let v = book.view("X", 5, Some(1.0), 12, 3.0, 3);
    assert_eq!(v.candles.iter().map(|c| c.t[11..16].to_string()).collect::<Vec<_>>(), vec!["09:15", "09:20"]);
    let first = &v.candles[0];
    assert!(first.levels.iter().all(|lv| lv.p.round() == lv.p));
    assert_eq!(first.volume, 1000.0 - 100.0); // first tick is the baseline
}

#[test]
fn test_diagonal_imbalance_and_stacks() {
    let book = FootprintBook::new();
    let mut cum = 0.0;
    // Buyers lift 10.00..10.15 heavily, sellers barely touch the rows below.
    for (i, px) in [9.95, 10.0, 10.05, 10.1, 10.15].into_iter().enumerate() {
        cum += 10.0;
        tick(&book, at(i as f64), px, px, px + 0.05, cum); // small sell
        cum += 500.0;
        tick(&book, at(i as f64 + 0.5), px + 0.05, px, px + 0.05, cum); // big buy
    }
    let c = &book.view("X", 1, Some(0.05), 12, 3.0, 3).candles[0];
    let buys: Vec<f64> = c.levels.iter().filter(|lv| lv.bi).map(|lv| lv.p).collect();
    assert!(buys.len() >= 3);
    assert!(c.stacks.iter().any(|s| s.side == "buy"));
    assert!(c.delta > 0.0);
    assert!(c.notes.iter().any(|n| n.text.contains("Stacked buy")));
}

#[test]
fn test_auto_row_fits_the_window() {
    assert_eq!(auto_row(&[100.0], &[101.0], 12.0, 100.0), 0.1);
    let r = auto_row(&[24000.0; 3], &[24030.0, 24020.0, 24180.0], 12.0, 100.0);
    assert!(r == 2.0 || r == 2.5);
    assert_eq!(auto_row(&[], &[], 12.0, 100.0), 0.05);
}

#[test]
fn test_demo_book_is_reproducible_and_readable() {
    let day = NaiveDate::from_ymd_opt(2026, 12, 9).unwrap();
    let a = demo_book(day, None, 3, 118, 24000.0).view(DEMO_CODE, 5, None, 12, 3.0, 3);
    let b = demo_book(day, None, 3, 118, 24000.0).view(DEMO_CODE, 5, None, 12, 3.0, 3);
    assert_eq!(a, b);
    assert_eq!(a.candles.len(), 12);
    assert!(a.candles.iter().all(|c| !c.notes.is_empty()));
    assert_eq!(a.candles.last().unwrap().cum_delta, dcore::num::py_sum(a.candles.iter().map(|c| c.delta)));
}

#[test]
fn test_empty_view_and_instruments() {
    let book = FootprintBook::new();
    let v = book.view("NOPE", 7, None, 12, 3.0, 3);
    assert_eq!(v.to_value(), serde_json::json!({"code": "NOPE", "symbol": "NOPE", "candles": [], "tf": 5, "row": 0.05, "row_auto": true}));
    tick(&book, at(0.0), 10.0, 9.95, 10.05, 100.0);
    assert!(book.instruments().is_empty()); // no counted volume yet: no bars
    tick(&book, at(1.5), 10.05, 9.95, 10.05, 150.0);
    let listed = book.instruments();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].to_value()["last_ts"], "2026-12-09T09:15:01.500000");
    assert_eq!(book.last_price("X"), Some(10.05));
}

#[test]
fn test_timedelta_rounding_like_python() {
    assert_eq!(timedelta_seconds_us(1.0000005), 1_000_001); // as Python prints timedelta(seconds=1.0000005)
    assert_eq!(timedelta_seconds_us(2.0000025), 2_000_002);
    assert_eq!(timedelta_seconds_us(1.5), 1_500_000);
    assert_eq!(timedelta_seconds_us(0.0000015), 2);
}
