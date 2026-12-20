# 1-minute index bars for the desk's new indices (data only)

Kite historical candles (pulled 20 Dec 2026), merged with python/tools/merge_minute_history.py --series:

| file | first day | last day | sessions | bars |
|---|---|---|---|---|
| minute/sensex_1m.parquet | 2019-01-01 | 2026-12-18 | 1,977 | 734,124 |
| minute/finnifty_1m.parquet | 2019-01-01 | 2026-12-18 | 1,976 | 737,534 |
| minute/midcpnifty_1m.parquet | 2022-01-21 | 2026-12-18 | 1,217 | 454,201 |
| minute/niftynxt50_1m.parquet | 2019-07-02 | 2026-12-18 | 1,853 | 691,413 |

Kite has no 1-minute Midcap Select bars before 21 Jan 2022; Next 50 before July 2019 is sparse and was left out.
Sensex is nearly empty 22 Jan to 4 Feb 2019 in Kite's data.

The laptop's newindices job (laptop_all.sh, tools/build_new_indices.py minutes) copies these into python/data/minute/
when they are missing there. This branch holds no code; it is not meant to be merged.
