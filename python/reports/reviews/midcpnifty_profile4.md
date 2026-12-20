# Strategy review: midcpnifty profile 4

Reviewed 2026-12-21 02:38. **Fail: at least one check failed, so the result is blocked.**

Checks: 1 pass, 2 warn, 4 fail, 9 missing

Acceptable fall: Rs 25,000 (stand-in: the desk's pause at a fall of 10% of the Rs 2.5 lakh capital).

* profile 4 on NIFTY MID SELECT: the same search rules and periods as Nifty's profiles (tools/run_profiles.py); estimated option prices (no recorded candles for this index)

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | fail | 13 test trades (at least 100 needed); 1 trades per tuned setting (290 trades, 288 settings; at least 20). |
| Nearby settings | missing | Not checked: needs the results of the settings next to the chosen one (evidence.nearby). |
| Chosen period against the later one | fail | 2021-01-01 to 2026-08-07 Rs 492 a trade, 2026-08-10 to 2026-12-11 -Rs 1,243 (it loses). |
| Many tries against luck | missing | Not checked: needs the search rerun on shuffled labels, or a fresh-seed rerun of the chosen one against the one it replaced (evidence.shuffled or evidence.lead). |
| Seeds | missing | Not checked: needs the result of each of 5-10 seeds (evidence.seeds). |
| Concentration | warn | total Rs 1,20,243; without the best 5 trades: Rs 50,160, best month (2025-10): Rs 77,837, best year (2025): Rs 55,555. |
| Bootstrap | fail | 10,000 resampled years of 101 trades: deepest fall -Rs 77,741 at the 5% end (median -Rs 38,290); the year's total -Rs 39,317 to Rs 1,24,123, below zero 20% of the time; acceptable fall Rs 25,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | missing | Not checked: needs each trade's legs with entry and exit prices, or its slippage in rupees. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | fail | 4 trades: -Rs 2,359 after Rs 324 of costs; -Rs 2,521 at 1.5x costs, -Rs 2,683 at 2x. |
| Fill timing | pass | 4 trades: 0 fills after 15:27; 0 filled on the signal bar itself. |
| Size against liquidity | warn | 0 of 4 trades need more margin than the Rs 2,50,000 capital (largest Rs 1,32,997); minute volumes not given, so order size against volume is not checked. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

