"""What each model was trained on and how good it usually is: writes trained/model_facts.json.

For every entry of trained/models.json and every index it reads the model's own file (training set, scores), runs the
daily models and the chart model over the shipped history, and turns that run into the benchmark's reference: what is
usual, the watch line and the floor. It also works out the last check on that history, so the Models tab has a current
score before the prediction log has one of its own.

    python tools/build_model_benchmarks.py [--index nifty] [--report reports/model_benchmarks]

Run it after a model is retrained or an entry is added; tests/test_benchmarks.py fails until it has been. About two
minutes on four cores. The runs use today's trained settings on past days, so they flatter the models a little.
"""
from __future__ import annotations

import argparse
import json
import math
import os
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from datetime import date, timedelta
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
START = "2015-01-01"
CHART_START = "2024-01-01"      # the chart model was fitted and stopped on the years before
BASE_DAYS, BASE_MIN = 500, 60   # the simple rules' memory, as rust/crates/recorder/src/harvest.rs
HORIZON = 5
CHART_NUMBERS = ("ret1_pct", "dn5_pct", "up5_pct", "gap_pct", "lo1_pct", "hi1_pct", "lo5_pct", "hi5_pct")
POOL = "STOCKS"                 # the one "instrument" of a model that speaks about many stocks (models.rs)
INDICES = ("nifty", "banknifty", "sensex", "finnifty", "midcpnifty", "niftynxt50")


# ---- one index's run over history (a process of its own: an index is chosen once a process) -------------------------

def forecasts(bars: list[dict], part: int, parts: int, start: str) -> list[dict]:
    """The daily models' reading after each close, as the desk's own replay makes it."""
    from optionselling import regime, trained
    from optionselling.config import DEFAULT
    from optionselling.track_record import forecast_after_close

    # The regime model only looks back, so one pass over all days gives what a pass a day gives.
    model, days, x = regime.regime_model_cached(bars)
    calls = dict(zip(days, model.calls(x)))
    slow = regime._regime_view

    def fast(b):
        p = calls.get(b[-1]["day"])
        if p is None:
            return slow(b)
        best = max(p, key=p.get)
        return {"day": b[-1]["day"], "regime": best, "probability": p[best], "probabilities": p, "rules": None}

    if part == 0:
        for i in (len(bars) - 1, len(bars) - 37, len(bars) - 300):
            a, b = slow(bars[:i + 1]), fast(bars[:i + 1])
            if a["regime"] != b["regime"] or abs(a["probability"] - b["probability"]) > 1e-9:
                raise SystemExit(f"the one-pass regime differs on {bars[i]['day']}")
    regime._regime_view = fast
    events = trained.history_events()
    todo = [i for i in range(260, len(bars)) if bars[i]["day"] >= start][part::parts]
    out = []
    for i in todo:
        day = date.fromisoformat(bars[i]["day"])
        near = [e for e in events if day - timedelta(days=1) <= e.day <= day + timedelta(days=30)]
        payload, _ = forecast_after_close(bars[:i + 1], DEFAULT, near)
        if payload:
            out.append({"day": bars[i]["day"], "source": "replay", "payload": payload})
    return out


def _row(day, model, target, kind, said, came, base=None, lo=None, hi=None, label=None, version=""):
    if came is None or not math.isfinite(came):
        return None
    base = None if base is None or not math.isfinite(base) else base
    return {"day": day, "source": "replay", "model": model, "target": target, "kind": kind, "value": said, "actual": came,
            "baseline": base, "inside": None if lo is None or hi is None else int(lo <= came <= hi), "label": label,
            "version": version}


