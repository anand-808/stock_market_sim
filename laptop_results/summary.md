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
- newindices (queued after this run, from laptop/run-all be5601d..918cac6): Sensex, Fin Nifty, Midcap Select and Next 50: history, chains, models, ranker review and the four profiles' reviews (python/reports/new_indices/summary.md; model folders in laptop_results/new_indices). Ranker: sensex fail, finnifty fail, midcpnifty no picks (history too short for the walk-forward), niftynxt50 stood aside every day. Profiles 1-4: fail on finnifty, midcpnifty and niftynxt50; sensex has no labs (no BSE option chains). Two crashes fixed on the way (p_mean in the BTST and multi-day booking; combos as a count in the profile reviewer) and the profiles step rerun (laptop_results/new_indices_profiles_rerun.log).
