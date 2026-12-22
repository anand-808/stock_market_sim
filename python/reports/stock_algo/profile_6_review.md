# Strategy review: Stock algo, Profile 6

Reviewed 2026-12-22 17:12. **Fail: at least one check failed, so the result is blocked.**

Checks: 6 pass, 3 warn, 4 fail, 3 missing

Acceptable fall: Rs 25,000 (the biggest fall accepted on stock trades).

* Every input stops at 15:15, or at the hour, and the order is filled at the next price. Hourly prices exist since January 2024 only.
* Option prices are estimates (Black-76 with a volatility fitted on real quotes); one lot a trade.
* Today's F&O stocks only: those that left the list are missing.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 1412 test trades (at least 100 needed); 1058 trades per tuned setting (2117 trades, 2 settings; at least 20). |
| Nearby settings | fail | chosen Rs 8,80,267; 4 neighbours from Rs 3,22,113 to Rs 14,30,491; 1 lose more than half. |
| Chosen period against the later one | fail | 2024-01-04 to 2024-12-31 Rs 628 a trade, 2025-01-01 to 2026-12-17 Rs 310 (49% kept). |
| Many tries against luck | pass | chosen Rs 8,80,267 against the best of the same search on shuffled labels: 95th percentile -Rs 12,30,566 over 3 runs. |
| Seeds | warn | 3 seeds from Rs 8,80,267 to Rs 15,25,091 (spread Rs 6,44,824), median Rs 11,96,126, against a result of Rs 8,80,267. |
| Concentration | warn | total Rs 8,80,267; without the best 5 trades: Rs 5,26,407, best month (2024-11): Rs 7,04,232, best year (2024): Rs 4,37,446. |
| Bootstrap | fail | 10,000 resampled years of 717 trades: deepest fall -Rs 2,84,198 at the 5% end (median -Rs 1,47,630); the year's total -Rs 62,212 to Rs 6,61,060, below zero 9% of the time; acceptable fall Rs 25,000. |
| Look-ahead | fail | as built Rs 8,80,267, inputs one bar later Rs 11,07,951. |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | warn | 2117 trades: Rs 8,80,267 with the model's slippage (Rs 7,13,670 of it), Rs 1,66,598 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | pass | 265 overnight stops checked; 23 opened through the stop, and every one was booked at or beyond the open. |
| Costs | pass | 2117 trades: Rs 8,80,267 after Rs 5,83,912 of costs; Rs 5,88,312 at 1.5x costs, Rs 2,96,356 at 2x. |
| Fill timing | pass | 2117 trades: 0 fills after 15:27; 0 filled on the signal bar itself. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | pass | 1078 trades with a maximum loss; 0 marked or closed beyond it (1039 without a maximum loss, such as sold options, not checked). |