def daily_rows(fc: list[dict], bars: list[dict]) -> list[dict]:
    """The daily models' predictions with their outcomes, as harvest.rs logs and scores them."""
    from optionselling.track_record import score_rows

    index = {b["day"]: i for i, b in enumerate(bars)}
    gaps = [math.log(b["open"] / a["close"]) * 100 for a, b in zip(bars, bars[1:])]
    nan, out = math.nan, []
    scored = {s["day"]: s for s in score_rows(fc, bars)}
    for r in fc:
        day, p, s = r["day"], r["payload"], scored.get(r["day"], {})
        i = index[day]
        v = p.get("volatility")
        if v and v.get("sigma"):
            out.append(_row(day, "volatility", "vol_to_expiry", "number", v["sigma"] * 100, (s["volatility"]["realized"] or nan) * 100,
                            (v.get("realized_20") or nan) * 100))
        if p.get("regime") and i + 1 < len(bars):
            out.append(_row(day, "regime", "regime", "class", p["regime"]["probability"],
                            abs(math.log(bars[i + 1]["close"] / bars[i]["close"])) * 100, label=p["regime"]["regime"]))
        g = p.get("gap")
        if g and s["gap"]["actual"] is not None:
            came, q = s["gap"]["actual"], g["q"]
            past = gaps[max(0, i - BASE_DAYS):i]
            out.append(_row(day, "gap", "gap_pct", "number", q["q50"], came, 0.0, q["q05"], q["q95"]))
            for target, key, size in (("gap_half_chance", "beyond_half", 0.5), ("gap_one_chance", "beyond_one", 1.0)):
                usual = sum(abs(x) >= size for x in past) / len(past) if len(past) >= BASE_MIN else None
                out.append(_row(day, "gap", target, "chance", g[key], float(abs(came) >= size), usual))
        f = p.get("fall")
        if f and s["fall"].get("actual") is not None:
            out.append(_row(day, "fall", "fall_vol", "number", f["vol_median"], s["fall"]["actual"], 1.0, *f["vol_band"]))
            if s["fall"].get("vix_actual") is not None and f["vix_median"] is not None:
                out.append(_row(day, "fall", "fall_vix", "number", f["vix_median"], s["fall"]["vix_actual"], 0.0, *f["vix_band"]))
    return [r for r in out if r]


def chart_rows(bars: list[dict], key: str, npz: Path) -> list[dict]:
    """The chart model's predictions since CHART_START, without volume, as the desk runs it."""
    import numpy as np
    import pandas as pd

    from optionselling import chart_live, chart_model as cm, market_data as md

    b = pd.DataFrame(bars)
    b.index = pd.to_datetime(b["day"])
    df = b[["open", "high", "low", "close"]].astype(float)
    df["volume"] = np.nan
    ds = cm.build({key: ({"region": "india"}, md.clean_daily(df))}, {"india_vix": b["vix_close"].astype(float)})
    with np.load(npz) as z:
        weights = [{k.split("_", 1)[1]: z[k] for k in z.files if k.startswith(f"s{s}_")} for s in range(5)]
    late = np.where(ds.day >= np.datetime64(CHART_START))[0]
    ev = ds.take(late)
    pred = chart_live.predict(weights, ev.seq, ev.x)
    sigma = cm.sigma(b["close"].astype(float))
    sigma.index = b["day"]
    out = []
    for j, o in enumerate(late):
        day = str(ds.day[o])
        s = float(sigma[day]) * 100
        known = max(o - HORIZON + 1, 0)
        past = ds.y[max(0, known - BASE_DAYS):known]
        for k, target in enumerate(CHART_NUMBERS):
            lo, mid, hi = (float(pred[j, k * 3 + m]) * s for m in range(3))
            out.append(_row(day, "chart", target, "number", mid, float(ds.y[o, k]) * s, float(np.nanmedian(past[:, k])) * s, lo, hi))
        for k, name in enumerate(cm.PROB_TARGETS):
            out.append(_row(day, "chart", f"{name}_chance", "chance", float(pred[j, 24 + k]), float(ds.y[o, 8 + k]),
                            float(np.nanmean(past[:, 8 + k]))))
    return [r for r in out if r]


