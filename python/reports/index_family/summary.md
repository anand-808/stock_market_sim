# One model for the index family against the 21 Dec run

Test period 10 Aug to 11 Dec 2026, chosen on 1 Jan 2025 to 7 Aug 2026, Rs 2.5 lakh an index, 2% at risk a trade.
Lab costs are what the 21 Dec run booked; quoted costs add the live bid-ask spread of 22 Dec 2026 on every leg.

## SENSEX

| version | trades (test) | net (test) | net (choosing) | net 2024 to 2026 | reviewer |
|---|---|---|---|---|---|
| managed trades, alone | 12 | -Rs 40,402 | Rs 1,15,436 | Rs 87,576 (56 trades) | fail / fail |
| managed trades, shared | 14 | -Rs 27,486 | Rs 138 | Rs 16,780 (47 trades) | fail / fail |
| managed trades, tuned | 28 | -Rs 50,364 | Rs 14,308 | -Rs 98,729 (91 trades) | fail / fail |
| held to settlement, alone | 11 | Rs 53,518 | Rs 23,385 | -Rs 26,455 (110 trades) | fail / fail |
| held to settlement, shared | 12 | Rs 25,348 | Rs 22,698 | -Rs 47,454 (116 trades) | fail / fail |
| held to settlement, tuned | 11 | Rs 53,518 | Rs 23,174 | Rs 7,328 (112 trades) | fail / fail |
| held to settlement, vix | 14 | Rs 23,141 | -Rs 39,062 | -Rs 87,649 (121 trades) | fail / fail |

Prices: stand-in, from the option estimator. Costs take 9% of the risk of a managed trade (1.7 times what the lab books) and 3% of one held to settlement. The average trade makes -0.18R managed and +0.00R settled.

## NIFTY FIN SERVICE

| version | trades (test) | net (test) | net (choosing) | net 2024 to 2026 | reviewer |
|---|---|---|---|---|---|
| 21 Dec, profile 1 | 9 | Rs 3,421 |  | | fail |
| 21 Dec, profile 2 | 18 | Rs 1,08,667 | Rs 2,19,890 | | fail |
| 21 Dec, profile 3 | 0 | Rs 0 | -Rs 7,463 | | fail |
| 21 Dec, profile 4 | 29 | Rs 2,38,493 | Rs 7,91,931 | | fail |
| managed trades, alone | 0 | Rs 0 | Rs 0 | -Rs 8,245 (1 trades) | no trades / fail |
| managed trades, shared | 6 | -Rs 40,233 | -Rs 79,877 | -Rs 1,73,120 (35 trades) | fail / fail |
| managed trades, tuned | 6 | -Rs 29,022 | -Rs 44,107 | -Rs 1,54,336 (39 trades) | fail / fail |
| held to settlement, alone | 3 | Rs 37,201 | Rs 17,517 | Rs 25,255 (33 trades) | fail / fail |
| held to settlement, shared | 3 | Rs 37,486 | -Rs 1,845 | -Rs 4,510 (33 trades) | fail / fail |
| held to settlement, tuned | 3 | Rs 37,201 | Rs 17,517 | Rs 25,255 (33 trades) | fail / fail |
| held to settlement, vix | 3 | Rs 36,767 | -Rs 10,020 | -Rs 3,705 (34 trades) | fail / fail |

Prices: stand-in, from the option estimator. Costs take 28% of the risk of a managed trade (5.5 times what the lab books) and 8% of one held to settlement. The average trade makes -0.34R managed and -0.03R settled.

## NIFTY MID SELECT

