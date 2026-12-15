//! tests/test_regime.py (step 8: regime model). The world (harness synthetic_history over a synthetic regime
//! path, 300 days, seed 2) is stored in quant.json because the harness lives in another crate.
mod common;

use common::*;
use once_cell::sync::Lazy;
use quant::regime::*;
use quant::util::{Bar, DayMap};

struct World {
    bars: Vec<Bar>,
    truth: DayMap<String>,
    calls: DayMap<RegimeCall>,
}

static WORLD: Lazy<World> = Lazy::new(|| {
    let w = &inputs()["regime_world"];
    let bars = bars_from(&w["bars"]);
    let truth = bars.iter().zip(w["truth"].as_array().unwrap()).map(|(b, r)| (b.day.clone(), r.as_str().unwrap().to_string())).collect();
    let calls = regimes_without_look_ahead(&bars, 120, 40, 0).unwrap();
    World { bars, truth, calls }
});

#[test]
fn observations_do_not_look_ahead() {
    let bars = &WORLD.bars;
    let (days, x) = regime_observations(bars);
    let (days_short, x_short) = regime_observations(&bars[..200]);
    assert_eq!(days[..days_short.len()], days_short[..]);
    for (a, b) in x.iter().zip(&x_short) {
        for j in 0..3 {
            assert!((a[j] - b[j]).abs() <= 1e-8 + 1e-5 * b[j].abs());
        }
    }
    assert_eq!(x[0].len(), 3);
}

#[test]
fn model_fit_names_and_filtering() {
    let bars = &WORLD.bars;
    let (_, x) = regime_observations(bars);
    let model = HiddenMarkovModel::default().fit(&x).unwrap();
    let mut names: Vec<&str> = model.names.iter().map(|(_, n)| n.as_str()).collect();
    names.sort();
    names.dedup();
    let mut want = REGIMES.to_vec();
    want.sort();
    assert_eq!(names, want);
    let probs = model.filter(&x);
    let k = model.k;
    for row in probs.chunks(k) {
        assert!((row.iter().sum::<f64>() - 1.0).abs() < 1e-8);
    }
    let i = 150;
    let early = model.filter(&x[..i + 1]);
    for j in 0..k {
        // filtering never uses later days
        assert!((early[i * k + j] - probs[i * k + j]).abs() <= 1e-8 + 1e-5 * probs[i * k + j].abs());
    }
    let state = |name: &str| model.names.iter().find(|(_, n)| n == name).unwrap().0;
    assert!(model.means[state("stressed")][1] > model.means[state("calm")][1]);
    assert!(HiddenMarkovModel::default().fit(&x[..20]).is_err());
    let call = current_regime(bars, Some(&model)).unwrap();
    assert!(REGIMES.contains(&call.regime) && 0.0 < call.probability && call.probability <= 1.0);
}

#[test]
fn model_finds_true_regimes_better_than_rules() {
    let cmp = compare_with_rules(&WORLD.bars, &WORLD.calls, Some(&WORLD.truth));
    let (model_vs_truth, rules_vs_truth) = cmp.truth.unwrap();
    assert!(model_vs_truth >= 0.85, "{model_vs_truth}");
    assert!(model_vs_truth > rules_vs_truth);
}

#[test]
fn regimes_for_entry_use_the_previous_day() {
    let (bars, calls) = (&WORLD.bars, &WORLD.calls);
    let shifted = regimes_for_entry(calls, bars);
    let day_list: Vec<&String> = bars.iter().map(|b| &b.day).collect();
    let i = (1..day_list.len()).find(|&i| calls.contains_key(day_list[i - 1])).unwrap();
    assert_eq!(shifted[day_list[i]], calls[day_list[i - 1]].regime);
}

// Not ported: test_strategies_behave_clearly_differently_per_regime (backtests with harness.price_history and
// strategies.BUYING_LIBRARY, which live in other crates); regime_separation itself is covered by the golden test.
