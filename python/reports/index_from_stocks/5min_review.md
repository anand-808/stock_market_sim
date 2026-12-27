# Strategy review: stock-led index forecast, 5min bars: ridge, nifty, horizon close, surest 20%

Reviewed 2026-12-27 06:25. **Fail: at least one check failed, so the result is blocked.**

Checks: 8 fail, 8 missing

Acceptable fall: Rs 25,000 (the owner's figure for stock trades, used as a stand-in).

* On index futures, one lot, one trade at a time. The winner of the search on the choose years, judged on the test years.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | fail | 16 test trades (at least 100 needed); 20 trades per tuned setting (82 trades, 4 settings; at least 20). |
| Nearby settings | fail | chosen -Rs 29,753; 3 neighbours from -Rs 1,82,996 to Rs 19,447; 1 change sign. |
| Chosen period against the later one | fail | 2025-01-01 to 2025-12-31 Rs 188 a trade, 2026-01-01 to 2026-12-31 -Rs 1,860 (it loses). |
| Many tries against luck | fail | chosen Rs 12,432 against the best of the same search on shuffled labels: 95th percentile Rs 1,54,277 over 200 runs. |
| Seeds | missing | Not checked: needs the result of each of 5-10 seeds (evidence.seeds). |
| Concentration | fail | total -Rs 17,321; without the best 5 trades: -Rs 86,168, best month (2026-04): -Rs 42,828, best year (2025): -Rs 29,753. |
| Bootstrap | fail | 10,000 resampled years of 61 trades: deepest fall -Rs 1,22,978 at the 5% end (median -Rs 55,848); the year's total -Rs 99,890 to Rs 71,982, below zero 59% of the time; acceptable fall Rs 25,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | fail | 82 trades: -Rs 17,321 with the model's slippage (Rs 13,120 of it), -Rs 30,441 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | fail | 82 trades: -Rs 17,321 after Rs 77,761 of costs; -Rs 56,201 at 1.5x costs, -Rs 95,081 at 2x. |
| Fill timing | missing | Not checked: needs entry and exit times. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

