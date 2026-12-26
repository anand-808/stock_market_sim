//! The Stocks side's simulator: its own baskets, exits, levels, GTTs, what-if and archive on the stock trades alone, and
//! nothing of a trade made before it existed lost or changed.
mod common;

use common::{at, cfg, sim_expiries};
use dcore::clock::Dt;
use feeds::feeds::{BrokerFeed, SyntheticFeed, SyntheticOptions};
use parking_lot::Mutex;
use serde_json::{json, Value};
use sim::simlab::SimulationSession;
use sim::stocklab::{is_stock, order_risk, StockGtt, StockLeg};
use std::sync::Arc;

struct Lab {
    lab: SimulationSession,
    clock: Arc<Mutex<Dt>>,
}

fn lab() -> Lab {
    let clock = Arc::new(Mutex::new(at(11, 30, 10, 0)));
    let c = clock.clone();
    let mut lab = SimulationSession::new(&cfg());
    lab.clock = Some(Arc::new(move || *c.lock()));
    Lab { lab, clock }
}

fn share() -> Value {
    json!({"name": "Reliance Industries", "symbol": "RELIANCE", "segment": "EQUITY", "exchange": "NSE", "ws_code": "NSE:2885", "rest_code": "NSE_2885", "id": "2885"})
}

fn option(strike: f64, kind: &str) -> Value {
    let id = format!("8{}{}", strike as i64, if kind == "CE" { 1 } else { 2 });
    json!({"name": format!("RELIANCE 29 DEC {strike} {}", if kind == "CE" { "CALL" } else { "PUT" }), "symbol": format!("RELIANCE-Dec2026-{strike}-{kind}"), "segment": "FNO", "exchange": "NSE",
           "instrument_type": "OPT", "expiry": "2026-12-29", "strike": strike, "option_type": kind, "ws_code": format!("NFO:{id}"), "rest_code": format!("NFO_{id}"), "id": id, "lot_size": 500})
}

fn bank() -> Value {
    json!({"name": "BANKNIFTY 29 DEC 59500 PUT", "symbol": "BANKNIFTY-Dec2026-59500-PE", "segment": "FNO", "exchange": "NSE", "instrument_type": "OPT", "expiry": "2026-12-29", "strike": 59500, "option_type": "PE",
           "ws_code": "NFO:91001", "rest_code": "NFO_91001", "id": "91001"})
}

fn leg(instrument: Value, side: &str, qty: f64, price: f64) -> StockLeg {
    StockLeg { instrument, side: side.into(), qty, price, source: "live".into() }
}

fn near(a: &Value, b: f64) -> bool {
    a.as_f64().is_some_and(|a| (a - b).abs() < 0.011)
}

fn row<'a>(s: &'a Value, id: &str) -> &'a Value {
    s["positions"].as_array().unwrap().iter().find(|p| p["trade_id"] == id).unwrap_or_else(|| panic!("no {id} in {}", s["positions"]))
}

/// A price for a contract, then everything that waits on one.
fn price(l: &mut SimulationSession, code: &str, px: f64) {
    l.mark_outright(code, px, "live");
    l.mark_stock_gtt(code, px);
    l.check_stocks();
}

#[test]
fn what_is_a_stock() {
    for (inst, kind, want) in [
        (share(), "stock", true),
        (option(2960.0, "CE"), "option", true),
        (bank(), "option", false),
        (json!({"symbol": "NIFTY-Dec2026-25000-CE", "option_type": "CE", "expiry": "2026-12-29"}), "option", false),
        (json!({"name": "SENSEX 24 DEC 82000 CALL", "option_type": "CE", "expiry": "2026-12-24"}), "option", false),
        (json!({"symbol": "BAJAJ-AUTO-Dec2026-9000-CE", "option_type": "CE", "expiry": "2026-12-29"}), "option", true),
        (json!({"symbol": "NIFTYBEES", "segment": "EQUITY"}), "stock", true),
        (json!({"symbol": "NIFTY 50"}), "index", false),
        (json!({"symbol": "GOLD-Feb2027-FUT", "exchange": "MCX", "expiry": "2027-02-05"}), "future", false),
    ] {
        assert_eq!(is_stock(&inst, kind), want, "{inst}");
    }
}