def run_part(key: str, part: int, parts: int, out: Path) -> None:
    from optionselling import trained
    from optionselling.underlyings import ACTIVE

    assert ACTIVE.key == key
    bars = trained.history_bars()
    fc = forecasts(bars, part, parts, START)
    rows = daily_rows(fc, bars)
    npz = trained.MODELS / "algo_models" / "chart.npz"
    if part == 0 and npz.is_file():
        rows += chart_rows(bars, key, npz)
    out.write_text(json.dumps(rows))


def history(keys: list[str], jobs: int) -> dict[str, list[dict]]:
    """Every index's rows. Split into processes, as many at a time as there are cores."""
    parts = {k: (4 if k == "midcpnifty" else 2) for k in keys}       # nothing trained there: it fits every day
    with tempfile.TemporaryDirectory() as tmp:
        todo = [(k, p, parts[k], Path(tmp) / f"{k}-{p}.json") for k in keys for p in range(parts[k])]

        def one(t):
            k, p, n, f = t
            env = {**os.environ, "OPTIONSELLING_UNDERLYING": k, "OMP_NUM_THREADS": "1", "OPENBLAS_NUM_THREADS": "1"}
            subprocess.run([sys.executable, __file__, "--part", k, str(p), str(n), str(f)], check=True, env=env)
            return k, json.loads(f.read_text())

        out: dict[str, list[dict]] = {k: [] for k in keys}
        with ThreadPoolExecutor(jobs) as ex:
            for k, rows in ex.map(one, todo):
                out[k] += rows
    for rows in out.values():
        rows.sort(key=lambda r: (r["day"], r["model"], r["target"]))
    return out


# ---- facts from the model's own file --------------------------------------------------------------------------------

def dig(d, path: str):
    for k in path.split("."):
        if k == "length":
            return len(d) if isinstance(d, (list, dict)) else None
        if not isinstance(d, dict) or k not in d:
            return None
        d = d[k]
    return d


def model_file(entry: dict, u) -> Path | None:
    name = entry["training"].get("file")
    if isinstance(name, dict):
        name = name.get(u.fo_symbol, name.get("*"))
    return u.trained_dir / name if name else None


def pool_facts(entry: dict) -> dict:
    """The same for a model of many stocks: it has one card, whatever index the page shows."""
    from optionselling.underlyings import ALL as UNDERLYINGS

    out = facts(entry, UNDERLYINGS["nifty"], POOL)
    return {**out, "benchmarks": {}}


def facts(entry: dict, u, name: str | None = None) -> dict | None:
    """What the entry's file says for one index; None when the model does not run there."""
    if entry.get("pool") and name is None:
        return None
    if entry.get("indices") and u.fo_symbol not in entry["indices"]:
        return None
    t = entry["training"]
    path = model_file(entry, u)
    if path is not None and not path.is_file():
        # fitted afresh each day where nothing was trained; a model with no such habit is simply not there
        return {"trained": False, "used": True, "why": entry["missing"]} if entry.get("missing") else None
    raw = json.loads(path.read_text(encoding="utf-8")) if path else {}
    day = lambda x: str(x)[:10] if x else None        # noqa: E731
    out = {
        "trained": path is not None,
        "file": path.relative_to(ROOT).as_posix() if path else None,
        "at": day(dig(raw, t["at"])) if t.get("at") else None,
        "from": day(dig(raw, t["from"])) if t.get("from") else t.get("from_fixed"),
        "to": day(dig(raw, t["to"])) if t.get("to") else t.get("to_fixed"),
        "rows": dig(raw, t["rows"]) if t.get("rows") else t.get("rows_fixed"),
        "scores": [],
    }
    for s in t.get("scores", []):
        x = dig(raw, s["path"])
        if x is not None:
            out["scores"].append({"label": s["label"], "value": round(x * s.get("scale", 1), 4), "unit": s["unit"], "digits": s["digits"],
                                  "n": dig(raw, s["n"]) if s.get("n") else None, "note": s.get("note")})
    out["scores"] += (t.get("fixed") or {}).get(name or u.fo_symbol, [])
    use = entry.get("used") or {"always": True}
    out["used"] = bool(dig(raw, use["path"])) if "path" in use else use["always"]
    return out


