# Strategy review: index family, settled

Reviewed 2026-12-22 10:22. **Fail: at least one check failed, so the result is blocked.**

Checks: 5 pass, 2 warn, 2 fail, 7 missing

Acceptable fall: Rs 75,000 (10% of Rs 2.5 lakh for each of 3 indices).

* one book an index, added up: sensex, finnifty, midcpnifty

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 179 test trades (at least 100 needed); 116 trades per tuned setting (349 trades, 3 settings; at least 20). |
| Nearby settings | missing | Not checked: needs the results of the settings next to the chosen one (evidence.nearby). |
| Chosen period against the later one | warn | 2021-01-01 to 2023-12-31 Rs 617 a trade, 2024-01-01 to 2026-12-11 Rs 332 (54% kept). |
| Many tries against luck | missing | Not checked: needs the search rerun on shuffled labels, or a fresh-seed rerun of the chosen one against the one it replaced (evidence.shuffled or evidence.lead). |
| Seeds | missing | Not checked: needs the result of each of 5-10 seeds (evidence.seeds). |
| Concentration | fail | total Rs 1,64,304; without the best 5 trades: -Rs 66,905, best month (2021-08): Rs 93,888, best year (2021): Rs 61,461. |
| Bootstrap | fail | 10,000 resampled years of 59 trades: deepest fall -Rs 1,19,777 at the 5% end (median -Rs 61,323); the year's total -Rs 90,792 to Rs 1,60,168, below zero 39% of the time; acceptable fall Rs 75,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | pass | 349 trades: Rs 1,64,304 with the model's slippage (Rs 30,728 of it), Rs 1,33,576 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | pass | 349 trades: Rs 1,64,304 after Rs 66,177 of costs; Rs 1,31,216 at 1.5x costs, Rs 98,127 at 2x. |
| Fill timing | pass | 349 trades: 0 fills after 15:27; 0 filled on the signal bar itself. |
| Size against liquidity | warn | 0 of 349 trades need more margin than the Rs 2,50,000 capital (largest Rs 89,680); minute volumes not given, so order size against volume is not checked. |
| Impossible marks | pass | 349 trades with a maximum loss; 0 marked or closed beyond it. |

