"""Join runs of run_index_from_stocks.py that tested different years (--years) into one: python tools/merge_index_runs.py OUT RUN1 RUN2 ..."""
import json
import sys
from pathlib import Path

import numpy as np
import pandas as pd

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from optionselling import index_from_stocks as fs  # noqa: E402

out, runs = Path(sys.argv[1]), [Path(r) for r in sys.argv[2:]]
q = [np.load(r / "preds.npz") for r in runs]
sc = [json.loads((r / "scores.json").read_text()) for r in runs]
a = q[0]
P = a["p"].copy()
for x in q[1:]:
    assert (x["names"] == a["names"]).all() and (x["ts"] == a["ts"]).all()
    P = np.where(np.isfinite(P), P, x["p"])
year = pd.DatetimeIndex(a["ts"]).year.to_numpy()
years = sorted(y for s in sc for y in s["test_years"])
tested = np.isin(year, years)
spans = {str(y): year == y for y in years} | {"all": tested, "2024 on": tested & (year >= 2024)}
idx = {}
for m, n in enumerate(a["names"]):
    for k, t in spans.items():
        for i, ix in enumerate(("nifty", "banknifty")):
            for j, h in enumerate(a["horizons"]):
                idx[f"{n}|{k}|{ix}|{h}"] = fs.score(a["day"][t], P[m, t, i, j], a["y"][t, i, j], a["s"][t, i, j])
stock = {k: v for s in sc for k, v in s["stock"].items() if k.split("|")[1].isdigit()}
for n in a["names"]:            # over all years: the years' own scores, averaged by their number of forecasts
    for h in a["horizons"]:
        g = [stock[k] for y in years if (k := f"{n}|{y}|{h}") in stock and "corr" in stock[k]]
        if g:
            w = np.array([v["n"] for v in g], float)
            stock[f"{n}|all|{h}"] = {c: float(np.average([v[c] for v in g], weights=w)) for c in ("corr", "corr_against_average", "hit")} | {"n": int(w.sum())}
out.mkdir(parents=True, exist_ok=True)
(out / "scores.json").write_text(json.dumps({**sc[0], "test_years": years, "index": idx, "stock": stock}, indent=1))
np.savez_compressed(out / "preds.npz", **{k: a[k] for k in a.files if k != "p"}, p=P)
