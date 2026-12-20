# Laptop run 20261220-193749

- branch: laptop/run-all at 32fd5561285798968bd48a10958425cd7989d40c
- machine: MINGW64_NT-10.0-26300 3.6.3-7674c51e.x86_64, python 3.13.5
- jobs asked: pytests,chart,multiday,btst,rust (dry run: 0, quick: 0)

- pytests: passed
- chart: data pulled (267 markets), model run done (reports/chart_model, weights saved)
- multiday: trades exported, reviewer verdict: fail-verdict
- btst: report page FAILED in the run (KeyError 'p_mean': the rerun picked the two models' average, which predicted.parquet does not store); fixed in tools/run_btst_v2_lab.py first_slot, then the page, reviewer and rework were rerun by hand (laptop_results/btst_redo.log): page done; reviewer verdict: fail-verdict; rework verdict: fail
- chart: NSE index-weights snapshot empty (NSE refuses scripted requests to that API); bars unaffected
- rust: skipped (cargo not installed)
