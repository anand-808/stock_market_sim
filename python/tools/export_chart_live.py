"""Export the chart model for the desk (Profile 6 and the advice log) and check it against the training run.

Reads the chart data (Nifty, Bank Nifty and India VIX daily bars) and the per-seed index heads that
`run_chart_model.py --export` saved (chart_<index>_heads_seed<k>.npz: the pretrained encoder with that index's
fine-tuned heads), runs them in numpy (optionselling/chart_live.py) and:

  1. checks the numpy network against the run: the short_vol credit and every period's filter savings of
     "pretrained + index heads" must match reports/chart_model/chart_model.json;
  2. fixes each index's two thresholds on 2024 (the skip shares the run chose: 60% trend, 30% short_vol);
  3. writes trained/algo_models/chart.npz + chart.json (Nifty) and trained/banknifty/algo_models/chart.npz +
     chart.json: every seed's arrays (prefixed s0_ .. s4_), the input names in order, the thresholds, and the
     reviewer's verdicts to show beside every trade;
  4. writes a golden file for the Rust port (rust/golden/data/chart_live.json): the last 30 days' inputs and
     predictions per index.

Usage (from python/): python tools/export_chart_live.py --data <chart folder> --weights <chart_weights folder>
"""
from __future__ import annotations

import argparse
import io
import json
import sys
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from optionselling import chart_live as cl  # noqa: E402
from optionselling import chart_model as cm  # noqa: E402
from optionselling import market_data as md  # noqa: E402

sys.path.insert(0, str(Path(__file__).resolve().parent))
import run_chart_model as rcm  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
INDEXES = ("nifty", "banknifty")
SHARES = {"trend": 0.6, "short_vol": 0.3}
OUT_DIRS = {"nifty": ROOT / "optionselling/trained/algo_models",
            "banknifty": ROOT / "optionselling/trained/banknifty/algo_models"}
GOLDEN = ROOT.parent / "rust/golden/data/chart_live.json"


def load_dataset(data: Path) -> cm.Dataset:
    rows = {r["key"]: r for r in md.read_markets(data)}
    markets = {k: (rows[k], md.clean_daily(md.read_bars(data, k))) for k in INDEXES}
    vix = md.clean_daily(md.read_bars(data, "india_vix"))["close"]
    return cm.build(markets, {"india_vix": vix})


