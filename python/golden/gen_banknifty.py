"""Golden data for the Bank Nifty port: the Python study's numbers with OPTIONSELLING_UNDERLYING=banknifty.

Run from the repository root:  python3 -I python/golden/gen_banknifty.py [out.json]
Writes rust/golden/data/banknifty.json. Needs only numpy (no scipy): the history, volatility report, regime
model, fall table, the three live Bank Nifty models, the expiry calendar and the algo desk's strike widths."""
import dataclasses
import json
import math
import os
import sys
from datetime import date, datetime
from pathlib import Path

os.environ["OPTIONSELLING_UNDERLYING"] = "banknifty"
ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "python"))

import numpy as np  # noqa: E402

from optionselling import algo_live as al  # noqa: E402
from optionselling import fall_response as fr  # noqa: E402
from optionselling import live_models  # noqa: E402
from optionselling import ranker as rk  # noqa: E402
from optionselling import regime as rg  # noqa: E402
from optionselling import volatility as vo  # noqa: E402
from optionselling.trained import history_bars  # noqa: E402
from optionselling.underlyings import ACTIVE, banknifty_expiry_calendar  # noqa: E402

assert not ACTIVE.is_nifty


def clean(o):
    if isinstance(o, bool) or o is None or isinstance(o, str):
        return o
    if isinstance(o, (int, np.integer)):
        return int(o)
    if isinstance(o, (float, np.floating)):
        x = float(o)
        return x if math.isfinite(x) else None
    if isinstance(o, (datetime, date)):
        return o.isoformat()
    if dataclasses.is_dataclass(o) and not isinstance(o, type):
        return clean(dataclasses.asdict(o))
    if isinstance(o, dict):
        return {str(k): clean(v) for k, v in o.items()}
    if isinstance(o, (list, tuple)):
        return [clean(v) for v in o]
    if isinstance(o, np.ndarray):
        return clean(o.tolist())
    return o


out = {}
real = history_bars()
out["real"] = clean({
    "count": len(real), "first": real[0]["day"], "last": real[-1]["day"],
    "report": vo.forecast_report(real, iv=0.16, days_to_expiry=4),
    "rule_regime_tail": list(vo.rule_regime(real).items())[-300:],
})

rdays, RX = rg.regime_observations(real)
model = rg.trained_regime_model(real)
out["regime_real"] = clean({
    "days_count": len(rdays), "first_day": rdays[0], "X_tail": RX[-50:],
    "filter_tail": model.filter(RX)[-200:], "calls_tail": model.calls(RX)[-200:],
    "view": rg.regime_view(real), "describe": model.describe(),
})

table = fr.trained_fall_table(real)
out["fall_real"] = clean([{"move": m, "regime": r, "summary": table.lookup(m, r).summary()}
                          for m in (-0.8, -1.5, -2.5, -3.5, 0.5) for r in (None, "calm", "stressed")])

# the expiry calendar over the history's sessions and the ranker's expiry index on it
days = [date.fromisoformat(b["day"]) for b in real]
cal = banknifty_expiry_calendar(days, days[0], days[-1])
idx = [rk.expiry_index(days, t) for t in range(0, len(days), 7)]
out["calendar"] = {"count": len(cal), "head": [d.isoformat() for d in cal[:20]], "tail": [d.isoformat() for d in cal[-20:]],
                   "expiry_index_every_7th": idx}

out["algo_live"] = {"lot": al.LOT, "width": al.WIDTH, "neutrals": al.NEUTRALS}


def model_rows(m, rng, n):
    k = len(m.features)
    if isinstance(m, live_models.TreeModel):
        X = rng.normal(0, 1, (n, k))
        for j in range(k):
            thr = m.thr[m.feat == j]
            if len(thr):
                pick = thr[rng.integers(0, len(thr), n)]
                X[:, j] = np.round(pick * (1 + rng.choice([0.0, 0.0, 1e-3, -1e-3, 0.05, -0.05], n)), 6)
                exact = rng.random(n) < 0.3
                X[exact, j] = pick[exact]
    else:
        net = m.nets[0]
        X = np.round(net["mean"] + net["std"] * rng.normal(0, 1.5, (n, k)), 5)
    X[rng.random((n, k)) < 0.08] = np.nan
    X[0] = np.nan
    return X


lm = {}
for i, name in enumerate(["intraday", "btst", "multiday"]):
    m = live_models.load(name)
    X = model_rows(m, np.random.default_rng(300 + i), 150)
    lm[name] = {"kind": m.meta["kind"], "features": m.features,
                "rows": [[None if math.isnan(v) else float(v) for v in r] for r in X], "pred": m.predict(X).tolist()}
out["live_models"] = lm
out["btst_v2_present"] = live_models.load("btst_v2") is not None

target = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "rust" / "golden" / "data" / "banknifty.json"
target.write_text(json.dumps(clean(out), separators=(",", ":"), allow_nan=False))
print(f"wrote {target} ({target.stat().st_size // 1024} KiB)")
