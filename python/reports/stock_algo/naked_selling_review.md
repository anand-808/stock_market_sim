# Strategy review: Stock algo, Naked selling

Reviewed 2026-12-22 17:12. **Fail: at least one check failed, so the result is blocked.**

Checks: 6 pass, 7 fail, 3 missing

Acceptable fall: Rs 25,000 (the biggest fall accepted on stock trades).

* Every input stops at 15:15, or at the hour, and the order is filled at the next price. Hourly prices exist since January 2024 only.
* Option prices are estimates (Black-76 with a volatility fitted on real quotes); one lot a trade.
* Today's F&O stocks only: those that left the list are missing.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 1362 test trades (at least 100 needed); 1037 trades per tuned setting (2074 trades, 2 settings; at least 20). |
| Nearby settings | pass | chosen -Rs 71,982; 4 neighbours from -Rs 5,21,669 to -Rs 2,15,871. |
| Chosen period against the later one | fail | 2024-01-04 to 2024-12-31 -Rs 242 a trade, 2025-01-01 to 2026-12-14 Rs 74 (the chosen period lost). |
| Many tries against luck | pass | chosen -Rs 71,982 against the best of the same search on shuffled labels: 95th percentile -Rs 30,40,012 over 3 runs. |
| Seeds | fail | 3 seeds from -Rs 3,75,426 to -Rs 71,982 (spread Rs 3,03,444), median -Rs 89,033, against a result of -Rs 71,982. |
| Concentration | fail | total -Rs 71,982; without the best 5 trades: -Rs 2,39,091, best month (2024-08): -Rs 2,96,696, best year (2025): -Rs 5,25,825. |
| Bootstrap | fail | 10,000 resampled years of 705 trades: deepest fall -Rs 5,83,833 at the 5% end (median -Rs 2,91,377); the year's total -Rs 4,49,248 to Rs 3,82,434, below zero 54% of the time; acceptable fall Rs 25,000. |
| Look-ahead | fail | as built -Rs 71,982, inputs one bar later Rs 2,77,648. |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | fail | 2074 trades: -Rs 71,982 with the model's slippage (Rs 6,42,231 of it), -Rs 7,14,213 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | pass | 636 overnight stops checked; 73 opened through the stop, and every one was booked at or beyond the open. |
| Costs | fail | 2074 trades: -Rs 71,982 after Rs 5,25,461 of costs; -Rs 3,34,713 at 1.5x costs, -Rs 5,97,444 at 2x. |
| Fill timing | pass | 2074 trades: 0 fills after 15:27; 0 filled on the signal bar itself. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | pass | 2074 trades, all with a sold option and no maximum loss: nothing to mark against. |

