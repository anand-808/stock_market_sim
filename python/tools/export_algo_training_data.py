"""Copy the algo models' training data to Downloads\\optionselling_training_data, one folder per model.

    python tools/export_algo_training_data.py              # after tools/run_lab.py stages or a retrain
    python tools/export_algo_training_data.py --out D:\\x   # somewhere else

Folders (each with its own README.md, copies on purpose so each stands alone):
  minute/       Nifty 1-minute and India VIX 5-minute bars (the source of every algo dataset)
  options_1m/   recorded 1-minute option candles (INDstocks expired contracts), monthly Parquet
  algo_signal/  signal model: 67 inputs per decision bar, triple-barrier labels, 60-bar sequences, predictions
  algo_filter/  trade filter: every starter-rule signal with its inputs, rule, side and label; sequences
  algo_exit/    exit model: checks inside open trades, their state, inputs and label (when built)
  algo_lab/     walk-forward results of every rule and model, the pass-gate verdicts, the paper playbook
"""
from __future__ import annotations

import argparse
import shutil
import sys
from datetime import datetime
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
DATA = ROOT / "data"
MODEL = DATA / "model"
OUT = Path.home() / "Downloads" / "optionselling_training_data"

NOTES = {
    "minute": "Nifty 50 1-minute bars (nifty_1m.parquet, from 9 Jan 2015) and India VIX 5-minute bars (vix_5m.parquet)\n"
              "from Kite historical candles. Columns ts (IST, naive), open, high, low, close, volume (0 for an index).",
    "options_1m": "Recorded 1-minute candles of Nifty option contracts after they expired (INDstocks), one Parquet file\n"
                  "a month: expiry, strike, kind (CE/PE), ts, open, high, low, close, volume. Some candles are flat\n"
                  "with volume 0 (filled forward by the source). Used by the backtests and the pass gate.",
    "algo_signal": "Signal model (Phase 1.6). inputs.parquet: the 67 scale-free inputs (optionselling/features.py) at\n"
                   "each decision bar; labels.parquet: long_win / short_win (Nifty reached 2 ATRs in that direction\n"
                   "before 1 ATR against), move, bars to the barrier; seq.npy: the last 60 one-minute bars as\n"
                   "(return, high-close, close-low) in 5-minute ATRs, shape (rows, 60, 3), same row order.\n"
                   "signal_lgbm/ and signal_dl/: out-of-sample predictions and metrics by year (models.py).",
    "algo_filter": "Trade filter (Phase 1.5). filter_dataset.parquet: one row per signal of the six intraday starter rules\n"
                   "inside their windows: the 67 inputs, side, one column per rule, the label win (2 ATRs in favour\n"
                   "before 1 against) and row (index into the minute bars). filter_seq.npy: 60-bar sequences for\n"
                   "the same rows. oos_*.parquet and metrics.json: out-of-sample predictions by year.",
    "algo_exit": "Exit model (Phase 1.7). exit_dataset.parquet: every 5 minutes inside each intraday rule's out-of-sample\n"
                 "trade: the 67 inputs at the last closed bar, the trade's state (minutes held and left, R so far,\n"
                 "distance to stop and target in ATRs, trailing), rule, trade, gain (Rs: holding to the real exit\n"
                 "minus closing now) and the label hold (gain > 0). exit_seq.npy: 60-bar sequences, same rows.",
    "algo_lab": "Strategy lab (Phases 1.3-1.6). <rule>.pkl: walk-forward results (exits chosen each year on earlier\n"
                "years, out-of-sample trades 2018 on); verdicts.json/csv: the pass gate, with the recorded-price\n"
                "check from Apr 2025; *.log: the runs. algo_playbook.json and algo_backtest_trades.json: what the\n"
                "server's paper loop and the Charts page read (tools/export_playbook.py).",
}


def copy(src: Path, dst: Path) -> int:
    if not src.exists():
        return 0
    dst.parent.mkdir(parents=True, exist_ok=True)
    if src.is_dir():
        shutil.copytree(src, dst, dirs_exist_ok=True)
        return sum(f.stat().st_size for f in dst.rglob("*") if f.is_file())
    shutil.copy2(src, dst)
    return dst.stat().st_size


def filter_dataset_files(folder: Path) -> int:
    """The trade filter's rows, rebuilt exactly as tools/run_lab.py filter builds them."""
    import numpy as np
    import pandas as pd

    from optionselling.features import model_inputs, sequence_inputs
    from optionselling.rules import starter_rules
    from optionselling.strategy_lab import filter_dataset, load_lab
    lab = load_lab(with_recorded=False)
    full = MODEL / "inputs_full.parquet"
    X = pd.read_parquet(full) if full.exists() else model_inputs(lab.mkt.f)
    rules = [r for r in starter_rules() if r.style == "intraday"]
    Xf, Yf, meta = filter_dataset(lab, rules, X)
    out = Xf.assign(win=Yf["win"].to_numpy(), row=meta[:, 0].astype(int))
    folder.mkdir(parents=True, exist_ok=True)
    out.to_parquet(folder / "filter_dataset.parquet")
    np.save(folder / "filter_seq.npy", sequence_inputs(lab.mkt.f, meta[:, 0].astype(int)))
    return (folder / "filter_dataset.parquet").stat().st_size + (folder / "filter_seq.npy").stat().st_size


