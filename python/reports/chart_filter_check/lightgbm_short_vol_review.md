# Strategy review: LightGBM index-alone filter on the short_vol book: the skipped trades

Reviewed 2026-12-21 15:33. **Fail: at least one check failed, so the result is blocked.**

Checks: 6 pass, 1 warn, 1 fail, 8 missing

Acceptable fall: Rs 15,000 (Anand's daily loss limit, Rs 15,000 (21 Dec 2026; Rs 10,000 once live orders start)).

* Each 'trade' is a day the filter skipped; its result is what skipping it saved beyond a random skip, so the total is the money the model added beyond simply trading less.
* Repo data only (Nifty, Bank Nifty, India VIX); no index volume.
* A proxy on the index itself (no option legs): the fill checks do not apply to skipped trades.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 400 test trades (at least 100 needed); 550 trades per tuned setting (550 trades, 1 settings; at least 20). |
| Nearby settings | pass | chosen Rs 3,60,001; 2 neighbours from Rs 3,37,432 to Rs 3,51,262. |
| Chosen period against the later one | pass | 2024-01-01 to 2024-12-31 Rs 766 a trade, 2025-01-01 to 2026-12-31 Rs 900 (118% kept). |
| Many tries against luck | pass | chosen Rs 3,60,001 against the best of the same search on shuffled labels: 95th percentile Rs 71,162 over 20 runs. |
| Seeds | pass | 5 seeds from Rs 3,00,539 to Rs 3,89,764 (spread Rs 89,225), median Rs 3,64,271, against a result of Rs 3,60,001 (each seed's own model; the chosen model averages all of them). |
| Concentration | warn | total Rs 4,74,843; without the best 5 trades: Rs 3,78,413, best month (2026-03): Rs 3,86,527, best year (2026): Rs 2,25,928. |
| Bootstrap | fail | 10,000 resampled years of 196 trades: deepest fall -Rs 34,850 at the 5% end (median -Rs 19,978); the year's total Rs 80,338 to Rs 2,64,096, below zero 0% of the time; acceptable fall Rs 15,000. |
| Look-ahead | pass | as built Rs 3,79,339, inputs one bar later Rs 3,27,870. |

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

