//! The Main algo: its rules on made-up index answers, and the desk around it (the indices' route, the saved book, the phone
//! widget, Telegram).
mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use app::feed::DeskFeed;
use app::main_book::{ist, Book, Feed, Quote, Signal, CAPITAL};
use chrono::NaiveDate;
use common::*;
use dcore::clock::Dt;
use dcore::model::{strike_key, ChainFrame, Kind};
use feeds::feeds::{ChainExtra, FeedResult, Market};
use misc::notify::{Notifier, NotifierOptions, TelegramClient, Transport, TransportError};
use serde_json::{json, Value};
use server::Desk;

const SOON: &str = "2027-01-05";

/// Unix time on a day of January 2027.
fn t(day: u32, h: u32, m: u32, s: i64) -> i64 {
    at(2027, 1, day, h, m).timestamp() + s
}

fn sessions(a: NaiveDate, b: NaiveDate) -> i64 {
    use chrono::Datelike;
    a.iter_days().take_while(|d| *d <= b).filter(|d| d.weekday().num_days_from_monday() < 5).count() as i64
}

/// A model book's trade of `lots` lots, as an index's desk answers it. `legs`: (units a lot, kind, strike, price in, price now).
#[allow(clippy::too_many_arguments)]
fn row(id: i64, sim: &str, piece: &str, ts: i64, score: f64, lots: i64, risk1: f64, margin1: f64, expiry: &str, legs: &[(i64, &str, f64, f64, f64)]) -> Value {
    let n = lots as f64;
    let legs: Vec<Value> = legs.iter().map(|l| json!({"q": l.0 * lots, "k": l.1, "x": l.2, "e": expiry, "in": l.3, "now": l.4})).collect();
    json!({"id": id, "sim": sim, "piece": piece, "style": piece, "name": if legs.len() == 1 { "sell" } else { "short_strangle" }, "lots": lots, "entry_ts": ts, "pred": score,
           "risk": risk1 * n, "margin": margin1 * n, "pnl_target": 2.0 * risk1 * n, "status": "open", "reason": null, "exit_ts": null, "last_ts": t(8, 15, 20, 0),
           "checked_ts": ts, "expiry": expiry, "legs": legs})
}

fn strangle(id: i64, ts: i64, score: f64) -> Value {
    row(id, "p5m", "multiday", ts, score, 3, 1625.0, 140_000.0, SOON, &[(-65, "CE", 25_550.0, 30.0, 30.0), (-65, "PE", 25_050.0, 40.0, 40.0)])
}

fn btst(id: i64, ts: i64, score: f64, strike: f64) -> Value {
    row(id, "p5b", "btst", ts, score, 1, 5000.0, 130_000.0, SOON, &[(-65, "PE", strike, 120.0, 120.0)])
}

fn quote(bid: f64, ask: f64, at: i64) -> Quote {
    Quote { bid, ask, bid_qty: 1e5, ask_qty: 1e5, volume: 1e7, ltp: (bid + ask) / 2.0, at }
}

struct Market4(BTreeMap<String, Feed>);

impl Market4 {
    /// Every index answered at `now`, with nothing in it.
    fn new(now: i64) -> Market4 {
        Market4(["nifty", "banknifty", "midcpnifty", "sensex"].iter().map(|i| (i.to_string(), Feed { step_at: now, ..Default::default() })).collect())
    }
    fn signal(mut self, ix: &str, r: Value) -> Market4 {
        self.0.get_mut(ix).unwrap().signals.push(Signal::from(ix, &r).expect("a signal"));
        self
    }
    fn price(mut self, ix: &str, c: &str, q: Quote) -> Market4 {
        self.0.get_mut(ix).unwrap().quotes.insert(c.into(), q);
        self
    }
    /// The Nifty strangle's two options at these middles.
    fn strangle(self, ce: f64, pe: f64, at: i64) -> Market4 {
        self.price("nifty", "2027-01-05|25550|CE", quote(ce - 0.05, ce + 0.05, at)).price("nifty", "2027-01-05|25050|PE", quote(pe - 0.05, pe + 0.05, at))
    }
}

fn beat(b: &mut Book, m: &Market4, now: i64) -> Vec<String> {
    b.beat(&m.0, now, true, &sessions).into_iter().map(|x| x.0).collect()
}

fn why(b: &Book, id: i64) -> String {
    b.looks.iter().find(|l| l.src == id).map(|l| l.why.clone()).unwrap_or_default()
}

/// A book with the strangle taken at 11:01 on Friday 1 January.
fn with_strangle() -> Book {
    let (mut b, now) = (Book::default(), t(1, 11, 1, 6));
    let told = beat(&mut b, &Market4::new(now).signal("nifty", strangle(1, now - 2, 0.16)).strangle(30.0, 40.0, now), now);
    assert_eq!(told, ["main-open-1"], "{:?}", b.looks);
    b
}

#[test]
fn a_trade_is_sized_by_the_margin_filled_at_the_market_and_keeps_its_place() {
    let mut b = with_strangle();
    let tr = &b.trades[0];
    // three lots risk Rs 4,875, and the margin is there for one
    assert_eq!((tr.lots, tr.margin, tr.risk, tr.target), (1, 140_000.0, 1625.0, 3250.0));
    // both legs are sold, so at the bid
    assert!(approx(tr.legs[0].inn, 29.95) && approx(tr.legs[1].inn, 39.95), "{tr:?}");
    assert!(!tr.recorded && b.used() == 140_000.0);
    // another multi-day on the same index has no place; a signal is looked at once
    let now = t(1, 13, 1, 6);
    let m = Market4::new(now).signal("nifty", strangle(1, t(1, 11, 1, 4), 0.16)).signal("nifty", strangle(2, now - 2, 0.3)).strangle(30.0, 40.0, now);
    beat(&mut b, &m, now);
    beat(&mut b, &m, now + 3);
    assert_eq!((b.trades.len(), b.looks.len()), (1, 2));
    assert_eq!(why(&b, 2), "A multi-day trade is already open on Nifty");
}

fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

#[test]
fn each_index_has_its_own_bar() {
    let (mut b, now) = (Book::default(), t(1, 11, 1, 30));
    let far = "2027-01-25";
    let call = |id, sim: &str, piece: &str, p| row(id, sim, piece, now - 2, p, 1, 2700.0, 100_000.0, far, &[(-30, "CE", 64_900.0, 319.0, 319.0)]);
    let mut m = Market4::new(now)
        .signal("nifty", strangle(1, now - 2, 0.0))
        .signal("nifty", btst(2, now - 2, 0.20, 25_300.0))
        .signal("banknifty", call(3, "p5s", "multiday", 0.5))
        .signal("banknifty", call(4, "p5b", "btst", 0.9))
        .signal("midcpnifty", row(5, "p5m", "multiday", now - 2, 0.4, 1, 33_000.0, 66_000.0, SOON, &[(120, "CE", 14_100.0, 290.0, 290.0)]))
        .signal("sensex", row(6, "p5m", "multiday", now - 2, 0.1, 1, 1500.0, 100_000.0, SOON, &[(-20, "CE", 83_500.0, 145.0, 145.0)]));
    // Bank Nifty's multi-day comes from the naked sellers' book alone
    assert!(Signal::from("banknifty", &call(7, "p5m", "multiday", 0.9)).is_none());
    assert!(Signal::from("nifty", &call(8, "p5i", "swing", 0.9)).is_none());
    assert!(beat(&mut b, &m, now).is_empty() && b.trades.is_empty());
    assert_eq!(why(&b, 1), "Score too low, needs 0.00");
    assert_eq!(why(&b, 2), "Score too low, needs 0.20");
    assert_eq!(why(&b, 3), "Expiry too far, 24 days");
    assert_eq!(why(&b, 4), "BTST is off for Bank Nifty");
    assert_eq!(why(&b, 5), "Risk too high, ₹33,000");
    assert_eq!(why(&b, 6), "Score too low, needs 0.20");
    // one that comes to light long after its minute is not entered
    m = Market4::new(now).signal("nifty", strangle(9, now - 400, 0.5)).strangle(30.0, 40.0, now);
    beat(&mut b, &m, now);
    assert_eq!(why(&b, 9), "Missed: the desk was away");
}

#[test]
fn of_one_minute_the_better_score_goes_first_and_one_btst_is_open_at_most() {
    let (mut b, now) = (Book::default(), t(1, 15, 21, 6));
    let sensex = || row(5, "p5v", "btst2", now - 1, 0.45, 1, 5000.0, 130_000.0, SOON, &[(-20, "PE", 82_400.0, 650.0, 650.0)]);
    let priced = |m: Market4, at| m.price("nifty", "2027-01-05|25300|PE", quote(119.9, 120.1, at)).price("sensex", "2027-01-05|82400|PE", quote(649.0, 651.0, at));
    // Nifty's signal is there first; Sensex has not been through this minute yet, so it waits
    let mut m = priced(Market4::new(now).signal("nifty", btst(1, now - 2, 0.3, 25_300.0)), now);
    m.0.get_mut("sensex").unwrap().step_at = now - 60;
    assert!(beat(&mut b, &m, now).is_empty() && b.trades.is_empty() && b.in_a_hurry());
    let m = priced(Market4::new(now + 3).signal("nifty", btst(1, now - 2, 0.3, 25_300.0)).signal("sensex", sensex()), now + 3);
    beat(&mut b, &m, now + 3);
    assert_eq!((b.trades.len(), b.trades[0].ix.as_str()), (1, "sensex"));
    assert_eq!(why(&b, 1), "A BTST is already open");
    // an index that stays silent holds nobody back for long
    let mut b = Book::default();
    let mut m = priced(Market4::new(now).signal("nifty", btst(1, now - 2, 0.3, 25_300.0)), now);
    m.0.remove("sensex");
    beat(&mut b, &m, now);
    assert!(b.trades.is_empty());
    beat(&mut b, &m, now + 11);
    assert_eq!(b.trades.len(), 1);
}

#[test]
fn an_option_that_is_hard_to_trade_is_waited_for_and_then_left() {
    let now = t(1, 11, 1, 6);
    let pe = "2027-01-05|25050|PE";
    let try_with = |q: Option<Quote>| {
        let mut b = Book::default();
        let at = |now: i64| {
            let mut m = Market4::new(now).signal("nifty", strangle(1, t(1, 11, 1, 4), 0.16)).strangle(30.0, 40.0, now);
            m.0.get_mut("nifty").unwrap().quotes.remove(pe);
            if let Some(q) = q {
                m = m.price("nifty", pe, Quote { at: q.at + now - t(1, 11, 1, 6), ..q });
            }
            m
        };
        beat(&mut b, &at(now), now);
        assert!(b.trades.is_empty() && b.looks.is_empty(), "it waits first");
        beat(&mut b, &at(now + 50), now + 50);
        assert!(b.trades.is_empty());
        why(&b, 1)
    };
    let good = quote(39.95, 40.05, now);
    assert_eq!(try_with(None), "Hard to trade, 25050 PE: no live price");
    assert_eq!(try_with(Some(quote(39.5, 40.5, now))), "Hard to trade, 25050 PE: price gap 2.5%");
    assert_eq!(try_with(Some(Quote { bid: f64::NAN, ..good })), "Hard to trade, 25050 PE: no buyer or no seller");
    assert_eq!(try_with(Some(Quote { bid_qty: 64.0, ..good })), "Hard to trade, 25050 PE: too few waiting at the price");
    // one lot of 65 is 5% of 1,300
    assert_eq!(try_with(Some(Quote { volume: 1299.0, ..good })), "Hard to trade, 25050 PE: too little traded today");
    assert_eq!(try_with(Some(Quote { at: now - 200, ..good })), "Hard to trade, 25050 PE: the price is old");
    // a market that gets better in time is taken
    let mut b = Book::default();
    let m = |q, now| Market4::new(now).signal("nifty", strangle(1, t(1, 11, 1, 4), 0.16)).strangle(30.0, 40.0, now).price("nifty", pe, q);
    beat(&mut b, &m(quote(39.0, 41.0, now), now), now);
    beat(&mut b, &m(quote(39.95, 40.05, now + 30), now + 30), now + 30);
    assert_eq!(b.trades.len(), 1);
    // on an option of a few rupees two ticks are fine
    assert_eq!(app::main_book::liquid(Some(&quote(2.25, 2.35, now)), -65, now), None);
}

