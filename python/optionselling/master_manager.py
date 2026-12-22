"""The master trade manager, first version (22 Dec 2026): one model that watches every open trade.

At each check it answers three questions about a trade, as chances under today's exits:

* tail   will it end more than 2R down (a gap through the stop, the losses that hurt most)?
* stop   will it be stopped out within the next 30 minutes?
* goal   will it reach its target before its time is up?

A policy turns the three into one action: hold, tighten the stop or move it to cost, bring the target closer, let a
winner run (only together with a stop that locks profit, and only above a strict chance), or close now. The limits in
`manage_lab.GUARDS` sit outside the model. In the desk it runs in watch-only mode: it writes down what it would do and
changes no trade.

Two stages, both boosted trees in numpy (`premium_model.StagedTrees`, which the Rust desk already reads):

1. World: from the last 60 daily bars of any market, scaled by its own range, the chance that the next sessions move
   far up or far down (`WORLD_LABELS`). Trained on every market in the chart data; no names or prices go in.
2. Desk: the three questions, from the index's five-minute bars, the trade's state (R so far, distances to stop and
   target, what one and two standard moves would do to it, the overnight gap tail). The world model's chances were tried
   as inputs too and made the heads worse on 2020-24, so they are left out of them and only written to the log.

Everything is walk-forward: a year is scored only by models that saw nothing of it.
"""
from __future__ import annotations

import json
import math
from datetime import date
from pathlib import Path

import numpy as np

from .manage_lab import BARS, LAST, NIGHT, Act, Trade
from .option_estimator import YEAR_DAYS
from .premium_model import StagedTrees

CHECK = 6                               # training looks at a trade every 30 minutes; the desk every minute
HEADS = ("tail", "stop", "goal")
TAIL_R = -2.0

# ---- stage 1: the world model ----------------------------------------------------------------------------

WORLD_FEATURES = ("r1", "r2", "r5", "r10", "r20", "r60", "range1", "range5", "range20", "vol5_20", "vol20_60", "gap", "in_bar",
                  "hi20", "lo20", "hi60", "lo60", "down_share20", "biggest_down20", "biggest_up20", "streak")
WORLD_LABELS = ("next_up1", "next_dn1", "week_up2", "week_dn2")      # a move of 1 daily range next session; 2 in five


def world_inputs(o, h, l, c) -> np.ndarray:
    """(days, features) from daily bars; row i uses bars up to and including day i. NaN before 61 bars."""
    o, h, l, c = (np.asarray(x, float) for x in (o, h, l, c))
    n = len(c)
    X = np.full((n, len(WORLD_FEATURES)), np.nan)
    if n < 62:
        return X
    prev = np.r_[np.nan, c[:-1]]
    tr = np.fmax(h - l, np.fmax(np.abs(h - prev), np.abs(l - prev))) / c
    r = np.log(c / prev)
    w = np.lib.stride_tricks.sliding_window_view

    def roll(x, k, f):
        out = np.full(n, np.nan)
        out[k - 1:] = f(w(x, k), axis=1)
        return out
    a20 = roll(tr, 20, np.mean)
    lc = np.log(c)

    def ret(k):
        out = np.full(n, np.nan)
        out[k:] = (lc[k:] - lc[:-k]) / (a20[k:] * math.sqrt(k))
        return out
    sd = {k: np.sqrt(roll(r * r, k, np.mean)) for k in (5, 20, 60)}
    dn = np.where(r < 0, r * r, 0.0)
    s = np.sign(r)
    streak = np.zeros(n)
    for i in range(1, n):
        streak[i] = streak[i - 1] + s[i] if s[i] == s[i - 1] else s[i]
    cols = [ret(1), ret(2), ret(5), ret(10), ret(20), ret(60), tr / a20, roll(tr, 5, np.mean) / a20, a20 / roll(tr, 60, np.mean),
            sd[5] / sd[20], sd[20] / sd[60], np.log(o / prev) / a20, (c - l) / np.where(h > l, h - l, np.nan),
            (roll(h, 20, np.max) - c) / c / a20, (c - roll(l, 20, np.min)) / c / a20,
            (roll(h, 60, np.max) - c) / c / a20, (c - roll(l, 60, np.min)) / c / a20,
            roll(dn, 20, np.sum) / roll(r * r, 20, np.sum), roll(r, 20, np.min) / a20, roll(r, 20, np.max) / a20,
            np.clip(streak, -8, 8)]
    X[:] = np.stack(cols, axis=1)
    X[:61] = np.nan
    return X


