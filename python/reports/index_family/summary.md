# One model for the index family against the 21 Dec run

Test period 10 Aug to 11 Dec 2026, chosen on 1 Jan 2025 to 7 Aug 2026, Rs 2.5 lakh an index, 2% at risk a trade.
Lab costs are what the 21 Dec run booked; quoted costs add the live bid-ask spread of 22 Dec 2026 on every leg.

## SENSEX

| version | trades (test) | net (test) | net (choosing) | net 2024 to 2026 | reviewer |
|---|---|---|---|---|---|
| managed trades, alone | 12 | -Rs 40,402 | Rs 1,15,436 | Rs 87,576 (56 trades) | fail / fail |
| managed trades, shared | 7 | -Rs 4,947 | Rs 10,118 | Rs 49,299 (31 trades) | fail / fail |
| managed trades, tuned | 21 | -Rs 38,255 | -Rs 16,628 | -Rs 1,04,400 (85 trades) | fail / fail |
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
| managed trades, shared | 1 | -Rs 7,843 | Rs 0 | -Rs 77,305 (20 trades) | fail / fail |
| managed trades, tuned | 7 | -Rs 33,378 | -Rs 58,081 | -Rs 1,57,511 (37 trades) | fail / fail |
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
| managed trades, shared | 4 | Rs 327 | Rs 35,759 | -Rs 3,832 (34 trades) | fail / fail |
| managed trades, tuned | 7 | -Rs 8,768 | Rs 19,012 | -Rs 70,710 (61 trades) | fail / fail |
| held to settlement, alone | 3 | -Rs 13,950 | Rs 11,899 | Rs 27,116 (34 trades) | fail / fail |
| held to settlement, shared | 2 | -Rs 451 | Rs 17,371 | Rs 39,121 (21 trades) | fail / fail |
| held to settlement, tuned | 3 | -Rs 14,255 | Rs 11,899 | Rs 26,811 (34 trades) | fail / fail |
| held to settlement, vix | 3 | -Rs 14,255 | Rs 27,043 | Rs 43,986 (34 trades) | fail / fail |

Prices: stand-in, from the option estimator. Costs take 15% of the risk of a managed trade (2.5 times what the lab books) and 6% of one held to settlement. The average trade makes -0.18R managed and -0.04R settled.

## NIFTY 50

| version | trades (test) | net (test) | net (choosing) | net 2024 to 2026 | reviewer |
|---|---|---|---|---|---|
| managed trades, alone | 7 | -Rs 11,787 | Rs 52,020 | Rs 72,931 (92 trades) | fail / fail |
| managed trades, shared | 9 | Rs 31,306 | Rs 13,727 | Rs 75,749 (72 trades) | fail / fail |
| managed trades, tuned | 20 | -Rs 22,714 | Rs 117 | -Rs 28,035 (147 trades) | fail / fail |
| held to settlement, alone | 9 | Rs 34,992 | Rs 44,784 | Rs 29,356 (112 trades) | fail / fail |
| held to settlement, shared | 12 | Rs 24,583 | Rs 54,904 | Rs 1,27,121 (115 trades) | fail / fail |
| held to settlement, tuned | 9 | Rs 34,992 | Rs 44,784 | Rs 26,176 (113 trades) | fail / fail |
| held to settlement, vix | 13 | Rs 20,335 | Rs 53,212 | Rs 1,28,387 (120 trades) | fail / fail |

Prices: stand-in, from the option estimator. Costs take 8% of the risk of a managed trade (1.8 times what the lab books) and 4% of one held to settlement. The average trade makes -0.14R managed and +0.00R settled.

## NIFTY BANK

| version | trades (test) | net (test) | net (choosing) | net 2024 to 2026 | reviewer |
|---|---|---|---|---|---|
| managed trades, alone | 7 | -Rs 9,056 | Rs 6,480 | -Rs 2,576 (34 trades) | fail / fail |
| managed trades, shared | 4 | -Rs 8,420 | -Rs 28,580 | -Rs 79,753 (43 trades) | fail / fail |
| managed trades, tuned | 8 | -Rs 17,670 | -Rs 17,490 | -Rs 94,071 (59 trades) | fail / fail |
| held to settlement, alone | 2 | -Rs 8,078 | Rs 17,145 | -Rs 24,743 (14 trades) | fail / fail |
| held to settlement, shared | 2 | -Rs 8,078 | -Rs 3,387 | -Rs 15,439 (30 trades) | fail / fail |
| held to settlement, tuned | 2 | -Rs 8,078 | Rs 17,145 | -Rs 7,847 (30 trades) | fail / fail |
| held to settlement, vix | 2 | -Rs 9,802 | Rs 15,188 | -Rs 22,767 (28 trades) | fail / fail |

Prices: stand-in, from the option estimator. Costs take 12% of the risk of a managed trade (2.3 times what the lab books) and 4% of one held to settlement. The average trade makes -0.14R managed and -0.03R settled.

## NIFTY NEXT 50

Left out of trading: most strikes near the money had no buyer or seller on 22 Dec 2026. Every 21 Dec profile failed the reviewer too.

## Sensex, Fin Nifty and Midcap Select as one book

- managed: fail, 2024 to 2026 -Rs 3,32,620 on 183 trades; failed: Chosen period against the later one, Concentration, Bootstrap, Slippage on every leg, Costs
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
