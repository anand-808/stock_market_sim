# Forecasting the index from its stocks (research, 27 Dec 2026)

**Nothing here is live, places an order or changes profiles 1 to 5.** Code: `python/optionselling/index_from_stocks.py`,
`python/tools/run_index_from_stocks.py` (fit and score), `review_index_from_stocks.py` (trades and the reviewer),
`merge_index_runs.py`. Scores: `python/reports/index_from_stocks/`. Broker minute prices are on the laptop only.

## Why the first version (`index_rollup.py`) found nothing

1. Its stock model was taught `t_own1`, a stock's move **minus the average stock's**: the shared move, which is what moves an index,
   was removed. A perfect forecast of that target, rolled up, matches Nifty's next-day move with correlation 0.33 to 0.48; the stocks'
   real moves rolled up match it with 0.98 to 1.00.
2. `day_losses` scored `chart_model.RISK_TARGETS` (gaps, ranges, stops), never the direction. `ret1` was fitted and not reported.
3. Forecasts in "normal days" were added up without each stock's own size of move (a small effect).

The weights (`index_weights.py`) and the adding up are right.

## The new version

Each stock's full move is forecast, turned back into per cent, weighted by that day's index weight and summed. Horizons: 5, 15, 30, 60 minutes
and the close (broker minutes, Sep 2024 on), 1 to 3 hours, the close and the next day (hourly, 2024 on), 1, 2 and 5 days (2009 on).
Models: pooled LightGBM over all stocks; a GRU shared by all stocks, taught on the stocks' and the index's move together; the same with attention
between stocks. Compared with: the index's own history (ridge, trees), the weighted sum so far, the first version's target, a run on moved outcomes.
Walk-forward, 3 seeds. Forecasts start one minute (minutes), one bar's open (hourly) or the same close (daily) after the inputs end.
`tests/test_index_from_stocks.py`: finds a planted lead, finds nothing in noise, inputs do not change when later prices do.
Before Sep 2024 Nifty has no weight list on file, so older weights use the first list's units with that day's prices and members.
