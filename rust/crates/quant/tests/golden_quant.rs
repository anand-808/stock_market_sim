//! Compares the quant crate with the Python desk on the data of python/golden/gen_quant.py
//! (rust/golden/data/quant.json) at a relative tolerance of 1e-9.
mod common;

use common::*;
use dcore::clock::date_iso;
use dcore::model::Kind;
use dcore::pyjson::{fnum, onum};
use quant::analyzer::{self, AnalyzeOptions};
use quant::fall_response::{self as fr, FallResponseTable, StabilityOptions};
use quant::moves::{self as mv, BaselineSignal, BuildOptions, Cue, MoveModel, MovePrediction, MoveSignalModel, Sample, Snapshot};
use quant::pricing::{self as pr, PricedChain};
use quant::regime::{self as rg, HiddenMarkovModel};
use quant::util::{choice_without_replacement, Bar, DayMap};
use quant::volatility::{self as vo, Estimator, Forecaster};
use serde_json::{json, Map, Value};
use std::collections::HashMap;

fn kind(v: &Value) -> Kind {
    Kind::parse(v.as_str().unwrap()).unwrap()
}

fn vals(v: &[f64]) -> Value {
    Value::Array(v.iter().map(|x| fnum(*x)).collect())
}

// ------------------------------------------------------------------------------------------------
// Pricing
// ------------------------------------------------------------------------------------------------

#[test]
fn golden_black_76_and_black_scholes() {
    let (rate, fwd) = (0.065, 24000.0);
    let mut rust = vec![];
    let cases = golden()["b76"].as_array().unwrap();
    for c in cases {
        let (k, strike, tau, iv) = (kind(&c["kind"]), f(&c["strike"]), f(&c["tau"]), f(&c["iv"]));
        let v = pr::black_76_value(fwd, strike, tau, iv, rate, k);
        let g = pr::black_76_greeks(fwd, strike, tau, iv, rate, k, 365.0);
        let bs = pr::black_scholes_value(fwd * 0.995, strike, tau, iv, rate, 0.012, k);
        let bg = pr::black_scholes_greeks(fwd * 0.995, strike, tau, iv, rate, 0.012, k, 365.0);
        rust.push(json!({"kind": c["kind"], "strike": strike, "tau": tau, "iv": iv, "value": fnum(v),
                         "greeks": vals(&[g.delta, g.gamma, g.theta, g.vega]),
                         "solved": fnum(pr::solve_iv(v, fwd, strike, tau, rate, k)),
                         "bs_value": fnum(bs), "bs_greeks": vals(&[bg.delta, bg.gamma, bg.theta, bg.vega])}));
    }
    check("b76", &Value::Array(rust), &golden()["b76"]);

    let edge = [
        ((-rate * 10.0 / 365.0f64).exp() * 500.0 - 1.0, 23500.0, 10.0 / 365.0, Kind::Upper),
        (fwd * 1.01, 23500.0, 10.0 / 365.0, Kind::Upper),
        (-1.0, fwd, 10.0 / 365.0, Kind::Lower),
        (100.0, fwd, 0.0, Kind::Lower),
        (120.0, 24100.0, 7.0 / 365.0, Kind::Upper),
    ];
    let edge: Vec<f64> = edge.iter().map(|(p, k, t, kd)| pr::solve_iv(*p, fwd, *k, *t, rate, *kd)).collect();
    check("solve_edge", &vals(&edge), &golden()["solve_edge"]);

    let norm: Vec<Value> = golden()["norm"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let x = f(&r[0]);
            vals(&[x, pr::norm_cdf(x), pr::norm_pdf(x)])
        })
        .collect();
    check("norm", &Value::Array(norm), &golden()["norm"]);

    let fd = pr::finite_difference_greeks(|f, t, v| pr::black_76_value(f, 24300.0, t, v, rate, Kind::Lower), fwd, 20.0 / 365.0, 0.17, 365.0, 1e-4);
    check("finite_difference", &vals(&[fd.delta, fd.gamma, fd.theta, fd.vega]), &golden()["finite_difference"]);
}

#[test]
fn golden_black_76_array_forms() {
    let g = &golden()["b76_array"];
    let (fwd, tau, iv) = (fl(&g["fwd"]), fl(&g["tau"]), fl(&g["iv"]));
    let rate = 0.065;
    let rust = json!({
        "fwd": vals(&fwd), "tau": vals(&tau), "iv": vals(&iv),
        "upper_scalar": vals(&pr::black_76_value_array(&fwd, 24000.0, 15.0 / 365.0, 0.14, rate, Kind::Upper)),
        "lower_scalar": vals(&pr::black_76_value_array(&fwd, 24000.0, 15.0 / 365.0, 0.14, rate, Kind::Lower)),
        "upper_arrays": vals(&pr::black_76_value_array(&fwd, 24100.0, &tau, &iv, rate, Kind::Upper)),
        "lower_arrays": vals(&pr::black_76_value_array(&fwd, 23900.0, &tau, &iv, rate, Kind::Lower)),
    });
    check("b76_array", &rust, g);
}

