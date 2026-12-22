# Strategy review: index roll-up in the index risk model, as a filter on the trend book

Reviewed 2026-12-22 06:40. **Fail: at least one check failed, so the result is blocked.**

Checks: 2 pass, 4 fail, 10 missing

Acceptable fall: Rs 25,000 (stand-in from step 1 (the 10% pause of 2.5 lakh) until the owner sets it).

* Each 'trade' is a day the filter skipped; its result is what the skip saved beyond a random skip.
* A proxy on the index itself, with no option legs: the fill checks do not apply.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 689 test trades (at least 100 needed); 983 trades per tuned setting (983 trades, 1 settings; at least 20). |
| Nearby settings | pass | chosen -Rs 85,372; 1 neighbours from -Rs 48,566 to -Rs 48,566. |
| Chosen period against the later one | fail | 2024-01-01 to 2024-12-31 Rs 421 a trade, 2025-01-01 to 2026-12-31 -Rs 124 (it loses). |
| Many tries against luck | fail | 6 tries. With the roll-up -Rs 85,372 saved in 2025-26, the same model without it -Rs 66,964, with the roll-up columns shuffled -Rs 38,010. |
| Seeds | missing | Not checked: needs the result of each of 5-10 seeds (evidence.seeds). |
| Concentration | fail | total Rs 38,408; without the best 5 trades: -Rs 26,569, best month (2025-12): -Rs 34,199, best year (2024): -Rs 85,372. |
| Bootstrap | fail | 10,000 resampled years of 334 trades: deepest fall -Rs 1,41,673 at the 5% end (median -Rs 69,694); the year's total -Rs 1,00,166 to Rs 1,24,587, below zero 43% of the time; acceptable fall Rs 25,000. |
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

