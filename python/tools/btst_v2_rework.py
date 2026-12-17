"""Why BTST v2 loses per trade in 2026, and whether a rework chosen without looking at 2026 fixes it.

  python tools/btst_v2_rework.py            # writes reports/btst_v2_rework/{diagnosis.md,data.json}

Works on history that is already in the repo: the BTST v2 report's 1,262 trades (reports/btst_v2/data.json, one
row per trade with its day, direction, instrument and net) and Nifty's daily bars (optionselling/trained/
nifty_vix_daily.csv). It cannot re-simulate the option legs (that needs the laptop's minute data), so every rework
here is a rule on WHICH of the model's trades to take, applied to the trades as they were booked.

Guard against fitting 2026: the candidate rules are fixed below, before any of them was scored on 2026; the one
chosen is the best on 2021-2025 only, and a walk-forward pick (each year, the best on the years before it) is shown
beside it. 2026 only scores them. The reviewer (tools/review_result.py btst-v2-rework) has the final word.

Also re-estimates the two trades the reviewer flagged for stop exits booked at 15:29 (10 Sep and 21 Oct 2026): with
the lab's 15:27 rule (trade_lab.LAST_EXIT) neither stop could have filled that day, and both nights gapped in the
trade's favour, so the trade runs to 09:30 the next session. Their new nets are estimates from the next day's open
(Black-Scholes at the entry's own implied volatility), until the laptop re-runs the simulation.
"""

from __future__ import annotations

import json
import math
import sys
from pathlib import Path
from typing import Callable

import numpy as np
import pandas as pd

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from optionselling.charges import DEFAULT_CHARGES, DEFAULT_SLIPPAGE  # noqa: E402

REPORT = ROOT / "reports" / "btst_v2" / "data.json"
DAILY = ROOT / "optionselling" / "trained" / "nifty_vix_daily.csv"
OUT = ROOT / "reports" / "btst_v2_rework"
CHOOSE_END = "2025-12-31"
RATE = 0.065


# ---- the market around each trade (only what was known before the 15:00 entry) ------------------------------------

def daily(path: Path = DAILY) -> pd.DataFrame:
    d = pd.read_csv(path, parse_dates=["day"]).set_index("day").sort_index()
    d["on"] = d["open"] / d["close"].shift(1) - 1            # the night into this session (known at its 09:15 open)
    d["night"] = d["open"].shift(-1) / d["close"] - 1        # the night after this session (the trade's night)
    return d


def inputs(d: pd.DataFrame, shift: int = 0) -> pd.DataFrame:
    """Per session, readings from the sessions before it (closes up to yesterday, nights up to this morning).
    shift moves every reading that many sessions later (the reviewer's look-ahead check)."""
    p = pd.DataFrame(index=d.index)
    p["drift60"] = d["on"].rolling(60).mean()
    p["drift40"] = d["on"].rolling(40).mean()
    p["drift80"] = d["on"].rolling(80).mean()
    p["upnights60"] = (d["on"] > 0).rolling(60).mean()
    sma50 = d["close"].rolling(50).mean()
    p["above50"] = (d["close"] > sma50).shift(1)
    p["ret20"] = (d["close"] / d["close"].shift(20) - 1).shift(1)
    p["night_sd20"] = d["on"].rolling(20).std()
    p["night_sd_med"] = p["night_sd20"].rolling(250).median()
    return p.shift(shift) if shift else p


def calm(x, k=1.5):
    return x.night_sd20 <= k * x.night_sd_med


# Fixed before scoring: none, four ways to tell that the overnight drift the up trades live on has gone, a calm-nights
# rule, and the best drift rule with calm nights. Up trades are filtered; down trades are kept (except by calm nights).
RULES: dict[str, Callable] = {
    "none": lambda x: pd.Series(True, index=x.index),
    "drift60": lambda x: ~x.up | (x.drift60 > 0),
    "upnights60": lambda x: ~x.up | (x.upnights60 >= 0.55),
    "sma50": lambda x: ~x.up | (x.above50 == True),  # noqa: E712
    "ret20": lambda x: ~x.up | (x.ret20 > 0),
    "calm": lambda x: calm(x),
    "drift60+calm": lambda x: (~x.up | (x.drift60 > 0)) & calm(x),
}
LABELS = {
    "none": "every trade (as booked)",
    "drift60": "up trades only when the last 60 nights rose on average",
    "upnights60": "up trades only when at least 55% of the last 60 nights rose",
    "sma50": "up trades only when Nifty closed above its 50-day average yesterday",
    "ret20": "up trades only when Nifty rose over the last 20 sessions",
    "calm": "no trade when the last 20 nights' moves are over 1.5x their usual size",
    "drift60+calm": "the drift rule and the calm-nights rule together",
}
# the chosen rule's neighbours (the reviewer's nearby-settings check)
NEARBY: dict[str, Callable] = {
    "drift40+calm": lambda x: (~x.up | (x.drift40 > 0)) & calm(x),
    "drift80+calm": lambda x: (~x.up | (x.drift80 > 0)) & calm(x),
    "drift60+calm1.25": lambda x: (~x.up | (x.drift60 > 0)) & calm(x, 1.25),
    "drift60+calm1.75": lambda x: (~x.up | (x.drift60 > 0)) & calm(x, 1.75),
}