#[test]
fn golden_iv_smile() {
    let g = &golden()["smile"];
    let (strikes, ivs, w) = (fl(&g["strikes"]), fl(&g["ivs"]), fl(&g["w"]));
    let curve = pr::IVSmile::fit(None, &strikes, &ivs, 24000.0, 0.05, 2, None, 1e-4, 5.0).unwrap();
    let noisy: Vec<f64> = ivs.iter().enumerate().map(|(i, v)| v + 0.001 * (i as f64).sin()).collect();
    let curve_w = pr::IVSmile::fit(None, &strikes, &noisy, 24000.0, 0.05, 2, Some(&w), 1e-4, 5.0).unwrap();
    let rust = json!({"strikes": vals(&strikes), "ivs": vals(&ivs), "coeffs": vals(&curve.coeffs), "rmse": fnum(curve.rmse),
                      "iv_at": vals(&[curve.iv_at(23000.0), curve.iv_at(24000.0), curve.iv_at(25100.0)]),
                      "asym": fnum(curve.asymmetry_pct(0.02)), "w": vals(&w), "coeffs_w": vals(&curve_w.coeffs),
                      "rmse_w": fnum(curve_w.rmse)});
    // rmse of an exact fit is rounding noise (1e-17): compare it with an absolute floor.
    check_tol("smile", &rust, g, 1e-9, 1e-14);
}

fn priced_json(p: &PricedChain) -> Value {
    let mut exps = Map::new();
    for e in p.expiries() {
        let c = p.curves.get(&e);
        let rows: Vec<Value> = p
            .rows_of(e, None)
            .iter()
            .map(|r| {
                let s = r.sens.map(|g| [fnum(g.delta), fnum(g.gamma), fnum(g.theta), fnum(g.vega)]).unwrap_or([Value::Null, Value::Null, Value::Null, Value::Null]);
                let mut v = vec![fnum(r.strike()), json!(r.kind().value()), fnum(r.market_value), fnum(r.iv), fnum(r.moneyness), fnum(r.curve_iv),
                                 fnum(r.model_value), fnum(r.gap)];
                v.extend(s);
                Value::Array(v)
            })
            .collect();
        let central = p.central_strike(e);
        let mut nd = vec![];
        for (k, ds) in [(Kind::Upper, [0.1, 0.25, 0.5]), (Kind::Lower, [-0.1, -0.25, -0.5])] {
            for d in ds {
                nd.push(json!([k.value(), d, onum(p.nearest_delta(e, k, d).map(|r| r.strike()))]));
            }
        }
        let mut civ = vec![];
        for k in [Kind::Upper, Kind::Lower] {
            for s in [central - 300.0, central, central + 275.0] {
                civ.push(json!([k.value(), s, fnum(p.current_iv(e, s, k))]));
            }
        }
        exps.insert(date_iso(e), json!({
            "futures": fnum(p.futures[&e]), "tau": fnum(p.taus[&e]),
            "curve": c.map(|c| json!({"coeffs": vals(&c.coeffs), "rmse": fnum(c.rmse), "points": c.points, "degree": c.degree})),
            "rows": rows, "central": fnum(central), "atm_iv": fnum(pr::atm_iv(p, e)), "nearest_delta": nd, "current_iv": civ,
            "implied_move": [pr::implied_move(p, e, None).to_json(), pr::implied_move(p, e, Some(1.0)).to_json(),
                             pr::implied_move(p, e, Some(3.5)).to_json()],
        }));
    }
    json!({"rate": p.rate, "model": p.model, "nearest": p.nearest_expiry().map(date_iso), "expiries": exps})
}

#[test]
fn golden_price_chain() {
    let cfg = cfg();
    // The model-minus-market gap is a difference of two values of a few hundred rupees that agree to
    // 1e-14 relative; it is compared with an absolute floor of 1e-9 rupees.
    let check = |label: &str, a: &Value, b: &Value| check_tol(label, a, b, 1e-9, 1e-9);
    check("priced", &priced_json(&PRICED), &golden()["priced"]);
    let bs = pr::price_chain_arc(FRAME.clone(), &cfg, Some(now()), "black_scholes").unwrap();
    check("priced_bs", &priced_json(&bs), &golden()["priced_bs"]);
    let p2 = pr::price_chain_arc(FRAME2.clone(), &cfg, None, "black-76").unwrap();
    check("priced2", &priced_json(&p2), &golden()["priced2"]);
    let parity: Vec<f64> = PRICED
        .expiries()
        .iter()
        .map(|e| pr::parity_futures(&FRAME.rows_for(*e, None), FRAME.spot, PRICED.taus[e], cfg.carry_rate, 3))
        .collect();
    check("parity", &vals(&parity), &golden()["parity"]);
}

