"""The chart-image model: a small image network that looks at the last 60 daily candles as a picture.

After Jiang, Kelly and Xiu, "(Re-)Imag(in)ing Price Trends": the picture holds the candles (open tick, high-low bar,
close tick), the 20-day average line and the volume bars, each window scaled to its own highest and lowest price, so
nothing in it says which stock or what price. It answers the same two questions as the stock forecaster (stock_forecaster):
the chance of an up breakout and of a down breakout in the next 5 sessions, so the two can be compared row by row.

Picture: 3 pixels a session, so 180 wide; 64 high, the lowest 12 rows for volume. Drawn in numpy when a batch needs it.
"""
from __future__ import annotations

import copy
from dataclasses import dataclass

import numpy as np
import pandas as pd

BARS = 60
HEIGHT, VOL_H = 64, 12
WIDTH = 3 * BARS
HEADS = ("y_up", "y_dn")


@dataclass
class Bars:
    """Every stock's bars end to end, so a window is a range of rows."""
    o: np.ndarray
    h: np.ndarray
    lo: np.ndarray
    c: np.ndarray
    v: np.ndarray
    ma: np.ndarray
    at: dict[tuple[str, np.datetime64], int]

    @classmethod
    def of(cls, stocks: dict[str, pd.DataFrame]) -> "Bars":
        cols, at, n = [], {}, 0
        for s, d in stocks.items():
            ma = d["close"].rolling(20, min_periods=1).mean()
            cols.append(np.column_stack([d["open"], d["high"], d["low"], d["close"], d["volume"], ma]))
            at.update({(s, t): n + i for i, t in enumerate(d.index.to_numpy().astype("datetime64[D]"))})
            n += len(d)
        a = np.concatenate(cols)
        return cls(*(a[:, i] for i in range(6)), at)

    def rows(self, p: pd.DataFrame) -> np.ndarray:
        days = p["day"].to_numpy().astype("datetime64[D]")
        return np.array([self.at[(s, t)] for s, t in zip(p["symbol"], days)])


def draw(b: Bars, rows: np.ndarray) -> np.ndarray:
    """Pictures of the 60 bars ending at each row: (n, HEIGHT, WIDTH) of 0/1, row 0 at the top."""
    n = len(rows)
    win = rows[:, None] + np.arange(-BARS + 1, 1)[None, :]
    o, h, lo, c, v, ma = (a[win] for a in (b.o, b.h, b.lo, b.c, b.v, b.ma))
    top, bot = np.maximum(h, ma).max(1, keepdims=True), np.minimum(lo, ma).min(1, keepdims=True)
    ph = HEIGHT - VOL_H - 1
    y = lambda x: np.clip(np.rint((top - x) / np.maximum(top - bot, 1e-12) * (ph - 1)), 0, ph - 1).astype(np.int32)  # noqa: E731
    img = np.zeros((n, HEIGHT, WIDTH), np.uint8)
    i, j = np.meshgrid(np.arange(n), np.arange(BARS), indexing="ij")
    img[i, y(o), 3 * j] = 1
    img[i, y(c), 3 * j + 2] = 1
    grid = np.arange(HEIGHT)[None, :, None]
    yh, yl = y(h)[:, None, :], y(lo)[:, None, :]
    img[:, :, 1::3] |= ((grid >= yh) & (grid <= yl)).astype(np.uint8)
    ym = y(ma)
    for k in range(3):
        img[i, ym, 3 * j + k] = 1
    vh = np.rint(v / np.maximum(v.max(1, keepdims=True), 1e-12) * VOL_H).astype(np.int32)[:, None, :]
    img[:, :, 1::3] |= (grid >= HEIGHT - vh).astype(np.uint8)
    return img


def net(width: int = 16, dropout: float = 0.4):
    from torch import nn

    def block(a, b, stride=(1, 1)):
        return [nn.Conv2d(a, b, (5, 3), stride=stride, padding=(2, 1), bias=False), nn.BatchNorm2d(b), nn.LeakyReLU(0.01),
                nn.MaxPool2d((2, 1))]

    return nn.Sequential(*block(1, width, (2, 3)), *block(width, 2 * width), *block(2 * width, 4 * width, (1, 2)),
                         *block(4 * width, 4 * width, (1, 2)), nn.AdaptiveAvgPool2d((2, 5)), nn.Flatten(), nn.Dropout(dropout),
                         nn.Linear(4 * width * 10, len(HEADS)))


def _batch(b: Bars, rows: np.ndarray, dev):
    import torch
    return torch.from_numpy(draw(b, rows)).to(dev).float().unsqueeze(1).to(memory_format=torch.channels_last)


def _fast(dev):
    """16-bit arithmetic: about twice as fast on a recent CPU and on a GPU, with the same result here."""
    import torch
    return torch.autocast(torch.device(dev).type, dtype=torch.bfloat16)


def predict(m, b: Bars, rows: np.ndarray, batch: int = 1024) -> np.ndarray:
    import torch
    dev = next(m.parameters()).device
    m.eval()
    out = []
    with torch.no_grad(), _fast(dev):
        for k in range(0, len(rows), batch):
            out.append(torch.sigmoid(m(_batch(b, rows[k:k + batch], dev)).float()).cpu().numpy())
    return np.concatenate(out) if out else np.zeros((0, len(HEADS)))


def fit(b: Bars, train: pd.DataFrame, valid: pd.DataFrame, seed: int = 0, epochs: int = 8, batch: int = 256, lr: float = 1e-3,
        width: int = 16, patience: int = 2, device: str | None = None, log=print):
    """Fit on `train`'s rows (day, symbol, y_up, y_dn), stop early on `valid`. Returns (network, best valid loss)."""
    import torch
    torch.manual_seed(seed)
    dev = device or ("cuda" if torch.cuda.is_available() else "cpu")
    m = net(width).to(dev, memory_format=torch.channels_last)
    opt = torch.optim.AdamW(m.parameters(), lr=lr, weight_decay=1e-2)
    sched = torch.optim.lr_scheduler.OneCycleLR(opt, max_lr=3 * lr, total_steps=epochs * (len(train) // batch + 1))
    bce = torch.nn.functional.binary_cross_entropy_with_logits
    rt, rv = b.rows(train), b.rows(valid)
    yt, yv = train[list(HEADS)].to_numpy(np.float32), valid[list(HEADS)].to_numpy(np.float64)
    rng = np.random.default_rng(seed)
    best, state, bad = np.inf, None, 0
    for ep in range(epochs):
        m.train()
        for ix in np.array_split(rng.permutation(len(rt)), len(rt) // batch + 1):
            with _fast(dev):
                z = m(_batch(b, rt[ix], dev))
            loss = bce(z.float(), torch.from_numpy(yt[ix]).to(dev))
            opt.zero_grad()
            loss.backward()
            opt.step()
            sched.step()
        q = np.clip(predict(m, b, rv), 1e-5, 1 - 1e-5)
        v = float(-(yv * np.log(q) + (1 - yv) * np.log(1 - q)).mean())
        log(f"  seed {seed} epoch {ep + 1}: valid loss {v:.5f}")
        if v < best - 1e-5:
            best, state, bad = v, copy.deepcopy(m.state_dict()), 0
        else:
            bad += 1
            if bad >= patience:
                break
    m.load_state_dict(state)
    return m, best
