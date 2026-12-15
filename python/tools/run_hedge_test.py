"""Every trade that goes overnight hedged: what does it cost, what does it save?  Same trades, same entries, same lots; a
bought option is added beyond each sold one that has none.

  python tools/run_hedge_test.py       # after run_multiday_retrain.py fit -> data/lab/hedge_test.json

Multi-day: live exits (target and stop on the whole position's P and L, 15:27 on the expiry day). The hedge is bought at the
entry, or at 15:27 only when the position is carried overnight. BTST and the intraday model's overnight trades: they leave on
Nifty's level, so the hedged trade leaves at the same minute; the hedge is bought at the entry.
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
from optionselling.charges import DEFAULT_CHARGES, DEFAULT_SLIPPAGE  # noqa: E402
from run_multiday_retrain import BE, LAST, MULT, PERIODS, TIME_EXIT  # noqa: E402

LAB = ROOT / "data" / "lab"
WIDTHS = (100, 200, 300, 500)
CAP = 250_000.0


def naked(legs) -> list[tuple[str, float, int]]:
    """(kind, outermost sold strike, units sold without a bought one) per side."""
    out = []
    for kind in ("CE", "PE"):
        n = sum(g["s"] for g in legs if g["k"] == kind)
        if n < 0:
            sold = [g["x"] for g in legs if g["k"] == kind and g["s"] < 0]
            out.append((kind, max(sold) if kind == "CE" else min(sold), -n))
    return out


class Walker:
    """Minute prices of any contract over the sessions up to its expiry, pulled to the real closes."""

    def __init__(self, lab, real):
        self.m, self.surf, self.real = lab.mkt, lab.setup.prices.surfaces, real
        self.at = {d: (int(a), int(b)) for d, a, b in zip(self.m.days, self.m.starts, self.m.ends)}
        self.days, self.cache = sorted(self.at), {}

    def day(self, d, expiry, x, kind, pulled=True):
        key = (d, expiry, x, kind, pulled)
        if key not in self.cache:
            a, b = self.at[d]
            m = self.m
            p = np.asarray(self.surf.price_path(d, expiry, m.ts[a:b], m.c[a:b], m.vix[a:b], x, kind == "CE"), float)
            c = self.real.get((d.isoformat(), expiry.isoformat(), x, kind)) if pulled and d < expiry else None
            if c is not None:
                p = np.maximum(p + (c - p[-1]) * (m.minute[a:b] + 1) / 375.0, 0.05)
            self.cache[key] = p
        return self.cache[key]

    def trade(self, r, width, when):
        """(gross, costs of the hedge, reason, exit day, overnight?) with the live exits; width None: no hedge."""
        m, legs = self.m, json.loads(r.legs_json)
        expiry, d0 = date.fromisoformat(r.expiry), date.fromisoformat(r.day)
        wings = [(k, x + width if k == "CE" else x - width, n) for k, x, n in naked(legs)] if width else []
        bought = None                                   # the hedges' entry prices once they are bought
        cost, armed, last_pl = 0.0, False, None
        for d in [x for x in self.days if d0 <= x <= expiry]:
            a, b = self.at[d]
            mins = m.minute[a:b].astype(int)
            s = 0
            if d == d0:
                if r.slot == "close":
                    if wings:
                        bought = [self.day(d, expiry, x, k)[-1] for k, x, _ in wings]
                        cost = sum(2 * (20 + 0.001 * p * n * MULT + 0.05 * n * MULT) for p, (_, _, n) in zip(bought, wings))
                    continue
                s = int(np.searchsorted(mins, int(r.slot_min)))
            pl = out = top = 0.0
            for g in legs:
                px = self.day(d, expiry, float(g["x"]), g["k"], d != d0)
                if d == d0:
                    px = np.maximum(px + g["in"] - px[s], 0.05)
                q = g["s"] * MULT
                pl, out = pl + q * (px - g["in"]), out + q * ((np.maximum(px, 1.0) if q < 0 else px) - g["in"])
                top = np.maximum(top, px)
            hedge = [self.day(d, expiry, float(x), k) for k, x, _ in wings]
            carry = int(np.searchsorted(mins, TIME_EXIT))
            if wings and bought is None and when == "entry":
                bought = [h[s] for h in hedge]
                start_h = s
            elif wings and bought is None and d < expiry:
                bought = [h[min(carry, len(h) - 1)] for h in hedge]
                start_h = carry
            else:
                start_h = 0
            if wings and bought is not None:
                for h, p, (_, _, n) in zip(hedge, bought, wings):
                    v = np.where(np.arange(len(h)) >= start_h, n * MULT * (h - p), 0.0)
                    pl, out = pl + v, out + v
                    top = np.maximum(top, np.where(np.arange(len(h)) >= start_h, h, 0.0))
            if not np.isfinite(pl).all():
                return None
            idx = np.arange(len(mins))
            ok = (mins <= LAST) & (idx > s if d == d0 else True)
            stop = ok & (pl <= (0.0 if armed else -r.risk))
            tgt, done = ok & (pl >= r.target), ok & (top <= 1.0)
            end = (mins >= TIME_EXIT) & (d >= expiry)
            hit = np.flatnonzero(stop | tgt | done | end)
            k = hit[0] if len(hit) else None
            has = wings and bought is not None and (k is None or k >= start_h)
            if has and not cost:
                cost = sum(2 * (20 + 0.001 * p * n * MULT + 0.05 * n * MULT) for p, (_, _, n) in zip(bought, wings))
            if k is not None:
                why = "stop" if stop[k] else "target" if tgt[k] else "one_rupee" if done[k] else "expiry"
                g = out[k] - (ml.STOP_SLIP * r.risk if why == "stop" else 0.0)
                return g, cost, why, d, d > d0
            if carry < len(pl) and pl[carry] >= BE * r.risk:
                armed = True
            last_pl = out[-1]
        return None if last_pl is None else (last_pl, cost, "expiry", expiry, True)


def stats(trades: list[dict]) -> dict:
    out = {}
    for p, (lo, hi) in PERIODS.items():
        x = [t for t in trades if lo <= t["day"] <= hi]
        net = np.array([t["net"] for t in x]) if x else np.zeros(1)
        eq = np.cumsum(net)
        out[p] = {"n": len(x), "net": float(net.sum()), "won": float((net > 0).mean() * 100),
                  "dd": float((eq - np.maximum.accumulate(np.r_[0.0, eq])[1:]).min()), "worst": float(net.min()),
                  "worst5": float(np.sort(net)[:5].mean())}
    return out


def show(name, s):
    print(f"  {name:38s}" + " | ".join(f"{p}: n {v['n']:4d} net {v['net']:9,.0f} won {v['won']:3.0f}% dd {v['dd']:8,.0f} "
                                        f"worst {v['worst']:8,.0f}" for p, v in s.items()), flush=True)


def multiday(lab, real, res) -> None:
    df = pd.read_parquet(LAB / "multiday" / "predicted_live_exits.parquet")
    df = df[np.isfinite(df["p_old"])]
    w = Walker(lab, real)
    best = df.loc[df.groupby(["day", "slot"])["p_old"].idxmax()]
    best = best[best["p_old"] > 0].sort_values(["expiry", "day"]).copy()
    plans = {"no hedge (as live)": (None, ""), **{f"hedge {x} pts out, at entry": (x, "entry") for x in WIDTHS},
             **{f"hedge {x} pts out, at 15:27": (x, "carry") for x in WIDTHS}}
    got = {k: [] for k in plans}
    exp = None
    for r in best.itertuples():
        if r.expiry != exp:
            w.cache, exp = {}, r.expiry
        for k, (x, when) in plans.items():
            got[k].append(w.trade(r, x, when))
    ok = np.array([all(got[k][i] is not None for k in plans) for i in range(len(best))])
    print(f"multi-day: {ok.sum()} of {len(best)} picks priced", flush=True)
    best = best[ok].copy()
    for j, k in enumerate(plans):
        g = [x for x, o in zip(got[k], ok) if o]
        best[f"gross_h{j}"] = [x[0] - x[1] for x in g]
        best[f"exit_h{j}"], best[f"exit_day_h{j}"] = [x[2] for x in g], [x[3].isoformat() for x in g]
        best[f"held_h{j}"] = 0
    hedged = df[np.isfinite(df["max_loss"])]
    for bar, name in ((0.25, "Multi-day, bar 0.25 (Profiles 2, 4)"), (0.0, "Multi-day, bar 0 (Profile 5)")):
        print(name)
        res[name] = {}
        for j, k in enumerate(plans):
            res[name][k] = stats(ml.run_book(best, "p_old", bar, variant=f"_h{j}"))
            show(k, res[name][k])
        res[name]["only strategies already hedged"] = stats(ml.run_book(hedged, "p_old", bar, variant="_live"))
        show("only strategies already hedged", res[name]["only strategies already hedged"])


def lots_for(risk, margin):
    n = int(0.02 * CAP // risk) or (1 if risk <= 0.03 * CAP else 0)
    return min(n, int(CAP // max(margin, 1.0)))


def wing_net(mkt, surf, expiry, strike, call, side_up, width, i0, i1, spot_out, stop_fill):
    """Net rupees of one lot of the hedge from bar i0's open to bar i1 at `spot_out`."""
    x = strike + width if call else strike - width

    def px(i, u):
        d = mkt.days[int(mkt.day_id[i])]
        return max(float(np.asarray(surf.price_path(d, expiry, mkt.ts[i:i + 1], np.array([u]), mkt.vix[i:i + 1], x, call))[0]), 0.05)
    a = DEFAULT_SLIPPAGE.fill(px(i0, float(mkt.o[i0])), True)
    b = DEFAULT_SLIPPAGE.fill(px(i1, spot_out), False, stop_fill)
    return MULT * (b - a) - DEFAULT_CHARGES.round_trip(a, b, MULT, True)