#[test]
fn golden_holding_tools() {
    let (rate, fwd) = (0.065, 24000.0);
    let grid = pr::scenario_grid_default(Kind::Upper, 24000.0, fwd, 20.0 / 365.0, 0.14, rate);
    check("scenario_grid", &grid.to_json(), &golden()["scenario_grid"]);
    let grid = pr::scenario_grid(Kind::Lower, 23800.0, fwd, 3.0 / 365.0, 0.01, rate, &[0.0, 0.5, 4.0], &[-1.5, 0.0, 2.5], &[-0.05, 0.0], 365.0, 1e-4);
    check("scenario_grid_lower", &grid.to_json(), &golden()["scenario_grid_lower"]);
    let mut decay = vec![];
    for k in [Kind::Upper, Kind::Lower] {
        for s in [23500.0, 24000.0] {
            for (t, wd) in [(10.0 / 365.0, 3.0), (2.0 / 365.0, 5.0)] {
                decay.push(pr::holding_decay_cost(k, s, fwd, t, 0.15, rate, wd, 365.0));
            }
        }
    }
    check("holding_decay", &vals(&decay), &golden()["holding_decay"]);
    let ranks = [
        pr::percentile_rank(5.0, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0]),
        pr::percentile_rank(11.0, &(0..10).map(|i| i as f64).collect::<Vec<_>>()),
        pr::percentile_rank(1.0, &[]),
        pr::percentile_rank(2.5, &[3.0, 2.5, f64::NAN, 1.0, 2.5]),
    ];
    check("percentile_rank", &vals(&ranks), &golden()["percentile_rank"]);
}

// ------------------------------------------------------------------------------------------------
// Analyzer
// ------------------------------------------------------------------------------------------------

fn hand_frame(ts: dcore::clock::Dt, upper_oi: [f64; 5], lower_oi: [f64; 5], upper_ltp: [f64; 5], lower_ltp: [f64; 5]) -> dcore::model::ChainFrame {
    let h = day("2026-12-03");
    let strikes = [23800.0, 23900.0, 24000.0, 24100.0, 24200.0];
    let mut rows = vec![];
    for i in 0..5 {
        let mut u = dcore::model::ChainRow::new(h, strikes[i], Kind::Upper);
        u.ltp = upper_ltp[i];
        u.bid_qty = 300.0;
        u.ask_qty = 100.0;
        u.volume = 10.0 * upper_oi[i];
        u.oi = upper_oi[i];
        rows.push(u.normalized());
        let mut l = dcore::model::ChainRow::new(h, strikes[i], Kind::Lower);
        l.ltp = lower_ltp[i];
        l.bid_qty = 100.0;
        l.ask_qty = 200.0;
        l.volume = 5.0 * lower_oi[i];
        l.oi = lower_oi[i];
        rows.push(l.normalized());
    }
    let mut f = dcore::model::ChainFrame::new(ts, 24030.0);
    f.rows = rows;
    f.vix = 12.5;
    f
}

const UOI: [f64; 5] = [100.0, 300.0, 600.0, 900.0, 700.0];
const LOI: [f64; 5] = [800.0, 650.0, 500.0, 200.0, 50.0];
const ULTP: [f64; 5] = [250.0, 170.0, 100.0, 50.0, 20.0];
const LLTP: [f64; 5] = [20.0, 45.0, 80.0, 140.0, 220.0];

