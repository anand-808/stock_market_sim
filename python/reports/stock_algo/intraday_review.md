# Strategy review: Stock algo, Intraday

Reviewed 2026-12-22 17:12. **Fail: at least one check failed, so the result is blocked.**

Checks: 6 pass, 1 warn, 6 fail, 3 missing

Acceptable fall: Rs 25,000 (the biggest fall accepted on stock trades).

* Every input stops at 15:15, or at the hour, and the order is filled at the next price. Hourly prices exist since January 2024 only.
* Option prices are estimates (Black-76 with a volatility fitted on real quotes); one lot a trade.
* Today's F&O stocks only: those that left the list are missing.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 412 test trades (at least 100 needed); 475 trades per tuned setting (950 trades, 2 settings; at least 20). |
| Nearby settings | fail | chosen Rs 1,52,491; 4 neighbours from -Rs 95,591 to Rs 1,76,626; 2 change sign; 2 lose more than half. |
| Chosen period against the later one | fail | 2025-01-01 to 2025-12-31 -Rs 88 a trade, 2026-01-01 to 2026-12-17 Rs 485 (the chosen period lost). |
| Many tries against luck | pass | chosen Rs 1,52,491 against the best of the same search on shuffled labels: 95th percentile -Rs 8,39,483 over 3 runs. |
| Seeds | fail | 3 seeds from -Rs 61,774 to Rs 1,52,491 (spread Rs 2,14,265), median Rs 1,43,222, against a result of Rs 1,52,491. |
| Concentration | fail | total Rs 1,52,491; without the best 5 trades: Rs 27,826, best month (2026-03): Rs 82,238, best year (2026): -Rs 47,441. |
| Bootstrap | fail | 10,000 resampled years of 485 trades: deepest fall -Rs 1,94,476 at the 5% end (median -Rs 98,640); the year's total -Rs 1,09,350 to Rs 2,71,528, below zero 25% of the time; acceptable fall Rs 25,000. |
| Look-ahead | pass | as built Rs 1,52,491, inputs one bar later Rs 1,38,678. |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | fail | 950 trades: Rs 1,52,491 with the model's slippage (Rs 2,67,421 of it), -Rs 1,14,930 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | pass | 0 of 950 trades were held overnight and none of them left at a stop. |
| Costs | warn | 950 trades: Rs 1,52,491 after Rs 2,18,799 of costs; Rs 43,092 at 1.5x costs, -Rs 66,308 at 2x. |
| Fill timing | pass | 950 trades: 0 fills after 15:27; 0 filled on the signal bar itself. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | pass | 225 trades with a maximum loss; 0 marked or closed beyond it (725 without a maximum loss, such as sold options, not checked). |

