//! Simulator trades on other instruments (a stock or another index's option bought from search): valued at their
//! own price, closed at a stop or target, kept in the saved session, and kept apart from the desk's baskets.
mod common;

use common::{cfg, t0};
use dcore::clock::Dt;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::{json, Value};
use sim::simlab::{outright_codes, outright_kind, SimulationSession};
use std::sync::Arc;

static CLOCK: Lazy<Arc<Mutex<Dt>>> = Lazy::new(|| Arc::new(Mutex::new(t0())));

fn lab() -> SimulationSession {
    let mut lab = SimulationSession::new(&cfg());
    let c = CLOCK.clone();
    lab.clock = Some(Arc::new(move || *c.lock()));
    lab
}

fn reliance() -> Value {
    json!({"name": "Reliance Industries", "symbol": "RELIANCE", "segment": "EQUITY", "exchange": "NSE",
           "ws_code": "NSE_2885", "rest_code": "NSE_2885", "id": "2885", "junk": "dropped"})
}

#[test]
fn kinds_and_codes_from_a_search_result() {
    assert_eq!(outright_kind(&reliance()), "stock");
    assert_eq!(outright_kind(&json!({"segment": "OPTION", "option_type": "CE", "strike": 80000})), "option");
    assert_eq!(outright_kind(&json!({"segment": "FUT", "symbol": "SENSEX"})), "future");
    assert_eq!(outright_codes(&reliance()), vec!["NSE_2885", "NSE_2885", "2885"]);
    assert!(outright_codes(&json!({"name": "x"})).is_empty());
}

#[test]
fn a_stock_buy_is_priced_by_its_own_quotes_and_stops_out() {
    let mut lab = lab();
    let id = lab.execute_outright("", &reliance(), "buy", 10.0, 1500.0, "live", Some(1450.0), Some(1600.0), None).unwrap();
    assert_eq!(id, "X1");
    let p = &lab.outrights[0];
    assert_eq!((p.kind.as_str(), p.side.as_str(), p.title.as_str()), ("stock", "buy", "Buy Reliance Industries"));
    assert!(p.instrument.get("junk").is_none(), "only known fields are kept");
    assert!(lab.positions.is_empty(), "the desk's basket book is untouched");

    assert_eq!(lab.mark_outright("NSE_2885", 1520.0, "live"), 1);
    assert!((lab.outrights[0].pnl() - 200.0).abs() < 1e-9);
    assert_eq!(lab.mark_outright("OTHER", 1.0, "live"), 0);

    lab.mark_outright("2885", 1440.0, "live");
    let p = &lab.outrights[0];
    assert_eq!((p.status.as_str(), p.exit_reason.as_str(), p.exit_price), ("closed", "stop", Some(1440.0)));
    assert!((p.pnl() + 600.0).abs() < 1e-9);
    // a closed trade no longer moves
    lab.mark_outright("NSE_2885", 1700.0, "live");
    assert!((lab.outrights[0].pnl() + 600.0).abs() < 1e-9);
    let v = lab.state();
    assert_eq!(v["outrights"]["realized_pnl"], json!(-600.0));
    assert_eq!(v["outrights"]["open_count"], json!(0));
}

#[test]
fn a_sell_takes_profit_at_its_target_and_levels_are_checked() {
    let mut lab = lab();
    let opt = json!({"name": "SENSEX 18 Dec 80000 CE", "segment": "OPTION", "option_type": "CE", "strike": 80000, "ws_code": "BFO_1"});
    assert!(lab.execute_outright("", &opt, "sell", 20.0, 300.0, "manual", Some(250.0), None, None).is_err(), "a sell's stop sits above entry");
    assert!(lab.execute_outright("", &opt, "buy", 0.0, 300.0, "manual", None, None, None).is_err());
    assert!(lab.execute_outright("", &opt, "buy", 20.0, 0.0, "manual", None, None, None).is_err(), "no price, no trade");
    let id = lab.execute_outright("Sell Sensex call", &opt, "inverse", 20.0, 300.0, "manual", Some(400.0), Some(150.0), None).unwrap();
    lab.set_outright_price(&id, 140.0).unwrap();
    let p = &lab.outrights[0];
    assert_eq!((p.status.as_str(), p.exit_reason.as_str(), p.price_source.as_str()), ("closed", "target", "manual"));
    assert!((p.pnl() - 3200.0).abs() < 1e-9);
}

#[test]
fn manual_exit_auto_exit_off_and_the_saved_session() {
    let mut lab = lab();
    lab.auto_exit_on_levels = false;
    let id = lab.execute_outright("", &reliance(), "buy", 5.0, 1500.0, "live", Some(1450.0), None, None).unwrap();
    lab.mark_outright("NSE_2885", 1400.0, "live");
    assert_eq!(lab.outrights[0].status, "open", "with auto exit off a stop only shows");
    assert_eq!(lab.open_outright_instruments().len(), 1);

    let saved = serde_json::to_value(&lab).unwrap();
    let back: SimulationSession = serde_json::from_value(saved).unwrap();
    assert_eq!(back.outrights, lab.outrights);
    assert_eq!(back.outright_seq, 1);

    lab.exit_outright(&id, None).unwrap();
    assert_eq!(lab.outrights[0].exit_price, Some(1400.0));
    assert!(lab.exit_outright(&id, None).is_err());
    assert!(lab.open_outright_instruments().is_empty());
    lab.remove_outright(&id).unwrap();
    assert!(lab.outrights.is_empty());
    assert!(lab.state().get("outrights").is_none());

    // an older saved session (no outrights) still loads
    let mut old = serde_json::to_value(&lab).unwrap();
    old.as_object_mut().unwrap().remove("outrights");
    let back: SimulationSession = serde_json::from_value(old).unwrap();
    assert!(back.outrights.is_empty());
}
