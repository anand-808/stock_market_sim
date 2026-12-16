"""The chart encoder network (PyTorch): pretrain on many markets, fine-tune heads per index.

Kept apart from chart_model.py so the data, targets and boosting baselines run without torch.

    encoder: GRU over the last 60 bars (8 channels) + a small layer over the summary inputs
             -> two layers -> a 32-number chart vector
    heads:   one linear layer from the chart vector to every output (quantiles, then chance logits)

Pretraining fits encoder and heads on every market's develop rows, with masked losses (a market without real
opens never trains the gap head). Each loss is divided by its climatology loss on the training rows, so every
target counts about the same. Fine-tuning freezes the encoder and refits a copy of the heads on one index,
starting from the pretrained heads.
"""
from __future__ import annotations

import copy
import warnings
from dataclasses import dataclass

import numpy as np

from . import chart_model as cm

EMBED = 32


def _torch():
    import torch
    return torch


@dataclass
class NetConfig:
    hidden: int = 64
    embed: int = EMBED
    dropout: float = 0.1
    lr: float = 1e-3
    weight_decay: float = 1e-4
    batch: int = 512
    epochs: int = 40
    patience: int = 6
    head_lr: float = 3e-3
    head_epochs: int = 60


def _make_net(n_x: int, cfg: NetConfig):
    torch = _torch()
    nn = torch.nn

    class ChartNet(nn.Module):
        def __init__(self):
            super().__init__()
            self.gru = nn.GRU(len(cm.SEQ_CHANNELS), cfg.hidden, batch_first=True)
            self.xin = nn.Sequential(nn.Linear(2 * n_x, cfg.hidden), nn.GELU())
            self.trunk = nn.Sequential(nn.Linear(2 * cfg.hidden, 2 * cfg.hidden), nn.GELU(), nn.Dropout(cfg.dropout),
                                       nn.Linear(2 * cfg.hidden, cfg.embed), nn.Tanh())
            self.head = nn.Linear(cfg.embed, cm.N_OUT)

        def encode(self, seq, x):
            _, h = self.gru(seq)
            return self.trunk(torch.cat([h[-1], self.xin(x)], dim=1))

        def forward(self, seq, x):
            return self.head(self.encode(seq, x))

    return ChartNet()


class Scaler:
    """Summary inputs: NaN -> 0 with a 0/1 'known' column beside each; values standardised on the train rows."""

    def __init__(self, x: np.ndarray):
        with warnings.catch_warnings():          # an input never known in training (no volatility index) is fine
            warnings.simplefilter("ignore", RuntimeWarning)
            self.mu = np.nanmean(x, axis=0)
            self.sd = np.nanstd(x, axis=0)
        self.mu = np.nan_to_num(self.mu)
        self.sd = np.where(np.isfinite(self.sd) & (self.sd > 1e-6), self.sd, 1.0)

    def __call__(self, x: np.ndarray) -> np.ndarray:
        known = ~np.isnan(x)
        z = np.clip(np.nan_to_num((x - self.mu) / self.sd), -6, 6)
        return np.concatenate([z, known.astype(np.float32)], axis=1).astype(np.float32)


def _loss_fn(scale: np.ndarray):
    torch = _torch()
    taus = torch.tensor(cm.QUANTILES, dtype=torch.float32)
    nq, nqt = len(cm.QUANTILES), len(cm.QUANT_TARGETS)
    w = torch.tensor(1.0 / scale, dtype=torch.float32)

    def loss(out, y):
        mask = ~torch.isnan(y)
        y0 = torch.nan_to_num(y)
        q = out[:, :nqt * nq].view(-1, nqt, nq)
        d = y0[:, :nqt, None] - q
        pin = torch.maximum(taus * d, (taus - 1) * d).mean(dim=2)             # (b, nqt)
        logit = out[:, nqt * nq:]
        bce = torch.nn.functional.binary_cross_entropy_with_logits(logit, y0[:, nqt:], reduction="none")
        per = torch.cat([pin, bce], dim=1) * w
        m = mask.float()
        return (per * m).sum() / m.sum().clamp(min=1.0)

    return loss


def target_scale(y: np.ndarray) -> np.ndarray:
    """Each target's climatology loss on these rows (the divisor that evens out the targets)."""
    clim = cm.climatology(y)
    pred = np.tile(clim, (len(y), 1))
    losses = cm.target_losses(y, pred)
    return np.array([max(losses.get(t, 1.0), 1e-3) for t in cm.QUANT_TARGETS + cm.PROB_TARGETS])


def _tensors(ds: cm.Dataset, scaler: Scaler):
    torch = _torch()
    return (torch.from_numpy(ds.seq), torch.from_numpy(scaler(ds.x)), torch.from_numpy(ds.y))


def _batches(n: int, size: int, rng: np.random.Generator, shuffle: bool = True):
    idx = rng.permutation(n) if shuffle else np.arange(n)
    for i in range(0, n, size):
        yield idx[i:i + size]


