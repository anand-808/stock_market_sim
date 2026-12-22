"""The model entries, what was built from them, and the weekly check's marks (optionselling/benchmarks.py)."""
import json
import random
import re
import sys
from datetime import date, timedelta
from pathlib import Path

import numpy as np
import pytest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "tools"))

import build_model_benchmarks as build  # noqa: E402

from optionselling import benchmarks as bm  # noqa: E402
from optionselling.underlyings import ALL  # noqa: E402

ENTRIES = bm.models()
FACTS = json.loads(bm.FACTS_JSON.read_text(encoding="utf-8"))["models"]
LOGGED = {"volatility", "regime", "gap", "fall", "opening", "chart", "intraday", "btst", "btst_v2", "multiday", "stock_forecaster", "picker_learned"}


def test_every_entry_is_whole():
    keys = [e["key"] for e in ENTRIES]
    assert len(set(keys)) == len(keys)
    assert LOGGED <= set(keys)                       # what harvest.rs and stocks.rs log
    for e in ENTRIES:
        for k in ("name", "group", "question", "plain", "architecture", "inputs", "built", "used_in", "training", "benchmarks"):
            assert k in e, (e["key"], k)
        assert e["benchmarks"] or e["no_benchmark"], e["key"]
        assert e.get("says") or e.get("says_where") or not e["used_in"] or e.get("no_benchmark"), e["key"]
        ids = [b["id"] for b in e["benchmarks"]]
        assert len(set(ids)) == len(ids)
        assert not e["benchmarks"] or any(b["main"] for b in e["benchmarks"]), e["key"]
        for b in e["benchmarks"]:
            assert b["unit"] in ("%", "x", "R", "pct") and 0 < b["least"] <= b["window"]
            bm.measure([{"value": 1.0, "actual": 1.0, "baseline": 1.0, "inside": 1, "label": ""}], b["metric"], b.get("group"))


PARTS = ["Type", "Inputs", "Target and loss", "Data", "Unseen test", "Settings", "Score to trade", "Live"]


@pytest.mark.parametrize("entry", ENTRIES, ids=lambda e: e["key"])
def test_every_entry_says_how_the_model_was_built(entry):
    assert [x["part"] for x in entry["built"]] == PARTS
    for x in entry["built"]:
        assert 1 <= len(x["text"].split()) <= 75, (entry["key"], x["part"])        # short enough to skim on a phone


def built(key: str) -> dict:
    return {x["part"]: x["text"] for x in next(e for e in ENTRIES if e["key"] == key)["built"]}


def test_how_it_was_built_matches_the_saved_nets_and_trees():
    """Fails after a retrain until `built` in models.json is brought up to date."""
    T = bm.FACTS_JSON.parent

    def meta(name):
        return json.loads((T / f"{name}.json").read_text(encoding="utf-8"))

    def says(key, *numbers):
        text = " ".join(built(key).values())
        for x in numbers:
            assert re.search(rf"(?<![\d,.]){re.escape(f'{x:,}')}(?![\d]|[,.]\d)", text), (key, x)

    for key, name in (("btst", "btst"), ("btst_v2", "btst_v2"), ("multiday", "multiday_v2"), ("multiday", "banknifty/algo_models/multiday")):
        path = name if "/" in name else f"algo_models/{name}"
        m = meta(path)
        with np.load(T / f"{path}.npz") as z:
            weights = sum(z[k].size for k in z.files if k.startswith("0_") and k[2] in "wb")
            assert z["0_w0"].shape == (128, len(m["features"])) and z["0_w1"].shape == (64, 128)
        says(key, len(m["features"]), weights, m["rows"], m["seeds"])
    for path in ("algo_models/intraday", "banknifty/algo_models/intraday"):
        m = meta(path)
        says("intraday", len(m["features"]), m["trees"], m["rows"])
    c = meta("algo_models/chart")
    with np.load(T / "algo_models/chart.npz") as z:
        says("chart", sum(z[k].size for k in z.files if k.startswith("s0_") and "__" in k), len(c["x_cols"]), len(c["outputs"]), c["seeds"], c["seq_len"])
    f = meta("stocks/forecast_p_up")
    says("stock_forecaster", len(f["features"]), f["trees"], f["rows"], f["stocks"])
    r = meta("stocks/picker_rank")
    says("picker_learned", len(r["features"]), r["trees"], r["rows"])
    k = meta("ranker")
    says("ranker", len(k["features"]), len(k["model"]["trees"]["trees"]), k["samples"]["rows"], k["samples"]["sessions"])
    p = meta("premium")
    says("premium", p["meta"]["trees"], p["meta"]["rows"])
    says("gap", len(meta("gap")["records"]))
    text = (T / "algo_models/master_manager.txt").read_text(encoding="utf-8")
    trees = {b.split()[1] if b.startswith("head") else "world": 0 for b in re.findall(r"^(?:head|world) \w+", text, re.M)}
    now = ""
    for line in text.splitlines():
        w = line.split()
        now = w[1] if w[0] == "head" else "world" if w[0] == "world" else now
        trees[now] = trees.get(now, 0) + (w[0] == "t")
    says("master_manager", trees["world"], trees["tail"], trees["stop"], trees["goal"])


