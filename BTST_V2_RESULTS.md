# BTST v2 results (14 Dec 2026)

All stages finished: simulate (13,196 candidates, 316,704 outcomes), ideas, fit (walk-forward 2020-2026), report,
final export, Profiles 2-4 with BTST v2. Deployed to the cloud desk at 08:14 IST, before the open.

## The BTST model alone (one BTST a day, 2% risk)
| | 2020-2025 | 2026 | Test 10 Aug-11 Dec |
|---|---|---|---|
| BTST v2 (network, bar 0R) | 1,319 trades, +Rs 7,68,214, won 63.8%, deepest fall -Rs 96,413 | 141, -Rs 18,372 | 59, +Rs 9,719 |
| First BTST model | 1,131, +Rs 5,52,445, won 56.6%, deepest fall -Rs 80,474 | 111, -Rs 25,450 | +Rs 3,929 |
| Plain v2 rule book (no model) | 800, -Rs 2,20,772 | 88, +Rs 1,00,874 | -Rs 2,765 |
| Random choice | -Rs 14,01,712 | -Rs 92,356 | -Rs 1,05,754 |

Most of v2's profit is from selling options; spreads lose. 2026 is still slightly negative, as for v1.

## Profiles (same settings; only the BTST trades swapped)
| | Chosen period v1 -> v2 | Test v1 -> v2 |
|---|---|---|
| Profile 2 | +Rs 1,61,153 -> +Rs 1,74,528 (fall -61,093 -> -37,892) | +Rs 7,711 -> +Rs 6,281 |
| Profile 3 | +Rs 76,186 -> +Rs 85,348 | +Rs 23,321 -> +Rs 17,553 |
| Profile 4 | +Rs 6,81,496 -> +Rs 7,01,755 | +Rs 11,360 -> -Rs 18,209 |
Profile 1 has no BTST piece, so it has no v2 version.

## Each idea on its own (Nifty 15:25 -> 09:30 next session, 2018-2025)
* Last hour carries into the next morning: 51% right, a hair above a coin flip; no real edge on its own.
* Turn after 3+ sessions the same way: only 43% right, so the move tends to CONTINUE, not turn
  (into a Monday: 34% right, i.e. 66% continuation). The opposite of the idea; the model can use it.
* Support/resistance zones, Fibonacci 50-61.8, US and Nikkei cues: no edge alone (43-49%).
* Crisis days: following the last hour fails more often (2026: 32% right).
The ideas are weak alone; the model combines them with the first BTST model's inputs.

## Live (paper)
New books, running beside the originals (unchanged): Profile 2/3/4 · BTST v2 (p2v2, p3v2, p4v2: same rules as the
profile) and Profile 5 · BTST v2 model (p5v: no count rules). They look at 15:00, 15:15 and 15:25 and close by 09:30.
Server check: model loads with numpy only, predictions identical to the laptop's.

## Notes
* global_daily.csv (US and Nikkei closes) ends 9 Dec 2026; after about 5 days without new rows the model reads "no
  global data" (as on a few days in training). Refresh it with tools/fetch_market_history.py to keep those inputs live.

## Bank Nifty, Sensex, Fin Nifty and Midcap Select (24 Dec 2026)
Each index has a BTST v2 of its own, trained by the same lab on its own history (`OPTIONSELLING_UNDERLYING=<index>`,
files in data/lab/<index>/btst_v2). They were not put through the strategy reviewer and run on paper by choice.
Bank Nifty's is the average of the network and LightGBM (`btst_v2` and `btst_v2_tree`).
