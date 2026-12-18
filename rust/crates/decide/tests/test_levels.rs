//! The order gateway's SL and target from Nifty's normal swing over the hold (Rust only, no Python counterpart).
mod common;

use common::*;
use dcore::clock::Dt;
use dcore::model::Kind;
use decide::evaluator::{evaluate_entry, EvalInputs, EvaluatorSettings};
use decide::levels::{swing_levels, HoldPlan, SwingLevels};
use quant::pricing::PricedChain;
use strat::strategies::{build, extremes, StrategyBuild, BUYING_LIBRARY, LIBRARY};

fn lib(key: &str, p: &PricedChain) -> StrategyBuild {
    let t = LIBRARY.get(key).or_else(|| BUYING_LIBRARY.get(key)).unwrap();
    build(t, p, None, 1, None, "mid", &cfg()).unwrap()
}

fn levels(b: &StrategyBuild, p: &PricedChain, t: &Dt, holding: &str) -> SwingLevels {
    let (mp, ml) = extremes(b).unwrap();
    swing_levels(&b.legs, b.multiple, p, holding, Some(mp), Some(ml), t, &cfg()).unwrap()
}

#[test]
fn a_bought_option_risks_part_of_its_premium_and_more_the_longer_it_is_held() {
    let (p, t) = (p0(), t0());
    let b = lib("long_call", &p);
    let paid = -b.net_premium();
    let (day, btst, swing) = (levels(&b, &p, &t, "intraday"), levels(&b, &p, &t, "btst"), levels(&b, &p, &t, "swing"));
    for l in [&day, &btst, &swing] {
        assert!(l.sl_gd < 0.0 && -l.sl_gd < 0.75 * paid, "SL {} of a premium of {paid}", l.sl_gd);
        assert!(l.target_gd > -l.sl_gd, "{l:?}");
        // a call loses when Nifty falls and gains when it rises
        let spot = p.frame.spot;
        let (down, up) = (l.nifty_sl.unwrap(), l.nifty_target.unwrap());
        assert!(down < spot && spot - down < l.swing_points && up > spot && up - spot < 1.5 * l.swing_points, "{l:?}");
    }
    assert!(day.swing_points < btst.swing_points && btst.swing_points < swing.swing_points);
    assert!(day.sl_gd > btst.sl_gd && btst.sl_gd >= swing.sl_gd && day.target_gd < btst.target_gd, "{day:?} {btst:?} {swing:?}");
}

#[test]
fn levels_stay_inside_the_orders_own_limits() {
    let (p, t) = (p0(), t0());
    for key in ["iron_condor", "short_strangle", "short_straddle", "long_put", "long_straddle"] {
        let b = lib(key, &p);
        let (mp, ml) = extremes(&b).unwrap();
        for h in ["intraday", "btst", "swing"] {
            let l = levels(&b, &p, &t, h);
            assert!(l.sl_gd < 0.0 && l.target_gd > 0.0 && l.costs > 0.0, "{key} {h} {l:?}");
            assert!(!ml.is_finite() || l.sl_gd >= ml - 1.0, "{key} {h}: SL {} past the max loss {ml}", l.sl_gd);
            assert!(!mp.is_finite() || l.target_gd <= mp, "{key} {h}: target {} past the max profit {mp}", l.target_gd);
        }
    }
    // a straddle loses both ways: no single Nifty level to name
    let l = levels(&lib("short_straddle", &p), &p, &t, "btst");
    assert_eq!((l.nifty_sl, l.nifty_target), (None, None));
}

#[test]
fn an_order_after_the_close_is_planned_for_the_next_session() {
    let expiry = p0().frame.expiries()[0];
    let late = HoldPlan::new(&at(11, 30, 15, 29), "intraday", expiry, &cfg()).unwrap();
    assert_eq!((late.rest, late.nights, late.next_session), (1.0, 0.0, true));
    let open = HoldPlan::new(&t0(), "intraday", expiry, &cfg()).unwrap();
    assert!(open.rest > 0.8 && open.rest < 1.0 && !open.next_session);
    // never past the expiry
    let on_expiry = HoldPlan::new(&dcore::clock::combine(expiry, chrono::NaiveTime::from_hms_opt(10, 0, 0).unwrap(), &cfg()), "swing", expiry, &cfg()).unwrap();
    assert!(on_expiry.nights == 0.0 && on_expiry.to_expiry && !open.to_expiry);
    assert!(HoldPlan::new(&t0(), "forever", expiry, &cfg()).is_err());
}

#[test]
fn the_verdict_is_judged_on_the_levels_shown() {
    let (p, t, bars) = (p0(), t0(), bars_eval());
    let s = EvaluatorSettings::with_paths(800);
    let b = lib("long_call", &p);
    let l = levels(&b, &p, &t, "intraday");
    let judge = |sl: f64, target: f64| {
        let o = EvalInputs { now: Some(t), settings: Some(&s), holding: Some("intraday"), plan: Some((sl, target, l.plan)), ..Default::default() };
        evaluate_entry(&b, &p, &bars, &cfg(), &o).unwrap().numbers
    };
    let (tight, wide) = (judge(0.5 * l.sl_gd, l.target_gd), judge(3.0 * l.sl_gd, l.target_gd));
    assert!(tight.prob_sl > wide.prob_sl, "{} {}", tight.prob_sl, wide.prob_sl);
    assert_eq!(b.legs[0].kind, Kind::Upper);
}

#[test]
fn until_expiry_holds_to_the_expiry_and_widens_the_levels() {
    let (p, t) = (p0(), t0());
    let expiry = p.frame.expiries()[0];
    let plan = HoldPlan::new(&t, "expiry", expiry, &cfg()).unwrap();
    let swing = HoldPlan::new(&t, "swing", expiry, &cfg()).unwrap();
    assert!(plan.to_expiry && plan.nights >= swing.nights, "{plan:?} {swing:?}");
    for key in ["long_call", "iron_condor", "short_strangle"] {
        let b = lib(key, &p);
        let (mp, ml) = extremes(&b).unwrap();
        let (sw, ex) = (levels(&b, &p, &t, "swing"), levels(&b, &p, &t, "expiry"));
        assert!(ex.sl_gd < 0.0 && ex.target_gd > 0.0, "{key} {ex:?}");
        assert!(ex.swing_points >= sw.swing_points, "{key}: {ex:?} {sw:?}");
        assert!(!ml.is_finite() || ex.sl_gd >= ml - 1.0, "{key}: SL {} past the max loss {ml}", ex.sl_gd);
        assert!(!mp.is_finite() || ex.target_gd <= mp, "{key}: target {} past the max profit {mp}", ex.target_gd);
    }
}