def directional(lab, rows, name, res, hedged_rows=None) -> None:
    """rows: chosen trades (one per pick), naked sells get a hedge; hedged_rows: the model's picks among hedged trades."""
    mkt, surf = lab.mkt, lab.setup.prices.surfaces
    plans = {"no hedge (as live)": [], **{f"hedge {x} pts out": [] for x in WIDTHS}}
    sold = 0
    for r in rows.itertuples():
        n = lots_for(r.risk, r.margin_lot)
        if n < 1:
            continue
        base = n * (r.gross - r.costs)
        plans["no hedge (as live)"].append({"day": r.day, "net": base})
        sold += r.instrument == "sell"
        for x in WIDTHS:
            add = 0.0
            if r.instrument == "sell":
                call = r.side < 0
                exp = r.expiry if isinstance(r.expiry, date) else date.fromisoformat(str(r.expiry)[:10])
                add = n * wing_net(mkt, surf, exp, float(r.strike0), call, r.side > 0, x, int(r.entry_i), int(r.exit_i),
                                   float(r.spot_out), r.reason in ("stop", "trail", "premium_stop"))
            plans[f"hedge {x} pts out"].append({"day": r.day, "net": base + add})
    print(f"{name}: {len(plans['no hedge (as live)'])} trades, {sold} of them a sold option on its own")
    res[name] = {k: stats(v) for k, v in plans.items()}
    if hedged_rows is not None:
        t = []
        for r in hedged_rows.itertuples():
            n = lots_for(r.risk, r.margin_lot)
            if n:
                t.append({"day": r.day, "net": n * (r.gross - r.costs)})
        res[name]["model picks only hedged trades"] = stats(t)
    for k, s in res[name].items():
        show(k, s)


