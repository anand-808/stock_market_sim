# Strategy review: chart model filter on the trend book: the skipped trades

Reviewed 2026-12-16 19:06. **Fail: at least one check failed, so the result is blocked.**

Checks: 3 pass, 5 fail, 8 missing

Acceptable fall: Rs 25,000 (stand-in from step 1 (the 10% pause of 2.5 lakh) until Anand sets it).

* Each 'trade' is a day the filter skipped; its result is what skipping it saved beyond a random skip (minus the trade's result, plus that index's average trade that year), so the total is the money the model added beyond simply trading less.
* The book is traded every day and held up to 5 sessions, so trades overlap; the bootstrap treats them as independent and is optimistic.
* A proxy on the index itself (no option legs): the fill checks do not apply to skipped trades.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 487 test trades (at least 100 needed); 735 trades per tuned setting (735 trades, 1 settings; at least 20). |
| Nearby settings | pass | chosen -Rs 87,340; 2 neighbours from -Rs 92,473 to -Rs 89,601. |
| Chosen period against the later one | fail | 2024-01-01 to 2024-12-31 Rs 396 a trade, 2025-01-01 to 2026-12-31 -Rs 179 (it loses). |
| Many tries against luck | fail | chosen -Rs 87,340 against the best of the same search on shuffled labels: 95th percentile Rs 4,540 over 20 runs. |
| Seeds | fail | 5 seeds from -Rs 1,63,504 to -Rs 56,300 (spread Rs 1,07,203), median -Rs 79,916, against a result of -Rs 87,340 (each seed's own model; the chosen model averages all of them). |
| Concentration | fail | total Rs 10,975; without the best 5 trades: -Rs 61,133, best month (2026-02): -Rs 51,481, best year (2024): -Rs 87,340. |
| Bootstrap | fail | 10,000 resampled years of 261 trades: deepest fall -Rs 1,34,677 at the 5% end (median -Rs 66,250); the year's total -Rs 98,870 to Rs 1,06,895, below zero 48% of the time; acceptable fall Rs 25,000. |
| Look-ahead | pass | as built -Rs 74,769, inputs one bar later -Rs 1,43,617. |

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

