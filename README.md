# Option selling desk

The desk runs as a Rust program; Python is kept only for model training, research and lab tools.

| Folder | What it is |
|---|---|
| `rust/` | The desk: web server, exit guard, broker clients, pricing, SimLab, algo (`optionselling-rs`). Build, run and deploy notes: [rust/README.md](rust/README.md). |
| `rust/ui_static/` | The browser page (HTML/JS/CSS), built into the binary. |
| `python/optionselling/` | Python package for `train`, `training-data`, `backtest`, `study` and the other research commands. Its `trained/` folder holds the models and history the Rust desk ships with. |
| `python/tools/`, `python/reports/` | Lab and data scripts, and the reports they made. |
| `python/golden/` | Scripts that produced the Rust tests' golden data (`rust/golden/data`). |
| `python/bench/` | Benchmark harness for the desk server. |
| `settings_examples/` | Example broker and Telegram settings files. |
| `deploy/recorders/` | The data recorders and the prediction log on the servers: [RECORDERS.md](RECORDERS.md). |
| `deploy/RELEASE_DEC22.md` | The combined release of 22 Dec: local check, deploy, checks after it, undo. |
| `python/optionselling/trained/models.json` | Every model's card, weekly check and drift mark: [MODELS.md](MODELS.md). |

Production: https://option-desk.duckdns.org runs the Rust desk on an Oracle Always Free VM.

Train models (from `python/`): `python -m optionselling.cli train` writes to `python/optionselling/trained/`;
rebuild the Rust desk afterwards so it embeds the new files.

The Python desk itself (server, deploy scripts, tests, the in-browser phone build) was removed on 2026-12-14;
it is tagged `python-final` in git.

## Laptop jobs in one command

Some jobs need the laptop (Yahoo and NSE downloads, the lab's minute data). From your `stock_market_sim` folder:

```bash
git fetch origin laptop/run-all && bash <(git show FETCH_HEAD:laptop_all.sh)
```

It leaves your own checkout alone: it runs branch `laptop/run-all` in `../stock_market_sim_laptop_run`, uses your
`python/data`, and makes or reuses `python/.venv`, installing only what is missing. Then it runs the Python tests,
the chart data pull and chart model, the multi-day export and review, the BTST v2 lab rerun with the 15:27 fix, and
the Rust tests (when cargo is installed), and last, only when those tests passed, deploys `release/monday-dec21`
with `deploy/deploy_oracle.sh` and the laptop's own ssh keys. The server comes from `DEPLOY_HOST`, else
`~/.config/optionselling/deploy/oracle_host`, else it asks once at the start; it is kept out of logs and results.
A job with no data on the machine is skipped and said so. Results go to a
new branch `laptop-results/<date-time>`; if the push fails, to `~/optiondesk_results_<date-time>.tar.gz`. The log is
in `/tmp/optiondesk_laptop_run_<date-time>.log`. Options: `--jobs pytests,chart,multiday,btst,rust,deploy`, `--no-deploy`, `--no-push`,
`--dry-run`, `--quick`.

Fallback prompt for Claude Code on the laptop: `run: git fetch origin laptop/run-all && bash <(git show FETCH_HEAD:laptop_all.sh) ; then show only the last 15 lines`

## Preview desk

A second desk on the same server to click through a branch before it goes live, simulator only. From your
`stock_market_sim` folder on the laptop (it leaves your own checkout alone):

```bash
git fetch origin preview/all-done && git worktree add --detach ../stock_market_sim_preview FETCH_HEAD \
  && cd ../stock_market_sim_preview && bash deploy/deploy_preview.sh "${DEPLOY_HOST:-$(cat ~/.config/optionselling/deploy/oracle_host)}"
```

It opens at `https://preview.option-desk.duckdns.org` with your usual desk login. The live desk's units, binary,
database, broker files and Caddy routes are only read: the preview has its own binary, units
(`optionselling-preview*`), ports 8771 and 8772, data in `/opt/optionselling-preview`, a copy of your login and broker
token taken at deploy time (enter a new token on the preview if it expires there), no Telegram and never
`--allow-live-orders`. The first deploy starts from a read-only copy of the live databases; later deploys keep the
preview's own data (`PREVIEW_DATA=recopy` or `fresh` to change that). Take it down with
`bash deploy/deploy_preview.sh <host> remove`. Details at the top of `deploy/deploy_preview.sh`.
