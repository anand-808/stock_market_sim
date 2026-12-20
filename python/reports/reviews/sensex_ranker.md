# Strategy review: sensex ranker (synthetic prices)

Reviewed 2026-12-20 23:19. **Fail: at least one check failed, so the result is blocked.**

Checks: 1 pass, 3 fail, 12 missing

Acceptable fall: Rs 25,000 (stand-in: the desk's pause at a fall of 10% of the Rs 2.5 lakh capital).

* walk-forward picks of the strategy ranker on synthetic prices, one new trade each day the gated model picks one, held to expiry (sales) or the next close (buys); each trade's result is its share of the capital tied up times Rs 2.5 lakh
* no shuffled-label, nearby-setting or seed runs were made for the ranker: those checks show as missing

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 249 test trades (at least 100 needed); 386 trades per tuned setting (386 trades, 1 settings; at least 20). |
| Nearby settings | missing | Not checked: needs the results of the settings next to the chosen one (evidence.nearby). |
| Chosen period against the later one | fail | 2024-01-01 to 2024-12-31 Rs 3,826 a trade, 2025-01-01 to 2026-12-16 -Rs 191 (it loses). |
| Many tries against luck | missing | Not checked: needs the search rerun on shuffled labels, or a fresh-seed rerun of the chosen one against the one it replaced (evidence.shuffled or evidence.lead). |
| Seeds | missing | Not checked: needs the result of each of 5-10 seeds (evidence.seeds). |
| Concentration | fail | total Rs 4,76,607; without the best 5 trades: Rs 2,81,446, best month (2024-07): Rs 1,98,300, best year (2024): -Rs 47,543. |
| Bootstrap | fail | 10,000 resampled years of 131 trades: deepest fall -Rs 4,64,015 at the 5% end (median -Rs 2,16,053); the year's total -Rs 2,66,582 to Rs 5,76,972, below zero 26% of the time; acceptable fall Rs 25,000. |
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

