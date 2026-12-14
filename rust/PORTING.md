# Porting the Python desk to Rust: conventions

The Rust desk is a faithful port of `optionselling/` (branch `cloud-server`). Same behaviour, same numbers,
same JSON the web page reads, same SQLite database file. Goals in order: **correct (matches Python)**, then
**low CPU and memory**, then tidy.

## Layout

```
rust/
  Cargo.toml            workspace (release profile: lto, codegen-units=1, panic=abort, strip)
  crates/core   (dcore) settings, clock, chain records, costs, charges, calibration, private files, sqlite open,
                        trained files, Python/numpy-exact numerics (num), random numbers (pyrand), JSON helpers (pyjson)
  crates/<name>         one crate per group of Python modules; module file = Python module name (pricing.rs ...)
  ../python/golden/gen_<crate>.py  writes golden/data/<crate>.json from the Python code
  golden/data/           golden outputs (committed)
```

Each crate's `lib.rs` declares one `pub mod` per ported Python module. Crate names are short and plain:
`dcore`, `quant`, `store`, `misc`, ... Depend on other workspace crates by path:
`quant = { path = "../quant" }`. Shared external crates come from `[workspace.dependencies]`
(`serde`, `serde_json` (preserve_order), `chrono`, `rusqlite` (bundled), `parking_lot`, `once_cell`, `log`,
`anyhow`, `thiserror`); add others to your crate only when really needed, prefer small ones.

**Do not edit `crates/core` or another worker's crate.** If you need a helper, put it in your own crate. If
something is missing or wrong in core, note it in your report.

Build with your own target folder so parallel builds do not block each other:
`CARGO_TARGET_DIR=/home/claude/stock_market_sim/rust/target-<crate> cargo test -p <crate>`.

## Faithfulness rules

* Port every function and class of your modules that the Python code has, with the same logic and the same
  order of floating-point operations where practical. Keep Python's names (snake_case functions, CamelCase
  types). Port docstrings as short `///` comments.
* Python `float` is `f64`; `None` is `Option`; `math.nan` stays NaN. `int` is `i64`.
* Dataclasses become structs (derive `Clone, Debug, PartialEq` where sensible) with a `Default` that matches the
  Python defaults. `dataclasses.replace` becomes struct update syntax.
* Dicts that end up in JSON for the page or the database: build `serde_json::Value`/`Map` with the **same keys in
  the same order** (the workspace enables `preserve_order`). Internal data: use typed structs and `Vec<f64>`.
* Dates: `chrono::NaiveDate`; aware datetimes: `dcore::Dt` (`DateTime<FixedOffset>`); see `dcore::clock` for
  `localize`, `session_bounds`, `tau_years`, `dt_iso`/`date_iso` (Python `isoformat`), `parse_dt`, `parse_date`.
* Numerics, from `dcore::num`:
  * built-in `sum(floats)` -> `py_sum` (CPython 3.12+ uses compensated summation)
  * `np.sum`/`np.mean`/`arr.mean()` -> `np_sum`/`np_mean` (numpy pairwise summation); `np.std/var(ddof)`,
    `np.median`, `statistics.median` -> `py_median`, `np.quantile`/`percentile` (linear), `np.interp`,
    `np.linspace`, `np.polyfit`/`polyval`, `searchsorted`, `cumsum`, `diff`
  * `round(x, n)` -> `py_round(x, n)`; `round(x)` -> `py_round0`/`py_round_int` (ties to even)
  * `max(a, b)`/`min(a, b)` of floats -> `py_max`/`py_min` (Python argument order semantics with NaN);
    `np.maximum/minimum` -> `np_maximum/np_minimum`; `x % y` -> `py_mod`; `//` -> `py_floordiv`
  * `scipy.special.ndtr` -> `ndtr`; pure-Python normal CDF fallback -> `norm_cdf`; `math.erf/erfc/lgamma`
  * `scipy.optimize.brentq` -> `brentq` (same iteration as scipy)
* Random numbers must be identical (seeded synthetic markets, Monte Carlo): `random.Random(seed)` ->
  `dcore::pyrand::PyRandom` (`random`, `uniform`, `gauss`, `normalvariate`, `choice`, `choice_index`,
  `randint`, `randrange`, `shuffle`, `getrandbits`); `np.random.default_rng(seed)` -> `NpRng`
  (`random`, `uniform`, `standard_normal`, `normal`, `integers`, `choice_indices`, `choice_weighted`).
  Draw in exactly the same order as the Python code (numpy fills arrays element by element in C order).
* Python `dict` iteration order is insertion order; `set` iteration order is arbitrary, so where Python sorts a
  set, sort; where it iterates a set without sorting, any order the output does not depend on is fine.
* Sorting: Python's sort is stable; use `sort_by` (stable) with `total_cmp` for floats.
* JSON for files the Python desk also writes (session files, settings): `dcore::pyjson::py_dumps`.
* SQLite: same schema, same SQL, same column types, so the Rust desk can open a database the Python desk wrote
  and the other way round. `dcore::backends::open_sqlite`.
* HTTP: `ureq` (blocking, rustls) for broker and Telegram calls, with one agent per host kept for connection
  reuse. Keep the same URLs, headers, payloads and timeouts.
* Errors: Python exceptions that callers catch become `Result<_, E>`; programming errors may panic.

## Performance rules (after correctness)

* No needless clones of big structures (chains, bars, views); pass `&` slices.
* Prefer `Vec<f64>` and plain loops over `Value` in numeric code; build `Value` only at the edge.
* Vectorised numpy code becomes simple loops in Rust (keep the per-element formula identical).
* No global allocations per request beyond what the output needs.

## Tests

1. Port the module's Python tests (`tests/test_<module>.py`) to Rust tests in `crates/<crate>/tests/`
   (same test names, same assertions; tolerance only where Python uses `pytest.approx`/`isclose`).
   Tests that need a missing optional library (sklearn, torch, lightgbm, xgboost, pandas) are skipped:
   list them in a comment.
2. Golden comparison: `python/golden/gen_<crate>.py` (run with `python3 -I`; it adds `python/` to `sys.path`)
   calls the Python functions on representative inputs (seeded synthetic chains from `feeds.SyntheticFeed`,
   the shipped history in `python/optionselling/trained`, several settings) and writes their outputs as JSON to
   `rust/golden/data/<crate>.json`. A Rust test (`tests/golden_<crate>.rs`) recomputes the same outputs and
   compares them with `dcore::pyjson::json_diff` at `rtol = 1e-9, atol = 1e-9` (tighter where values are
   exact). Cover every public function that matters to the server; keep the JSON file under ~3 MB.
3. All tests pass in debug (`cargo test -p <crate>`); no warnings in your crate (`cargo clippy` optional).

Python runs as `python3` (3.13, numpy 2.5, scipy 1.18) from the repo root
`/home/claude/stock_market_sim` (branch `rust-port`, which is `cloud-server` plus `rust/`).
