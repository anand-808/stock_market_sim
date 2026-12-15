"""The saved profiles, each chosen before the test, then tested; with every trade since 2021 for the year tables.

Pieces (each with its walk-forward predictions; nothing is refitted here):
  - intraday trade model (trade lab, LightGBM): the best instrument and target per signal; "intraday" style = the
    six intraday rules 09:30-14:30, "all" = also the daily rules and the 15:20 iron condor / butterfly (Profile 1);
  - BTST model (MLP): the best of 48 choices at 15:20, exit by 15:15 next session;
  - multi-day model (MLP): the best registered strategy at 09:20, 11:00, 13:00 or the close, held to the weekly
    expiry, stops during the day, moved to cost at +1.5R.
Each piece is off, or on in one mode (every instrument / hedged only / buying only) at one bar. One book over them:
capital Rs 2.5 lakh, open margin within capital, one intraday and N multi-day positions open, one BTST a day, at
most M new trades a day.

  Profile 1: the intraday model inside the user's limits at a 0R bar (saved by the user, no search). Each year and
             the test are booked from a fresh start, as the report's test was.
  Profile 2: every combination on 1 Jan 2025 - 7 Aug 2026, the most profit with a deepest fall within 25% of capital.
  Profile 3: the same from hedged trades only, with at least a fifth of them option buying.
  Profile 4: Profile 2's multi-day and BTST settings kept, with intraday trades added (at least one a month) and up to
             3 multi-day positions open; the additions chosen on 1 Jan 2021 - 7 Aug 2026 (every year all three
             models have walk-forward predictions for), the most profit with a deepest fall at most 10% deeper than
             Profile 2's settings alone over the same years (Rs 62,235: just inside 25% of capital, and every
             setting with an intraday trade a month falls further).
Predictions: intraday 2021-2024 from tools/run_trade_lab.py years, 2025 on from its fit stage; BTST from 2020;
multi-day from 2021.

  python tools/run_profiles.py [1] [2] [3] [4]
Writes data/lab/profile1.json, profiles.json (Profile 2), profile3.json, profile4.json.

  python tools/run_profiles.py v2
BTST v2 versions of Profiles 2-4 (Profile 1 has no BTST): each profile's chosen settings kept exactly (pieces,
modes, bars, trades a day, multi-day positions open), its BTST trades swapped for BTST v2's (same mode and bar;
entry 15:00-15:30, out by 09:30; tools/run_btst_v2_lab.py). Writes data/lab/profileN_v2.json; the originals stay.
"""

from __future__ import annotations

import itertools
import json
import os
import sys
from datetime import date, datetime, time, timedelta
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
from optionselling.underlyings import ACTIVE as _UNDERLYING  # noqa: E402

LAB_DIR = _UNDERLYING.lab_dir   # data/lab for Nifty, data/lab/banknifty for Bank Nifty
sys.path.insert(0, str(ROOT / "tools"))

import numpy as np  # noqa: E402
import pandas as pd  # noqa: E402

LAB = LAB_DIR
CAPITAL = 250_000.0
EARLY = "2021-01-01"
SEL = ("2025-01-01", "2026-08-07")
SEL4 = (EARLY, "2026-08-07")
TEST = ("2026-08-10", "2026-12-11")
MAX_DD_SHARE = 0.25
MIN_BUYING_P3 = 0.20         # Profile 3: at least a fifth of its trades before the test are option buying
MIN_INTRADAY_P4 = 1.0        # Profile 4: at least one intraday trade a month on average before the test
BASE_DD_SLACK = 1.10         # Profile 4: its deepest fall at most 10% deeper than Profile 2's settings alone
CLOSE = time(15, 29)
# OI=multiday,btst,intraday (any of them): use those models' predictions with the open interest inputs
# (predicted_oi.parquet, from the labs' fit_oi stages) and write profileN_oi.json beside the current files
OI_MODELS = {m for m in os.environ.get("OI", "").split(",") if m}
OI_SFX = "_oi" if OI_MODELS else ""
OUTFILE = {n: f.replace(".json", OI_SFX + ".json") for n, f in
           {1: "profile1.json", 2: "profiles.json", 3: "profile3.json", 4: "profile4.json"}.items()}


def sfx(model: str) -> str:
    return "_oi" if model in OI_MODELS else ""

