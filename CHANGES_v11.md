# optionselling v11: the "Now" steps of the tech stack design (draft v1, section 14)

## Real orders off by default (design §10)
- The desk sends nothing to Groww's order endpoints unless it was started with
  `ui --allow-live-orders`. It prints which way it is on startup.
- Even then, every order request (`place_order`, `place_basket`, `modify_order`, `cancel_order`,
  `square_off`) must carry `"confirm": true`, which the page sends only after you confirm.
  Modify and Cancel now ask for confirmation as well.
- Reading the account (margins, orders, positions) and the margin preview still work when orders are off.
- `GET /data/groww` reports `status.live_orders`. When it is off, the page says so in the Groww
  tab, and the order window shows the margin check without its Place button.

## Secrets outside the project folder (design §10)
- New `optionselling/private_files.py`. Broker settings live in `~/.config/optionselling/brokers/`
  (or `$OPTIONSELLING_SECRETS_DIR/brokers/`), one file per desk database, readable by you only:
  `data/desk.db` uses `brokers/desk.broker.json` (INDstocks) and `brokers/desk.groww.json` (Groww).
- Files that older versions kept in `data/` are moved there the first time they are needed, and the old copy is deleted.
- `deploy_phone.sh` keeps `deploy.env`, `relay_key` and `phone-setup.png` in
  `~/.config/optionselling/deploy/`, and moves old copies out of the project folder.
- `settings_examples/` shows the shape of every private file, with empty values.
- Tests write broker settings to their own temporary folder (`tests/conftest.py`).

## Data logger watchdog (design §4.4)
- New `optionselling/watchdog.py` and the `watchdog` command. During market hours (after a grace
  period from the open, on operating days, holidays excepted) it alerts on Telegram ("feed"
  category) when the newest snapshot is older than `--max-silence` minutes (default 10).
  The alert repeats every `--repeat` minutes (default 30) while the silence lasts, and one more
  message is sent when snapshots resume. It only reads the database.
- Run it as its own process beside the logger:
  `python -m optionselling.cli watchdog --db data/desk.db`. `--once` checks once and exits with
  code 1 on a problem, for a scheduler.

## Development tools (design §11)
- The project is a git repository (branch `main`). `.gitignore` also covers private settings,
  databases, session pickles and `.wrangler/`.
- ruff is configured in `pyproject.toml`: rules E4, E7, E9 and F, line length 120. The existing
  code is clean: unused imports were removed, and `harness.py` now sets `last_spot` before its loop.
- `.githooks/pre-commit` (switch it on in each clone with `git config core.hooksPath .githooks`) runs
  `tools/check_secrets.py`, which refuses files that look like keys, tokens or private settings,
  and runs ruff on staged Python files.

## Opening-price model (from "Nifty option opening-price model: guide and code", 8 Nov 2026)
- New `optionselling/opening.py`: predicts each option's first print at 9:15 from pre-open
  information only. It is a pricing model, not machine learning, and its settings are priors.
  - Black-76 on the futures; IV solved from each contract's previous close.
  - Time counted in variance minutes (intraday U-shape, Muhurat weight, gap blocks for overnight
    and weekend closes).
  - Forward from put-call parity at the close, shifted by the futures pre-open move.
  - Smile, VIX and realised-vol adjustments, and a Monte-Carlo P10 to P90 band.
  - Baselines it must beat: the previous close, the delta-adjusted previous close, and the old
    calendar-time model.
  - Uses the package's own Black-76 and IV solver (`pricing.py`) and trading calendar (`clock.py`).
  - It reproduces the guide's Muhurat results: points 221.0, 164.1, 118.5, 99.7, 99.8, 141.7
    and 196.5; MAE 7.1 against 12.4 for the previous close; 7 of 7 inside the band.
- Inputs come from the desk's own store (`spec_from_store`): the last snapshot before the open
  (calls and puts of the nearest expiry, futures, VIX), daily closes for the realised-vol blend,
  and holidays for the session calendar. The gap before the open is labelled "weekend"
  automatically when the previous close was more than a day earlier. A spec JSON in the guide's
  format works too.
- Honest scoring (guide section 8): every run is logged in the database (`opening_runs` and
  `opening_predictions`) with:
  - the time it was made;
  - the model version (a hash of `opening.py`) and its settings;
  - every input.
  Scoring fills in the first prints, from a file or from the logger's first snapshot after 9:15.
  A run made after the open is flagged as not out-of-sample.
- CLI: `optionselling opening`, with these actions:
  - `predict --open-date D --fut-preopen F [--vix-now V]` (or `--spec FILE`): run before 9:15;
  - `score [--run N] [--truth FILE]`: run after the open;
  - `runs`: list the logged runs;
  - `case`: the built-in Muhurat case;
  - `calibrate`: a grid search over scored runs that only reports, and warns below 10 opens.

## One trade store: phone trades move to the laptop

- The laptop desk is the one place paper trades live; the phone opens it over Tailscale
  (`start_desk.ps1` on Windows, `start_desk.sh` on Linux). The desk's data now sits in `data/`
  inside the repo folder (ignored by git).
- `desk_merge.py`: Settings › Export trades writes the desk's paper trades to a file: the trade
  history tables and the positions themselves, including sessions set aside by an older version.
  Settings › Import trades adds them to another desk, renamed `P-…` so ids never clash.
  - Open positions keep being marked and managed by the importing desk.
  - Importing the same file twice adds nothing.
  - Endpoints: `GET /data/export`, `POST /data/import` (up to 20 MB), `GET /data/trades`.
- A saved session from a different code version is now kept as `<name>.set-aside-<time>`
  (the newest 5), not deleted, so its trades can still be exported.

## New layout

- Side menu with pages: Market, Strategies, Positions, Simulation, Groww orders, Opening model,
  News and Settings. On phones the menu is a drawer, with a bottom bar for the main pages.
- Settings holds the broker connections (data broker and Groww), Telegram, every input, desk
  status (`GET /data/health`), trade export/import, theme and log out.
- New in the page:
  - trade history with closed P&L and win rate (Positions);
  - the opening-price model: predict and log, score logged runs, worked example
    (`GET`/`POST /data/opening`);
  - whether real orders are on.
- Groww-style look: white cards, green accent, dark mode kept. Page frame in `ui_static/shell.js`;
  `app.js` is unchanged apart from a redraw hook and two messages.

## Opening model on its own, with its errors kept

- `opening_auto.py`: every trading day at 09:10 the desk server fetches the inputs and predicts
  every strike, calls and puts, of up to 6 expiries (one logged run per expiry, one batch).
  - Previous closes come from the last real stored snapshot, or from the live chain.
  - The futures prices depend on the time of day. On the morning of the open, the broker's live
    price is the pre-open price. The evening before, it is the last close.
  - Demo (synthetic) history is never mixed with real prices.
- From 09:15:20 the batch is scored against the first trades in the live chain. Contracts not yet
  traded today are left out. Telegram category `opening`.
- Every scored contract keeps its error and its features. The `opening_errors` view has the gap,
  moneyness, days to expiry, IV, delta and variance minutes, plus the baseline errors. A daily
  summary per expiry goes in `opening_scores`.
  - Opening page: Error history card and Download errors (CSV).
  - CLI: `optionselling opening errors [--csv FILE] [--since DATE]`.
- Indstocks: HTTP 429 rate limits are waited out, and the per-expiry chain calls are spaced out.
