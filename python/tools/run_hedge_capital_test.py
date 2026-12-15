"""Hedged overnight trades sized by capital: as many lots as Rs 2.5 lakh of margin holds, no limit on the risk at the
stop. A book that has lost money sizes on what is left.

  python tools/run_hedge_capital_test.py     # after run_hedge_test.py's inputs -> data/lab/hedge_capital_test.json

Margin of one hedged lot: the most it can lose at expiry plus 2% of the notional for every sold option (as the labs and the
live books count a spread). The hedge is bought with the entry: until it is there a sold option needs its full margin.
"""

from __future__ import annotations

import json
import sys
import time
from datetime import date
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "tools"))

import numpy as np  # noqa: E402
import pandas as pd  # noqa: E402

from optionselling import multiday_lab as ml  # noqa: E402
from run_hedge_test import CAP, LAB, WIDTHS, Walker, lots_for, naked, show, stats, strike_of, wing_net  # noqa: E402
from run_multiday_retrain import MULT  # noqa: E402

EXPOSURE = 0.02


def most_it_can_lose(legs) -> float:
    """Rupees a lot at expiry, legs [(sign x units, strike, is_call, price)]; every sold option must be covered."""
    pts = [0.0, *sorted({x for _, x, _, _ in legs}), max(x for _, x, _, _ in legs) * 2]
    pay = [sum(q * (max(u - x if c else x - u, 0.0) - p) for q, x, c, p in legs) for u in pts]
    return max(-min(pay) * MULT, 0.0)


def margin_of(legs, spot) -> float:
    sold = sum(-q for q, *_ in legs if q < 0)
    return most_it_can_lose(legs) + EXPOSURE * spot * MULT * sold


def full(t: list[dict]) -> dict:
    s = stats(t)
    for p, v in s.items():
        v["lots"] = float(np.mean([x["lots"] for x in t])) if t else 0.0
        v["max_loss"] = float(max((x["most"] for x in t), default=0.0))
    return s


def tell(name, s, t):
    show(name, s)
    net = np.cumsum([x["net"] for x in sorted(t, key=lambda x: x["day"])]) if t else np.zeros(1)
    dd = float((net - np.maximum.accumulate(np.r_[0.0, net])[1:]).min())
    y = pd.Series({}, dtype=float) if not t else pd.DataFrame(t).groupby(lambda i: t[i]["day"][:4])["net"].sum()
    s["all"] = {"net": float(net[-1]), "dd": dd, "lowest": float(min(net.min(), 0)), "years": y.round().to_dict()}
    print(f"    all years {net[-1]:,.0f}, deepest fall {dd:,.0f}, account low {min(net.min(), 0):,.0f}, lots {np.mean([x['lots'] for x in t]):.1f} "
          f"(max {max(x['lots'] for x in t)}), most one trade could lose {max(x['most'] for x in t):,.0f}; "
          f"by year { {k: round(v) for k, v in y.items()} }", flush=True)


