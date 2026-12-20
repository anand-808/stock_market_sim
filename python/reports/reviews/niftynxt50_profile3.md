# Strategy review: niftynxt50 profile 3

Reviewed 2026-12-21 02:55. **Fail: at least one check failed, so the result is blocked.**

Checks: 1 pass, 2 warn, 4 fail, 9 missing

Acceptable fall: Rs 25,000 (stand-in: the desk's pause at a fall of 10% of the Rs 2.5 lakh capital).

* profile 3 on NIFTY NEXT 50: the same search rules and periods as Nifty's profiles (tools/run_profiles.py); estimated option prices (no recorded candles for this index)

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | fail | 27 test trades (at least 100 needed); 0 trades per tuned setting (154 trades, 2830 settings; at least 20). |
| Nearby settings | missing | Not checked: needs the results of the settings next to the chosen one (evidence.nearby). |
| Chosen period against the later one | fail | 2025-01-01 to 2026-08-07 Rs 3,405 a trade, 2026-08-10 to 2026-12-11 -Rs 189 (it loses). |
| Many tries against luck | missing | Not checked: needs the search rerun on shuffled labels, or a fresh-seed rerun of the chosen one against the one it replaced (evidence.shuffled or evidence.lead). |
| Seeds | missing | Not checked: needs the result of each of 5-10 seeds (evidence.seeds). |
| Concentration | warn | total Rs 4,09,843; without the best 5 trades: Rs 2,32,950, best month (2026-02): Rs 3,01,501, best year (2026): Rs 36,678. |
| Bootstrap | fail | 10,000 resampled years of 55 trades: deepest fall -Rs 60,490 at the 5% end (median -Rs 26,982); the year's total Rs 33,179 to Rs 2,67,354, below zero 2% of the time; acceptable fall Rs 25,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | missing | Not checked: needs each trade's legs with entry and exit prices, or its slippage in rupees. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | fail | 15 trades: Rs 408 after Rs 1,491 of costs; -Rs 337 at 1.5x costs, -Rs 1,083 at 2x. |
| Fill timing | pass | 15 trades: 0 fills after 15:27; 0 filled on the signal bar itself. |
| Size against liquidity | warn | 0 of 15 trades need more margin than the Rs 2,50,000 capital (largest Rs 38,326); minute volumes not given, so order size against volume is not checked. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

