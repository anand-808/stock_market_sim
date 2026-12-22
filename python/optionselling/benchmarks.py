"""The weekly check of every model: how good it is now, against how good it was, and whether it has drifted.

`trained/models.json` holds one entry a model, with its benchmarks. Each benchmark is one number worked out from the
model's scored predictions (the prediction log's rows) over its last `window` days or results. It is held against a
reference:

  history   the same number over every stretch of the same length in the past, from the model's own run over history
            (tools/build_model_benchmarks.py)
  trades    the average result of the trades in the model's backtest report, up to the end of 2025
  own       the model's own earlier stretches in the log, once there are enough of them

Two lines come out of a reference. Under `line` (worse than 19 in 20 past stretches) the benchmark is "watch"; under
`floor` (worse than every past stretch) at two weekly checks in a row it has "drifted". A mark changes no trade.

The desk's weekly job is the Rust port (rust/crates/recorder/src/bench.rs); rust/golden/data/bench.json holds both to
the same numbers. This side builds the references and reads a copy of the log.
"""
from __future__ import annotations

import json
import math
from collections import Counter
from pathlib import Path

MODELS_JSON = Path(__file__).resolve().parent / "trained" / "models.json"
FACTS_JSON = Path(__file__).resolve().parent / "trained" / "model_facts.json"
STEP = 5                 # days between the stretches a reference is made of
LEAST_STRETCHES = 30     # fewer say nothing about what is usual
Z_LINE, Z_FLOOR = 1.645, 2.326        # one in 20 and one in 100, for an average against its backtest
STATES = ("steady", "watch", "drifted", "few", "no_reference")


def models(path: Path = MODELS_JSON) -> list[dict]:
    return json.loads(path.read_text(encoding="utf-8"))["models"]


def rounded(x: float | None, digits: int = 6) -> float | None:
    """Half away from zero, as the desk rounds."""
    if x is None or not math.isfinite(x):
        return None
    p = 10.0 ** digits
    return math.copysign(math.floor(abs(x) * p + 0.5) / p, x)


# ---- which rows count ---------------------------------------------------------------------------------------------

def usable(rows: list[dict], targets, model: str | None = None, instrument: str | None = None) -> list[dict]:
    """A benchmark's scored rows, oldest first, each prediction once. Only the model's current version counts (the one
    logged last); a day's live rows stand in place of its replayed ones; a trade that several books took counts once."""
    rows = [r for r in rows if r["target"] in targets and r.get("actual") is not None and math.isfinite(r["actual"])
            and (model is None or r["model"] == model) and (instrument is None or r["instrument"] == instrument)]
    if not rows:
        return []
    rows = sorted(rows, key=lambda r: (r["day"], r.get("id") or 0))
    newest = max(range(len(rows)), key=lambda i: (rows[i].get("id") or 0, i))
    version = rows[newest].get("version") or ""
    rows = [r for r in rows if (r.get("version") or "") == version]
    lived = {(r["day"], r["target"]) for r in rows if r.get("source") == "live"}
    out, seen = [], set()
    for r in rows:
        if r.get("source") != "live" and (r["day"], r["target"]) in lived:
            continue
        if r["target"] == "trade_r":
            key = (str(r.get("made_at"))[:16], r.get("label"), r.get("value"))
            if r.get("made_at") and key in seen:
                continue
            seen.add(key)
        out.append(r)
    return out


def stretch(rows: list[dict], size: int, count: str = "days") -> list[dict]:
    """The newest whole days that hold `size` days, or `size` results."""
    i, days = len(rows), 0
    while i > 0:
        d = rows[i - 1]["day"]
        while i > 0 and rows[i - 1]["day"] == d:
            i -= 1
        days += 1
        if (days if count == "days" else len(rows) - i) >= size:
            break
    return rows[i:]


def held_by(rows: list[dict], count: str = "days") -> int:
    return len({r["day"] for r in rows}) if count == "days" else len(rows)


# ---- the numbers --------------------------------------------------------------------------------------------------

def _qlike(said: float, came: float) -> float:
    x = (max(came, 0.1) / max(said, 0.1)) ** 2
    return x - math.log(x) - 1.0


def measure(rows: list[dict], metric: str, group: str | None = None) -> float | None:
    """One benchmark over `rows`; None when it cannot be told. Higher is better, but for `lean` (0 is best)."""
    n = len(rows)
    if n == 0:
        return None
    if metric in ("closer", "chance_closer", "vol_closer"):
        own = base = 0.0
        for r in rows:
            b = r.get("baseline")
            if b is None:
                continue
            if metric == "vol_closer":
                own += _qlike(r["value"], r["actual"])
                base += _qlike(b, r["actual"])
            elif metric == "chance_closer":
                own += (r["value"] - r["actual"]) ** 2
                base += (b - r["actual"]) ** 2
            else:
                own += abs(r["value"] - r["actual"])
                base += abs(b - r["actual"])
        return 1.0 - own / base if base > 0 else None
    if metric == "held":
        known = [bool(r["inside"]) for r in rows if r.get("inside") is not None]
        return sum(known) / len(known) if known else None
    if metric == "lean":
        came = sum(r["actual"] for r in rows)
        return sum(r["value"] for r in rows) / came - 1.0 if came > 0 else None
    if metric == "apart":
        a = [r["actual"] for r in rows if r.get("label") == group]
        b = [r["actual"] for r in rows if r.get("label") != group]
        if min(len(a), len(b)) < 15 or sum(b) <= 0:
            return None
        return (sum(a) / len(a)) / (sum(b) / len(b))
    if metric == "mean_r":
        return sum(r["actual"] for r in rows) / n
    if metric == "ranking":
        # the chance that a winner was scored above a loser, ties counting half
        order = sorted(rows, key=lambda r: r["value"])
        won = sum(1 for r in rows if r["actual"] > 0)
        lost = n - won
        if min(won, lost) < 10:
            return None
        ranks, i = 0.0, 0
        while i < n:
            j = i
            while j < n and order[j]["value"] == order[i]["value"]:
                j += 1
            ranks += sum(1 for r in order[i:j] if r["actual"] > 0) * (i + 1 + j) / 2.0
            i = j
        return (ranks - won * (won + 1) / 2.0) / (won * lost)
    raise ValueError(f"no benchmark called {metric!r}")