def world_labels(h, l, c, ahead: int = 5) -> np.ndarray:
    h, l, c = (np.asarray(x, float) for x in (h, l, c))
    n = len(c)
    Y = np.full((n, 4), np.nan)
    if n < 62 + ahead:
        return Y
    prev = np.r_[np.nan, c[:-1]]
    tr = np.fmax(h - l, np.fmax(np.abs(h - prev), np.abs(l - prev))) / c
    w = np.lib.stride_tricks.sliding_window_view
    a = np.full(n, np.nan)
    a[19:] = w(tr, 20).mean(1)
    m = n - ahead
    fh, fl = w(h[1:], ahead).max(1)[:m], w(l[1:], ahead).min(1)[:m]
    Y[:m, 0] = h[1:m + 1] / c[:m] - 1 >= a[:m]
    Y[:m, 1] = 1 - l[1:m + 1] / c[:m] >= a[:m]
    Y[:m, 2] = fh / c[:m] - 1 >= 2 * a[:m]
    Y[:m, 3] = 1 - fl / c[:m] >= 2 * a[:m]
    Y[~np.isfinite(a)] = np.nan
    return Y


def trees(seed: int = 0, n: int = 120, depth: int = 4, leaf: int = 150, rate: float = 0.06) -> StagedTrees:
    return StagedTrees(n_trees=n, learning_rate=rate, max_depth=depth, min_leaf=leaf, bins=32, subsample=0.7, l2=5.0,
                       early_stop=0, valid_share=0.0, clip=0.0, refit_all=False, seed=seed)


