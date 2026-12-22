# Strategy review: picker version 1 (learned ranking on the forecasts): top 5 a day

Reviewed 2026-12-22 06:44. **Fail: at least one check failed, so the result is blocked.**

Checks: 5 pass, 4 warn, 2 fail, 5 missing

Acceptable fall: Rs 25,000 (stand-in from step 1 (the 10% pause of 2.5 lakh) until the owner sets it).

* Two rankings were trained, with and without the forecasts.
* Each trade risks Rs 2,500 at its stop: in at the next open, stop 1 ATR, target 2 ATRs, out after 5 sessions, 0.1% costs both ways, gaps through the stop filled at the open.
* Priced on the stock itself, not on its option: no stock option quotes are recorded yet.
* The stock list is today's F&O list, which leans towards survivors.

## Overfitting

| check | result | detail |
|---|---|---|
| Choices against trades | pass | 2401 test trades (at least 100 needed); 1816 trades per tuned setting (3631 trades, 2 settings; at least 20). |
| Nearby settings | pass | chosen Rs 1,97,425; 2 neighbours from Rs 1,45,843 to Rs 2,21,445. |
| Chosen period against the later one | pass | 2024-01-01 to 2024-12-31 Rs 19 a trade, 2025-01-01 to 2026-12-31 Rs 82 (425% kept). |
| Many tries against luck | fail | chosen Rs 1,97,425 against the best of the same search on shuffled labels: 95th percentile Rs 2,30,836 over 10 runs. |
| Seeds | warn | 5 seeds from Rs 1,29,858 to Rs 2,55,173 (spread Rs 1,25,315), median Rs 1,70,384, against a result of Rs 1,97,425. |
| Concentration | warn | total Rs 2,21,201; without the best 5 trades: Rs 1,74,965, best month (2025-03): Rs 1,32,297, best year (2025): Rs 32,600. |
| Bootstrap | fail | 10,000 resampled years of 1234 trades: deepest fall -Rs 1,87,280 at the 5% end (median -Rs 95,737); the year's total -Rs 1,02,993 to Rs 2,53,995, below zero 25% of the time; acceptable fall Rs 25,000. |
| Look-ahead | pass | as built Rs 1,97,425, inputs one bar later -Rs 4,20,393. |

## Fills

| check | result | detail |
|---|---|---|
| Estimated against measured prices | missing | Not checked: needs fill records with bid and ask (the desk's fills table, --fills desk.db). |
| Slippage on every leg | warn | 3631 trades: Rs 2,21,201 with the model's slippage (Rs 1,95,630 of it), Rs 25,571 at double. |
| Thin or stale candles | missing | Not checked: needs a flag on each trade for prices taken from thin or stale candles (stale / thin). |
| Gaps through stops | missing | Not checked: needs overnight trades with their stop, side, exit reason and exit spot. |
| Costs | warn | 3631 trades: Rs 2,21,201 after Rs 3,91,260 of costs; Rs 25,571 at 1.5x costs, -Rs 1,70,059 at 2x. |
| Fill timing | pass | 3631 trades: 0 fills after 15:27; 0 filled on the signal bar itself. |
| Size against liquidity | missing | Not checked: needs each order's minute volume and margin. |
| Impossible marks | missing | Not checked: needs each trade's maximum loss (a defined-risk structure), with its worst mark. |