#[test]
fn midcap_goes_to_the_strikes_that_trade_and_sensex_by_the_real_lot() {
    let (mut b, now) = (Book::default(), t(1, 15, 21, 6));
    let mid = row(1, "p5b", "btst", now - 2, 0.34, 1, 5500.0, 136_000.0, SOON, &[(-120, "PE", 14_275.0, 250.0, 250.0)]);
    let m = Market4::new(now).signal("midcpnifty", mid).price("midcpnifty", "2027-01-05|14300|PE", quote(259.0, 261.0, now));
    beat(&mut b, &m, now);
    assert_eq!((b.trades[0].legs[0].x, b.trades[0].legs[0].inn), (14_300.0, 259.0));
    assert_eq!(b.wanted()["midcpnifty"], ["2027-01-05|14300|PE"]);
    // the exchange's lot is 25 and the models' book counts with 20: a quarter more of everything
    let mut r = row(2, "p5m", "multiday", now, 0.5, 3, 1500.0, 130_000.0, SOON, &[(-20, "CE", 83_500.0, 145.0, 145.0)]);
    r["real_lot"] = json!(1.25);
    let s = Signal::from("sensex", &r).unwrap();
    assert_eq!((s.legs[0].q, s.risk1, s.margin1, s.target1), (-25, 1875.0, 162_500.0, 3750.0));
}

#[test]
fn a_trade_already_on_the_real_lot_is_not_scaled_again() {
    let now = t(4, 11, 1, 4);
    let of = |lot: i64, margin1: f64, real: f64| {
        let mut r = row(1, "p5m", "multiday", now, 0.5, 2, 75.0 * lot as f64, margin1, SOON, &[(-lot, "CE", 83_500.0, 145.0, 145.0), (-lot, "PE", 82_500.0, 140.0, 140.0)]);
        r["real_lot"] = json!(real);
        Signal::from("sensex", &r).unwrap()
    };
    let (old, new) = (of(20, 200_000.0, 1.25), of(25, 250_000.0, 1.0));
    assert_eq!(format!("{new:?}"), format!("{old:?}")); // (no closing price yet: NaN)
    assert_eq!((new.legs[0].q, new.legs[1].q, new.risk1, new.margin1), (-25, -25, 1875.0, 250_000.0));
    // a strangle's margin of 2.8 lakh on 20 is 3.5 lakh on 25: still a margin, not a sold put's whole loss
    assert_eq!(of(25, 350_000.0, 1.0).margin1, of(20, 280_000.0, 1.25).margin1);
    assert_eq!(of(25, 350_000.0, 1.0).margin1, 350_000.0);
    assert!(approx(of(25, 2_000_000.0, 1.0).margin1, 180_000.0) && approx(of(20, 1_600_000.0, 1.25).margin1, 180_000.0));
    // the lot a trade was opened with: its strategy's multiplier, where a leg may be two options a lot
    assert_eq!(app::main_book::lot_of_row(&json!({"lots": 3, "legs": [{"q": -150, "mult": 25}]})), Some(25));
    assert_eq!(app::main_book::lot_of_row(&json!({"lots": 3, "legs": [{"q": -60}]})), Some(20));
    assert_eq!(app::main_book::lot_of_row(&json!({"lots": 3, "legs": []})), None);
    // and its message counts lots by it, whatever the lot is today
    let said = |legs: Value| {
        let r = json!({"name": "short_strangle", "lots": 3, "legs": legs.to_string()});
        opening::algo_live::alert_trade(r.as_object().unwrap()).1
    };
    assert!(said(json!([{"q": -150, "k": "CE", "x": 83_500.0, "in": 10.0, "mult": 25}])).starts_with("Sell 6 × "));
    assert!(said(json!([{"q": -75, "k": "CE", "x": 83_500.0, "in": 10.0}])).starts_with("Sell 3 × "));
    assert!(said(json!([{"q": -60, "k": "CE", "x": 83_500.0, "in": 10.0}])).starts_with("Sell 3 × "));
}

