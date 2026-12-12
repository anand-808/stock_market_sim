"""Profile 2: one system built from every model tested, set to make the most before the test, then tested.

Pieces (each with its walk-forward predictions; nothing is refitted here):
  - intraday trade model (trade lab, LightGBM): intraday signals 09:30-14:30, best instrument and target per signal;
  - BTST model (DL): the best of 48 choices at 15:20, exit by 15:15 next session;
  - multi-day model (average of LightGBM and MLP): the best registered strategy at 09:20, 11:00, 13:00 or the close, held to the weekly
    expiry, stops during the day, moved to cost at +1R.
One book over all of them: capital Rs 2.5 lakh, open margin within capital, at most one intraday and one multi-day
position open and one BTST a day, at most N trades a day. Every combination of pieces, bars and N is run on
1 Jan 2025 - 7 Aug 2026 (the period all three have predictions for, before the test); the one that made the most
with a deepest fall within 25% of capital is Profile 2, then run on 10 Aug - 11 Dec 2026.

Profile 3 is built the same way from hedged trades only (no sold option without a bought one: spreads, iron
condors and butterflies, and option buying), with at least a fifth of its trades option buying.

Profile 1 is the algo with the user's limits at a 0R bar (12 trades, +Rs 8,560 in the test), as reported.
  python tools/run_profiles.py [2] [3]
Writes data/lab/profiles.json (Profile 2) and data/lab/profile3.json.
"""

from __future__ import annotations

import itertools
import json
import sys
from datetime import date, datetime, time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "tools"))

import numpy as np  # noqa: E402
import pandas as pd  # noqa: E402

LAB = ROOT / "data" / "lab"
CAPITAL = 250_000.0
SEL = ("2025-01-01", "2026-08-07")
TEST = ("2026-08-10", "2026-12-11")
MAX_DD_SHARE = 0.25
MIN_BUYING_P3 = 0.20         # Profile 3: at least a fifth of its trades before the test are option buying
CLOSE = time(15, 29)


BUY_INST = ["buy", "debit_spread"]
MODES = {   # instruments a piece may trade: every one, hedged only (no sold option without a bought one), buying only
    "all": None,
    "hedged": ["buy", "debit_spread", "credit_spread", "iron_condor", "iron_butterfly"],
    "buying": BUY_INST,
}


def intraday_pieces(lab, events, modes):
    """{(mode, bar): [trade]} from the intraday trade model, intraday signals only, over both periods."""
    from optionselling import trade_lab as tl
    from optionselling.algo_risk import RiskLimits
    from test_report import fmt_algo_trade

    mkt = lab.mkt
    folder = LAB / "trade_lab"
    cands = pd.read_parquet(folder / "cands.parquet")
    pred = pd.read_parquet(folder / "predicted.parquet")
    pred = pred[cands.loc[pred["cand"], "style"].to_numpy() == "intraday"]
    free = RiskLimits(**tl.FREE_LIMITS)
    col, daily, f = "p_lgbm", tl.eod_daily(mkt), mkt.f
    n_var = pred.groupby("cand").size()

    def iso(i):
        return pd.Timestamp(mkt.ts[int(i)]).isoformat(timespec="minutes")
    out = {}
    for mode in modes:
        pm = pred if MODES[mode] is None else pred[pred["instrument"].isin(MODES[mode])]
        for bar in (0.0, 0.1, 0.2, 0.3):
            tau = {"intraday": bar, "overnight": bar}
            taken, _ = tl.run_book(tl.best_variants(pm, col), cands, mkt, free, events, tau, col, lab.real_setup.charges)
            out[(mode, bar)] = [{"piece": "intraday", "entry": pd.Timestamp(mkt.ts[int(t["entry_i"])]).to_pydatetime(),
                                 "exit": t["exit_dt"], "margin": float(t["book_margin"]), "net": float(t["book_net"]),
                                 "r": float(t["book_net"] / t["risk_rs"]), "buying": t["instrument"] in BUY_INST,
                                 "card": fmt_algo_trade(t, cands, f, daily, mkt, tau, n_var, col, iso)} for t in taken]
            print(f"  intraday {mode} bar {bar}: {len(out[(mode, bar)])} trades", flush=True)
    return out