#[test]
fn golden_analyzer() {
    let cfg = cfg();
    let d = AnalyzeOptions::default();
    let h = day("2026-12-03");
    let syn = analyzer::analyze(&FRAME, None, None, Some(&PRICED), &d, &cfg).unwrap();
    let p2 = pr::price_chain_arc(FRAME2.clone(), &cfg, None, "black-76").unwrap();
    let syn2 = analyzer::analyze(&FRAME2, None, Some(&FRAME), Some(&p2), &d, &cfg).unwrap();
    let spot_opts = AnalyzeOptions { price_basis: "spot".into(), oi_eps_frac: 0.01, near_steps: 2, top: 4, ..d.clone() };
    let syn2_spot = analyzer::analyze(&FRAME2, None, Some(&FRAME), None, &spot_opts, &cfg).unwrap();
    let now = now();
    let hand = analyzer::analyze(&hand_frame(now, UOI, LOI, ULTP, LLTP), Some(h), None, None, &d, &cfg).unwrap();
    let prev = hand_frame(now - chrono::Duration::minutes(3), UOI, LOI, ULTP, LLTP);
    let cur = hand_frame(now, [100.0, 350.0, 550.0, 900.0, 700.0], [850.0, 600.0, 500.0, 200.0, 50.0], [250.0, 180.0, 95.0, 50.0, 20.0],
                         [18.0, 50.0, 80.0, 140.0, 220.0]);
    let buildup = analyzer::analyze(&cur, Some(h), Some(&prev), None, &d, &cfg).unwrap();
    let exps = FRAME.expiries();
    let mut classify = vec![];
    for pc in [-5.0, 0.0, 0.3, 5.0, f64::NAN] {
        for oc in [-100.0, 0.0, 100.0] {
            for (pe, oe) in [(0.0, 0.0), (0.5, 50.0)] {
                classify.push(json!([fnum(pc), oc, pe, oe, analyzer::classify_buildup(pc, oc, pe, oe)]));
            }
        }
    }
    let pairs = [(&hand, 23850.0), (&hand, 24050.0), (&hand, 24300.0), (&hand, f64::NAN), (&syn, 24010.0), (&syn2, 23000.0)];
    let rust = json!({
        "synthetic": syn.to_json(), "synthetic_dict": syn.as_dict_json(), "synthetic_text": analyzer::summary_text(&syn),
        "synthetic2": syn2.to_json(), "synthetic2_text": analyzer::summary_text(&syn2), "synthetic2_spot": syn2_spot.to_json(),
        "hand": hand.to_json(), "hand_text": analyzer::summary_text(&hand),
        "buildup": buildup.to_json(),
        "density": [analyzer::density_levels_json(&FRAME, None), analyzer::density_levels_json(&FRAME2, FRAME2.expiries().last().copied())],
        "max_pain": exps.iter().map(|e| fnum(analyzer::max_pain(&FRAME.rows_for(*e, None)))).collect::<Vec<_>>(),
        "pcr": exps.iter().map(|e| { let r = FRAME.rows_for(*e, None); vals(&[analyzer::put_call_ratio(&r, "oi"), analyzer::put_call_ratio(&r, "volume")]) }).collect::<Vec<_>>(),
        "classify": classify,
        "wall_band": analyzer::wall_band_study(&pairs).to_json(),
    });
    check("analyzer", &rust, &golden()["analyzer"]);
}

// ------------------------------------------------------------------------------------------------
// Volatility
// ------------------------------------------------------------------------------------------------

fn bars_json(bars: &[Bar]) -> Value {
    Value::Array(
        bars.iter()
            .map(|b| json!({"day": b.day, "open": fnum(b.open), "high": fnum(b.high), "low": fnum(b.low), "close": fnum(b.close),
                            "vix_close": onum(b.vix_close), "source": b.source}))
            .collect(),
    )
}

fn tail(v: Vec<f64>, n: usize) -> Value {
    vals(&v[v.len().saturating_sub(n)..])
}

#[test]
fn golden_volatility() {
    let (bars, true_vol) = vo::synthetic_daily_bars_with_vol(day("2022-01-03"), 900, 11, 24000.0, 0.15, None, 1.1, 0.2, &Default::default());
    check("vol_bars", &json!({"bars": bars_json(&bars), "true_vol": vals(&true_vol)}), &golden()["vol_bars"]);
    let g = &golden()["volatility"];
    let ests = [Estimator::Close, Estimator::Parkinson, Estimator::Multi, Estimator::Total];
    let mut variances = Map::new();
    let mut realized = Map::new();
    for e in ests {
        variances.insert(e.name().into(), tail(vo::daily_variances(&bars, e), 120));
        realized.insert(e.name().into(), vals(&[5, 20, 60].map(|w| vo::realized(&bars, w, e))));
    }
    check("variances", &Value::Object(variances), &g["variances"]);
    check("realized", &Value::Object(realized), &g["realized"]);

    let garch = vo::GJRGARCHForecaster::new().fit(&bars).unwrap();
    let p = garch.params.unwrap();
    let rust_garch = json!({"params": {"omega": p.omega, "alpha": p.alpha, "lean": p.lean, "beta": p.beta}, "next_vol": garch.next_vol,
                            "dict": garch.to_dict(), "forecast": vals(&[1, 5, 10].map(|d| garch.forecast(d))), "path": vals(&garch.daily_path(10))});
    check("garch", &rust_garch, &g["garch"]);
    let har = vo::HARRVForecaster::new(Estimator::Total).fit(&bars).unwrap();
    check("har", &json!({"dict": har.to_dict(), "forecast": vals(&[1, 5, 10].map(|d| har.forecast(d))), "path": vals(&har.daily_path(10))}), &g["har"]);
    let har_close = vo::HARRVForecaster::new(Estimator::Close).fit(&bars[..400]).unwrap();
    check("har_close", &json!({"dict": har_close.to_dict(), "forecast": vals(&[1, 7].map(|d| har_close.forecast(d)))}), &g["har_close"]);
    let base = vo::BaselineForecaster::new(20).fit(&bars);
    check("baseline", &json!({"forecast": vals(&[1, 5, 10].map(|d| base.forecast(d))), "level": base.level}), &g["baseline"]);
    let path = vo::asymmetric_variance_path(&vo::log_returns(&bars[..60]), &p, 1e-4);
    check("asym_path", &vals(&path), &g["asym_path"]);

    let wf_g = vo::walk_forward_validation(&bars, || Forecaster::GjrGarch(vo::GJRGARCHForecaster::new()), 400, 50, Estimator::Close, 20).unwrap();
    check("wf_garch", &wf_g.to_json(), &g["wf_garch"]);
    let wf_h = vo::walk_forward_validation(&bars, || Forecaster::HarRv(vo::HARRVForecaster::new(Estimator::Total)), 400, 50, Estimator::Close, 20).unwrap();
    check("wf_har", &wf_h.to_json(), &g["wf_har"]);

    let rep = vo::forecast_report(&bars, Some(0.2), 7.0, "gjr_garch", None);
    check("report", &rep.to_json(), &g["report"]);
    let quick = vo::forecast_report(&bars[..500], None, 5.0, "har_rv", Some(&["har_rv"]));
    check("report_quick", &quick.to_json(), &g["report_quick"]);
    let short = vo::forecast_report(&bars[..30], Some(0.15), 5.0, "gjr_garch", None);
    check("report_short", &short.to_json(), &g["report_short"]);
    let vrp: Vec<Value> = [(0.16, 0.12), (0.10, 0.14), (0.12, 0.125), (0.13, 0.125)].iter().map(|(a, b)| vo::variance_risk_premium(*a, *b, 0.01).to_json()).collect();
    check("vrp", &Value::Array(vrp), &g["vrp"]);
    let rules: Map<String, Value> = vo::rule_regime_default(&bars).into_iter().map(|(d, r)| (d, json!(r))).collect();
    check("rule_regime", &Value::Object(rules), &g["rule_regime"]);
    // the last day's rule alone (regime_view's shortcut) agrees with the full pass
    let all = vo::rule_regime_default(&bars);
    assert_eq!(vo::rule_regime_last(&bars), all.get(&bars[bars.len() - 1].day).copied());
}

