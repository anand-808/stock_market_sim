# Strategy review: Stock algo, Naked selling

Reviewed 2026-12-22 16:48. **Fail: at least one check failed, so the result is blocked.**

Checks: 3 pass, 2 warn, 4 fail, 7 missing

Acceptable fall: Rs 25,000 (the biggest fall accepted on stock trades).

* Option prices are estimates (Black-76 with a volatility fitted on real quotes); one lot a trade.
* Today's F&O stocks only: those that left the list are missing.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 1372 test trades (at least 100 needed); 2548 trades per tuned setting (5097 trades, 2 settings; at least 20). |
| Nearby settings | fail | chosen Rs 8,26,912; 4 neighbours from Rs 3,20,949 to Rs 12,39,144; 3 lose more than half. |
| Chosen period against the later one | pass | 2019-01-01 to 2024-12-31 Rs 171 a trade, 2025-01-01 to 2026-12-14 Rs 139 (81% kept). |
| Many tries against luck | pass | chosen Rs 8,26,912 against the best of the same search on shuffled labels: 95th percentile -Rs 98,28,030 over 3 runs. |
| Seeds | warn | 3 seeds from Rs 1,21,694 to Rs 8,26,912 (spread Rs 7,05,218), median Rs 2,92,088, against a result of Rs 8,26,912. |
| Concentration | fail | total Rs 8,26,912; without the best 5 trades: Rs 5,31,083, best month (2021-02): Rs 4,87,978, best year (2021): -Rs 1,90,691. |
| Bootstrap | fail | 10,000 resampled years of 641 trades: deepest fall -Rs 5,57,635 at the 5% end (median -Rs 2,80,180); the year's total -Rs 3,65,538 to Rs 5,74,257, below zero 36% of the time; acceptable fall Rs 25,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | fail | 5097 trades: Rs 8,26,912 with the model's slippage (Rs 19,18,451 of it), -Rs 10,91,539 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | warn | 5097 trades: Rs 8,26,912 after Rs 15,69,642 of costs; Rs 42,091 at 1.5x costs, -Rs 7,42,730 at 2x. |
| Fill timing | missing | Not checked: needs entry and exit times. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

