# Strategy review: stock-led index forecast, hourly bars: net, banknifty, horizon next, surest 50%

Reviewed 2026-12-26 19:54. **Fail: at least one check failed, so the result is blocked.**

Checks: 2 pass, 6 fail, 8 missing

Acceptable fall: Rs 25,000 (the owner's figure for stock trades, used as a stand-in).

* On index futures, one lot, one trade at a time. The winner of the search on the choose years, judged on the test years.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 227 test trades (at least 100 needed); 72 trades per tuned setting (288 trades, 4 settings; at least 20). |
| Nearby settings | pass | chosen -Rs 1,39,571; 3 neighbours from -Rs 1,60,605 to -Rs 1,39,571. |
| Chosen period against the later one | fail | 2025-01-01 to 2025-12-31 Rs 1,071 a trade, 2026-01-01 to 2026-12-18 -Rs 615 (it loses). |
| Many tries against luck | fail | chosen Rs 65,353 against the best of the same search on shuffled labels: 95th percentile Rs 1,79,118 over 100 runs. |
| Seeds | missing | Not checked: needs the result of each of 5-10 seeds (evidence.seeds). |
| Concentration | fail | total -Rs 74,218; without the best 5 trades: -Rs 3,50,346, best month (2026-11): -Rs 2,40,674, best year (2025): -Rs 1,39,571. |
| Bootstrap | fail | 10,000 resampled years of 148 trades: deepest fall -Rs 5,08,493 at the 5% end (median -Rs 2,48,120); the year's total -Rs 4,06,084 to Rs 3,36,505, below zero 56% of the time; acceptable fall Rs 25,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | fail | 288 trades: -Rs 74,218 with the model's slippage (Rs 46,080 of it), -Rs 1,20,298 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | fail | 288 trades: -Rs 74,218 after Rs 2,73,111 of costs; -Rs 2,10,774 at 1.5x costs, -Rs 3,47,329 at 2x. |
| Fill timing | missing | Not checked: needs entry and exit times. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