BUY_INST = ["buy", "debit_spread"]
MODES = {   # instruments a piece may trade: every one, hedged only (no sold option without a bought one), buying only
    "all": None,
    "hedged": ["buy", "debit_spread", "credit_spread", "iron_condor", "iron_butterfly"],
    "buying": BUY_INST,
}


def trade_lab_preds():
    folder = LAB / "trade_lab"
    cands = pd.read_parquet(folder / "cands.parquet")
    pred = pd.concat([pd.read_parquet(folder / f"predicted_years{sfx('intraday')}.parquet"),
                      pd.read_parquet(folder / f"predicted{sfx('intraday')}.parquet")],
                     ignore_index=True)
    pred["day"] = pd.to_datetime(pred["day"]).dt.date.astype(str)
    return cands, pred


def intraday_pieces(lab, events, modes, styles=("intraday", "all")):
    """{(mode, bar, style): [trade]} from the intraday trade model with only sizing and margin as limits."""
    from optionselling import trade_lab as tl
    from optionselling.algo_risk import RiskLimits
    from test_report import fmt_algo_trade

    mkt = lab.mkt
    cands, pred = trade_lab_preds()
    pred = pred[pred["day"] >= EARLY]
    free = RiskLimits(**tl.FREE_LIMITS)
    col, daily, f = "p_lgbm", tl.eod_daily(mkt), mkt.f
    n_var = pred.groupby("cand").size()

    def iso(i):
        return pd.Timestamp(mkt.ts[int(i)]).isoformat(timespec="minutes")
    out = {}
    for style in styles:
        ps = pred[cands.loc[pred["cand"], "style"].to_numpy() == "intraday"] if style == "intraday" else pred
        for mode in modes:
            pm = ps if MODES[mode] is None else ps[ps["instrument"].isin(MODES[mode])]
            for bar in (0.0, 0.1, 0.2, 0.3):
                tau = {"intraday": bar, "overnight": bar}
                taken, _ = tl.run_book(tl.best_variants(pm, col), cands, mkt, free, events, tau, col, lab.real_setup.charges)
                out[(mode, bar, style)] = [lab_trade(t, fmt_algo_trade(t, cands, f, daily, mkt, tau, n_var, col, iso), mkt)
                                           for t in taken]
                print(f"  intraday {style} {mode} bar {bar}: {len(out[(mode, bar, style)])} trades", flush=True)
    return out


def lab_trade(t, card, mkt) -> dict:
    return {"piece": "intraday", "entry": pd.Timestamp(mkt.ts[int(t["entry_i"])]).to_pydatetime(),
            "exit": t["exit_dt"], "margin": float(t["book_margin"]), "net": float(t["book_net"]),
            "r": float(t["book_net"] / t["risk_rs"]), "buying": t["instrument"] in BUY_INST, "card": card}


def btst_pieces(lab, modes):
    import run_btst_lab as bt
    df = pd.read_parquet(LAB / "btst" / f"predicted{sfx('btst')}.parquet")
    df["day"] = df["day"].astype(str)
    df = df[df["day"] >= EARLY]
    col = json.loads((LAB / "btst" / "report.json").read_text(encoding="utf-8"))["col"]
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


def btst_v2_pieces(lab, modes, bars=(0.0, 0.1, 0.2, 0.3)):
    """BTST v2's trades as a profile piece (piece "btst", so a book still takes one BTST a day)."""
    import run_btst_lab as bt
    import run_btst_v2_lab as b2
    df = pd.read_parquet(LAB / "btst_v2" / "predicted.parquet")
    df["day"] = df["day"].astype(str)
    df = df[df["day"] >= EARLY]
    col = json.loads((LAB / "btst_v2" / "report.json").read_text(encoding="utf-8"))["col"]
    out = {}
    for mode in modes:
        for bar in bars:
            tr = b2.book(df, col, bar, inst=MODES[mode])
            cards = [dict(bt.card(t, lab.mkt), model="BTST v2", slot=t["row"].slot) for t in tr]
            out[(mode, bar)] = [{"piece": "btst", "entry": datetime.fromisoformat(c["entry_ts"]),
                                 "exit": datetime.fromisoformat(c["exit_ts"]), "margin": float(c["margin"]),
                                 "net": float(t["net"]), "r": float(t["r"]), "buying": c["instrument"] in BUY_INST, "card": c}
                                for t, c in zip(tr, cards)]
            print(f"  btst v2 {mode} bar {bar}: {len(out[(mode, bar)])} trades", flush=True)
    return out


