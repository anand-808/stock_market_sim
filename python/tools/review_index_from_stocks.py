"""Would the stock-led index forecasts have made money? Reads preds.npz from run_index_from_stocks.py (moves only, no
prices), trades each forecast on index futures and puts the best one through the desk's strategy reviewer.

    python tools/review_index_from_stocks.py --run DIR --choose 2025 --test 2026

The search (model x index x horizon x how sure it must be) picks its winner on the choose years; only the test years
judge it. The same search is repeated on forecasts moved to other sessions, which shows what luck alone finds.
A trade is one lot's worth of futures (Rs 16 lakh of Nifty), entered at the forecast's entry price, out at the horizon,
one at a time. Costs: 0.05% STT on the sell side (April 2026), exchange, stamp, brokerage and GST, plus 1 basis point
of slippage in all: about 7 points in 10,000. Buying an option instead costs less in taxes and more in time value.
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

import numpy as np
import pandas as pd

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from optionselling import reviewer  # noqa: E402

NOTIONAL = 1_600_000.0
STT, EXCHANGE, STAMP, SEBI, BROKERAGE, GST, SLIP = 5e-4, 1.73e-5, 2e-5, 1e-6, 40.0, 0.18, 1e-4
COST = STT + STAMP + (2 * EXCHANGE + 2 * SEBI + BROKERAGE / NOTIONAL) * (1 + GST) + SLIP
SURE = (0.0, 0.5, 0.8, 0.9)
SKIP = ("old_target", "stock_trees_luck", "net_luck", "net_attention_luck")


def book(day, slot, p, y, s, cut):
    """Positions of the trades taken: sure enough, one at a time."""
    ok = np.isfinite(p) & np.isfinite(y) & np.isfinite(s)
    z = np.abs(np.nan_to_num(p / s))
    return np.flatnonzero(ok & (z >= cut) & (z > 0))


def one_at_a_time(i, hold):
    out, free = [], -1
    for k in i:
        if k >= free:
            out.append(k)
            free = k + hold
    return np.array(out, int)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--run", type=Path, required=True)
    ap.add_argument("--choose", required=True)
    ap.add_argument("--test", required=True)
    ap.add_argument("--luck", type=int, default=200)
    ap.add_argument("--name", default="")
    a = ap.parse_args(argv)
    q = np.load(a.run / "preds.npz", allow_pickle=False)
    ts, day, y, s, P = pd.DatetimeIndex(q["ts"]), q["day"], q["y"], q["s"], q["p"]
    hz, names = [str(h) for h in q["horizons"]], [str(n) for n in q["names"]]
    ch, te = ({int(v) for v in x.split(",")} for x in (a.choose, a.test))
    half = ts.year * 10 + (ts.month > 6) + 1                       # a period is a year (2025) or a half-year (20251)
    inc, inte = (np.asarray(ts.year.isin(v) | half.isin(v)) for v in (ch, te))
    span = lambda m: [str(ts[m].min().date()), str(ts[m].max().date())]  # noqa: E731
    per = int(np.median(np.bincount(day)))
    ix = ("nifty", "banknifty")

    def hold(h):
        return int(h[4:] or 1) if h.startswith("next") else (per if h == "close" else int(h))

    cells = [(m, i, j, c) for m, n in enumerate(names) if n not in SKIP for i in range(2) for j in range(len(hz)) for c in SURE]

    def run_cell(P, m, i, j, c, mask):
        p, yy, ss = P[m, :, i, j], y[:, i, j], s[:, i, j]
        z = np.abs(p / ss)
        base = z[inc & np.isfinite(z)]
        if len(base) < 100:
            return None
        k = one_at_a_time(book(day, None, np.where(mask, p, np.nan), yy, ss, np.quantile(base, c) if c else 0.0), hold(hz[j]))
        return k, np.sign(p[k]) * yy[k]

    def search(P):
        best = None
        for cell in cells:
            r = run_cell(P, *cell, inc)
            if r is None or len(r[0]) < 30:
                continue
            net = float((r[1] - COST).sum())
            if best is None or net > best[0]:
                best = (net, cell)
        return best

    rows = []
    for cell in cells:
        for lab, mask in (("choose", inc), ("test", inte)):
            r = run_cell(P, *cell, mask)
            if r is not None and len(r[0]):
                rows.append({"model": names[cell[0]], "index": ix[cell[1]], "horizon": hz[cell[2]], "sure": cell[3], "period": lab, "trades": len(r[0]),
                             "hit": float((r[1] > 0).mean()), "gross_bps": float(r[1].mean() * 1e4), "net_bps": float((r[1] - COST).mean() * 1e4),
                             "net_rs": float((r[1] - COST).sum() * NOTIONAL)})
    t = pd.DataFrame(rows)
    t.to_csv(a.run / "trades.csv", index=False, float_format="%.4g")
    tt = t[t["period"] == "test"]
    print(f"cost {COST * 1e4:.1f} bps; cells {len(cells)}; test: gross above cost in {(tt['net_bps'] > 0).mean():.0%} of cells; median gross {tt['gross_bps'].median():.2f} bps")
    best = search(P)
    net, (m, i, j, c) = best
    kc, rc = run_cell(P, m, i, j, c, inc)
    kt, rt = run_cell(P, m, i, j, c, inte)
    # luck: every forecast moved together to other sessions, the whole search again
    days = np.flatnonzero(inc)
    rng, luck = np.random.default_rng(5), []
    n_d = len(np.unique(day[days]))
    for _ in range(a.luck):
        sh = int(rng.integers(10, n_d - 10)) * per
        P2 = P.copy()
        P2[:, days] = np.roll(P[:, days], sh, axis=1)
        b = search(P2)
        luck.append(b[0] * NOTIONAL if b else 0.0)
    trades = [{"day": str(ts[k].date()), "net": float((r - COST) * NOTIONAL), "costs": COST * NOTIONAL - SLIP * NOTIONAL, "slippage": SLIP * NOTIONAL,
               "side": int(np.sign(P[m, k, i, j]))} for kk, rr in ((kc, rc), (kt, rt)) for k, r in zip(kk, rr)]
    near = []
    for c2 in SURE:
        if c2 != c:
            r = run_cell(P, m, i, j, c2, inte)
            if r is not None and len(r[0]):
                near.append(float((r[1] - COST).sum() * NOTIONAL))
    label = a.name or f"stock-led index forecast, {a.run.name} bars"
    res = {"name": f"{label}: {names[m]}, {ix[i]}, horizon {hz[j]}, surest {1 - c:.0%}", "capital": 250_000, "acceptable_fall": 25_000,
           "acceptable_fall_note": "the owner's figure for stock trades, used as a stand-in", "trades": trades,
           "periods": {"choose": span(inc), "test": span(inte)},
           "evidence": {"settings_tuned": 4, "tries": len(cells), "nearby": {"base": float((rt - COST).sum() * NOTIONAL), "results": near},
                        "shuffled": {"base": net * NOTIONAL, "results": luck}},
           "notes": ["On index futures, one lot, one trade at a time. The winner of the search on the choose years, judged on the test years."]}
    rv = reviewer.review(res)
    reviewer.write(rv, a.run / "review")
    out = {"cost_bps": COST * 1e4, "winner": res["name"], "choose_net_rs": net * NOTIONAL, "choose_trades": len(kc), "test_net_rs": float((rt - COST).sum() * NOTIONAL),
           "test_trades": len(kt), "test_gross_bps": float(rt.mean() * 1e4) if len(rt) else None, "test_hit": float((rt > 0).mean()) if len(rt) else None,
           "luck_95": float(np.quantile(luck, 0.95)), "luck_median": float(np.median(luck)), "verdict": rv["verdict"], "failed": [x["name"] for x in rv["checks"] if x["status"] == "fail"],
           "cells": len(cells), "cells_above_cost_in_both": int(((t.pivot_table(index=["model", "index", "horizon", "sure"], columns="period", values="net_bps") > 0).all(axis=1)).sum())}
    (a.run / "verdict.json").write_text(json.dumps(out, indent=1))
    print(json.dumps(out, indent=1))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
