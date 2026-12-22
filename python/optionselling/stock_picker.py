"""Stock options picker (expansion plan Part 2b): which F&O stocks are worth an option trade today.

The scan narrows the stock list in three steps, the same on the desk (Rust, `quant::stock_picker`) and here:

1. Hard filters: price at least Rs 50 and enough daily turnover to trade in and out. Stocks in the F&O ban period or
   reporting results inside the holding time are out too, when the caller knows (the desk has no live ban list or
   results calendar yet, so it says so instead).
2. Movement scan: volume against its 20-day average, the day's range and gap in ATRs, the day's move in ATRs and a
   break of the 20-day high or low. Anything moving clearly more than usual passes.
3. Rank. Version 0 is a rule: expected move in ATRs times confidence. The plan's stock forecaster (Part 1) does not
   exist yet, so version 0 stands in for it with plain chart measures (the day's move, the 5-day move, breakouts,
   where the close sits in the day's range, the volume behind it). Version 1 is a LightGBM ranking model trained
   on what the desk's standard trade made on every stock that passed the scan (`build_dataset`, `train_ranker`,
   `walk_forward`), and it replaces version 0 only if it beats it, random picks and the biggest volume spikes on
   unseen years.

Everything here works on daily bars (columns day, open, high, low, close, volume, oldest first), so swing trades
from the evening scan and a daily refresh during the session use the same numbers.

The option chooser and the risk book live on the desk (Rust), where the chains and the simulator are; the
standard trade's label lives here because training needs it.
"""
from __future__ import annotations

import math
from dataclasses import asdict, dataclass, field

import numpy as np
import pandas as pd

# ---- settings (starting values from the plan; Anand sets the real ones) ------------------------------------


@dataclass(frozen=True)
class PickerSettings:
    min_price: float = 50.0
    # average daily turnover over the last 20 sessions, rupees (Rs 25 crore)
    min_turnover: float = 25e7
    # movement scan thresholds
    vol_ratio: float = 1.5
    range_atr: float = 1.5
    gap_atr: float = 0.75
    move_atr: float = 1.0
    top_n: int = 10
    # the desk's standard trade, in ATRs of the stock
    stop_atr: float = 1.0
    target_atr: float = 2.0
    hold_days: int = 5
    # round-trip cost of the standard trade, as a share of the entry price (brokerage, taxes, slippage)
    cost_frac: float = 0.001


DEFAULT = PickerSettings()
MIN_BARS = 60
ATR_N = 14
VOL_N = 20
HI_N = 20
HI_LONG_N = 55


@dataclass
class Measures:
    """What the scan reads from one stock's daily bars, on its last bar."""
    day: str
    close: float
    atr: float
    vol_ratio: float
    turnover20: float
    range_atr: float
    gap_atr: float
    move_atr: float
    ret5_atr: float
    close_loc: float
    break20: int
    break55: int


def _f(x) -> float:
    return float(x)


def _arrays(bars: pd.DataFrame) -> tuple:
    return (bars["open"].to_numpy(float), bars["high"].to_numpy(float), bars["low"].to_numpy(float),
            bars["close"].to_numpy(float), bars["volume"].to_numpy(float), bars["day"].astype(str).str[:10].to_numpy())


def measures_at(arr: tuple, t: int) -> Measures | None:
    """The scan's measures on bar `t` from `_arrays(bars)`, using only bars up to `t`."""
    o, h, lo, c, v, days = arr
    if t < MIN_BARS - 1 or t >= len(c):
        return None
    # true range of each bar from its previous close; the ATR is the mean of the 14 bars before bar t
    tr = [max(h[i] - lo[i], abs(h[i] - c[i - 1]), abs(lo[i] - c[i - 1])) for i in range(t - ATR_N, t)]
    atr = sum(tr) / ATR_N
    if not (atr > 0 and math.isfinite(atr)):
        return None
    avg_vol = sum(v[t - VOL_N:t]) / VOL_N
    turnover = sum(c[i] * v[i] for i in range(t - VOL_N, t)) / VOL_N
    hi20, lo20 = max(h[t - HI_N:t]), min(lo[t - HI_N:t])
    hi55, lo55 = max(h[t - HI_LONG_N:t]), min(lo[t - HI_LONG_N:t])
    rng = h[t] - lo[t]
    return Measures(
        day=str(days[t]),
        close=_f(c[t]),
        atr=_f(atr),
        vol_ratio=_f(v[t] / avg_vol) if avg_vol > 0 else 0.0,
        turnover20=_f(turnover),
        range_atr=_f(rng / atr),
        gap_atr=_f((o[t] - c[t - 1]) / atr),
        move_atr=_f((c[t] - c[t - 1]) / atr),
        ret5_atr=_f((c[t] - c[t - 5]) / atr),
        close_loc=_f((c[t] - lo[t]) / rng) if rng > 0 else 0.5,
        break20=1 if c[t] > hi20 else (-1 if c[t] < lo20 else 0),
        break55=1 if c[t] > hi55 else (-1 if c[t] < lo55 else 0),
    )


