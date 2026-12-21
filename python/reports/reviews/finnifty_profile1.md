# Strategy review: finnifty profile 1

Reviewed 2026-12-21 02:30. **Fail: at least one check failed, so the result is blocked.**

Checks: 2 pass, 1 warn, 4 fail, 9 missing

Acceptable fall: Rs 25,000 (stand-in: the desk's pause at a fall of 10% of the Rs 2.5 lakh capital).

* profile 1 on NIFTY FIN SERVICE: the same search rules and periods as Nifty's profiles (tools/run_profiles.py); estimated option prices (no recorded candles for this index)

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | fail | 9 test trades (at least 100 needed); 134 trades per tuned setting (134 trades, 1 settings; at least 20). |
| Nearby settings | missing | Not checked: needs the results of the settings next to the chosen one (evidence.nearby). |
| Chosen period against the later one | fail | 2025-01-01 to 2026-08-07 Rs 5,173 a trade, 2026-08-10 to 2026-12-11 Rs 380 (7% kept). |
| Many tries against luck | missing | Not checked: needs the search rerun on shuffled labels, or a fresh-seed rerun of the chosen one against the one it replaced (evidence.shuffled or evidence.lead). |
| Seeds | missing | Not checked: needs the result of each of 5-10 seeds (evidence.seeds). |
| Concentration | fail | total -Rs 65,436; without the best 5 trades: -Rs 90,693, best month (2021-03): -Rs 74,582, best year (2025): -Rs 70,609. |
| Bootstrap | fail | 10,000 resampled years of 23 trades: deepest fall -Rs 32,909 at the 5% end (median -Rs 16,918); the year's total -Rs 30,456 to Rs 8,149, below zero 83% of the time; acceptable fall Rs 25,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | missing | Not checked: needs each trade's legs with entry and exit prices, or its slippage in rupees. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | pass | 9 trades: Rs 3,420 after Rs 1,076 of costs; Rs 2,882 at 1.5x costs, Rs 2,344 at 2x. |
| Fill timing | pass | 9 trades: 0 fills after 15:27; 0 filled on the signal bar itself. |
| Size against liquidity | warn | 0 of 9 trades need more margin than the Rs 2,50,000 capital (largest Rs 1,26,252); minute volumes not given, so order size against volume is not checked. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

