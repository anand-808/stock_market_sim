# Strategy review: Stock algo, BTST

Reviewed 2026-12-22 17:12. **Fail: at least one check failed, so the result is blocked.**

Checks: 8 pass, 2 warn, 3 fail, 3 missing

Acceptable fall: Rs 25,000 (the biggest fall accepted on stock trades).

* Every input stops at 15:15, or at the hour, and the order is filled at the next price. Hourly prices exist since January 2024 only.
* Option prices are estimates (Black-76 with a volatility fitted on real quotes); one lot a trade.
* Today's F&O stocks only: those that left the list are missing.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 611 test trades (at least 100 needed); 488 trades per tuned setting (977 trades, 2 settings; at least 20). |
| Nearby settings | fail | chosen Rs 9,15,467; 4 neighbours from Rs 4,54,462 to Rs 13,69,600; 1 lose more than half. |
| Chosen period against the later one | warn | 2024-01-04 to 2024-12-31 Rs 1,303 a trade, 2025-01-01 to 2026-12-17 Rs 718 (55% kept). |
| Many tries against luck | pass | chosen Rs 9,15,467 against the best of the same search on shuffled labels: 95th percentile -Rs 14,24,511 over 3 runs. |
| Seeds | pass | 3 seeds from Rs 8,73,672 to Rs 11,23,864 (spread Rs 2,50,192), median Rs 9,15,467, against a result of Rs 9,15,467. |
| Concentration | warn | total Rs 9,15,467; without the best 5 trades: Rs 6,16,842, best month (2024-06): Rs 7,23,712, best year (2024): Rs 4,38,446. |
| Bootstrap | fail | 10,000 resampled years of 331 trades: deepest fall -Rs 1,97,922 at the 5% end (median -Rs 1,04,227); the year's total Rs 21,476 to Rs 6,13,510, below zero 4% of the time; acceptable fall Rs 25,000. |
| Look-ahead | fail | as built Rs 9,15,467, inputs one bar later Rs 11,98,257. |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | pass | 977 trades: Rs 9,15,467 with the model's slippage (Rs 3,72,001 of it), Rs 5,43,466 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | pass | 341 overnight stops checked; 35 opened through the stop, and every one was booked at or beyond the open. |
| Costs | pass | 977 trades: Rs 9,15,467 after Rs 3,04,364 of costs; Rs 7,63,285 at 1.5x costs, Rs 6,11,102 at 2x. |
| Fill timing | pass | 977 trades: 0 fills after 15:27; 0 filled on the signal bar itself. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | pass | 533 trades with a maximum loss; 0 marked or closed beyond it (444 without a maximum loss, such as sold options, not checked). |