#[test]
fn trades_made_before_the_book_come_into_it_unchanged_and_a_picked_spread_is_one_basket() {
    let mut l = lab();
    // saved by the program before this one: none of the new fields
    let old = |id: &str, title: &str, inst: Value, side: &str, sl: Option<f64>| -> Value {
        json!({"trade_id": id, "title": title, "instrument": inst, "kind": if inst["segment"] == "EQUITY" { "stock" } else { "option" }, "side": side, "qty": 500.0, "entry": 30.0,
               "opened_at": "2026-11-27T11:00:00+05:30", "last": 31.0, "last_ts": "2026-11-27T15:29:00+05:30", "price_source": "live", "sl_price": sl, "target_price": null, "status": "open", "exit_price": null,
               "closed_at": null, "exit_reason": "", "advice": null})
    };
    let spread = "Picker · RELIANCE · Energy · call debit spread";
    let mut shut = old("X5", "Sell RELIANCE 2900 PE", option(2900.0, "PE"), "sell", None);
    for (k, v) in [("status", json!("closed")), ("exit_price", json!(20.0)), ("closed_at", json!("2026-11-27T14:00:00+05:30")), ("exit_reason", json!("target"))] {
        shut[k] = v;
    }
    let trades = json!([old("X1", spread, option(2960.0, "CE"), "buy", None), old("X2", spread, option(3000.0, "CE"), "sell", None),
        old("X3", "Buy RELIANCE", share(), "buy", Some(28.0)), old("X4", "Sell BANKNIFTY 59500 PE", bank(), "sell", None), shut]);
    let mut saved = serde_json::to_value(&l.lab).unwrap();
    assert!(saved.get("stocks").is_none(), "a book not used yet is not written: {}", saved["stocks"]);
    saved["outrights"] = trades.clone();
    saved["outright_seq"] = json!(5);
    let clock = l.lab.clock.clone();
    l.lab = serde_json::from_value(saved).unwrap();
    l.lab.clock = clock;

    l.lab.stocks_ready();
    let s = l.lab.stock_state();
    let ids: Vec<&str> = s["positions"].as_array().unwrap().iter().map(|p| p["trade_id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["X1", "X3", "X5"], "the spread is one basket, Bank Nifty is not here");
    assert_eq!(row(&s, "X1")["legs"].as_array().unwrap().len(), 2);
    assert_eq!((row(&s, "X5")["archived"].clone(), row(&s, "X5")["total_pnl"].clone()), (json!(true), json!(5000.0)));
    assert_eq!((s["archive"]["count"].clone(), s["archive"]["realized_pnl"].clone()), (json!(1), json!(5000.0)));
    assert!(near(&row(&s, "X3")["sl_gd"], -1000.0), "the trade's own stop, in rupees");
    // every field each trade had is still what it was
    let now = serde_json::to_value(&l.lab.outrights).unwrap();
    for (a, b) in trades.as_array().unwrap().iter().zip(now.as_array().unwrap()) {
        for (k, v) in a.as_object().unwrap() {
            let same = match k.as_str() {
                "instrument" => b[k]["ws_code"] == v["ws_code"],
                "opened_at" | "last_ts" | "closed_at" if !v.is_null() => b[k].as_str().map(|t| t[..19].to_string()) == v.as_str().map(|t| t[..19].to_string()),
                _ => b[k] == *v || (b[k].is_null() && v.is_null()),
            };
            assert!(same, "{k}: {v} is now {}", b[k]);
        }
    }
    // reading it again changes nothing, and it survives being saved
    let again: SimulationSession = serde_json::from_value(serde_json::to_value(&l.lab).unwrap()).unwrap();
    assert_eq!(serde_json::to_value(&again.outrights).unwrap(), now);
    assert_eq!(again.stocks, l.lab.stocks);
}

#[test]
fn each_side_clears_only_its_own() {
    let mut l = lab();
    let mut feed = SyntheticFeed::new(SyntheticOptions { spot: 24000.0, vix: 13.0, expiries: Some(sim_expiries()), move_spot: false, seed: 5, cfg: cfg(), ..Default::default() });
    let frame = feed.fetch_frame(&at(11, 30, 10, 0)).unwrap();
    l.lab.seed(Arc::new(frame), "synthetic", Some(&cfg()), true).unwrap();
    let call = json!({"kind": "U", "strike": 24100.0, "expiry": "2026-12-02", "side": "buy", "units": 1});
    l.lab.execute_basket("Nifty call", &[call], None, "synthetic", None, None, Some(-1e9), Some(1e9), None, None, false, false).unwrap();
    l.lab.execute_outright("Sell BANKNIFTY", &bank(), "sell", 30.0, 410.0, "live", None, None, None).unwrap();
    let stock = l.lab.execute_stock("Buy RELIANCE call", &[leg(option(2960.0, "CE"), "buy", 500.0, 31.5)], Some(-5000.0), Some(8000.0), false, Value::Null).unwrap();
    let nifty = l.lab.state();

    // the stock book shows no index trade, and the index page's baskets show no stock trade
    let s = l.lab.stock_state();
    assert_eq!(s["positions"].as_array().unwrap().len(), 1);
    assert!(!s["positions"].to_string().to_uppercase().contains("NIFTY"), "{}", s["positions"]);
    assert_eq!(nifty["positions"].as_array().unwrap().len(), 1);
    let books: Vec<&str> = nifty["outrights"]["positions"].as_array().unwrap().iter().map(|x| x["book"].as_str().unwrap()).collect();
    assert_eq!(books, ["fno", "stocks"]);

    // Clear on the F&O side
    let mut fno: SimulationSession = serde_json::from_value(serde_json::to_value(&l.lab).unwrap()).unwrap();
    fno.clock = l.lab.clock.clone();
    fno.clear();
    assert!(fno.positions.is_empty());
    assert_eq!(fno.stock_state()["positions"], s["positions"], "the stock trade is as it was");

    // Clear on the Stocks side
    assert_eq!(l.lab.clear_stocks(), 1);
    assert!(l.lab.stock_state()["positions"].as_array().unwrap().is_empty());
    let after = l.lab.state();
    assert_eq!(after["positions"], nifty["positions"]);
    assert_eq!(after["outrights"]["positions"].as_array().unwrap().len(), 1, "the Bank Nifty option stays");
    assert_ne!(stock, "");
    assert!(l.lab.execute_stock("x", &[leg(bank(), "buy", 30.0, 400.0)], None, None, false, Value::Null).unwrap_err().to_string().contains("F&O side"));
}

#[test]
fn a_spread_is_one_basket_from_open_to_undo() {
    let mut l = lab();
    let legs = [leg(option(2960.0, "CE"), "buy", 500.0, 40.0), leg(option(3000.0, "CE"), "sell", 500.0, 22.0)];
    let id = l.lab.execute_stock("RELIANCE call spread", &legs, Some(-4000.0), Some(6000.0), false, json!({"via": "gateway"})).unwrap();
    l.lab.set_stock_spot("RELIANCE", 2955.0);
    let s = l.lab.stock_state();
    let r = row(&s, &id);
    // pays 18 a share, so 9,000 at most to lose and (40 - 18) x 500 = 11,000 to make
    assert!(near(&r["max_loss"], -9000.0) && near(&r["max_profit"], 11000.0), "{r}");
    assert_eq!((r["sl_gd"].clone(), r["target_gd"].clone(), r["legs"][1]["units"].clone()), (json!(-4000.0), json!(6000.0), json!(1.0)));
    assert!(r["net_greeks"]["delta"].as_f64().unwrap() > 0.0 && s["position_curves"][&id]["at_expiry"].as_array().unwrap().len() == 81);
    let ends = s["position_curves"][&id]["at_expiry"].as_array().unwrap();
    assert!(near(&ends[0], -9000.0) && near(&ends[80], 11000.0), "{} to {}", ends[0], ends[80]);

    // one leg out and back
    price(&mut l.lab, "NFO:829601", 45.0);
    let first = r["legs"][0]["leg_id"].as_str().unwrap().to_string();
    assert_eq!(l.lab.exit_stock(&id, Some(&first)).unwrap(), 1);
    let s = l.lab.stock_state();
    assert_eq!((row(&s, &id)["status"].clone(), row(&s, &id)["realized_pnl"].clone(), s["can_undo"].clone()), (json!("open"), json!(2500.0), json!(true)));
    assert_eq!(l.lab.undo_stock_exit(), 1);
    assert_eq!(row(&l.lab.stock_state(), &id)["realized_pnl"], 0.0);

    // the basket's target closes both legs together, and Undo brings both back
    price(&mut l.lab, "NFO:829601", 53.0);
    let s = l.lab.stock_state();
    assert_eq!((row(&s, &id)["status"].clone(), row(&s, &id)["level_status"].clone(), row(&s, &id)["total_pnl"].clone()), (json!("exited"), json!("target_hit"), json!(6500.0)));
    assert!(row(&s, &id)["legs"].as_array().unwrap().iter().all(|x| x["exit_reason"] == "target"));
    assert_eq!(l.lab.undo_stock_exit(), 2);
    let s = l.lab.stock_state();
    assert_eq!(row(&s, &id)["status"], "open");
    // brought back past its target, it does not close again on the next price
    price(&mut l.lab, "NFO:829601", 53.5);
    assert_eq!(row(&l.lab.stock_state(), &id)["status"], "open");
    // until its levels are saved again
    l.lab.set_stock_levels(&id, Some(Some(-4000.0)), Some(Some(6000.0)), None).unwrap();
    assert_eq!(row(&l.lab.stock_state(), &id)["status"], "exited");

    // the next day it is in the archive, and only Clear archive takes it out
    *l.clock.lock() = at(12, 1, 10, 0);
    assert_eq!(row(&l.lab.stock_state(), &id)["archived"], true);
    assert_eq!(l.lab.clear_stocks(), 0);
    assert_eq!(l.lab.stock_state()["positions"].as_array().unwrap().len(), 1);
    assert_eq!(l.lab.clear_stock_archive(), 1);
    assert!(l.lab.stock_state()["positions"].as_array().unwrap().is_empty());
}

#[test]
fn stops_trail_and_can_be_switched_off_for_stocks_alone() {
    let mut l = lab();
    let id = l.lab.execute_stock("Buy RELIANCE", &[leg(share(), "buy", 100.0, 1500.0)], Some(-5000.0), Some(20000.0), true, Value::Null).unwrap();
    price(&mut l.lab, "NSE:2885", 1600.0);
    let sl = row(&l.lab.stock_state(), &id)["sl_gd"].as_f64().unwrap();
    assert!(sl > -5000.0, "half way to the target the stop has moved up: {sl}");
    // a level can be taken off, and one that can't be reached is refused
    l.lab.set_stock_levels(&id, Some(None), None, None).unwrap();
    assert!(row(&l.lab.stock_state(), &id)["sl_gd"].is_null());
    assert!(l.lab.set_stock_levels(&id, Some(Some(-200000.0)), None, None).unwrap_err().to_string().contains("can't be reached"));
    l.lab.set_stock_levels(&id, Some(Some(2000.0)), None, Some(false)).unwrap();
    // the Stocks side's own switch
    l.lab.stocks.auto_exit = false;
    let shared = l.lab.auto_exit_on_levels;
    price(&mut l.lab, "NSE:2885", 1400.0);
    assert_eq!(row(&l.lab.stock_state(), &id)["status"], "open");
    assert_eq!(l.lab.auto_exit_on_levels, shared);
    l.lab.stocks.auto_exit = true;
    l.lab.check_stocks();
    let s = l.lab.stock_state();
    assert_eq!((row(&s, &id)["status"].clone(), row(&s, &id)["level_status"].clone(), row(&s, &id)["legs"][0]["exit_price"].clone()), (json!("exited"), json!("sl_hit"), json!(1400.0)));
}

#[test]
fn what_if_moves_every_figure_and_closes_nothing() {
    let mut l = lab();
    let id = l.lab.execute_stock("Buy RELIANCE call", &[leg(option(2960.0, "CE"), "buy", 500.0, 60.0)], Some(-1000.0), Some(2000.0), false, Value::Null).unwrap();
    l.lab.set_stock_spot("RELIANCE", 2955.0);
    assert!(l.lab.set_stock_market(Some(5.0), None, None).unwrap_err().to_string().contains("What-if"));
    let live = l.lab.stock_state();
    l.lab.set_stock_whatif(true);
    assert_eq!(row(&l.lab.stock_state(), &id)["open_pnl"], row(&live, &id)["open_pnl"], "nothing moved yet: the same figures");
    l.lab.set_stock_market(Some(-10.0), None, None).unwrap();
    l.lab.check_stocks();
    let s = l.lab.stock_state();
    assert_eq!(row(&s, &id)["status"], "open", "a what-if past the stop closes nothing");
    let down = row(&s, &id)["open_pnl"].as_f64().unwrap();
    assert!(down < -10000.0, "{down}");
    l.lab.set_stock_market(Some(0.0), Some(10.0), None).unwrap();
    assert!(row(&l.lab.stock_state(), &id)["open_pnl"].as_f64().unwrap() > 0.0, "more IV is worth more to a buyer");
    l.lab.set_stock_market(None, Some(0.0), Some(20.0)).unwrap();
    assert!(row(&l.lab.stock_state(), &id)["open_pnl"].as_f64().unwrap() < 0.0, "days cost a buyer");
    assert!(l.lab.set_stock_market(Some(80.0), None, None).is_err());
    l.lab.set_stock_whatif(false);
    assert_eq!(l.lab.stock_state()["positions"], live["positions"], "back to live, as it was");
}

#[test]
fn gtts_open_and_close_stock_trades_on_the_stocks_price() {
    let mut l = lab();
    let g = |kind: &str, v: f64, inst: Value| StockGtt { gtt_id: String::new(), title: "Buy later".into(), trigger_type: kind.into(), trigger_value: v, instrument: inst, side: "buy".into(), qty: 500.0, sl_rs: Some(5000.0), target_rs: Some(9000.0),
        trailing_sl: false, status: String::new(), created_at: None, triggered_at: None, triggered_spot: None, trade_id: None, note: None, advice: Value::Null };
    l.lab.place_stock_gtt(g("spot_above", 3000.0, option(3000.0, "CE"))).unwrap();
    let off = l.lab.place_stock_gtt(g("ltp_below", 10.0, option(3100.0, "CE"))).unwrap();
    assert!(l.lab.place_stock_gtt(g("spot_above", 3000.0, bank())).is_err());
    l.lab.switch_stock_gtt(&off, false).unwrap();
    assert_eq!(l.lab.stock_underlyings(), ["RELIANCE"]);
    l.lab.set_stock_spot("RELIANCE", 2990.0);
    price(&mut l.lab, "NFO:830001", 25.0);
    assert!(l.lab.stock_state()["positions"].as_array().unwrap().is_empty());
    l.lab.set_stock_spot("RELIANCE", 3001.0);
    price(&mut l.lab, "NFO:830001", 30.0);
    let s = l.lab.stock_state();
    let r = &s["positions"][0];
    assert_eq!((r["legs"][0]["entry"].clone(), r["sl_gd"].clone(), r["target_gd"].clone(), s["gtts"][0]["status"].clone()), (json!(30.0), json!(-5000.0), json!(9000.0), json!("triggered")), "{r}");
    price(&mut l.lab, "NFO:830001", 30.0);
    assert_eq!(l.lab.stock_state()["positions"].as_array().unwrap().len(), 1, "it opens once");
    l.lab.switch_stock_gtt(&off, true).unwrap();
    price(&mut l.lab, "NFO:831001", 9.0);
    assert_eq!(l.lab.stock_state()["positions"].as_array().unwrap().len(), 2, "set waiting again, it opens");

    // a stop and a target as one GTT exit: the one that fires cancels the other
    let id = r["trade_id"].as_str().unwrap().to_string();
    l.lab.place_stock_exit_gtt(&id, None, &[("spot_below".into(), 2950.0), ("pnl_above".into(), 5000.0)]).unwrap();
    l.lab.set_stock_spot("RELIANCE", 2949.0);
    price(&mut l.lab, "NFO:830001", 24.0);
    let s = l.lab.stock_state();
    assert_eq!(row(&s, &id)["legs"][0]["exit_reason"], "gtt");
    let mut states: Vec<&str> = s["exit_gtts"].as_array().unwrap().iter().map(|g| g["status"].as_str().unwrap()).collect();
    states.sort();
    assert_eq!(states, ["cancelled", "triggered"]);
    // an old price of the stock fires nothing
    let other = s["positions"].as_array().unwrap().iter().find(|p| p["status"] == "open").unwrap()["trade_id"].as_str().unwrap().to_string();
    l.lab.place_stock_exit_gtt(&other, None, &[("spot_above".into(), 3100.0)]).unwrap();
    l.lab.set_stock_spot("RELIANCE", 3200.0);
    *l.clock.lock() = at(11, 30, 11, 0);
    price(&mut l.lab, "NFO:831001", 9.5);
    assert_eq!(row(&l.lab.stock_state(), &other)["status"], "open");
}

#[test]
fn another_desks_stock_trades_move_once_and_none_is_lost() {
    let (mut main, mut engine) = (lab(), lab());
    main.lab.execute_stock("Buy RELIANCE", &[leg(share(), "buy", 10.0, 2950.0)], None, None, false, Value::Null).unwrap();
    let id = engine.lab.execute_stock("RELIANCE spread", &[leg(option(2960.0, "CE"), "buy", 500.0, 40.0), leg(option(3000.0, "CE"), "sell", 500.0, 22.0)], None, None, false, json!({"via": "picker"})).unwrap();
    engine.lab.execute_outright("Buy RELIANCE put", &option(2900.0, "PE"), "buy", 500.0, 20.0, "live", Some(15.0), Some(30.0), None).unwrap();
    engine.lab.execute_outright("Sell BANKNIFTY", &bank(), "sell", 30.0, 410.0, "live", None, None, None).unwrap();
    price(&mut engine.lab, "NFO:829601", 44.0);
    let before = engine.lab.outrights.clone();

    let out = engine.lab.stock_handover();
    assert_eq!(out.len(), 3, "the Bank Nifty option is the engine's own");
    let ids = main.lab.take_over_stocks("banknifty", &out);
    assert_eq!(ids.len(), 3);
    // the engine had not heard yet and offers them again: they are not taken twice, even after a restart
    let mut main2: SimulationSession = serde_json::from_value(serde_json::to_value(&main.lab).unwrap()).unwrap();
    main2.clock = main.lab.clock.clone();
    assert_eq!(main2.take_over_stocks("banknifty", &out).len(), 3);
    assert_eq!(main2.outrights.len(), 4);
    assert_eq!(engine.lab.stock_handed_over(&ids), 3);
    assert!(engine.lab.stock_handover().is_empty());
    let s = engine.lab.stock_state();
    assert!(s["positions"].as_array().unwrap().is_empty());
    assert_eq!(engine.lab.outrights.len(), 4, "the engine keeps its copy");
    assert_eq!(engine.lab.state()["outrights"]["positions"].as_array().unwrap().len(), 1);

    // the spread is still one basket, and prices, levels and notes are as they were
    let s = main2.stock_state();
    assert_eq!(s["positions"].as_array().unwrap().len(), 3);
    assert_eq!(s["positions"][1]["legs"].as_array().unwrap().len(), 2);
    for (a, b) in before.iter().filter(|p| p.trade_id != "X4").zip(&main2.outrights[1..]) {
        assert_eq!((&a.title, a.entry, a.last, a.qty, a.sl_price, a.target_price, a.opened_at, &a.advice, &a.instrument, &a.status), (&b.title, b.entry, b.last, b.qty, b.sl_price, b.target_price, b.opened_at, &b.advice, &b.instrument, &b.status));
    }
    assert_ne!(id, "");
}

#[test]
fn what_an_order_can_make_and_lose() {
    let (c, p, s) = (option(2960.0, "CE"), option(2960.0, "PE"), share());
    let r = order_risk(&[(&c, "option", 1.0, 500.0, 40.0, Some(2955.0))]);
    assert_eq!((r.max_loss, r.max_profit, r.margin), (Some(-20000.0), None, 20000.0));
    let r = order_risk(&[(&c, "option", -1.0, 500.0, 40.0, Some(2955.0))]);
    assert_eq!((r.max_loss, r.max_profit), (None, Some(20000.0)));
    assert!(r.margin > 200000.0 && r.margin < 320000.0, "{}", r.margin);
    let r = order_risk(&[(&p, "option", -1.0, 500.0, 40.0, Some(2955.0))]);
    assert_eq!(r.max_profit, Some(20000.0));
    assert_eq!(r.max_loss, Some(-(2960.0 - 40.0) * 500.0));
    let r = order_risk(&[(&s, "stock", 1.0, 10.0, 2955.0, Some(2955.0))]);
    assert_eq!((r.max_loss, r.max_profit, r.margin), (Some(-29550.0), None, 29550.0));
}

#[test]
fn after_the_last_order_stops_and_gtts_wait_for_the_next_session() {
    let mut l = lab();
    let id = l.lab.execute_stock("Buy RELIANCE call", &[leg(option(2960.0, "CE"), "buy", 500.0, 60.0)], Some(-1000.0), Some(2000.0), false, Value::Null).unwrap();
    l.lab.place_stock_gtt(StockGtt { gtt_id: String::new(), title: "Buy on a fall".into(), trigger_type: "ltp_below".into(), trigger_value: 25.0, instrument: option(3000.0, "CE"), side: "buy".into(), qty: 500.0,
        sl_rs: None, target_rs: None, trailing_sl: false, status: String::new(), created_at: None, triggered_at: None, triggered_spot: None, trade_id: None, note: None, advice: Value::Null }).unwrap();
    l.lab.orders_ended = true;
    price(&mut l.lab, "NFO:829601", 50.0); // Rs 5,000 down, five times its stop
    price(&mut l.lab, "NFO:830001", 20.0);
    let s = l.lab.stock_state();
    assert!(row(&s, &id)["status"] == "open" && near(&row(&s, &id)["open_pnl"], -5000.0), "{}", row(&s, &id));
    assert_eq!(s["positions"].as_array().unwrap().len(), 1, "the GTT opened a trade after the last order");
    // the next session opens and the price is still there
    l.lab.orders_ended = false;
    price(&mut l.lab, "NFO:829601", 50.0);
    price(&mut l.lab, "NFO:830001", 20.0);
    let s = l.lab.stock_state();
    assert_ne!(row(&s, &id)["status"], "open");
    assert_eq!(s["positions"].as_array().unwrap().len(), 2);
}