@pytest.mark.parametrize("entry", ENTRIES, ids=lambda e: e["key"])
def test_the_built_facts_match_the_model_files(entry):
    """Fails after a retrain or a new entry until tools/build_model_benchmarks.py is run."""
    got = FACTS[entry["key"]]
    if entry.get("pool"):
        assert got == {build.POOL: json.loads(json.dumps(build.pool_facts(entry)))}
        return
    for u in ALL.values():
        want = build.facts(entry, u)
        assert (want is None) == (u.fo_symbol not in got), u.fo_symbol
        if want is not None:
            assert {k: v for k, v in got[u.fo_symbol].items() if k != "benchmarks"} == json.loads(json.dumps(want))


def test_a_model_switched_off_says_so_and_carries_no_score():
    for key, index, used in (("premium", "NIFTY", False), ("move", "NIFTY", False), ("ranker", "NIFTY", True), ("ranker", "BANKNIFTY", False)):
        assert FACTS[key][index]["used"] is used
    assert FACTS["premium"]["NIFTY"]["benchmarks"] == {}
    assert next(e for e in ENTRIES if e["key"] == "chart")["review"]["verdict"] == "failed"


def rows(n, came, target="x", start=date(2026, 1, 1), **more):
    return [{"id": i + 1, "day": (start + timedelta(days=i)).isoformat(), "source": "live", "version": "", "target": target,
             "value": 0.5, "actual": came(i), "baseline": 0.0, "inside": 1, "label": "", **more} for i in range(n)]


BENCH = {"metric": "mean_r", "window": 20, "least": 10}
REF = {"kind": "stretches", "middle": 0.4, "line": 0.1, "floor": 0.0}


def test_a_drift_mark_needs_two_bad_checks_in_a_row():
    bad = bm.usable(rows(30, lambda i: -0.5), ["x"])
    first = bm.check(bad, BENCH, REF)
    assert (first["state"], first["under_floor"]) == ("watch", True)
    assert bm.check(bad, BENCH, REF, first)["state"] == "drifted"
    good = bm.usable(rows(30, lambda i: 0.5), ["x"])
    assert bm.check(good, BENCH, REF, first)["state"] == "steady"
    assert bm.check(bad[:5], BENCH, REF, first)["state"] == "few"
    assert bm.check(bad, BENCH, None)["state"] == "no_reference"


def test_a_model_without_a_reference_is_held_against_its_own_past():
    rng = random.Random(1)
    b = {**BENCH, "reference": {"kind": "own"}}
    r = bm.usable(rows(260, lambda i: rng.gauss(0.3, 0.2) if i < 235 else -1.0), ["x"])
    assert bm.check(r, b, None)["under_floor"]
    assert bm.check(r[:100], b, None)["state"] == "no_reference"


def test_few_days_of_trades_widen_the_lines():
    ref = {"kind": "trades", "middle": 0.1, "sd": 1.2, "n": 900}
    (a, _), (b, _) = bm.lines(ref, 10), bm.lines(ref, 60)
    assert a < b < 0.1


def test_the_same_numbers_come_out_of_the_golden_file():
    d = json.loads((ROOT.parent / "rust/golden/data/bench.json").read_text())
    for c in d["cases"]:
        use = bm.usable([dict(zip(d["columns"], r)) for r in c["rows"]], ["t", "trade_r"])
        assert [r["id"] for r in use] == c["usable"]
        for k in c["checks"]:
            assert bm.check(use, c["bench"], k["reference"], {"under_floor": k["before"]}) == k["check"]


def test_the_one_pass_history_run_gives_what_the_desk_replays(monkeypatch):
    from optionselling import regime, trained
    from optionselling.track_record import forecast_after_close

    slow = regime._regime_view
    monkeypatch.setattr(regime, "_regime_view", slow)    # put back what the run changes
    bars = trained.history_bars()
    got = build.forecasts(bars, 0, 1, bars[-3]["day"])
    monkeypatch.setattr(regime, "_regime_view", slow)
    regime._VIEW_CACHE.clear()
    events = trained.history_events()
    want, _ = forecast_after_close(bars, events=[e for e in events if abs((e.day - date.fromisoformat(bars[-1]["day"])).days) <= 30])
    assert got[-1]["payload"]["gap"] == want["gap"] and got[-1]["payload"]["volatility"] == want["volatility"]
    assert got[-1]["payload"]["regime"]["regime"] == want["regime"]["regime"]