#[test]
fn stop_target_trail_and_the_third_day() {
    let src = || strangle(1, t(1, 11, 1, 4), 0.16);
    // (the strangle came in at 69.90 in all; a rupee is Rs 65)
    let run = |marks: &[f64]| {
        let (mut b, mut told) = (with_strangle(), vec![]);
        for (n, both) in marks.iter().enumerate() {
            let now = t(1, 11, 5, 0) + 60 * n as i64;
            told.extend(beat(&mut b, &Market4::new(now).signal("nifty", src()).strangle(both / 2.0, both / 2.0, now), now));
        }
        (b.trades[0].clone(), told)
    };
    let (tr, told) = run(&[80.0, 94.0, 95.0]);
    assert_eq!((tr.open, tr.reason.as_str(), told), (false, "stop", vec!["main-close-1".to_string()]));
    // bought back at the ask, both legs, with every charge
    assert!(approx(tr.gross, -65.0 * (95.1 - 69.9)) && tr.costs > 90.0 && approx(tr.net, tr.gross - tr.costs), "{tr:?}");
    let (tr, _) = run(&[40.0, 19.8]);
    assert_eq!((tr.open, tr.reason.as_str()), (false, "target"));
    // 1.5R up (Rs 2,437.50): the stop follows 0.75R behind the best, and says so once
    let (tr, told) = run(&[45.0, 32.0, 31.0, 36.0]);
    assert!(tr.open && tr.trailing() && approx(tr.floor(), 65.0 * 38.9 - 0.75 * 1625.0), "{tr:?}");
    assert_eq!(told, ["main-trail-1"]);
    let (tr, told) = run(&[45.0, 32.0, 31.0, 36.0, 50.0]);
    assert!(!tr.open && tr.reason == "trail" && tr.net > 1000.0, "{tr:?}");
    assert_eq!(told, ["main-trail-1", "main-close-1"]);
    // Friday, Monday, Tuesday: closed at 15:20 on the third session, not before
    let mut b = with_strangle();
    for (day, h, m, open) in [(1, 15, 25, true), (4, 15, 25, true), (5, 15, 19, true), (5, 15, 20, false)] {
        let now = t(day, h, m, 0);
        beat(&mut b, &Market4::new(now).signal("nifty", src()).strangle(28.0, 38.0, now), now);
        assert_eq!(b.trades[0].open, open, "{day} {h}:{m}");
    }
    assert_eq!(b.trades[0].reason, "day3");
    // no price: nothing is decided on an old one
    let mut b = with_strangle();
    let now = t(1, 12, 0, 0);
    beat(&mut b, &Market4::new(now).signal("nifty", src()).strangle(90.0, 90.0, now - 300), now);
    assert!(b.trades[0].open);
}

#[test]
fn without_a_chain_price_the_model_s_own_price_stands_in_by_the_time_it_was_read() {
    let mut b = with_strangle();
    let now = t(1, 11, 0, 0);
    // looked at by the model at 9:21, priced ten seconds ago: used
    let mut r = strangle(1, t(1, 9, 21, 4), 0.3);
    r["legs"][0]["now"] = json!(20.0);
    r["legs"][1]["now"] = json!(30.0);
    r["priced_ts"] = json!(now - 10);
    beat(&mut b, &Market4::new(now).signal("nifty", r.clone()), now);
    assert_eq!(b.trades[0].priced_ts, now);
    let made = b.trades[0].pnl;
    assert!(made > 1000.0, "{made}");
    // a price of an hour ago says nothing about now
    let later = now + 3600;
    r["legs"][0]["now"] = json!(90.0);
    beat(&mut b, &Market4::new(later).signal("nifty", r), later);
    assert!(b.trades[0].open && b.trades[0].pnl == made && b.trades[0].priced_ts == now);
}

#[test]
fn a_btst_without_margin_takes_the_place_of_a_trade_in_profit() {
    let now = t(1, 15, 21, 6);
    let try_at = |ce: f64, pe: f64| {
        let mut b = with_strangle();
        let m = Market4::new(now).signal("nifty", strangle(1, t(1, 11, 1, 4), 0.16)).signal("nifty", btst(2, now - 2, 0.3, 25_300.0)).strangle(ce, pe, now).price("nifty", "2027-01-05|25300|PE", quote(119.9, 120.1, now));
        let told = beat(&mut b, &m, now);
        (b, told)
    };
    // Rs 650 up is 0.4R: not enough
    let (b, _) = try_at(25.0, 34.9);
    assert!(b.trades.len() == 1 && b.trades[0].open);
    assert_eq!(why(&b, 2), "Margin short: needs ₹1,30,000, ₹1,10,000 free");
    let (b, told) = try_at(22.0, 30.0);
    assert_eq!(told, ["main-close-1", "main-open-2"]);
    assert!(b.trades[0].reason == "swap" && b.trades[0].net > 0.0 && b.trades[1].open && b.used() == 130_000.0);
    // the BTST leaves when its model's book does
    let mut b = b;
    let now = t(4, 9, 30, 5);
    let mut r = btst(2, t(1, 15, 21, 4), 0.3, 25_300.0);
    r["status"] = json!("closed");
    r["exit_ts"] = json!(now - 1);
    r["reason"] = json!("time");
    beat(&mut b, &Market4::new(now).signal("nifty", r).price("nifty", "2027-01-05|25300|PE", quote(99.9, 100.1, now)), now);
    let tr = &b.trades[1];
    assert!(!tr.open && tr.reason == "time" && approx(tr.gross, 65.0 * (119.9 - 100.1)), "{tr:?}");
    assert_eq!(b.record().0, 2);
}

#[test]
fn paused_or_closed_it_takes_nothing_and_still_looks_after_what_is_open() {
    let mut b = with_strangle();
    b.paused = true;
    let now = t(1, 15, 21, 6);
    let m = Market4::new(now).signal("nifty", btst(2, now - 2, 0.3, 25_300.0)).signal("nifty", strangle(1, t(1, 11, 1, 4), 0.16)).strangle(60.0, 60.0, now);
    beat(&mut b, &m, now);
    assert_eq!(why(&b, 2), "New trades are paused");
    assert_eq!(b.trades[0].reason, "stop");
    let mut b = with_strangle();
    let now = t(1, 15, 30, 5);
    let m = Market4::new(now).signal("nifty", btst(3, now - 5, 0.3, 25_300.0)).strangle(90.0, 90.0, now);
    b.beat(&m.0, now, false, &sessions);
    assert!(b.trades[0].open && b.trades[0].pnl < -5000.0, "valued, not closed");
    assert_eq!(why(&b, 3), "The market had closed");
}

// ---- the desk around it --------------------------------------------------------------------------------------------

/// The live feed of a desk: a chain whose rows have lost their bid and ask to the stream, and the market kept apart.
struct LiveFeed(ChainFrame);