| version | trades (test) | net (test) | net (choosing) | net 2024 to 2026 | reviewer |
|---|---|---|---|---|---|
| 21 Dec, profile 1 | 9 | -Rs 6,616 |  | | fail |
| 21 Dec, profile 2 | 9 | -Rs 13,806 | Rs 1,64,028 | | fail |
| 21 Dec, profile 3 | 2 | Rs 5,988 | Rs 32,591 | | fail |
| 21 Dec, profile 4 | 13 | -Rs 16,165 | Rs 1,36,409 | | fail |
| managed trades, alone | 0 | Rs 0 | -Rs 6,782 | -Rs 14,276 (46 trades) | fail / fail |
| managed trades, shared | 8 | -Rs 10,778 | -Rs 12,562 | -Rs 51,725 (61 trades) | fail / fail |
| managed trades, tuned | 8 | -Rs 13,747 | Rs 11,982 | -Rs 91,929 (67 trades) | fail / fail |
| held to settlement, alone | 3 | -Rs 13,950 | Rs 11,899 | Rs 27,116 (34 trades) | fail / fail |
| held to settlement, shared | 2 | -Rs 451 | Rs 17,371 | Rs 39,121 (21 trades) | fail / fail |
| held to settlement, tuned | 3 | -Rs 14,255 | Rs 11,899 | Rs 26,811 (34 trades) | fail / fail |
| held to settlement, vix | 3 | -Rs 14,255 | Rs 27,043 | Rs 43,986 (34 trades) | fail / fail |

Prices: stand-in, from the option estimator. Costs take 15% of the risk of a managed trade (2.5 times what the lab books) and 6% of one held to settlement. The average trade makes -0.18R managed and -0.04R settled.

## NIFTY NEXT 50

Not tradeable: no bid or offer on most strikes near the money (22 Dec 2026), about one traded out-of-the-money option a day with 100 contracts in 2026.

| version | trades (test) | net (test) | net (choosing) | net 2024 to 2026 | reviewer |
|---|---|---|---|---|---|
| 21 Dec, profile 1 | 24 | -Rs 7,265 |  | | fail |
| 21 Dec, profile 2 | 19 | -Rs 8,093 | Rs 3,44,490 | | fail |
| 21 Dec, profile 3 | 27 | -Rs 5,100 | Rs 4,12,009 | | fail |
| 21 Dec, profile 4 | 28 | Rs 5,014 | Rs 5,73,559 | | fail |
| managed trades, alone | 0 | Rs 0 | Rs 0 | Rs 0 (0 trades) | no trades / no trades |
| managed trades, shared | 0 | Rs 0 | Rs 0 | -Rs 49,567 (5 trades) | no trades / fail |
| managed trades, tuned | 0 | Rs 0 | Rs 0 | -Rs 49,567 (5 trades) | no trades / fail |
| held to settlement, alone | 1 | -Rs 4,951 | -Rs 1,033 | Rs 1,928 (14 trades) | fail / fail |
| held to settlement, shared | 0 | Rs 0 | Rs 18,118 | Rs 16,328 (11 trades) | fail / fail |
| held to settlement, tuned | 1 | -Rs 4,951 | -Rs 1,033 | Rs 1,928 (14 trades) | fail / fail |
| held to settlement, vix | 0 | Rs 0 | Rs 10,196 | Rs 10,196 (3 trades) | fail / fail |

Prices: stand-in, from the option estimator. Costs take 129% of the risk of a managed trade (25.1 times what the lab books) and 20% of one held to settlement. The average trade makes -1.39R managed and -0.14R settled.

## NIFTY 50

| version | trades (test) | net (test) | net (choosing) | net 2024 to 2026 | reviewer |
|---|---|---|---|---|---|
| managed trades, alone | 7 | -Rs 11,787 | Rs 52,020 | Rs 72,931 (92 trades) | fail / fail |
| managed trades, shared | 10 | Rs 16,949 | Rs 53,474 | Rs 50,204 (103 trades) | fail / fail |
| managed trades, tuned | 19 | -Rs 17,681 | -Rs 32,629 | -Rs 52,971 (150 trades) | fail / fail |
| held to settlement, alone | 9 | Rs 34,992 | Rs 44,784 | Rs 29,356 (112 trades) | fail / fail |
| held to settlement, shared | 12 | Rs 24,583 | Rs 54,904 | Rs 1,27,121 (115 trades) | fail / fail |
| held to settlement, tuned | 9 | Rs 34,992 | Rs 44,784 | Rs 26,176 (113 trades) | fail / fail |
| held to settlement, vix | 13 | Rs 20,335 | Rs 53,212 | Rs 1,28,387 (120 trades) | fail / fail |

