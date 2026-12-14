"""Open interest features from NSE's daily F&O files (one row per session, values at that session's close).

For the next weekly expiry with at least a day left (the one option sellers are positioned in):
  oi_pcr          put OI / call OI
  oi_pcr_atm      the same within 2% of Nifty
  oi_pcr_chg5     oi_pcr minus its value 5 sessions earlier
  oi_flow         (put OI added - call OI added) / all OI: who wrote more today (+: puts, support building)
  oi_build        OI added / all OI (positions opened +, closed -)
  oi_call_wall    strike with the most call OI / Nifty - 1 (resistance)
  oi_put_wall     strike with the most put OI / Nifty - 1 (support)
  oi_call_fresh   strike with the most call OI added today / Nifty - 1
  oi_put_fresh    strike with the most put OI added today / Nifty - 1
  oi_max_pain     strike where option buyers would be paid least at expiry / Nifty - 1
  oi_wall_room    (call wall - put wall) / Nifty: how wide the range sellers defend is
For all expiries within 35 days: oi_pcr_all. Near futures: fut_oi_chg (OI change / OI) and fut_build
(fut_oi_chg x the sign of the futures' move: + long build-up or short covering up, - short build-up or long unwinding).

The values are known at the close (the broker shows OI live through the day; NSE publishes the final figure after
the close). A trade entered before the close uses the previous session's row (`attach` with lag 1).
"""

from __future__ import annotations

from pathlib import Path

import numpy as np
import pandas as pd

OI_FEATURES = ("oi_pcr", "oi_pcr_atm", "oi_pcr_chg5", "oi_flow", "oi_build", "oi_call_wall", "oi_put_wall",
               "oi_call_fresh", "oi_put_fresh", "oi_max_pain", "oi_wall_room", "oi_pcr_all", "fut_oi_chg", "fut_build")
COLS = ["day", "instrument", "expiry", "strike", "kind", "close", "oi", "oi_change"]


def load(paths, start: str = "2015-01-01") -> pd.DataFrame:
    keep = []
    for p in paths:
        for ch in pd.read_csv(p, usecols=COLS, chunksize=2_000_000, dtype={"kind": "string"}):
            ch = ch[ch["day"] >= start]
            if ch.empty:
                continue
            days = (pd.to_datetime(ch["expiry"]) - pd.to_datetime(ch["day"])).dt.days
            keep.append(ch[(days >= 0) & (days <= 35) | (ch["instrument"] == "FUT") & (days <= 45)])
    return pd.concat(keep, ignore_index=True)


def _max_pain(strikes, ce, pe) -> float:
    k = strikes[:, None]
    pay = (ce[None, :] * np.maximum(k - strikes[None, :], 0)).sum(1) + (pe[None, :] * np.maximum(strikes[None, :] - k, 0)).sum(1)
    return float(strikes[int(np.argmin(pay))])


def table(df: pd.DataFrame, spot: dict) -> pd.DataFrame:
    """One row per session with the OI features; `spot` maps day -> Nifty close."""
    rows = []
    fut = df[df["instrument"] == "FUT"].sort_values(["day", "expiry"])
    near_fut = fut.groupby("day").first()
    opt = df[df["instrument"] == "OPT"]
    for day, g in opt.groupby("day", sort=True):
        s = spot.get(day)
        if not s:
            continue
        g = g[g["expiry"] > day]
        if g.empty:
            continue
        nx = g[g["expiry"] == g["expiry"].min()]
        piv = nx.pivot_table(index="strike", columns="kind", values=["oi", "oi_change"], aggfunc="sum", fill_value=0)
        if ("oi", "CE") not in piv or ("oi", "PE") not in piv:
            continue
        k = piv.index.to_numpy(float)
        ce, pe = piv[("oi", "CE")].to_numpy(float), piv[("oi", "PE")].to_numpy(float)
        cc, pc = piv[("oi_change", "CE")].to_numpy(float), piv[("oi_change", "PE")].to_numpy(float)
        tot = ce.sum() + pe.sum()
        if tot <= 0 or ce.sum() <= 0:
            continue
        atm = np.abs(k / s - 1) <= 0.02
        allx = g.groupby("kind")["oi"].sum()
        cw, pw = k[int(np.argmax(ce))], k[int(np.argmax(pe))]
        rows.append({"day": day, "oi_pcr": pe.sum() / ce.sum(),
                     "oi_pcr_atm": pe[atm].sum() / max(ce[atm].sum(), 1.0),
                     "oi_flow": (pc.sum() - cc.sum()) / tot, "oi_build": (pc.sum() + cc.sum()) / tot,
                     "oi_call_wall": cw / s - 1, "oi_put_wall": pw / s - 1,
                     "oi_call_fresh": k[int(np.argmax(cc))] / s - 1, "oi_put_fresh": k[int(np.argmax(pc))] / s - 1,
                     "oi_max_pain": _max_pain(k, ce, pe) / s - 1, "oi_wall_room": (cw - pw) / s,
                     "oi_pcr_all": allx.get("PE", 0.0) / max(allx.get("CE", 0.0), 1.0)})
    out = pd.DataFrame(rows).set_index("day").sort_index()
    out["oi_pcr_chg5"] = out["oi_pcr"] - out["oi_pcr"].shift(5)
    f = near_fut.reindex(out.index)
    prev_close = fut.assign(prev=fut.groupby("expiry")["close"].shift(1)).groupby("day").first()["prev"].reindex(out.index)
    out["fut_oi_chg"] = (f["oi_change"] / f["oi"].replace(0, np.nan)).astype(float)
    out["fut_build"] = out["fut_oi_chg"] * np.sign(f["close"] - prev_close)
    return out[list(OI_FEATURES)].astype(float)


def attach(days, oi: pd.DataFrame, lag) -> pd.DataFrame:
    """The OI row for each trade: lag 0 = the session's own close, 1 = the session before (per row or one value)."""
    idx = pd.Index(oi.index)
    pos = idx.searchsorted(pd.Index([str(d)[:10] for d in days]), side="right") - 1    # the session itself (or last before)
    lag = np.broadcast_to(np.asarray(lag, dtype=int), pos.shape)
    pos = pos - lag
    vals = oi.to_numpy()
    out = np.full((len(pos), vals.shape[1]), np.nan)
    ok = pos >= 0
    out[ok] = vals[pos[ok]]
    return pd.DataFrame(out, columns=oi.columns)


def build(path_out: Path, chains, bars) -> pd.DataFrame:
    spot = {b["day"]: float(b["close"]) for b in bars}
    t = table(load(chains), spot)
    t.to_parquet(path_out)
    return t
