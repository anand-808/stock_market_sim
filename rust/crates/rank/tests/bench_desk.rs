//! Release-mode timing of one desk view refresh (desk_view with every panel, suggestions on).
//! Run: cargo test -p rank --release --test bench_desk -- --ignored --nocapture
use std::time::Instant;

use chrono::{Duration, NaiveDate, NaiveTime};
use dcore::clock::combine;
use dcore::config::Settings;
use feeds::feeds::{BrokerFeed, SyntheticFeed, SyntheticOptions};
use rank::desk::{clear_caches, desk_view, CarryContext, DeskOptions, EvaluationContext, PickContext};
use rank::ranker::TodayBar;
use quant::util::Bar;

#[test]
#[ignore]
fn bench_desk_view_refresh() {
    let cfg = Settings::default();
    let now = combine(NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(), NaiveTime::from_hms_opt(10, 30, 0).unwrap(), &cfg);
    let bars: Vec<Bar> = dcore::trained::history_bars().into_iter().filter(|b| b.day.as_str() < "2026-12-01").collect();
    let mut feed = SyntheticFeed::new(SyntheticOptions { seed: 11, cfg: cfg.clone(), ..Default::default() });
    let prev = feed.fetch_frame(&(now - Duration::minutes(3))).unwrap();
    let frame = feed.fetch_frame(&now).unwrap();
    let today_bar = Bar { day: "2026-12-01".into(), open: frame.spot, high: frame.spot * 1.002, low: frame.spot * 0.997,
                          close: frame.spot, vix_close: None, source: String::new() };
    let today = TodayBar { open: Some(frame.spot), high: Some(frame.spot * 1.002), low: Some(frame.spot * 0.997) };
    let run = |frame: &dcore::model::ChainFrame, prev: &dcore::model::ChainFrame, now| {
        let carry = CarryContext::new(&bars, Some(&today_bar));
        let eval = EvaluationContext { key: Some("iron_condor"), bars: &bars, ..Default::default() };
        let pick = PickContext { bars: &bars, suggest: true, today: Some(&today), ..Default::default() };
        let o = DeskOptions {
            prev: Some(prev),
            now: Some(now),
            volatility_bars: Some(&bars),
            carry_context: Some(&carry),
            evaluation_context: Some(&eval),
            pick_context: Some(&pick),
            ..Default::default()
        };
        desk_view(frame, &cfg, &o).unwrap()
    };
    for i in 0..3 {
        clear_caches();
        let t = Instant::now();
        let v = run(&frame, &prev, now);
        println!("cold (fresh caches) call {i}: {:.1} ms, {} bytes", t.elapsed().as_secs_f64() * 1e3, v.to_string().len());
    }
    let t = Instant::now();
    let _ = run(&frame, &prev, now);
    println!("same frame again: {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
    let mut prev = frame.clone();
    let mut t_now = now;
    for i in 0..5 {
        t_now = t_now + Duration::seconds(4);
        let next = feed.fetch_frame(&t_now).unwrap();
        let t = Instant::now();
        let _ = run(&next, &prev, t_now);
        println!("new frame {i}: {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
        prev = next;
    }
}

#[test]
#[ignore]
fn bench_parts() {
    use strat::strategies::{build, describe, payoff_today, PayoffOpts, FULL_LIBRARY, margin_estimate};
    let cfg = Settings::default();
    let now = combine(NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(), NaiveTime::from_hms_opt(10, 30, 0).unwrap(), &cfg);
    let bars: Vec<Bar> = dcore::trained::history_bars().into_iter().filter(|b| b.day.as_str() < "2026-12-01").collect();
    let mut feed = SyntheticFeed::new(SyntheticOptions { seed: 11, cfg: cfg.clone(), ..Default::default() });
    let frame = feed.fetch_frame(&now).unwrap();
    let priced = quant::pricing::price_chain(&frame, &cfg, Some(now), "black-76").unwrap();
    let e = priced.nearest_expiry();
    let time = |name: &str, n: usize, f: &mut dyn FnMut()| {
        f();
        let t = Instant::now();
        for _ in 0..n { f(); }
        println!("{name}: {:.3} ms", t.elapsed().as_secs_f64() * 1e3 / n as f64);
    };
    let builds: Vec<_> = FULL_LIBRARY.values().filter_map(|t| build(t, &priced, e, 1, None, "mid", &cfg).ok()).collect();
    time("price_chain", 20, &mut || { quant::pricing::price_chain(&frame, &cfg, Some(now), "black-76").unwrap(); });
    time("61 builds", 20, &mut || { for t in FULL_LIBRARY.values() { let _ = build(t, &priced, e, 1, None, "mid", &cfg); } });
    time("61 describe", 20, &mut || { for b in &builds { describe(b, &priced, &cfg).unwrap(); } });
    let iv = |c: &strat::strategies::Leg| priced.current_iv(c.expiry, c.strike, c.kind);
    time("61 margin", 20, &mut || { for b in &builds { margin_estimate(b, priced.frame.spot, 0.01, priced.rate, &cfg, Some(&iv)); } });
    let grid: Vec<f64> = (0..121).map(|i| 24000.0 * (0.96 + i as f64 * 0.08 / 120.0)).collect();
    time("61 payoff_today 121", 20, &mut || { for b in &builds { payoff_today(b, &grid, 0.01, priced.rate, &PayoffOpts { iv_for: Some(&iv), ..Default::default() }); } });
    time("61 strategy_view", 20, &mut || { for b in &builds { rank::desk::strategy_view(b, &priced, &cfg, 0.04, 121, 1.0).unwrap(); } });
    let today = TodayBar { open: Some(frame.spot), high: None, low: None };
    time("suggest_view", 5, &mut || { rank::desk::suggest_view(&priced, &bars, &[], &cfg, None, None, &[], Some(&today)); });
    time("pick_view selling", 5, &mut || { decide::picker::pick_view(&priced, &bars, "selling", Some(now), &[], false, &cfg, None, &[]).unwrap(); });
    time("pick_view buying", 5, &mut || { decide::picker::pick_view(&priced, &bars, "buying", Some(now), &[], false, &cfg, None, &[]).unwrap(); });
    time("regime_view", 5, &mut || { quant::regime::regime_view(&bars).unwrap(); });
    time("Debug bars", 5, &mut || { let _ = format!("{:?}", &bars).len(); });
}
