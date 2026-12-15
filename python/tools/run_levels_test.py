"""The order gateway's SL and target: a share of Nifty's normal swing over the hold (rust/crates/decide/src/levels.rs)
against the old rule (half the premium, all of it for a bought option), on recorded one-minute option candles.
Entries at 09:30, 11:00 and 13:00, held to 15:15 the same day, the next day or three sessions later, net of charges and
slippage, for one lot of 75. Rules were compared on the months before CUT and checked on the months after it.

    python tools/run_levels_test.py <training data folder>      (minute/nifty_1m.parquet and options_1m/*.parquet)
"""

from __future__ import annotations

import sys
from pathlib import Path

import numpy as np
import pandas as pd
from scipy.stats import norm

RATE, LOT, SESSION_VARIANCE = 0.065, 75, 0.75
CUT = pd.Timestamp("2026-04-01")
HOLDS = {"intraday": 0, "btst": 1, "swing": 3}
# the legs of each order: (call, strike in normal moves to expiry away from the money, side)
ORDERS = {
    "bought option": [[(c, z, 1)] for c in (True, False) for z in (-0.5, 0.0, 1.0)] + [[(True, 0.0, 1), (False, 0.0, 1)]],
    "sold option": [[(c, z, -1)] for c in (True, False) for z in (-0.5, 0.0, 1.0)]
    + [[(True, z, -1), (False, z, -1)] for z in (0.0, 1.0)],
    "debit spread": [[(c, 0.0, 1), (c, 1.0, -1)] for c in (True, False)],
    "credit spread": [[(c, 0.5, -1), (c, 1.5, 1)] for c in (True, False)]
    + [[(True, 0.5, -1), (True, 1.5, 1), (False, 0.5, -1), (False, 1.5, 1)]],
}


def value(fwd, strike, t, iv, call):
    s = iv * np.sqrt(np.maximum(t, 1e-9))
    d1 = np.log(fwd / strike) / s + s / 2
    d2 = d1 - s
    out = np.where(call, fwd * norm.cdf(d1) - strike * norm.cdf(d2), strike * norm.cdf(-d2) - fwd * norm.cdf(-d1))
    return out * np.exp(-RATE * t)


def implied(px, fwd, strike, t, call):
    lo, hi = 0.01, 2.0
    if not value(fwd, strike, t, lo, call) < px < value(fwd, strike, t, hi, call):
        return np.nan
    for _ in range(40):
        mid = (lo + hi) / 2
        lo, hi = (mid, hi) if value(fwd, strike, t, mid, call) < px else (lo, mid)
    return mid


def books(folder: Path):
    cols = ["ts", "expiry", "strike", "is_call", "close"]
    opts = pd.concat([pd.read_parquet(f, columns=cols) for f in sorted((folder / "options_1m").glob("*.parquet"))])
    opts["ts"], opts["expiry"] = pd.to_datetime(opts["ts"]), pd.to_datetime(opts["expiry"])
    for expiry, g in opts.groupby("expiry"):
        wide = g.drop_duplicates(["ts", "strike", "is_call"]).pivot(index="ts", columns=["is_call", "strike"], values="close")
        yield expiry, wide.groupby(wide.index.normalize()).ffill()


def exit_at(path, sl, target, trail):
    """Profit in points at the exit minute and whether the SL hit. `trail`: the desk's rule for moving the SL up."""
    level = np.full(len(path), -sl)
    if trail:
        peak = np.maximum.accumulate(np.maximum(path, 0))
        level = np.select([peak >= 0.75 * target, peak >= 0.5 * target, peak >= 0.25 * target], [0.5 * target, 0.0, -0.5 * sl], -sl)
    hit = np.flatnonzero((path <= level) | (path >= target))
    k = hit[0] if len(hit) else len(path) - 1
    return path[k], bool(len(hit)) and path[k] <= level[k]