def load_weights(folder: Path, index: str) -> list[dict]:
    out = []
    for p in sorted(folder.glob(f"chart_{index}_heads_seed*.npz")):
        with np.load(p) as z:
            out.append({k: z[k] for k in z.files})
    if not out:
        raise SystemExit(f"no chart_{index}_heads_seed*.npz in {folder}")
    return out


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--data", type=Path, required=True)
    ap.add_argument("--weights", type=Path, required=True)
    ap.add_argument("--report", type=Path, default=ROOT / "reports/chart_model/chart_model.json")
    ap.add_argument("--no-write", action="store_true")
    a = ap.parse_args(argv)

    ds = load_dataset(a.data)
    weights = {k: load_weights(a.weights, k) for k in INDEXES}
    later = ds.day >= np.datetime64(rcm.PERIODS["choose 2024"][0])
    ev = ds.take(later)
    pred = np.zeros((len(ev), cm.N_OUT))
    for k in INDEXES:
        m = ev.market == k
        pred[m] = cl.predict(weights[k], ev.seq[m], ev.x[m])

    # 1. the check against the run
    rep = json.loads(a.report.read_text())
    credit = rcm.range_credit(ds, cm.Splits().develop(ds))
    problems = []
    for k in INDEXES:
        if abs(credit[k] - rep["short_vol_credit_sigmas"][k]) > 1e-6:
            problems.append(f"short_vol credit {k}: {credit[k]} against {rep['short_vol_credit_sigmas'][k]}")
    books = {"trend": rcm.trend_book(ev), "short_vol": rcm.short_vol_book(ev, credit)}
    thresholds = {}
    for name, bk in books.items():
        f = rcm.filter_result(ev, bk, pred, share=SHARES[name])
        want = rep["books"][name]["filter"][rcm.MAIN]
        for per, v in want["lift"].items():
            got = f["lift"][per]
            ok = abs(got - v) <= max(50.0, 0.002 * abs(v))
            print(f"{name:9s} {per:14s} run {v:12,.0f}  numpy {got:12,.0f}  {'ok' if ok else 'DIFFERS'}")
            if not ok:
                problems.append(f"{name} {per}: {got:,.0f} against {v:,.0f}")
        thresholds[name] = f["thresholds"]
    print("thresholds:", json.dumps(thresholds))
    if problems:
        print("the numpy network does not reproduce the run:\n  " + "\n  ".join(problems))
        return 1

    if a.no_write:
        return 0

    # 2-3. the desk's files
    reviewer = {
        "chart_filter": {"trend": "fail", "short_vol": "fail",
                         "why": "the chart model as a trade filter failed the reviewer on both books (20 Dec 2026)"},
    }
    for k in INDEXES:
        arrays = {f"s{i}_{n}": v for i, w in enumerate(weights[k]) for n, v in w.items() if n != "target_scale"}
        meta = {
            "name": "chart",
            "what": "the shared chart model (pretrained on 267 markets, heads fine-tuned on this index), 5 seeds averaged",
            "index": k,
            "seeds": len(weights[k]),
            "x_cols": ev.x_cols,
            "seq_channels": list(cm.SEQ_CHANNELS),
            "seq_len": cm.SEQ_LEN,
            "outputs": cm.output_names(),
            "thresholds": {"trend": thresholds["trend"][k], "short_vol": thresholds["short_vol"][k]},
            "skip_shares": SHARES,
            "chosen_on": rcm.PERIODS["choose 2024"],
            "reviewer": reviewer,
            "made_from": rep.get("made"),
        }
        OUT_DIRS[k].mkdir(parents=True, exist_ok=True)
        buf = io.BytesIO()
        np.savez_compressed(buf, **arrays)
        (OUT_DIRS[k] / "chart.npz").write_bytes(buf.getvalue())
        (OUT_DIRS[k] / "chart.json").write_text(json.dumps(meta, indent=1) + "\n")
        print(f"wrote {OUT_DIRS[k] / 'chart.npz'} ({len(buf.getvalue()):,} bytes)")

    # 4. golden for the Rust port: bars in, inputs and predictions out, the last 30 decision days per index. The
    # desk has no index volume, so the golden zeroes the two volume channels as the desk does.
    vix = md.clean_daily(md.read_bars(a.data, "india_vix"))["close"]
    gold = {"cases": []}
    for k in INDEXES:
        df = md.clean_daily(md.read_bars(a.data, k))
        m = np.flatnonzero(ev.market == k)[-30:]
        days = [str(d) for d in ev.day[m]]
        idx = [str(d.date()) for d in df.index]
        nxt = [idx[idx.index(d) + 1] for d in days]
        bars = df.loc[:days[-1]].tail(400)
        v = vix.reindex(bars.index)
        seq = ev.seq[m].copy()
        seq[:, :, 6] = 0.0
        seq[:, :, 7] = 0.0
        gold["cases"].append({
            "index": k,
            "bars": [{"day": str(d.date()), "open": float(r.open), "high": float(r.high), "low": float(r.low),
                      "close": float(r.close), "vix": (None if not np.isfinite(v.loc[d]) else float(v.loc[d]))}
                     for d, r in bars.iterrows()],
            "days": days,
            "next_days": nxt,
            "x_cols": ev.x_cols,
            "x": [[None if not np.isfinite(t) else float(t) for t in row] for row in ev.x[m]],
            "seq": seq.astype(float).tolist(),
            "pred": cl.predict(weights[k], seq, ev.x[m]).tolist(),
        })
    GOLDEN.parent.mkdir(parents=True, exist_ok=True)
    GOLDEN.write_text(json.dumps(gold))
    print(f"wrote {GOLDEN}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
