# Strategy review: BTST v2 (one BTST a day, 2% risk; report of 14 Dec 2026)

Reviewed 2026-12-20 23:09. **Fail: at least one check failed, so the result is blocked.**

Checks: 5 pass, 3 warn, 3 fail, 5 missing

Acceptable fall: Rs 25,000 (stand-in: the desk's pause at a fall of 10% of the Rs 2.5 lakh capital, until the acceptable day and month losses are set).

* 1221 trades 2021 to 11 Dec 2026 from the report; legs, costs and times only for the 56 test trades (10 Aug-11 Dec 2026), so the fill checks cover those.
* The model and bar were chosen on 2020-2025; 2026 is the later period here. The report's own selection period (to 7 Aug 2026) was used for the profile settings.
* Built before the 15 Dec change that lets one lot risk up to 3%; the live book now takes more trades.
* 2026 so far: 133 trades, -Rs 36,895.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 133 test trades (at least 100 needed); 81 trades per tuned setting (1221 trades, 15 settings; at least 20). |
| Nearby settings | missing | Not checked: needs the results of the settings next to the chosen one (evidence.nearby). |
| Chosen period against the later one | fail | 2021-01-01 to 2025-12-31 Rs 479 a trade, 2026-01-01 to 2026-12-11 -Rs 277 (it loses); 2021-2025 Rs 479 a trade, 10 Aug-11 Dec 2026 test Rs 58 (12% kept). |
| Many tries against luck | pass | 15 tries. Chosen from 3 models x 5 bars on 2020-2025. On the unseen 2026 it still beat the first BTST model (-Rs 18,372 against -Rs 25,450; test +Rs 9,719 against +Rs 3,929), and random choice lost Rs 92,356 in 2026; no shuffled-label rerun was made. |
| Seeds | missing | Not checked: needs the result of each of 5-10 seeds (evidence.seeds). |
| Concentration | pass | total Rs 4,83,814; without the best 5 trades: Rs 3,87,478, best month (2022-07): Rs 4,44,922, best year (2021): Rs 3,07,636. |
| Bootstrap | fail | 10,000 resampled years of 208 trades: deepest fall -Rs 89,582 at the 5% end (median -Rs 44,158); the year's total -Rs 21,364 to Rs 1,84,770, below zero 9% of the time; acceptable fall Rs 25,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | fail | 56 trades: Rs 3,228 with the model's slippage (Rs 4,238 of it), -Rs 1,010 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | pass | 9 overnight stops checked; 4 opened through the stop, and every one was booked at or beyond the open. |
| Costs | warn | 56 trades: Rs 3,228 after Rs 3,865 of costs; Rs 1,296 at 1.5x costs, -Rs 637 at 2x. |
| Fill timing | warn | 56 trades: 0 fills after 15:27; signal times not given, so a fill at the signal bar's own price is not checked. |
| Size against liquidity | warn | 0 of 56 trades need more margin than the Rs 2,50,000 capital (largest Rs 1,34,008); minute volumes not given, so order size against volume is not checked. |
| Impossible marks | pass | 2 trades with a maximum loss; 0 marked or closed beyond it (54 without a maximum loss, such as sold options, not checked). |