def value(rows: list[dict], b: dict) -> float | None:
    return measure(rows, b["metric"], b.get("group"))


# ---- what is usual ------------------------------------------------------------------------------------------------

def quantile(sorted_values: list[float], q: float) -> float:
    pos = q * (len(sorted_values) - 1)
    lo, hi = math.floor(pos), math.ceil(pos)
    return sorted_values[lo] + (sorted_values[hi] - sorted_values[lo]) * (pos - lo)


def stretches(rows: list[dict], b: dict, step: int = STEP) -> list[tuple[str, float]]:
    """(last day, value) of every full stretch of the benchmark's length, one every `step` days."""
    ends = [i for i in range(1, len(rows) + 1) if i == len(rows) or rows[i]["day"] != rows[i - 1]["day"]]
    size, count = b["window"], b.get("count", "days")
    out = []
    for k in range(len(ends) - 1, -1, -step):
        part = stretch(rows[:ends[k]], size, count)
        if held_by(part, count) < size:
            break
        v = value(part, b)
        if v is not None:
            out.append((part[-1]["day"], v))
    return out[::-1]


def usual(rows: list[dict], b: dict) -> dict | None:
    """The reference that past rows give: the middle stretch, the watch line and the floor."""
    got = stretches(rows, b)
    if len(got) < LEAST_STRETCHES:
        return None
    v = sorted(x for _, x in got)
    return {"kind": "stretches", "middle": rounded(quantile(v, 0.5)), "line": rounded(quantile(v, 0.05)), "floor": rounded(v[0]),
            "stretches": len(v), "from": rows[0]["day"], "to": rows[-1]["day"]}


def usual_trades(results: list[float], days: tuple[str, str]) -> dict:
    """The reference that a backtest's trades give."""
    n = len(results)
    mean = sum(results) / n
    sd = math.sqrt(sum((x - mean) ** 2 for x in results) / (n - 1))
    return {"kind": "trades", "middle": rounded(mean), "sd": rounded(sd), "n": n, "from": days[0], "to": days[1]}


def lines(ref: dict | None, days: int) -> tuple[float | None, float | None]:
    """(watch line, floor). For an average of trades they widen when it covers few days."""
    if not ref:
        return None, None
    if ref["kind"] == "trades":
        se = ref["sd"] * math.sqrt(1.0 / max(days, 1) + 1.0 / ref["n"])
        return rounded(ref["middle"] - Z_LINE * se), rounded(ref["middle"] - Z_FLOOR * se)
    return ref["line"], ref["floor"]


# ---- the check ----------------------------------------------------------------------------------------------------

def check(rows: list[dict], b: dict, ref: dict | None, previous: dict | None = None) -> dict:
    """One benchmark now. `rows`: from `usable`. `previous`: the check of the week before, of the same version."""
    count = b.get("count", "days")
    part = stretch(rows, b["window"], count)
    n = held_by(part, count)
    out = {"value": None, "n": n, "results": len(part), "from": part[0]["day"] if part else None,
           "to": part[-1]["day"] if part else None, "live": sum(1 for r in part if r.get("source") == "live"),
           "version": (part[-1].get("version") or "") if part else "", "middle": ref["middle"] if ref else None,
           "line": None, "floor": None, "under_floor": False, "state": "few"}
    if n < b["least"]:
        return out
    v = value(part, b)
    if v is None:
        return out
    out["value"] = rounded(v)
    if ref is None and (b.get("reference") or {}).get("kind") == "own":
        earlier = usual([r for r in rows if r["day"] < part[0]["day"]], b)
        ref = earlier
        out["middle"] = ref["middle"] if ref else None
    line, floor = lines(ref, held_by(part))
    out["line"], out["floor"] = line, floor
    if line is None:
        out["state"] = "no_reference"
        return out
    out["under_floor"] = out["value"] < floor
    if out["under_floor"] and previous and previous.get("under_floor"):
        out["state"] = "drifted"
    else:
        out["state"] = "watch" if out["value"] < line else "steady"
    return out


def overall(checks: list[dict]) -> str:
    """A model's state from its main benchmarks: the worst that can be told."""
    states = Counter(c["state"] for c in checks if c.get("main", True))
    for s in ("drifted", "watch", "steady", "no_reference", "few"):
        if states[s]:
            return s
    return "none"
