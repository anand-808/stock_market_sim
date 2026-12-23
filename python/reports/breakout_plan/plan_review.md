# Strategy review: breakout plan, up list (top 10, 25% or more)

Reviewed 2026-12-23 18:41. **Fail: at least one check failed, so the result is blocked.**

Checks: 8 pass, 3 warn, 1 fail, 4 missing

Acceptable fall: Rs 25,000 (the owner's own figure for stock trades (22 Dec 2026)).

* Rs 2,500 lost at the stop on every trade. Prices are the stock's own, hourly bars; no option prices.
* Chosen on 2014-24. The forecasts of 2025-26 had been looked at before with other trades (STOCK_MODELS.md), so those years are not wholly fresh.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 289 test trades (at least 100 needed); 64 trades per tuned setting (445 trades, 7 settings; at least 20). |
| Nearby settings | pass | chosen Rs 1,35,656; 8 neighbours from Rs 1,17,912 to Rs 1,45,165. |
| Chosen period against the later one | warn | 2024-01-01 to 2024-12-31 Rs 911 a trade, 2025-01-01 to 2026-12-31 Rs 469 (52% kept). |
| Many tries against luck | pass | chosen Rs 1,35,656 against the best of the same search on shuffled labels: 95th percentile Rs 62,366 over 20 runs. |
| Seeds | warn | 5 seeds from Rs 41,580 to Rs 1,48,908 (spread Rs 1,07,327), median Rs 1,35,656, against a result of Rs 1,35,656. |
| Concentration | warn | total Rs 2,77,763; without the best 5 trades: Rs 2,48,639, best month (2024-01): Rs 2,27,165, best year (2024): Rs 1,35,656. |
| Bootstrap | fail | 10,000 resampled years of 151 trades: deepest fall -Rs 39,292 at the 5% end (median -Rs 21,450); the year's total Rs 27,179 to Rs 1,61,302, below zero 1% of the time; acceptable fall Rs 25,000. |
| Look-ahead | pass | as built Rs 1,35,656, inputs one bar later Rs 75,633. |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | pass | 445 trades: Rs 2,77,763 with the model's slippage (Rs 14,511 of it), Rs 2,63,252 at double. |
| Thin or stale candles | pass | 0 of 445 trades (0.0%) priced from thin or stale candles. |
| Gaps through stops | pass | 174 overnight stops checked; 7 opened through the stop, and every one was booked at or beyond the open. |
| Costs | pass | 445 trades: Rs 2,77,763 after Rs 29,023 of costs; Rs 2,63,252 at 1.5x costs, Rs 2,48,741 at 2x. |
| Fill timing | missing | Not checked: needs entry and exit times. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