#[test]
fn golden_real_history() {
    let real = dcore::trained::history_bars();
    let g = &golden()["real"];
    assert_eq!(real.len() as i64, g["count"].as_i64().unwrap());
    assert_eq!(real[0].day, g["first"].as_str().unwrap());
    assert_eq!(real[real.len() - 1].day, g["last"].as_str().unwrap());
    let rep = vo::forecast_report(&real, Some(0.14), 4.0, "gjr_garch", None);
    check("real_report", &rep.to_json(), &g["report"]);
    let rules = vo::rule_regime_default(&real);
    let tailv: Vec<Value> = rules.iter().skip(rules.len() - 300).map(|(d, r)| json!([d, r])).collect();
    check("real_rule_regime", &Value::Array(tailv), &g["rule_regime_tail"]);
}

// ------------------------------------------------------------------------------------------------
// Regime
// ------------------------------------------------------------------------------------------------

fn calls_json(calls: &[rg::RegimeProbs]) -> Value {
    Value::Array(calls.iter().map(rg::probs_json).collect())
}

fn rows_json(probs: &[f64], k: usize) -> Value {
    Value::Array(probs.chunks(k).map(vals).collect())
}

fn obs_json(x: &[rg::Obs]) -> Value {
    Value::Array(x.iter().map(|r| vals(r)).collect())
}

fn world() -> (Vec<Bar>, DayMap<String>) {
    let w = &inputs()["regime_world"];
    let bars = bars_from(&w["bars"]);
    let truth = bars.iter().zip(w["truth"].as_array().unwrap()).map(|(b, r)| (b.day.clone(), r.as_str().unwrap().to_string())).collect();
    (bars, truth)
}

#[test]
fn golden_choice_without_replacement() {
    for c in golden()["choice"].as_array().unwrap() {
        let (s, n, k) = (c[0].as_u64().unwrap(), c[1].as_u64().unwrap() as usize, c[2].as_u64().unwrap() as usize);
        let mut rng = dcore::pyrand::NpRng::new(s);
        let got: Vec<u64> = choice_without_replacement(&mut rng, n, k).into_iter().map(|x| x as u64).collect();
        let want: Vec<u64> = c[3].as_array().unwrap().iter().map(|x| x.as_u64().unwrap()).collect();
        assert_eq!(got, want, "choice seed {s} n {n} k {k}");
    }
}

