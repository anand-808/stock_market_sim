# The trade filter against taking every trade

Skip a trade when the worst 5% of overnight gaps would cost it more than the line, in R, worked out before the entry.

| filter | trades hit | beats random skips, to 2024 | beats random, 2025-26 |
|---|---|---|---|
| skip, night tail > 3R | 18% | 81% | not read |
| half size, night tail > 3R | 18% | 81% | not read |
| skip, night tail > 3.5R | 11% | 76% | not read |
| half size, night tail > 3.5R | 11% | 76% | not read |
| skip, night tail > 4R | 5% | 39% | not read |
| half size, night tail > 4R | 5% | 39% | not read |
| skip, night tail > 5R | 1% | 100% | 87% |
| half size, night tail > 5R | 1% | 100% | 87% |

**replayed sold trades, 2 lots**

| rule | R a trade, choosing (today to rule) | R a trade, hold-out | net, hold-out (Rs) | worst 5%, hold-out (R) | plan's bar | reviewer: change / book |
|---|---|---|---|---|---|---|
| skip, night tail > 5R | +0.163 to +0.168 | -0.089 to -0.065 | -1,113,742 to -806,340 | -5.07 to -4.37 | no | fail / fail |
| half size, night tail > 5R | +0.163 to +0.166 | -0.089 to -0.077 | -1,113,742 to -960,041 | -5.07 to -4.58 | no | fail / fail |

**Profile 5's book**

| rule | R a trade, choosing (today to rule) | R a trade, hold-out | net, hold-out (Rs) | worst 5%, hold-out (R) | plan's bar | reviewer: change / book |
|---|---|---|---|---|---|---|
| skip, night tail > 5R | +0.280 to +0.272 | -0.053 to -0.153 | -38,609 to -70,855 | -7.87 to -7.57 | no | fail / fail |
| half size, night tail > 5R | +0.280 to +0.276 | -0.053 to -0.103 | -38,609 to -54,732 | -7.87 to -7.61 | no | fail / fail |

**Profiles 2 and 4's book**

| rule | R a trade, choosing (today to rule) | R a trade, hold-out | net, hold-out (Rs) | worst 5%, hold-out (R) | plan's bar | reviewer: change / book |
|---|---|---|---|---|---|---|
| skip, night tail > 5R | +0.459 to +0.415 | -0.032 to -0.109 | -27,050 to -37,736 | -9.92 to -9.65 | no | fail / fail |
| half size, night tail > 5R | +0.459 to +0.437 | -0.032 to -0.071 | -27,050 to -32,393 | -9.92 to -9.65 | no | fail / fail |

R a trade counts a skipped trade as 0. Failed checks, the change on its own:

* skip, night tail > 5R: replayed sold trades, 2 lots: Nearby settings, Many tries against luck, Concentration, Bootstrap; Profile 5's book: Choices against trades, Chosen period against the later one, Many tries against luck, Concentration, Bootstrap, Slippage on every leg, Costs; Profiles 2 and 4's book: Choices against trades, Chosen period against the later one, Many tries against luck, Concentration, Bootstrap, Slippage on every leg, Costs
* half size, night tail > 5R: replayed sold trades, 2 lots: Nearby settings, Many tries against luck, Concentration, Bootstrap; Profile 5's book: Choices against trades, Chosen period against the later one, Many tries against luck, Concentration, Bootstrap, Slippage on every leg, Costs; Profiles 2 and 4's book: Choices against trades, Chosen period against the later one, Many tries against luck, Concentration, Slippage on every leg, Costs