def _eval_loss(net, loss, data, size=4096) -> float:
    torch = _torch()
    net.eval()
    tot, cnt = 0.0, 0
    with torch.no_grad():
        for b in _batches(len(data[0]), size, np.random.default_rng(0), shuffle=False):
            mask = ~torch.isnan(data[2][b])
            tot += float(loss(net(data[0][b], data[1][b]), data[2][b])) * float(mask.sum())
            cnt += float(mask.sum())
    return tot / max(cnt, 1.0)


def _fit(net, params, loss, train, valid, cfg: NetConfig, epochs: int, lr: float, seed: int, log=None):
    torch = _torch()
    opt = torch.optim.AdamW(params, lr=lr, weight_decay=cfg.weight_decay)
    rng = np.random.default_rng(seed)
    best, best_state, bad = float("inf"), copy.deepcopy(net.state_dict()), 0
    for ep in range(epochs):
        net.train()
        for b in _batches(len(train[0]), cfg.batch, rng):
            opt.zero_grad()
            ls = loss(net(train[0][b], train[1][b]), train[2][b])
            ls.backward()
            torch.nn.utils.clip_grad_norm_(params, 1.0)
            opt.step()
        v = _eval_loss(net, loss, valid)
        if log:
            log(f"  epoch {ep + 1}: valid {v:.4f}")
        if v < best - 1e-4:
            best, best_state, bad = v, copy.deepcopy(net.state_dict()), 0
        else:
            bad += 1
            if bad >= cfg.patience:
                break
    net.load_state_dict(best_state)
    return best


@dataclass
class Trained:
    net: object
    scaler: Scaler
    scale: np.ndarray
    valid_loss: float

    def predict(self, ds: cm.Dataset) -> np.ndarray:
        torch = _torch()
        self.net.eval()
        outs = []
        with torch.no_grad():
            seq, x = torch.from_numpy(ds.seq), torch.from_numpy(self.scaler(ds.x))
            for i in range(0, len(ds), 4096):
                outs.append(self.net(seq[i:i + 4096], x[i:i + 4096]).numpy())
        out = np.concatenate(outs).astype(np.float64) if outs else np.zeros((0, cm.N_OUT))
        nqo = len(cm.QUANT_TARGETS) * len(cm.QUANTILES)
        out[:, nqo:] = 1 / (1 + np.exp(-out[:, nqo:]))
        return cm._sort_quantiles(out)

    def embed(self, ds: cm.Dataset) -> np.ndarray:
        torch = _torch()
        self.net.eval()
        with torch.no_grad():
            return self.net.encode(torch.from_numpy(ds.seq), torch.from_numpy(self.scaler(ds.x))).numpy()


def pretrain(train: cm.Dataset, valid: cm.Dataset, seed: int = 0, cfg: NetConfig | None = None, log=None) -> Trained:
    """Encoder and heads on every market's rows (train), early-stopped on `valid`."""
    torch = _torch()
    cfg = cfg or NetConfig()
    torch.manual_seed(seed)
    scaler = Scaler(train.x)
    scale = target_scale(train.y)
    net = _make_net(train.x.shape[1], cfg)
    loss = _loss_fn(scale)
    v = _fit(net, list(net.parameters()), loss, _tensors(train, scaler), _tensors(valid, scaler), cfg, cfg.epochs,
             cfg.lr, seed, log)
    return Trained(net, scaler, scale, v)


def finetune_heads(base: Trained, train: cm.Dataset, valid: cm.Dataset, seed: int = 0,
                   cfg: NetConfig | None = None, log=None, fresh_head: bool = False) -> Trained:
    """Freeze the encoder; refit a copy of the heads on one index's rows. The scaler stays the pretrained one so
    the chart vector means the same thing for every head. fresh_head starts the heads from random weights instead
    of the pretrained ones (the shuffled-label check uses it)."""
    torch = _torch()
    cfg = cfg or NetConfig()
    torch.manual_seed(seed)
    net = copy.deepcopy(base.net)
    if fresh_head:
        net.head.reset_parameters()
    for p in net.parameters():
        p.requires_grad_(False)
    for p in net.head.parameters():
        p.requires_grad_(True)
    scale = target_scale(train.y)
    loss = _loss_fn(scale)
    v = _fit(net, list(net.head.parameters()), loss, _tensors(train, base.scaler), _tensors(valid, base.scaler),
             cfg, cfg.head_epochs, cfg.head_lr, seed, log)
    return Trained(net, base.scaler, scale, v)


def export_numpy(t: Trained, path) -> None:
    """Weights as a plain .npz (GRU, layers, heads, scaler), for a later Rust or ONNX port."""
    sd = {k: v.detach().numpy() for k, v in t.net.state_dict().items()}
    np.savez_compressed(path, **{k.replace(".", "__"): v for k, v in sd.items()}, scaler_mu=t.scaler.mu,
                        scaler_sd=t.scaler.sd, target_scale=t.scale)
