# Strategy review: Multi-day v2 (Profiles 2 and 4 at bar 0.31; Profiles 5 and 3 alongside)

Reviewed 2026-12-20 23:02. **Fail: at least one check failed, so the result is blocked.**

Checks: 3 pass, 2 warn, 6 fail, 5 missing

Acceptable fall: Rs 25,000 (stand-in: the desk's pause at a fall of 10% of the Rs 2.5 lakh capital, until the acceptable day and month losses are set).

* Profiles 2 and 4, 1 Jan-7 Aug 2026: -Rs 3,847; Profile 5: +Rs 7,766. That stretch was read to make the choice.
* Trades from data\lab\multiday\review_trades.json (exported 2026-12-20 23:02).

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | fail | 29 test trades (at least 100 needed); 9 trades per tuned setting (251 trades, 27 settings; at least 20). |
| Nearby settings | missing | Not checked: needs the results of the settings next to the chosen one (evidence.nearby). |
| Chosen period against the later one | fail | 2021-01-01 to 2025-12-31 Rs 1,281 a trade, 2026-08-10 to 2026-12-11 Rs 126 (10% kept); Profiles 2 and 4, 2021-25 Rs 3,630 a month, test 10 Aug-11 Dec 2026 Rs 1,669 (46% kept); Profile 5, 2021-25 Rs 3,998 a month, test Rs 2,237 (56% kept); Profile 3 (hedged), 2021-25 -Rs 1,108 a trade, test Rs 4,031 (the chosen period lost). |
| Many tries against luck | fail | 27 tries. Chosen from 21 recipes and 6 blends on 2021-25. With ten fresh networks its 2021-25 lead over the first model at bar 0 (Rs 3,32,307 against Rs 1,96,127 in the search) was gone: the notes call the choice luck. Over every 2026 signal it earned Rs 216 less a signal at bar 0 (95% range -711 to 239). |
| Seeds | warn | 10 seeds from Rs 1,44,727 to Rs 3,03,306 (spread Rs 1,58,579), against a result of Rs 2,39,859 (the first model's recipe, ten networks, 2021-25 at bar 0, against Profile 5's v2 book; the second model's ten networks were not booked one by one). |
| Concentration | pass | total Rs 2,17,582; without the best 5 trades: Rs 1,63,633, best month (2021-04): Rs 1,92,853, best year (2021): Rs 1,37,075. |
| Bootstrap | fail | 10,000 resampled years of 42 trades: deepest fall -Rs 55,883 at the 5% end (median -Rs 23,565); the year's total -Rs 23,243 to Rs 94,718, below zero 16% of the time; acceptable fall Rs 25,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | pass | 251 trades: Rs 2,17,582 with the model's slippage (Rs 57,580 of it), Rs 1,60,002 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | pass | 251 trades: Rs 2,17,582 after Rs 43,468 of costs; Rs 1,95,848 at 1.5x costs, Rs 1,74,114 at 2x. |
| Fill timing | fail | 251 trades: 172 fills after 15:27 (first: 2021-01-06 entry at 15:29); signal times not given, so a fill at the signal bar's own price is not checked. |
| Size against liquidity | warn | 0 of 251 trades need more margin than the Rs 2,50,000 capital (largest Rs 2,49,452); minute volumes not given, so order size against volume is not checked. |
| Impossible marks | fail | 22 trades with a maximum loss; 22 marked or closed beyond it (229 without a maximum loss, such as sold options, not checked). |

