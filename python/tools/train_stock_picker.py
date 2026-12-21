"""Stock options picker: tonight's scan, and the walk-forward test of version 0 (rule) and version 1 (LightGBM
ranking) on the F&O stocks' daily history. Plan Part 2b.

Run on the laptop, where the chart data folder (tools/fetch_chart_data.py) holds the F&O stocks' daily bars:

    python tools/train_stock_picker.py                           # scan the last day, test v0 and v1, save
    python tools/train_stock_picker.py --chart-dir D:/chart --top 5 --first-test-year 2016
    python tools/train_stock_picker.py --scan-only               # just tonight's picks

Writes into optionselling/trained/stock_picker/:
  picks.json      the last day's scan: counts and the top picks with their measures and score
  walkforward.json and walkforward.md
                  per test year and all years: average R of the top picks for v0 and v1 against random picks from
                  the same list and against the biggest volume spikes
  ranker.txt      the v1 LightGBM model trained on every year (only when v1 beat v0, random and volume spikes
                  on the test years; otherwise not written, and the desk keeps v0)

Needs pandas; v1 needs lightgbm (the `chart` extra). Without lightgbm only v0 is tested.
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

import pandas as pd

from optionselling import market_data as md
from optionselling import stock_picker as sp

OUT_DIR = ROOT / "optionselling" / "trained" / "stock_picker"


def load_universe(chart_dir: Path) -> dict[str, pd.DataFrame]:
    """{NSE symbol: daily bars with day, open, high, low, close, volume}, from the chart folder's fo_stock rows."""
    out = {}
    for key, (row, df) in md.load_daily(chart_dir, kinds=("fo_stock",), min_rows=sp.MIN_BARS + 2).items():
        bars = df.reset_index().rename(columns={"index": "day"})
        bars["day"] = pd.to_datetime(bars["day"]).dt.strftime("%Y-%m-%d")
        bars = bars.dropna(subset=["open", "high", "low", "close", "volume"])
        if len(bars) >= sp.MIN_BARS + 2:
            out[row.get("symbol") or key] = bars.reset_index(drop=True)
    return out


def pick_dicts(res: dict) -> list[dict]:
    return [r.to_dict() for r in res["picks"]]


def report_md(v0: dict, v1: dict | None, k: int) -> str:
    lines = ["# Stock options picker: walk-forward", "",
             f"Average R per pick of the top {k} each day, against {k} random stocks from the same list and the {k} "
             "biggest volume spikes. Test years only; each year's v1 model is trained on the years before it.", "",
             "| Year | Days | v0 | v1 | Random | Volume spike |", "|---|---|---|---|---|---|"]
    v1_years = {y["year"]: y for y in (v1 or {}).get("years", [])}
    rows = [(y["year"], y) for y in v0["years"]] + [("All", v0["all"])]
    for year, y in rows:
        if y is None:
            continue
        b = v1_years.get(year) if year != "All" else (v1 or {}).get("all")
        v1r = f"{b['model_r']:.3f}" if b else "–"
        lines.append(f"| {year} | {y['days']} | {y['model_r']:.3f} | {v1r} | {y['random_r']:.3f} | {y['volume_spike_r']:.3f} |")
    return "\n".join(lines) + "\n"


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--chart-dir", type=Path, default=md.DEFAULT_DIR)
    ap.add_argument("--out-dir", type=Path, default=OUT_DIR)
    ap.add_argument("--top", type=int, default=5, help="picks per day in the test")
    ap.add_argument("--first-test-year", type=int, default=None)
    ap.add_argument("--scan-only", action="store_true")
    a = ap.parse_args(argv)

    universe = load_universe(a.chart_dir)
    if not universe:
        print(f"No F&O stock bars in {a.chart_dir} (run tools/fetch_chart_data.py first).")
        return 1
    a.out_dir.mkdir(parents=True, exist_ok=True)
    res = sp.scan(universe)
    picks = {"scanned": res["scanned"], "filtered": res["filtered"], "moving": res["moving"],
             "short_history": res["short_history"], "picks": pick_dicts(res)}
    (a.out_dir / "picks.json").write_text(json.dumps(picks, indent=1))
    print(f"Scan: {res['scanned']} stocks, {res['filtered']} filtered out, {res['moving']} moving, "
          f"top: {', '.join(p['symbol'] for p in picks['picks']) or 'none'}")
    if a.scan_only:
        return 0

    data = sp.build_dataset(universe)
    print(f"Dataset: {len(data)} candidate rows on {data['day'].nunique() if len(data) else 0} days")
    v0 = sp.walk_forward(data, None, a.top, a.first_test_year)
    try:
        import lightgbm  # noqa: F401
        have_lgb = True
    except ImportError:
        have_lgb = False
        print("lightgbm is not installed: only version 0 is tested (pip install lightgbm for version 1).")
    v1 = sp.walk_forward(data, sp.train_ranker, a.top, a.first_test_year) if have_lgb else None
    out = {"top_k": a.top, "v0": v0, "v1": v1}
    verdict = "v0 stays"
    if v1 and v1["all"] and v0["all"]:
        b, r = v1["all"], v0["all"]
        if b["beats_random"] and b["beats_volume_spike"] and b["model_r"] > r["model_r"]:
            verdict = "v1 beats v0, random and volume spikes on the test years"
            sp.train_ranker(data).booster_.save_model(str(a.out_dir / "ranker.txt"))
    out["verdict"] = verdict
    (a.out_dir / "walkforward.json").write_text(json.dumps(out, indent=1))
    (a.out_dir / "walkforward.md").write_text(report_md(v0, v1, a.top) + f"\nVerdict: {verdict}.\n")
    print(report_md(v0, v1, a.top))
    print(f"Verdict: {verdict}.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