def measures(bars: pd.DataFrame) -> Measures | None:
    """The scan's measures on the last bar, or None with too little history (60 bars) or a flat stock."""
    if bars is None or len(bars) < MIN_BARS:
        return None
    return measures_at(_arrays(bars.reset_index(drop=True)), len(bars) - 1)


def filter_reasons(m: Measures, s: PickerSettings = DEFAULT, banned: bool = False, results_soon: bool = False) -> list[str]:
    """Why a stock is out before the scan (empty when it stays in)."""
    out = []
    if m.close < s.min_price:
        out.append("price")
    if m.turnover20 < s.min_turnover:
        out.append("turnover")
    if banned:
        out.append("ban")
    if results_soon:
        out.append("results")
    return out


def movement_reasons(m: Measures, s: PickerSettings = DEFAULT) -> list[str]:
    """What is moving more than usual (empty: nothing, the stock does not pass the scan)."""
    out = []
    if m.vol_ratio >= s.vol_ratio:
        out.append("volume")
    if m.range_atr >= s.range_atr:
        out.append("range")
    if abs(m.gap_atr) >= s.gap_atr:
        out.append("gap")
    if abs(m.move_atr) >= s.move_atr:
        out.append("move")
    if m.break20 != 0:
        out.append("breakout")
    return out


def _clamp(x: float, lo: float, hi: float) -> float:
    return lo if x < lo else hi if x > hi else x


@dataclass
class Signal:
    direction: int            # +1 up (calls), -1 down (puts), 0 none
    expected_move_atr: float
    confidence: float
    score: float


def score_v0(m: Measures) -> Signal:
    """Version 0: expected move in ATRs times confidence, from chart measures (a stand-in for the forecaster)."""
    trend = m.move_atr + 0.25 * m.ret5_atr + 0.75 * m.break20 + 0.75 * m.break55 + (m.close_loc - 0.5)
    d = 1 if trend > 0 else (-1 if trend < 0 else 0)
    if d == 0:
        return Signal(0, 0.0, 0.0, 0.0)
    b20 = 1.0 if m.break20 == d else 0.0
    b55 = 1.0 if m.break55 == d else 0.0
    em = min(3.0, 0.5 + 0.5 * abs(m.move_atr) + 0.5 * b20 + 0.5 * b55)
    loc = m.close_loc if d > 0 else 1.0 - m.close_loc
    vol = _clamp((m.vol_ratio - 1.0) / 2.0, 0.0, 1.0)
    ret5 = 1.0 if m.ret5_atr * d > 0 else 0.0
    conf = _clamp(0.35 * vol + 0.25 * loc + 0.2 * b20 + 0.2 * ret5, 0.0, 1.0)
    return Signal(d, em, conf, em * conf)


@dataclass
class ScanRow:
    symbol: str
    measures: Measures
    filtered: list[str] = field(default_factory=list)
    moving: list[str] = field(default_factory=list)
    signal: Signal | None = None

    def to_dict(self) -> dict:
        out = {"symbol": self.symbol, "measures": asdict(self.measures), "filtered": self.filtered, "moving": self.moving}
        out["signal"] = asdict(self.signal) if self.signal else None
        return out


