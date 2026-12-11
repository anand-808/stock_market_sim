# Feature checklist

Every feature the desk has today, with the command to try it and what you should see.
Tick each box when you have tried it, and write what you want changed under **Notes**.

All commands run from the project folder. On your laptop, start them with `.venv/bin/python`.
Below they are written as `python` for short:

```bash
python -m optionselling.cli <command>
```

**Synthetic** means the feature makes its own fake market, so it needs no broker login and works any time.
**Needs data** means it reads a database of logged snapshots (`--db data/desk.db`).
**Needs broker** means it needs your INDstocks or Groww login and market hours.

Status: every command below was run on synthetic data on 10 Dec 2026, and all of them finished without
errors. The tests: 448 pass. The 4 `move` tests need scikit-learn, which `pyproject.toml` does not list.

---

## A. Market data

### A1. Data logger — Synthetic / Needs broker
- [ ] Synthetic: `collect --feed synthetic --once --db data/test.db` → prints `snapshot id: 1`
- [ ] Live: run `collect` with your broker feed during market hours, and leave it running
- Notes:

### A2. Replay a past minute — Needs data
- [ ] `replay --db data/test.db --at 2026-12-10T11:00` → the option chain as it was at that minute
- Notes:

### A3. Coverage gaps — Needs data
- [ ] `gaps --db data/test.db --start 2026-12-01 --end 2026-12-10` → missing stretches for each trading day
- Notes:

### A4. Event calendar — Needs data
- [ ] `add-event --day 2026-12-05 --category rbi --title "Policy" --importance 3` → `event stored`
- Notes:

### A5. Global cues and the opening gap — Needs data
- [ ] `add-cue --day 2026-12-10 --name gift_nifty --value 24120` → `cue stored`
- [ ] `session-gap --day 2026-12-10` → the gap from the previous close to this open
  (It printed `null` here, because the test database had no previous close.)
- Notes:

### A6. Importing history — Needs files
- [ ] `import-bars --csv history.csv` (NSE daily bars, optional `--vix-csv`)
- [ ] `import-chain --csv eod.csv` (NSE end-of-day option chain)
- [ ] `import-news --file headlines.csv`
- Notes:

### A7. Watchdog — Needs data
- [ ] `watchdog --db data/desk.db --once` → `OK: snapshots are arriving`, or a problem with exit code 1
- [ ] Stop the logger during market hours for over 10 minutes → a Telegram alert in the "feed" category
- Notes:

---

## B. Pricing and analysis

### B1. Full demo (pricing, strategies, analyzer) — Synthetic
- [ ] `demo` → a priced chain, the analyzer summary, strategy payoffs and a sample trade journal
- Notes:

### B2. Volatility forecast (step 6) — Synthetic
- [ ] `volatility` → the forecast models scored against a baseline, and whether IV is above or below the forecast
- Notes:

### B3. Fall study (step 7) — Synthetic
- [ ] `fall-study --days 400` → how volatility and VIX behave after falls, by period, and whether that is stable
- Notes:

### B4. Regime model (step 8) — Synthetic
- [ ] `regime --days 200` → calm, trending or stressed, the model against the simple rules
- Notes:

### B5. Premium model (step 9) — Synthetic
- [ ] `premium-model --days 300` → IV change predictions against "no change", by regime and days to expiry
- Notes:

### B6. Opening-price model (v11) — Synthetic / Needs data
- [ ] `opening case` → 7 predictions, mean error 7.1 against 12.4 for the previous close, 7 of 7 inside the band
- [ ] Before 9:15: `opening predict --open-date D --fut-preopen F`
- [ ] After the open: `opening score`, then `opening runs`
- Notes:

### B7. Move signals — Synthetic
- [ ] `move-signals --days 200` → whether a model predicts the day's move better than a baseline
- Notes:

---

## C. Strategies and decisions

### C1. Strategy library — Synthetic (on the desk)
- [ ] Selling: short straddle, short strangle, iron condor, iron butterfly, bull put spread, bear call spread
- [ ] Buying: long call, long put, long straddle, long strangle
- [ ] Custom strategy typed in leg by leg, on the desk
- [ ] Holding styles: intraday, BTST, swing
- Notes:

### C2. Trade evaluator, "should I take this?" (step 11) — Synthetic
- [ ] `evaluate --strategy short_strangle` → a pass or fail line for each check, and the reasons
- Notes:

### C3. Strategy picker (step 12) — Synthetic
- [ ] `pick` → ranked candidates for the current situation, selling and buying
- [ ] `pick-test` → choosing by regime against always trading one fixed strategy
- Notes:

### C4. Exit manager (step 13) — Synthetic
- [ ] `exit-test` → the exit manager against a fixed stop-loss and target, with the exit reasons
- [ ] On the desk: what to do at a wall (exit, tighten SL, off) and at an event (tighten SL, exit, suggest hedge)
- Notes:

### C5. Overnight plan (step 14) — Synthetic
- [ ] `overnight` → hold, hedge or exit for each open trade, with the reasons
- [ ] `overnight-test --worlds 2` → overnight losses with and without the plan
- Notes:

### C6. Carry rule — Synthetic
- [ ] `carry-test --days 60` → the carry rule against buying at every close
- Notes:

### C7. News signal (step 15) — Needs data
- [ ] `add-news --headline "Shares slide as oil shock hits"` → topic, importance and sentiment
- [ ] `news` → recent headlines and the calendar outlook
- [ ] `news-test --worlds 2` → losses on event days with and without the news pause
- Notes:

### C8. Buyer edge check (step 22) — Synthetic
- [ ] `edge` → whether premium is rich or cheap for each strike, with a suggestion
- [ ] `buyer-test --worlds 1` → the buyer's exit rules against a fixed SL and target
- Notes:

---

## D. Automatic trade generator (step 16)

### D1. Proposals (stage A) — Synthetic
- [ ] `generate` → trades that passed, ranked, with expected value, chance of profit and size
- [ ] `generate --rejected` → also the trades it turned down, and why
- Notes:

### D2. Paper trading on its own (stage B) — Synthetic / Needs broker
- [ ] `paper --feed synthetic --db data/paper.db --once`
- [ ] `generator-test --days 20` → paper results against the backtest
- [ ] On the desk: kill switch, daily loss limit, sizing by volatility or by a fixed fraction
- Notes:

---

## E. Testing on history

### E1. Backtest (step 10) — Synthetic
- [ ] `backtest --days 20` → results by regime, costs included, with exit reasons and drawdown
- Notes:

### E2. Simulator — Synthetic
- [ ] `sim-demo` → places, tracks and exits selling and buying trades on a fake market
- [ ] On the desk: the Simulation tab
- Notes:

### E3. Trade review — Needs data
- [ ] `review-trades --db data/desk.db` → stored trades checked again against how they ended
- Notes:

### E4. Wall study — Needs data
- [ ] `study --start 2026-12-01 --end 2026-12-31` → the first test of wall distance against a baseline band
- Notes:

---

## F. The desk (web page)

Start it on the laptop alone with `ui --port 8765 --db data/desk.db`, or for the phone with `./start_desk.sh`.

- [ ] F1. Login page; a lockout after too many wrong tries
- [ ] F2. Synthetic market tab
- [ ] F3. Live market tab: Save & Connect with INDstocks (needs broker)
- [ ] F4. History tab: play a day, the slider, day labels (Recorded / Fetched / Demo)
- [ ] F4a. History: the calendar (right of the day tabs) opens a stored day at once, fetches any other (e.g. 15 Dec 2017 → NSE closing chain only, availability line shown); the tab row scrolls
- [ ] F4b. History: fetch a recent day with INDstocks connected → full 5-minute replay (needs broker)
- [ ] F4c. History: the last 5 trading days stay and roll forward; a fetched older day is gone the next day unless kept; Keep, Stop keeping, Delete day
- [ ] F4d. Index box: Prev close / Open / High / Low / Close in History (Nifty, the day's figures) and Live (open from 09:15, close after 15:30; needs broker)
- [ ] F4f. Strategies: 61 strategies in the gallery with payoff pictures, light and dark; picking a tile builds it
- [ ] F4g. Strategies: Suggest the best 3 shows three ranked cards with reasons; Use this selects one; the ranking follows refreshes
- [ ] F4h. Strategies: Suggest the best 3 says "Ranked by a model trained on Nifty history" and shows "History model +x%" on the core credit trades (live Nifty history only)
- [ ] F4e. Simulation tab: the same Nifty 50 / Bank Nifty / Sensex box above the what-if panel, live with a broker
- [ ] F5. Simulation tab
- [ ] F6. Groww Orders tab: margins, positions, the margin check; orders stay off unless the desk was started with `--allow-live-orders` (needs broker)
- [ ] F7. Chain view: Prices and Greeks
- [ ] F8. Auto step: leave it running with no page open, then come back to "While you were away"
- [ ] F9. On the phone through Tailscale
- Notes:

---

## G. Notifications and phone

- [ ] G1. `telegram-setup` (on your laptop only; paste the token at the hidden prompt)
- [ ] G2. `telegram-test` → a message from your bot
- [ ] G3. Turning alert categories on and off: trades, alerts, news, generator, limits, login, feed, sl_moves, overnight
- [ ] G4. Phone copy on Cloudflare: `./deploy_phone.sh` (read-only, no Telegram)
- Notes:

---

## Small issues found while checking

- [ ] Some messages say "trade" where they mean "run": `telegram-test` prints
  `Telegram is not set up; trade: python -m optionselling.cli telegram-setup`, and `telegram-setup` says
  "Trade this again" (`optionselling/cli.py` lines 1383 and 1407).
- [ ] "switch to an debit spread" should be "a debit spread" (`optionselling/edge.py` lines 14 and 176).
- [ ] scikit-learn is needed by `move.py` but is not in `pyproject.toml`, so the 4 `move` tests fail on a fresh install.
- [ ] `tests/test_background.py` failed once (149 steps instead of 150) and passed on the next run: a flaky, timing-dependent test.
