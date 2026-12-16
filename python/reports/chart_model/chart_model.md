# Step 3: the shared chart model

Made 2026-12-16 from `/home/claude/chartdata`: 23,076 rows, 2008-04-28 to 2026-12-10.

Markets and rows: banknifty 4,599, ndx 4,683, nifty 4,567, nikkei 4,545, spx 4,682.

Splits: fit to 2021-12-21; early stopping 2022-01-01 to 2023-12-21; choose 2024 2024-01-01 to 2024-12-31; hold-out 2025 2025-01-01 to 2025-12-31; seen 2026 2026-01-01 to 2026-12-31.

Pretraining loss on 2022-23, every market (climatology 1.0): 0.977, 0.992, 0.974, 0.974, 0.971.

## Against the bar

- Forecast skill, choose 2024: pretrained + index heads +0.033, lightgbm, index alone +0.016: beats it.
- Forecast skill, hold-out 2025: pretrained + index heads +0.011, lightgbm, index alone +0.004: beats it.
- Forecast skill, seen 2026: pretrained + index heads +0.034, lightgbm, index alone +0.008: beats it.
- As a filter on the trend book, test 2025-26: -Rs 87,340 against -Rs 1,14,687: both lose to random skips. Reviewer: fail.
- As a filter on the short_vol book, test 2025-26: Rs 3,47,305 against Rs 3,79,339: does not beat it. Reviewer: fail.

## Skill against climatology