#[test]
fn golden_regime_model() {
    let (bars, truth) = world();
    let g = &golden()["regime"];
    let (days, x) = rg::regime_observations(&bars);
    let model = HiddenMarkovModel::default().fit(&x).unwrap();
    let calls = rg::regimes_without_look_ahead(&bars, 120, 40, 0).unwrap();
    let look: Map<String, Value> = calls.iter().map(|(d, c)| (d.clone(), c.to_json())).collect();
    let trades: Vec<(String, f64)> = g["trades"].as_array().unwrap().iter().map(|t| (t[0].as_str().unwrap().to_string(), f(&t[1]))).collect();
    let sep = |ts: &[(String, f64)], a: &str, b: &str| rg::regime_separation(ts.iter().map(|(r, x)| (r.as_str(), *x)), a, b).to_json();
    let smooth = model.smooth(&x);
    let smooth_rows: Vec<Value> = smooth.chunks(3).step_by(7).map(vals).collect();
    let rules_only: DayMap<&'static str> = vo::rule_regime_default(&bars);
    let rules_only: DayMap<String> = rules_only.into_iter().map(|(d, r)| (d, r.to_string())).collect();
    let for_entry: Map<String, Value> = rg::regimes_for_entry(&calls, &bars).into_iter().map(|(d, r)| (d, json!(r))).collect();
    let seed3 = HiddenMarkovModel { seed: 3, n_init: 2, ..Default::default() }.fit(&x[..150]).unwrap();
    let rust = json!({
        "days": days, "X": obs_json(&x), "model": model.to_dict(), "describe": model.describe(),
        "filter": rows_json(&model.filter(&x), 3), "smooth": smooth_rows, "calls": calls_json(&model.calls(&x)),
        "current": rg::current_regime(&bars, Some(&model)).unwrap().to_json(),
        "current_fresh": rg::current_regime(&bars[..200], None).unwrap().to_json(),
        "look_ahead_free": look,
        "compare": rg::compare_with_rules(&bars, &calls, Some(&truth)).to_json(),
        "compare_rules_only": rg::compare_with_rules::<String, String>(&bars, &rules_only, None).to_json(),
        "for_entry": for_entry,
        "separation": [sep(&trades, "stressed", "calm"), sep(&trades[..5], "stressed", "calm"), sep(&trades, "trending", "calm")],
        "trades": g["trades"],
        "view_synthetic": rg::regime_view(&bars).unwrap().unwrap().to_json(),
        "seed3": seed3.to_dict(),
    });
    check("regime", &rust, g);
}

#[test]
fn golden_regime_real_history() {
    let real = dcore::trained::history_bars();
    let g = &golden()["regime_real"];
    let (days, x) = rg::regime_observations(&real);
    let model = rg::trained_regime_model(&real).expect("trained regime model");
    let probs = model.filter(&x);
    let n = x.len();
    let calls = model.calls(&x);
    let rust = json!({
        "days_count": days.len(), "first_day": days[0], "X_head": obs_json(&x[..50]), "X_tail": obs_json(&x[n - 50..]),
        "filter_tail": rows_json(&probs[(n - 200) * model.k..], model.k), "calls_tail": calls_json(&calls[n - 200..]),
        "view": rg::regime_view(&real).unwrap().unwrap().to_json(), "describe": model.describe(),
    });
    check("regime_real", &rust, g);
    // last_call is calls(x)[-1]
    assert_eq!(model.last_call(&x).unwrap(), calls[n - 1]);
}

// ------------------------------------------------------------------------------------------------
// Fall response
// ------------------------------------------------------------------------------------------------

fn events_json(ev: &fr::FallEvents, n: usize) -> Value {
    let n = n.min(ev.len());
    let mut payoffs = Map::new();
    for (name, v) in fr::PAYOFFS.iter().zip(&ev.payoffs) {
        payoffs.insert((*name).into(), vals(&v[..n]));
    }
    json!({"days": ev.days[..n], "move_pct": vals(&ev.move_pct[..n]), "regime": ev.regime[..n], "payoffs": payoffs})
}

const BAND_MOVES: [f64; 9] = [-0.2, -0.5, -0.7, -1.0, -2.5, -3.0, -3.5, 0.8, f64::NAN];

fn long_bars() -> Vec<Bar> {
    vo::synthetic_daily_bars_default(day("2018-01-01"), 1500, 11)
}

