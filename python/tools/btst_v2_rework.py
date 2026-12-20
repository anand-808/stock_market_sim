"""BTST v2 rework: why the book lost money per trade in 2026, and a reworked book retested with the reviewer.

  python tools/btst_v2_rework.py [--report reports/btst_v2/data.json] [--out reports/btst_v2_rework]

It works only from history that is in the repo: the BTST v2 report's 1262 trades (2021 to 11 Dec 2026; legs, costs and
times for the 59 test trades) and the daily Nifty, VIX and event files in optionselling/trained. The lab's minute bars
are not in the repo, so nothing here re-prices a trade: a rule can only keep or skip the trades the report already has.

What it does:
  1. why:      2026 against 2021-2025 by direction, the nights' gaps and losses beyond the stop
  2. filters:  13 day filters listed in advance, each built only from what is known before the trade (yesterday's
               close and older, today's open, the event calendar); each scored on 2021-2025 alone
  3. chosen:   the best on 2021-2025, plus the Union Budget night (skipped on principle, not on its score)
  4. checks:   the filters chosen year by year on earlier years only (walk-forward), neighbouring thresholds, and the
               same filter with its inputs one day later (look-ahead)
  5. review:   the reworked book through the strategy reviewer (reports/reviews/btst_v2_rework.md)
"""

from __future__ import annotations

import csv
import json
import math
import sys
from datetime import date, datetime, timedelta
from pathlib import Path
from typing import Callable

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "tools"))

from optionselling import reviewer  # noqa: E402
import review_result  # noqa: E402

TRAINED = ROOT / "optionselling" / "trained"
CHOOSE = ("2021-01-01", "2025-12-31")
LATER = ("2026-01-01", "2026-12-31")


# ---- daily inputs, known before the trade --------------------------------------------------------------------------

def daily(path: Path = TRAINED / "nifty_vix_daily.csv") -> list[dict]:
    with open(path, newline="", encoding="utf-8") as f:
        rows = [r for r in csv.DictReader(f)]
    return [{"day": r["day"], "open": float(r["open"]), "close": float(r["close"]),
             "vix": float(r["vix_close"]) if r.get("vix_close") else math.nan} for r in rows]


def _mean(xs: list[float]) -> float:
    xs = [x for x in xs if not math.isnan(x)]
    return sum(xs) / len(xs) if xs else math.nan


def _sd(xs: list[float]) -> float:
    xs = [x for x in xs if not math.isnan(x)]
    if len(xs) < 2:
        return math.nan
    m = sum(xs) / len(xs)
    return math.sqrt(sum((x - m) ** 2 for x in xs) / (len(xs) - 1))


def features(rows: list[dict], lag: int = 0) -> dict[str, dict]:
    """For each day, inputs that use only closes up to the day before and today's open (lag shifts every input that
    many more days into the past: the look-ahead check)."""
    out: dict[str, dict] = {}
    closes = [r["close"] for r in rows]
    opens = [r["open"] for r in rows]
    vix = [r["vix"] for r in rows]
    gaps = [math.nan] + [opens[i] / closes[i - 1] - 1 for i in range(1, len(rows))]
    rets = [math.nan] + [closes[i] / closes[i - 1] - 1 for i in range(1, len(rows))]
    for i, r in enumerate(rows):
        j = i - lag                           # the day whose inputs are used
        y = j - 1                             # its previous close
        if y < 60:
            continue
        c1 = closes[y]
        out[r["day"]] = {
            "trend50": c1 / _mean(closes[y - 49:y + 1]) - 1,
            "trend20": c1 / _mean(closes[y - 19:y + 1]) - 1,
            "rv10": _sd(rets[y - 9:y + 1]) * math.sqrt(252) * 100,
            "vix_chg5": vix[y] - vix[y - 5],
            "ret5": c1 / closes[y - 5] - 1,
            "prev_ret": rets[y],
            "open_gap": gaps[j],
            "gap_up20": _mean([1.0 if g > 0 else 0.0 for g in gaps[j - 19:j + 1]]),
            "gap_mean20": _mean(gaps[j - 19:j + 1]) * 1e4,
            "gap_sd20": _sd(gaps[j - 19:j + 1]) * 1e4,
        }
    return out