def scan(universe: dict[str, pd.DataFrame], s: PickerSettings = DEFAULT, banned: set[str] | None = None,
         results_soon: set[str] | None = None) -> dict:
    """Run the three steps over {symbol: daily bars}; picks are the top `top_n` by score, best first."""
    banned = banned or set()
    results_soon = results_soon or set()
    rows, short = [], []
    for sym in sorted(universe):
        m = measures(universe[sym])
        if m is None:
            short.append(sym)
            continue
        r = ScanRow(sym, m, filter_reasons(m, s, sym in banned, sym in results_soon))
        if not r.filtered:
            r.moving = movement_reasons(m, s)
            if r.moving:
                r.signal = score_v0(m)
        rows.append(r)
    ranked = [r for r in rows if r.signal and r.signal.direction != 0 and r.signal.score > 0]
    ranked.sort(key=lambda r: (-r.signal.score, -r.measures.turnover20, r.symbol))
    return {
        "scanned": len(rows),
        "short_history": short,
        "filtered": sum(1 for r in rows if r.filtered),
        "moving": sum(1 for r in rows if r.moving),
        "picks": ranked[: s.top_n],
    }


# ---- the standard trade (labels) -------------------------------------------------------------------------


def standard_trade_r(bars: pd.DataFrame, t: int, direction: int, atr: float, s: PickerSettings = DEFAULT,
                     arr: tuple | None = None) -> float | None:
    """Result in R of the desk's standard trade decided on bar `t`: enter at the next bar's open, stop `stop_atr`
    and target `target_atr` ATRs away, out at the close of the `hold_days`-th bar, after costs. A bar that touches
    both counts as the stop (the worse case). None when the next bar does not exist yet."""
    if direction == 0 or atr <= 0 or t + 1 >= len(bars):
        return None
    o, h, lo, c = (arr or _arrays(bars.reset_index(drop=True)))[:4]
    entry = o[t + 1]
    risk = s.stop_atr * atr
    stop = entry - direction * risk
    target = entry + direction * s.target_atr * atr
    cost_r = s.cost_frac * entry / risk
    last = min(len(c) - 1, t + s.hold_days)
    for i in range(t + 1, last + 1):
        hit_stop = lo[i] <= stop if direction > 0 else h[i] >= stop
        hit_target = h[i] >= target if direction > 0 else lo[i] <= target
        if hit_stop:
            return -1.0 - cost_r
        if hit_target:
            return s.target_atr / s.stop_atr - cost_r
    return direction * (c[last] - entry) / risk - cost_r


# ---- picker v1: training data, ranking model, walk-forward ------------------------------------------------

FEATURES = ("vol_ratio", "range_atr", "gap_atr", "move_atr", "ret5_atr", "close_loc", "break20", "break55",
            "turnover_log", "v0_score", "v0_conf", "v0_em", "dir_move", "dir_gap", "dir_ret5", "dir_break20",
            "dir_break55", "market_move", "market_breadth")


def build_dataset(universe: dict[str, pd.DataFrame], s: PickerSettings = DEFAULT, start: str | None = None,
                  end: str | None = None) -> pd.DataFrame:
    """One row per (day, stock) that passed the filters and the movement scan, with features and the label (R of
    the standard trade in the v0 direction). Each day uses only the stocks that had bars that day, so stocks that
    were later dropped or delisted still count (no survivor bias, as long as the data keeps them)."""
    out = []
    for sym in sorted(universe):
        bars = universe[sym].reset_index(drop=True)
        if len(bars) < MIN_BARS + 2:
            continue
        arr = _arrays(bars)
        days = arr[5]
        for t in range(MIN_BARS - 1, len(bars) - 1):
            day = days[t]
            if (start and day < start) or (end and day > end):
                continue
            m = measures_at(arr, t)
            if m is None or filter_reasons(m, s):
                continue
            if not movement_reasons(m, s):
                continue
            sig = score_v0(m)
            if sig.direction == 0:
                continue
            r = standard_trade_r(bars, t, sig.direction, m.atr, s, arr)
            if r is None:
                continue
            d = sig.direction
            out.append({
                "day": day, "symbol": sym, "direction": d, "label_r": r,
                "vol_ratio": m.vol_ratio, "range_atr": m.range_atr, "gap_atr": m.gap_atr, "move_atr": m.move_atr,
                "ret5_atr": m.ret5_atr, "close_loc": m.close_loc, "break20": m.break20, "break55": m.break55,
                "turnover_log": math.log10(max(m.turnover20, 1.0)), "v0_score": sig.score, "v0_conf": sig.confidence,
                "v0_em": sig.expected_move_atr, "dir_move": d * m.move_atr, "dir_gap": d * m.gap_atr,
                "dir_ret5": d * m.ret5_atr, "dir_break20": d * m.break20, "dir_break55": d * m.break55,
            })
    df = pd.DataFrame(out)
    if df.empty:
        return df
    # the market's state that day: the median move of every stock in the scan and the share moving up
    g = df.groupby("day")
    df["market_move"] = g["move_atr"].transform("median")
    df["market_breadth"] = g["move_atr"].transform(lambda x: float((x > 0).mean()))
    return df.sort_values(["day", "symbol"]).reset_index(drop=True)