def multiday_pieces(modes):
    from optionselling import multiday_lab as ml
    df = pd.read_parquet(LAB / "multiday" / f"predicted{sfx('multiday')}.parquet")
    df = df[np.isfinite(df["p_lgbm"]) & (df["day"] >= EARLY)]
    rep = LAB / "test_report.json"          # Bank Nifty has no test report: Nifty's choice of column, made before its test
    rep = rep if rep.exists() else ROOT / "data" / "lab" / "test_report.json"
    col = json.loads(rep.read_text(encoding="utf-8"))["multiday"]["col"]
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


def combine(trades: list[dict], per_day: int, lo: str, hi: str, md_open: int = 1) -> list[dict]:
    """One book: time order; open margin within capital; one intraday and md_open multi-day positions open; one BTST
    a day; at most per_day new trades a day."""
    taken, open_ = [], []
    day_count: dict[str, int] = {}
    btst_days = set()
    for t in sorted((t for t in trades if lo <= t["entry"].date().isoformat() <= hi), key=lambda t: (t["entry"], t["piece"])):
        open_ = [q for q in open_ if q["exit"] > t["entry"]]
        d = t["entry"].date().isoformat()
        if day_count.get(d, 0) >= per_day:
            continue
        if t["piece"] == "intraday" and any(q["piece"] == "intraday" for q in open_):
            continue
        if t["piece"] == "multiday" and sum(q["piece"] == "multiday" for q in open_) >= md_open:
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
    return f"{c.get('name') or c.get('instrument')} {'up' if c.get('side', 1) > 0 else 'down'} ({c.get('rule', '')})"


def report(trades_by_chunk: list[list[dict]], sel: tuple[str, str]) -> dict:
    """Every trade since 2021 in one list (each chunk booked on its own), the test's cards, and the year table."""
    every = [t for ch in trades_by_chunk for t in ch]
    test_tr = [t for t in every if t["entry"].date().isoformat() >= TEST[0]]
    sel_tr = [t for t in every if sel[0] <= t["entry"].date().isoformat() <= sel[1]]
    years = []
    for y in range(int(EARLY[:4]), int(TEST[1][:4]) + 1):
        ty = [t for t in every if t["entry"].year == y]
        s = summary(ty)
        years.append({"year": y, "used_to_choose": sel[0][:4] <= str(y) <= sel[1][:4], **{k: v for k, v in s.items()}})
    return {
        "sel": summary(sel_tr), "test": summary(test_tr), "years": years,
        "trades": [{"piece": t["piece"], "day": t["entry"].date().isoformat(), "net": round(t["net"]), "buying": t["buying"],
                    "card": t["card"]} for t in test_tr],
        "all": [{"piece": t["piece"], "day": t["entry"].date().isoformat(), "exit": t["exit"].date().isoformat(),
                 "net": round(t["net"]), "r": round(t["r"], 2), "what": what(t), "buying": t["buying"]} for t in every],
        "periods": {"sel": sel, "test": TEST, "early": EARLY}}


def chunks(sel: tuple[str, str]) -> list[tuple[str, str]]:
    """The periods booked one after another: before the selection period (if any), the selection period, the test."""
    out = []
    if sel[0] > EARLY:
        out.append((EARLY, (date.fromisoformat(sel[0]) - timedelta(days=1)).isoformat()))
    return out + [sel, TEST]