def trades(report: Path = REPORT) -> pd.DataFrame:
    d = json.loads(report.read_text(encoding="utf-8"))
    t = pd.DataFrame(d["all"])
    t["day"] = pd.to_datetime(t["day"])
    t["year"] = t["day"].dt.year
    t["up"] = t["what"].str.endswith(" up")
    t["instrument"] = t["what"].str.rsplit(" ", n=1).str[0]
    return t


def with_inputs(t: pd.DataFrame, d: pd.DataFrame, shift: int = 0) -> pd.DataFrame:
    return t.join(inputs(d, shift), on="day").join(d[["night"]], on="day")


def keep(t: pd.DataFrame, rule: Callable) -> pd.Series:
    return rule(t).fillna(True).astype(bool)


# ---- the two late exits --------------------------------------------------------------------------------------------

def _n(x: float) -> float:
    return 0.5 * (1 + math.erf(x / math.sqrt(2)))


def _bs(s: float, k: float, t: float, v: float, call: bool) -> float:
    d1 = (math.log(s / k) + (RATE + v * v / 2) * t) / (v * math.sqrt(t))
    d2 = d1 - v * math.sqrt(t)
    return s * _n(d1) - k * math.exp(-RATE * t) * _n(d2) if call else k * math.exp(-RATE * t) * _n(-d2) - s * _n(-d1)


def _iv(price: float, s: float, k: float, t: float, call: bool) -> float:
    lo, hi = 0.01, 3.0
    for _ in range(80):
        m = (lo + hi) / 2
        lo, hi = (lo, m) if _bs(s, k, t, m, call) > price else (m, hi)
    return (lo + hi) / 2


def late_exits(report: Path = REPORT, d: pd.DataFrame | None = None) -> list[dict]:
    """The report's trades whose exit was booked after 15:27 on the entry day, re-estimated under the 15:27 rule:
    the stop waits for the next session; at its open either it gapped through (stop at the open) or the trade runs to
    09:30 (priced at the open, the nearest price in the repo). Returns the corrected cards with an "estimated" note."""
    d = daily() if d is None else d
    out = []
    for c in (x["card"] for x in json.loads(report.read_text(encoding="utf-8"))["trades"]):
        if not (c["exit_ts"][:10] == c["day"] and c["exit_ts"][11:16] > "15:27"):
            continue
        nxt = d.index[d.index > pd.Timestamp(c["day"])][0]
        s1 = float(d.loc[nxt, "open"])
        side = c["side"]
        gapped = (s1 >= c["stop"]) if side < 0 else (s1 <= c["stop"])
        hit_target = (d.loc[nxt, "low"] <= c["target"]) if side < 0 else (d.loc[nxt, "high"] >= c["target"])
        expiry = pd.Timestamp(c["expiry"]) + pd.Timedelta(hours=15, minutes=30)
        t0 = (expiry - pd.Timestamp(c["entry_ts"])).total_seconds() / (365 * 86400)
        t1 = (expiry - (nxt + pd.Timedelta(hours=9, minutes=30))).total_seconds() / (365 * 86400)
        legs, gross, costs = [], 0.0, 0.0
        for leg in c["legs"]:
            sign = -1 if leg["leg"].startswith("-") else 1
            k, call = float(leg["leg"][1:-2]), leg["leg"].endswith("CE")
            v = _iv(leg["in"], c["spot_in"], k, t0, call)
            mid = _bs(s1, k, t1, v, call)
            out_px = DEFAULT_SLIPPAGE.fill(max(mid, 0.05), buying=sign < 0, stop=gapped)
            gross += sign * (out_px - leg["in"]) * c["qty"]
            costs += DEFAULT_CHARGES.round_trip(leg["in"], out_px, c["qty"], long=sign > 0)
            legs.append({**leg, "out": round(out_px, 2)})
        net = round(gross - costs)
        out.append({**c, "legs": legs, "gross": round(gross), "costs": round(costs), "net": net,
                    "reason": "stop" if gapped else "time", "spot_out": s1,
                    "exit_ts": f"{nxt.date()}T{'09:15' if gapped else '09:30'}",
                    "was": {"net": c["net"], "exit_ts": c["exit_ts"], "reason": c["reason"]},
                    "estimated": (f"re-estimated under the 15:27 rule from the {nxt.date()} open "
                                  f"(Nifty {s1:,.2f}, stop {c['stop']:,.1f}"
                                  + ("" if not hit_target else "; the target may also have been reached") + ")")})
    return out


