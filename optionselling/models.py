"""ML and DL models trained year by year (walk-forward), for the signal model and the trade filter.

Every model is trained the same way: for each test year Y it learns from the years before Y-1, stops
training when it stops improving on year Y-1, and predicts year Y, a year it has never seen. Stringing the test
years together gives an out-of-sample prediction for every row from `first_test` on, which the backtester
turns into trades and the scoreboard compares.

* ML: LightGBM gradient-boosted trees on the scale-free inputs (`features.model_inputs`).
* DL: a small PyTorch network: a GRU over the last 60 one-minute bars and a dense layer over the same inputs,
  joined before the output. Trained on the GPU when there is one.

Both predict several yes/no targets at once (for the signal model: "a long reaches its target first" and
"a short reaches its target first"). AUC and the win rate of the top tenth of predictions are reported per
year, against the base rate.
"""
from __future__ import annotations

import json
import math
from dataclasses import dataclass, field
from pathlib import Path

import numpy as np
import pandas as pd

LGBM_PARAMS = {
    "objective": "binary", "learning_rate": 0.03, "num_leaves": 31, "min_data_in_leaf": 300,
    "feature_fraction": 0.7, "bagging_fraction": 0.8, "bagging_freq": 1, "lambda_l2": 5.0,
    "verbose": -1, "seed": 7, "num_threads": 0,
}


@dataclass
class Fold:
    year: int
    train: np.ndarray
    valid: np.ndarray
    test: np.ndarray


def year_folds(index: pd.DatetimeIndex, first_test: int = 2018, min_train_years: int = 2) -> list[Fold]:
    years = np.asarray(index.year)
    folds = []
    for y in sorted(set(years)):
        if y < first_test:
            continue
        train = years < y - 1
        valid = years == y - 1
        test = years == y
        if len(set(years[train])) < min_train_years or not valid.any() or not test.any():
            continue
        folds.append(Fold(int(y), train, valid, test))
    return folds


def auc(y: np.ndarray, p: np.ndarray) -> float:
    m = np.isfinite(y) & np.isfinite(p)
    y, p = y[m], p[m]
    pos = y == 1
    n_pos, n_neg = int(pos.sum()), int((~pos).sum())
    if n_pos == 0 or n_neg == 0:
        return float("nan")
    ranks = pd.Series(p).rank().to_numpy()
    return float((ranks[pos].sum() - n_pos * (n_pos + 1) / 2) / (n_pos * n_neg))


def top_share_rate(y: np.ndarray, p: np.ndarray, share: float = 0.1) -> float:
    m = np.isfinite(y) & np.isfinite(p)
    if m.sum() == 0:
        return float("nan")
    cut = np.quantile(p[m], 1 - share)
    sel = m & (p >= cut)
    return float(y[sel].mean())


# ---- LightGBM -----------------------------------------------------------------------------------

def train_lgbm(X: pd.DataFrame, y: np.ndarray, Xv: pd.DataFrame, yv: np.ndarray, params: dict | None = None,
               rounds: int = 3000):
    import lightgbm as lgb
    p = dict(LGBM_PARAMS, **(params or {}))
    m, mv = np.isfinite(y), np.isfinite(yv)
    dtrain = lgb.Dataset(X[m], label=y[m], free_raw_data=True)
    dvalid = lgb.Dataset(Xv[mv], label=yv[mv], reference=dtrain)
    return lgb.train(p, dtrain, num_boost_round=rounds, valid_sets=[dvalid],
                     callbacks=[lgb.early_stopping(100, verbose=False)])


# ---- the DL network -------------------------------------------------------------------------------

@dataclass
class Scaler:
    mean: np.ndarray
    std: np.ndarray

    @classmethod
    def fit(cls, X: np.ndarray) -> "Scaler":
        mean = np.nanmean(X, axis=0)
        std = np.nanstd(X, axis=0)
        return cls(np.nan_to_num(mean), np.where(np.isfinite(std) & (std > 1e-9), std, 1.0))

    def __call__(self, X: np.ndarray) -> np.ndarray:
        Z = (X - self.mean) / self.std
        return np.clip(np.nan_to_num(Z, nan=0.0), -8, 8).astype(np.float32)


def _net(n_tab: int, n_seq_feat: int, n_out: int, hidden: int = 64):
    import torch
    from torch import nn

    class Net(nn.Module):
        def __init__(self):
            super().__init__()
            self.gru = nn.GRU(n_seq_feat, 32, batch_first=True)
            self.tab = nn.Sequential(nn.Linear(n_tab, hidden), nn.ReLU(), nn.Dropout(0.2))
            self.head = nn.Sequential(nn.Linear(hidden + 32, hidden), nn.ReLU(), nn.Dropout(0.2),
                                      nn.Linear(hidden, n_out))

        def forward(self, seq, tab):
            _, h = self.gru(torch.clamp(seq, -8, 8))
            return self.head(torch.cat([h[-1], self.tab(tab)], dim=1))
    return Net()