def build_profile(pieces: dict, modes: list[str], min_buying: float = 0.0, sel=SEL, styles=("intraday",),
                  fixed: dict | None = None, need_intraday: float = 0.0, md_opens=(1,), per_days=(1, 2, 3, 4, 6),
                  base: dict | None = None) -> dict:
    """Every combination of the pieces (each off or in one of `modes`; `fixed` pins some) and trades a day on `sel`;
    the most profit with a deepest fall within MAX_DD_SHARE of capital (or, with `base`, no deeper than the base
    settings' own), at least `min_buying` of its trades buying and at least `need_intraday` intraday trades a month."""
    opts = {
        "intraday": [None] + [k for k in pieces["intraday"] if k[0] in modes and k[2] in styles],
        "btst": [None] + [k for k in pieces["btst"] if k[0] in modes],
        "multiday": [None] + [k for k in pieces["multiday"] if k[0] in modes],
    }
    if fixed:
        opts.update({k: [v] for k, v in fixed.items()})
    if need_intraday:
        opts["intraday"] = [k for k in opts["intraday"] if k is not None]
    months = (date.fromisoformat(sel[1]) - date.fromisoformat(sel[0])).days / 30.44

    def trades_of(g):
        return [t for k in ("intraday", "btst", "multiday") if g[k] is not None for t in pieces[k][tuple(g[k])]]
    grid = []
    for ib, bb, mb, n, mo in itertools.product(opts["intraday"], opts["btst"], opts["multiday"], per_days, md_opens):
        if ib is None and bb is None and mb is None:
            continue
        g = {"intraday": ib, "btst": bb, "multiday": mb, "per_day": n, "md_open": mo}
        tr = combine(trades_of(g), n, *sel, md_open=mo)
        s = summary(tr)
        g.update({k: s[k] for k in ("n", "net", "won", "dd", "worst_r")}, buying=round(100 * s["buying_share"], 1),
                 intraday_n=s["by_piece"].get("intraday", {}).get("n", 0))
        grid.append(g)
    base_s = None
    if base:
        base_s = summary(combine(trades_of(base), base["per_day"], *sel, md_open=base.get("md_open", 1)))
        print("base", {k: base_s[k] for k in ("n", "net", "dd")}, flush=True)
    dd_cap = -base_s["dd"] * BASE_DD_SLACK if base_s else MAX_DD_SHARE * CAPITAL
    ok = [g for g in grid if -g["dd"] <= dd_cap and g["buying"] >= 100 * min_buying and g["n"] >= 20
          and g["intraday_n"] >= need_intraday * months]
    if not ok:
        print("  no combination within the limits: the most profit of all", flush=True)
        ok = grid
    best = max(ok, key=lambda g: g["net"])
    print("chosen", best, flush=True)
    trades = trades_of(best)
    rep = report([combine(trades, best["per_day"], lo, hi, md_open=best["md_open"]) for lo, hi in chunks(sel)], sel)
    alone = {}
    for k in pieces:
        for key, tr in pieces[k].items():
            if key[0] in modes and (k != "intraday" or key[2] in styles):
                alone[f"{k}:{':'.join(map(str, key))}"] = {"piece": k, "mode": key[0], "bar": key[1],
                                                          "style": key[2] if k == "intraday" else None,
                                                          "sel": summary(combine(tr, 99, *sel, md_open=99)),
                                                          "test": summary(combine(tr, 99, *TEST, md_open=99))}
    top = sorted(ok, key=lambda g: -g["net"])[:8]
    for g in top:
        g["test"] = {k: v for k, v in summary(combine(trades_of(g), g["per_day"], *TEST, md_open=g["md_open"])).items()
                     if k != "by_piece"}
    print("selection", rep["sel"], "\ntest", rep["test"], flush=True)
    base_out = None
    if base_s:
        base_rep = report([combine(trades_of(base), base["per_day"], lo, hi, md_open=base.get("md_open", 1))
                           for lo, hi in chunks(sel)], sel)
        base_out = {"sel": {k: v for k, v in base_s.items()}, "test": base_rep["test"], "years": base_rep["years"]}
    return {"chosen": best, "grid_top": top, "alone": alone, "max_dd_share": MAX_DD_SHARE, "min_buying": min_buying,
            "base": base_out, "dd_cap": round(dd_cap), "grid": grid if base_s else [],
            "need_intraday": need_intraday, "modes": modes, "combos": len(grid), **rep}


def profile1(lab, events) -> dict:
    """The intraday model inside the user's limits at a 0R bar, every signal style; each year, the part of 2026
    before the test and the test booked from a fresh start (as the report's test was)."""
    from optionselling import trade_lab as tl
    from optionselling.algo_risk import RiskLimits
    from test_report import fmt_algo_trade

    mkt = lab.mkt
    cands, pred = trade_lab_preds()
    col, daily, f = "p_lgbm", tl.eod_daily(mkt), mkt.f
    tau = {"intraday": 0.0, "overnight": 0.0}
    parts = [(f"{y}-01-01", f"{y}-12-31") for y in range(2021, 2026)] + [("2026-01-01", SEL[1]), TEST]
    out = []
    for lo, hi in parts:
        p = pred[(pred["day"] >= lo) & (pred["day"] <= hi)]
        n_var = p.groupby("cand").size()

        def iso(i):
            return pd.Timestamp(mkt.ts[int(i)]).isoformat(timespec="minutes")
        taken, _ = tl.run_book(tl.best_variants(p, col), cands, mkt, RiskLimits(), events, tau, col, lab.real_setup.charges)
        out.append([lab_trade(t, fmt_algo_trade(t, cands, f, daily, mkt, tau, n_var, col, iso), mkt) for t in taken])
        print(f"  profile 1 {lo}..{hi}: {len(taken)} trades, {round(sum(t['book_net'] for t in taken)):,}", flush=True)
    rep = report(out, SEL)
    print("profile 1 test", rep["test"], flush=True)
    return {"chosen": None, "grid_top": [], "alone": {}, "combos": 0, "min_buying": 0, **rep}