# ---- scoring -------------------------------------------------------------------------------------------------------

def fall(nets) -> float:
    eq = np.cumsum(np.asarray(nets, dtype=float))
    return float((eq - np.maximum.accumulate(np.concatenate([[0.0], eq]))[1:]).min()) if len(eq) else 0.0


def score(t: pd.DataFrame) -> dict:
    a, b = t[t["day"] <= CHOOSE_END], t[t["day"] > CHOOSE_END]
    return {"n_choose": int(len(a)), "net_choose": float(a.net.sum()), "per_choose": float(a.net.mean()),
            "fall_choose": fall(a.net), "worst_year_choose": float(a.groupby("year").net.sum().min()),
            "n_2026": int(len(b)), "net_2026": float(b.net.sum()),
            "per_2026": float(b.net.mean()) if len(b) else 0.0, "fall_2026": fall(b.net)}


def choose(t: pd.DataFrame, rules: dict[str, Callable] = RULES, upto: str = CHOOSE_END) -> str:
    """The rule with the best total before `upto` (ties: the plainer one, as listed)."""
    a = t[t["day"] <= upto]
    best, val = None, -np.inf
    for k, r in rules.items():
        v = float(a[keep(a, r)].net.sum())
        if v > val + 1e-9:
            best, val = k, v
    return best


def walk_forward(t: pd.DataFrame) -> list[dict]:
    rows = []
    for y in range(2022, 2027):
        pick = choose(t, upto=f"{y - 1}-12-31")
        yr = t[t.year == y]
        rows.append({"year": y, "pick": pick, "n": int(keep(yr, RULES[pick]).sum()),
                     "net": float(yr[keep(yr, RULES[pick])].net.sum()), "as_booked": float(yr.net.sum())})
    return rows


def diagnose(t: pd.DataFrame, d: pd.DataFrame) -> dict:
    years = []
    for y, g in t.groupby("year"):
        nights = d.loc[str(y), "night"].dropna()
        up, dn = g[g.up], g[~g.up]
        years.append({
            "year": int(y), "n": int(len(g)), "per_trade": float(g.net.mean()), "net": float(g.net.sum()),
            "up_share": float(g.up.mean()), "nights_up": float((nights > 0).mean()),
            "night_sd": float(nights.std()),
            "up_trades": int(len(up)), "up_per_trade": float(up.net.mean()) if len(up) else 0.0,
            "up_right": float((up.night > 0).mean()) if len(up) else 0.0,
            "down_trades": int(len(dn)), "down_per_trade": float(dn.net.mean()) if len(dn) else 0.0,
            "down_right": float((dn.night < 0).mean()) if len(dn) else 0.0})
    bins = [-1, -0.005, -0.002, 0.002, 0.005, 1]
    names = ["down over 0.5%", "down 0.2-0.5%", "within 0.2%", "up 0.2-0.5%", "up over 0.5%"]
    up = t[t.up].copy()
    up["move"] = pd.cut(up.night, bins, labels=names)
    by_move = up.pivot_table(index="year", columns="move", values="net", aggfunc="mean", observed=False)
    share = up.pivot_table(index="year", columns="move", values="net", aggfunc="size", observed=False)
    share = share.div(share.sum(axis=1), axis=0)
    return {"years": years,
            "up_by_move": {str(y): {k: (None if pd.isna(v) else float(v)) for k, v in r.items()}
                           for y, r in by_move.iterrows()},
            "up_share_by_move": {str(y): {k: float(v) for k, v in r.items()} for y, r in share.iterrows()}}


