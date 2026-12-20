# Strategy review: niftynxt50 profile 2

Reviewed 2026-12-21 02:55. **Fail: at least one check failed, so the result is blocked.**

Checks: 1 pass, 2 warn, 4 fail, 9 missing

Acceptable fall: Rs 25,000 (stand-in: the desk's pause at a fall of 10% of the Rs 2.5 lakh capital).

* profile 2 on NIFTY NEXT 50: the same search rules and periods as Nifty's profiles (tools/run_profiles.py); estimated option prices (no recorded candles for this index)

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | fail | 19 test trades (at least 100 needed); 1 trades per tuned setting (375 trades, 495 settings; at least 20). |
| Nearby settings | missing | Not checked: needs the results of the settings next to the chosen one (evidence.nearby). |
| Chosen period against the later one | fail | 2025-01-01 to 2026-08-07 Rs 2,038 a trade, 2026-08-10 to 2026-12-11 -Rs 426 (it loses). |
| Many tries against luck | missing | Not checked: needs the search rerun on shuffled labels, or a fresh-seed rerun of the chosen one against the one it replaced (evidence.shuffled or evidence.lead). |
| Seeds | missing | Not checked: needs the result of each of 5-10 seeds (evidence.seeds). |
| Concentration | warn | total Rs 4,03,591; without the best 5 trades: Rs 2,52,090, best month (2026-02): Rs 3,27,124, best year (2026): Rs 1,57,484. |
| Bootstrap | fail | 10,000 resampled years of 63 trades: deepest fall -Rs 72,805 at the 5% end (median -Rs 34,375); the year's total -Rs 24,968 to Rs 1,61,747, below zero 11% of the time; acceptable fall Rs 25,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | missing | Not checked: needs each trade's legs with entry and exit prices, or its slippage in rupees. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | fail | 7 trades: -Rs 4,566 after Rs 709 of costs; -Rs 4,921 at 1.5x costs, -Rs 5,275 at 2x. |
| Fill timing | pass | 7 trades: 0 fills after 15:27; 0 filled on the signal bar itself. |
| Size against liquidity | warn | 0 of 7 trades need more margin than the Rs 2,50,000 capital (largest Rs 1,49,081); minute volumes not given, so order size against volume is not checked. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