Prices: stand-in, from the option estimator. Costs take 8% of the risk of a managed trade (1.8 times what the lab books) and 4% of one held to settlement. The average trade makes -0.14R managed and +0.00R settled.

## NIFTY BANK

| version | trades (test) | net (test) | net (choosing) | net 2024 to 2026 | reviewer |
|---|---|---|---|---|---|
| managed trades, alone | 7 | -Rs 9,056 | Rs 6,480 | -Rs 2,576 (34 trades) | fail / fail |
| managed trades, shared | 6 | -Rs 15,442 | -Rs 24,603 | -Rs 90,520 (61 trades) | fail / fail |
| managed trades, tuned | 10 | -Rs 31,407 | Rs 7,065 | -Rs 1,10,820 (63 trades) | fail / fail |
| held to settlement, alone | 2 | -Rs 8,078 | Rs 17,145 | -Rs 24,743 (14 trades) | fail / fail |
| held to settlement, shared | 2 | -Rs 8,078 | -Rs 3,387 | -Rs 15,439 (30 trades) | fail / fail |
| held to settlement, tuned | 2 | -Rs 8,078 | Rs 17,145 | -Rs 7,847 (30 trades) | fail / fail |
| held to settlement, vix | 2 | -Rs 9,802 | Rs 15,188 | -Rs 22,767 (28 trades) | fail / fail |

Prices: stand-in, from the option estimator. Costs take 12% of the risk of a managed trade (2.3 times what the lab books) and 4% of one held to settlement. The average trade makes -0.14R managed and -0.03R settled.

## Sensex, Fin Nifty and Midcap Select as one book

- managed: fail, 2024 to 2026 -Rs 3,44,994 on 197 trades; failed: Chosen period against the later one, Concentration, Bootstrap, Slippage on every leg, Costs
- settled: fail, 2024 to 2026 Rs 59,394 on 179 trades; failed: Concentration, Bootstrap

## Size of the move, forecast from real prices (loss, lower is better)

| index | years | own history | shared | tuned | India VIX |
|---|---|---|---|---|---|
| NIFTY BANK | 2021-24 | 0.301 | 0.324 | 0.301 | 0.281 |
| NIFTY FIN SERVICE | 2021-24 | 0.288 | 0.312 | 0.288 | 0.278 |
| NIFTY MID SELECT | 2021-24 | 0.301 | 0.325 | 0.292 | 0.273 |
| NIFTY 50 | 2021-24 | 0.244 | 0.284 | 0.245 | 0.229 |
| NIFTY NEXT 50 | 2021-24 | 0.369 | 0.362 | 0.369 | 0.350 |
| SENSEX | 2021-24 | 0.241 | 0.281 | 0.242 | 0.227 |
| NIFTY BANK | 2025-26 | 0.324 | 0.326 | 0.324 | 0.348 |
| NIFTY FIN SERVICE | 2025-26 | 0.285 | 0.306 | 0.285 | 0.294 |
| NIFTY MID SELECT | 2025-26 | 0.388 | 0.300 | 0.377 | 0.341 |
| NIFTY 50 | 2025-26 | 0.255 | 0.285 | 0.255 | 0.275 |
| NIFTY NEXT 50 | 2025-26 | 0.304 | 0.312 | 0.304 | 0.387 |
| SENSEX | 2025-26 | 0.244 | 0.273 | 0.244 | 0.265 |
