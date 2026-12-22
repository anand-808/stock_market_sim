# The master manager against today's exits

Lines in use: {"tail_exit": 0.1, "tail_night": 0.08, "goal_run": 0.9}

**replayed sold trades, 2 lots**, changed 16% of trades

| rule | R a trade, choosing (today to rule) | R a trade, hold-out | net, hold-out (Rs) | worst 5%, hold-out (R) | plan's bar | reviewer: change / book |
|---|---|---|---|---|---|---|
| master | +0.163 to +0.192 | -0.089 to -0.054 | -1,113,742 to -551,430 | -5.07 to -4.98 | yes | fail / fail |
| late: master | +0.163 to +0.190 | -0.089 to -0.056 | -1,113,742 to -575,625 | -5.07 to -4.98 | | |
| only tail_exit | +0.163 to +0.171 | -0.089 to -0.084 | -1,113,742 to -997,685 | -5.07 to -5.0 | | |
| only tail_night | +0.163 to +0.175 | -0.089 to -0.089 | -1,113,742 to -1,023,954 | -5.07 to -5.0 | | |
| only goal_run | +0.163 to +0.180 | -0.089 to -0.054 | -1,113,742 to -626,238 | -5.07 to -5.05 | | |

Change by year, in R: {2021: 26.5, 2022: 37.3, 2023: -3.5, 2024: 39.1, 2025: 54.8, 2026: 26.5}

Failed checks: the change Nearby settings, Many tries against luck, Bootstrap; the book Chosen period against the later one, Bootstrap

**Profile 5's book**, changed 14% of trades

| rule | R a trade, choosing (today to rule) | R a trade, hold-out | net, hold-out (Rs) | worst 5%, hold-out (R) | plan's bar | reviewer: change / book |
|---|---|---|---|---|---|---|
| master | +0.280 to +0.293 | -0.053 to -0.038 | -38,609 to -23,013 | -7.87 to -7.87 | no | fail / fail |
| late: master | +0.280 to +0.298 | -0.053 to -0.039 | -38,609 to -26,409 | -7.87 to -7.87 | | |
| only tail_exit | +0.280 to +0.290 | -0.053 to -0.046 | -38,609 to -35,063 | -7.87 to -7.87 | | |
| only tail_night | +0.280 to +0.292 | -0.053 to -0.047 | -38,609 to -35,507 | -7.87 to -7.87 | | |
| only goal_run | +0.280 to +0.284 | -0.053 to -0.045 | -38,609 to -26,559 | -7.87 to -7.87 | | |

Change by year, in R: {2021: 0.2, 2022: -3.2, 2023: 3.1, 2024: 3.5, 2025: -0.7, 2026: 3.5}

Failed checks: the change Choices against trades, Nearby settings, Many tries against luck, Concentration, Bootstrap, Look-ahead; the book Chosen period against the later one, Bootstrap

**Profiles 2 and 4's book**, changed 17% of trades

| rule | R a trade, choosing (today to rule) | R a trade, hold-out | net, hold-out (Rs) | worst 5%, hold-out (R) | plan's bar | reviewer: change / book |
|---|---|---|---|---|---|---|
| master | +0.459 to +0.502 | -0.032 to -0.015 | -27,050 to -15,150 | -9.92 to -9.92 | yes | fail / fail |
| late: master | +0.459 to +0.507 | -0.032 to -0.016 | -27,050 to -18,258 | -9.92 to -9.92 | | |
| only tail_exit | +0.459 to +0.474 | -0.032 to -0.032 | -27,050 to -27,050 | -9.92 to -9.92 | | |
| only tail_night | +0.459 to +0.460 | -0.032 to -0.032 | -27,050 to -27,050 | -9.92 to -9.92 | | |
| only goal_run | +0.459 to +0.499 | -0.032 to -0.015 | -27,050 to -15,150 | -9.92 to -9.92 | | |

Change by year, in R: {2021: -0.8, 2023: 3.1, 2024: 3.0, 2025: 0.8, 2026: 1.3}

Failed checks: the change Choices against trades, Nearby settings, Many tries against luck, Concentration; the book Chosen period against the later one, Bootstrap
