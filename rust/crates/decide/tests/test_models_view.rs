//! Port of tests/test_models_view.py. The DeskState route, the exit-manager wiring and the trade generator
//! belong to later crates (webui, generator); the SimLab condor is a recorded position on a lab stand-in.
mod common;

use chrono::{NaiveDate, NaiveTime};
use common::*;
use dcore::clock::{combine, Dt, Holidays};
use decide::models_view::{market_now, model_cards, position_insights, runtime_map};
use std::collections::HashSet;

fn after_close() -> Dt {
    combine(NaiveDate::from_ymd_opt(2026, 12, 9).unwrap(), NaiveTime::from_hms_opt(18, 0, 0).unwrap(), &cfg())
}

#[test]
fn model_cards_say_which_models_the_desk_uses() {
    let _g = CALIBRATION.lock();
    let cards = model_cards();
    let keys: HashSet<&str> = cards.iter().map(|c| c["key"].as_str().unwrap()).collect();
    assert_eq!(keys, HashSet::from(["volatility", "regime", "fall", "gap", "premium", "move"]));
    let card = |k: &str| cards.iter().find(|c| c["key"] == k).unwrap();
    for key in ["volatility", "regime", "fall", "gap"] {
        if dcore::trained::load_model_json(key).is_some() {
            let c = card(key);
            assert!(c["used"] == true && c["uses"].as_array().map(|a| !a.is_empty()).unwrap_or(false), "{key}");
        }
    }
    for key in ["premium", "move"] {
        if dcore::trained::load_model_json(key).is_some() {
            let c = card(key);
            assert!(c["used"] == false && c["score"].as_str().unwrap().contains("not used"));
        }
    }
}

#[test]
fn market_now_from_the_real_history() {
    let _g = CALIBRATION.lock();
    let bars = dcore::trained::history_bars();
    if bars.len() < 300 {
        return;
    }
    let last = bars[bars.len() - 1].close;
    let m = market_now(&bars, last, 14.0, &after_close(), &[], None, None, &cfg(), &Holidays::new(), true);
    assert!(["calm", "trending", "stressed"].contains(&m["regime"]["regime"].as_str().unwrap()));
    let v = &m["volatility"];
    let to_expiry = f(&v["to_expiry"]);
    assert!(0.03 < to_expiry && to_expiry < 1.0 && f(&v["range_1sd"][0]) < last && last < f(&v["range_1sd"][1]));
    let q = &m["gap"]["quantiles_pct"];
    assert!(f(&q["q05"]) < f(&q["q25"]) && f(&q["q25"]) <= f(&q["q50"]) && f(&q["q50"]) <= f(&q["q75"]) && f(&q["q75"]) < f(&q["q95"]));
    let (one, half) = (f(&m["gap"]["beyond_one_pct"]), f(&m["gap"]["beyond_half_pct"]));
    assert!(0.0 <= one && one <= half && half <= 1.0);
    // too little history: the bare figures only
    let short = market_now(&bars[..59], last, 14.0, &after_close(), &[], None, None, &cfg(), &Holidays::new(), true);
    assert!(short.get("regime").is_none());
}

#[test]
fn position_insights_for_a_simlab_condor() {
    let _g = CALIBRATION.lock();
    let bars = dcore::trained::history_bars();
    if bars.len() < 300 {
        return;
    }
    let (lab_chain, _) = chain("lab");
    let spot = lab_chain.frame.spot;
    let mut lab = Lab::from_inputs(spot);
    lab.positions.retain(|(p, _)| p.trade_id == "L1"); // the iron condor
    let market = market_now(&bars, spot, 14.0, &after_close(), &[], None, None, &cfg(), &Holidays::new(), true);
    let items = position_insights(&lab, &market, &after_close(), &cfg());
    assert_eq!(items.len(), 1);
    let item = &items[0];
    assert_eq!(item["side"], "net seller");
    let be = item["expiry_odds"]["breakevens"].as_array().unwrap();
    assert!(f(&be[0]) < spot && spot < f(&be[1])); // a condor profits between its breakevens
    let chance = f(&item["expiry_odds"]["chance_profit"]);
    assert!(0.0 < chance && chance < 1.0);
    let o = &item["overnight"];
    assert!(f(&o["pnl_worst_1pct"]) <= f(&o["pnl_q05"]) && f(&o["pnl_q05"]) <= f(&o["pnl_median"]));
}

#[test]
fn runtime_map_parts() {
    let parts: HashSet<String> = runtime_map(Some("watching 1 position(s)")).iter().map(|r| r["part"].as_str().unwrap().to_string()).collect();
    for p in ["Desk (web server)", "Exit guard", "Trained models"] {
        assert!(parts.contains(p));
    }
    let guard = runtime_map(None).into_iter().find(|r| r["part"] == "Exit guard").unwrap();
    assert!(guard["what"].as_str().unwrap().ends_with("not running"));
}