def btst(lab, f, name, res) -> None:
    import run_btst_v2_lab as b2
    mkt, surf = lab.mkt, lab.setup.prices.surfaces
    d = pd.read_parquet(LAB / f / "predicted.parquet")
    d["day"] = d["day"].astype(str)
    d = d[(d["day"] >= "2021-01-01") & np.isfinite(d["p_dl"])]
    if "slot" not in d:
        d["slot"] = "15:20"
    rows = b2.first_slot(d, "p_dl", 0.0)
    print(name)
    res[name] = {}
    plans = {"no hedge, 2% / 3% (as live)": [], **{f"hedge {w}, 2% / 3%": [] for w in WIDTHS}, **{f"hedge {w}, full capital": [] for w in WIDTHS}}
    lost = dict.fromkeys(WIDTHS, 0.0)                     # the book's closed result, when it is a loss
    for r in rows.itertuples():
        n2 = lots_for(r.risk, r.margin_lot)
        base = r.gross - r.costs
        k = strike_of(r.leg0)
        call = r.side < 0
        exp = r.expiry if isinstance(r.expiry, date) else date.fromisoformat(str(r.expiry)[:10])
        if n2:
            plans["no hedge, 2% / 3% (as live)"].append({"day": r.day, "net": n2 * base, "lots": n2, "most": 0})
        for w in WIDTHS:
            if r.instrument != "sell":
                continue                              # the hedged book trades sold options with their hedge only
            stop = r.reason in ("stop", "trail", "premium_stop")
            one = base + wing_net(mkt, surf, exp, k, call, r.side > 0, w, int(r.entry_i), int(r.exit_i), float(r.spot_out), stop)
            x = k + w if call else k - w
            i = int(r.entry_i)
            p = float(np.asarray(surf.price_path(mkt.days[int(mkt.day_id[i])], exp, mkt.ts[i:i + 1], mkt.o[i:i + 1],
                                                 mkt.vix[i:i + 1], x, call))[0])
            legs = [(-1, k, call, float(r.in0)), (1, x, call, p)]
            m, most = margin_of(legs, float(r.spot_in)), most_it_can_lose(legs)
            if n2:
                plans[f"hedge {w}, 2% / 3%"].append({"day": r.day, "net": n2 * one, "lots": n2, "most": n2 * most})
            n = int(max(CAP + min(lost[w], 0.0), 0.0) // m)
            if n:
                lost[w] += n * one
                plans[f"hedge {w}, full capital"].append({"day": r.day, "net": n * one, "lots": n, "most": n * most})
    for k, t in plans.items():
        res[name][k] = full(t)
        tell(k, res[name][k], t)


def multiday(lab, res) -> None:
    from run_multiday_lab import CHAINS
    raw = ml.load_chains([CHAINS / "nifty_fo_eod_2015_2023.csv", CHAINS / "nifty_fo_eod.csv"])
    raw = raw[(raw["instrument"] == "OPT") & (raw["day"] >= "2020-12-25")]
    real = {(d, e, float(k), str(c)): float(p) for d, e, k, c, p, n in
            zip(raw["day"], raw["expiry"], raw["strike"], raw["kind"], raw["close"], raw["contracts"]) if n > 0 and p > 0}
    df = pd.read_parquet(LAB / "multiday" / "predicted_live_exits.parquet")
    df = df[np.isfinite(df["p_old"])]
    best = df.loc[df.groupby(["day", "slot"])["p_old"].idxmax()]
    best = best[best["p_old"] > 0].sort_values(["expiry", "day"]).copy()
    w, exp = Walker(lab, real), None
    out = {k: [] for k in (None, *WIDTHS)}
    for r in best.itertuples():
        if r.expiry != exp:
            w.cache, exp = {}, r.expiry
        legs = json.loads(r.legs_json)
        nk, d0, e = naked(legs), date.fromisoformat(r.day), date.fromisoformat(r.expiry)
        for x in out:
            g = w.trade(r, x, "entry" if x else "")
            m, most = r.capital, -r.max_loss if np.isfinite(r.max_loss) else 0.0
            if x and nk:
                a, _ = w.at[d0]
                s = -1 if r.slot == "close" else int(np.searchsorted(w.m.minute[a:w.at[d0][1]], int(r.slot_min)))
                full_legs = [(g_["s"], g_["x"], g_["k"] == "CE", g_["in"]) for g_ in legs]
                full_legs += [(n, q + x if k == "CE" else q - x, k == "CE",
                               float(w.day(d0, e, float(q + x if k == "CE" else q - x), k)[s])) for k, q, n in nk]
                m, most = margin_of(full_legs, r.spot), most_it_can_lose(full_legs)
            out[x].append((g, m, most, bool(nk)))
    for bar, name in ((0.25, "Multi-day, bar 0.25 (Profiles 2, 4)"), (0.0, "Multi-day, bar 0 (Profile 5)")):
        print(name)
        res[name] = {}
        for x in out:
            for size in ("2%",) if x is None else ("2%", "full capital", "full capital, hedged trades only"):
                t, free, lost = [], "", 0.0
                for r, (g, m, most, sold) in sorted(zip(best.itertuples(), out[x]), key=lambda z: (z[0].day, z[0].slot)):
                    if r.p_old <= bar or r.day < free or (r.day == free and r.slot != "close"):
                        continue
                    if size.endswith("only") and not sold:
                        continue                          # nothing to hedge: a bought option can lose all of the capital
                    n = int(max(CAP + min(lost, 0.0), 0.0) // max(m, 1.0))
                    if size == "2%":
                        n = min(int(CAP // max(m, 1.0)), int(0.02 * CAP // r.risk))
                    if n < 1:
                        continue
                    t.append({"day": r.day, "net": n * (g[0] - g[1] - r.costs), "lots": n, "most": n * most})
                    lost += t[-1]["net"]
                    free = g[3].isoformat()
                key = "no hedge, 2% (as live)" if x is None else f"hedge {x} at entry, {size}"
                res[name][key] = full(t)
                tell(key, res[name][key], t)


def main() -> None:
    from optionselling.strategy_lab import load_lab
    t0, res = time.time(), {}
    lab = load_lab()
    btst(lab, "btst_v2", "BTST v2", res)
    btst(lab, "btst", "BTST (first model)", res)
    multiday(lab, res)
    (LAB / "hedge_capital_test.json").write_text(json.dumps(res, indent=1), encoding="utf-8")
    print(f"done {time.time() - t0:.0f}s")


if __name__ == "__main__":
    main()
