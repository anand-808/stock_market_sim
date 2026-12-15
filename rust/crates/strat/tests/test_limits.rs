//! Port of tests/test_limits.py. The checks that the simulator makes are driven here directly on the risk
//! book with stored simulator positions; the full simulator runs (a string of losses, the streak) are replayed
//! call by call in golden_strat.rs.
mod common;

use chrono::Duration;
use common::*;
use quant::pricing::PricedChain;
use strat::buyer::{trade_metrics, ClosedRecord, RiskBook, RiskLimits};
use strat::strategies::{build, StrategyBuild, BUYING_LIBRARY};

fn upper(p: &PricedChain, units: i64) -> StrategyBuild {
    build(&BUYING_LIBRARY["long_call"], p, None, units, None, "mid", &cfg()).unwrap()
}

fn position(name: &str) -> FakePos {
    pos_from(&inputs()["positions"][name])
}

fn book(limits: RiskLimits) -> RiskBook {
    RiskBook::new(Some(limits), &cfg(), None)
}

fn loose() -> RiskLimits {
    RiskLimits { risk_per_trade_pct: 0.05, max_premium_per_day: 1e9, max_premium_per_week: 1e9, max_open_risk_pct: 1.0, ..Default::default() }
}

#[test]
fn risk_per_trade_and_sizing() {
    let p0 = p0();
    let book = book(RiskLimits { capital: 1_000_000.0, risk_per_trade_pct: 0.01, ..Default::default() });
    let b = upper(&p0, 1);
    let paid = -b.net_premium();
    let costs = book.costs.round_trip(&b.legs, b.multiple);
    assert!(approx(book.risk_of(&b, "intraday", 0.35), 0.35 * paid + costs));
    assert!(approx(book.risk_of(&b, "btst", 0.35), paid + costs));
    assert_eq!(book.max_units(&b, "intraday", 0.35), (10_000.0 / (0.35 * paid + costs)).floor() as i64);
    assert_eq!(book.max_units(&b, "btst", 0.35), (10_000.0 / (paid + costs)).floor() as i64);
}

#[test]
fn size_above_cap_is_refused() {
    let p0 = p0();
    let book = book(RiskLimits { risk_per_trade_pct: 0.005, ..Default::default() });
    let v = book.check::<FakePos>(&upper(&p0, 5), "intraday", &t0(), &[], 0.35);
    assert!(!v.allowed && v.reasons.iter().any(|r| r.contains("at most")) && v.units >= 1);
}

#[test]
fn premium_caps_and_open_carry_trades() {
    let (p0, t0) = (p0(), t0());
    let v = book(RiskLimits { max_premium_per_trade: 5_000.0, ..Default::default() }).check::<FakePos>(&upper(&p0, 1), "intraday", &t0, &[], 0.35);
    assert!(v.reasons.iter().any(|r| r.contains("per-trade maximum")));

    let mut daily = book(RiskLimits { max_premium_per_day: 12_000.0, risk_per_trade_pct: 0.05, max_open_risk_pct: 1.0, ..Default::default() });
    let first = position("long_call");
    assert!(daily.check::<FakePos>(&upper(&p0, 1), "intraday", &t0, &[], 0.35).allowed);
    daily.record_open(&first, t0);
    let put = build(&BUYING_LIBRARY["long_put"], &p0, None, 1, None, "mid", &cfg()).unwrap();
    let v = daily.check(&put, "intraday", &t0, &[&first], 0.35);
    assert!(v.reasons.iter().any(|r| r.contains("daily premium maximum")));

    let mut carry = book(RiskLimits { max_open_carry_trades: 1, ..loose() });
    let held = position("long_call_btst");
    carry.record_open(&held, t0);
    let v = carry.check(&put, "swing", &t0, &[&held], 0.35);
    assert!(v.reasons.iter().any(|r| r.contains("open carry trades")));
    assert!(carry.check(&put, "intraday", &t0, &[&held], 0.35).allowed);
}

