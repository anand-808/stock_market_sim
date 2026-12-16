# Strategy review: BTST v2 (one BTST a day, 2% risk; report of 14 Dec 2026)

Reviewed 2026-12-16 12:30. **Fail: at least one check failed, so the result is blocked.**

Checks: 7 pass, 1 warn, 3 fail, 5 missing

Acceptable fall: Rs 25,000 (stand-in: the desk's pause at a fall of 10% of the Rs 2.5 lakh capital, until the acceptable day and month losses are set).

* 1262 trades 2021 to 11 Dec 2026 from the report; legs, costs and times only for the 59 test trades (10 Aug-11 Dec 2026), so the fill checks cover those.
* The model and bar were chosen on 2020-2025; 2026 is the later period here. The report's own selection period (to 7 Aug 2026) was used for the profile settings.
* Built before the 15 Dec change that lets one lot risk up to 3%; the live book now takes more trades.
* 2026 so far: 141 trades, -Rs 18,377.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 141 test trades (at least 100 needed); 84 trades per tuned setting (1262 trades, 15 settings; at least 20). |
| Nearby settings | missing | Not checked: needs the results of the settings next to the chosen one (evidence.nearby). |
| Chosen period against the later one | fail | 2021-01-01 to 2025-12-31 Rs 488 a trade, 2026-01-01 to 2026-12-11 -Rs 130 (it loses); 2021-2025 Rs 488 a trade, 10 Aug-11 Dec 2026 test Rs 165 (34% kept). |
| Many tries against luck | pass | 15 tries. Chosen from 3 models x 5 bars on 2020-2025. On the unseen 2026 it still beat the first BTST model (-Rs 18,372 against -Rs 25,450; test +Rs 9,719 against +Rs 3,929), and random choice lost Rs 92,356 in 2026; no shuffled-label rerun was made. |
| Seeds | missing | Not checked: needs the result of each of 5-10 seeds (evidence.seeds). |
| Concentration | pass | total Rs 5,29,075; without the best 5 trades: Rs 4,71,506, best month (2023-03): Rs 4,84,802, best year (2021): Rs 3,33,863. |
| Bootstrap | fail | 10,000 resampled years of 214 trades: deepest fall -Rs 83,567 at the 5% end (median -Rs 41,826); the year's total -Rs 8,499 to Rs 1,82,850, below zero 7% of the time; acceptable fall Rs 25,000. |
| Look-ahead | missing | Not checked: needs the result rerun with the inputs shifted one bar later (evidence.shifted). |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | pass | 59 trades: Rs 9,718 with the model's slippage (Rs 4,550 of it), Rs 5,168 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | pass | 9 overnight stops checked; 3 opened through the stop, and every one was booked at or beyond the open. |
| Costs | pass | 59 trades: Rs 9,718 after Rs 4,066 of costs; Rs 7,685 at 1.5x costs, Rs 5,652 at 2x. |
| Fill timing | fail | 59 trades: 2 fills after 15:27 (first: 2026-09-10 exit at 15:29); signal times not given, so a fill at the signal bar's own price is not checked. |
| Size against liquidity | warn | 0 of 59 trades need more margin than the Rs 2,50,000 capital (largest Rs 1,34,008); minute volumes not given, so order size against volume is not checked. |
| Impossible marks | pass | 3 trades with a maximum loss; 0 marked or closed beyond it (56 without a maximum loss, such as sold options, not checked). |

