"""Follow every stock of an index, forecast each one's next move, add the forecasts up by weight: does that forecast
the index? (Research only: nothing on the desk calls this file.)

The first version (index_rollup.py) could not answer the question, for three reasons found on 27 Dec 2026:
  * its stock model was taught each stock's move AGAINST THE AVERAGE STOCK (`t_own1`), so the shared move, which is what
    moves an index, was taken out before the adding up;
  * the forecasts were added up in "normal days", without each stock's own size of move;
  * the test scored how WIDE the index would move (chart_model.RISK_TARGETS), never which WAY.
Here every stock's full move is forecast, turned back into per cent, weighted, and scored on the index's direction.

A `Cube` holds one bar size for all stocks at once: arrays (bars, stocks), and (bars, indices) for the indices. The same
code runs on 5-minute, hourly and daily bars. A forecast made on bar t uses bars up to and including t; the move it is
scored on starts at `entry[t]` (one minute, or one bar's open, later), so a stale last price cannot help.

Horizons are bars ahead inside the day ("6"), "close" (to the day's last price) or "next" (last bar to the next
day's last bar; daily bars: that many days ahead).
"""
from __future__ import annotations

import math
import os
import time
from dataclasses import dataclass, field

import numpy as np
import pandas as pd

THREADS = int(os.environ.get("LGB_THREADS", os.cpu_count() or 4))
CLIP = 5.0                 # targets are clipped at this many normal moves while fitting, never while scoring
SEQ_CH = 6


@dataclass
class Cube:
    ts: np.ndarray            # (T,) datetime64, IST
    day: np.ndarray           # (T,) int, session number
    slot: np.ndarray          # (T,) int, bar number inside the session
    symbols: list[str]
    indices: list[str]
    o: np.ndarray             # (T, S+I) float32; the last I columns are the indices
    h: np.ndarray
    l: np.ndarray             # noqa: E741
    c: np.ndarray
    v: np.ndarray
    entry: np.ndarray         # (T, S+I) price a trade decided on bar t starts from
    w: np.ndarray             # (T, S, I) weight known before the bar's session, rows sum to 1
    vix: np.ndarray           # (T,)
    sector: np.ndarray        # (S,) int
    daily: bool = False
    extra: dict = field(default_factory=dict)

    @property
    def n_s(self) -> int:
        return len(self.symbols)


# ---- targets ---------------------------------------------------------------------------------------------------------

def day_ends(day: np.ndarray) -> np.ndarray:
    """For every bar, the position of its session's last bar."""
    last = np.flatnonzero(np.r_[day[1:] != day[:-1], True])
    return last[np.searchsorted(last, np.arange(len(day)))]


def forward(cu: Cube, horizon: str) -> np.ndarray:
    """(T, S+I) log move from entry[t] to the horizon's price; NaN where it does not exist."""
    T = len(cu.ts)
    idx = np.arange(T)
    end = day_ends(cu.day)
    out = np.full(cu.c.shape, np.nan, np.float32)
    if horizon == "close":
        ok, to = end > idx, end
    elif horizon.startswith("next"):
        n = int(horizon[4:] or 1)
        if cu.daily:
            to = idx + n
            ok = to < T
        else:
            lasts = np.unique(end)
            pos = np.searchsorted(lasts, idx)
            ok = (idx == end) & (pos + n < len(lasts))
            to = lasts[np.minimum(pos + n, len(lasts) - 1)]
    else:
        to = idx + int(horizon)
        ok = to <= end
    to = np.where(ok, to, 0)
    with np.errstate(divide="ignore", invalid="ignore"):
        out[ok] = np.log(cu.c[to[ok]] / cu.entry[ok])
    out[~np.isfinite(out) | (np.abs(out) > 0.25)] = np.nan       # a split or a wrong print, not a move
    return out


