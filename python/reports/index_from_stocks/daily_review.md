# Strategy review: stock-led index forecast, daily bars: blend, banknifty, horizon next5, surest 100%

Reviewed 2026-12-26 21:04. **Fail: at least one check failed, so the result is blocked.**

Checks: 5 pass, 3 fail, 8 missing

Acceptable fall: Rs 25,000 (the owner's figure for stock trades, used as a stand-in).

* On index futures, one lot, one trade at a time. The winner of the search on the choose years, judged on the test years.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 147 test trades (at least 100 needed); 111 trades per tuned setting (444 trades, 4 settings; at least 20). |
| Nearby settings | fail | chosen Rs 8,19,475; 3 neighbours from -Rs 2,39,320 to Rs 3,34,407; 1 change sign; 3 lose more than half. |
| Chosen period against the later one | pass | 2018-01-01 to 2023-12-29 Rs 5,864 a trade, 2024-01-01 to 2026-12-18 Rs 5,575 (95% kept). |
| Many tries against luck | fail | chosen Rs 17,41,699 against the best of the same search on shuffled labels: 95th percentile Rs 21,46,727 over 100 runs. |
| Seeds | missing | Not checked: needs the result of each of 5-10 seeds (evidence.seeds). |
| Concentration | pass | total Rs 25,61,174; without the best 5 trades: Rs 16,79,901, best month (2020-11): Rs 22,76,745, best year (2019): Rs 19,43,092. |
| Bootstrap | fail | 10,000 resampled years of 50 trades: deepest fall -Rs 5,34,894 at the 5% end (median -Rs 2,25,728); the year's total -Rs 2,85,187 to Rs 8,33,801, below zero 20% of the time; acceptable fall Rs 25,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | pass | 444 trades: Rs 25,61,174 with the model's slippage (Rs 71,040 of it), Rs 24,90,134 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | pass | 444 trades: Rs 25,61,174 after Rs 4,21,046 of costs; Rs 23,50,651 at 1.5x costs, Rs 21,40,129 at 2x. |
| Fill timing | missing | Not checked: needs entry and exit times. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

