# Strategy review: BTST v2 reworked: skip the Union Budget night and no bearish trade when Nifty is within 1% of its 50-day average

Reviewed 2026-12-20 23:09. **Fail: at least one check failed, so the result is blocked.**

Checks: 5 pass, 2 warn, 5 fail, 4 missing

Acceptable fall: Rs 25,000 (stand-in: the desk's pause at a fall of 10% of the Rs 2.5 lakh capital, until the acceptable day and month losses are set).

* Only keeps or skips the report's trades; no trade is re-priced (the lab's minute bars are not in the repo).
* The filter was the best of 13 listed in advance, scored on 2021-2025 alone. The list was written after looking at how 2026 lost, so 2026 is not fully unseen.
* The Union Budget night is skipped on principle: 1 trade in 2021-2025 (-Rs 3,035) is no evidence either way.
* Reworked book 2026: 117 trades, -Rs 36,933; 2021-2025: 1051 trades, Rs 5,63,187.
* The two 15:29 stop exits (10 Sep and 21 Oct 2026) are still in these trades: the fix (no exit decided after 15:27) changes them only when the lab is rerun on the laptop.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 117 test trades (at least 100 needed); 42 trades per tuned setting (1168 trades, 28 settings; at least 20). |
| Nearby settings | missing | Not checked: needs the results of the settings next to the chosen one (evidence.nearby). |
| Chosen period against the later one | fail | 2021-01-01 to 2025-12-31 Rs 536 a trade, 2026-01-01 to 2026-12-11 -Rs 316 (it loses). |
| Many tries against luck | fail | 28 tries. Walk-forward: choosing the filter each year from the earlier years only earned Rs 271,370 over 2022-2026 against Rs 307,636 with no filter, so choosing a filter has not beaten taking every trade. |
| Seeds | missing | Not checked: needs the result of each of 5-10 seeds (evidence.seeds). |
| Concentration | pass | total Rs 5,26,254; without the best 5 trades: Rs 4,35,521, best month (2022-07): Rs 4,87,362, best year (2021): Rs 3,57,462. |
| Bootstrap | fail | 10,000 resampled years of 199 trades: deepest fall -Rs 77,036 at the 5% end (median -Rs 38,788); the year's total -Rs 5,909 to Rs 1,85,713, below zero 6% of the time; acceptable fall Rs 25,000. |
| Look-ahead | pass | as built Rs 5,26,254, inputs one bar later Rs 4,77,107. |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | fail | 54 trades: Rs 1,448 with the model's slippage (Rs 4,143 of it), -Rs 2,695 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | pass | 9 overnight stops checked; 4 opened through the stop, and every one was booked at or beyond the open. |
| Costs | fail | 54 trades: Rs 1,448 after Rs 3,731 of costs; -Rs 418 at 1.5x costs, -Rs 2,283 at 2x. |
| Fill timing | warn | 54 trades: 0 fills after 15:27; signal times not given, so a fill at the signal bar's own price is not checked. |
| Size against liquidity | warn | 0 of 54 trades need more margin than the Rs 2,50,000 capital (largest Rs 1,34,008); minute volumes not given, so order size against volume is not checked. |
| Impossible marks | pass | 2 trades with a maximum loss; 0 marked or closed beyond it (52 without a maximum loss, such as sold options, not checked). |