def scale(cu: Cube, horizon: str, bars_per_day: int) -> np.ndarray:
    """(T, S+I) a normal move over this horizon, known at t: past moves of the same kind, 20 to 60 sessions of them."""
    f = forward(cu, horizon)
    end = day_ends(cu.day)
    # the outcome of bar t is known only later: use whole earlier sessions
    df = pd.DataFrame(np.square(f)).groupby(cu.day).mean()
    lag = 1 if not (cu.daily or horizon.startswith("next")) else int((horizon[4:] or 1)) + (0 if cu.daily else 1)
    var = df.shift(lag).ewm(halflife=20, min_periods=10, ignore_na=True).mean()
    s = np.sqrt(var).reindex(cu.day).to_numpy(np.float32)
    if horizon == "close":      # shrinks as the session runs out
        left = (end - np.arange(len(end))) / max(1, bars_per_day - 1)
        k = np.sqrt(np.clip(left, 1e-6, 1)) / math.sqrt(0.5)
        s = s * k[:, None].astype(np.float32)
    elif not cu.daily and not horizon.startswith("next"):   # the open and the close move more
        z = np.square(f / s)
        by = pd.DataFrame({"s": cu.slot, "d": cu.day, "z": np.nanmean(np.where(np.isfinite(z), z, np.nan), axis=1)})
        p = by.pivot_table(index="d", columns="s", values="z").shift(1).ewm(halflife=60, min_periods=20).mean()
        t = p.stack().reindex(pd.MultiIndex.from_arrays([cu.day, cu.slot])).to_numpy(np.float32)
        s = s * np.sqrt(np.clip(np.nan_to_num(t, nan=1.0), 0.2, 8.0))[:, None]
    return s


# ---- inputs ----------------------------------------------------------------------------------------------------------