def trades_reference(b: dict, symbol: str) -> tuple[dict, list[dict]] | None:
    """(what is usual, every trade as a row) from the backtest report named in the entry."""
    from optionselling import benchmarks as bm

    src = b["reference"].get(symbol)
    if not src:
        return None
    all_ = json.loads((ROOT / src["report"]).read_text(encoding="utf-8"))["all"]
    rows = [{"day": t["day"], "target": "trade_r", "actual": t["r"], "source": "backtest"} for t in all_
            if t["piece"] == src["piece"] and t.get("r") is not None]
    rows.sort(key=lambda r: r["day"])
    until = [r for r in rows if r["day"] <= b["reference"]["to"]]
    ref = bm.usual_trades([r["actual"] for r in until], (until[0]["day"], until[-1]["day"]))
    ref["source"] = src["report"] + (f", {src['note']}" if src.get("note") else "")
    return ref, rows


def last_checks(rows: list[dict], b: dict, ref: dict | None) -> dict:
    """The check at the end of `rows`, as if one had been made a week before too, and the path to it."""
    from optionselling import benchmarks as bm

    days = sorted({r["day"] for r in rows})
    before = bm.check([r for r in rows if r["day"] <= days[-1 - bm.STEP]], b, ref) if len(days) > bm.STEP else None
    now = bm.check(rows, b, ref, before)
    now["path"] = [[d, bm.rounded(v, 4)] for d, v in bm.stretches(rows, b, 20)][-24:]
    for k in ("live", "version"):
        now.pop(k)
    return now


