# Strategy review: BTST v2 reworked: the drift rule and the calm-nights rule together (rule 'drift60+calm', chosen on 2021-2025)

Reviewed 2026-12-17 11:44. **Fail: at least one check failed, so the result is blocked.**

Checks: 5 pass, 2 warn, 6 fail, 3 missing

Acceptable fall: Rs 25,000 (stand-in: the desk's pause at a fall of 10% of the Rs 2.5 lakh capital, until the acceptable day and month losses are set).

* 1074 of the book's trades kept by the rule; legs, costs and times only for the test trades (10 Aug-11 Dec 2026), 46 of them kept.
* The rule was one of 7 fixed before scoring and chosen on 2021-2025; 2026 only scores it. Trades it skips are left flat (the model's next-best trade that day is not known here).
* 2026 so far: 91 trades, -Rs 26,649.
* 2 stop exits booked after 15:27 re-estimated: 2026-09-10 -Rs 1,661 -> about Rs 3,750 (re-estimated under the 15:27 rule from the 2026-09-11 open (Nifty 23,270.30, stop 23,473.9)); 2026-10-21 -Rs 1,818 -> about -Rs 1,224 (re-estimated under the 15:27 rule from the 2026-10-22 open (Nifty 22,687.75, stop 22,809.5))

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | fail | 91 test trades (at least 100 needed); 51 trades per tuned setting (1074 trades, 21 settings; at least 20). |
| Nearby settings | pass | chosen Rs 5,56,806; 4 neighbours from Rs 4,50,081 to Rs 5,46,641. |
| Chosen period against the later one | fail | 2021-01-01 to 2025-12-31 Rs 566 a trade, 2026-01-01 to 2026-12-11 -Rs 293 (it loses); 2021-2025 Rs 566 a trade, 10 Aug-11 Dec 2026 test Rs 16 (3% kept). |
| Many tries against luck | fail | 21 tries. Walk-forward over 2022-2026 (each year the rule with the best total on the years before it): Rs 3,10,542 against Rs 3,39,868 taking every trade, so picking a rule this way did not beat taking every trade. |
| Seeds | missing | Not checked: needs the result of each of 5-10 seeds (evidence.seeds). |
| Concentration | pass | total Rs 5,30,157; without the best 5 trades: Rs 4,79,382, best month (2023-03): Rs 4,85,884, best year (2021): Rs 3,32,596. |
| Bootstrap | fail | 10,000 resampled years of 183 trades: deepest fall -Rs 71,570 at the 5% end (median -Rs 35,070); the year's total Rs 409 to Rs 1,73,995, below zero 5% of the time; acceptable fall Rs 25,000. |
| Look-ahead | pass | as built Rs 5,56,806, inputs one bar later Rs 5,40,393. |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | fail | 46 trades: Rs 714 with the model's slippage (Rs 3,452 of it), -Rs 2,738 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | pass | 8 overnight stops checked; 3 opened through the stop, and every one was booked at or beyond the open. |
| Costs | fail | 46 trades: Rs 714 after Rs 3,128 of costs; -Rs 850 at 1.5x costs, -Rs 2,414 at 2x. |
| Fill timing | warn | 46 trades: 0 fills after 15:27; signal times not given, so a fill at the signal bar's own price is not checked. |
| Size against liquidity | warn | 0 of 46 trades need more margin than the Rs 2,50,000 capital (largest Rs 1,34,008); minute volumes not given, so order size against volume is not checked. |
| Impossible marks | pass | 3 trades with a maximum loss; 0 marked or closed beyond it (43 without a maximum loss, such as sold options, not checked). |