def events(path: Path = TRAINED / "events_history.csv") -> list[tuple[datetime, str, str]]:
    with open(path, newline="", encoding="utf-8") as f:
        return [(datetime.fromisoformat(f"{r['day']}T{r.get('at') or '00:00'}"), r["category"], r["title"])
                for r in csv.DictReader(f)]


def held_over(t: dict, evs: list[tuple[datetime, str, str]], cats: set[str]) -> bool:
    """A scheduled event between the entry day's close and the 09:30 exit."""
    lo = datetime.fromisoformat(t["day"]) + timedelta(hours=15, minutes=30)
    hi = datetime.fromisoformat(t["exit_day"] or t["day"]) + timedelta(hours=9, minutes=30)
    return any(lo < ts < hi and cat in cats for ts, cat, _ in evs)


# ---- the 13 filters, listed before any was scored -------------------------------------------------------------------

Rule = Callable[[dict, dict], bool]   # (trade, inputs) -> skip

FILTERS: dict[str, Rule] = {
    "sell puts only when the 10-day realised volatility is 14 or less": lambda t, f: t["up"] and f["rv10"] > 14,
    "no bullish trade when Nifty is over 1% below its 50-day average": lambda t, f: t["up"] and f["trend50"] < -0.01,
    "no bullish trade when Nifty is over 1% below its 20-day average": lambda t, f: t["up"] and f["trend20"] < -0.01,
    "no bullish trade when fewer than 55% of the last 20 mornings opened higher":
        lambda t, f: t["up"] and f["gap_up20"] < 0.55,
    "no bullish trade when the last 20 mornings' gaps average below zero": lambda t, f: t["up"] and f["gap_mean20"] < 0,
    "no bullish trade when VIX rose by more than 1 over 5 days": lambda t, f: t["up"] and f["vix_chg5"] > 1,
    "no trade when the last 20 morning gaps were wide (sd over 55 bp)": lambda t, f: f["gap_sd20"] > 55,
    "no bullish trade after Nifty fell more than 1% over the last 5 sessions": lambda t, f: t["up"] and f["ret5"] < -0.01,
    "no bearish trade when Nifty is within 1% of its 50-day average": lambda t, f: not t["up"] and abs(f["trend50"]) < 0.01,
    "no bullish trade after a fall of more than 0.5% the day before": lambda t, f: t["up"] and f["prev_ret"] < -0.005,
    "no bullish trade when the morning opened more than 0.3% lower": lambda t, f: t["up"] and f["open_gap"] < -0.003,
    "no option buying": lambda t, f: t["buying"],
    "no trade held over an FOMC decision": lambda t, f: t["fomc"],
}
NEARBY = {  # the chosen filter's threshold and its neighbours (only for the filters with one number)
    "no bullish trade after Nifty fell more than 1% over the last 5 sessions":
        ("ret5", [-0.005, -0.0075, -0.0125, -0.015], lambda t, f, x: t["up"] and f["ret5"] < x),
    "no bullish trade when the morning opened more than 0.3% lower":
        ("open_gap", [-0.002, -0.0025, -0.0035, -0.004], lambda t, f, x: t["up"] and f["open_gap"] < x),
    "sell puts only when the 10-day realised volatility is 14 or less":
        ("rv10", [12, 13, 15, 16], lambda t, f, x: t["up"] and f["rv10"] > x),
}


def in_(t: dict, period: tuple[str, str]) -> bool:
    return period[0] <= t["day"] <= period[1]


def net(trades: list[dict]) -> float:
    return float(sum(t["net"] for t in trades))


def summary(trades: list[dict]) -> dict:
    n = len(trades)
    return {"n": n, "net": round(net(trades)), "per_trade": round(net(trades) / n) if n else None,
            "won": round(100 * sum(1 for t in trades if t["net"] > 0) / n, 1) if n else None}


def by_year(trades: list[dict]) -> dict[int, float]:
    out: dict[int, float] = {}
    for t in trades:
        out[int(t["day"][:4])] = out.get(int(t["day"][:4]), 0.0) + t["net"]
    return out


