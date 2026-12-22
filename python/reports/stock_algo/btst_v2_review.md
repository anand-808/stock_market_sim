# Strategy review: Stock algo, BTST v2

Reviewed 2026-12-22 17:12. **Fail: at least one check failed, so the result is blocked.**

Checks: 7 pass, 2 warn, 4 fail, 3 missing

Acceptable fall: Rs 25,000 (the biggest fall accepted on stock trades).

* Every input stops at 15:15, or at the hour, and the order is filled at the next price. Hourly prices exist since January 2024 only.
* Option prices are estimates (Black-76 with a volatility fitted on real quotes); one lot a trade.
* Today's F&O stocks only: those that left the list are missing.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 1181 test trades (at least 100 needed); 930 trades per tuned setting (1859 trades, 2 settings; at least 20). |
| Nearby settings | fail | chosen Rs 11,34,420; 4 neighbours from Rs 4,47,779 to Rs 19,35,185; 1 lose more than half. |
| Chosen period against the later one | fail | 2024-01-04 to 2024-12-31 Rs 914 a trade, 2025-01-01 to 2026-12-17 Rs 436 (48% kept). |
| Many tries against luck | pass | chosen Rs 11,34,420 against the best of the same search on shuffled labels: 95th percentile -Rs 14,29,074 over 3 runs. |
| Seeds | pass | 3 seeds from Rs 10,52,546 to Rs 11,34,420 (spread Rs 81,874), median Rs 11,00,627, against a result of Rs 11,34,420. |
| Concentration | warn | total Rs 11,34,420; without the best 5 trades: Rs 8,63,416, best month (2024-02): Rs 9,20,410, best year (2024): Rs 5,14,995. |
| Bootstrap | fail | 10,000 resampled years of 630 trades: deepest fall -Rs 94,693 at the 5% end (median -Rs 53,498); the year's total Rs 1,75,597 to Rs 6,08,223, below zero 0% of the time; acceptable fall Rs 25,000. |
| Look-ahead | fail | as built Rs 11,34,420, inputs one bar later Rs 14,21,100. |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | warn | 1859 trades: Rs 11,34,420 with the model's slippage (Rs 6,99,331 of it), Rs 4,35,090 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | pass | 1859 of 1859 trades were held overnight and none of them left at a stop. |
| Costs | pass | 1859 trades: Rs 11,34,420 after Rs 5,72,180 of costs; Rs 8,48,330 at 1.5x costs, Rs 5,62,241 at 2x. |
| Fill timing | pass | 1859 trades: 0 fills after 15:27; 0 filled on the signal bar itself. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | pass | 1238 trades with a maximum loss; 0 marked or closed beyond it (621 without a maximum loss, such as sold options, not checked). |

