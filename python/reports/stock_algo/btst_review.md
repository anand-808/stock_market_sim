# Strategy review: Stock algo, BTST

Reviewed 2026-12-22 16:48. **Fail: at least one check failed, so the result is blocked.**

Checks: 8 pass, 1 fail, 7 missing

Acceptable fall: Rs 25,000 (the biggest fall accepted on stock trades).

* Option prices are estimates (Black-76 with a volatility fitted on real quotes); one lot a trade.
* Today's F&O stocks only: those that left the list are missing.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 352 test trades (at least 100 needed); 884 trades per tuned setting (1767 trades, 2 settings; at least 20). |
| Nearby settings | pass | chosen Rs 28,63,313; 4 neighbours from Rs 19,46,978 to Rs 35,35,587. |
| Chosen period against the later one | pass | 2019-01-02 to 2024-12-31 Rs 1,533 a trade, 2025-01-01 to 2026-12-17 Rs 1,971 (129% kept). |
| Many tries against luck | pass | chosen Rs 28,63,313 against the best of the same search on shuffled labels: 95th percentile -Rs 54,28,962 over 3 runs. |
| Seeds | pass | 3 seeds from Rs 25,74,826 to Rs 36,37,741 (spread Rs 10,62,915), median Rs 28,63,313, against a result of Rs 28,63,313. |
| Concentration | pass | total Rs 28,63,313; without the best 5 trades: Rs 24,64,440, best month (2026-03): Rs 26,53,859, best year (2021): Rs 21,55,921. |
| Bootstrap | fail | 10,000 resampled years of 222 trades: deepest fall -Rs 1,54,376 at the 5% end (median -Rs 83,556); the year's total Rs 93,583 to Rs 6,41,364, below zero 1% of the time; acceptable fall Rs 25,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | pass | 1767 trades: Rs 28,63,313 with the model's slippage (Rs 7,40,814 of it), Rs 21,22,499 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | pass | 1767 trades: Rs 28,63,313 after Rs 6,06,121 of costs; Rs 25,60,253 at 1.5x costs, Rs 22,57,192 at 2x. |
| Fill timing | missing | Not checked: needs entry and exit times. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

