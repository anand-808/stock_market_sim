# Bank Nifty plan (written 14 Dec 2026, 00:30 IST)

The user asked (13-14 Dec night): extend the platform to Bank Nifty, get new data, retrain or fine-tune
every model on Bank Nifty (Claude's choice which), use every MCP needed. Pace: planning only before
03:30 IST, heavy work after that, finished by the morning of 14 Dec. Progress goes in the
"Bank Nifty" section of ALGO_PROGRESS.md after each step.

## Ground rules

- Nifty keeps working exactly as today. Every change is "add an underlying", never "replace Nifty".
  Nifty models, profiles and live sims must give identical results before and after (check with the
  existing tests and one profile rerun).
- **Branch, no push, no deploy (user, 14 Dec 00:40):** all Bank Nifty work is committed on a new local
  branch `banknifty` (cut from main), never on main. Do not push it to GitHub and do not deploy it to the
  Oracle server; main, cloud-server and the server stay untouched. The user reviews and decides.
- Same gate as Nifty: a Bank Nifty model or book is used only if it passes walk-forward after costs.
  If nothing passes, say so; shadow books still run.
- Every training dataset saved to Downloads\optionselling_training_data\banknifty\<model> (user rule).
- Commit on `banknifty` after each phase (check `git status`/`git log` first: another session may share this checkout).
- Groww MCP is now connected too (`fetch_historical_candle_data`, option chains, Greeks): use it as a data source where Kite is missing.

## Bank Nifty facts that change the design

| | Nifty | Bank Nifty |
|---|---|---|
| Kite token | 256265 | 260105 (check in instruments) |
| Strike step | 50 | 100 |
| Lot | 65 now (75 desk default) | changed often: 25, 15, 30, 35, 30... take it per contract from the bhavcopy / instrument file, never a constant |
| Expiries | weekly + monthly | weekly until 13 Nov 2024, then monthly only (last Tuesday since Sep 2025; Wednesday/Thursday before) |
| Vol index | India VIX | no own index: use India VIX plus Bank Nifty's own ATM IV from the chains |

Monthly-only expiry is the big one: intraday and BTST trade a 2-6 week option, not a 0-6 day one, so
theta per day is small and the Nifty playbooks (expiry-day selling) don't carry over. Train on the
weekly era (to Nov 2024) and the monthly era separately and report both; only the monthly era counts
for the gate.

## Phase A - one "underlying" through the code (no new numbers)

1. `optionselling/underlyings.py`: a registry (`NIFTY`, `BANKNIFTY`) with name, index symbol, Kite
   token, strike step, lot-size lookup by date, expiry lookup from real contract lists, data paths,
   trained-model folder (`trained/` stays Nifty; `trained/banknifty/`).
2. Replace hardcodes found in the survey (top: history_days, strategies, training, webui, algo_auto
   LOT_SIZE=65, algo_risk lot 65, trade_lab LOT_SIZE, chart_data "NIFTY 50", feeds, fetch_nse_fo_bhavcopy,
   algo_live LOT, multiday_lab, option_estimator, oi_features, carry, minute_store, option_fetch,
   groww). Default argument = NIFTY so all callers stay the same.
3. Run the test suite; rerun one Nifty profile and compare numbers to the saved report. Commit.

## Phase B - data (MCP heavy, do slowly)

1. Daily: Bank Nifty daily bars 2008→today from Kite MCP (2,000 days a call) →
   `trained/banknifty/banknifty_vix_daily.csv` (with India VIX joined). Cross-check a few days
   against the NSE Historic MCP (`get_index_history`). If Kite needs a login, use NSE Historic for daily
   and ask the user to log in to Kite for minutes.
2. Minutes: Bank Nifty 1-minute from Jan 2015 via Kite MCP (60-day windows; big results land in the
   tool-results folder, merge with tools/merge_minute_history.py, generalised).
3. Daily option chains: the 739 F&O bhavcopy zips already in Downloads\nse_fo_bhavcopy hold BANKNIFTY
   too - filter, no new download. Fill gaps / extend back with tools/fetch_nse_fo_bhavcopy.py
   (multi-day strategy lab used chains since 2019: fetch 2019-2023 for Bank Nifty if Nifty's came from there).
4. Option minutes: expired Bank Nifty contracts the same way as Nifty (option_fetch.py /
   pull_option_minutes.py), last few months first.
5. Live quotes: check INDstocks/Groww/INDmoney give Bank Nifty spot + chain (INDmoney MCP
   `get_indian_stocks_option_chain`, NSE CM Live `cm_get_index_quote`).
6. Bank Nifty constituents (12 banks) daily from NSE Historic MCP: optional breadth feature,
   only if time is left (roadmap task 3 was Nifty 50 breadth).

## Phase C - models (retrain vs fine-tune)

Decision: the daily models (volatility, regime, fall, gap, premium, move, option_estimator, opening,
ranker) are small numpy/LightGBM fits: **retrain from scratch on Bank Nifty**, and also try one
**pooled fit (Nifty + Bank Nifty rows, an index flag, returns scaled by each index's vol)**; keep
whichever wins walk-forward. The PyTorch models: **fine-tune the Nifty weights on Bank Nifty**
(small learning rate, early stop) against a from-scratch fit; keep the better one. Always compare
against a shuffled placebo and average several seeds (lesson from OI features).

Order: volatility → regime → gap → fall (calibration widening from Bank Nifty's own replay) →
option_estimator → premium/move verdicts → opening → algo labs (intraday, BTST, multiday, ranker)
→ Profiles 1-5 rebuilt for Bank Nifty with year-wise results since 2021 (template reports/profiles).

## Phase D - desk and server

1. Underlying switch on the Models, Algo and Simulation pages; Models page shows Bank Nifty readings.
2. Live sims: Bank Nifty books beside the Nifty ones (separate ids, e.g. `bn-p1`...), same 30-second
   exit checks, separate 15:35 report lines. Measure memory first: the server has 1 GB.
3. No deploy. Measure the server memory cost locally instead and write it in the report, so the user can
   decide later whether the Bank Nifty books fit on the 1 GB server.
4. `tools/export_algo_training_data.py` for Bank Nifty; update memory notes and ALGO_PROGRESS.md.

## Deliverable for the morning

A report artifact (same template as the profile reports) with every Bank Nifty model's result vs
Nifty's, what passed, what didn't, and what runs live.

## Open questions for the user (ask, don't block)

- Lot size for Bank Nifty live paper books: current exchange lot (checked from the instrument list).
- Capital per Bank Nifty book: same Rs 2.5 lakh limits as Nifty, separate books (assumed).

## Progress

- 14 Dec 00:55: Bank Nifty chains extracted from the local bhavcopy zips:
  Downloads\optionselling_training_data\banknifty\premium\banknifty_fo_eod_2015_2023.csv (2.73M rows, 2015-01 to 2023-12-10)
  and banknifty_fo_eod.csv (0.84M rows, 2023-12-11 to 2026-12-12). Lot from UDiFF (Jul 2024 on): 15 -> 30 (new
  contracts from Nov 2024) -> 35 (Apr 2025) -> 30 (Oct 2025); current lot 30. Older rows carry no lot: use the
  NSE lot history (25 to Jun 2023, 15 from Jul 2023) unless the old files say otherwise.
  Daily bars 2007-09-17 to 2026-12-11 from Yahoo: ...\banknifty\banknifty_daily_yahoo.csv (backup; Kite is primary).
- 14 Dec 03:40-05:15: Phases A-C done (details and numbers in ALGO_PROGRESS.md, "Bank Nifty" section).
  Daily models retrained from scratch on Bank Nifty; labs run on estimated option prices; a Nifty-pretrained
  network was tried for BTST and lost to the network trained on Bank Nifty alone, so every Bank Nifty model is
  trained from scratch. Live models exported to trained/banknifty/algo_models (17 MB in memory).
- Phase D: one process = one index. `OPTIONSELLING_UNDERLYING=banknifty python -m optionselling.cli ui ...`
  started locally (scratch db, real orders off): the Models page shows Bank Nifty (spot, GARCH, HMM regime,
  fall, gap) and the Algo page builds its four profile books from trained/banknifty. The INDstocks feed follows
  the active index (NIDX 40000003, F&O symbol BANKNIFTY). No starter-rule playbook is exported for Bank Nifty
  (sources 0): nothing passed the gate. Not deployed, not pushed (user rule). Running it on the server would need
  a second service with its own db and port; left for the user to decide.
- 15 Dec: ported to the Rust desk on this branch (main's Rust-first layout merged in first; the study now lives in
  python/). `optionselling-rs --underlying banknifty ui` runs the desk on Bank Nifty; details in rust/README.md,
  "Bank Nifty". The Rust port also fixes three Bank Nifty slips of the Python desk: chart and algo minute bars
  used Nifty's index code, Groww orders defaulted to NIFTY, and history fetch was Nifty only. The multi-day stop
  floor is 50 points on Bank Nifty as the lab tested it (Python's live desk still had 25). Not deployed.
