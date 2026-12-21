# Why the chart model failed as a trade filter, and the fix tried (21 Dec 2026)

Made by `python tools/run_chart_filter_check.py --data <folder>` on the repo's own Nifty, Bank Nifty and India VIX
history (`market_data.import_repo`), so it runs in the cloud without the laptop's 267-market folder or PyTorch.
Nothing here changes the desk, a profile or a trade. Profiles 1 to 6 trade as before.

**Verdict: no filter passes the reviewer yet.** The trend filter cannot work as built; the short_vol filter is
close, but only the bootstrap stands in the way, and that check cannot be judged fairly on the proxy book.

## The pretrained model reproduces here

The desk's numpy copy of the model (trained/algo_models/chart.npz) on this data: short_vol test 2025-26
Rs 3,84,921 (Dec 20 run Rs 3,59,697), trend -Rs 1,10,372 (run -Rs 1,47,437). The gap is the missing index volume
and 8 fewer days; close enough to reason from.

## Trend book: nothing to filter

- The trade itself loses: -Rs 212 a trade on 2025-26 (-Rs 426 on 2024), with its stop hit 60% of the time.
- The model's predicted stop chance barely tracks the real stops: correlation 0.04 on 2025-26, and 0.05 with the
  trade's result. Stops of a 1-sigma trend trade depend on direction, which no model here predicts.
- LightGBM on the same book also fails (-Rs 8,094 on test, seeds from -Rs 1,14,687 to Rs 2,958).
- So no fix was tried on this book: tuning it further would only fit noise. The master trade manager needs a
  direction or exit signal that passes on its own first; nothing built so far has one.

## Short_vol book: one check short

The fix chosen before any result was read: score the same book with the plan's bar, LightGBM on the index alone,
because it retrains here as often as the reviewer's evidence needs (5 seeds, 20 shuffled-label runs, every seed
again with inputs one bar older). The reviewer was run unchanged.

| check | pretrained (Dec 20) | LightGBM, index alone (today) |
|---|---|---|
| test 2025-26 savings beyond random skips | Rs 3,59,697 | Rs 3,60,001 |
| chosen period against later | warn (63% kept) | pass (118% kept) |
| many tries against luck (shuffled 95th pct) | pass (Rs 1,66,774) | pass (Rs 66,825) |
| seeds | pass | pass (Rs 3,00,539 to Rs 3,89,764) |
| concentration | pass | warn |
| look-ahead (seed 0) | fail | pass |
| bootstrap, 5% deepest fall vs Rs 15,000 (your limit) | fail (-Rs 25,497) | fail (-Rs 34,850) |
| verdict | fail | fail |

Why these two checks are not settled by more tuning:

- **Look-ahead is a coin flip here.** With every LightGBM seed rerun on inputs one bar older, the older inputs did
  better in 3 of 5 seeds (as built / older: 3.79L/3.28L, 3.64L/3.85L, 3.07L/3.18L, 3.90L/3.59L, 3.01L/3.10L). A
  5-day range forecast leans on slow inputs (recent volatility, VIX), so a day's delay changes little and one
  seed's comparison is noise. The LightGBM pass is luck of seed 0; the pretrained fail is the same noise.
- **The bootstrap fall is in made-up rupees.** The proxy stakes Rs 2,500 for every sigma past a strike, on both
  indexes every day. The fall scales with that stake, so halving it would "pass" without changing the model. With
  5-day blocks (the book holds 5 sessions, so neighbouring skips share days) the fall is deeper: -Rs 73,184 at the
  5% end. The honest test is the real option book at its real size, against a limit Anand sets.
- 2025-26 were already printed for both models on Dec 20, so neither has a clean hold-out left.

## With your daily limit (Rs 15,000, set 21 Dec)

The reviewer was rerun with Rs 15,000 in place of the Rs 25,000 stand-in: the short_vol filter still fails only the
bootstrap (-Rs 34,850), now by more. The bootstrap measures a year's deepest fall, not one day's loss, so a daily
limit is a stricter bar than it was built for. Read as a daily limit on the proxy book (2025-26, both indexes, the
made-up Rs 2,500 stake): without the filter, 20 entry days lost more than Rs 15,000 (worst -Rs 37,133 on 17 Mar
2025); with the LightGBM filter, 2 days did (worst -Rs 22,117 on 27 Feb 2026).

## What would let a filter pass

1. A month or year fall limit for the bootstrap to judge (the daily Rs 15,000 is now in; it is a different measure).
2. Judge the filter on real trades, not the index proxy: Profile 6 and the advice log on profiles 1 to 6 are
   collecting exactly that from live paper days. About 100 skipped trades (a few months at the current rate) is
   the reviewer's minimum.
3. A decision on the look-ahead check: keep one seed's comparison, or judge it on all seeds (fail only if older
   inputs win in most seeds). That changes the gate, so it is Anand's call, not made here.

Files: `chart_filter_check.json` (all numbers), `lightgbm_short_vol_review.{md,json}`,
`lightgbm_trend_review.{md,json}`.