def relevance(label_r: pd.Series, levels: int = 4) -> np.ndarray:
    """Ranking labels for LightGBM: 0 for a loss, then 1..levels-1 for growing wins (by R)."""
    r = label_r.to_numpy(float)
    edges = [0.0, 0.5, 1.5]
    return np.digitize(r, edges[: levels - 1]).astype(int)


def train_ranker(train: pd.DataFrame, seed: int = 7, rounds: int = 300):
    """LightGBM in ranking mode (lambdarank), one group per day, so it learns which stocks to prefer over the
    others that same day rather than whether markets rise. Needs lightgbm (the `chart` extra)."""
    import lightgbm as lgb

    tr = train.sort_values("day")
    groups = tr.groupby("day", sort=True).size().to_numpy()
    model = lgb.LGBMRanker(objective="lambdarank", n_estimators=rounds, learning_rate=0.03, num_leaves=15,
                           min_child_samples=40, subsample=0.8, subsample_freq=1, colsample_bytree=0.8,
                           random_state=seed, verbose=-1)
    model.fit(tr[list(FEATURES)], relevance(tr["label_r"]), group=groups)
    return model


def _top_mean(day_df: pd.DataFrame, key: str, k: int) -> float:
    return float(day_df.nlargest(k, key)["label_r"].mean())


def evaluate_days(test: pd.DataFrame, scores: np.ndarray, k: int = 5) -> dict:
    """Average R per pick of the top `k` by `scores`, against `k` random stocks from the same list (its expected
    value: the day's average) and against the `k` biggest volume spikes, over days with at least `k` candidates."""
    df = test.assign(_s=scores)
    model, rand, spike, n = [], [], [], 0
    for _, day in df.groupby("day"):
        if len(day) < k:
            continue
        n += 1
        model.append(_top_mean(day, "_s", k))
        rand.append(float(day["label_r"].mean()))
        spike.append(_top_mean(day, "vol_ratio", k))
    mean = lambda x: float(np.mean(x)) if x else float("nan")  # noqa: E731
    return {"days": n, "top_k": k, "model_r": mean(model), "random_r": mean(rand), "volume_spike_r": mean(spike),
            "beats_random": n > 0 and mean(model) > mean(rand), "beats_volume_spike": n > 0 and mean(model) > mean(spike)}


def walk_forward(data: pd.DataFrame, fit=None, k: int = 5, first_test_year: int | None = None) -> dict:
    """Train on every year before, test on the next, year by year. `fit(train) -> model with .predict(X)`; with
    no `fit`, version 0's score is tested on the same days (no training). Reports each year and all test years."""
    if data.empty:
        return {"years": [], "all": None}
    years = sorted({int(d[:4]) for d in data["day"]})
    first = first_test_year or (years[0] + 2 if len(years) > 2 else years[-1])
    per_year, pooled, pooled_scores = [], [], []
    for y in years:
        if y < first:
            continue
        test = data[data["day"].str[:4] == str(y)]
        train = data[data["day"].str[:4] < str(y)]
        if test.empty or (fit is not None and train.empty):
            continue
        if fit is None:
            scores = test["v0_score"].to_numpy(float)
        else:
            scores = np.asarray(fit(train).predict(test[list(FEATURES)]), float)
        res = evaluate_days(test, scores, k)
        res["year"] = y
        per_year.append(res)
        pooled.append(test)
        pooled_scores.append(scores)
    allres = evaluate_days(pd.concat(pooled), np.concatenate(pooled_scores), k) if pooled else None
    return {"years": per_year, "all": allres}