#[test]
fn golden_fall_response() {
    let g = &golden()["fall"];
    let bars = long_bars();
    let table = FallResponseTable::from_bars_default(&bars).unwrap();
    let mut lookups = vec![];
    for m in [-0.3, -0.7, -1.4, -2.2, -2.6, -3.4, -4.0, -6.0, 0.4, 1.2, f64::NAN] {
        for regime in [None, Some("calm"), Some("trending"), Some("stressed"), Some("bogus")] {
            let r = table.lookup(m, regime);
            lookups.push(json!({"move": fnum(m), "regime": regime, "summary": r.summary(), "text1": r.text(1), "text2": r.text(2),
                                "vix_median": fnum(r.vix_median()), "vol_median3": fnum(r.vol_median(3))}));
        }
    }
    let closes = [100.0, 101.0, 100.0, 101.0, 100.0, 98.0, 99.0, 97.0, 97.5];
    let small: Vec<Bar> = closes
        .iter()
        .enumerate()
        .map(|(i, c)| quant::util::bar(&format!("2026-01-{:02}", i + 5), *c, *c, *c, *c, Some(10.0 + i as f64)))
        .collect();
    let small_regimes: DayMap<&str> = small.iter().enumerate().map(|(i, b)| (b.day.clone(), if i == 4 { "stressed" } else { "calm" })).collect();
    let ev_small = fr::fall_events(&small, Some(&small_regimes), 3, None).unwrap();
    let ev_long = fr::fall_events_default(&bars).unwrap();
    let mut long_head = events_json(&ev_long, 40);
    long_head["count"] = json!(ev_long.len());
    let ev_close = fr::fall_events::<&str>(&bars[..200], None, 20, Some(Estimator::Close)).unwrap();
    let mut close_payoffs = Map::new();
    for (name, v) in fr::PAYOFFS.iter().zip(&ev_close.payoffs) {
        close_payoffs.insert((*name).into(), vals(v));
    }
    let flat = vo::AsymmetricParams { omega: 0.15 * 0.15 / 252.0, alpha: 0.0, lean: 0.0, beta: 0.0 };
    let second = vo::synthetic_daily_bars(day("2018-01-01"), 750, 61, 24000.0, 0.15, Some(flat), 1.1, 0.2);
    let joined = fr::concatenate_bars(&bars[..750], &second, &Default::default());
    let none: Option<&DayMap<&str>> = None;
    let st = |b: &[Bar], o: &StabilityOptions| fr::stability_report(b, none, o).unwrap();
    let rules600 = vo::rule_regime_default(&bars[..600]);
    let given = FallResponseTable::from_bars(&bars[..600], Some(&rules600), 10, 20).unwrap();
    let rust = json!({
        "bands": BAND_MOVES.iter().map(|m| json!([fnum(*m), fr::band_of(*m)])).collect::<Vec<_>>(),
        "events_small": events_json(&ev_small, usize::MAX),
        "events_long_head": long_head,
        "events_close": close_payoffs,
        "table": table.to_dict(), "slopes": table.slopes(), "lookups": lookups,
        "stability": st(&bars, &StabilityOptions::default()),
        "stability_joined": st(&joined, &StabilityOptions::default()),
        "stability_4": st(&bars, &StabilityOptions { periods: 4, payoffs: &["vix_change", "vol_multiple_2"], rel_tol: 0.3, ..Default::default() }),
        "joined_days": joined[745..760].iter().map(|b| json!(b.day)).collect::<Vec<_>>(),
        "joined_closes": vals(&joined[745..760].iter().map(|b| b.close).collect::<Vec<_>>()),
        "table_given": given.to_dict(),
        "session_move": vals(&[fr::session_move_pct(&bars, 23520.0, "2099-01-01"), fr::session_move_pct(&bars, 23520.0, &bars[bars.len() - 1].day),
                               fr::session_move_pct(&[], 100.0, "2020-01-01"), fr::session_move_pct(&bars, 0.0, "2099-01-01")]),
    });
    check("fall", &rust, g);
}

#[test]
fn golden_fall_table_trained() {
    let real = dcore::trained::history_bars();
    let table = fr::trained_fall_table(&real).expect("trained fall table");
    let mut rust = vec![];
    for m in [-0.8, -1.5, -2.5, -3.5, 0.5] {
        for r in [None, Some("calm"), Some("stressed")] {
            rust.push(json!({"move": m, "regime": r, "summary": table.lookup(m, r).summary()}));
        }
    }
    check("fall_real", &Value::Array(rust), &golden()["fall_real"]);
}

// ------------------------------------------------------------------------------------------------
// Move
// ------------------------------------------------------------------------------------------------

fn samples_json(ss: &[Sample]) -> Value {
    Value::Array(
        ss.iter()
            .map(|s| json!({"ts": dcore::clock::dt_iso(&s.ts), "day": date_iso(s.day), "spot": fnum(s.spot), "features": vals(&s.features),
                            "move": fnum(s.move_), "move_points": fnum(s.move_points), "regime": s.regime, "weekday": s.weekday}))
            .collect(),
    )
}

fn hm(h: u32, m: u32) -> chrono::NaiveTime {
    chrono::NaiveTime::from_hms_opt(h, m, 0).unwrap()
}