def false_alarms(rows: list[dict], b: dict, split: str = "2023-12-31") -> tuple[int, int, int] | None:
    """How the marks would have behaved: the reference from the years to `split`, then a check a week after it.
    (checks, watch marks, drift marks)"""
    from optionselling import benchmarks as bm

    ref = bm.usual([r for r in rows if r["day"] <= split], b)
    if not ref:
        return None
    # a stretch that reaches back before the split is partly the reference itself
    late = [(d, v) for d, v in bm.stretches(rows, b) if d > split]
    late = late[b["window"] // bm.STEP:]
    drift = sum(1 for (_, p), (_, v) in zip(late, late[1:]) if p < ref["floor"] and v < ref["floor"])
    return len(late), sum(v < ref["line"] for _, v in late), drift


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--index", choices=INDICES, action="append")
    ap.add_argument("--jobs", type=int, default=max(1, min(4, os.cpu_count() or 1)))
    ap.add_argument("--report", type=Path, default=ROOT / "reports" / "model_benchmarks")
    ap.add_argument("--rows", type=Path, help="keep the run over history here, or read it back when it is there")
    ap.add_argument("--part", nargs=4, help=argparse.SUPPRESS)
    a = ap.parse_args(argv)
    if a.part:
        run_part(a.part[0], int(a.part[1]), int(a.part[2]), Path(a.part[3]))
        return 0

    from optionselling import benchmarks as bm
    from optionselling.underlyings import ALL as UNDERLYINGS

    keys = a.index or list(INDICES)
    if a.rows and a.rows.is_file():
        runs = json.loads(a.rows.read_text())
    else:
        runs = history(keys, a.jobs)
        if a.rows:
            a.rows.write_text(json.dumps(runs))
    old = json.loads(bm.FACTS_JSON.read_text(encoding="utf-8"))["models"] if bm.FACTS_JSON.is_file() else {}
    out: dict = {}
    alarms: dict = {}
    for entry in bm.models():
        mine = out[entry["key"]] = {}
        if entry.get("pool"):
            mine[POOL] = pool_facts(entry)
            continue
        for key in INDICES:
            u = UNDERLYINGS[key]
            if key not in keys:
                if u.fo_symbol in old.get(entry["key"], {}):
                    mine[u.fo_symbol] = old[entry["key"]][u.fo_symbol]
                continue
            f = facts(entry, u)
            if f is None:
                continue
            f["benchmarks"] = {}
            for b in entry["benchmarks"] if f["used"] else []:
                want = b.get("reference") or {}
                ref, rows = None, []
                if want.get("kind") == "trades":
                    got = trades_reference(b, u.fo_symbol)
                    if got:
                        ref, rows = got
                elif entry["key"] in ("volatility", "regime", "gap", "fall", "chart"):
                    rows = bm.usable(runs[key], b["targets"], entry["key"])
                    if want.get("kind") == "history":
                        ref = bm.usual([r for r in rows if want["from"] <= r["day"] <= "2025-12-31"], b)
                        seen = false_alarms(rows, b)
                        if seen:
                            alarms.setdefault((entry["key"], b["id"]), []).append(seen)
                if rows:
                    f["benchmarks"][b["id"]] = {"reference": ref, "last": last_checks(rows, b, ref)}
            mine[u.fo_symbol] = f
    text = {"_how": "Made by tools/build_model_benchmarks.py from trained/models.json and the model files. Do not edit.",
            "models": out}
    bm.FACTS_JSON.write_text(json.dumps(text, indent=1) + "\n", encoding="utf-8")
    report(a.report, bm.models(), out, alarms)
    print(f"wrote {bm.FACTS_JSON.relative_to(ROOT)} and {a.report}/summary.md")
    return 0


def shown(x, b: dict) -> str:
    if x is None:
        return "none"
    return {"%": f"{x * 100:.0f}%", "x": f"{x:.2f}x", "R": f"{x:+.2f}R", "pct": f"{x:+.2f}%"}[b["unit"]]


def report(folder: Path, entries: list[dict], out: dict, alarms: dict) -> None:
    folder.mkdir(parents=True, exist_ok=True)
    say = ["# Every model, checked on the shipped history", "",
           "Made by `python tools/build_model_benchmarks.py`. The daily models and the chart model are run again over past days with",
           "today's settings, which flatters them a little; the trade models' rows are their backtest's trades. The live prediction log",
           "takes over once it has enough scored days.", "",
           "| Model | Index | Benchmark | Now | Usual | Watch under | Floor | Over | Mark |", "|---|---|---|---|---|---|---|---|---|"]
    for e in entries:
        for sym, f in out[e["key"]].items():
            for b in e["benchmarks"]:
                got = f["benchmarks"].get(b["id"])
                if not got:
                    continue
                c = got["last"]
                say.append(f"| {e['name']} | {sym} | {b['label']}{'' if b['main'] else ' (shown only)'} | {shown(c['value'], b)} | "
                           f"{shown(c['middle'], b)} | {shown(c['line'], b)} | {shown(c['floor'], b)} | {c['from']} to {c['to']}, {c['results']} | "
                           f"{c['state'].replace('_', ' ')} |")
    say += ["", "## How often the marks would have been raised", "",
            "The reference taken from the years to 2023, then one check a week on 2024 to 2026, on every index together. Nothing was broken in",
            "these years, so a mark here is a false alarm, or a market the model had not met.", "",
            "| Model | Benchmark | Weekly checks | Watch | Drifted |", "|---|---|---|---|---|"]
    names = {e["key"]: e for e in entries}
    for (k, bid), seen in alarms.items():
        n, w, d = (sum(x[i] for x in seen) for i in range(3))
        label = next(b["label"] for b in names[k]["benchmarks"] if b["id"] == bid)
        if n:
            say.append(f"| {names[k]['name']} | {label} | {n} | {w / n:.0%} | {d / n:.0%} |")
    (folder / "summary.md").write_text("\n".join(say) + "\n", encoding="utf-8")


if __name__ == "__main__":
    raise SystemExit(main())
