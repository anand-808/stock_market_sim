# Strategy review: chart model filter on the short_vol book: the skipped trades

Reviewed 2026-12-20 23:02. **Fail: at least one check failed, so the result is blocked.**

Checks: 5 pass, 1 warn, 2 fail, 8 missing

Acceptable fall: Rs 25,000 (stand-in from step 1 (the 10% pause of 2.5 lakh) until Anand sets it).

* Each 'trade' is a day the filter skipped; its result is what skipping it saved beyond a random skip (minus the trade's result, plus that index's average trade that year), so the total is the money the model added beyond simply trading less.
* The book is traded every day and held up to 5 sessions, so trades overlap; the bootstrap treats them as independent and is optimistic.
* A proxy on the index itself (no option legs): the fill checks do not apply to skipped trades.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 355 test trades (at least 100 needed); 505 trades per tuned setting (505 trades, 1 settings; at least 20). |
| Nearby settings | pass | chosen Rs 3,59,697; 2 neighbours from Rs 3,10,291 to Rs 3,97,629. |
| Chosen period against the later one | warn | 2024-01-01 to 2024-12-31 Rs 1,606 a trade, 2025-01-01 to 2026-12-31 Rs 1,013 (63% kept). |
| Many tries against luck | pass | chosen Rs 3,59,697 against the best of the same search on shuffled labels: 95th percentile Rs 1,66,774 over 20 runs. |
| Seeds | pass | 5 seeds from Rs 3,28,864 to Rs 4,31,683 (spread Rs 1,02,819), median Rs 3,67,611, against a result of Rs 3,59,697 (each seed's own model; the chosen model averages all of them). |
| Concentration | pass | total Rs 6,00,593; without the best 5 trades: Rs 5,07,333, best month (2026-03): Rs 5,10,523, best year (2024): Rs 3,59,697. |
| Bootstrap | fail | 10,000 resampled years of 178 trades: deepest fall -Rs 25,497 at the 5% end (median -Rs 14,793); the year's total Rs 1,25,435 to Rs 3,02,427, below zero 0% of the time; acceptable fall Rs 25,000. |
| Look-ahead | fail | as built Rs 3,74,844, inputs one bar later Rs 3,96,957. |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | missing | Not checked: needs each trade's legs with entry and exit prices, or its slippage in rupees. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | missing | Not checked: needs each trade's costs. |
| Fill timing | missing | Not checked: needs entry and exit times. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

