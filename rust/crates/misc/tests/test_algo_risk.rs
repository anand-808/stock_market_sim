//! Port of tests/test_algo_risk.py.

use chrono::{NaiveDate, NaiveDateTime};
use misc::algo_risk::*;

fn dt(m: u32, d: u32, hh: u32, mm: u32) -> NaiveDateTime {
    NaiveDate::from_ymd_opt(2026, m, d).unwrap().and_hms_opt(hh, mm, 0).unwrap()
}

fn now() -> NaiveDateTime {
    dt(12, 14, 10, 0)
}

/// `plan(**kw)`: source r, intraday, long, buying, premium 100, loss 10, gain 20, edge 0.2.
fn plan() -> TradePlan {
    TradePlan { expected_r: 0.2, ..TradePlan::new("r", "intraday", 1, true, 100.0, 10.0, 20.0) }
}

fn ok(book: &mut AlgoRiskBook, p: &TradePlan, at: NaiveDateTime) -> bool {
    book.check(p, at, &[]).is_ok()
}

#[test]
fn test_sizing_keeps_the_stop_loss_within_one_percent() {
    let book = AlgoRiskBook::default();
    assert_eq!(book.lots(&plan()), 3); // Rs 2,500 / (10 x 65) = 3.8 -> 3
    assert_eq!(book.lots(&TradePlan { loss_per_unit: 50.0, ..plan() }), 0); // one lot would risk Rs 3,250
    assert_eq!(book.lots(&TradePlan { premium: 400.0, loss_per_unit: 2.0, ..plan() }), 2); // premium cap
}

#[test]
fn test_trade_counts_and_loss_limits() {
    let mut book = AlgoRiskBook::default();
    for _ in 0..3 {
        let r = book.check(&plan(), now(), &[]);
        assert!(r.is_ok(), "{r:?}");
        book.opened(&plan(), now(), None);
        book.closed_trade("intraday", -100.0, now());
    }
    let why = book.check(&plan(), now(), &[]).unwrap_err();
    assert!(why.contains("3 trades today"));
    assert!(ok(&mut book, &TradePlan { style: "btst".into(), ..plan() }, now())); // the BTST slot is separate
    assert!(!ok(&mut book, &TradePlan { style: "swing".into(), ..plan() }, now())); // a multi-day trade counts in the 3
    let mut book2 = AlgoRiskBook::default();
    book2.closed_trade("intraday", -7600.0, now());
    let why = book2.check(&plan(), now(), &[]).unwrap_err();
    assert!(why.contains("daily loss"), "{why}");
    assert!(ok(&mut book2, &plan(), dt(12, 15, 10, 0))); // next day, same week: 6% not reached
}

#[test]
fn test_no_edge_or_poor_reward_means_no_trade() {
    let mut book = AlgoRiskBook::new(RiskLimits::default());
    assert!(!ok(&mut book, &TradePlan { expected_r: 0.0, ..plan() }, now()));
    assert!(!ok(&mut book, &TradePlan { gain_per_unit: 12.0, ..plan() }, now())); // 1.2x reward
    assert!(!ok(&mut book, &TradePlan { gain_per_unit: 19.0, buying: false, margin_per_lot: 1000.0, ..plan() }, now()));
    assert!(!ok(&mut book, &TradePlan { gain_per_unit: 0.0, ..plan() }, now())); // no target
    let plans = [TradePlan { expected_r: -0.1, ..plan() }, TradePlan { source: "good".into(), expected_r: 0.3, ..plan() }];
    let (best, why) = choose(&plans, &mut book, now(), &[]);
    assert!(best.is_some_and(|b| b.source == "good") && why[0].0 == "r");
    let plans = [TradePlan { expected_r: -0.1, ..plan() }];
    let (none, reasons) = choose(&plans, &mut book, now(), &[]);
    assert!(none.is_none() && !reasons.is_empty());
    let reward = book.check(&TradePlan { gain_per_unit: 12.0, ..plan() }, now(), &[]).unwrap_err();
    assert_eq!(reward, "reward 1.20x the risk (needs 2x)");
}

