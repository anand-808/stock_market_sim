# Strategy review: Stock algo, Profile 6

Reviewed 2026-12-22 16:48. **Fail: at least one check failed, so the result is blocked.**

Checks: 6 pass, 3 fail, 7 missing

Acceptable fall: Rs 25,000 (the biggest fall accepted on stock trades).

* Option prices are estimates (Black-76 with a volatility fitted on real quotes); one lot a trade.
* Today's F&O stocks only: those that left the list are missing.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 1392 test trades (at least 100 needed); 2639 trades per tuned setting (5278 trades, 2 settings; at least 20). |
| Nearby settings | fail | chosen Rs 60,72,986; 4 neighbours from Rs 22,65,724 to Rs 80,84,534; 1 lose more than half. |
| Chosen period against the later one | fail | 2019-01-01 to 2024-12-31 Rs 1,532 a trade, 2025-01-01 to 2026-12-17 Rs 87 (6% kept). |
| Many tries against luck | pass | chosen Rs 60,72,986 against the best of the same search on shuffled labels: 95th percentile -Rs 55,75,785 over 3 runs. |
| Seeds | pass | 3 seeds from Rs 56,61,180 to Rs 70,14,193 (spread Rs 13,53,013), median Rs 60,72,986, against a result of Rs 60,72,986. |
| Concentration | pass | total Rs 60,72,986; without the best 5 trades: Rs 55,75,198, best month (2020-04): Rs 56,52,752, best year (2021): Rs 41,50,161. |
| Bootstrap | fail | 10,000 resampled years of 663 trades: deepest fall -Rs 2,16,303 at the 5% end (median -Rs 1,23,881); the year's total Rs 3,30,226 to Rs 11,92,859, below zero 0% of the time; acceptable fall Rs 25,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | pass | 5278 trades: Rs 60,72,986 with the model's slippage (Rs 21,09,327 of it), Rs 39,63,659 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | pass | 5278 trades: Rs 60,72,986 after Rs 17,25,813 of costs; Rs 52,10,079 at 1.5x costs, Rs 43,47,173 at 2x. |
| Fill timing | missing | Not checked: needs entry and exit times. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