#[test]
fn golden_move_samples() {
    let cfg = cfg();
    let hist = move_history();
    let g = &golden()["move"];
    let cues: HashMap<String, Cue> = inputs()["move_cues"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(d, c)| (d.clone(), Cue { gift_nifty: c.get("gift_nifty").and_then(|v| v.as_f64()), us_close: c.get("us_close").and_then(|v| v.as_f64()) }))
        .collect();
    let events: Vec<dcore::model::Event> = inputs()["move_events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| dcore::model::Event::new(day(e[0].as_str().unwrap()), e[1].as_str().unwrap(), e[2].as_str().unwrap(), e[3].as_i64().unwrap(), None, "").unwrap())
        .collect();
    // daily bars of the history (bars_from_history) and a regime per day
    let mut by_day: Vec<(String, Vec<f64>, f64)> = vec![];
    for (ts, s) in &hist {
        let d = date_iso(ts.date_naive());
        match by_day.last_mut() {
            Some(last) if last.0 == d => {
                last.1.push(s.frame().spot);
                last.2 = s.frame().vix;
            }
            _ => by_day.push((d, vec![s.frame().spot], s.frame().vix)),
        }
    }
    let hist_bars: Vec<Bar> = by_day
        .iter()
        .map(|(d, v, vix)| {
            let hi = v.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let lo = v.iter().copied().fold(f64::INFINITY, f64::min);
            quant::util::bar(d, v[0], hi, lo, v[v.len() - 1], Some(*vix))
        })
        .collect();
    let fake_regimes: DayMap<&str> = hist_bars.iter().enumerate().map(|(i, b)| (b.day.clone(), rg::REGIMES[i % 3])).collect();
    // the end-of-day history: the stored closing snapshots
    let eod: Vec<(dcore::clock::Dt, Snapshot)> = hist.iter().filter(|(ts, s)| !s.frame().rows.is_empty() && ts.time() >= hm(15, 0)).cloned().collect();
    let none: Option<&DayMap<&str>> = None;
    let open = BuildOptions { window_end: "open".into(), ..Default::default() };
    let run = |h: &[(dcore::clock::Dt, Snapshot)], o: &BuildOptions, cues: Option<&HashMap<String, Cue>>, ev: &[dcore::model::Event],
               daily: Option<&[Bar]>, regimes: Option<&DayMap<&str>>| samples_json(&mv::build_samples(h, o, &cfg, cues, ev, daily, regimes).unwrap());
    let rust = json!({
        "open": run(&hist, &open, None, &[], None, none),
        "same_time": run(&hist, &BuildOptions::default(), None, &[], None, none),
        "two_sessions": run(&hist, &BuildOptions { decision_time: hm(14, 0), window_sessions: 2, lookback_days: 21, ..Default::default() }, None, &[], None, none),
        "minutes": run(&hist, &BuildOptions { decision_time: hm(13, 0), window_minutes: Some(120), ..Default::default() }, Some(&cues), &events, None, none),
        "cues_events": run(&hist, &open, Some(&cues), &events, None, Some(&fake_regimes)),
        "eod": run(&eod, &open, None, &[], Some(&hist_bars), none),
        "eod_plain": run(&eod, &BuildOptions::default(), None, &[], None, none),
    });
    check("move_samples", &rust, g);
}

/// The Python test's `Wiggle`: the baseline, abstaining when the previous move was small.
struct Wiggle(BaselineSignal);

impl MoveSignalModel for Wiggle {
    fn fit(&mut self, samples: &[Sample]) -> Result<(), String> {
        self.0.fit(samples)
    }
    fn predict(&self, samples: &[Sample]) -> Vec<MovePrediction> {
        let mut out = self.0.predict(samples);
        for (s, p) in samples.iter().zip(out.iter_mut()) {
            if s.features[0].abs() < 0.006 {
                p.signal = "no_signal";
            }
        }
        out
    }
}

#[test]
fn golden_move_models() {
    let g = &golden()["move_models"];
    let fake = fake_samples();
    let mut base = BaselineSignal::default();
    base.fit(&fake[..150]).unwrap();
    let rates = base.rates.unwrap();
    let mm = MoveModel::default();
    let mut signal = vec![];
    for a in [0.2, 0.5, 0.66, 0.9] {
        for b in [0.1, 0.35, 0.5, 0.7] {
            signal.push(json!([a, b, mm.signal(a, b)]));
        }
    }
    let eam: Vec<Value> = [(-0.01, 0.0, 0.01), (-0.004, 0.002, 0.012), (0.0, 0.0, 0.0), (-0.02, -0.01, 0.001)]
        .iter()
        .map(|(a, b, c)| json!([a, b, c, fnum(MoveModel::expected_abs_move(*a, *b, *c, 24000.0))]))
        .collect();
    let rust = json!({
        "baseline_rates": {"1": vals(&[rates[0].0, rates[0].1]), "-1": vals(&[rates[1].0, rates[1].1])},
        "baseline_predict": base.predict(&fake[150..170]).iter().map(|p| p.to_json()).collect::<Vec<_>>(),
        "wf_baseline": mv::walk_forward_validate(&fake, 4, 80, 0.003, 2.0, || BaselineSignal::new(0.003)).unwrap(),
        "wf_wiggle": mv::walk_forward_validate(&fake, 3, 100, 0.004, 5.0, || Wiggle(BaselineSignal::new(0.004))).unwrap(),
        "signal": signal,
        "expected_abs_move": eam,
    });
    check("move_models", &rust, g);
}
