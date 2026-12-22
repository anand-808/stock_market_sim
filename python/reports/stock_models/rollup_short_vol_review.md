# Strategy review: index roll-up in the index risk model, as a filter on the short_vol book

Reviewed 2026-12-22 06:40. **Fail: at least one check failed, so the result is blocked.**

Checks: 4 pass, 1 warn, 1 fail, 10 missing

Acceptable fall: Rs 25,000 (stand-in from step 1 (the 10% pause of 2.5 lakh) until the owner sets it).

* Each 'trade' is a day the filter skipped; its result is what the skip saved beyond a random skip.
* A proxy on the index itself, with no option legs: the fill checks do not apply.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 427 test trades (at least 100 needed); 575 trades per tuned setting (575 trades, 1 settings; at least 20). |
| Nearby settings | pass | chosen Rs 4,06,279; 2 neighbours from Rs 3,28,393 to Rs 4,03,665. |
| Chosen period against the later one | warn | 2024-01-01 to 2024-12-31 Rs 1,274 a trade, 2025-01-01 to 2026-12-31 Rs 951 (75% kept). |
| Many tries against luck | pass | 6 tries. With the roll-up Rs 4,06,279 saved in 2025-26, the same model without it Rs 4,06,183, with the roll-up columns shuffled Rs 4,27,298. |
| Seeds | missing | Not checked: needs the result of each of 5-10 seeds (evidence.seeds). |
| Concentration | pass | total Rs 5,94,840; without the best 5 trades: Rs 4,98,194, best month (2025-03): Rs 4,94,883, best year (2026): Rs 3,24,905. |
| Bootstrap | fail | 10,000 resampled years of 202 trades: deepest fall -Rs 29,844 at the 5% end (median -Rs 17,381); the year's total Rs 1,16,290 to Rs 3,02,181, below zero 0% of the time; acceptable fall Rs 25,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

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

