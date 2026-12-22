# Strategy review: down breakout list: the standard trade on its top 10 a day

Reviewed 2026-12-22 06:44. **Fail: at least one check failed, so the result is blocked.**

Checks: 6 pass, 3 warn, 2 fail, 5 missing

Acceptable fall: Rs 25,000 (stand-in from step 1 (the 10% pause of 2.5 lakh) until the owner sets it).

* The list is a forecast; this is what blindly trading its top names would have made.
* Each trade risks Rs 2,500 at its stop: in at the next open, stop 1 ATR, target 2 ATRs, out after 5 sessions, 0.1% costs both ways, gaps through the stop filled at the open.
* Priced on the stock itself, not on its option: no stock option quotes are recorded yet.
* The stock list is today's F&O list, which leans towards survivors.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 4802 test trades (at least 100 needed); 7262 trades per tuned setting (7262 trades, 1 settings; at least 20). |
| Nearby settings | pass | chosen Rs 7,53,192; 2 neighbours from Rs 7,39,168 to Rs 8,52,897. |
| Chosen period against the later one | fail | 2024-01-01 to 2024-12-31 -Rs 38 a trade, 2025-01-01 to 2026-12-31 Rs 157 (the chosen period lost). |
| Many tries against luck | pass | chosen Rs 7,53,192 against the best of the same search on shuffled labels: 95th percentile Rs 4,78,709 over 10 runs. |
| Seeds | pass | 5 seeds from Rs 6,61,432 to Rs 9,84,501 (spread Rs 3,23,069), median Rs 8,33,975, against a result of Rs 7,53,192. |
| Concentration | warn | total Rs 6,59,193; without the best 5 trades: Rs 6,04,814, best month (2025-02): Rs 3,55,579, best year (2025): Rs 1,28,791. |
| Bootstrap | fail | 10,000 resampled years of 2467 trades: deepest fall -Rs 2,13,589 at the 5% end (median -Rs 1,12,861); the year's total -Rs 34,264 to Rs 4,82,509, below zero 8% of the time; acceptable fall Rs 25,000. |
| Look-ahead | pass | as built Rs 7,53,192, inputs one bar later Rs 6,82,658. |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | warn | 7262 trades: Rs 6,59,193 with the model's slippage (Rs 3,72,972 of it), Rs 2,86,221 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | warn | 7262 trades: Rs 6,59,193 after Rs 7,45,945 of costs; Rs 2,86,221 at 1.5x costs, -Rs 86,752 at 2x. |
| Fill timing | pass | 7262 trades: 0 fills after 15:27; 0 filled on the signal bar itself. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

