"""The chart model as the desk runs it: plain numpy, no PyTorch (Profile 6 and the advice log).

The chart model (chart_model.py, chart_net.py; step 3) reads an index's last 60 daily bars and its summary inputs
and predicts the next days' risk: quantiles of the next close, gap, lows and highs, and the chances of the standard
trade's stop and target. This module runs the exported network (GRU, two layers, heads; 5 seeds averaged) in numpy,
so the result can be checked against the Rust port (rust/crates/opening/src/chart_live.rs) without PyTorch.

The filter (tools/run_chart_model.py): a directional trade is skipped when the predicted chance of its stop is above
the trend book's threshold; a non-directional sold position when the widest predicted 5-day close (the larger of the
95% best close and minus the 5% worst) is above the short_vol book's. Both thresholds are fixed per index from 2024:
the skip share that saved the most there (60% and 30%), as the run chose them.

The file the desk reads: trained/algo_models/chart.npz (Nifty) and trained/banknifty/algo_models/chart.npz, with
chart.json beside each (input names, thresholds, the reviewer's verdicts), made by tools/export_chart_live.py.
"""
from __future__ import annotations

import math

import numpy as np

from . import chart_model as cm

NQ = len(cm.QUANTILES)
PROB0 = len(cm.QUANT_TARGETS) * NQ


def _sigmoid(x):
    return 1.0 / (1.0 + np.exp(-x))


def _gelu(x):
    erf = np.vectorize(math.erf)
    return 0.5 * x * (1.0 + erf(x / math.sqrt(2.0)))


def forward(w: dict, seq: np.ndarray, x: np.ndarray) -> np.ndarray:
    """Raw outputs (quantile values, then chance logits) of one exported network.

    w: the arrays of chart_net.export_numpy (keys with '__' for '.'); seq (n, 60, 8); x (n, inputs) with NaN where
    unknown."""
    seq = seq.astype(np.float64)
    x = x.astype(np.float64)
    mu, sd = w["scaler_mu"].astype(np.float64), w["scaler_sd"].astype(np.float64)
    known = ~np.isnan(x)
    z = np.clip(np.nan_to_num((x - mu) / sd), -6, 6)
    xs = np.concatenate([z, known.astype(np.float64)], axis=1)
    wih, whh = w["gru__weight_ih_l0"].astype(np.float64), w["gru__weight_hh_l0"].astype(np.float64)
    bih, bhh = w["gru__bias_ih_l0"].astype(np.float64), w["gru__bias_hh_l0"].astype(np.float64)
    hn = whh.shape[1]
    h = np.zeros((seq.shape[0], hn))
    for t in range(seq.shape[1]):
        gi = seq[:, t, :] @ wih.T + bih
        gh = h @ whh.T + bhh
        r = _sigmoid(gi[:, :hn] + gh[:, :hn])
        u = _sigmoid(gi[:, hn:2 * hn] + gh[:, hn:2 * hn])
        n = np.tanh(gi[:, 2 * hn:] + r * gh[:, 2 * hn:])
        h = (1 - u) * n + u * h
    xi = _gelu(xs @ w["xin__0__weight"].astype(np.float64).T + w["xin__0__bias"])
    t1 = _gelu(np.concatenate([h, xi], axis=1) @ w["trunk__0__weight"].astype(np.float64).T + w["trunk__0__bias"])
    emb = np.tanh(t1 @ w["trunk__3__weight"].astype(np.float64).T + w["trunk__3__bias"])
    return emb @ w["head__weight"].astype(np.float64).T + w["head__bias"]


def predict(weights: list[dict], seq: np.ndarray, x: np.ndarray) -> np.ndarray:
    """The seeds' predictions averaged (chances as probabilities), quantiles sorted: what run_chart_model scores."""
    preds = []
    for w in weights:
        out = forward(w, seq, x)
        out[:, PROB0:] = _sigmoid(out[:, PROB0:])
        preds.append(cm._sort_quantiles(out))
    return cm._sort_quantiles(np.mean(preds, axis=0))


def stop_score(pred: np.ndarray, side: np.ndarray) -> np.ndarray:
    """The trend book's score: the predicted chance of the standard trade's stop on its side."""
    lo = pred[:, PROB0 + cm.PROB_TARGETS.index("long_stop")]
    sh = pred[:, PROB0 + cm.PROB_TARGETS.index("short_stop")]
    return np.where(side > 0, lo, sh)


def range_score(pred: np.ndarray) -> np.ndarray:
    """The short_vol book's score: the widest predicted 5-day close, in sigmas."""
    iu = cm.QUANT_TARGETS.index("up5") * NQ + NQ - 1
    idn = cm.QUANT_TARGETS.index("dn5") * NQ
    return np.maximum(pred[:, iu], -pred[:, idn])
