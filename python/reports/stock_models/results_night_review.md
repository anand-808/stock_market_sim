# Strategy review: results nights: half size on Bank Nifty's overnight trades when 20% of its weight reports

Reviewed 2026-12-22 06:40. **Fail: at least one check failed, so the result is blocked.**

Checks: 2 pass, 2 warn, 2 fail, 10 missing

Acceptable fall: Rs 25,000 (stand-in from step 1 until the owner sets it).

* Each 'trade' is a heavy results night; its result is what half size saved on a short range that is fairly priced on ordinary nights (Rs 2,500 for one expected daily move).
* A proxy on the index, with no option legs.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | fail | 17 test trades (at least 100 needed); 52 trades per tuned setting (52 trades, 1 settings; at least 20). |
| Nearby settings | fail | chosen Rs 4,889; 2 neighbours from Rs 246 to Rs 4,889; 1 lose more than half. |
| Chosen period against the later one | pass | 2018-01-01 to 2023-12-31 Rs 266 a trade, 2024-01-01 to 2026-12-31 Rs 288 (108% kept). |
| Many tries against luck | warn | chosen Rs 4,889 against the best of the same search on shuffled labels: 95th percentile Rs 4,124 over 200 runs. |
| Seeds | missing | Not checked: needs the result of each of 5-10 seeds (evidence.seeds). |
| Concentration | warn | total Rs 14,191; without the best 5 trades: Rs 4,184, best month (2024-01): Rs 10,267, best year (2024): Rs 9,628. |
| Bootstrap | pass | 10,000 resampled years of 6 trades: deepest fall -Rs 1,410 at the 5% end (median -Rs 568); the year's total -Rs 927 to Rs 5,633, below zero 18% of the time; acceptable fall Rs 25,000. |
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