def train_dl(S: np.ndarray, X: np.ndarray, Y: np.ndarray, Sv: np.ndarray, Xv: np.ndarray, Yv: np.ndarray,
             epochs: int = 30, batch: int = 1024, lr: float = 1e-3, patience: int = 4, seed: int = 7):
    """Train the network on (sequence, inputs) -> several yes/no targets (NaN targets are skipped)."""
    import torch
    torch.manual_seed(seed)
    np.random.seed(seed)
    dev = "cuda" if torch.cuda.is_available() else "cpu"
    scaler = Scaler.fit(X)
    net = _net(X.shape[1], S.shape[2], Y.shape[1]).to(dev)
    opt = torch.optim.AdamW(net.parameters(), lr=lr, weight_decay=1e-4)
    lossf = torch.nn.BCEWithLogitsLoss(reduction="none")

    def tensors(S_, X_, Y_):
        return (torch.from_numpy(np.ascontiguousarray(S_, dtype=np.float32)),
                torch.from_numpy(scaler(X_)), torch.from_numpy(np.nan_to_num(Y_, nan=-1).astype(np.float32)))

    St, Xt, Yt = tensors(S, X, Y)
    Svt, Xvt, Yvt = tensors(Sv, Xv, Yv)

    def batch_loss(s, x, y, train: bool):
        s, x, y = s.to(dev), x.to(dev), y.to(dev)
        out = net(s, x)
        mask = (y >= 0).float()
        loss = (lossf(out, y.clamp(min=0)) * mask).sum() / mask.sum().clamp(min=1)
        return loss

    best, best_state, bad = math.inf, None, 0
    n = len(St)
    for ep in range(epochs):
        net.train()
        perm = torch.randperm(n)
        for k in range(0, n, batch):
            idx = perm[k:k + batch]
            opt.zero_grad()
            loss = batch_loss(St[idx], Xt[idx], Yt[idx], True)
            loss.backward()
            torch.nn.utils.clip_grad_norm_(net.parameters(), 1.0)
            opt.step()
        net.eval()
        with torch.no_grad():
            tot, cnt = 0.0, 0
            for k in range(0, len(Svt), 4096):
                sl = slice(k, k + 4096)
                lv = batch_loss(Svt[sl], Xvt[sl], Yvt[sl], False)
                c = int((Yvt[sl] >= 0).sum())
                tot += float(lv) * c
                cnt += c
        vloss = tot / max(cnt, 1)
        if vloss < best - 1e-5:
            best, bad = vloss, 0
            best_state = {k: v.detach().cpu().clone() for k, v in net.state_dict().items()}
        else:
            bad += 1
            if bad >= patience:
                break
    net.load_state_dict(best_state)
    net.eval()
    return DLModel(net.cpu(), scaler)


@dataclass
class DLModel:
    net: object
    scaler: Scaler

    def predict(self, S: np.ndarray, X: np.ndarray, batch: int = 8192) -> np.ndarray:
        import torch
        outs = []
        with torch.no_grad():
            for k in range(0, len(S), batch):
                s = torch.from_numpy(np.ascontiguousarray(S[k:k + batch], dtype=np.float32))
                x = torch.from_numpy(self.scaler(X[k:k + batch]))
                outs.append(torch.sigmoid(self.net(s, x)).numpy())
        return np.concatenate(outs) if outs else np.empty((0, 0))


# ---- walk-forward over years ----------------------------------------------------------------

@dataclass
class WalkForwardModels:
    targets: list[str]
    preds: dict[str, pd.DataFrame] = field(default_factory=dict)       # kind -> out-of-sample probabilities
    metrics: list[dict] = field(default_factory=list)
    last_models: dict = field(default_factory=dict)                   # kind -> model of the last fold

    def table(self) -> pd.DataFrame:
        return pd.DataFrame(self.metrics)


def walk_forward_models(X: pd.DataFrame, S: np.ndarray | None, Y: pd.DataFrame, targets: list[str],
                        kinds: tuple[str, ...] = ("lgbm", "dl"), first_test: int = 2018,
                        log=print) -> WalkForwardModels:
    out = WalkForwardModels(targets)
    folds = year_folds(X.index, first_test)
    for kind in kinds:
        out.preds[kind] = pd.DataFrame(np.nan, index=X.index, columns=targets)
    Xn = X.to_numpy(dtype=np.float32)
    Yn = Y[targets].to_numpy(dtype=float)
    for fold in folds:
        for kind in kinds:
            if kind == "lgbm":
                boosters = [train_lgbm(X[fold.train], Yn[fold.train, j], X[fold.valid], Yn[fold.valid, j])
                            for j in range(len(targets))]
                probs = np.column_stack([b.predict(X[fold.test]) for b in boosters])
                if fold is folds[-1]:
                    out.last_models["lgbm"] = boosters
            else:
                if S is None:
                    continue
                model = train_dl(S[fold.train], Xn[fold.train], Yn[fold.train], S[fold.valid], Xn[fold.valid],
                                 Yn[fold.valid])
                probs = model.predict(S[fold.test], Xn[fold.test])
                if fold is folds[-1]:
                    out.last_models["dl"] = model
            # by position: the filter's rows repeat a timestamp when two rules fire in the same minute
            cols = [out.preds[kind].columns.get_loc(t) for t in targets]
            out.preds[kind].iloc[np.flatnonzero(fold.test), cols] = probs
            for j, tgt in enumerate(targets):
                y, p = Yn[fold.test, j], probs[:, j]
                out.metrics.append({"kind": kind, "target": tgt, "year": fold.year, "rows": int(np.isfinite(y).sum()),
                                    "base_rate": round(float(np.nanmean(y)), 4), "auc": round(auc(y, p), 4),
                                    "top10_rate": round(top_share_rate(y, p), 4)})
            log(f"{kind} {fold.year}: " + ", ".join(
                f"{m['target']} auc {m['auc']} top10 {m['top10_rate']} (base {m['base_rate']})"
                for m in out.metrics[-len(targets):]))
    return out


def save_predictions(wf: WalkForwardModels, folder: Path) -> None:
    folder.mkdir(parents=True, exist_ok=True)
    for kind, df in wf.preds.items():
        df.to_parquet(folder / f"oos_{kind}.parquet")
    (folder / "metrics.json").write_text(json.dumps(wf.metrics, indent=1), encoding="utf-8")