def v2_profiles(lab, events) -> None:
    """Profiles 2-4 with BTST v2 in place of the BTST model, everything else as chosen."""
    modes = list(MODES)
    pieces = {"intraday": intraday_pieces(lab, events, modes), "btst": btst_v2_pieces(lab, modes),
              "multiday": multiday_pieces(modes)}
    for n, sel in ((2, SEL), (3, SEL), (4, SEL4)):
        orig = json.loads((LAB / OUTFILE[n]).read_text(encoding="utf-8"))
        g = orig["chosen"]
        if g.get("btst") is None:
            print(f"profile {n} has no BTST piece: no v2 version", flush=True)
            continue
        trades = [t for k in ("intraday", "btst", "multiday") if g.get(k) is not None for t in pieces[k][tuple(g[k])]]
        rep = report([combine(trades, g["per_day"], lo, hi, md_open=g["md_open"]) for lo, hi in chunks(sel)], sel)
        print(f"profile {n} v2: sel {rep['sel']['net']:,} test {rep['test']['net']:,} "
              f"(v1: sel {orig['sel']['net']:,} test {orig['test']['net']:,})", flush=True)
        out = {"chosen": g, "grid_top": [], "alone": {}, "combos": 0, "min_buying": orig.get("min_buying", 0),
               "need_intraday": orig.get("need_intraday", 0), "base": None, "dd_cap": orig.get("dd_cap"),
               "btst_model": "BTST v2", "v1": {k: orig[k] for k in ("sel", "test", "years")}, **rep}
        (LAB / f"profile{n}_v2.json").write_text(json.dumps(out, default=str), encoding="utf-8")


def main() -> None:
    from optionselling.strategy_lab import load_lab
    from test_report import load_events
    if sys.argv[1:] == ["v2"]:
        v2_profiles(load_lab(), load_events(date(2020, 12, 1), date(2026, 12, 11)))
        return
    which = [int(a) for a in sys.argv[1:]] or [1, 2, 3, 4]
    lab = load_lab()
    events = load_events(date(2020, 12, 1), date(2026, 12, 11))
    if 1 in which:
        (LAB / OUTFILE[1]).write_text(json.dumps(profile1(lab, events), default=str), encoding="utf-8")
    if not set(which) & {2, 3, 4}:
        return
    modes = list(MODES)
    pieces = {"intraday": intraday_pieces(lab, events, modes), "btst": btst_pieces(lab, modes),
              "multiday": multiday_pieces(modes)}
    built = {}
    if 2 in which or 4 in which:
        built[2] = build_profile(pieces, ["all"])
    if 3 in which:
        built[3] = build_profile(pieces, ["hedged", "buying"], MIN_BUYING_P3)
    if 4 in which:
        c2 = built[2]["chosen"]
        built[4] = build_profile(pieces, ["all", "hedged", "buying"], sel=SEL4, styles=("intraday", "all"),
                                 fixed={"btst": tuple(c2["btst"]), "multiday": tuple(c2["multiday"])},
                                 need_intraday=MIN_INTRADAY_P4, md_opens=(1, 2, 3), per_days=(2, 3, 4, 6),
                                 base={"intraday": None, "btst": tuple(c2["btst"]), "multiday": tuple(c2["multiday"]),
                                       "per_day": c2["per_day"], "md_open": 1})
    for n, out in built.items():
        if n in which:
            (LAB / OUTFILE[n]).write_text(json.dumps(out, default=str), encoding="utf-8")
    print("written", flush=True)


if __name__ == "__main__":
    main()
