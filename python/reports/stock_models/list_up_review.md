# Strategy review: up breakout list: the standard trade on its top 10 a day

Reviewed 2026-12-22 06:44. **Fail: at least one check failed, so the result is blocked.**

Checks: 3 pass, 8 fail, 5 missing

Acceptable fall: Rs 25,000 (stand-in from step 1 (the 10% pause of 2.5 lakh) until the owner sets it).

* The list is a forecast; this is what blindly trading its top names would have made.
* Each trade risks Rs 2,500 at its stop: in at the next open, stop 1 ATR, target 2 ATRs, out after 5 sessions, 0.1% costs both ways, gaps through the stop filled at the open.
* Priced on the stock itself, not on its option: no stock option quotes are recorded yet.
* The stock list is today's F&O list, which leans towards survivors.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 4802 test trades (at least 100 needed); 7262 trades per tuned setting (7262 trades, 1 settings; at least 20). |
| Nearby settings | pass | chosen -Rs 2,68,969; 2 neighbours from -Rs 3,34,124 to -Rs 1,50,949. |
| Chosen period against the later one | fail | 2024-01-01 to 2024-12-31 Rs 96 a trade, 2025-01-01 to 2026-12-31 -Rs 56 (it loses). |
| Many tries against luck | fail | chosen -Rs 2,68,969 against the best of the same search on shuffled labels: 95th percentile -Rs 2,02,274 over 10 runs. |
| Seeds | fail | 5 seeds from -Rs 3,35,549 to -Rs 1,28,205 (spread Rs 2,07,344), median -Rs 2,66,169, against a result of -Rs 2,68,969. |
| Concentration | fail | total -Rs 32,624; without the best 5 trades: -Rs 89,724, best month (2026-11): -Rs 2,43,735, best year (2024): -Rs 2,68,969. |
| Bootstrap | fail | 10,000 resampled years of 2467 trades: deepest fall -Rs 3,50,318 at the 5% end (median -Rs 1,79,559); the year's total -Rs 2,61,750 to Rs 2,43,139, below zero 52% of the time; acceptable fall Rs 25,000. |
| Look-ahead | fail | as built -Rs 2,68,969, inputs one bar later -Rs 1,71,628. |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | fail | 7262 trades: -Rs 32,624 with the model's slippage (Rs 3,91,321 of it), -Rs 4,23,944 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | fail | 7262 trades: -Rs 32,624 after Rs 7,82,641 of costs; -Rs 4,23,944 at 1.5x costs, -Rs 8,15,265 at 2x. |
| Fill timing | pass | 7262 trades: 0 fills after 15:27; 0 filled on the signal bar itself. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