# ---- why 2026 lost ---------------------------------------------------------------------------------------------------

def why(trades: list[dict], rows: list[dict]) -> dict:
    gaps: dict[int, list[float]] = {}
    for a, b in zip(rows, rows[1:]):
        gaps.setdefault(int(a["day"][:4]), []).append(b["open"] / a["close"] - 1)
    nights = {y: {"mean_bp": round(_mean(g) * 1e4, 1), "up_share": round(_mean([1.0 if x > 0 else 0.0 for x in g]), 2),
                  "sd_bp": round(_sd(g) * 1e4, 1)} for y, g in gaps.items() if 2021 <= y <= 2026}
    out = {"nights": nights, "periods": {}}
    for label, per in (("2021-2025", CHOOSE), ("2026", LATER)):
        tr = [t for t in trades if in_(t, per)]
        side = {}
        for t in tr:
            side.setdefault(t["what"], []).append(t)
        beyond = [t for t in tr if (t.get("r") or 0) < -1]
        out["periods"][label] = {
            "all": summary(tr),
            "by_trade": {k: summary(v) for k, v in sorted(side.items())},
            "bullish_share": round(sum(1 for t in tr if t["up"]) / len(tr), 2),
            "beyond_stop": {"n": len(beyond), "share": round(len(beyond) / len(tr), 3), "net": round(net(beyond))},
        }
    return out


# ---- the rework ------------------------------------------------------------------------------------------------------

def load(report: Path) -> tuple[list[dict], dict]:
    d = json.loads(report.read_text(encoding="utf-8"))
    rv = review_result.btst_v2(report)
    plain = {t["day"]: t for t in d["all"]}
    evs = events()
    for t in rv["trades"]:
        p = plain[t["day"]]
        t["what"], t["buying"], t["r"] = p["what"], p["buying"], p.get("r")
        t["up"] = p["what"].endswith("up")
        t["exit_day"] = t.get("exit_day") or p.get("exit")
        t["budget"] = held_over(t, evs, {"budget"})
        t["fomc"] = held_over(t, evs, {"fed"})
    return rv["trades"], rv


def keep(trades: list[dict], feats: dict[str, dict], rule: Rule) -> list[dict]:
    return [t for t in trades if not (t["day"] in feats and rule(t, feats[t["day"]]))]


def search(trades: list[dict], feats: dict[str, dict]) -> list[dict]:
    choose = [t for t in trades if in_(t, CHOOSE)]
    later = [t for t in trades if in_(t, LATER)]
    rows = [{"filter": "none", "2021-2025": summary(choose), "2026": summary(later)}]
    for name, rule in FILTERS.items():
        rows.append({"filter": name, "2021-2025": summary(keep(choose, feats, rule)), "2026": summary(keep(later, feats, rule))})
    return sorted(rows, key=lambda r: -r["2021-2025"]["net"])


def walk_forward(trades: list[dict], feats: dict[str, dict]) -> dict:
    """Each year from 2022, the filter (or none) with the best total over every earlier year from 2021."""
    rules = {"none": lambda t, f: False, **FILTERS}
    years = {name: by_year(keep(trades, feats, r)) for name, r in rules.items()}
    picks, total, plain = [], 0.0, 0.0
    for y in range(2022, 2027):
        best = max(rules, key=lambda k: sum(v for yy, v in years[k].items() if 2021 <= yy < y))
        got = years[best].get(y, 0.0)
        picks.append({"year": y, "filter": best, "net": round(got), "none": round(years["none"].get(y, 0.0))})
        total += got
        plain += years["none"].get(y, 0.0)
    return {"picks": picks, "net": round(total), "none": round(plain), "kept": total > plain}


