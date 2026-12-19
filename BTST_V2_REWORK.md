# BTST v2 rework (17 Dec 2026)

Reproduce with `python python/tools/btst_v2_rework.py`. It writes `python/reports/btst_v2_rework/findings.json` and the
review `python/reports/reviews/btst_v2_rework.md`. It uses only history in the repo: the BTST v2 report's 1262 trades
and the daily Nifty, VIX and event files. The lab's minute bars are not in the repo, so no trade is re-priced; a rule
can only keep or skip trades the report already has.

## Why 2026 lost money per trade

The book is mostly one bet: sell a put at 15:00 and collect the overnight rise to 09:30. 78% of its 2021-2025 trades
were bullish, and 2021-2025 made Rs 488 a trade. In 2026 it made -Rs 130 a trade (141 trades, -Rs 18,377).

| | 2021 | 2022 | 2023 | 2024 | 2025 | 2026 |
|---|---|---|---|---|---|---|
| mornings that opened higher | 72% | 60% | 68% | 66% | 59% | 50% |
| average overnight gap (bp) | 18.7 | 3.1 | 12.7 | 9.9 | 3.7 | 1.9 |
| spread of gaps (sd, bp) | 51 | 75 | 33 | 46 | 52 | 71 |
| book's net (Rs) | 1,95,212 | 8,092 | 1,92,570 | 52,567 | 99,011 | -18,377 |

- The overnight rise the book lives on was gone in 2026: only half the mornings opened higher, and the gaps were as
  wide as in 2022, the book's other weak year.
- Bullish trades (sell a put) lost Rs 569 a trade in 2026 (84 trades, -Rs 47,786). Bearish trades (sell a call) still
  made Rs 666 a trade (51 trades, +Rs 33,975). The model did lean less bullish in 2026 (61% against 78%), not enough.
- Losses beyond the stop (a morning that opens through it) were 20% of 2026 trades against 12% before.
- One night, the Union Budget (30 Jan to 2 Feb 2026), cost Rs 26,312 (-6.6R).
- On the 59 test trades the model's expected profit did not sort winners from losers (correlation -0.03).

## What was tried

13 day filters were listed in advance, each built only from what is known before the trade (yesterday's close and
older, today's open, the event calendar), and scored on 2021-2025 alone. The list was written after looking at how
2026 lost, so 2026 is not fully unseen.

- Best on 2021-2025: no bullish trade after Nifty fell more than 1% over the last 5 sessions (2021-2025 Rs 5,53,729
  against Rs 5,47,452 with none; 2026 -Rs 5,889 against -Rs 18,377).
- The filters that would have saved 2026 (fewer than 55% of recent mornings higher: +Rs 48,483; Nifty below its
  20-day average: +Rs 35,675) each cost Rs 50,000 or more in 2021-2025. Picking them would be fitting 2026.
- Choosing the filter each year from earlier years only (walk-forward) earned Rs 3,14,199 over 2022-2026 against
  Rs 3,33,863 with no filter.

Reworked book (skip the Budget night on principle, plus the 5-session filter): 2021-2025 Rs 589 a trade (945 trades),
2026 Rs 179 a trade (114 trades, +Rs 20,423). Most of the 2026 gain is the Budget night.

## Reviewer retest

**Fail** (6 pass, 2 warn, 5 fail, 3 missing), against the original's 7 pass, 1 warn, 3 fail, 5 missing.

- Chosen period against the later one: 2026 keeps 30% of the 2021-2025 rate (needs 50%).
- Many tries against luck: walk-forward filter choice did not beat taking every trade.
- Bootstrap: the deepest fall at the 5% end is -Rs 66,374 against the Rs 25,000 stand-in. Most trades are already
  one lot (risk about Rs 3,500), so smaller size is not available at Rs 2.5 lakh.
- Look-ahead: the inputs already stop at yesterday's close; moving them one more day back scored higher
  (Rs 6,18,697 against Rs 5,77,187), which says the filter's edge is noise rather than a peek.
- Fill timing: the two 15:29 stop exits (10 Sep and 21 Oct 2026) are still in the report's trades. The lab and the
  live book no longer decide exits after 15:27 (branch fix/one-token-late-exits); this check clears only after the
  lab is rerun.

## Next step (needs the laptop's minute data)

```
python tools/run_btst_v2_lab.py simulate    # with the 15:27 exit fix
python tools/run_btst_v2_lab.py fit
python tools/run_btst_v2_lab.py report
python tools/review_result.py btst-v2
python tools/btst_v2_rework.py
```

A day filter will not fix this book. What the data points to is the overnight gap itself: the loss comes from
mornings that open through the stop, and those are not predictable from daily inputs. Changes worth testing in the
lab, each scored on 2021-2025 first: limit how often the book may sell puts in a row, buy a far put as a wing on
bullish trades so a gap has a known worst case (BTST_V2_RESULTS.md found spreads lose on average, so only on the
nights with wide recent gaps), and give the bearish side more room, since it held up in 2026.