def _roll(x: np.ndarray, n: int, how: str = "mean", least: int | None = None) -> np.ndarray:
    r = pd.DataFrame(x).rolling(n, min_periods=least or max(1, n // 2))
    return getattr(r, how)().to_numpy(np.float32)


def inputs(cu: Cube, spans: tuple[int, ...], per_day: int) -> tuple[np.ndarray, list[str], np.ndarray, np.ndarray]:
    """Per stock (and per index, same columns): (T, S+I, F) inputs, their names, (T, S+I, SEQ_CH) bar channels for the
    networks, and the (T, S+I) size of a normal bar. All from bars up to t."""
    T, M = cu.c.shape
    c, S = cu.c, cu.n_s
    lc = np.log(pd.DataFrame(c)).ffill(limit=3).to_numpy(np.float32)
    r = np.vstack([np.full((1, M), np.nan, np.float32), np.diff(lc, axis=0)])
    r[np.abs(r) > 0.25] = np.nan
    first = np.r_[True, cu.day[1:] != cu.day[:-1]]
    inside = r.copy()
    if not cu.daily:
        inside[first] = np.log(c[first] / cu.o[first])
    n20 = 20 * per_day if not cu.daily else 20
    sig = _roll(inside, n20, "std", n20 // 2)
    sig = np.where(sig > 1e-6, sig, np.nan)
    f: dict[str, np.ndarray] = {}
    cum = np.nancumsum(np.nan_to_num(r), axis=0)
    for n in spans:
        x = np.full((T, M), np.nan, np.float32)
        x[n:] = cum[n:] - cum[:-n]
        f[f"ret{n}"] = x / (sig * math.sqrt(n))
    tr = np.log(cu.h / cu.l)
    f["range"] = tr / sig
    f["cloc"] = np.where(cu.h > cu.l, (c - cu.l) / np.where(cu.h > cu.l, cu.h - cu.l, 1), 0.5)
    f["vol_now"] = np.log(_roll(np.abs(inside), max(3, per_day // 6 if not cu.daily else 5)) / _roll(np.abs(inside), n20))
    if cu.daily:
        base = _roll(cu.v, 20)
        for n in (20, 60, 250):
            f[f"hi{n}"] = (lc - np.log(_roll(cu.h, n, "max"))) / (sig * math.sqrt(n))
            f[f"lo{n}"] = (lc - np.log(_roll(cu.l, n, "min"))) / (sig * math.sqrt(n))
        f["gap"] = np.vstack([np.full((1, M), np.nan), np.log(cu.o[1:] / c[:-1])]) / sig
    else:
        g = pd.Series(cu.day)
        day_o = pd.DataFrame(np.where(first[:, None], cu.o, np.nan)).groupby(cu.day).transform("first").to_numpy(np.float32)
        hh = pd.DataFrame(cu.h).groupby(g).cummax().to_numpy(np.float32)
        ll = pd.DataFrame(cu.l).groupby(g).cummin().to_numpy(np.float32)
        sd = sig * math.sqrt(per_day)
        f["day_ret"] = np.log(c / day_o) / sd
        f["day_pos"] = np.where(hh > ll, (c - ll) / np.where(hh > ll, hh - ll, 1), 0.5)
        gap = np.where(first[:, None], np.vstack([np.full((1, M), np.nan), np.log(cu.o[1:] / c[:-1])]), np.nan)
        gap[np.abs(gap) > 0.25] = np.nan
        f["gap"] = pd.DataFrame(gap).groupby(g).transform("first").to_numpy(np.float32) / sd
        pv = pd.DataFrame(c * cu.v).groupby(g).cumsum().to_numpy()
        vv = pd.DataFrame(cu.v).groupby(g).cumsum().to_numpy()
        with np.errstate(divide="ignore", invalid="ignore"):
            f["vwap"] = np.where(vv > 0, np.log(c / (pv / np.where(vv > 0, vv, 1))), np.nan) / sd
        # volume against the same time of day over the last 20 sessions
        base = np.full((T, M), np.nan, np.float32)
        for s in np.unique(cu.slot):
            m = cu.slot == s
            base[m] = pd.DataFrame(cu.v[m]).shift(1).rolling(20, min_periods=5).mean().to_numpy(np.float32)
    with np.errstate(divide="ignore", invalid="ignore"):
        volx = np.log(np.clip(np.where(base > 0, cu.v / base, np.nan), 0.02, 50))
    f["volx"] = volx.astype(np.float32)
    f["volx3"] = _roll(f["volx"], 3)
    f["signed_vol"] = np.sign(np.nan_to_num(inside)) * f["volx"]
    # the market: both indices' recent moves, what the heaviest stocks did, how many stocks agree
    ones = np.ones((1, M), np.float32)
    names_i = cu.indices
    for k, ix in enumerate(names_i):
        for n in spans[:5]:
            f[f"{ix}_ret{n}"] = f[f"ret{n}"][:, [S + k]] * ones
        if "day_ret" in f:
            f[f"{ix}_day"] = f["day_ret"][:, [S + k]] * ones
    for n in spans[:3]:
        x = f[f"ret{n}"][:, :S]
        w0 = np.where(np.isfinite(x), cu.w[:, :, 0], 0)
        up = (w0 * (x > 0)).sum(1) / np.maximum(w0.sum(1), 1e-6)
        f[f"breadth{n}"] = up[:, None].astype(np.float32) * ones
        top = np.argsort(-cu.w[:, :, 0], axis=1)[:, :5]
        lead = np.nanmean(np.take_along_axis(np.nan_to_num(x), top, 1), axis=1)
        f[f"heavy_lead{n}"] = (lead - np.nansum(w0 * np.nan_to_num(x), 1) / np.maximum(w0.sum(1), 1e-6))[:, None].astype(np.float32) * ones
        f[f"spread{n}"] = np.nanstd(np.where(w0 > 0, x, np.nan), axis=1)[:, None].astype(np.float32) * ones
        # this stock against the index and against its sector
        f[f"own{n}"] = f[f"ret{n}"] - f[f"ret{n}"][:, [S]]
        sec = np.zeros((T, M), np.float32)
        for q in np.unique(cu.sector):
            m = np.flatnonzero(cu.sector == q)
            if len(m) > 1:
                sm = np.nansum(x[:, m], 1, keepdims=True)
                cnt = np.isfinite(x[:, m]).sum(1, keepdims=True)
                sec[:, m] = (sm - np.nan_to_num(x[:, m])) / np.maximum(cnt - 1, 1)
        f[f"sector{n}"] = sec
    vx = np.log(cu.vix.astype(np.float32))
    f["vix"] = vx[:, None] * ones
    d1 = per_day if not cu.daily else 5
    f["vix_chg"] = np.r_[np.full(d1, np.nan, np.float32), vx[d1:] - vx[:-d1]][:, None] * ones
    if not cu.daily:
        f["slot"] = (cu.slot / max(1, per_day - 1)).astype(np.float32)[:, None] * ones
    f["dow"] = pd.DatetimeIndex(cu.ts).dayofweek.to_numpy(np.float32)[:, None] * ones
    f["sig"] = np.log(sig)
    wt = np.zeros((T, M), np.float32)
    wt[:, :S] = cu.w[:, :, 0]
    f["weight"] = wt
    names = list(f)
    first32 = first[:, None].astype(np.float32) * ones
    seq = np.stack([np.clip(np.nan_to_num(r / sig), -8, 8), np.clip(np.nan_to_num(f["range"]), 0, 12) / 2,
                    np.nan_to_num(f["cloc"], nan=0.5) * 2 - 1, np.clip(np.nan_to_num(f["volx"]), -3, 3),
                    first32, np.clip(np.nan_to_num((r / sig)[:, [S]] * ones), -8, 8)], axis=2).astype(np.float32)
    x = np.empty((T, M, len(names)), np.float32)      # filled one input at a time: the laptop has 16 GB
    for k, n in enumerate(names):
        q = f.pop(n)
        x[:, :, k] = np.where(np.isfinite(q), q, np.nan)
    return x, names, seq, sig


@dataclass
class Data:
    cu: Cube
    x: np.ndarray             # (T, M, F)
    names: list[str]
    seq: np.ndarray           # (T, M, SEQ_CH)
    y: np.ndarray             # (T, M, H) real log moves
    s: np.ndarray             # (T, M, H) a normal move
    horizons: list[str]
    per_day: int


def build(cu: Cube, horizons: list[str], spans: tuple[int, ...]) -> Data:
    per_day = 1 if cu.daily else int(np.median(np.bincount(cu.day)[np.bincount(cu.day) > 0]))
    x, names, seq, _ = inputs(cu, spans, per_day)
    y = np.stack([forward(cu, h) for h in horizons], 2)
    s = np.stack([scale(cu, h, per_day) for h in horizons], 2)
    s[~(s > 1e-6)] = np.nan
    return Data(cu, x, names, seq, y, s, horizons, per_day)


def roll_up(d: Data, z: np.ndarray) -> np.ndarray:
    return roll_up_at(d, np.arange(len(z)), z)


def roll_up_at(d: Data, t: np.ndarray, z: np.ndarray) -> np.ndarray:
    """(len(t), S, H) stock forecasts in normal moves -> (len(t), I, H) index forecasts in log move: weight x size x forecast."""
    S = d.cu.n_s
    m = z * d.s[t, :S]
    ok = np.isfinite(m)
    out = np.full((len(z), len(d.cu.indices), z.shape[2]), np.nan, np.float32)
    for i in range(out.shape[1]):
        w = d.cu.w[t, :, i][:, :, None]
        cov = (w * ok).sum(1)
        out[:, i] = np.where(cov > 0.6, (w * np.nan_to_num(m)).sum(1) / np.maximum(cov, 1e-6), np.nan)
    return out


# ---- simple rules and trees --------------------------------------------------------------------------------------------

def usable(d: Data) -> np.ndarray:
    """(T, S) stocks that were in one of the indices at the time and have inputs."""
    S = d.cu.n_s
    return (d.cu.w.sum(2) > 0) & np.isfinite(d.cu.c[:, :S]) & np.isfinite(d.x[:, :S, d.names.index("sig")])


def ridge(x: np.ndarray, y: np.ndarray, xt: np.ndarray, lam: float = 200.0) -> np.ndarray:
    mu, sd = np.nanmean(x, 0), np.nanstd(x, 0) + 1e-6
    a, b = np.clip(np.nan_to_num((x - mu) / sd), -5, 5), np.clip(np.nan_to_num((xt - mu) / sd), -5, 5)
    k = np.linalg.solve(a.T @ a + lam * np.eye(a.shape[1]), a.T @ y)
    return b @ k


def lgb_fit(x, y, seed: int, rounds: int, leaf: int, leaves: int = 31):
    import lightgbm as lgb
    p = dict(objective="huber", alpha=1.5, learning_rate=0.03, num_leaves=leaves, min_data_in_leaf=leaf, feature_fraction=0.5,
             bagging_fraction=0.6, bagging_freq=1, lambda_l2=20.0, max_bin=127, verbose=-1, num_threads=THREADS, seed=seed)
    return lgb.train(p, lgb.Dataset(x, y), rounds)


def index_only(d: Data, tr: np.ndarray, te: np.ndarray, kind: str, seeds: int = 3) -> np.ndarray:
    """(len(te), I, H) forecasts from the index's own columns alone ("ridge", "trees"), from the weighted sum of the
    stocks' moves so far ("sum_so_far"), or from the index's columns plus the stocks' crowd columns ("crowd")."""
    S, I, H = d.cu.n_s, len(d.cu.indices), len(d.horizons)
    crowd = [k for k, n in enumerate(d.names) if n.startswith(("breadth", "heavy_lead", "spread"))]
    skip = set(crowd) | {k for k, n in enumerate(d.names) if n.startswith(("own", "sector", "weight"))}
    own = [k for k in range(len(d.names)) if k not in skip]
    out = np.full((len(te), I, H), np.nan, np.float32)
    for i in range(I):
        for h in range(H):
            yy = d.y[tr, S + i, h] / d.s[tr, S + i, h]
            ok = np.isfinite(yy)
            if ok.sum() < 200:
                continue
            t, y = tr[ok], np.clip(yy[ok], -CLIP, CLIP)
            if kind == "sum_so_far":
                k = [d.names.index(n) for n in ("day_ret", "ret1") if n in d.names]
                p = ridge(d.x[t, S + i][:, k], y, d.x[te, S + i][:, k])
            elif kind == "ridge":
                p = ridge(d.x[t, S + i][:, own], y, d.x[te, S + i][:, own])
            else:
                cols = own + (crowd if kind == "crowd" else [])
                leaf = max(40, len(t) // 60)
                p = np.mean([lgb_fit(d.x[t, S + i][:, cols], y, sd, 120, leaf, 8).predict(d.x[te, S + i][:, cols]) for sd in range(seeds)], 0)
            out[:, i, h] = p * d.s[te, S + i, h]
    return out


def stock_trees(d: Data, tr: np.ndarray, te: np.ndarray, seed: int = 0, max_rows: int = 1_500_000, against_average: bool = False,
                shuffle: bool = False) -> np.ndarray:
    """(len(te), S, H) one tree model per horizon over all stocks: each stock's full move, in its normal moves.
    against_average: the first version's target (the shared move taken out). shuffle: outcomes from other sessions."""
    S, H = d.cu.n_s, len(d.horizons)
    use = usable(d)
    out = np.full((len(te), S, H), np.nan, np.float32)
    rng = np.random.default_rng(seed)
    a, b = np.nonzero(use[te])
    for h in range(H):
        z = d.y[tr, :S, h] / d.s[tr, :S, h]
        if against_average:
            z = z - np.nanmean(np.where(use[tr], z, np.nan), axis=1, keepdims=True)
        if shuffle:         # whole blocks of time are moved, so the stocks still move together
            z = np.roll(z, int(rng.integers(len(z) // 4, 3 * len(z) // 4)), axis=0)
        i, j = np.nonzero(np.isfinite(z) & use[tr])
        if len(i) < 2000:
            continue
        if len(i) > max_rows:
            k = rng.choice(len(i), max_rows, replace=False)
            i, j = i[k], j[k]
        m = lgb_fit(d.x[tr[i], j], np.clip(z[i, j], -CLIP, CLIP), seed, 250, max(200, len(i) // 400))
        out[a, b, h] = m.predict(d.x[te[a], b])
    return out


# ---- networks ----------------------------------------------------------------------------------------------------------

def make_net(n_feat: int, n_h: int, attention: bool, width: int = 48, drop: float = 0.2):
    import torch
    from torch import nn

    class Net(nn.Module):
        """One shared reader for every stock: a GRU over its last bars and a layer over its summary inputs. With
        attention, the stocks then look at each other (which ones lead, which follow) before each forecast."""

        def __init__(self):
            super().__init__()
            self.gru = nn.GRU(SEQ_CH, width, batch_first=True)
            self.tab = nn.Sequential(nn.Linear(n_feat, width), nn.GELU(), nn.Dropout(drop))
            self.mix = nn.Sequential(nn.Linear(2 * width, width), nn.GELU(), nn.Dropout(drop))
            if attention:
                lay = nn.TransformerEncoderLayer(width, 4, 2 * width, drop, batch_first=True, norm_first=True)
                self.att = nn.TransformerEncoder(lay, 2, enable_nested_tensor=False)
            self.attention = attention
            self.out = nn.Linear(width, n_h)
            nn.init.zeros_(self.out.weight)
            nn.init.zeros_(self.out.bias)

        def forward(self, seq, x, mask):          # (B, S, L, C), (B, S, F), (B, S) True where the stock counts
            B, S, L, C = seq.shape
            g = self.gru(seq.reshape(B * S, L, C))[1][0].reshape(B, S, -1)
            e = self.mix(torch.cat([g, self.tab(x)], 2))
            if self.attention:      # a moment with no usable stock would leave nothing to look at (NaN): open it, it is not scored
                e = self.att(e, src_key_padding_mask=~(mask | ~mask.any(1, keepdim=True)))
            return self.out(e)

    return Net()


def fit_net(d: Data, tr: np.ndarray, te: np.ndarray, attention: bool, seed: int = 0, seq_len: int = 48, epochs: int = 8,
            batch: int = 256, index_loss: float = 1.0, device: str | None = None, lr: float = 1e-3, shuffle: bool = False,
            steps: int | None = None, log=print) -> np.ndarray:
    """(len(te), S, H) forecasts. Taught on two things at once: every stock's own move, and the index's move from the
    forecasts added up by weight. The last 12% of the training sessions pick the epoch; nothing after `tr` is seen."""
    import torch

    dev = device or ("cuda" if torch.cuda.is_available() else "cpu")
    torch.manual_seed(seed)
    rng = np.random.default_rng(seed)
    S, I, H = d.cu.n_s, len(d.cu.indices), len(d.horizons)
    tr, te = tr[tr >= seq_len], te
    mu = np.nanmean(d.x[tr[:: max(1, len(tr) // 4000)], :S], axis=(0, 1))
    sd = np.nanstd(d.x[tr[:: max(1, len(tr) // 4000)], :S], axis=(0, 1)) + 1e-6
    use = usable(d)
    seq_t = torch.tensor(d.seq[:, :S], device=dev)

    def tens(t: np.ndarray, targets: np.ndarray | None = None):
        x = torch.tensor(np.clip(np.nan_to_num((d.x[t, :S] - mu) / sd), -6, 6), device=dev)
        ix = torch.as_tensor(np.maximum(t[:, None] + np.arange(-seq_len + 1, 1)[None], 0), device=dev)
        sq = seq_t[ix].permute(0, 2, 1, 3)
        k = torch.tensor(use[t], device=dev)
        if targets is None:
            return sq, x, k
        q = targets
        z = np.clip(d.y[q] / d.s[q], -CLIP, CLIP)
        ws = d.cu.w[t][:, :, :, None] * (d.s[t, :S] / 1.0)[:, :, None, :]      # weight x size
        ws = np.nan_to_num(ws) * use[t][:, :, None, None]
        cov = (d.cu.w[t] * use[t][:, :, None]).sum(1)[:, :, None]
        ws = ws / np.maximum(cov[:, None], 0.3) / np.nan_to_num(d.s[t, S:], nan=1.0)[:, None]
        return sq, x, k, torch.tensor(z, device=dev, dtype=torch.float32), torch.tensor(ws, device=dev, dtype=torch.float32)

    def loss_of(net, b):
        sq, x, k, z, ws = b
        p = net(sq, x, k)
        ys, yi = z[:, :S], z[:, S:]
        ms = torch.isfinite(ys) & k[:, :, None]
        hub = torch.nn.functional.huber_loss
        a = hub(p[ms], ys[ms], delta=1.5) if ms.any() else p.sum() * 0
        pi = torch.einsum("bsh,bsih->bih", p, ws)
        mi = torch.isfinite(yi)
        c = hub(pi[mi], yi[mi], delta=1.5) if mi.any() else p.sum() * 0
        return a, c

    days = np.unique(d.cu.day[tr])
    cut = days[int(len(days) * 0.88)]
    va, fit = tr[d.cu.day[tr] >= cut], tr[d.cu.day[tr] < cut - 2]
    q_of = np.arange(len(d.cu.ts))
    if shuffle:                                       # the luck run: outcomes from another stretch of time
        q_of = np.roll(q_of, len(tr) // 2)
    net = make_net(d.x.shape[2], H, attention).to(dev)
    opt = torch.optim.AdamW(net.parameters(), lr=lr, weight_decay=0.05)
    per = steps or max(1, len(fit) // batch)
    sched = torch.optim.lr_scheduler.OneCycleLR(opt, lr * 2, total_steps=per * epochs)
    best, state = math.inf, None
    for ep in range(epochs):
        net.train()
        t0, tot = time.time(), 0.0
        order = rng.permutation(fit)
        for n in range(per):
            t = np.sort(order[(n * batch) % len(fit): (n * batch) % len(fit) + batch])
            a, c = loss_of(net, tens(t, q_of[t]))
            opt.zero_grad()
            (a + index_loss * c).backward()
            torch.nn.utils.clip_grad_norm_(net.parameters(), 1.0)
            opt.step()
            sched.step()
            tot += float(a.detach())
        net.eval()
        with torch.no_grad():
            step = va[:: max(1, len(va) // 6000)]
            v = [loss_of(net, tens(q, q_of[q])) for q in np.array_split(step, max(1, len(step) // batch))]
            v = float(np.nanmean([float(a + index_loss * c) for a, c in v]))
        log(f"    epoch {ep}: fit {tot / per:.4f} check {v:.5f} {time.time() - t0:.0f}s")
        if v < best or state is None:
            best, state = v, {k: q.detach().clone() for k, q in net.state_dict().items()}
    net.load_state_dict(state)
    net.eval()
    out = np.full((len(te), S, H), np.nan, np.float32)
    with torch.no_grad():
        for q in np.array_split(np.arange(len(te)), max(1, len(te) // 512)):
            p = net(*tens(te[q])).float().cpu().numpy()
            out[q] = np.where(use[te[q]][:, :, None], p, np.nan)
    return out


# ---- scores --------------------------------------------------------------------------------------------------------------

def score(day: np.ndarray, pred: np.ndarray, real: np.ndarray, size: np.ndarray, boots: int = 1000, seed: int = 0) -> dict:
    """How a forecast did: `corr` with the real move, `r2` against forecasting no change (0 is no better), `hit` the share of
    right directions with the share of the commoner direction beside it, and the same on the fifth of the moments the model was surest of.
    `low`/`high`: the middle 90% of corr when whole sessions are drawn again at random."""
    ok = np.isfinite(pred) & np.isfinite(real) & np.isfinite(size)
    if ok.sum() < 50:
        return {"n": int(ok.sum())}
    d, p, y = day[ok], pred[ok] / size[ok], np.clip(real[ok] / size[ok], -8, 8)
    raw = real[ok] * 1e4
    corr = lambda a, b: float(np.corrcoef(a, b)[0, 1]) if a.std() > 1e-12 else 0.0  # noqa: E731
    top = np.abs(p) >= np.quantile(np.abs(p), 0.8)
    side = np.sign(p)
    out = {"n": int(ok.sum()), "days": int(len(np.unique(d))), "corr": corr(p, y), "r2": float(1 - np.mean((y - p) ** 2) / np.mean(y ** 2)),
           "hit": float(np.mean(side == np.sign(y))), "always": float(max(np.mean(y > 0), np.mean(y < 0))), "bps": float(np.mean(side * raw)),
           "hit_sure": float(np.mean(side[top] == np.sign(y[top]))), "bps_sure": float(np.mean(side[top] * raw[top])),
           "usual_move_bps": float(np.mean(np.abs(raw)))}
    # resample sessions through per-session sums
    g = pd.DataFrame({"d": d, "n": 1.0, "p": p, "y": y, "pp": p * p, "yy": y * y, "py": p * y}).groupby("d").sum().to_numpy()
    rng = np.random.default_rng(seed)
    k = rng.integers(0, len(g), (boots, len(g)))
    n, sp, sy, pp, yy, py = np.moveaxis(g[k].sum(1), 1, 0)
    den = np.sqrt(np.maximum((pp - sp * sp / n) * (yy - sy * sy / n), 1e-12))
    c = (py - sp * sy / n) / den
    out["low"], out["high"] = float(np.quantile(c, 0.05)), float(np.quantile(c, 0.95))
    return out


def stock_score(d: Data, te: np.ndarray, z: np.ndarray, h: int) -> dict:
    """How good the single-stock forecasts are: over all of them, and the average stock's own score."""
    S = d.cu.n_s
    y = d.y[te, :S, h] / d.s[te, :S, h]
    ok = np.isfinite(y) & np.isfinite(z[:, :, h])
    p, r = np.where(ok, z[:, :, h], np.nan), np.where(ok, np.clip(y, -8, 8), np.nan)
    if ok.sum() < 500:
        return {"n": int(ok.sum())}
    each = [np.corrcoef(p[ok[:, j], j], r[ok[:, j], j])[0, 1] for j in range(S) if ok[:, j].sum() > 100 and np.nanstd(p[:, j]) > 1e-9]
    pa, ra = p - np.nanmean(p, 1, keepdims=True), r - np.nanmean(r, 1, keepdims=True)
    m = ok & np.isfinite(pa) & np.isfinite(ra)
    return {"n": int(ok.sum()), "corr": float(np.corrcoef(p[ok], r[ok])[0, 1]), "corr_each": float(np.nanmean(each)),
            "share_above_zero": float(np.mean(np.array(each) > 0)), "corr_against_average": float(np.corrcoef(pa[m], ra[m])[0, 1]),
            "hit": float(np.mean(np.sign(p[ok]) == np.sign(r[ok])))}
