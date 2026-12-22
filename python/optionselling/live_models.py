"""The algo's trained trade models as the desk server runs them: numpy only (no LightGBM or PyTorch there).

* `TreeModel`: a LightGBM regression model (numerical splits) as flat arrays, evaluated in numpy;
* `MLPModel`: the trade labs' network (Linear 128 - ReLU - Linear 64 - ReLU - Linear 1, dropout off) with its
  input scaler, one or more seeds averaged.

`export_tree` and `export_mlp` (laptop only: they read a LightGBM booster or PyTorch networks) write the files in
optionselling/trained/algo_models/ that `load` reads. tools/export_live_models.py fits and writes all three models.
"""
from __future__ import annotations

import json
from pathlib import Path

import numpy as np

from .underlyings import ACTIVE as _U
from .underlyings import require_traded

FOLDER = _U.trained_dir / "algo_models"


class TreeModel:
    """Sum of the trees' leaves (LightGBM's raw score; for its regression objectives that is the prediction)."""

    def __init__(self, features: list[str], arrays: dict[str, np.ndarray], meta: dict | None = None):
        self.features = list(features)
        self.meta = meta or {}
        self.feat, self.thr = arrays["feat"].astype(np.int64), arrays["thr"].astype(np.float64)
        self.left, self.right = arrays["left"].astype(np.int64), arrays["right"].astype(np.int64)
        self.dleft, self.miss = arrays["dleft"].astype(bool), arrays["miss"].astype(np.int8)
        self.leaf = arrays["leaf"].astype(np.float64)
        self.roots = arrays["roots"].astype(np.int64)

    def predict(self, X: np.ndarray) -> np.ndarray:
        """X: rows x len(features). A node index >= 0 is a split, -1 - k is leaf k."""
        X = np.asarray(X, np.float64)
        n = len(X)
        rows = np.arange(n)
        total = np.zeros(n)
        for root in self.roots:
            node = np.full(n, root, np.int64)
            live = node >= 0
            while live.any():
                k = node[live]
                x = X[rows[live], self.feat[k]]
                nan = np.isnan(x)
                miss = self.miss[k]
                go_left = np.where(nan, 0.0, x) <= self.thr[k]            # missing type None: NaN counts as 0
                use_default = ((miss == 2) & nan) | ((miss == 1) & (nan | (x == 0.0)))
                go_left = np.where(use_default, self.dleft[k], go_left)
                node[live] = np.where(go_left, self.left[k], self.right[k])
                live = node >= 0
            total += self.leaf[-1 - node]
        return total


class MLPModel:
    def __init__(self, features: list[str], nets: list[dict], meta: dict | None = None):
        self.features, self.nets, self.meta = list(features), nets, meta or {}

    def predict(self, X: np.ndarray) -> np.ndarray:
        X = np.asarray(X, np.float64)
        out = np.zeros(len(X))
        for n in self.nets:
            z = np.clip(np.nan_to_num((X - n["mean"]) / n["std"], nan=0.0), -8, 8)
            h = np.maximum(z @ n["w0"].T + n["b0"], 0.0)
            h = np.maximum(h @ n["w1"].T + n["b1"], 0.0)
            out += (h @ n["w2"].T + n["b2"])[:, 0]
        return out / len(self.nets)


def load(name: str, folder: Path = FOLDER):
    """The model saved as `name` (TreeModel or MLPModel), or None when it has not been exported."""
    meta_path, arr_path = folder / f"{name}.json", folder / f"{name}.npz"
    if not meta_path.exists() or not arr_path.exists():
        return None
    meta = json.loads(meta_path.read_text(encoding="utf-8"))
    with np.load(arr_path) as z:
        arrays = {k: z[k] for k in z.files}
    if meta["kind"] == "tree":
        return TreeModel(meta["features"], arrays, meta)
    nets = [{k.split("_", 1)[1]: arrays[k] for k in arrays if k.startswith(f"{j}_")} for j in range(meta["seeds"])]
    return MLPModel(meta["features"], nets, meta)


# ---- export (laptop) -----------------------------------------------------------------------------------

def export_tree(booster, features: list[str], name: str, meta: dict, folder: Path = FOLDER) -> TreeModel:
    dump = booster.dump_model()
    feat, thr, left, right, dleft, miss, leaf, roots = [], [], [], [], [], [], [], []
    miss_code = {"None": 0, "Zero": 1, "NaN": 2}

    def walk(nd) -> int:
        if "leaf_value" in nd:
            leaf.append(float(nd["leaf_value"]))
            return -len(leaf)                   # -1 - k for leaf k
        if nd.get("decision_type", "<=") != "<=":
            raise ValueError("only numerical splits are supported")
        k = len(feat)
        feat.append(int(nd["split_feature"]))
        thr.append(float(nd["threshold"]))
        dleft.append(bool(nd["default_left"]))
        miss.append(miss_code[nd.get("missing_type", "None")])
        left.append(0)
        right.append(0)
        left[k] = walk(nd["left_child"])
        right[k] = walk(nd["right_child"])
        return k

    for t in dump["tree_info"]:
        roots.append(walk(t["tree_structure"]))
    arrays = {"feat": np.array(feat, np.int32), "thr": np.array(thr, np.float64), "left": np.array(left, np.int32),
              "right": np.array(right, np.int32), "dleft": np.array(dleft, bool), "miss": np.array(miss, np.int8),
              "leaf": np.array(leaf, np.float64), "roots": np.array(roots, np.int32)}
    if folder == FOLDER:          # the desk's own folder
        require_traded()
    folder.mkdir(parents=True, exist_ok=True)
    np.savez_compressed(folder / f"{name}.npz", **arrays)
    meta = dict(meta, kind="tree", features=list(features), trees=len(roots))
    (folder / f"{name}.json").write_text(json.dumps(meta, indent=1), encoding="utf-8")
    return TreeModel(features, arrays, meta)


def export_mlp(predictors: list, features: list[str], name: str, meta: dict, folder: Path = FOLDER) -> MLPModel:
    """predictors: trade_lab._mlp's predict functions (each carries .net and .scaler)."""
    arrays, nets = {}, []
    for j, p in enumerate(predictors):
        lin = [m for m in p.net if m.__class__.__name__ == "Linear"]
        n = {"mean": np.asarray(p.scaler.mean, np.float64), "std": np.asarray(p.scaler.std, np.float64)}
        for i, m in enumerate(lin):
            n[f"w{i}"] = m.weight.detach().cpu().numpy().astype(np.float64)
            n[f"b{i}"] = m.bias.detach().cpu().numpy().astype(np.float64)
        nets.append(n)
        arrays.update({f"{j}_{k}": v for k, v in n.items()})
    if folder == FOLDER:          # the desk's own folder
        require_traded()
    folder.mkdir(parents=True, exist_ok=True)
    np.savez_compressed(folder / f"{name}.npz", **arrays)
    meta = dict(meta, kind="mlp", features=list(features), seeds=len(predictors))
    (folder / f"{name}.json").write_text(json.dumps(meta, indent=1), encoding="utf-8")
    return MLPModel(features, nets, meta)