def strike_of(leg) -> float:
    """The strike in a lab leg label."""
    import re
    return float(re.search(r"(\d{4,6})(?:\.0)?", str(leg)).group(1))


def main() -> None:
    import run_btst_v2_lab as b2
    import run_profiles as rp
    from run_multiday_lab import CHAINS

    from optionselling.strategy_lab import load_lab
    t0, res = time.time(), {}
    lab = load_lab()
    raw = ml.load_chains([CHAINS / "nifty_fo_eod_2015_2023.csv", CHAINS / "nifty_fo_eod.csv"])
    raw = raw[(raw["instrument"] == "OPT") & (raw["day"] >= "2020-12-25")]
    real = {(d, e, float(k), str(c)): float(p) for d, e, k, c, p, n in
            zip(raw["day"], raw["expiry"], raw["strike"], raw["kind"], raw["close"], raw["contracts"]) if n > 0 and p > 0}
    multiday(lab, real, res)
    hedged_inst = rp.MODES["hedged"]
    for f, name in (("btst_v2", "BTST v2"), ("btst", "BTST (first model)")):
        d = pd.read_parquet(LAB / f / "predicted.parquet")
        d["day"] = d["day"].astype(str)
        d = d[(d["day"] >= "2021-01-01") & np.isfinite(d["p_dl"])]
        if "slot" not in d:
            d["slot"] = "15:20"
        d["strike0"] = [strike_of(x) for x in d["leg0"]]
        directional(lab, b2.first_slot(d, "p_dl", 0.0), name, res, b2.first_slot(d, "p_dl", 0.0, inst=hedged_inst))
    cands, pred = rp.trade_lab_preds()
    pred = pred[pred["day"] >= "2021-01-01"].copy()
    for c in ("style", "side"):
        if c not in pred:
            pred[c] = cands.loc[pred["cand"], c].to_numpy()
    over = pred[pred["style"].isin(["btst", "swing"])].copy()
    over["strike0"] = [strike_of(x) for x in over["leg0"]]
    pick = lambda x: (lambda b: b[b["p_lgbm"] > 0].sort_values("day"))(x.loc[x.groupby("cand")["p_lgbm"].idxmax()])  # noqa: E731
    directional(lab, pick(over), "Intraday model's overnight trades", res, pick(over[over["instrument"].isin(hedged_inst)]))
    (LAB / "hedge_test.json").write_text(json.dumps(res, indent=1), encoding="utf-8")
    print(f"done {time.time() - t0:.0f}s")


if __name__ == "__main__":
    main()
