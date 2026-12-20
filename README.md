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
