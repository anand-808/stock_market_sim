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
