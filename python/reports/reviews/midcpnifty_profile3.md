# Strategy review: midcpnifty profile 3

Reviewed 2026-12-21 02:38. **Fail: at least one check failed, so the result is blocked.**

Checks: 1 pass, 2 warn, 3 fail, 10 missing

Acceptable fall: Rs 25,000 (stand-in: the desk's pause at a fall of 10% of the Rs 2.5 lakh capital).

* profile 3 on NIFTY MID SELECT: the same search rules and periods as Nifty's profiles (tools/run_profiles.py); estimated option prices (no recorded candles for this index)

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | fail | 2 test trades (at least 100 needed); 0 trades per tuned setting (42 trades, 2830 settings; at least 20). |
| Nearby settings | missing | Not checked: needs the results of the settings next to the chosen one (evidence.nearby). |
| Chosen period against the later one | pass | 2025-01-01 to 2026-08-07 Rs 1,358 a trade, 2026-08-10 to 2026-12-11 Rs 2,994 (220% kept). |
| Many tries against luck | missing | Not checked: needs the search rerun on shuffled labels, or a fresh-seed rerun of the chosen one against the one it replaced (evidence.shuffled or evidence.lead). |
| Seeds | missing | Not checked: needs the result of each of 5-10 seeds (evidence.seeds). |
| Concentration | fail | total Rs 7,793; without the best 5 trades: -Rs 45,498, best month (2026-05): -Rs 12,207, best year (2026): -Rs 32,120. |
| Bootstrap | fail | 10,000 resampled years of 16 trades: deepest fall -Rs 32,409 at the 5% end (median -Rs 15,248); the year's total -Rs 27,120 to Rs 36,216, below zero 46% of the time; acceptable fall Rs 25,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | missing | Not checked: needs each trade's legs with entry and exit prices, or its slippage in rupees. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | missing | Not checked: needs each trade's costs. |
| Fill timing | warn | 2 trades: 0 fills after 15:27; signal times not given, so a fill at the signal bar's own price is not checked. |
| Size against liquidity | warn | 0 of 2 trades need more margin than the Rs 2,50,000 capital (largest Rs 1,68,959); minute volumes not given, so order size against volume is not checked. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