def trades(folder: Path):
    spot = pd.read_parquet(folder / "minute" / "nifty_1m.parquet")
    spot = spot.assign(ts=pd.to_datetime(spot["ts"])).set_index("ts")["close"]
    for expiry, book in books(folder):
        ts = book.index
        sessions = sorted(set(ts.normalize()) & set(spot.index.normalize()))
        for i, day in enumerate(sessions):
            for hour in ("09:30", "11:00", "13:00"):
                now = day + pd.Timedelta(hour + ":00")
                if now not in spot.index or now not in ts:
                    continue
                row, s0 = book.loc[now], spot[now]
                t = (expiry + pd.Timedelta("15:30:00") - now).total_seconds() / 86400 / 365
                both = row[True].dropna().to_frame("c").join(row[False].dropna().rename("p"), how="inner")
                near = both.loc[sorted(both.index, key=lambda k: abs(k - s0))[:6]]
                if len(near) < 3:
                    continue
                fwd = float(np.median(near.index + (near["c"] - near["p"]) * np.exp(RATE * t)))
                atm_k = min(both.index, key=lambda k: abs(k - fwd))
                atm = implied(both.loc[atm_k, "c"], fwd, atm_k, t, True)
                if not np.isfinite(atm):
                    continue
                rest = ((day + pd.Timedelta("15:30:00")) - now).total_seconds() / 3600 / 6.25
                for hold, nights in HOLDS.items():
                    if i + nights >= len(sessions):
                        continue
                    part = book.iloc[ts.get_loc(now):ts.searchsorted(sessions[i + nights] + pd.Timedelta("15:15:00"), side="right")]
                    swing = s0 * atm * np.sqrt((rest * SESSION_VARIANCE + nights) / 252)
                    left = max(t - (rest * 6.25 / 24 + nights) / 365, 1e-6)
                    legs = {}
                    for call, z in {(c, z) for group in ORDERS.values() for o in group for c, z, _ in o}:
                        want = fwd * np.exp((z if call else -z) * atm * np.sqrt(t))
                        k = min(book[call].columns, key=lambda x: abs(x - want))
                        path = part[(call, k)].to_numpy(float)
                        iv = implied(path[0], fwd, k, t, call) if abs(k - want) <= 40 and np.isfinite(path).all() and path[0] >= 3 else np.nan
                        if np.isfinite(iv):
                            ends = [float(value(fwd + x, k, tt, iv, call)) - path[0] for x, tt in ((swing, t), (-swing, t), (swing, left), (-swing, left), (0.0, left))]
                            legs[call, z] = (k, path, np.array(ends))
                    for name, group in ORDERS.items():
                        for order in group:
                            if all((c, z) in legs for c, z, _ in order):
                                yield day, name, hold, [(*legs[c, z], q) for c, z, q in order]


def results(folder: Path):
    for day, name, hold, legs in trades(folder):
        path = sum(q * (p - p[0]) for _, p, _, q in legs)
        ends = sum(q * e for _, _, e, q in legs)
        px = np.array([p[0] for _, p, _, _ in legs])
        net = sum(q * p[0] for _, p, _, q in legs)
        spread = sum(q for *_, q in legs) == 0
        width = abs(legs[0][0] - legs[1][0]) if spread else np.inf
        most_lost = net if net > 0 else width + net if spread else np.inf
        most_made = -net if net < 0 else width - net if spread else np.inf
        cost = (0.63 + 0.0024 * px + 2 * np.maximum(0.25, 0.003 * px)).sum()
        rules = {"old": (min(abs(net), most_lost) if np.isfinite(most_lost) else 0.5 * abs(net), 0.5 * (most_made if np.isfinite(most_made) else abs(net))),
                 "swing": (min(0.5 * max(-ends.min(), 0.5), most_lost), min(max(ends.max(), 0.5), 0.9 * most_made))}
        for trail in (False, True):
            for rule, (sl, target) in rules.items():
                got, stopped = exit_at(path, sl, target, trail)
                slip = np.maximum(0.25, 0.009 * px).sum() if stopped else 0.0
                yield day, name, hold, trail, rule, (got - cost - slip) * LOT, stopped


def main() -> None:
    if len(sys.argv) != 2:
        raise SystemExit(__doc__)
    df = pd.DataFrame(results(Path(sys.argv[1])), columns=["day", "order", "hold", "trail", "rule", "net", "sl_hit"])
    df["months"] = np.where(df["day"] < CUT, "before", "after")
    worst = lambda x: x.sort_values().iloc[:max(1, len(x) // 20)].mean()  # noqa: E731
    out = df.groupby(["order", "hold", "trail", "months", "rule"]).agg(trades=("net", "size"), mean=("net", "mean"), worst_5pct=("net", worst), sl_hit=("sl_hit", "mean"))
    print(out.round({"mean": 0, "worst_5pct": 0, "sl_hit": 2}).unstack("rule").to_string())


if __name__ == "__main__":
    main()
