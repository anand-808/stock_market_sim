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

## Results: every version fails the reviewer

"corr" is the forecast's correlation with the index's later move. Costs are 6.9 points in 10,000 a futures round trip.

| test | stock-led forecasts, Nifty | gain a trade before costs (bps) | winner on the choose period, judged later |
|---|---|---|---|
| 5-minute, Jul 2025 to Dec 2026 | corr 0.01 to 0.04 up to 1 hour, 0.05 to 0.09 to the close | 0 to 1.0 up to 1 hour, about 2 to 3 to the close | ridge, Nifty, close: +Rs 12,432, then -Rs 29,753 (16 trades) |
| hourly, 2025-26 | net 0.04 to 0.06 | 0.2 to 1.2 | net, Bank Nifty, next day: +Rs 65,353, then -Rs 1,39,571 |
| daily, 2018-26 | 0.05 to 0.07 next day; no different from 0 since 2024 | about 4.5 next day | blend, Bank Nifty, 5 days: +Rs 17.4 lakh, then +Rs 8.2 lakh, within luck |

- The stocks' real moves rolled up match the index above 0.98, so the weak part is forecasting a stock: about half the directions are right.
- On minutes, 17 of 48 stock-led scores have a 5% bound above zero (overlapping tests): a faint signal, far below cost.
- To the close, trading every time would need a correlation near 0.24. The blend scored 0.09, 0.13 and 0.05 in the three half-years.
- Over the index's own history the gain is within luck (hourly and daily, Nifty). The same paired check is not done on minutes.
- No broker minutes: CAIRN, HDFC, IDFC, INDIABULLS. The minute forecasts and prices stay on the laptop; `5min_scores.csv` holds scores only.

Next: leave the models as they are and score the to-the-close forecast on new months.
