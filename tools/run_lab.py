"""Run the Phase 1 strategy lab: walk-forward every starter rule, the model-signal rules and the filtered rules.

    python tools/run_lab.py rules          # walk-forward the ten starter rules (estimated option prices)
    python tools/run_lab.py models         # model-signal rules from data/model/signal_*/oos_*.parquet
    python tools/run_lab.py filter         # trade filter (LightGBM and DL) on the starter rules
    python tools/run_lab.py gate           # recorded-price check and the pass gate for everything above

Walk-forward results are kept in data/lab/*.pkl so `gate` can run again when new recorded prices arrive.
"""
from __future__ import annotations

import pickle
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import numpy as np  # noqa: E402
import pandas as pd  # noqa: E402

from optionselling.models import save_predictions, walk_forward_models  # noqa: E402
from optionselling.rules import starter_rules  # noqa: E402
from optionselling.strategy_lab import (filter_dataset, filtered_rule, load_lab, model_rule,  # noqa: E402
                                        oos_summary_table, recorded_check, save_verdicts)
from optionselling.walkforward import pass_gate, walk_forward  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
LAB = ROOT / "data" / "lab"
MODEL = ROOT / "data" / "model"


def keep(name: str, wf) -> None:
    LAB.mkdir(parents=True, exist_ok=True)
    rule = wf.rule
    wf.rule = None                        # rules hold closures; keep the name instead
    with open(LAB / f"{name}.pkl", "wb") as fh:
        pickle.dump({"name": name, "style": rule.style, "description": rule.description, "wf": wf}, fh)
    wf.rule = rule


def run_walk(rules, lab, t0):
    for rule in rules:
        wf = walk_forward(rule, lab.mkt, lab.setup)
        keep(rule.name, wf)
        s = wf.report()["oos"]
        print(f"{rule.name:24s} trades {s.get('trades')} net {s.get('net')} pf {s.get('profit_factor')} "
              f"avg_r {s.get('avg_r')} years+ {s.get('positive_years')}/{s.get('years')} "
              f"{time.time() - t0:.0f}s", flush=True)


def main(stage: str) -> None:
    t0 = time.time()
    lab = load_lab()
    print(f"lab loaded {time.time() - t0:.0f}s, {len(lab.mkt.ts):,} minutes, recorded prices: "
          f"{lab.real_setup is not None}", flush=True)
    if stage == "rules":
        run_walk(starter_rules(), lab, t0)
    elif stage == "models":
        rules = []
        for kind in ("lgbm", "dl"):
            path = MODEL / f"signal_{kind}" / f"oos_{kind}.parquet"
            if path.exists():
                probs = pd.read_parquet(path)
                rules.append(model_rule(f"model_{kind}", lab.mkt.f.index, probs, 0.1))
        run_walk(rules, lab, t0)
    elif stage == "filter":
        rules = [r for r in starter_rules() if r.style == "intraday"]
        X = pd.read_parquet(MODEL / "inputs_full.parquet") if (MODEL / "inputs_full.parquet").exists() else None
        if X is None:
            from optionselling.features import model_inputs
            X = model_inputs(lab.mkt.f)
            X.to_parquet(MODEL / "inputs_full.parquet")
        Xf, Yf, meta = filter_dataset(lab, rules, X)
        from optionselling.features import sequence_inputs
        S = sequence_inputs(lab.mkt.f, meta[:, 0].astype(int))
        print(f"filter rows {len(Xf):,}, win rate {np.nanmean(Yf['win']):.3f}", flush=True)
        wfm = walk_forward_models(Xf, S, Yf, ["win"], kinds=("lgbm", "dl"), first_test=2018)
        save_predictions(wfm, MODEL / "filter")
        print(wfm.table().groupby("kind").agg(auc=("auc", "mean"), top10=("top10_rate", "mean"),
                                              base=("base_rate", "mean")).round(4), flush=True)
        for kind in ("lgbm", "dl"):
            probs = wfm.preds[kind]["win"]
            frs = [filtered_rule(r, k, meta, probs, len(lab.mkt.ts)) for k, r in enumerate(rules)]
            frs = [fr.with_(name=f"{fr.name}_{kind}") for fr in frs]
            run_walk(frs, lab, t0)
    elif stage == "gate":
        rules = {r.name: r for r in starter_rules()}
        verdicts = []
        for path in sorted(LAB.glob("*.pkl")):
            with open(path, "rb") as fh:
                saved = pickle.load(fh)
            wf = saved["wf"]
            base = rules.get(saved["name"])
            real = recorded_check(base, lab, wf) if base is not None else None
            if base is None and lab.real_setup is not None:
                # model and filtered rules: re-run their own signals on recorded prices
                real = recorded_model_check(saved["name"], lab, wf)
            wf.rule = type("R", (), {"name": saved["name"]})()
            verdict = pass_gate(wf, real)
            verdicts.append(verdict)
        table = oos_summary_table(verdicts)
        print(table.to_string(index=False), flush=True)
        save_verdicts(verdicts, LAB / "verdicts.json")
        table.to_csv(LAB / "verdicts.csv", index=False)


def recorded_model_check(name: str, lab, wf):
    """Re-price a model or filtered rule's out-of-sample trades since April 2025 on recorded candles."""
    from datetime import date
    from optionselling.backtest import simulate
    from optionselling.rules import Rule
    from optionselling.strategy_lab import REAL_FROM
    from optionselling.walkforward import Variant
    oos = wf.oos
    if oos.empty:
        return None
    parts = []
    for year, key in wf.chosen.items():
        if year < REAL_FROM.year:
            continue
        trade, _, stop, _, target = key.split(" ")
        variant = Variant(float(stop.replace("ATR", "")), None if target == "none" else float(target[:-1]), trade)
        sig = oos[(pd.to_datetime(oos["entry_ts"]).dt.year == year)]
        long_ = np.zeros(len(lab.mkt.ts), bool)
        short_ = np.zeros(len(lab.mkt.ts), bool)
        long_[sig.loc[sig["side"] > 0, "signal_i"].astype(int)] = True
        short_[sig.loc[sig["side"] < 0, "signal_i"].astype(int)] = True
        rule = Rule(name=name, style="intraday", long_when=lambda f: f, short_when=lambda f: f)
        start = max(date(year, 1, 1), REAL_FROM)
        parts.append(simulate(variant.apply(rule), lab.mkt, lab.real_setup, start=start, end=date(year, 12, 31),
                              signals=(long_, short_)))
    return pd.concat(parts, ignore_index=True) if parts else None


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else "rules")
