# Strategy review: niftynxt50 profile 1

Reviewed 2026-12-21 02:55. **Fail: at least one check failed, so the result is blocked.**

Checks: 1 pass, 1 warn, 5 fail, 9 missing

Acceptable fall: Rs 25,000 (stand-in: the desk's pause at a fall of 10% of the Rs 2.5 lakh capital).

* profile 1 on NIFTY NEXT 50: the same search rules and periods as Nifty's profiles (tools/run_profiles.py); estimated option prices (no recorded candles for this index)

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | fail | 24 test trades (at least 100 needed); 223 trades per tuned setting (223 trades, 1 settings; at least 20). |
| Nearby settings | missing | Not checked: needs the results of the settings next to the chosen one (evidence.nearby). |
| Chosen period against the later one | fail | 2025-01-01 to 2026-08-07 Rs 223 a trade, 2026-08-10 to 2026-12-11 -Rs 303 (it loses). |
| Many tries against luck | missing | Not checked: needs the search rerun on shuffled labels, or a fresh-seed rerun of the chosen one against the one it replaced (evidence.shuffled or evidence.lead). |
| Seeds | missing | Not checked: needs the result of each of 5-10 seeds (evidence.seeds). |
| Concentration | fail | total Rs 39,642; without the best 5 trades: -Rs 1,586, best month (2023-08): Rs 19,040, best year (2025): Rs 1,876. |
| Bootstrap | fail | 10,000 resampled years of 53 trades: deepest fall -Rs 39,211 at the 5% end (median -Rs 18,554); the year's total -Rs 26,352 to Rs 45,435, below zero 33% of the time; acceptable fall Rs 25,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | missing | Not checked: needs each trade's legs with entry and exit prices, or its slippage in rupees. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | fail | 24 trades: -Rs 7,267 after Rs 2,128 of costs; -Rs 8,331 at 1.5x costs, -Rs 9,395 at 2x. |
| Fill timing | pass | 24 trades: 0 fills after 15:27; 0 filled on the signal bar itself. |
| Size against liquidity | warn | 0 of 24 trades need more margin than the Rs 2,50,000 capital (largest Rs 1,49,081); minute volumes not given, so order size against volume is not checked. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

