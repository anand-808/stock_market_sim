"""Write the paper loop's playbook (optionselling/trained/algo_playbook.json) from the strategy lab's results.

For each starter rule: its definition (window, ATR, delta, days to expiry, trades a day), the exits the
walk-forward chose for the latest year, its out-of-sample record, the same period on recorded option prices,
and the gate's verdict. The server (no pandas) reads only this file.

    python tools/export_playbook.py            # after tools/run_lab.py rules, models, filter and gate
"""
from __future__ import annotations

import json
import pickle
import sys
from datetime import datetime
from pathlib import Path

import pandas as pd

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
from optionselling.underlyings import ACTIVE as _UNDERLYING, require_traded  # noqa: E402

LAB_DIR = _UNDERLYING.lab_dir   # data/lab for Nifty, data/lab/banknifty for Bank Nifty

from optionselling.algo_auto import PLAYBOOK, Source  # noqa: E402
from optionselling.backtest import summary  # noqa: E402
from optionselling.chart_data import BACKTEST_TRADES  # noqa: E402
from optionselling.rules import starter_rules  # noqa: E402

LAB = LAB_DIR
CHART_DAYS = 90            # calendar days of each rule's latest backtest trades kept for the Charts page
IST = 19800
KEEP = ("trades", "win_rate", "net", "avg_net", "avg_r", "profit_factor", "max_drawdown", "costs", "positive_years",
        "years", "best_year_share", "by_year")


def parse_key(key: str) -> tuple[str, float, float | None]:
    trade, _, stop, _, target = key.split(" ")
    return trade, float(stop.replace("ATR", "")), None if target == "none" else float(target[:-1])


def clean(s: dict | None) -> dict:
    if not s:
        return {}
    out = {k: s[k] for k in KEEP if k in s}
    if "by_year" in out:
        out["by_year"] = {str(k): v for k, v in dict(out["by_year"]).items()}
    return json.loads(json.dumps(out, default=float))


def chart_trades(oos) -> list[list]:
    """The rule's out-of-sample trades of the last CHART_DAYS days as compact rows (epoch seconds, UTC)."""
    if oos is None or oos.empty:
        return []
    recent = oos[oos["entry_ts"] >= pd.Timestamp.now().normalize() - pd.Timedelta(days=CHART_DAYS)]
    epoch = lambda ts: int(ts.timestamp()) - IST          # noqa: E731  (naive IST -> UTC epoch)
    return [[epoch(r.entry_ts), epoch(r.exit_ts), int(r.side), str(r.reason), round(float(r.net), 2),
             str(r.variant).split(" ")[0], float(r.strike), str(r.kind)] for r in recent.itertuples()]


def main() -> None:
    require_traded()
    verdicts = {}
    vpath = LAB / "verdicts.json"
    if vpath.exists():
        verdicts = {v["rule"]: v for v in json.loads(vpath.read_text(encoding="utf-8"))}
    sources, others, charted = [], [], {}
    for rule in starter_rules():
        path = LAB / f"{rule.name}.pkl"
        if not path.exists():
            print(f"{rule.name}: no lab result, skipped")
            continue
        with open(path, "rb") as fh:
            wf = pickle.load(fh)["wf"]
        if not wf.chosen:
            print(f"{rule.name}: no year chosen, skipped")
            continue
        year = max(wf.chosen)
        trade, stop, target = parse_key(wf.chosen[year])
        s = summary(wf.oos)
        v = verdicts.get(rule.name, {})
        ex = rule.exits
        src = Source(name=rule.name, style=rule.style, trade=trade, atr_col=rule.atr_col, window=rule.window,
                     stop_atr=stop, target_r=target, trail_after_r=ex.trail_after_r, trail_atr=ex.trail_atr,
                     premium_stop=1.0 if trade == "sell" else ex.premium_stop, exit_by=ex.exit_by,
                     hold_days=ex.hold_days, last_day_exit=ex.last_day_exit, delta=rule.delta,
                     min_days_left=rule.min_days_left, max_per_day=rule.max_per_day, passed=bool(v.get("passed")),
                     expected_r=float(s.get("avg_r") or 0.0), reasons=tuple(v.get("reasons", ())),
                     summary=clean(s), recorded=clean(v.get("recorded_prices")), description=rule.description)
        sources.append(src.to_json())
        charted[rule.name] = chart_trades(wf.oos)
        print(f"{rule.name:18s} {wf.chosen[year]:30s} passed {src.passed}  avg R {src.expected_r:+.3f}")
    for name, v in verdicts.items():
        if name not in {s["name"] for s in sources}:
            others.append({"name": name, "passed": v.get("passed"), "reasons": v.get("reasons", []),
                           "summary": clean(v.get("oos")), "recorded": clean(v.get("recorded_prices"))})
    out = {"built": datetime.now().isoformat(timespec="seconds"),
           "note": "Exits chosen by the walk-forward for the latest year; out-of-sample record from 2018 on estimated "
                   "option prices (real recorded prices from April 2025 in 'recorded'). Only rules that passed the "
                   "gate trade in the book; every rule runs as a shadow.",
           "sources": sources, "not_on_server": others}
    PLAYBOOK.write_text(json.dumps(out, indent=1), encoding="utf-8")
    print(f"wrote {PLAYBOOK} ({len(sources)} rules, {sum(s['passed'] for s in sources)} passed)")
    BACKTEST_TRADES.write_text(json.dumps({
        "built": out["built"], "days": CHART_DAYS,
        "note": "Each rule's out-of-sample backtest trades (exits chosen on earlier years), estimated or recorded "
                "option prices, 1 lot after costs.",
        "columns": ["entry", "exit", "side", "reason", "net", "trade", "strike", "kind"],
        "trades": charted}, separators=(",", ":")), encoding="utf-8")
    print(f"wrote {BACKTEST_TRADES} ({sum(len(v) for v in charted.values())} trades)")


if __name__ == "__main__":
    main()
