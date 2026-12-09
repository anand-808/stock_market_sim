# optionselling_sprint1 v7: changes on top of v6

Base: optionselling_sprint1_v6.zip. Only changed and added files are in this archive, at their project
paths. Roadmap: step 20's done-when is now checked on real daily history; 21 of 24 done. Steps 17 and
18 are left for a later plan.

## Step 20: exit rules on real history
- harness.py
  - `bar_history(bars, ...)`: snapshots built from real daily bars.
    - The spot opens at each day's open, touches the low and the high (the low first on an up day,
      the high first on a down day) and ends at the close.
    - The path in between is a Brownian bridge sized from the day's high-low range (`noise` scales
      it), drawn with `seed`, and kept inside the range. Different seeds give different worlds over
      the same days.
    - The chain is priced at the real closing VIX, moved through the session from the previous
      close. Days without a VIX close keep the previous one.
    - Option prices come from the synthetic IV smile. This tests the rules on real moves and real
      VIX levels, not on real intraday quotes.
  - `compare_exit_rules(worlds, ...)`: the step 20 rule set against `fixed_buyer_rules()` for
    long call and long put, intraday (entry 10:00) and BTST (entry 15:10), in each
    world.
    - Reports mean expectancy, mean total, win rate, mean drawdown and exit reasons per holding
      type, plus each world and strategy case with its walk-forward folds. The final period stays
      untouched unless revealed.
    - The rule set beats the baseline when its mean expectancy is higher, it wins in at least two
      thirds of the cases, and its mean drawdown is no worse. When it does not, the report says which
      of these failed.
- telemetry.py: the daily bar importer reads common exported files as they are.
  - Dates such as "05 Jan 2026" (and the full month name) are accepted.
  - Files saved with a BOM (byte mark at the start) are read correctly.
  - Headers are matched without regard to case or spaces, and "Date" is taken as the day, so no
    column map is needed for the usual files.
  - Numbers with thousands separators are read.
  - `import_nse_vix(store, path, columns)`: closing VIX per day from a separate file, written into
    the bars already stored. Returns (bars updated, days with no bar). `TelemetryStore.set_vix_close()`
    does the write.
  - The end-of-day chain importer also reads files with a BOM.

## Done-when result
- Part 1 (every rule firing in tests on a long call and an bull call spread) was already covered by
  tests/test_buyer.py, one test per rule.
- Part 2 was trade on 247 real daily bars (2025-11-20 to 2026-11-18) with their closing VIX, imported from
  the two daily CSVs in Downloads. The paths are drawn at noise 1.0, with 3 worlds (seeds 7, 8 and 9),
  for long call and long put: 6 cases per holding type.

  | Holding type | Rule set | Mean expectancy | Cases won | Mean drawdown | Verdict |
  |---|---|---|---|---|---|
  | Intraday | Step 20, time stop 60 minutes | 65 | 2 of 6 | 67,447 | does not beat |
  | Intraday | Fixed SL and target | 173 | | 66,342 | |
  | Intraday | Step 20, time stop 120 minutes | 879 | 6 of 6 | 41,313 | beats |
  | BTST | Step 20 | -488 | 2 of 6 | 141,792 | does not beat |
  | BTST | Fixed SL and target | -329 | | 143,895 | |

- Intraday, the time stop exits 1,046 of 1,470 trades at 60 minutes. Most of them are exited
  before the move has had time to come, so the win rate drops to 20%. At 120 minutes it exits 646,
  the trail does more of the work, and the rule set beats the fixed SL and target in every case.
- An earlier check of each rule on its own (seeds 7, 11 and 13) gave the same picture. With no time
  stop or with 120 minutes, the rule set was well ahead of the fixed one. Without booking half at 1R
  it was worse. The trail made little difference on its own.
- Both rule sets are negative on BTST trades over this year. Step 20 wins more often (57% against 42%)
  but gives up more per trade, mostly through theta exits (704 of 1,465 trades).
- Daily bars cannot settle this alone, because the step 20 rules act within the day and these paths
  are drawn. The real confirmation is `buyer-test --captures` on intraday snapshots from the
  collector.

## Decision for you
The design gives 45 to 60 minutes for the intraday time stop. On these paths 60 minutes is the rule
that turns the result negative. The defaults are unchanged. Options: keep 60, move to 120, or turn it
off for intraday trades. `buyer-test --time-stop N` trades any value (0 turns it off).

## CLI
- `import-bars`: `--vix-csv` (with optional `--vix-columns`) merges closing VIX into the stored bars.
  `--csv` and `--vix-csv` can be given together or on their own.
- `buyer-test`: the step 20 done-when report.
  - `--db` with imported daily bars (`--start`, `--end`), drawn into `--worlds` paths (`--seed`,
    `--noise`, `--interval`).
  - `--db --captures --start --end`: stored intraday snapshots instead of drawn paths. This is
    the real confirmation once the collector has logged enough sessions.
  - Without `--db`: synthetic daily bars (`--days`).
  - `--time-stop N` (0 = off), `--holding-types intraday btst`, `--detail` for each case and
    fold, `--reveal-final`.

## Tests
- tests/test_harness.py: drawn paths touch each bar's open, low, high and close in the right sequence
  and carry the closing VIX; the comparison report, its folds and its verdict rules.
- tests/test_telemetry.py: importer with a BOM, spaced headers, "05 Jan 2026" dates,
  thousands separators, and the VIX merge.
- tests/test_buyer.py: `import-bars --vix-csv` and `buyer-test` on imported bars, synthetic bars
  and stored captures.
- v6: 415 passed, 8 skipped. v7 (this delivery): 420 passed, 8 skipped.
