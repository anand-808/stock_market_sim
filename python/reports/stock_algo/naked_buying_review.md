# Strategy review: Stock algo, Naked buying

Reviewed 2026-12-22 16:48. **Fail: at least one check failed, so the result is blocked.**

Checks: 7 pass, 1 warn, 1 fail, 7 missing

Acceptable fall: Rs 25,000 (the biggest fall accepted on stock trades).

* Option prices are estimates (Black-76 with a volatility fitted on real quotes); one lot a trade.
* Today's F&O stocks only: those that left the list are missing.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 1403 test trades (at least 100 needed); 2696 trades per tuned setting (5391 trades, 2 settings; at least 20). |
| Nearby settings | pass | chosen Rs 72,50,763; 4 neighbours from Rs 38,23,000 to Rs 98,66,190. |
| Chosen period against the later one | warn | 2019-01-01 to 2024-12-31 Rs 1,495 a trade, 2025-01-01 to 2026-12-14 Rs 919 (61% kept). |
| Many tries against luck | pass | chosen Rs 72,50,763 against the best of the same search on shuffled labels: 95th percentile -Rs 9,61,221 over 3 runs. |
| Seeds | pass | 3 seeds from Rs 70,96,623 to Rs 85,40,590 (spread Rs 14,43,967), median Rs 72,50,763, against a result of Rs 72,50,763. |
| Concentration | pass | total Rs 72,50,763; without the best 5 trades: Rs 65,04,791, best month (2020-04): Rs 67,30,445, best year (2023): Rs 56,49,510. |
| Bootstrap | fail | 10,000 resampled years of 678 trades: deepest fall -Rs 4,59,091 at the 5% end (median -Rs 2,54,132); the year's total Rs 1,95,437 to Rs 16,35,133, below zero 2% of the time; acceptable fall Rs 25,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | pass | 5391 trades: Rs 72,50,763 with the model's slippage (Rs 24,31,227 of it), Rs 48,19,536 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | pass | 5391 trades: Rs 72,50,763 after Rs 19,89,186 of costs; Rs 62,56,170 at 1.5x costs, Rs 52,61,577 at 2x. |
| Fill timing | missing | Not checked: needs entry and exit times. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

