# Trained models

Everything the desk learnt from real market data, as plain CSV and JSON you can read and diff.
Retrain with `python -m optionselling.cli train <name>` (or `train all`), then commit and deploy.

## Training data

| File | What | Rows | Range | Source |
|---|---|---|---|---|
| `nifty_vix_daily.csv` | Nifty 50 daily open, high, low, close and the India VIX close | 4,648 | 3 Mar 2008 to 10 Dec 2026 | Kite daily candles (Nifty 50 token 256265, India VIX 264969); VIX is missing for most of 2008, early 2009 and 8 days of 2013 |

| `events_history.csv` | Scheduled market events with IST time: FOMC decisions, RBI policy decisions, Union Budgets, Lok Sabha results | 259 | Jan 2011 to Nov 2027 (RBI to Feb 2027 from its MPC schedule; Budget 2027 expected 1 Feb) | federalreserve.gov, rbi.org.in press releases and MPC schedule, Wikipedia |
| `global_daily.csv` | S&P 500, Nasdaq 100, US VIX and Nikkei 225 daily closes (exchange dates) | 4,923 | 2 Jan 2008 to 9 Dec 2026 | Yahoo Finance chart data |

Refresh the last two with `python tools/fetch_market_history.py --raw-dir <folder>`; the desk copies them into its
events and global_cues tables at start (`trained.seed_events_and_cues`).

Refresh: fetch newer daily candles from the broker as JSON, then
`python tools/merge_daily_history.py --nifty nifty.json --vix vix.json` (new days are added, old ones kept).

The desk copies this file into its `daily_bars` table each time it starts (`trained.seed_daily_bars`), and
after each close adds that day's bar from its own snapshots (source `own`) until the next refresh replaces it.

Daily Nifty option chains for the premium and move models (and the ranker's real-price check) are not stored here (107 MB): fetch them with
`python tools/fetch_nse_fo_bhavcopy.py --start 2023-12-11 --end <day> --raw-dir <zips> --out nifty_fo_eod.csv`
(NSE's public F&O bhavcopy, 739 sessions to 10 Dec 2026), then `train premium --chain-csv nifty_fo_eod.csv`.

Each model's own dataset (features and targets, one folder per model) is written by
`python -m optionselling.cli training-data --out <folder> [--chain-csv nifty_fo_eod.csv]`.

## Models

| File | Model | Type | Trained on | Validation (walk-forward, unseen days) | Used by the desk |
|---|---|---|---|---|---|
| `volatility.json` | GJR-GARCH(1,1) and HAR-RV volatility forecasts | statistical | 4,648 days, 2008 to 2026 | GJR-GARCH beats 20-day realised volatility in all 3 periods (QLIKE +0.71% overall); HAR-RV +0.25% | yes: parameters rolled forward on the stored history (IV vs forecast, evaluator, picker) |
| `regime.json` | 3-state hidden Markov model (calm, trending, stressed) on trend, realised volatility and VIX | statistical | 4,633 days, 2008 to 2026 | regime at each close explains 12.8% of the next 5 sessions' volatility vs 5.4% for the rule-based tags; flagged stressed before 25% of the wildest tenth of weeks (rules 14%) | yes: regime view, picker, trade generator, overnight planner |
| `fall.json` | Fall-response table: VIX and realised volatility after Nifty falls, by fall size and regime (event study plus location-scale quantile regression) | statistical | 4,626 sessions, 1,180 falls of 0.5% or more | built on 2008–2018, scored on 449 falls in 2019–2026: 76–79% inside its 10–90% range (aim 80%); quantile loss better than "what follows any day" by 12% (next-day volatility), 8% (5-day), 4% (VIX). The fall effect's size drifts between periods (stability check fails), so lookups use the band table first | yes: evaluator's fall check, exit manager's fall rule |
| `gap.json` | Overnight gap model: every night's gap (open vs previous close) with its regime, close strength and weekend/holiday break; the desk draws from the closest bucket, rescaled to today's VIX | statistical (empirical) | 3,950 nights, 2011 to 2026 (opens before 2011 are mostly the previous close, so left out) | out of sample 2021–2026: quantile loss 3.0% better than all past gaps; drawing from the last 1,250 nights only, 75% inside 10–90% (aim 80%) and a gap beyond 0.5% expected on 23% of nights (actual 25%); with all nights it was 70% and 18%. Events (FOMC, elections) and the US close cue were tried as conditions: no gain beyond VIX scaling (best +0.05% on 2016–2020), so not used | yes: overnight planner and carry decision |
| `premium.json` | Premium model: staged regression trees for each out-of-the-money option's IV change to the next close | ML (gradient-boosted trees, numpy) | 59,470 option rows over 698 sessions, Dec 2023 to Dec 2026 (NSE F&O bhavcopy) | IV change: squared error 19.8% below "IV unchanged", ahead in 95% of 22 blocks; but the premium it gives at the next close is 26% further off (gains are on near-expiry options with little vega) | no: `used_by_desk` false; the desk needs it to beat "IV unchanged" on the premium too. Vega-weighted training was tried too (best: vega squared, -0.9% / +0.3% on the premium in the two halves of the test period), no edge |
| `move.json` | Move model: calibrated classifier and quantiles for the move to the next close, 28 features at the close | ML (scikit-learn trees) | 718 sessions, Jan 2024 to Dec 2026 | with the US move and the event flags too: 27 calls in 3 years, 48% hit, loses after costs; the rule "follow yesterday's direction" beats it in 3 of 4 folds | no: buyer direction stays rule-based (only the verdict is stored, not the trees) |
| `ranker.json` | Strategy ranker: expected result of the six core credit trades (short straddle, short strangle, iron condor, iron butterfly, bull put and bear call spreads) from the day's features and each trade's exposures, with stand-aside when none is expected to make money | ML (gradient-boosted trees, numpy) | 265,533 replayed trades (61 strategies) over 4,353 sessions, 2009 to 2026, on chains priced from each close and the VIX | walk-forward by year 2014–2026: +1.61% of capital per trade, 0.140 per unit of swing, vs always the short straddle 0.130 and the rule-based pick −0.011; ahead of the rules in 11 of 13 years, of the straddle in 8 (from 2024 it picks the straddle on nearly every day). On real NSE chains, 590 sessions Jul 2024 to Dec 2026: 0.068 per unit of swing vs straddle 0.065 and rules 0.013 | yes: leads Best for now on live Nifty history (`ranker.trained_ranker`); the other strategies stay rule-ranked |
