# Strategy review: Stock algo, Intraday

Reviewed 2026-12-22 16:48. **Fail: at least one check failed, so the result is blocked.**

Checks: 2 pass, 1 warn, 6 fail, 7 missing

Acceptable fall: Rs 25,000 (the biggest fall accepted on stock trades).

* Option prices are estimates (Black-76 with a volatility fitted on real quotes); one lot a trade.
* Today's F&O stocks only: those that left the list are missing.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 412 test trades (at least 100 needed); 476 trades per tuned setting (951 trades, 2 settings; at least 20). |
| Nearby settings | fail | chosen Rs 1,88,258; 4 neighbours from -Rs 54,770 to Rs 1,96,666; 1 change sign; 2 lose more than half. |
| Chosen period against the later one | fail | 2025-01-01 to 2025-12-31 -Rs 38 a trade, 2026-01-01 to 2026-12-17 Rs 507 (the chosen period lost). |
| Many tries against luck | pass | chosen Rs 1,88,258 against the best of the same search on shuffled labels: 95th percentile -Rs 7,21,223 over 3 runs. |
| Seeds | fail | 3 seeds from -Rs 20,479 to Rs 1,88,258 (spread Rs 2,08,737), median Rs 1,83,299, against a result of Rs 1,88,258. |
| Concentration | fail | total Rs 1,88,258; without the best 5 trades: Rs 64,242, best month (2026-03): Rs 96,793, best year (2026): -Rs 20,468. |
| Bootstrap | fail | 10,000 resampled years of 486 trades: deepest fall -Rs 1,87,026 at the 5% end (median -Rs 95,133); the year's total -Rs 93,181 to Rs 2,96,171, below zero 21% of the time; acceptable fall Rs 25,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | fail | 951 trades: Rs 1,88,258 with the model's slippage (Rs 2,67,711 of it), -Rs 79,453 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | warn | 951 trades: Rs 1,88,258 after Rs 2,19,036 of costs; Rs 78,740 at 1.5x costs, -Rs 30,778 at 2x. |
| Fill timing | missing | Not checked: needs entry and exit times. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

