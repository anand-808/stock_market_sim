"""Run the Phase 1 strategy lab: walk-forward every starter rule, the model-signal rules and the filtered rules.

    python tools/run_lab.py rules          # walk-forward the ten starter rules (estimated option prices)
    python tools/run_lab.py models         # model-signal rules from data/model/signal_*/oos_*.parquet
    python tools/run_lab.py filter         # trade filter (LightGBM and DL) on the starter rules
    python tools/run_lab.py gate           # recorded-price check and the pass gate for everything above
    python tools/run_lab.py exits          # exit model (LightGBM and DL) against the fixed exits
    python tools/run_lab.py estimator      # the same trades on estimated and recorded option prices

Walk-forward results are kept in data/lab/*.pkl so `gate` can run again when new recorded prices arrive.
"""
from __future__ import annotations

import pickle
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from optionselling.underlyings import ACTIVE as _UNDERLYING  # noqa: E402

LAB_DIR = _UNDERLYING.lab_dir   # data/lab for Nifty, data/lab/banknifty for Bank Nifty
MODEL_DIR = _UNDERLYING.model_dir
import numpy as np  # noqa: E402
import pandas as pd  # noqa: E402

from optionselling.models import save_predictions, walk_forward_models  # noqa: E402
from optionselling.rules import starter_rules  # noqa: E402
from optionselling.strategy_lab import (filter_dataset, filtered_rule, load_lab, model_rule,  # noqa: E402
                                        oos_summary_table, recorded_check, save_verdicts)