def main_other_index(u) -> None:
    """Bank Nifty (OPTIONSELLING_UNDERLYING=banknifty): its minute bars, model inputs, every lab's cases, outcomes
    and walk-forward predictions, and its live models, under Downloads/optionselling_training_data/<key>/."""
    out = OUT / u.key
    sizes = {"minute": copy(DATA / "minute" / f"{u.minute_series}.parquet", out / "minute" / f"{u.minute_series}.parquet")
             + copy(DATA / "minute" / "vix_5m.parquet", out / "minute" / "vix_5m.parquet"),
             "algo_inputs": copy(u.model_dir / "inputs_full.parquet", out / "algo_inputs" / "inputs_full.parquet")}
    for lab in ("trade_lab", "btst", "multiday"):
        sizes[f"algo_{lab}"] = copy(u.lab_dir / lab, out / f"algo_{lab}")
    sizes["algo_rules"] = sum(copy(p, out / "algo_rules" / p.name) for p in u.lab_dir.glob("*.pkl"))
    sizes["algo_profiles"] = sum(copy(p, out / "algo_profiles" / p.name) for p in u.lab_dir.glob("profile*.json"))
    sizes["algo_live_models"] = copy(u.trained_dir / "algo_models", out / "algo_live_models")
    (out / "README_algo.md").write_text(
        f"# {u.name} algo training data ({datetime.now():%d %b %Y %H:%M})\n\n"
        "minute: 1-minute index bars (Kite) and India VIX 5-minute bars. algo_inputs: the minute model inputs.\n"
        "algo_rules: starter-rule walk-forward results (pickles). algo_trade_lab / algo_btst / algo_multiday: each "
        "lab's candidates or cases, outcomes and walk-forward predictions. algo_profiles: the profile books. "
        "algo_live_models: the numpy models a live desk would load. Option prices are the estimator's "
        "(no recorded Bank Nifty candles).\n", encoding="utf-8")
    for k, v in sizes.items():
        print(f"  {k:18s} {v / 1e6:8.1f} MB")


def main() -> None:
    from optionselling.underlyings import ACTIVE
    if not ACTIVE.is_nifty:
        return main_other_index(ACTIVE)
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--out", type=Path, default=OUT)
    ap.add_argument("--skip-filter", action="store_true", help="don't rebuild the filter rows (needs ~1 minute)")
    args = ap.parse_args()
    out: Path = args.out
    sizes: dict[str, int] = {}
    sizes["minute"] = copy(DATA / "minute", out / "minute")
    sizes["options_1m"] = copy(DATA / "options_1m", out / "options_1m")
    sig = out / "algo_signal"
    sizes["algo_signal"] = sum(copy(MODEL / n, sig / n) for n in ("inputs.parquet", "labels.parquet", "seq.npy",
                                                                   "signal_lgbm", "signal_dl"))
    flt = out / "algo_filter"
    sizes["algo_filter"] = copy(MODEL / "filter", flt)
    if not args.skip_filter:
        sizes["algo_filter"] += filter_dataset_files(flt)
    sizes["algo_exit"] = copy(MODEL / "exit", out / "algo_exit")
    lab = out / "algo_lab"
    sizes["algo_lab"] = copy(DATA / "lab", lab) + sum(
        copy(ROOT / "optionselling" / "trained" / n, lab / n) for n in ("algo_playbook.json", "algo_backtest_trades.json"))
    stamp = datetime.now().strftime("%Y-%m-%d %H:%M")
    for name, size in sizes.items():
        if size:
            (out / name / "README.md").write_text(f"# {name}\n\nCopied {stamp} by tools/export_algo_training_data.py.\n\n"
                                                  f"{NOTES[name]}\n", encoding="utf-8")
        print(f"{name:12s} {size / 2**20:8.1f} MB" if size else f"{name:12s}  (nothing yet)")
    top = out / "README.md"
    line = ("\nAlgo datasets (tools/export_algo_training_data.py): minute, options_1m, algo_signal, algo_filter, "
            "algo_exit, algo_lab. Each folder has its own README.md.\n")
    text = top.read_text(encoding="utf-8") if top.exists() else "# Training data for the optionselling models\n"
    if "export_algo_training_data" not in text:
        top.write_text(text.rstrip("\n") + "\n" + line, encoding="utf-8")
    print(f"done: {out}")


if __name__ == "__main__":
    main()