Skill is 1 minus the model's loss over climatology's loss, averaged over the risk targets (gap, next day's low and high, 5-day low and high, worst and best 5-day close, a 2-sigma day, tail losses and stops of the standard trade). Above 0 beats the past rates; the bar to beat is LightGBM on the index alone.

| model | choose 2024 nifty | choose 2024 banknifty | choose 2024 both | hold-out 2025 nifty | hold-out 2025 banknifty | hold-out 2025 both | seen 2026 nifty | seen 2026 banknifty | seen 2026 both |
|---|---|---|---|---|---|---|---|---|---|
| lightgbm, index alone | +0.020 | +0.012 | +0.016 | +0.011 | -0.004 | +0.004 | +0.013 | +0.002 | +0.008 |
| lightgbm, every market | +0.031 | +0.020 | +0.026 | +0.006 | +0.014 | +0.009 | +0.006 | +0.017 | +0.011 |
| network, index alone | -0.002 | -0.000 | -0.001 | +0.001 | +0.000 | +0.001 | -0.002 | +0.002 | +0.000 |
| pretrained, no fine-tune | +0.028 | +0.024 | +0.027 | +0.016 | +0.009 | +0.012 | +0.031 | +0.020 | +0.026 |
| pretrained + index heads | +0.037 | +0.028 | +0.033 | +0.014 | +0.008 | +0.011 | +0.037 | +0.028 | +0.034 |

5-95% bands on 2025-26 (pretrained + index heads; 90% is right): ret1 90%, dn5 92%, up5 88%, gap 86%, lo1 90%, hi1 88%, lo5 90%, hi5 86%.

Look-ahead check on skill (seed 0, 2025-26): as built +0.013, inputs one bar later +0.009.

## The trend book

Every day on each index: the standard trade in the 20-day trend's direction (stop 1 sigma, target 2 sigma, out after 5 sessions), skipping the days with the highest predicted chance of its stop. The trade manager's use: it needs the direction, which no model here predicts. Rs 2,500 a stop's worth, Rs 100 costs a trade. The skip share is chosen on 2024. Savings are what the skips saved beyond as many random skips.

| model | skip share | choose 2024 | hold-out 2025 | seen 2026 | test 2025-26 |
|---|---|---|---|---|---|
| lightgbm, index alone | 40% | Rs 1,19,542 | -Rs 71,626 | -Rs 43,061 | -Rs 1,14,687 |
| lightgbm, every market | 60% | Rs 1,23,695 | Rs 27,333 | -Rs 37,545 | -Rs 10,212 |
| network, index alone | 30% | Rs 52,630 | -Rs 43,967 | -Rs 46,278 | -Rs 90,245 |
| pretrained, no fine-tune | 60% | Rs 78,899 | -Rs 37,036 | -Rs 38,018 | -Rs 75,053 |
| pretrained + index heads | 50% | Rs 98,316 | -Rs 57,313 | -Rs 30,027 | -Rs 87,340 |

Test 2025-26, the whole book against the plan's baselines (the model skips 51%):

- no filter: -Rs 2,02,590, deepest fall -Rs 3,33,780
- random skips, same rate: -Rs 1,00,799
- random skips, 95th percentile: -Rs 3,102
- half size every day: -Rs 1,01,295, deepest fall -Rs 1,66,890
- chart model filter: -Rs 1,83,863, deepest fall -Rs 2,31,323

Reviewer evidence:

- Seeds (test savings): -Rs 74,769, -Rs 79,916, -Rs 96,272, -Rs 56,300, -Rs 1,63,504
- Shuffled labels (fresh index heads on the pretrained encoder, so this tests the heads and not the encoder, which learned from real labels), 20 runs: median -Rs 59,637, 95th percentile Rs 4,540
- Inputs one bar later (seed 0): -Rs 1,43,617 against -Rs 74,769 as built
- Nearby skip shares: -Rs 89,601, -Rs 92,473

### Reviewer: fail

- Choices against trades (pass): 487 test trades (at least 100 needed); 735 trades per tuned setting (735 trades, 1 settings; at least 20).
- Nearby settings (pass): chosen -Rs 87,340; 2 neighbours from -Rs 92,473 to -Rs 89,601.
- Chosen period against the later one (fail): 2024-01-01 to 2024-12-31 Rs 396 a trade, 2025-01-01 to 2026-12-31 -Rs 179 (it loses).
- Many tries against luck (fail): chosen -Rs 87,340 against the best of the same search on shuffled labels: 95th percentile Rs 4,540 over 20 runs.
- Seeds (fail): 5 seeds from -Rs 1,63,504 to -Rs 56,300 (spread Rs 1,07,203), median -Rs 79,916, against a result of -Rs 87,340 (each seed's own model; the chosen model averages all of them).
- Concentration (fail): total Rs 10,975; without the best 5 trades: -Rs 61,133, best month (2026-02): -Rs 51,481, best year (2024): -Rs 87,340.
- Bootstrap (fail): 10,000 resampled years of 261 trades: deepest fall -Rs 1,34,677 at the 5% end (median -Rs 66,250); the year's total -Rs 98,870 to Rs 1,06,895, below zero 48% of the time; acceptable fall Rs 25,000.
- Look-ahead (pass): as built -Rs 74,769, inputs one bar later -Rs 1,43,617.
- The 8 fill checks are not run: skipped trades have no fills.

## The short_vol book

Every day on each index: an option seller's range, strikes 2 daily sigmas from the close, losing a stop's worth for every sigma the farthest close of the next 5 sessions goes past a strike; skipping the days with the widest predicted 5-day range. The risk brain's use. Added after the trend result was seen; it adds no setting beyond the skip share. Rs 2,500 a stop's worth, Rs 100 costs a trade. The skip share is chosen on 2024. Savings are what the skips saved beyond as many random skips.

| model | skip share | choose 2024 | hold-out 2025 | seen 2026 | test 2025-26 |
|---|---|---|---|---|---|
| lightgbm, index alone | 30% | Rs 1,16,430 | Rs 1,21,132 | Rs 2,58,207 | Rs 3,79,339 |
| lightgbm, every market | 50% | Rs 2,26,270 | Rs 97,201 | Rs 2,24,038 | Rs 3,21,238 |
| network, index alone | 60% | Rs 1,88,598 | Rs 1,15,579 | Rs 2,34,493 | Rs 3,50,072 |
| pretrained, no fine-tune | 60% | Rs 1,99,253 | Rs 1,01,725 | Rs 2,27,452 | Rs 3,29,177 |
| pretrained + index heads | 60% | Rs 1,99,302 | Rs 1,07,350 | Rs 2,39,955 | Rs 3,47,305 |

Test 2025-26, the whole book against the plan's baselines (the model skips 64%):

- no filter: -Rs 1,34,341, deepest fall -Rs 2,01,663
- random skips, same rate: -Rs 50,700
- random skips, 95th percentile: Rs 32,618
- half size every day: -Rs 67,171, deepest fall -Rs 1,00,832
- chart model filter: Rs 2,73,257, deepest fall -Rs 47,615

Reviewer evidence:

- Seeds (test savings): Rs 3,38,476, Rs 3,22,455, Rs 3,65,106, Rs 3,31,771, Rs 3,41,325
- Shuffled labels (fresh index heads on the pretrained encoder, so this tests the heads and not the encoder, which learned from real labels), 20 runs: median Rs 20,837, 95th percentile Rs 2,86,552
- Inputs one bar later (seed 0): Rs 2,87,001 against Rs 3,38,476 as built
- Nearby skip shares: Rs 3,58,879

### Reviewer: fail

- Choices against trades (pass): 610 test trades (at least 100 needed); 908 trades per tuned setting (908 trades, 1 settings; at least 20).
- Nearby settings (pass): chosen Rs 3,47,305; 1 neighbours from Rs 3,58,879 to Rs 3,58,879.
- Chosen period against the later one (pass): 2024-01-01 to 2024-12-31 Rs 669 a trade, 2025-01-01 to 2026-12-31 Rs 569 (85% kept).
- Many tries against luck (pass): chosen Rs 3,47,305 against the best of the same search on shuffled labels: 95th percentile Rs 2,86,552 over 20 runs.
- Seeds (pass): 5 seeds from Rs 3,22,455 to Rs 3,65,106 (spread Rs 42,652), median Rs 3,38,476, against a result of Rs 3,47,305 (each seed's own model; the chosen model averages all of them).
- Concentration (pass): total Rs 5,46,607; without the best 5 trades: Rs 4,50,178, best month (2025-03): Rs 4,30,028, best year (2026): Rs 3,06,652.
- Bootstrap (fail): 10,000 resampled years of 313 trades: deepest fall -Rs 47,389 at the 5% end (median -Rs 27,324); the year's total Rs 83,950 to Rs 2,98,079, below zero 0% of the time; acceptable fall Rs 25,000.
- Look-ahead (pass): as built Rs 3,38,476, inputs one bar later Rs 2,87,001.
- The 8 fill checks are not run: skipped trades have no fills.

