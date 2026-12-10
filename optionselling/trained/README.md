# Trained models

Everything the desk learnt from real market data, as plain CSV and JSON you can read and diff.
Retrain with `python -m optionselling.cli train <name>` (or `train all`), then commit and deploy.

## Training data

| File | What | Rows | Range | Source |
|---|---|---|---|---|
| `nifty_vix_daily.csv` | Nifty 50 daily open, high, low, close and the India VIX close | 4,648 | 3 Mar 2008 to 10 Dec 2026 | Kite daily candles (Nifty 50 token 256265, India VIX 264969); VIX is missing for most of 2008, early 2009 and 8 days of 2013 |

Refresh: fetch newer daily candles from the broker as JSON, then
`python tools/merge_daily_history.py --nifty nifty.json --vix vix.json` (new days are added, old ones kept).

The desk copies this file into its `daily_bars` table each time it starts (`trained.seed_daily_bars`), and
after each close adds that day's bar from its own snapshots (source `own`) until the next refresh replaces it.

## Models

| File | Model | Type | Trained on | Validation (walk-forward, unseen days) | Used by the desk |
|---|---|---|---|---|---|
| `volatility.json` | GJR-GARCH(1,1) and HAR-RV volatility forecasts | statistical | 4,648 days, 2008 to 2026 | GJR-GARCH beats 20-day realised volatility in all 3 periods (QLIKE +0.71% overall); HAR-RV +0.25% | yes: parameters rolled forward on the stored history (IV vs forecast, evaluator, picker) |
| `regime.json` | 3-state hidden Markov model (calm, trending, stressed) on trend, realised volatility and VIX | statistical | 4,633 days, 2008 to 2026 | regime at each close explains 12.8% of the next 5 sessions' volatility vs 5.4% for the rule-based tags; flagged stressed before 25% of the wildest tenth of weeks (rules 14%) | yes: regime view, picker, trade generator, overnight planner |