from optionselling.walkforward import pass_gate, walk_forward  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
LAB = LAB_DIR
MODEL = MODEL_DIR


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
    elif stage == "exits":
        import json

        from optionselling.exit_lab import exit_dataset, policy_report
        from optionselling.features import sequence_inputs
        rules = [r for r in starter_rules() if r.style == "intraday"]
        X_in = pd.read_parquet(MODEL / "inputs_full.parquet")
        parts, metas, trades = [], [], []
        for rule in rules:
            with open(LAB / f"{rule.name}.pkl", "rb") as fh:
                wf = pickle.load(fh)["wf"]
            Xr, mr = exit_dataset(lab, rule, wf.oos, X_in)
            parts.append(Xr)
            metas.append(mr)
            trades.append(pd.DataFrame({"rule": rule.name, "trade": np.arange(len(wf.oos)),
                                        "year": pd.DatetimeIndex(wf.oos["entry_ts"]).year,
                                        "net": wf.oos["net"].to_numpy(float)}))
            print(f"{rule.name:18s} trades {len(wf.oos):5d} checks {len(Xr):6d} hold better {mr['hold'].mean():.3f} "
                  f"{time.time() - t0:.0f}s", flush=True)
        X, meta = pd.concat(parts), pd.concat(metas)
        for rule in rules:
            X[f"rule_{rule.name}"] = (meta["rule"] == rule.name).to_numpy().astype("float32")
        S = sequence_inputs(lab.mkt.f, meta["row"].to_numpy())
        Y = pd.DataFrame({"hold": meta["hold"].to_numpy()}, index=X.index)
        out = MODEL / "exit"
        out.mkdir(parents=True, exist_ok=True)
        X.assign(**{f"meta_{c}": meta[c].to_numpy() for c in ("rule", "trade", "row", "net", "year", "gain", "hold")}
                 ).to_parquet(out / "exit_dataset.parquet")
        np.save(out / "exit_seq.npy", S)
        print(f"exit rows {len(X):,}, holding better {Y['hold'].mean():.3f}", flush=True)
        wfm = walk_forward_models(X, S, Y, ["hold"], kinds=("lgbm", "dl"), first_test=2021)
        save_predictions(wfm, out)
        print(wfm.table().groupby("kind").agg(auc=("auc", "mean"), top10=("top10_rate", "mean"),
                                              base=("base_rate", "mean")).round(4), flush=True)
        scored = pd.concat(trades)
        scored = scored[scored["year"] >= 2021]
        report = {}
        for kind in ("lgbm", "dl"):
            rep = policy_report(meta, wfm.preds[kind]["hold"].to_numpy(), scored)
            report[kind] = rep
            print(f"--- {kind}: fixed exits {rep['total']['fixed_net']:,} -> with the model {rep['total']['model_net']:,}"
                  f" (better in {rep['total']['years_better']}/{rep['total']['years']} years), thresholds "
                  f"{rep['chosen']}", flush=True)
            for name, r in rep["rules"].items():
                print(f"    {name:18s} trades {r['trades']:5d} fixed {r['fixed_net']:>10,} model {r['model_net']:>10,} "
                      f"closed early {r['closed_early']:5d} years better {r['years_better']}/{r['years']}", flush=True)
        (LAB / "exit_model.json").write_text(json.dumps(report, indent=1, default=str), encoding="utf-8")

    elif stage == "exits_gain":
        import json

        from optionselling.exit_lab import GAIN_THRESHOLDS, policy_report, walk_forward_gain
        d = pd.read_parquet(MODEL / "exit" / "exit_dataset.parquet")
        meta = d[[c for c in d.columns if c.startswith("meta_")]].rename(columns=lambda c: c[5:])
        X = d.drop(columns=[c for c in d.columns if c.startswith("meta_")])
        risk, trades = {}, []
        for name in sorted(meta["rule"].unique()):
            with open(LAB / f"{name}.pkl", "rb") as fh:
                oos = pickle.load(fh)["wf"].oos
            risk.update({(name, n): float(r) for n, r in enumerate(oos["risk"].to_numpy(float))})
            trades.append(pd.DataFrame({"rule": name, "trade": np.arange(len(oos)),
                                        "year": pd.DatetimeIndex(oos["entry_ts"]).year, "net": oos["net"].to_numpy(float)}))
        r = np.array([risk[(a, int(b))] for a, b in zip(meta["rule"], meta["trade"])])
        gain_r = meta["gain"].to_numpy(float) / np.where(r > 0, r, np.nan)
        pred = walk_forward_gain(X, gain_r, first_test=2021)
        ok = np.isfinite(pred) & np.isfinite(gain_r)
        corr = float(np.corrcoef(pred[ok], gain_r[ok])[0, 1])
        print(f"expected-gain model: rows {ok.sum():,}, correlation with the real gain {corr:.3f}", flush=True)
        scored = pd.concat(trades)
        rep = policy_report(meta, pred, scored[scored["year"] >= 2021], thresholds=GAIN_THRESHOLDS, first=0.0)
        print(f"--- gain: fixed exits {rep['total']['fixed_net']:,} -> with the model {rep['total']['model_net']:,} "
              f"(better in {rep['total']['years_better']}/{rep['total']['years']} years), thresholds {rep['chosen']}",
              flush=True)
        for name, x in rep["rules"].items():
            print(f"    {name:18s} trades {x['trades']:5d} fixed {x['fixed_net']:>10,} model {x['model_net']:>10,} "
                  f"closed early {x['closed_early']:5d} years better {x['years_better']}/{x['years']}", flush=True)
        path = LAB / "exit_model.json"
        saved = json.loads(path.read_text(encoding="utf-8")) if path.exists() else {}
        saved["lgbm_gain"] = dict(rep, correlation=round(corr, 4))
        path.write_text(json.dumps(saved, indent=1, default=str), encoding="utf-8")

    elif stage == "estimator":
        import json

        from optionselling.strategy_lab import REAL_FROM
        rows = []
        for rule in [r for r in starter_rules() if r.style == "intraday"]:
            with open(LAB / f"{rule.name}.pkl", "rb") as fh:
                wf = pickle.load(fh)["wf"]
            est = wf.oos[pd.DatetimeIndex(wf.oos["entry_ts"]) >= pd.Timestamp(REAL_FROM)]
            real = recorded_check(rule, lab, wf)
            if real is None or est.empty:
                continue
            rows.append(est.merge(real, on="entry_ts", suffixes=("_est", "_real")).assign(rule=rule.name))
        j = pd.concat(rows, ignore_index=True)
        j["diff"] = j["net_est"] - j["net_real"]
        by = {k: {str(n): {"trades": int(len(g)), "est_minus_real": round(float(g["diff"].mean()), 1)}
                  for n, g in j.groupby(k)} for k in ("rule", "reason_est")}
        ratio = j["prem_in_est"] / j["prem_in_real"]
        out = {"trades": int(len(j)), "from": str(REAL_FROM), "net_est": round(float(j["net_est"].sum())),
               "net_real": round(float(j["net_real"].sum())),
               "per_trade_est_minus_real": round(float(j["diff"].mean()), 1),
               "same_exit_reason": round(float((j["reason_est"] == j["reason_real"]).mean()), 4),
               "entry_premium_ratio": {"median": round(float(ratio.median()), 3),
                                       "q25": round(float(ratio.quantile(0.25)), 3),
                                       "q75": round(float(ratio.quantile(0.75)), 3)}, **by}
        print(json.dumps({k: out[k] for k in list(out)[:7]}, indent=1), flush=True)
        (LAB / "estimator_check.json").write_text(json.dumps(out, indent=1), encoding="utf-8")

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