#[test]
fn test_event_blackout_and_holding_through_an_event() {
    let lim = RiskLimits::default();
    let rbi = [EventTime::new(dt(12, 14, 10, 0), "RBI policy", 3)];
    assert!(event_block(&rbi, dt(12, 14, 9, 5), None, &lim).unwrap().contains("blackout")); // 55 min before
    assert!(event_block(&rbi, dt(12, 14, 10, 25), None, &lim).unwrap().contains("blackout")); // 25 min after
    assert_eq!(event_block(&rbi, dt(12, 14, 10, 0), None, &lim).unwrap(), "event blackout: RBI policy at 14 Dec 10:00");
    assert!(event_block(&rbi, dt(12, 14, 10, 35), Some(dt(12, 14, 15, 15)), &lim).is_none());
    // a Fed decision at 00:30: an intraday trade is out by then, a BTST would be held through it
    let fed = [EventTime::new(dt(12, 15, 0, 30), "FOMC decision", 3)];
    assert!(event_block(&fed, dt(12, 14, 9, 20), Some(dt(12, 14, 15, 15)), &lim).is_none());
    assert!(event_block(&fed, dt(12, 14, 9, 20), Some(dt(12, 15, 15, 15)), &lim).unwrap().contains("held through"));
    let low = [EventTime::new(dt(12, 14, 10, 0), "data release", 2)];
    assert!(event_block(&low, dt(12, 14, 9, 30), None, &lim).is_none()); // high only by default
    assert!(event_block(&low, dt(12, 14, 9, 30), None, &RiskLimits { event_min_importance: 2, ..Default::default() }).is_some());
    let mut book = AlgoRiskBook::default();
    let plans = [TradePlan { until: Some(dt(12, 14, 15, 15)), ..plan() }];
    let (best, why) = choose(&plans, &mut book, dt(12, 14, 9, 30), &rbi);
    assert!(best.is_none() && why[0].1.contains("blackout"));
    let (best, _) = choose(&plans, &mut book, dt(12, 14, 11, 0), &rbi);
    assert!(best.is_some());
}

#[test]
fn test_one_of_each_open_together_and_one_multiday_at_a_time() {
    let mut book = AlgoRiskBook::default();
    let sw = TradePlan { style: "swing".into(), loss_per_unit: 20.0, gain_per_unit: 40.0, ..plan() };
    assert_eq!(book.lots(&sw), 3); // 2% for multi-day: Rs 5,000 / (20 x 65)
    assert!(ok(&mut book, &sw, now()));
    book.opened(&sw, now(), None);
    let why = book.check(&sw, now(), &[]).unwrap_err();
    assert!(why.contains("multi-day"));
    assert!(ok(&mut book, &plan(), now())); // an intraday trade beside it
    book.opened(&plan(), now(), None);
    let why = book.check(&plan(), now(), &[]).unwrap_err();
    assert!(why.contains("intraday position"));
    assert!(ok(&mut book, &TradePlan { style: "btst".into(), ..plan() }, now())); // and the BTST
    book.closed_trade("swing", 500.0, now());
    assert!(ok(&mut book, &sw, now())); // the slot is free again (2 of 3 used)
}

#[test]
fn test_total_margin_of_open_positions() {
    let mut book = AlgoRiskBook::default();
    let sold = TradePlan { buying: false, margin_per_lot: 130_000.0, loss_per_unit: 5.0, gain_per_unit: 10.0, ..plan() };
    assert_eq!(book.lots(&sold), 1); // 60% of capital for one trade
    book.opened(&sold, now(), None);
    let why = book.check(&TradePlan { style: "btst".into(), ..sold.clone() }, now(), &[]).unwrap_err();
    assert!(why.contains("margin"));
}

#[test]
fn test_drawdown_pause_and_limits_dict() {
    let mut book = AlgoRiskBook::default();
    book.closed_trade("swing", 20_000.0, dt(12, 7, 10, 0)); // last week: a new peak
    book.closed_trade("swing", -6_000.0, dt(12, 8, 10, 0));
    book.closed_trade("swing", -7_000.0, dt(12, 9, 10, 0));
    book.closed_trade("swing", -7_000.0, dt(12, 10, 10, 0));
    book.closed_trade("swing", -7_000.0, dt(12, 11, 10, 0));
    let why = book.check(&plan(), dt(12, 14, 10, 0), &[]).unwrap_err();
    assert_eq!(why, "down 10% from the peak: paused for review");
    let d = RiskLimits::default().to_dict();
    assert_eq!(d.as_object().unwrap().keys().next().unwrap(), "capital");
    assert_eq!(d["max_lots"], 10);
}