def run() -> dict:
    d = daily()
    t = with_inputs(trades(), d)
    late = late_exits(d=d)
    fixed = t.copy()
    for c in late:
        fixed.loc[fixed["day"] == pd.Timestamp(c["day"]), "net"] = c["net"]
    rules = {k: {"label": LABELS[k], **score(fixed[keep(fixed, r)])} for k, r in RULES.items()}
    chosen = choose(fixed)
    nearby = {k: score(fixed[keep(fixed, r)]) for k, r in NEARBY.items()}
    shifted = with_inputs(trades(), d, shift=1)
    for c in late:
        shifted.loc[shifted["day"] == pd.Timestamp(c["day"]), "net"] = c["net"]
    return {"made": pd.Timestamp.now().strftime("%Y-%m-%d %H:%M"), "diagnosis": diagnose(fixed, d),
            "late_exits": late, "rules": rules, "chosen": chosen, "nearby": nearby,
            "shifted_choose_net": float(shifted[(shifted.day <= CHOOSE_END) & keep(shifted, RULES[chosen])].net.sum()),
            "walk_forward": walk_forward(fixed)}


def rs(x: float) -> str:
    return ("-" if x < 0 else "") + f"Rs {abs(x):,.0f}"


def markdown(r: dict) -> str:
    L = ["# BTST v2 in 2026: why it loses, and the rework", "", f"Made {r['made']} from the report's trades and Nifty's "
         "daily bars (history in the repo; no option prices were re-simulated).", "",
         "## Why 2026 loses", "",
         "| year | trades | a trade | up trades (sell puts) | Nifty nights up | up trades right | up a trade | "
         "down a trade | night move (sd) |", "|---|---|---|---|---|---|---|---|---|"]
    for y in r["diagnosis"]["years"]:
        L.append(f"| {y['year']} | {y['n']} | {rs(y['per_trade'])} | {y['up_share']:.0%} | {y['nights_up']:.0%} | "
                 f"{y['up_right']:.0%} | {rs(y['up_per_trade'])} | {rs(y['down_per_trade'])} | {y['night_sd']:.2%} |")
    L += ["", "Up trades, average net by the size of the trade's own overnight move:", "",
          "| year | " + " | ".join(next(iter(r["diagnosis"]["up_by_move"].values())).keys()) + " |",
          "|---|" + "---|" * 5]
    for y, row in r["diagnosis"]["up_by_move"].items():
        L.append(f"| {y} | " + " | ".join("" if v is None else rs(v) for v in row.values()) + " |")
    L += ["", "## The two stop exits at 15:29", ""]
    for c in r["late_exits"]:
        L.append(f"* {c['day']} ({c['name']}, {c['legs'][0]['leg']}): was {c['was']['reason']} at "
                 f"{c['was']['exit_ts'][11:]}, {rs(c['was']['net'])}; now {c['reason']} at {c['exit_ts']}, about "
                 f"{rs(c['net'])} ({c['estimated']}).")
    L += ["", "## Reworks (fixed before scoring; chosen on 2021-2025 only)", "",
          "| rule | 2021-25 trades | 2021-25 a trade | 2021-25 deepest fall | 2026 trades | 2026 a trade | 2026 net |",
          "|---|---|---|---|---|---|---|"]
    for k, v in r["rules"].items():
        mark = " (chosen)" if k == r["chosen"] else ""
        L.append(f"| {v['label']}{mark} | {v['n_choose']} | {rs(v['per_choose'])} | {rs(v['fall_choose'])} | "
                 f"{v['n_2026']} | {rs(v['per_2026'])} | {rs(v['net_2026'])} |")
    L += ["", "Walk-forward (each year, the rule with the best total on the years before it):", "",
          "| year | pick | trades | net | as booked |", "|---|---|---|---|---|"]
    for w in r["walk_forward"]:
        L.append(f"| {w['year']} | {w['pick']} | {w['n']} | {rs(w['net'])} | {rs(w['as_booked'])} |")
    return "\n".join(L) + "\n"


def main() -> int:
    r = run()
    OUT.mkdir(parents=True, exist_ok=True)
    (OUT / "data.json").write_text(json.dumps(r, indent=1, default=str), encoding="utf-8")
    (OUT / "diagnosis.md").write_text(markdown(r), encoding="utf-8")
    print(markdown(r))
    return 0


if __name__ == "__main__":
    sys.exit(main())