def btst_pieces(lab, modes):
    import run_btst_lab as bt
    df = pd.read_parquet(LAB / "btst" / "predicted.parquet")
    df["day"] = df["day"].astype(str)
    df = df[df["day"] >= SEL[0]]
    rep = json.loads((LAB / "btst" / "report.json").read_text(encoding="utf-8"))
    col = rep["col"]
    out = {}
    for mode in modes:
        for bar in (0.0, 0.1, 0.2, 0.3):
            tr = bt.book(df, col, bar, inst=MODES[mode])
            cards = [bt.card(t, lab.mkt) for t in tr]
            out[(mode, bar)] = [{"piece": "btst", "entry": datetime.fromisoformat(c["entry_ts"]),
                                 "exit": datetime.fromisoformat(c["exit_ts"]), "margin": float(c["margin"]),
                                 "net": float(t["net"]), "r": float(t["r"]), "buying": c["instrument"] in BUY_INST, "card": c}
                                for t, c in zip(tr, cards)]
            print(f"  btst {mode} bar {bar}: {len(out[(mode, bar)])} trades", flush=True)
    return out


def multiday_pieces(modes):
    from optionselling import multiday_lab as ml
    df = pd.read_parquet(LAB / "multiday" / "predicted.parquet")
    df = df[np.isfinite(df["p_lgbm"]) & (df["day"] >= SEL[0])]
    col = json.loads((LAB / "test_report.json").read_text(encoding="utf-8"))["multiday"]["col"]
    defined = np.isfinite(df["max_loss"])
    sets = {"all": df, "hedged": df[defined], "buying": df[defined & (df["family"] == "buying")]}
    out = {}
    for mode in modes:
        for bar in (0.0, 0.25, 0.5):
            tr = ml.run_book(sets[mode], col, bar, one_at_a_time=False, check_margin=False)
            out[(mode, bar)] = [{"piece": "multiday", "entry": datetime.fromisoformat(t["entry_ts"]),
                                 "exit": datetime.combine(date.fromisoformat(t["exit_day"]), CLOSE), "margin": float(t["margin"]),
                                 "net": float(t["net"]), "r": float(t["r"]), "buying": t["family"] == "buying", "card": t}
                                for t in tr]
            print(f"  multi-day {mode} bar {bar}: {len(out[(mode, bar)])} candidates", flush=True)
    return out


def combine(trades: list[dict], per_day: int, lo: str, hi: str) -> list[dict]:
    """One book: time order; open margin within capital; one intraday and one multi-day open; one BTST a day;
    at most per_day new trades a day."""
    taken, open_ = [], []
    day_count: dict[str, int] = {}
    btst_days = set()
    for t in sorted((t for t in trades if lo <= t["entry"].date().isoformat() <= hi), key=lambda t: (t["entry"], t["piece"])):
        open_ = [q for q in open_ if q["exit"] > t["entry"]]
        d = t["entry"].date().isoformat()
        if day_count.get(d, 0) >= per_day:
            continue
        if t["piece"] in ("intraday", "multiday") and any(q["piece"] == t["piece"] for q in open_):
            continue
        if t["piece"] == "btst" and d in btst_days:
            continue
        if sum(q["margin"] for q in open_) + t["margin"] > CAPITAL:
            continue
        taken.append(t)
        open_.append(t)
        day_count[d] = day_count.get(d, 0) + 1
        if t["piece"] == "btst":
            btst_days.add(d)
    return taken


def summary(tr) -> dict:
    if not tr:
        return {"n": 0, "net": 0, "won": 0.0, "dd": 0, "worst_r": 0.0, "by_piece": {}, "buying_share": 0.0}
    net = np.array([t["net"] for t in sorted(tr, key=lambda t: t["exit"])])
    eq = np.cumsum(net)
    dd = float(np.min(eq - np.maximum.accumulate(np.concatenate([[0.0], eq]))[1:]))
    by = {}
    for t in tr:
        a = by.setdefault(t["piece"], {"n": 0, "net": 0.0, "won": 0})
        a["n"] += 1
        a["net"] += t["net"]
        a["won"] += t["net"] > 0
    return {"n": len(tr), "net": round(float(net.sum())), "won": round(float(np.mean(net > 0) * 100), 1), "dd": round(dd),
            "worst_r": round(float(min(t["r"] for t in tr)), 2), "buying_share": float(np.mean([t["buying"] for t in tr])),
            "by_piece": {k: {"n": v["n"], "net": round(v["net"]), "won": round(100 * v["won"] / v["n"], 1)} for k, v in by.items()}}


