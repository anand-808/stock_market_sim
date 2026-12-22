# Strategy review: Stock algo, Naked buying

Reviewed 2026-12-22 17:12. **Fail: at least one check failed, so the result is blocked.**

Checks: 9 pass, 1 warn, 3 fail, 3 missing

Acceptable fall: Rs 25,000 (the biggest fall accepted on stock trades).

* Every input stops at 15:15, or at the hour, and the order is filled at the next price. Hourly prices exist since January 2024 only.
* Option prices are estimates (Black-76 with a volatility fitted on real quotes); one lot a trade.
* Today's F&O stocks only: those that left the list are missing.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 1374 test trades (at least 100 needed); 1035 trades per tuned setting (2070 trades, 2 settings; at least 20). |
| Nearby settings | fail | chosen Rs 23,65,306; 4 neighbours from Rs 9,08,711 to Rs 36,68,178; 1 lose more than half. |
| Chosen period against the later one | fail | 2024-01-04 to 2024-12-31 Rs 1,731 a trade, 2025-01-01 to 2026-12-14 Rs 845 (49% kept). |
| Many tries against luck | pass | chosen Rs 23,65,306 against the best of the same search on shuffled labels: 95th percentile Rs 3,81,873 over 3 runs. |
| Seeds | pass | 3 seeds from Rs 23,65,306 to Rs 30,26,659 (spread Rs 6,61,353), median Rs 24,63,700, against a result of Rs 23,65,306. |
| Concentration | warn | total Rs 23,65,306; without the best 5 trades: Rs 20,09,866, best month (2025-04): Rs 19,70,922, best year (2024): Rs 11,60,410. |
| Bootstrap | fail | 10,000 resampled years of 703 trades: deepest fall -Rs 4,19,739 at the 5% end (median -Rs 2,32,684); the year's total Rs 1,59,635 to Rs 14,42,294, below zero 2% of the time; acceptable fall Rs 25,000. |
| Look-ahead | pass | as built Rs 23,65,306, inputs one bar later Rs 22,47,519. |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | pass | 2070 trades: Rs 23,65,306 with the model's slippage (Rs 7,54,894 of it), Rs 16,10,412 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | pass | 857 overnight stops checked; 68 opened through the stop, and every one was booked at or beyond the open. |
| Costs | pass | 2070 trades: Rs 23,65,306 after Rs 6,17,640 of costs; Rs 20,56,486 at 1.5x costs, Rs 17,47,665 at 2x. |
| Fill timing | pass | 2070 trades: 0 fills after 15:27; 0 filled on the signal bar itself. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | pass | 2070 trades with a maximum loss; 0 marked or closed beyond it. |

