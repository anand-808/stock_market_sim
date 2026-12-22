# Strategy review: Stock algo, Multi-day

Reviewed 2026-12-22 16:48. **Fail: at least one check failed, so the result is blocked.**

Checks: 7 pass, 2 fail, 7 missing

Acceptable fall: Rs 25,000 (the biggest fall accepted on stock trades).

* Option prices are estimates (Black-76 with a volatility fitted on real quotes); one lot a trade.
* Today's F&O stocks only: those that left the list are missing.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 1426 test trades (at least 100 needed); 2852 trades per tuned setting (5704 trades, 2 settings; at least 20). |
| Nearby settings | fail | chosen Rs 74,74,414; 4 neighbours from Rs 27,31,477 to Rs 1,07,25,751; 1 lose more than half. |
| Chosen period against the later one | pass | 2019-01-01 to 2024-12-31 Rs 1,299 a trade, 2025-01-01 to 2026-12-14 Rs 1,345 (104% kept). |
| Many tries against luck | pass | chosen Rs 74,74,414 against the best of the same search on shuffled labels: 95th percentile -Rs 68,76,067 over 3 runs. |
| Seeds | pass | 3 seeds from Rs 74,74,414 to Rs 82,16,085 (spread Rs 7,41,671), median Rs 77,30,016, against a result of Rs 74,74,414. |
| Concentration | pass | total Rs 74,74,414; without the best 5 trades: Rs 67,28,442, best month (2020-04): Rs 69,33,189, best year (2021): Rs 57,04,562. |
| Bootstrap | fail | 10,000 resampled years of 717 trades: deepest fall -Rs 3,71,624 at the 5% end (median -Rs 2,08,291); the year's total Rs 3,01,261 to Rs 15,93,236, below zero 1% of the time; acceptable fall Rs 25,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | pass | 5704 trades: Rs 74,74,414 with the model's slippage (Rs 23,09,799 of it), Rs 51,64,615 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | pass | 5704 trades: Rs 74,74,414 after Rs 18,89,835 of costs; Rs 65,29,496 at 1.5x costs, Rs 55,84,578 at 2x. |
| Fill timing | missing | Not checked: needs entry and exit times. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