def what(t) -> str:
    c = t["card"]
    if t["piece"] == "btst":
        return f"{c['name']} {'up' if c['side'] > 0 else 'down'}"
    if t["piece"] == "multiday":
        return c["key"].replace("_", " ")
    return str(c.get("name") or c.get("instrument") or "intraday")


def build_profile(pieces: dict, modes: list[str], min_buying: float) -> dict:
    """Every combination of the pieces (each off or in one of `modes` at one of its bars) and trades a day on the
    selection period; the most profit with a deepest fall within MAX_DD_SHARE of capital and at least `min_buying`
    of its trades buying, then the test."""
    opts = {k: [None] + [mb for mb in v if mb[0] in modes] for k, v in pieces.items()}

    def trades_of(g):
        return [t for k in ("intraday", "btst", "multiday") if g[k] is not None for t in pieces[k][tuple(g[k])]]
    grid = []
    for ib, bb, mb, n in itertools.product(opts["intraday"], opts["btst"], opts["multiday"], (1, 2, 3, 4, 6)):
        if ib is None and bb is None and mb is None:
            continue
        g = {"intraday": ib, "btst": bb, "multiday": mb, "per_day": n}
        tr = combine(trades_of(g), n, *SEL)
        s = summary(tr)
        g.update({k: s[k] for k in ("n", "net", "won", "dd", "worst_r")}, buying=round(100 * s["buying_share"], 1))
        grid.append(g)
    ok = [g for g in grid if -g["dd"] <= MAX_DD_SHARE * CAPITAL and g["buying"] >= 100 * min_buying and g["n"] >= 20] or grid
    best = max(ok, key=lambda g: g["net"])
    print("chosen", best, flush=True)
    trades = trades_of(best)
    sel_tr, test_tr = combine(trades, best["per_day"], *SEL), combine(trades, best["per_day"], *TEST)
    alone = {}
    for k in pieces:
        for (mode, b), tr in pieces[k].items():
            if mode in modes:
                alone[f"{k}:{mode}:{b}"] = {"piece": k, "mode": mode, "bar": b, "sel": summary(combine(tr, 99, *SEL)),
                                            "test": summary(combine(tr, 99, *TEST))}
    top = sorted(ok, key=lambda g: -g["net"])[:8]
    for g in top:
        g["test"] = {k: v for k, v in summary(combine(trades_of(g), g["per_day"], *TEST)).items() if k != "by_piece"}
    s_sel, s_test = summary(sel_tr), summary(test_tr)
    print("selection", s_sel, "\ntest", s_test, flush=True)
    cards = [{"piece": t["piece"], "day": t["entry"].date().isoformat(), "net": round(t["net"]), "buying": t["buying"],
              "card": t["card"]} for t in test_tr]
    every = [{"piece": t["piece"], "day": t["entry"].date().isoformat(), "exit": t["exit"].date().isoformat(),
              "net": round(t["net"]), "r": round(t["r"], 2), "what": what(t), "buying": t["buying"]} for t in sel_tr + test_tr]
    return {"chosen": best, "sel": s_sel, "test": s_test, "grid_top": top, "alone": alone, "trades": cards, "all": every,
            "periods": {"sel": SEL, "test": TEST}, "max_dd_share": MAX_DD_SHARE, "min_buying": min_buying,
            "modes": modes, "combos": len(grid)}


def main() -> None:
    from optionselling.strategy_lab import load_lab
    from test_report import load_events
    lab = load_lab()
    events = load_events(date(2025, 1, 1), date(2026, 12, 11))
    modes = list(MODES)
    pieces = {"intraday": intraday_pieces(lab, events, modes), "btst": btst_pieces(lab, modes),
              "multiday": multiday_pieces(modes)}
    which = sys.argv[1:] or ["2", "3"]
    if "2" in which:
        out = build_profile(pieces, ["all"], 0.0)
        (LAB / "profiles.json").write_text(json.dumps(out, default=str), encoding="utf-8")
    if "3" in which:
        out = build_profile(pieces, ["hedged", "buying"], MIN_BUYING_P3)
        (LAB / "profile3.json").write_text(json.dumps(out, default=str), encoding="utf-8")
    print("written", flush=True)


if __name__ == "__main__":
    main()
