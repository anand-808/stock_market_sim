# Strategy review: LightGBM index-alone filter on the trend book: the skipped trades

Reviewed 2026-12-21 15:33. **Fail: at least one check failed, so the result is blocked.**

Checks: 3 pass, 5 fail, 8 missing

Acceptable fall: Rs 15,000 (Anand's daily loss limit, Rs 15,000 (21 Dec 2026; Rs 10,000 once live orders start)).

* Each 'trade' is a day the filter skipped; its result is what skipping it saved beyond a random skip, so the total is the money the model added beyond simply trading less.
* Repo data only (Nifty, Bank Nifty, India VIX); no index volume.
* A proxy on the index itself (no option legs): the fill checks do not apply to skipped trades.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 690 test trades (at least 100 needed); 988 trades per tuned setting (988 trades, 1 settings; at least 20). |
| Nearby settings | pass | chosen -Rs 8,094; 1 neighbours from -Rs 79,299 to -Rs 79,299. |
| Chosen period against the later one | fail | 2024-01-01 to 2024-12-31 Rs 406 a trade, 2025-01-01 to 2026-12-31 -Rs 12 (it loses). |
| Many tries against luck | fail | chosen -Rs 8,094 against the best of the same search on shuffled labels: 95th percentile Rs 21,047 over 20 runs. |
| Seeds | fail | 5 seeds from -Rs 1,14,687 to Rs 2,958 (spread Rs 1,17,645), median -Rs 53,805, against a result of -Rs 8,094 (each seed's own model; the chosen model averages all of them). |
| Concentration | fail | total Rs 1,12,819; without the best 5 trades: Rs 39,158, best month (2026-02): Rs 32,782, best year (2024): -Rs 8,094. |
| Bootstrap | fail | 10,000 resampled years of 338 trades: deepest fall -Rs 1,26,117 at the 5% end (median -Rs 62,363); the year's total -Rs 76,409 to Rs 1,53,145, below zero 29% of the time; acceptable fall Rs 15,000. |
| Look-ahead | pass | as built -Rs 1,14,687, inputs one bar later -Rs 1,64,114. |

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

