# Strategy review: Stock algo, BTST v2

Reviewed 2026-12-22 16:48. **Fail: at least one check failed, so the result is blocked.**

Checks: 6 pass, 3 fail, 7 missing

Acceptable fall: Rs 25,000 (the biggest fall accepted on stock trades).

* Option prices are estimates (Black-76 with a volatility fitted on real quotes); one lot a trade.
* Today's F&O stocks only: those that left the list are missing.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 1003 test trades (at least 100 needed); 2146 trades per tuned setting (4291 trades, 2 settings; at least 20). |
| Nearby settings | fail | chosen Rs 57,35,422; 4 neighbours from Rs 26,71,223 to Rs 76,64,207; 1 lose more than half. |
| Chosen period against the later one | fail | 2019-01-07 to 2024-12-31 Rs 1,632 a trade, 2025-01-01 to 2026-12-17 Rs 369 (23% kept). |
| Many tries against luck | pass | chosen Rs 57,35,422 against the best of the same search on shuffled labels: 95th percentile -Rs 50,34,190 over 3 runs. |
| Seeds | pass | 3 seeds from Rs 51,80,076 to Rs 57,35,422 (spread Rs 5,55,346), median Rs 54,66,649, against a result of Rs 57,35,422. |
| Concentration | pass | total Rs 57,35,422; without the best 5 trades: Rs 54,21,360, best month (2024-02): Rs 54,11,164, best year (2021): Rs 40,58,400. |
| Bootstrap | fail | 10,000 resampled years of 540 trades: deepest fall -Rs 66,987 at the 5% end (median -Rs 39,909); the year's total Rs 5,09,324 to Rs 9,32,773, below zero 0% of the time; acceptable fall Rs 25,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | pass | 4291 trades: Rs 57,35,422 with the model's slippage (Rs 16,97,607 of it), Rs 40,37,814 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | pass | 4291 trades: Rs 57,35,422 after Rs 13,88,952 of costs; Rs 50,40,946 at 1.5x costs, Rs 43,46,470 at 2x. |
| Fill timing | missing | Not checked: needs entry and exit times. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

