# optionselling_sprint1 v5: changes on top of v4

Base: optionselling_sprint1_v4.zip. Only changed and added files are in this archive, at their project
paths. Roadmap: steps 7 and 9 added, 20 of 24 done (open: 16, 17, 18; step 20's done-when still needs
real history).

## Step 7: fall-response study
- optionselling/fall_response.py (new). Built from daily bars: stored NSE bars or our own closes.
  - For every session it records:
    - the close-to-close move;
    - the regime at the previous close;
    - the next session's VIX change;
    - realized volatility over the next 1 to 5 sessions, as a multiple of the 20 sessions before.
  - Event study: quantiles by fall band (0.5-1%, 1-2%, 2-3%, 3%+) and by regime, next to the
    sessions that did not fall.
  - Quantile regression: location and scale both linear in the fall size, fitted per regime, so
    quantiles exist for any fall size.
  - `FallResponseTable.lookup(move_pct, regime)` reads the band cell first when it holds
    enough falls, then the regime's regression, then the pooled band and the pooled regression.
  - Saved and loaded as JSON.
- evaluator.py: `fall_table=`, and `fall_rules=` taking a `FallRules`. When today's spot is down at
  least 0.5% from the last close:
  - a "Fall response" check is added. Open-risk selling fails when volatility usually trades 1.6x or
    more over the holding window. Defined risk gets a warning. Buyers are told when the usual
    reaction suits them.
  - bootstrapped moves are widened by the usual multiple. The garch method is left as
    it is, since it already reacts to falls.
- exits.py: `ExitManager(..., fall_table=, fall_rules=)`, off unless a table is given. A fall
  tightens the SL once when the next session's volatility or VIX usually rises, and exits at a
  high multiple. Previous closes are the last spot seen on earlier days, or `note_close()`.
- desk.py: the evaluation reads a table built from the desk's daily bars (cached), so the check shows
  in the UI after a fall.
- Done-when, results stable across periods, on 1500 synthetic sessions split into 3 periods:
  - per percent of fall: next-session VIX +1.17 / +1.06 / +1.04 points (pooled +1.09, se 0.05);
  - 1-session volatility (log multiple): +0.24 / +0.14 / +0.18;
  - 5-session volatility (log multiple): +0.15 / +0.11 / +0.14;
  - verdict: stable.
- Control: a history whose reaction stops half way is reported as not stable (3 of 3 seeds).

## Step 9: premium model upgrade
- optionselling/premium_model.py (new).
  - The aim is each option's IV change to the next close (or `ahead` sessions), not the raw premium. The
    premium follows through the pricing engine.
  - One row per session close, expiry and outer option within 2 standard moves.
  - Options priced under 2 points, or with under a day left, are left out: their IV is mostly rounding
    noise.
  - Features: VIX and its change, forecast volatility to expiry, the IV gap against it (option and
    atm), regime, days to expiry, moneyness, IV against the IV smile, value against the
    curve's fair value, OI and PCR changes, analyzer outputs (call wall and trough, objective
    extremum, queue imbalance, curve asymmetry), and the spot's 1 and 5 session moves.
  - `StagedTrees`: a sequential lightGBM written with numpy only, so there is no new dependency.
    It uses binned splits with a branch for missing values, shrinkage, row subsampling, early stopping
    on the latest rows, and JSON storage.
  - `PremiumModel`: fit, predict, `predict_chain`, `predict_legs`, save and load.
  - `walk_forward_validation()`:
    - expanding-window refits; no training aim overlaps a test block;
    - error against "no change", overall, by regime, by days to expiry and per block of 20 sessions;
    - also the premium error once the spot move is known.
  - "Consistently" means all of:
    - ahead in at least 65% of blocks;
    - a t-statistic over blocks of at least 2;
    - still ahead once the best 20% of blocks are left out.
  - `synthetic_iv_history()`: one capture per close, with learnable IV dynamics:
    - a markup over forecast volatility that fades;
    - a reaction to falls that is only half priced at the close;
    - a expiry slope that rolls with days to expiry;
    - option slippages that fade.
    `learnable=False` is the control with nothing to learn.
- evaluator.py: `premium_model=` adds a "Premium model" check: the predicted IV change times
  vega, with the spot unchanged. For buyers it warns at 3% of the premium paid and
  fails at 8%: a premium that is expected to fall is a reason not to buy.
- Done-when: 500 synthetic sessions, 17 blocks:
  - squared error 19.5% below no change;
  - ahead in 17 of 17 blocks, t = 7.9;
  - 16.8% without the best blocks;
  - premium error once the spot move is known 9.4% lower;
  - every regime and every days-to-expiry bucket ahead.
- Control (nothing to learn): -1.8%, not consistent.
- Seeds 5 to 7 at 260 sessions pass and their controls fail. Seed 8 at that short length missed only
  on the t-statistic.

## CLI
- `fall-study`: the table by band and regime, slopes, stability by period, `--move` lookup, `--save`.
- `premium-model`: validation report, `--control`, `--save` (fits on all rows).
- `evaluate --fall-table --premium-model --move`.
- `exit-test --fall-table`.

## Tests
- Added: tests/test_fall_response.py and tests/test_premium_model.py.
- Changed: tests/test_desk.py, with the fall check in the desk evaluation.
- v4: 376 passed, 8 skipped. v5 (this delivery): 397 passed, 8 skipped.