def head_trees(j: int, rows: int) -> StagedTrees:
    """Settings of the three trade heads, chosen on 2020-24 (each year scored by models of earlier years). The tail is
    rare (3% of checks), so its trees are shallow with large leaves: small ones said 43% where 4% happened."""
    if HEADS[j] == "stop":
        return trees(seed=j, leaf=120)
    return trees(seed=j, n=80, depth=3, leaf=min(1500, rows // 8), rate=0.05)


# ---- stage 2: a trade's state ----------------------------------------------------------------------------

FEATURES = ("against_15m", "against_30m", "against_1h", "against_2h", "against_5h", "size_1h", "range_day", "gap_day", "in_day",
            "busy", "vix", "vix_since", "vix_day", "calm", "minute", "sessions_left", "break_ahead",
            "r_now", "r_best", "r_worst", "held", "to_stop", "to_goal", "locked", "sold",
            "loss_1sd", "loss_2sd", "worst_side", "decay", "night_tail", *(f"w_{k}" for k in WORLD_LABELS))


def inputs(t: Trade, k: int, pnl: float, world: np.ndarray | None = None) -> np.ndarray:
    """The model's inputs for trade `t` at bar k's close (nothing later is read)."""
    tape, a = t.tape, t.slice.start
    i = a + k                                          # the bar's row on the tape
    d, b = t.first + k // BARS, k % BARS
    c = float(tape.c[i])
    atr = float(tape.datr[d - 1]) if d > 0 and math.isfinite(tape.datr[d - 1]) else c * 0.01
    sd = float(tape.vix[i]) / 100 / math.sqrt(YEAR_DAYS)
    mv = t.shock(t.legs, k, np.array([-2 * sd, -sd, sd, 2 * sd])) / t.risk
    side = -1.0 if mv[1] < mv[2] else 1.0              # +1 when a rise hurts, -1 when a fall does

    def back(n):
        return (c - float(tape.c[max(i - n, 0)])) / (atr * math.sqrt(n / BARS)) * side
    hi, lo = float(tape.h[i - b:i + 1].max()), float(tape.l[i - b:i + 1].min())
    prev = float(tape.dc[d - 1]) if d > 0 else c
    recent, base = tape.h[max(i - 11, 0):i + 1] - tape.l[max(i - 11, 0):i + 1], tape.h[max(i - 74, 0):i + 1] - tape.l[max(i - 74, 0):i + 1]
    left = t.n_days - 1 - k // BARS
    brk = 0.0
    if d + 1 < len(tape.days) and left > 0:
        brk = float((tape.days[d + 1] - tape.days[d]).days > 1)
    one_day = min(1.0 / YEAR_DAYS, float(t.tau[k, 3]) * 0.9)
    decay = float(t.shock(t.legs, k, np.zeros(1), 1.0, one_day)[0]) / t.risk
    w = world if world is not None else np.full(4, np.nan)
    vix = float(tape.vix[i])
    return np.array([
        back(3), back(6), back(12), back(24), back(60), abs(back(12)), (hi - lo) / atr, (float(tape.o[i - b]) - prev) / atr * side,
        ((c - lo) / (hi - lo) if hi > lo else 0.5) if side > 0 else ((hi - c) / (hi - lo) if hi > lo else 0.5),
        float(recent.mean() / max(base.mean(), 1e-9)), vix, vix / t.v0 - 1, vix / float(tape.vix_o[i - b]) - 1,
        atr / c / sd, float(b), float(left), brk,
        pnl / t.risk, max(t.best, pnl) / t.risk, min(t.worst, pnl) / t.risk, float(k // BARS + (1 if t.spec.slot >= BARS else 0)),
        (pnl - t.floor) / t.risk, (t.goal - pnl) / t.risk, float(t.floor >= 0), float(t.kind == "sold"),
        float(min(mv[1], mv[2])), float(min(mv[0], mv[3])), float(abs(mv[1] - mv[2])), decay,
        t.night_tail(k) if left > 0 else 0.0, *w], float)


class Recorder:
    """A policy that never acts: it keeps the inputs at each check, to be labelled with how the trade ended."""

    def __init__(self, world=None, every: int = CHECK):
        self.world, self.every, self.rows = world, every, []

    def __call__(self, t: Trade, k: int, pnl: float):
        b = k % BARS
        if (b + 1) % self.every == 0 and b != LAST or b == NIGHT:
            d = t.first + k // BARS
            self.rows.append((k, inputs(t, k, pnl, None if self.world is None else self.world[d - 1])))
        return None


def labels(res: dict, ks, risk: float) -> np.ndarray:
    """(rows, 3): tail, stop within 30 minutes, target reached, for checks at bars `ks` of a trade that ended as `res`."""
    tail = res["gross"] <= TAIL_R * risk
    goal = res["reason"] in ("target", "one_rupee")
    out = res["reason"] in ("stop", "breakeven", "trail")
    return np.array([[tail, out and res["k"] - k <= CHECK, goal] for k in ks], float).reshape(-1, 3)


# ---- the policy ------------------------------------------------------------------------------------------

# thresholds tried, chosen on earlier years only; None switches the action off
GRID = {
    "exit": [{"tail_exit": x} for x in (0.05, 0.08, 0.10, 0.15, 0.20)],
    "night": [{"tail_night": x} for x in (0.04, 0.05, 0.06, 0.08, 0.12)],
    "tighten": [{"stop_tighten": x} for x in (0.10, 0.15, 0.20, 0.30)],
    "nearer": [{"goal_nearer": x} for x in (0.10, 0.20, 0.30)],
    "run": [{"goal_run": x} for x in (0.90, 0.95)],
}


class Master:
    """The policy: `chances(row) -> (tail, stop, goal)` and thresholds."""

    def __init__(self, chances, rules: dict, world=None, every: int = CHECK):
        self.chances, self.rules, self.world, self.every = chances, rules, world, every

    def __call__(self, t: Trade, k: int, pnl: float):
        b = k % BARS
        if not ((b + 1) % self.every == 0 or b == NIGHT):
            return None
        d = t.first + k // BARS
        x = inputs(t, k, pnl, None if self.world is None else self.world[d - 1])
        return decide(self.chances(x), self.rules, pnl / t.risk, t.floor / t.risk, t.goal / t.risk, t.risk,
                      b == NIGHT and not t.last_night(k))


def decide(p, rules: dict, r: float, floor: float, goal: float, risk: float, night: bool):
    """One action, or None to hold. r, floor and goal in R. The Rust desk runs the same function."""
    tail, stop, reach = (float(v) for v in p)
    say = f"tail {tail:.0%}, stop in 30 min {stop:.0%}, target {reach:.0%}"
    if tail > rules.get("tail_exit", math.inf):
        return Act("exit", f"close: {say}")
    if night and tail > rules.get("tail_night", math.inf):
        return Act("exit", f"close for the night: {say}")
    if reach > rules.get("goal_run", math.inf) and r >= 1.0 and goal - r < 0.5:
        lock = r - 0.5
        if lock > floor:
            return Act("run", f"let it run: {say}", lock * risk)
    if stop > rules.get("stop_tighten", math.inf):
        new = 0.0 if r > 0.25 else floor / 2 if floor < 0 else floor
        if new > floor + 1e-9 and new < r - 0.05:
            return Act("stop", f"tighten: {say}", new * risk)
    if reach < rules.get("goal_nearer", -math.inf) and r > 0.25 and goal > r + 0.25:
        return Act("target", f"nearer target: {say}", (r + 0.25) * risk)
    return None


# ---- the saved model -------------------------------------------------------------------------------------

def _num(x: float) -> str:
    return f"{float(x):.7g}"


def save_text(path: Path, world: list[StagedTrees], heads: list[StagedTrees], rules: dict, made: str) -> None:
    """The model as the desk reads it (rust/crates/master): plain text, a line for each rule, forest and tree. A node is
    `input,split,missing goes left,left,right`, a leaf is its value alone."""
    out = ["master_manager 1", f"made {made}", f"features {len(FEATURES)}"]
    out += [f"rule {k} {_num(v)}" for k, v in rules.items()]
    for word, names, forests in (("world", WORLD_LABELS, world), ("head", HEADS, heads)):
        for name, m in zip(names, forests):
            out.append(f"{word} {name} {float(m.base):.12g}")
            for t in m.trees:
                out.append("t " + " ".join(
                    _num(t.value[i]) if t.feat[i] < 0 else
                    f"{t.feat[i]},{float(t.thr[i])!r},{int(t.nan_left[i])},{t.left[i]},{t.right[i]}" for i in range(len(t.feat))))
    path.write_text("\n".join(out) + "\n", encoding="utf-8")


def day_of(x) -> date:
    return x if isinstance(x, date) else date.fromisoformat(str(x)[:10])
