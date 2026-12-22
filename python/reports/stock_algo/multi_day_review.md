# Strategy review: Stock algo, Multi-day

Reviewed 2026-12-22 17:12. **Fail: at least one check failed, so the result is blocked.**

Checks: 9 pass, 1 warn, 3 fail, 3 missing

Acceptable fall: Rs 25,000 (the biggest fall accepted on stock trades).

* Every input stops at 15:15, or at the hour, and the order is filled at the next price. Hourly prices exist since January 2024 only.
* Option prices are estimates (Black-76 with a volatility fitted on real quotes); one lot a trade.
* Today's F&O stocks only: those that left the list are missing.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 1415 test trades (at least 100 needed); 1066 trades per tuned setting (2131 trades, 2 settings; at least 20). |
| Nearby settings | fail | chosen Rs 20,75,311; 4 neighbours from Rs 3,95,102 to Rs 38,41,345; 1 lose more than half. |
| Chosen period against the later one | pass | 2024-01-04 to 2024-12-31 Rs 506 a trade, 2025-01-01 to 2026-12-14 Rs 1,210 (239% kept). |
| Many tries against luck | pass | chosen Rs 20,75,311 against the best of the same search on shuffled labels: 95th percentile -Rs 16,98,558 over 3 runs. |
| Seeds | pass | 3 seeds from Rs 20,75,311 to Rs 31,10,984 (spread Rs 10,35,673), median Rs 26,00,343, against a result of Rs 20,75,311. |
| Concentration | warn | total Rs 20,75,311; without the best 5 trades: Rs 17,64,083, best month (2025-04): Rs 18,04,960, best year (2025): Rs 9,23,597. |
| Bootstrap | fail | 10,000 resampled years of 724 trades: deepest fall -Rs 3,37,647 at the 5% end (median -Rs 1,87,697); the year's total Rs 1,74,747 to Rs 12,48,934, below zero 1% of the time; acceptable fall Rs 25,000. |
| Look-ahead | fail | as built Rs 20,75,311, inputs one bar later Rs 22,48,637. |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | pass | 2131 trades: Rs 20,75,311 with the model's slippage (Rs 6,95,891 of it), Rs 13,79,420 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | pass | 764 overnight stops checked; 72 opened through the stop, and every one was booked at or beyond the open. |
| Costs | pass | 2131 trades: Rs 20,75,311 after Rs 5,69,366 of costs; Rs 17,90,629 at 1.5x costs, Rs 15,05,946 at 2x. |
| Fill timing | pass | 2131 trades: 0 fills after 15:27; 0 filled on the signal bar itself. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | pass | 1272 trades with a maximum loss; 0 marked or closed beyond it (859 without a maximum loss, such as sold options, not checked). |

