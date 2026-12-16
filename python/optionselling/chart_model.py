"""The shared chart model: one chart encoder pretrained on many markets, with small heads on top.

Step 3 of the Option Desk build order (expansion plan Part 3, "Shared with Part 1 and the risk plan"). The
encoder reads a market's last 60 daily bars and a few summary numbers and turns them into a short vector; each
user adds its own head:
  * the risk model (risk plan Phase 2): overnight gap and worst move quantiles, the chance of a 2-sigma day;
  * the master trade manager (Part 3): stop, target and tail chances of the desk's standard trade;
  * the Part 1 stock forecaster: the next day's move.
This module pretrains the encoder with all of those heads at once and fine-tunes the heads for Nifty and Bank
Nifty. It does not change the desk: nothing here is read by the Rust side yet (serving comes with step 4).

Making markets comparable. Every number is in units of that market's own daily volatility (sigma: the 20-day
standard deviation of daily log returns at the decision close). No price, symbol or market name goes in, so the
model learns chart patterns, not places.

Masks. Markets with closes only (the repo's overseas history) train only the close-based heads; open, high and
low based targets and inputs are masked for them, and for any stretch where the opens are just the previous
close (Indian index opens before 2011).

Targets, all from the close of day t, in sigma(t) units of log price:
  quantiles (5%, 50%, 95%): ret1 (next close), dn5 / up5 (lowest / highest close in 5 sessions),
      gap (next open), lo1 / hi1 (next day's low / high), lo5 / hi5 (lowest low / highest high in 5 sessions)
  chances: big1 (next close moves more than 2 sigma), and for a long and a short entered at the close with the
      stop 1 sigma away, target 2 sigma away and a 5-session time exit: stop hit, target reached, tail (a loss
      worse than 2R, which only a gap or a fast move through the stop can give).

The splits follow the risk plan's Phase 0: develop up to 2023, choose on 2024, 2025 is the hold-out read once,
2026 is already seen and can only confirm.
"""
from __future__ import annotations

import math
from dataclasses import dataclass, field

import numpy as np
import pandas as pd

QUANTILES = (0.05, 0.5, 0.95)
SEQ_LEN = 60
HORIZON = 5
STOP, TARGET, TAIL = 1.0, 2.0, 2.0       # in sigma: stop, target, and "a loss worse than 2R"
QUANT_TARGETS = ("ret1", "dn5", "up5", "gap", "lo1", "hi1", "lo5", "hi5")
PROB_TARGETS = ("big1", "long_stop", "long_target", "long_tail", "short_stop", "short_target", "short_tail")
CLOSE_TARGETS = {"ret1", "dn5", "up5", "big1"}
# the targets the risk model and the master manager lean on; the skill summary is their average
RISK_TARGETS = ("gap", "lo1", "hi1", "lo5", "hi5", "dn5", "up5", "big1", "long_tail", "short_tail",
                "long_stop", "short_stop")
SEQ_CHANNELS = ("ret", "gap", "high", "low", "ohlc", "vol_path", "volume", "has_volume")
VOL_INDEX = {"india": "india_vix", "us": "us_vix"}


def output_names() -> list[str]:
    return [f"{t}_q{int(q * 100):02d}" for t in QUANT_TARGETS for q in QUANTILES] + list(PROB_TARGETS)


N_OUT = len(QUANT_TARGETS) * len(QUANTILES) + len(PROB_TARGETS)


# ---- per-market frame ------------------------------------------------------------------------------------------------

def sigma(close: pd.Series, n: int = 20) -> pd.Series:
    r = np.log(close).diff()
    s = r.rolling(n, min_periods=min(10, n)).std()
    floor = s.rolling(252, min_periods=60).median() * 0.25
    return s.clip(lower=floor.fillna(0)).replace(0, np.nan)


