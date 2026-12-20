# Strategy review: BTST v2 reworked: skip the Union Budget night and no bullish trade after Nifty fell more than 1% over the last 5 sessions

Reviewed 2026-12-17 11:53. **Fail: at least one check failed, so the result is blocked.**

Checks: 6 pass, 2 warn, 5 fail, 3 missing

Acceptable fall: Rs 25,000 (stand-in: the desk's pause at a fall of 10% of the Rs 2.5 lakh capital, until the acceptable day and month losses are set).

* Only keeps or skips the report's trades; no trade is re-priced (the lab's minute bars are not in the repo).
* The filter was the best of 13 listed in advance, scored on 2021-2025 alone. The list was written after looking at how 2026 lost, so 2026 is not fully unseen.
* The Union Budget night is skipped on principle: 1 trade in 2021-2025 (-Rs 3,035) is no evidence either way.
* Reworked book 2026: 114 trades, Rs 20,423; 2021-2025: 945 trades, Rs 5,56,764.
* The two 15:29 stop exits (10 Sep and 21 Oct 2026) are still in these trades: the fix (no exit decided after 15:27) changes them only when the lab is rerun on the laptop.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | warn | 114 test trades (at least 100 needed); 38 trades per tuned setting (1059 trades, 28 settings; at least 20). |
| Nearby settings | pass | chosen Rs 5,56,764; 4 neighbours from Rs 5,02,279 to Rs 5,57,207. |
| Chosen period against the later one | fail | 2021-01-01 to 2025-12-31 Rs 589 a trade, 2026-01-01 to 2026-12-11 Rs 179 (30% kept). |
| Many tries against luck | fail | 28 tries. Walk-forward: choosing the filter each year from the earlier years only earned Rs 314,199 over 2022-2026 against Rs 333,863 with no filter, so choosing a filter has not beaten taking every trade. |
| Seeds | missing | Not checked: needs the result of each of 5-10 seeds (evidence.seeds). |
| Concentration | pass | total Rs 5,77,187; without the best 5 trades: Rs 5,20,256, best month (2023-06): Rs 5,36,661, best year (2023): Rs 4,05,586. |
| Bootstrap | fail | 10,000 resampled years of 180 trades: deepest fall -Rs 66,374 at the 5% end (median -Rs 32,764); the year's total Rs 11,300 to Rs 1,81,404, below zero 3% of the time; acceptable fall Rs 25,000. |
| Look-ahead | fail | as built Rs 5,77,187, inputs one bar later Rs 6,18,697. |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | pass | 47 trades: Rs 10,892 with the model's slippage (Rs 3,653 of it), Rs 7,239 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | pass | 7 overnight stops checked; 2 opened through the stop, and every one was booked at or beyond the open. |
| Costs | pass | 47 trades: Rs 10,892 after Rs 3,240 of costs; Rs 9,272 at 1.5x costs, Rs 7,652 at 2x. |
| Fill timing | fail | 47 trades: 2 fills after 15:27 (first: 2026-09-10 exit at 15:29); signal times not given, so a fill at the signal bar's own price is not checked. |
| Size against liquidity | warn | 0 of 47 trades need more margin than the Rs 2,50,000 capital (largest Rs 1,34,008); minute volumes not given, so order size against volume is not checked. |
| Impossible marks | pass | 3 trades with a maximum loss; 0 marked or closed beyond it (44 without a maximum loss, such as sold options, not checked). |