def main(argv: list[str]) -> int:
    opt = lambda k: argv[argv.index(k) + 1] if k in argv else None  # noqa: E731
    report = Path(opt("--report") or ROOT / "reports" / "btst_v2" / "data.json")
    out = Path(opt("--out") or ROOT / "reports" / "btst_v2_rework")
    out.mkdir(parents=True, exist_ok=True)
    rows = daily()
    trades, base = load(report)
    feats, shifted = features(rows), features(rows, lag=1)

    table = search(trades, feats)
    best = next(r["filter"] for r in table if r["filter"] != "none")
    rule = FILTERS[best]
    chosen = lambda t, f: rule(t, f) or t["budget"]  # noqa: E731

    def rework(feat: dict[str, dict], r: Rule = chosen) -> list[dict]:
        return [t for t in trades if not (t["budget"] or (t["day"] in feat and r(t, feat[t["day"]])))]

    book = rework(feats)
    choose_net = net([t for t in book if in_(t, CHOOSE)])
    nearby = []
    if best in NEARBY:
        key, values, make = NEARBY[best]
        for x in values:
            r = (lambda xx: (lambda t, f: make(t, f, xx)))(x)
            nearby.append({key: x, "2021-2025": round(net([t for t in rework(feats, r) if in_(t, CHOOSE)]))})
    wf = walk_forward(trades, feats)
    shifted_book = rework(shifted)

    later = [t for t in book if in_(t, LATER)]
    choose = [t for t in book if in_(t, CHOOSE)]
    result = {
        "name": f"BTST v2 reworked: skip the Union Budget night and {best[0].lower() + best[1:]}",
        "capital": base["capital"],
        "acceptable_fall": base["acceptable_fall"],
        "acceptable_fall_note": base["acceptable_fall_note"],
        "periods": {"choose": list(CHOOSE), "test": ["2026-01-01", "2026-12-11"]},
        "trades": [{k: v for k, v in t.items() if k not in ("what", "buying", "r", "up", "budget", "fomc")} for t in book],
        "evidence": {
            # the model's 15 settings (3 models x 5 bars) and the 13 filters
            "settings_tuned": 15 + len(FILTERS),
            "tries": 15 + len(FILTERS),
            "nearby": {"base": choose_net, "results": [r["2021-2025"] for r in nearby]} if nearby else None,
            "lead": {"kept": wf["kept"], "note": (
                f"Walk-forward: choosing the filter each year from the earlier years only earned Rs {wf['net']:,} over "
                f"2022-2026 against Rs {wf['none']:,} with no filter, so choosing a filter has not beaten taking every "
                f"trade.")},
            "shifted": {"base": net(book), "shifted": net(shifted_book)},
        },
        "opens": base["opens"],
        "notes": [
            "Only keeps or skips the report's trades; no trade is re-priced (the lab's minute bars are not in the repo).",
            f"The filter was the best of {len(FILTERS)} listed in advance, scored on 2021-2025 alone. The list was written "
            "after looking at how 2026 lost, so 2026 is not fully unseen.",
            "The Union Budget night is skipped on principle: 1 trade in 2021-2025 (-Rs 3,035) is no evidence either way.",
            f"Reworked book 2026: {len(later)} trades, {reviewer.rs(net(later))}; 2021-2025: {len(choose)} trades, "
            f"{reviewer.rs(net(choose))}.",
            "The two 15:29 stop exits (10 Sep and 21 Oct 2026) are still in these trades: the fix (no exit decided after "
            "15:27) changes them only when the lab is rerun on the laptop.",
        ],
    }
    if not result["evidence"]["nearby"]:
        del result["evidence"]["nearby"]
    ok = reviewer.gate(result, ROOT / "reports" / "reviews" / "btst_v2_rework")
    findings = {
        "why": why(trades, rows),
        "filters": table,
        "chosen": best,
        "budget_trades": [{"day": t["day"], "net": t["net"]} for t in trades if t["budget"]],
        "fomc_trades": {lbl: summary([t for t in trades if t["fomc"] and in_(t, per)]) for lbl, per in
                        (("2021-2025", CHOOSE), ("2026", LATER))},
        "nearby": nearby,
        "walk_forward": wf,
        "shifted": {"as_built": round(net(book)), "inputs_one_day_later": round(net(shifted_book))},
        "reworked": {"2021-2025": summary(choose), "2026": summary(later),
                     "years": {y: round(v) for y, v in sorted(by_year(book).items())}},
        "review_passed": ok,
    }
    (out / "findings.json").write_text(json.dumps(findings, indent=1), encoding="utf-8")
    print(f"findings: {out / 'findings.json'}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
