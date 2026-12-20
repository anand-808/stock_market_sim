# Strategy review: finnifty profile 4

Reviewed 2026-12-21 02:30. **Fail: at least one check failed, so the result is blocked.**

Checks: 2 pass, 1 warn, 3 fail, 10 missing

Acceptable fall: Rs 25,000 (stand-in: the desk's pause at a fall of 10% of the Rs 2.5 lakh capital).

* profile 4 on NIFTY FIN SERVICE: the same search rules and periods as Nifty's profiles (tools/run_profiles.py); estimated option prices (no recorded candles for this index)

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | fail | 29 test trades (at least 100 needed); 3 trades per tuned setting (836 trades, 288 settings; at least 20). |
| Nearby settings | missing | Not checked: needs the results of the settings next to the chosen one (evidence.nearby). |
| Chosen period against the later one | pass | 2021-01-01 to 2026-08-07 Rs 981 a trade, 2026-08-10 to 2026-12-11 Rs 8,224 (838% kept). |
| Many tries against luck | missing | Not checked: needs the search rerun on shuffled labels, or a fresh-seed rerun of the chosen one against the one it replaced (evidence.shuffled or evidence.lead). |
| Seeds | missing | Not checked: needs the result of each of 5-10 seeds (evidence.seeds). |
| Concentration | pass | total Rs 10,30,444; without the best 5 trades: Rs 5,69,473, best month (2026-04): Rs 7,56,682, best year (2026): Rs 5,39,764. |
| Bootstrap | fail | 10,000 resampled years of 142 trades: deepest fall -Rs 99,310 at the 5% end (median -Rs 48,990); the year's total Rs 5,180 to Rs 3,80,745, below zero 4% of the time; acceptable fall Rs 25,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | missing | Not checked: needs each trade's legs with entry and exit prices, or its slippage in rupees. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | missing | Not checked: needs each trade's costs. |
| Fill timing | fail | 29 trades: 12 fills after 15:27 (first: 2026-08-17 entry at 15:29); signal times not given, so a fill at the signal bar's own price is not checked. |
| Size against liquidity | warn | 0 of 29 trades need more margin than the Rs 2,50,000 capital (largest Rs 2,48,591); minute volumes not given, so order size against volume is not checked. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