impl DeskFeed for LiveFeed {
    fn name(&self) -> String {
        "indstocks".into()
    }
    fn fetch_frame(&self, now: &Dt) -> FeedResult<ChainFrame> {
        Ok(ChainFrame { ts: *now, ..self.0.clone() })
    }
    fn status(&self) -> Value {
        json!({})
    }
    fn lot_of(&self, _expiry: NaiveDate) -> Option<f64> {
        Some(65.0)
    }
    fn chain_extra(&self, _expiry: NaiveDate) -> Option<Arc<ChainExtra>> {
        let one = |bid: f64| Market { bid, ask: bid + 0.1, bid_qty: 6500.0, ask_qty: 6500.0, volume: 1e6, ltp: bid };
        let market = [((strike_key(25_550.0), Kind::Upper), one(30.0)), ((strike_key(25_050.0), Kind::Lower), one(40.0))].into_iter().collect();
        Some(Arc::new(ChainExtra { market, at: self.0.ts.timestamp(), ..Default::default() }))
    }
}

/// The exchange's list has another lot than the desk's table: 80 for one expiry, and nothing on the others.
struct NewLot(LiveFeed);

impl DeskFeed for NewLot {
    fn name(&self) -> String {
        self.0.name()
    }
    fn fetch_frame(&self, now: &Dt) -> FeedResult<ChainFrame> {
        self.0.fetch_frame(now)
    }
    fn status(&self) -> Value {
        self.0.status()
    }
    fn lot_of(&self, expiry: NaiveDate) -> Option<f64> {
        (dcore::clock::date_iso(expiry) == SOON).then_some(80.0)
    }
}

#[test]
fn the_contract_list_s_lot_reaches_the_books_and_each_row_says_how_far_off_it_is() {
    let dir = TmpDir::new("real_lot");
    let clock = TestClock::new(at(2027, 1, 1, 11, 1));
    let d = desk_with(&dir, 7, app::state::DeskOptions { skip_broker_restore: true, ..clock.options() });
    get(&d, "/data/algo"); // makes the books' tables
    for (id, q) in [(1, 195), (2, 240)] {
        let legs = json!([{"q": -q, "k": "CE", "x": 25550.0, "e": SOON, "in": 31.0, "now": 31.0, "mult": q / 3}]).to_string();
        d.store
            .conn()
            .execute(
                "INSERT INTO live_trades (id, sim, piece, style, kind, side, name, legs, lots, entry_ts, risk, margin, pred, pnl_target, status, expiry, checked_ts) \
                 VALUES (?, 'p5m', 'multiday', 'multiday', 'strategy', 0, 'short_call', ?, 3, ?, 4875.0, 420000.0, 0.16, 9750.0, 'open', ?, ?)",
                rusqlite::params![id, legs, t(1, 11, 1, 4), SOON, t(1, 11, 1, 4)],
            )
            .unwrap();
    }
    let mut frame = ChainFrame::new(clock.now(), 25_300.0);
    frame.source = "indstocks".into();
    d.with_inner(|g| {
        g.live_frame = Some(Arc::new(frame.clone()));
        g.live_feed = Some(Arc::new(NewLot(LiveFeed(frame.clone()))));
    });
    // a trade opened on 65 is 80/65 short of the real one, a trade opened on 80 is it already
    let rows = get(&d, "/data/main_feed")["rows"].clone();
    assert_eq!((rows[0]["real_lot"].as_f64(), rows[1]["real_lot"].as_f64()), (Some(80.0 / 65.0), Some(1.0)));
    for r in rows.as_array().unwrap() {
        assert_eq!(Signal::from("nifty", r).unwrap().legs[0].q, -80);
    }
    // what new trades are sized with: the list's lot where it has one
    let (soon, later) = (dcore::clock::parse_date(SOON).unwrap(), NaiveDate::from_ymd_opt(2027, 1, 25).unwrap());
    d.algo_auto.know_lots(&app::background::AlgoAdapter(d.clone()), Some(&[soon, later])).unwrap();
    assert_eq!(d.algo_auto.engine.lock().as_ref().unwrap().lots, [(soon, 80)].into());
    // the broker is away for a moment: what it said still holds
    d.with_inner(|g| g.live_feed = None);
    d.algo_auto.know_lots(&app::background::AlgoAdapter(d.clone()), Some(&[soon, later])).unwrap();
    assert_eq!(d.algo_auto.engine.lock().as_ref().unwrap().lots, [(soon, 80)].into());
}

#[derive(Clone, Default)]
struct Told(Arc<Mutex<Vec<String>>>);

