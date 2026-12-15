//! The ranker and suggest helpers the profile simulators' multi-day model reads (algo_live imports them from
//! ranker.py and suggest.py; in Rust they live in the rank crate, which depends on the opening crate).

use chrono::NaiveDate;
use dcore::clock::Dt;
use dcore::config::Settings;
use dcore::model::Event;
use dcore::trained::HistoryBar;
use opening::algo_live::RankKit;
use quant::pricing::PricedChain;
use rank::ranker::{self, DayFeatures, TodayBar, DAY_FEATURES, STRATEGY_FEATURES};
use rank::suggest::{holding_view, profile};
use strat::strategies::StrategyBuild;

/// The real helpers.
pub struct DeskRankKit;

fn named(f: DayFeatures) -> Vec<(String, f64)> {
    DAY_FEATURES.iter().zip(f.values).map(|(k, v)| (k.to_string(), v)).collect()
}

impl RankKit for DeskRankKit {
    fn expiry_index(&self, days: &[NaiveDate], t: usize) -> Option<usize> {
        ranker::expiry_index(days, t)
    }

    fn live_features(
        &self,
        bars: &[HistoryBar],
        spot: f64,
        vix: f64,
        now: &Dt,
        expiry: NaiveDate,
        sessions_left: i64,
        events: &[Event],
        today: (f64, f64, f64),
    ) -> Option<Vec<(String, f64)>> {
        let tb = TodayBar { open: Some(today.0), high: Some(today.1), low: Some(today.2) };
        ranker::live_features(bars, spot, vix, now, expiry, sessions_left, events, Some(&tb)).map(named)
    }

    fn features_at_last(&self, rows: &[HistoryBar], sessions_left: i64, event_ahead: bool) -> Option<Vec<(String, f64)>> {
        let last = rows.last()?;
        let regimes = quant::volatility::rule_regime_default(rows);
        let regime = regimes.get(&last.day).copied().unwrap_or("calm");
        let s = ranker::series(rows);
        ranker::features_at(rows, &s, rows.len() - 1, sessions_left, regime, event_ahead).map(named)
    }

    fn strategy_inputs(
        &self,
        b: &StrategyBuild,
        priced: &PricedChain,
        sessions_left: i64,
        rv20: f64,
        family: &str,
        spot: f64,
        tau: f64,
        cfg: &Settings,
    ) -> Result<(f64, Vec<(String, f64)>), String> {
        let (mv, days) = holding_view("selling", sessions_left, rv20);
        let p = profile(b, priced, mv, days)?;
        let cap = ranker::capital_of(b, spot, tau, priced.rate, cfg);
        let f = ranker::strategy_features(b, &p, cap, family, spot)?;
        Ok((cap, STRATEGY_FEATURES.iter().zip(f).map(|(k, v)| (k.to_string(), v)).collect()))
    }
}
