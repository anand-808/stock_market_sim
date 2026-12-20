# BTST v2 in 2026: why it loses, and the rework

Made 2026-12-17 11:44 from the report's trades and Nifty's daily bars (history in the repo; no option prices were re-simulated).

## Why 2026 loses

| year | trades | a trade | up trades (sell puts) | Nifty nights up | up trades right | up a trade | down a trade | night move (sd) |
|---|---|---|---|---|---|---|---|---|
| 2021 | 242 | Rs 807 | 86% | 72% | 73% | Rs 915 | Rs 118 | 0.51% |
| 2022 | 213 | Rs 38 | 78% | 60% | 61% | -Rs 143 | Rs 676 | 0.75% |
| 2023 | 238 | Rs 809 | 80% | 68% | 72% | Rs 844 | Rs 669 | 0.33% |
| 2024 | 214 | Rs 246 | 73% | 66% | 68% | Rs 421 | -Rs 238 | 0.46% |
| 2025 | 214 | Rs 463 | 71% | 59% | 60% | Rs 359 | Rs 712 | 0.52% |
| 2026 | 141 | -Rs 88 | 61% | 50% | 56% | -Rs 607 | Rs 724 | 0.71% |

Up trades, average net by the size of the trade's own overnight move:

| year | down over 0.5% | down 0.2-0.5% | within 0.2% | up 0.2-0.5% | up over 0.5% |
|---|---|---|---|---|---|
| 2021 | -Rs 8,290 | -Rs 1,619 | Rs 13 | Rs 2,758 | Rs 3,531 |
| 2022 | -Rs 7,375 | -Rs 2,156 | Rs 302 | Rs 2,144 | Rs 4,716 |
| 2023 | -Rs 8,035 | -Rs 4,282 | -Rs 47 | Rs 2,782 | Rs 4,275 |
| 2024 | -Rs 9,726 | -Rs 2,631 | Rs 294 | Rs 2,126 | Rs 4,160 |
| 2025 | -Rs 5,082 | -Rs 2,827 | Rs 112 | Rs 2,301 | Rs 5,118 |
| 2026 | -Rs 7,946 | -Rs 2,248 | -Rs 1,390 | Rs 1,245 | Rs 6,526 |

## The two stop exits at 15:29

* 2026-09-10 (Sell option, -23400CE): was stop at 15:29, -Rs 1,661; now time at 2026-09-11T09:30, about Rs 3,750 (re-estimated under the 15:27 rule from the 2026-09-11 open (Nifty 23,270.30, stop 23,473.9)).
* 2026-10-21 (Buy option, +22700PE): was stop at 15:29, -Rs 1,818; now time at 2026-10-22T09:30, about -Rs 1,224 (re-estimated under the 15:27 rule from the 2026-10-22 open (Nifty 22,687.75, stop 22,809.5)).

## Reworks (fixed before scoring; chosen on 2021-2025 only)

| rule | 2021-25 trades | 2021-25 a trade | 2021-25 deepest fall | 2026 trades | 2026 a trade | 2026 net |
|---|---|---|---|---|---|---|
| every trade (as booked) | 1121 | Rs 488 | -Rs 96,413 | 141 | -Rs 88 | -Rs 12,372 |
| up trades only when the last 60 nights rose on average | 1068 | Rs 507 | -Rs 76,001 | 124 | -Rs 237 | -Rs 29,333 |
| up trades only when at least 55% of the last 60 nights rose | 1114 | Rs 488 | -Rs 96,413 | 70 | Rs 427 | Rs 29,918 |
| up trades only when Nifty closed above its 50-day average yesterday | 863 | Rs 423 | -Rs 58,724 | 91 | Rs 379 | Rs 34,515 |
| up trades only when Nifty rose over the last 20 sessions | 822 | Rs 422 | -Rs 68,817 | 97 | Rs 240 | Rs 23,320 |
| no trade when the last 20 nights' moves are over 1.5x their usual size | 1008 | Rs 531 | -Rs 53,846 | 106 | -Rs 164 | -Rs 17,333 |
| the drift rule and the calm-nights rule together (chosen) | 983 | Rs 566 | -Rs 48,064 | 91 | -Rs 293 | -Rs 26,649 |

Walk-forward (each year, the rule with the best total on the years before it):

| year | pick | trades | net | as booked |
|---|---|---|---|---|
| 2022 | calm | 152 | Rs 47,036 | Rs 8,092 |
| 2023 | drift60+calm | 238 | Rs 192,570 | Rs 192,570 |
| 2024 | drift60+calm | 168 | Rs 13,864 | Rs 52,567 |
| 2025 | drift60+calm | 199 | Rs 83,721 | Rs 99,011 |
| 2026 | drift60+calm | 91 | -Rs 26,649 | -Rs 12,372 |