def reliable_opens(df: pd.DataFrame, window: int = 60) -> pd.Series:
    """False where opens are not real: missing, or mostly within 0.05% of the previous close over the window
    (Nifty's opens before 2011 are: 55-69% of days, against about 10% since)."""
    near = (df["open"] / df["close"].shift(1) - 1).abs() < 5e-4
    share = near.astype(float).rolling(window, min_periods=10).mean().fillna(1.0)
    return df["open"].notna() & (share < 0.35)


def _rsi(close: pd.Series, n: int = 14) -> pd.Series:
    d = close.diff()
    up = d.clip(lower=0).ewm(alpha=1 / n, adjust=False).mean()
    dn = (-d.clip(upper=0)).ewm(alpha=1 / n, adjust=False).mean()
    return 100 - 100 / (1 + up / dn.replace(0, np.nan))


def market_frame(df: pd.DataFrame, vol_index: pd.Series | None = None) -> pd.DataFrame:
    """Summary inputs, sequence channels (unscaled), targets and masks for every day of one market."""
    c, o, h, lo = df["close"], df["open"], df["high"], df["low"]
    lc = np.log(c)
    sig = sigma(c)
    ohlc = h.notna() & lo.notna()
    oko = reliable_opens(df) & ohlc
    f = pd.DataFrame(index=df.index)
    f["sigma"] = sig
    # summary inputs (NaN where they cannot be known)
    for k in (1, 2, 5, 10, 20, 60):
        f[f"x_ret{k}"] = (lc - lc.shift(k)) / (sig * math.sqrt(k))
    for n in (20, 50, 200):
        f[f"x_ma{n}"] = (lc - np.log(c.rolling(n, min_periods=n // 2).mean())) / sig
    for n in (20, 55, 252):
        f[f"x_hi{n}"] = (lc - np.log(c.rolling(n, min_periods=n // 2).max())) / sig
        f[f"x_lo{n}"] = (lc - np.log(c.rolling(n, min_periods=n // 2).min())) / sig
    s5 = sigma(c, 5)
    f["x_vol5_20"] = np.log(s5 / sig)
    f["x_vol20_252"] = np.log(sig / sig.rolling(252, min_periods=60).median())
    f["x_rsi"] = _rsi(c) / 100 - 0.5
    f["x_dow"] = df.index.dayofweek / 4.0
    nxt = pd.Series(df.index, index=df.index).shift(-1)
    f["x_break"] = ((nxt - pd.Series(df.index, index=df.index)).dt.days.clip(upper=5)).astype(float)  # calendar known
    rng = (np.log(h) - np.log(lo)) / sig
    f["x_gap_last"] = np.where(oko, (np.log(o) - lc.shift(1)) / sig, np.nan)
    f["x_range_last"] = np.where(ohlc, rng, np.nan)
    f["x_range5"] = np.where(ohlc, rng.rolling(5, min_periods=3).mean(), np.nan)
    f["x_cloc"] = np.where(ohlc, (c - lo) / (h - lo).replace(0, np.nan) - 0.5, np.nan)
    f["x_ohlc"] = ohlc.astype(float)
    if vol_index is not None:
        v = vol_index.reindex(df.index).ffill(limit=3)
        f["x_vix"] = np.log(v / v.rolling(252, min_periods=60).median())
        f["x_vix_chg1"] = np.log(v / v.shift(1))
        f["x_vix_chg5"] = np.log(v / v.shift(5))
        f["x_vix_vs_rv"] = np.log((v / 100 / math.sqrt(252)) / sig)
    else:
        for k in ("x_vix", "x_vix_chg1", "x_vix_chg5", "x_vix_vs_rv"):
            f[k] = np.nan
    # sequence channels (scaled by the decision day's sigma later)
    f["s_ret"] = lc.diff()
    f["s_gap"] = np.where(oko, np.log(o) - lc.shift(1), 0.0)
    f["s_high"] = np.where(ohlc, np.log(h) - lc.shift(1), 0.0)
    f["s_low"] = np.where(ohlc, np.log(lo) - lc.shift(1), 0.0)
    f["s_ohlc"] = ohlc.astype(float)
    f["s_sig"] = sig
    vol = df["volume"] if "volume" in df else pd.Series(np.nan, index=df.index)
    lv = np.log(vol.where(vol > 0))
    vz = (lv - lv.rolling(20, min_periods=10).mean()) / lv.rolling(20, min_periods=10).std()
    f["s_volume"] = vz.fillna(0.0).clip(-5, 5)
    f["s_has_volume"] = vz.notna().astype(float)
    # targets
    fut_c = np.column_stack([lc.shift(-k) for k in range(1, HORIZON + 1)]) - lc.to_numpy()[:, None]
    sg = sig.to_numpy()[:, None]
    f["t_ret1"] = fut_c[:, 0] / sg[:, 0]
    full_c = ~np.isnan(fut_c).any(axis=1)
    f["t_dn5"] = np.where(full_c, np.nanmin(np.where(np.isnan(fut_c), np.inf, fut_c), axis=1) / sg[:, 0], np.nan)
    f["t_up5"] = np.where(full_c, np.nanmax(np.where(np.isnan(fut_c), -np.inf, fut_c), axis=1) / sg[:, 0], np.nan)
    f["t_big1"] = np.where(np.isnan(f["t_ret1"]), np.nan, (f["t_ret1"].abs() > 2).astype(float))
    lh, ll, lo_ = np.log(h), np.log(lo), np.log(o)
    fut_o = np.column_stack([lo_.shift(-k) for k in range(1, HORIZON + 1)]) - lc.to_numpy()[:, None]
    fut_h = np.column_stack([lh.shift(-k) for k in range(1, HORIZON + 1)]) - lc.to_numpy()[:, None]
    fut_l = np.column_stack([ll.shift(-k) for k in range(1, HORIZON + 1)]) - lc.to_numpy()[:, None]
    ok_o = np.column_stack([oko.shift(-k, fill_value=False) for k in range(1, HORIZON + 1)]).astype(bool)
    ok_hl = np.column_stack([ohlc.shift(-k, fill_value=False) for k in range(1, HORIZON + 1)]).astype(bool)
    f["t_gap"] = np.where(ok_o[:, 0], fut_o[:, 0] / sg[:, 0], np.nan)
    f["t_lo1"] = np.where(ok_hl[:, 0], fut_l[:, 0] / sg[:, 0], np.nan)
    f["t_hi1"] = np.where(ok_hl[:, 0], fut_h[:, 0] / sg[:, 0], np.nan)
    all_hl = ok_hl.all(axis=1) & full_c
    f["t_lo5"] = np.where(all_hl, np.nanmin(np.where(ok_hl, fut_l, np.inf), axis=1) / sg[:, 0], np.nan)
    f["t_hi5"] = np.where(all_hl, np.nanmax(np.where(ok_hl, fut_h, -np.inf), axis=1) / sg[:, 0], np.nan)
    path_ok = all_hl & ok_o.all(axis=1)
    for side, sgn in (("long", 1.0), ("short", -1.0)):
        r = trade_paths(sgn * fut_o / sg, sgn * fut_c / sg,
                        np.where(sgn > 0, fut_h, -fut_l) / sg, np.where(sgn > 0, fut_l, -fut_h) / sg)
        for k in ("stop", "target", "tail"):
            f[f"t_{side}_{k}"] = np.where(path_ok, r[k], np.nan)
        f[f"r_{side}"] = np.where(path_ok, r["r"], np.nan)
    return f


def trade_paths(o, c, fav, adv) -> dict[str, np.ndarray]:
    """The desk's standard trade on daily bars, in R (1R = the 1-sigma stop), entered at the close.

    o, c, fav, adv: (n, HORIZON) moves from the entry close to each later day's open, close, best and worst
    price, signed so up is good for the position. Each day: an open beyond the stop exits there (a gap through
    the stop: the loss can pass 1R); an open beyond the target exits there; then the stop is checked before the
    target (when both fall inside one bar the stop is assumed first, the cautious reading); after HORIZON days
    the trade exits at the close."""
    n = o.shape[0]
    r = np.full(n, np.nan)
    stop = np.zeros(n)
    tgt = np.zeros(n)
    done = np.zeros(n, dtype=bool)
    for k in range(o.shape[1]):
        ok = ~done
        g_stop = ok & (o[:, k] <= -STOP)
        r[g_stop], stop[g_stop], done[g_stop] = o[g_stop, k], 1, True
        ok = ~done
        g_tgt = ok & (o[:, k] >= TARGET)
        r[g_tgt], tgt[g_tgt], done[g_tgt] = o[g_tgt, k], 1, True
        ok = ~done
        hit = ok & (adv[:, k] <= -STOP)
        r[hit], stop[hit], done[hit] = -STOP, 1, True
        ok = ~done
        hit = ok & (fav[:, k] >= TARGET)
        r[hit], tgt[hit], done[hit] = TARGET, 1, True
    ok = ~done
    r[ok] = c[ok, -1]
    return {"r": r, "stop": stop, "target": tgt, "tail": (r < -TAIL).astype(float)}


# ---- dataset -----------------------------------------------------------------------------------------------------

X_COLS: list[str] = []  # filled on first build


@dataclass
class Dataset:
    seq: np.ndarray          # (n, SEQ_LEN, channels) float32
    x: np.ndarray            # (n, features) float32, NaN where unknown
    y: np.ndarray            # (n, len(QUANT_TARGETS) + len(PROB_TARGETS)) float32, NaN where unknown
    market: np.ndarray       # (n,) market key
    day: np.ndarray          # (n,) datetime64[D]
    r: dict = field(default_factory=dict)   # standard-trade results in R by side, for the trade test
    x_cols: list[str] = field(default_factory=list)

    def take(self, m: np.ndarray) -> "Dataset":
        return Dataset(self.seq[m], self.x[m], self.y[m], self.market[m], self.day[m],
                       {k: v[m] for k, v in self.r.items()}, self.x_cols)

    def __len__(self) -> int:
        return len(self.day)


TARGET_COLS = [f"t_{t}" for t in QUANT_TARGETS + PROB_TARGETS]


def build(markets: dict[str, tuple[dict, pd.DataFrame]], vol_indexes: dict[str, pd.Series] | None = None,
          seq_len: int = SEQ_LEN, shift_inputs: int = 0) -> Dataset:
    """Rows for every market and day with a full input window and at least one target.

    shift_inputs=1 builds the look-ahead check: every input comes from one bar earlier, targets unchanged."""
    vol_indexes = vol_indexes or {}
    seqs, xs, ys, mk, dy, rl, rs = [], [], [], [], [], [], []
    x_cols = None
    for key, (row, df) in markets.items():
        vix = vol_indexes.get(VOL_INDEX.get(row.get("region", ""), ""))
        if key == "ndx" and "vxn" in vol_indexes:
            vix = vol_indexes["vxn"]
        f = market_frame(df, vix)
        x_cols = [c for c in f.columns if c.startswith("x_")]
        sig = f["sigma"].to_numpy()
        ch = np.column_stack([f["s_ret"], f["s_gap"], f["s_high"], f["s_low"], f["s_ohlc"], np.log(f["s_sig"]),
                              f["s_volume"], f["s_has_volume"]]).astype(np.float64)
        X = f[x_cols].to_numpy(dtype=np.float64)
        Y = f[TARGET_COLS].to_numpy(dtype=np.float64)
        n = len(f)
        start = seq_len + 20 + shift_inputs
        idx = np.arange(start, n)
        idx = idx[np.isfinite(sig[idx - shift_inputs]) & ~np.isnan(Y[idx]).all(axis=1)]
        if not len(idx):
            continue
        src = idx - shift_inputs
        win = src[:, None] + np.arange(-seq_len + 1, 1)[None, :]
        w = ch[win]                                   # (m, L, C)
        s_dec = sig[src][:, None]
        for j in (0, 1, 2, 3):                          # moves in the decision day's sigma
            w[:, :, j] = w[:, :, j] / s_dec
        w[:, :, 5] = w[:, :, 5] - np.log(s_dec)         # volatility path relative to now
        w = np.nan_to_num(np.clip(w, -10, 10), nan=0.0)
        seqs.append(w.astype(np.float32))
        xs.append(X[src].astype(np.float32))
        ys.append(Y[idx].astype(np.float32))
        mk.append(np.full(len(idx), key))
        dy.append(f.index.to_numpy()[idx].astype("datetime64[D]"))
        rl.append(f["r_long"].to_numpy()[idx])
        rs.append(f["r_short"].to_numpy()[idx])
    return Dataset(np.concatenate(seqs), np.concatenate(xs), np.concatenate(ys), np.concatenate(mk),
                   np.concatenate(dy), {"long": np.concatenate(rl), "short": np.concatenate(rs)}, x_cols or [])


# ---- splits ------------------------------------------------------------------------------------------------------

@dataclass(frozen=True)
class Splits:
    develop_end: str = "2023-12-31"
    choose: tuple[str, str] = ("2024-01-01", "2024-12-31")
    holdout: tuple[str, str] = ("2025-01-01", "2025-12-31")
    seen: tuple[str, str] = ("2026-01-01", "2026-12-31")
    embargo_days: int = 10     # calendar days dropped before each later period: their targets reach into it

    def develop(self, ds: Dataset) -> np.ndarray:
        end = np.datetime64(self.develop_end) - np.timedelta64(self.embargo_days, "D")
        return ds.day <= end

    def period(self, ds: Dataset, p: tuple[str, str]) -> np.ndarray:
        return (ds.day >= np.datetime64(p[0])) & (ds.day <= np.datetime64(p[1]))


# ---- losses and scores --------------------------------------------------------------------------------------------

def pinball(y: np.ndarray, q: np.ndarray, tau: float) -> np.ndarray:
    d = y - q
    return np.maximum(tau * d, (tau - 1) * d)


def logloss(y: np.ndarray, p: np.ndarray) -> np.ndarray:
    p = np.clip(p, 1e-4, 1 - 1e-4)
    return -(y * np.log(p) + (1 - y) * np.log(1 - p))


def target_losses(y: np.ndarray, pred: np.ndarray) -> dict[str, float]:
    """Mean loss per target on the rows where it is known: average pinball over the quantiles, or log loss.
    pred has N_OUT columns: quantile values, then probabilities."""
    out = {}
    nq = len(QUANTILES)
    for i, t in enumerate(QUANT_TARGETS):
        ok = ~np.isnan(y[:, i])
        if ok.sum():
            out[t] = float(np.mean([pinball(y[ok, i], pred[ok, i * nq + j], tau).mean()
                                    for j, tau in enumerate(QUANTILES)]))
    base = len(QUANT_TARGETS) * nq
    for k, t in enumerate(PROB_TARGETS):
        i = len(QUANT_TARGETS) + k
        ok = ~np.isnan(y[:, i])
        if ok.sum():
            out[t] = float(logloss(y[ok, i], pred[ok, base + k]).mean())
    return out


def coverage(y: np.ndarray, pred: np.ndarray) -> dict[str, float]:
    """Share of known rows inside the 5-95% band, per quantile target (aim 90%)."""
    nq = len(QUANTILES)
    out = {}
    for i, t in enumerate(QUANT_TARGETS):
        ok = ~np.isnan(y[:, i])
        if ok.sum():
            lo, hi = pred[ok, i * nq], pred[ok, i * nq + nq - 1]
            out[t] = float(((y[ok, i] >= lo) & (y[ok, i] <= hi)).mean())
    return out


def skill(model: dict[str, float], clim: dict[str, float], targets=RISK_TARGETS) -> dict[str, float]:
    """1 - loss / climatology loss, per target and averaged over `targets` (positive: better than climatology)."""
    s = {t: 1 - model[t] / clim[t] for t in model if t in clim and clim[t] > 0}
    keep = [s[t] for t in targets if t in s]
    s["mean"] = float(np.mean(keep)) if keep else float("nan")
    return s


# ---- climatology baseline ---------------------------------------------------------------------------------------

def climatology(train_y: np.ndarray) -> np.ndarray:
    """One row of N_OUT predictions: the training rows' own quantiles and rates."""
    out = []
    for i, _ in enumerate(QUANT_TARGETS):
        v = train_y[:, i][~np.isnan(train_y[:, i])]
        out += [float(np.quantile(v, q)) if len(v) else 0.0 for q in QUANTILES]
    for k, _ in enumerate(PROB_TARGETS):
        v = train_y[:, len(QUANT_TARGETS) + k]
        v = v[~np.isnan(v)]
        out.append(float(v.mean()) if len(v) else 0.5)
    return np.array(out, dtype=np.float64)


# ---- gradient boosting baselines ------------------------------------------------------------------------------------

def fit_lgbm(train: Dataset, valid: Dataset | None = None, seed: int = 0, n_estimators: int = 400,
             targets=None) -> dict:
    """One LightGBM model per output (quantile objective or binary), on the summary inputs only.
    Early stopping on `valid` when given. Returns {output index: booster or a constant}."""
    import lightgbm as lgb

    models = {}
    nq = len(QUANTILES)
    names = output_names()
    params = dict(learning_rate=0.03, num_leaves=15, min_data_in_leaf=50, bagging_fraction=0.8, bagging_freq=1,
                  feature_fraction=0.8, lambda_l2=1.0, seed=seed, verbose=-1, num_threads=4)
    for out_i, _ in enumerate(names):
        if out_i < len(QUANT_TARGETS) * nq:
            ti, tau = out_i // nq, QUANTILES[out_i % nq]
            tname = QUANT_TARGETS[ti]
            obj = dict(objective="quantile", alpha=tau)
        else:
            ti = len(QUANT_TARGETS) + (out_i - len(QUANT_TARGETS) * nq)
            tname = PROB_TARGETS[ti - len(QUANT_TARGETS)]
            obj = dict(objective="binary")
        if targets and tname not in targets:
            continue
        ok = ~np.isnan(train.y[:, ti])
        if ok.sum() < 200:
            continue
        y = train.y[ok, ti]
        if obj["objective"] == "binary" and y.min() == y.max():
            models[out_i] = float(y.mean())
            continue
        dtrain = lgb.Dataset(train.x[ok], y, free_raw_data=False)
        kw = {}
        if valid is not None:
            okv = ~np.isnan(valid.y[:, ti])
            if okv.sum() >= 50:
                kw = dict(valid_sets=[lgb.Dataset(valid.x[okv], valid.y[okv, ti], reference=dtrain)],
                          callbacks=[lgb.early_stopping(40, verbose=False)])
        models[out_i] = lgb.train({**params, **obj}, dtrain, num_boost_round=n_estimators, **kw)
    return models


def predict_lgbm(models: dict, ds: Dataset, fallback: np.ndarray) -> np.ndarray:
    """Predictions from fit_lgbm's models (quantile values and probabilities); outputs without a model keep the
    fallback row (climatology)."""
    out = np.tile(fallback, (len(ds), 1))
    for i, m in models.items():
        out[:, i] = m if isinstance(m, float) else m.predict(ds.x, num_iteration=m.best_iteration or None)
    return _sort_quantiles(out)


def _sort_quantiles(pred: np.ndarray) -> np.ndarray:
    nq = len(QUANTILES)
    for i in range(len(QUANT_TARGETS)):
        pred[:, i * nq:(i + 1) * nq] = np.sort(pred[:, i * nq:(i + 1) * nq], axis=1)
    return pred
