# Strategy review: chart model filter on the trend book: the skipped trades

Reviewed 2026-12-20 23:02. **Fail: at least one check failed, so the result is blocked.**

Checks: 3 pass, 5 fail, 8 missing

Acceptable fall: Rs 25,000 (stand-in from step 1 (the 10% pause of 2.5 lakh) until Anand sets it).

* Each 'trade' is a day the filter skipped; its result is what skipping it saved beyond a random skip (minus the trade's result, plus that index's average trade that year), so the total is the money the model added beyond simply trading less.
* The book is traded every day and held up to 5 sessions, so trades overlap; the bootstrap treats them as independent and is optimistic.
* A proxy on the index itself (no option legs): the fill checks do not apply to skipped trades.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 645 test trades (at least 100 needed); 943 trades per tuned setting (943 trades, 1 settings; at least 20). |
| Nearby settings | pass | chosen -Rs 1,47,437; 1 neighbours from -Rs 1,40,128 to -Rs 1,40,128. |
| Chosen period against the later one | fail | 2024-01-01 to 2024-12-31 Rs 496 a trade, 2025-01-01 to 2026-12-31 -Rs 229 (it loses). |
| Many tries against luck | fail | chosen -Rs 1,47,437 against the best of the same search on shuffled labels: 95th percentile Rs 20,387 over 20 runs. |
| Seeds | fail | 5 seeds from -Rs 1,67,874 to -Rs 41,668 (spread Rs 1,26,205), median -Rs 1,04,263, against a result of -Rs 1,47,437 (each seed's own model; the chosen model averages all of them). |
| Concentration | fail | total Rs 340; without the best 5 trades: -Rs 65,284, best month (2025-12): -Rs 68,594, best year (2024): -Rs 1,47,437. |
| Bootstrap | fail | 10,000 resampled years of 320 trades: deepest fall -Rs 1,46,576 at the 5% end (median -Rs 72,476); the year's total -Rs 1,10,533 to Rs 1,11,795, below zero 49% of the time; acceptable fall Rs 25,000. |
| Look-ahead | pass | as built -Rs 41,668, inputs one bar later -Rs 1,85,136. |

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