impl Transport for Told {
    fn post_json(&self, _url: &str, body: &[u8], _timeout: f64) -> Result<(u16, Vec<u8>), TransportError> {
        let v: Value = serde_json::from_slice(body).unwrap_or_default();
        self.0.lock().unwrap().push(v["text"].as_str().unwrap_or("").to_string());
        Ok((200, br#"{"ok": true, "result": {"message_id": 1}}"#.to_vec()))
    }
}

#[test]
fn the_desk_runs_saves_tells_and_shows_it() {
    let dir = TmpDir::new("main_algo");
    let clock = TestClock::new(at(2027, 1, 1, 11, 1));
    clock.set(at(2027, 1, 1, 11, 1) + chrono::Duration::seconds(6));
    let options = || app::state::DeskOptions { skip_broker_restore: true, ..clock.options() };
    let d = desk_with(&dir, 7, options());
    // a desk that does not run it says so, and its widget is as before
    assert_eq!(get(&d, "/data/main_algo"), json!({"on": false}));
    assert_eq!((d.main_on(), d.main_totals()), (false, None));
    assert_eq!(call(&d, "POST", "/data/main_algo", Some(&json!({"action": "pause"}))).0, 400);

    // what an index answers: the model books' trades of today, nothing of the other profiles, and their market
    get(&d, "/data/algo"); // makes the books' tables
    let put = |id: i64, sim: &str, ts: i64| {
        let legs = json!([{"q": -195, "k": "CE", "x": 25550.0, "e": SOON, "in": 31.0, "now": 31.0}, {"q": -195, "k": "PE", "x": 25050.0, "e": SOON, "in": 39.0, "now": 39.0}]).to_string();
        d.store
            .conn()
            .execute(
                "INSERT INTO live_trades (id, sim, piece, style, kind, side, name, legs, lots, entry_ts, risk, margin, pred, pnl_target, status, expiry, checked_ts) \
                 VALUES (?, ?, 'multiday', 'multiday', 'strategy', 0, 'short_strangle', ?, 3, ?, 4875.0, 420000.0, 0.16, 9750.0, 'open', ?, ?)",
                rusqlite::params![id, sim, legs, ts, SOON, ts],
            )
            .unwrap();
    };
    put(1, "p5m", t(1, 11, 1, 4));
    d.store.conn().execute("UPDATE live_trades SET spot_in = 25290.5, stop = 25100.0, target = 25600.0, trail = 1 WHERE id = 1", []).unwrap();
    put(2, "p4", t(1, 11, 1, 4));
    put(3, "p5m", t(1, 11, 1, 4) - 86_400);
    let mut frame = ChainFrame::new(clock.now(), 25_300.0);
    frame.source = "indstocks".into();
    d.with_inner(|g| {
        g.live_frame = Some(Arc::new(frame.clone()));
        g.live_feed = Some(Arc::new(LiveFeed(frame.clone())));
    });
    d.algo_auto.set_live_status(json!({"state": "running", "at": "2027-01-01T11:01:04+05:30"}));
    let mine = get(&d, "/data/main_feed");
    let ids = |v: &Value| v["rows"].as_array().unwrap().iter().map(|r| r["id"].as_i64().unwrap()).collect::<Vec<_>>();
    assert_eq!(ids(&mine), [1]);
    assert_eq!((mine["ix"].as_str(), mine["step_at"].as_i64(), mine["spot"].as_f64()), (Some("nifty"), Some(t(1, 11, 1, 4)), Some(25_300.0)));
    assert_eq!(mine["quotes"]["2027-01-05|25550|CE"], json!([30.0, 30.1, 6500.0, 6500.0, 1e6, 30.0, clock.now().timestamp()]));
    assert_eq!(ids(&get(&d, "/data/main_feed?follow=3&c=2027-01-05%7C25050%7CPE,junk")), [1, 3]);

    // the book starts, and the first round takes it
    let sent = Told::default();
    let notifier = |d: &app::state::DeskState| {
        let client = TelegramClient::with_transport("1234567:test-only-made-up-token-for-this-file", "http://telegram.invalid", 5.0, Arc::new(sent.clone())).expect("client");
        let n = Arc::new(Notifier::with_categories(client, "9001", ["algo".to_string()].into(), NotifierOptions { sync: true, ..Default::default() }));
        d.set_notifier(Some(n), None);
    };
    notifier(&d);
    d.main_load().unwrap();
    let round = |d: &app::state::DeskState| {
        let silent = || Ok(json!({"step_at": clock.now().timestamp(), "rows": [], "quotes": {}}));
        d.main_take(vec![("nifty", Ok(get(d, "/data/main_feed?follow=1&c=2027-01-05%7C25550%7CCE,2027-01-05%7C25050%7CPE"))), ("banknifty", silent()), ("midcpnifty", silent()), ("sensex", Err("no answer".into()))])
    };
    // Sensex is silent: a little wait first
    assert_eq!(round(&d), 1.0);
    clock.set(at(2027, 1, 1, 11, 1) + chrono::Duration::seconds(17));
    assert_eq!(round(&d), 1.0); // signals come in the first half of a minute
    let v = get(&d, "/data/main_algo");
    assert_eq!((v["open"][0]["levels"]["spot_in"].as_f64(), v["open"][0]["levels"]["stop"].as_f64()), (Some(25_290.5), Some(25_100.0)));
    assert!(v["open"][0]["costs_now"].as_f64().unwrap() > 0.0);
    // the trail of a multi-day trade is on its own P and L: from 1.5 times its risk, half of that behind the best
    let (o, risk) = (&v["open"][0], v["open"][0]["risk"].as_f64().unwrap());
    assert_eq!((o["levels"]["trail"].as_bool(), o["levels"]["moved"].as_bool(), o["trailing"].as_bool()), (Some(true), Some(false), Some(false)));
    assert_eq!((o["trail_from"].as_f64(), o["trail_behind"].as_f64(), o["floor"].as_f64()), (Some(1.5 * risk), Some(0.75 * risk), Some(-risk)));
    assert_eq!((v["n_open"].as_i64(), v["used"].as_f64(), v["free"].as_f64()), (Some(1), Some(140_000.0), Some(CAPITAL - 140_000.0)));
    assert_eq!((v["open"][0]["words"].as_str(), v["open"][0]["day"].as_i64(), v["looks"][0]["why"].as_str()), (Some("Short strangle"), Some(1), Some("Taken, 1 lot")));
    assert_eq!(v["open"][0]["ticket"][0], json!({"side": "SELL", "contract": "2027-01-05|25550|CE", "qty": 65, "limit": 30.0}));
    // told at once, with how long it took
    let first = sent.0.lock().unwrap().clone();
    assert!(first.len() == 1 && first[0].contains("Nifty Short strangle") && first[0].contains("Main algo"), "{first:?}");
    assert!(v["told"][0]["key"] == "main-open-1" && v["told"][0]["seconds"].as_f64().unwrap() < 5.0, "{}", v["told"]);

    // the phone widget: this book and no other
    let w = d.widget_status().unwrap().fno.unwrap();
    assert_eq!((w.open_positions, w.closed_today), (1, 0));
    assert_eq!(w.total_pnl, v["open_pnl"].as_f64().unwrap().round() as i64);

    clock.set(at(2027, 1, 1, 11, 1) + chrono::Duration::seconds(40));
    assert_eq!(round(&d), 3.0);

    // the same book after a restart, and no second trade on the same signal
    assert_eq!(post(&d, "/data/main_algo", &json!({"action": "pause"}))["paused"], true);
    drop(d);
    let d = desk_with(&dir, 7, options());
    d.with_inner(|g| {
        g.live_frame = Some(Arc::new(frame.clone()));
        g.live_feed = Some(Arc::new(LiveFeed(frame.clone())));
    });
    notifier(&d);
    d.main_load().unwrap();
    round(&d);
    let again = get(&d, "/data/main_algo");
    assert_eq!((again["paused"].as_bool(), again["since"].as_str()), (Some(true), Some("2027-01-01")));
    assert_eq!((&again["open"][0]["ticket"], again["looks"].as_array().unwrap().len()), (&v["open"][0]["ticket"], 1));
    assert_eq!(sent.0.lock().unwrap().len(), 1);

    // after the close: the day in one message, once
    clock.set(at(2027, 1, 1, 15, 35));
    round(&d);
    round(&d);
    let all = sent.0.lock().unwrap().clone();
    assert!(all.len() == 2 && all[1].contains("Main algo today") && all[1].contains("1 opened"), "{all:?}");
    assert_eq!(ist(clock.now().timestamp()).date().to_string(), "2027-01-01");
}

/// What the page tells of a trade: where its index stood, what closes it, its charges and the worst it was at.
#[test]
fn a_trade_keeps_the_index_its_stops_and_its_lowest() {
    let in_ = t(4, 15, 25, 0);
    let told = |spot: f64, status: &str| {
        let mut r = btst(7, in_, 0.5, 25_300.0);
        for (k, v) in [("spot_in", json!(25_301.9)), ("stop", json!(25_150.4)), ("target", json!(25_604.8)), ("prem_stop", json!(240.0)), ("status", json!(status)), ("reason", json!("time"))] {
            r[k] = v;
        }
        (r, spot)
    };
    let mut b = Book::default();
    let mut round = |b: &mut Book, now: i64, mid: f64, (r, spot): (Value, f64)| {
        let mut m = Market4::new(now).signal("nifty", r).price("nifty", "2027-01-05|25300|PE", quote(mid - 0.05, mid + 0.05, now));
        m.0.get_mut("nifty").unwrap().spot = spot;
        b.beat(&m.0, now, true, &sessions);
    };
    round(&mut b, in_ + 5, 120.0, told(25_300.0, "open"));
    assert_eq!(b.trades.len(), 1, "{:?}", b.looks);
    round(&mut b, in_ + 20, 130.0, told(25_280.0, "open"));
    round(&mut b, in_ + 40, 110.0, told(25_320.0, "open"));
    let t0 = b.trades[0].clone();
    assert_eq!((t0.levels.spot_in, t0.levels.stop, t0.levels.target, t0.levels.prem), (25_301.9, 25_150.4, 25_604.8, 240.0));
    assert!(t0.low < -600.0 && t0.pnl > 600.0 && t0.peak >= t0.pnl, "{} {} {}", t0.low, t0.pnl, t0.peak);
    assert!(t0.costs_now() > 0.0);
    round(&mut b, in_ + 60, 111.0, told(25_333.0, "closed"));
    let done = &b.trades[0];
    assert!(!done.open && done.levels.spot_out == 25_333.0 && done.levels.stop == 25_150.4, "{done:?}");
    // saved and read again it says the same, and one saved before these were written down is asked for once more
    let again = app::main_book::Trade::from(&done.json()).unwrap();
    assert_eq!((again.levels, again.low), (done.levels, done.low));
    let mut older = done.json();
    older.as_object_mut().unwrap().retain(|k, _| k != "levels" && k != "low");
    let mut b = Book::load(vec![app::main_book::Trade::from(&older).unwrap()], vec![], false);
    assert_eq!(b.followed("nifty"), vec![7]);
    round(&mut b, in_ + 80, 111.0, told(25_333.0, "closed"));
    assert_eq!(b.trades[0].levels.spot_in, 25_301.9);
    assert!(b.trades[0].low.is_nan() && b.followed("nifty").is_empty());
}

#[test]
fn no_trade_is_without_a_stop_and_a_target_at_the_option_s_own_price() {
    let now = t(1, 11, 1, 6);
    // one sold call, risk Rs 1,300 on 65: the stop 20 above, the target 40 below
    let call = || row(1, "p5m", "multiday", now - 2, 0.3, 1, 1300.0, 130_000.0, SOON, &[(-65, "CE", 25_550.0, 100.0, 100.0)]);
    let at = |p: f64, now: i64| Market4::new(now).signal("nifty", call()).price("nifty", "2027-01-05|25550|CE", quote(p - 0.05, p + 0.05, now));
    let mut b = Book::default();
    let told = b.beat(&at(100.05, now).0, now, true, &sessions);
    assert!(told[0].1.contains("SL ₹120.00 · target ₹60.00"), "{}", told[0].1);
    let g = b.trades[0].guards[0];
    assert_eq!((b.trades[0].guards.len(), g.sl, g.limit, g.target, g.moves), (1, 120.0, 132.0, 60.0, 0));
    // nothing moves while the trade's own stop stands still
    beat(&mut b, &at(80.0, now + 600), now + 600);
    assert_eq!((b.trades[0].guards[0].sl, b.trades[0].guards[0].moves), (120.0, 0));
    // 1.5R up: the stop's order follows at once, 0.75R (15 rupees) behind the best, and the message says where it is
    let told = b.beat(&at(69.0, now + 610).0, now + 610, true, &sessions);
    assert!(told[0].0 == "main-trail-1" && told[0].1.contains("SL ₹84.00 · target ₹60.00"), "{told:?}");
    beat(&mut b, &at(65.0, now + 620), now + 620);
    beat(&mut b, &at(68.0, now + 630), now + 630);
    assert_eq!((b.trades[0].guards[0].sl, b.trades[0].guards[0].moves), (80.0, 2));
    // it survives the desk's restart, and its order closes it
    let again = app::main_book::Trade::from(&b.trades[0].json()).unwrap();
    assert_eq!(again.guards, b.trades[0].guards);
    b.trades = vec![again];
    beat(&mut b, &at(81.0, now + 640), now + 640);
    let tr = &b.trades[0];
    assert_eq!((tr.open, tr.reason.as_str(), tr.by_order, tr.jumped), (false, "trail", Some(0), false));
    // opened far above the stop: closed at the price there is, and it says that the order's limit was passed
    let mut b = Book::default();
    beat(&mut b, &at(100.05, now), now);
    let next = t(4, 9, 16, 30);
    let told = b.beat(&at(150.0, next).0, next, true, &sessions);
    assert!(b.trades[0].jumped && approx(b.trades[0].legs[0].out, 150.05) && told[0].1.contains("jumped past"), "{told:?}");
    // a stop less than two steps away is no stop: no trade
    let (mut b, mut r) = (Book::default(), call());
    r["risk"] = json!(3.0);
    beat(&mut b, &Market4::new(now).signal("nifty", r).price("nifty", "2027-01-05|25550|CE", quote(100.0, 100.1, now)), now);
    assert!(b.trades.is_empty());
    assert_eq!(why(&b, 1), "No SL and target could be set");
}

#[test]
fn a_btst_s_orders_are_its_index_levels_in_the_option_s_price() {
    let now = t(1, 15, 21, 6);
    let with = |stop: f64, moved: i64, prem: f64| {
        let mut r = btst(2, now - 2, 0.3, 25_350.0);
        for (k, v) in [("spot_in", 25_300.0), ("stop", stop), ("target", 25_600.0), ("prem_stop", prem)] {
            r[k] = json!(v);
        }
        r["trail"] = json!(1);
        r["moved"] = json!(moved);
        r
    };
    let sig = |stop: f64, moved: i64| with(stop, moved, 240.0);
    let at = |spot: f64, p: f64, stop: f64, moved: i64, now: i64| {
        let mut m = Market4::new(now).signal("nifty", sig(stop, moved)).price("nifty", "2027-01-05|25350|PE", quote(p - 0.1, p + 0.1, now));
        m.0.get_mut("nifty").unwrap().spot = spot;
        m
    };
    let mut b = Book::default();
    beat(&mut b, &at(25_300.0, 120.0, 25_200.0, 0, now), now);
    let g = b.trades[0].guards[0];
    // 100 points down a put at the money gains more than half of them, 300 up it loses most of its price
    assert!(g.sl > 170.0 && g.sl < 195.0 && g.target > 10.0 && g.target < 60.0, "{g:?}");
    // the index has no price yet, as in a desk's first seconds: no order is made up, and no trade taken, until it has one
    let mut early = Book::default();
    beat(&mut early, &at(0.0, 120.0, 25_200.0, 0, now), now);
    assert!(early.trades.is_empty() && early.in_a_hurry());
    beat(&mut early, &at(25_300.0, 120.0, 25_200.0, 0, now + 2), now + 2);
    early.trades[0].guards.clear();
    let shut = t(2, 1, 9, 0);
    early.beat(&at(0.0, 120.0, 25_200.0, 0, shut).0, shut, false, &sessions);
    assert!(early.trades[0].guards.is_empty());
    early.beat(&at(25_300.0, 120.0, 25_200.0, 0, shut + 20).0, shut + 20, false, &sessions);
    assert!(early.trades[0].guards[0].target > 10.0);
    // further away than the planned risk (Rs 5,000 on 65, sold at 119.90): that one counts, or the option's own price stop
    let mut far = Book::default();
    beat(&mut far, &at(25_300.0, 120.0, 24_900.0, 0, now), now);
    assert_eq!(far.trades[0].guards[0].sl, 196.8);
    let (mut own, mut m) = (Book::default(), at(25_300.0, 120.0, 24_900.0, 0, now));
    m.0.get_mut("nifty").unwrap().signals = vec![Signal::from("nifty", &with(24_900.0, 0, 150.0)).unwrap()];
    beat(&mut own, &m, now);
    assert_eq!(own.trades[0].guards[0].sl, 150.0);
    // the model moves its stop up: the order goes with it, at once, and it is told once
    let told = beat(&mut b, &at(25_450.0, 70.0, 25_350.0, 1, now + 60), now + 60);
    let h = b.trades[0].guards[0];
    assert!(told == ["main-trail-1"] && h.sl < 125.0 && h.sl > 70.0 && h.moves == 1, "{told:?} {h:?}");
    assert!(beat(&mut b, &at(25_450.0, 70.0, 25_350.0, 1, now + 65), now + 65).is_empty());
    // without the index's price it stays where it is, and still closes the trade
    beat(&mut b, &at(0.0, 75.0, 25_350.0, 1, now + 400), now + 400);
    assert_eq!(b.trades[0].guards[0], h);
    beat(&mut b, &at(0.0, 130.0, 25_350.0, 1, now + 410), now + 410);
    assert_eq!((b.trades[0].open, b.trades[0].reason.as_str()), (false, "trail"));
}

#[test]
fn a_strangle_s_sides_each_have_their_own_orders_further_out_than_the_desk_closes_it() {
    let mut b = with_strangle();
    let (tr, units) = (b.trades[0].clone(), 65.0);
    assert_eq!(tr.guards.len(), 2);
    for (g, l) in tr.guards.iter().zip(&tr.legs) {
        // 1.5R against it, and 2.5R for it (never below one price step)
        assert!((g.sl - (l.inn + 1.5 * 1625.0 / units)).abs() < 0.03 && g.target == 0.05, "{g:?}");
    }
    // one side alone runs over its order between two looks of the desk: all of it is closed
    let now = t(1, 11, 2, 0);
    beat(&mut b, &Market4::new(now).signal("nifty", strangle(1, t(1, 11, 1, 4), 0.16)).strangle(70.0, 20.0, now), now);
    let tr = &b.trades[0];
    assert!(!tr.open && tr.reason == "stop" && tr.by_order == Some(0) && tr.legs.iter().all(|l| l.out.is_finite()), "{tr:?}");
}