#[test]
fn combined_open_risk_counts_all_positions_as_one_bet() {
    let (p0, t0) = (p0(), t0());
    let mut b = book(RiskLimits { max_open_risk_pct: 0.004, ..loose() });
    let first = position("long_call");
    b.record_open(&first, t0);
    let put = build(&BUYING_LIBRARY["long_put"], &p0, None, 1, None, "mid", &cfg()).unwrap();
    assert!(b.check(&put, "intraday", &t0, &[&first], 0.35).reasons.iter().any(|r| r.contains("combined open risk")));
}

#[test]
fn no_averaging_down() {
    let t = t0() + Duration::minutes(10);
    let p1 = priced_at(&t, 23950.0, 13.0);
    let mut b = book(loose());
    let first = position("long_call_marked_23950");
    assert!(first.exit_reason.is_none() && first.last_mark.as_ref().unwrap().gd < 0.0);
    b.record_open(&first, t0());
    assert!(b.check(&upper(&p1, 1), "intraday", &t, &[&first], 0.35).reasons.iter().any(|r| r.contains("averaging down")));
    let put = build(&BUYING_LIBRARY["long_put"], &p1, None, 1, None, "mid", &cfg()).unwrap();
    assert!(b.check(&put, "intraday", &t, &[&first], 0.35).allowed);
}

#[test]
fn cooloff_and_losing_streak() {
    let (p0, t0) = (p0(), t0());
    let limits = RiskLimits { cooloff_minutes: 60, daily_loss_limit: 1e9, weekly_loss_limit: 1e9, streak_length: 3, ..loose() };
    let mut b = book(limits.clone());
    let full = b.max_units(&upper(&p0, 1), "intraday", 0.35);
    let mut lost = position("long_call");
    lost.exit_reason = Some("premium_sl".into());
    lost.final_gd = Some(-2_000.0);
    let mut t = t0 + Duration::minutes(10);
    b.record_close(&lost, t);
    let v = b.check::<FakePos>(&upper(&p0, 1), "intraday", &(t + Duration::minutes(5)), &[], 0.35);
    assert!(v.reasons.iter().any(|r| r.contains("cool-off")));
    b.limits = RiskLimits { cooloff_minutes: 0, ..limits };
    for _ in 0..2 {
        t += Duration::minutes(15);
        b.record_close(&lost, t);
    }
    assert_eq!(b.losing_streak(), 3);
    assert_eq!(b.size_factor(), 0.5);
    let now = b.max_units(&upper(&p0, 1), "intraday", 0.35);
    assert!(now == (full as f64 * 0.5) as i64 || now <= full / 2 + 1);
}

#[test]
fn weekly_loss_limit() {
    let (p0, t0) = (p0(), t0());
    let mut b = book(RiskLimits { weekly_loss_limit: 5_000.0, daily_loss_limit: 1e9, ..Default::default() });
    b.closed.push(ClosedRecord { trade_id: "X".into(), ts: t0 - Duration::minutes(30), gd: -6_000.0, sl_hit: false, decay_paid: 0.0,
                                 holding: "intraday".into() });
    let v = b.check::<FakePos>(&upper(&p0, 1), "intraday", &t0, &[], 0.35);
    assert!(v.reasons.iter().any(|r| r.contains("weekly loss limit")));
}

#[test]
fn trade_metrics_numbers() {
    let res: Vec<(f64, f64)> = [500.0, -100.0, -200.0, -150.0, 900.0, -50.0].iter().map(|g| (*g, 10.0)).collect();
    let m = trade_metrics(&res);
    assert_eq!(m.trades, 6);
    assert!(approx(m.win_rate, 2.0 / 6.0));
    assert!(approx(m.avg_win, 700.0) && approx(m.avg_loss, -125.0));
    assert!(approx(m.expectancy, 900.0 / 6.0));
    assert_eq!(m.longest_losing_streak, 3);
    assert!(approx(m.max_drawdown, 450.0));
    assert!(approx(m.decay_paid, 60.0));
    assert_eq!(trade_metrics(&[]).trades, 0);
}
