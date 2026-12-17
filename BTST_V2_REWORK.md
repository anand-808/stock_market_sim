# BTST v2: late exits fixed, 2026 explained, rework reviewed (17 Dec 2026)

Branch `fix/btst-v2-late-exits-rework`, from `feature/strategy-reviewer-fill-tracking`. Not merged, not deployed.

## 1. Stop exits after 15:27 (fixed)
The trade lab (`optionselling/trade_lab.py`) let a stop, target or trail fill on every minute bar up to the close,
so a level touched at 15:28 or 15:29 on the entry day was booked there. The live desk buys and sells nothing after
the 15:28 minute. Now no exit fills on a bar that starts after 15:27 (`LAST_EXIT`); the position waits for the next
session's first bar and is stopped at the open only if Nifty gapped through. Same rule for every style the lab
simulates (BTST v1 and v2, multi-day, iron condors). Tests: `tests/test_trade_lab_exit_time.py` (fail before, pass after).

The two trades the reviewer flagged (10 Sep and 21 Oct 2026) both opened the next day on the trade's side of the
stop, so neither stop fills: about -Rs 1,661 -> +Rs 3,750 and -Rs 1,818 -> -Rs 1,224. These are estimates from the
next day's open (the repo has no minute data); `python tools/run_btst_v2_lab.py simulate` on the laptop gives the
exact numbers with the fix.

## 2. Why 2026 loses per trade (`python tools/btst_v2_rework.py`, `reports/btst_v2_rework/diagnosis.md`)
* About three in four BTST v2 trades sell a put (an "up" bet on the overnight move). In 2021-2025 Nifty rose on
  59-72% of nights; in 2026 on 50%, and the nights moved more (0.71%, close to 2022's 0.75%, against 0.33-0.52% in the other years).
* The model's up trades were right only a few points more often than that base rate every year, so when the base
  rate fell, the up trades went from Rs 359-915 a trade (2021, 2023-25) to -Rs 607, as in 2022 (-Rs 143). Its down trades made Rs 724 a trade in 2026.
* For a given overnight move, a trade earns about the same every year (a fall of over 0.5% costs Rs 5-10k each
  year, 2026 included), so fills, costs and gaps did not get worse. The edge was mostly Nifty's overnight drift.

## 3. Rework and the reviewer
Seven rules on which trades to take were fixed before scoring (drift, share of up nights, 50-day average, 20-day
return, calm nights, drift with calm nights, none) and chosen on 2021-2025 only.

| book | 2021-25 a trade | 2026 a trade | bootstrap fall (5% end) | reviewer |
|---|---|---|---|---|
| BTST v2 as reviewed 16 Dec | Rs 488 | -Rs 130 | -Rs 83,567 | fail (3 fails: later period, bootstrap, fill timing) |
| with the 15:27 fix | Rs 488 | -Rs 88 | -Rs 83,513 | fail (2: later period, bootstrap) |
| rework chosen on 2021-25 (drift + calm nights) | Rs 566 | -Rs 293 | -Rs 71,570 | fail (6) |

Picking a rule each year from the years before it also did worse than taking every trade (Rs 3,10,542 against
Rs 3,39,868 over 2022-2026). Two rules look good in 2026 (50-day average: Rs 379 a trade; 55% up nights: Rs 427),
but they were not the best on 2021-2025 and would only be chosen by looking at 2026; even so they still fail the
bootstrap (falls of about Rs 75,000 against the Rs 25,000 stand-in) and have under 100 test trades.

**Verdict: no honest rework passes.** The deep falls come from selling options overnight at 2% risk, where one
adverse gap costs Rs 5-10k, so filtering days does not bring the fall near Rs 25,000. Reviews:
`reports/reviews/btst_v2_fixed.md`, `reports/reviews/btst_v2_rework.md`.
