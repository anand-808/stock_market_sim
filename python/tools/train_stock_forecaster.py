"""Phase 2 of the build order: train and judge the stock models, end to end.

    python tools/train_stock_forecaster.py --chart-dir ~/Downloads/optionselling_training_data/chart --cache data/lab/stocks

Steps (each keeps its result in --cache, so a stopped run carries on; `--steps a,b` runs only some):
  weights     index_weights.py against the index's own moves and each next real list
  results     results_nights.py: do Nifty and Bank Nifty gap more when a heavyweight reports?
  panel       the stock panel: every F&O stock, every day since 2007, inputs and outcomes
  forecast    year-by-year forecasts 2012 on, never from a model that saw the year
  image       the chart-image network, fitted to 2021 and stopped on 2022-23, on 2024 on (needs torch)
  filings     the forecaster with and without the filing tags (skipped until tools/fetch_filings.py has run)
  picker      the picker's learned ranking on top of the forecasts, year by year
  rollup      the forecasts added into Nifty and Bank Nifty by weight: the index model with and without them
  evidence_lists, evidence_picker
              seeds, shuffled outcomes and inputs a day late, for the reviewer (the slow steps)
  review      the strategy reviewer on the lists and the picker (reports/stock_models/*_review)
  index_book  the reviewer on the roll-up and on the results-night rule
  report      reports/stock_models/summary.json, every number in one place
Then tools/export_stock_models.py fits the models on everything and writes the files the desk reads.

Periods, as everywhere in the repo: choose on 2024, 2025 is the hold-out, 2026 confirms. Needs the `chart` extra.
"""
from __future__ import annotations

import argparse
import json
import sys
import time
from pathlib import Path

import numpy as np
import pandas as pd

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from optionselling import index_rollup as ru  # noqa: E402
from optionselling import index_weights as iw  # noqa: E402
from optionselling import market_data as md  # noqa: E402
from optionselling import picker_rank as pr  # noqa: E402
from optionselling import results_nights as rn  # noqa: E402
from optionselling import reviewer  # noqa: E402
from optionselling import stock_forecaster as sf  # noqa: E402

OUT = ROOT / "reports" / "stock_models"
PERIODS = {"2014-23": (2014, 2023), "2024": (2024, 2024), "2025": (2025, 2025), "2026": (2026, 2026)}
CHOOSE, TEST = ("2024-01-01", "2024-12-31"), ("2025-01-01", "2026-12-31")
CAPITAL, ACCEPTABLE = 250_000.0, 25_000.0
INDEXES = ("nifty", "banknifty")
LIST_K, PICK_K = 10, 5
SHUFFLES, SEEDS = 10, 5


def log(m: str) -> None:
    print(time.strftime("%H:%M:%S"), m, flush=True)


class Run:
    def __init__(self, chart: Path, cache: Path, image: tuple[int, int, int] = (2, 90_000, 6)):
        self.chart, self.cache, self.image = chart, cache, image
        cache.mkdir(parents=True, exist_ok=True)
        self._stocks = None

    def stocks(self):
        if self._stocks is None:
            self._stocks = sf.load(self.chart)
        return self._stocks

    def closes(self) -> pd.DataFrame:
        d = md.load_daily(self.chart, kinds=("fo_stock",), min_rows=60)
        return pd.DataFrame({row["symbol"]: df["close"] for _, (row, df) in d.items()}).loc["2011-06":]

    def bars(self, index: str) -> pd.DataFrame:
        return md.clean_daily(md.read_bars(self.chart, index))

    def vix(self) -> pd.Series:
        return md.read_bars(self.chart, "india_vix")["close"]

    def table(self, name: str) -> pd.DataFrame:
        return pd.read_parquet(self.cache / f"{name}.parquet")

    def save(self, name: str, d) -> None:
        if isinstance(d, pd.DataFrame):
            d.to_parquet(self.cache / f"{name}.parquet")
        else:
            (self.cache / f"{name}.json").write_text(json.dumps(d, indent=1, default=float))

    def read(self, name: str):
        f = self.cache / f"{name}.json"
        return json.loads(f.read_text()) if f.exists() else None


def between(d: pd.DataFrame, a: int, b: int) -> pd.DataFrame:
    return d[d["day"].dt.year.between(a, b)]


# ---- steps -------------------------------------------------------------------------------------------------------------------

def weights(r: Run) -> None:
    c = r.closes()
    out = {}
    for ix in INDEXES:
        t = iw.tracking(ix, c, r.bars(ix)["close"])
        out[ix] = {"lists": [d.date().isoformat() for d in iw.lists(ix).index], "carried_forward": iw.accuracy(ix, c),
                   "tracking": {int(y): {k: float(v) for k, v in row.items()} for y, row in t.iterrows()}}
    r.save("weights", out)


def results(r: Run) -> None:
    c, vix, dates = r.closes(), r.vix(), rn.dates()
    out = {}
    for ix in INDEXES:
        b = r.bars(ix).loc["2014":]
        ld = rn.load(iw.daily(ix, c.reindex(b.index).ffill(limit=5)), dates)
        n = rn.nights(b, vix)
        out[ix] = {f"{th:.0%}|{a}-{z}": rn.study(n, ld, th, f"{a}-01-01", f"{z}-12-31")
                   for th in (0.05, 0.12, 0.20) for a, z in ((2018, 2023), (2024, 2026), (2018, 2026))}
    r.save("results", out)


def panel(r: Run) -> None:
    p = sf.panel(*r.stocks())
    r.save("panel", p)
    log(f"panel: {len(p):,} rows, {p['symbol'].nunique()} stocks, {len(sf.inputs(p))} inputs")


def forecast(r: Run) -> None:
    p = r.table("panel")
    q = sf.walk_forward(p, sf.inputs(p), 2012, int(p["day"].dt.year.max()), log=log)
    p = p.join(q)
    p = p[p["p_up"].notna()].merge(sf.trades(r.stocks()[0]), on=["day", "symbol"], how="left")
    r.save("scored", p)


def image(r: Run) -> None:
    seeds, rows, epochs = r.image
    from optionselling import chart_image as ci
    import torch
    st = r.stocks()[0]
    b = ci.Bars.of(st)
    p = r.table("panel")[["day", "symbol", "y_up", "y_dn"]]
    first = p["symbol"].map({s: b.at[(s, d.index[0].to_datetime64().astype("datetime64[D]"))] for s, d in st.items()})
    p = p[(b.rows(p) - first) >= ci.BARS]
    k = p[p["y_up"].notna()]
    tr = k[k["day"] < "2021-12-15"]
    va = k[(k["day"] >= "2022-01-01") & (k["day"] < "2023-12-15")]
    te = p[p["day"] >= "2024-01-01"]
    outs = []
    for s in range(seeds):
        m, v = ci.fit(b, tr.sample(min(rows, len(tr)), random_state=s), va.sample(min(12_000, len(va)), random_state=1), seed=s,
                      epochs=epochs, log=log)
        torch.save(m.state_dict(), r.cache / f"image_seed{s}.pt")
        outs.append(ci.predict(m, b, b.rows(te)))
        log(f"image seed {s}: valid {v:.5f}")
    r.save("image", pd.DataFrame(np.mean(outs, axis=0), index=te.index, columns=["i_up", "i_dn"]).join(te[["day", "symbol"]]))


def filing_tags(r: Run) -> None:
    """Do the filing tags add anything? The same yearly forecasts with them, without them, and with each day's filings
    swapped between stocks. Kept only if in-day AUC gains on 2024 and still does on 2025, beyond the swapped run."""
    from optionselling import filings as fl

    folder = r.chart / "filings"
    if not any(folder.glob("*.csv")):
        return log(f"filings: nothing in {folder}, skipped (run tools/fetch_filings.py from India first)")
    filed = fl.load(folder)
    p = r.table("panel")
    p = p[p["day"] >= filed["ts"].min().normalize()]
    x = fl.features(p, filed)
    swapped = x.copy()
    rng, take = np.random.default_rng(3), np.arange(len(p))
    for ix in p.groupby("day").indices.values():
        take[ix] = rng.permutation(ix)
    swapped[:] = x.to_numpy()[take]
    feats, last = sf.inputs(p), int(p["day"].dt.year.max())
    out = {"filings": len(filed), "tags": filed["tag"].value_counts().to_dict(), "scores": {}}
    for name, extra in (("without", None), ("with", x), ("swapped", swapped)):
        q = p if extra is None else p.join(extra)
        f = sf.walk_forward(q, feats + ([] if extra is None else list(x.columns)), 2020, last, ("p_up", "p_dn"), log=lambda m: None)
        d = p.join(f)
        out["scores"][name] = {side: {n: sf.day_scores(between(d, a, b), f"p_{side}", f"y_{side}", LIST_K)
                                      for n, (a, b) in {"2020-23": (2020, 2023), **{k: v for k, v in PERIODS.items() if k != "2014-23"}}.items()}
                               for side in ("up", "dn")}
        log(f"filings: {name}")
    s = out["scores"]
    out["keep"] = {side: all(s["with"][side][y]["auc_in_day"] > max(s["without"][side][y]["auc_in_day"], s["swapped"][side][y]["auc_in_day"])
                             for y in ("2024", "2025")) for side in ("up", "dn")}
    r.save("filings", out)
    log(f"filing tags kept: {out['keep']}")


def picker(r: Run) -> None:
    c = pr.candidates(r.table("scored"))
    last = int(c["day"].dt.year.max())
    c["s_v1"] = pr.walk_forward(c, pr.features(), last=last)
    c["s_v1_no_forecast"] = pr.walk_forward(c, pr.features(False), last=last)
    c["s_v0"] = c["v0_side_score"]
    c["s_volume_spike"] = (c["vol_ratio"] * np.where(c["v0_side_score"] > 0, 1, -1)).where(c["v0_side_score"] != 0)
    c["s_random"] = np.random.default_rng(1).random(len(c))
    r.save("candidates", c)


def rollup(r: Run) -> None:
    p, c, dates = r.table("scored"), r.closes(), rn.dates()
    bars, roll = {}, {}
    for ix in INDEXES:
        w = iw.daily(ix, c)
        bars[ix], roll[ix] = r.bars(ix), ru.columns(p, w, rn.load(w, dates))
    d = ru.dataset(bars, r.vix(), roll)
    r.save("index_days", d)
    for name, extra, shuffle in (("rollup_without", (), None), ("rollup_with", ru.COLUMNS, None), ("rollup_luck", ru.COLUMNS, 1)):
        r.save(name, ru.compare(d, extra, last=int(d["day"].dt.year.max()), shuffle_extra=shuffle))
        log(name)


# ---- evidence and reviews ----------------------------------------------------------------------------------------------------

def list_trades(p: pd.DataFrame, side: str, score: pd.Series, k: int = LIST_K) -> pd.DataFrame:
    """The standard trade on the day's `k` most confident stocks of one list, 2024 on."""
    d = p.assign(score=score)[lambda x: x[f"r_{side}"].notna() & (x["day"] >= CHOOSE[0])]
    d = d[d.groupby("day")["score"].rank(ascending=False, method="first") <= k]
    return pd.DataFrame({"day": d["day"], "symbol": d["symbol"], "gross_r": d[f"r_{side}"], "cost_r": d["cost_r"],
                         "r": d[f"r_{side}"] - d["cost_r"], "side": 1 if side == "up" else -1})


def net(t: pd.DataFrame, a: str, b: str) -> float:
    return float(t.loc[t["day"].between(a, b), "r"].sum() * sf.RS_PER_R)


def late(p: pd.DataFrame, cols: list[str]) -> pd.DataFrame:
    """The panel with every input taken from the stock's session before."""
    p = p.sort_values(["symbol", "day"])
    q = p.copy()
    q[cols] = p.groupby("symbol")[cols].shift(1)
    return q[q[cols[0]].notna()].sort_index()


def evidence_lists(r: Run) -> None:
    p = r.table("scored")
    pan = r.table("panel")
    feats = sf.inputs(pan)
    last = int(p["day"].dt.year.max())
    heads = ("p_up", "p_dn")
    ev = r.read("evidence_lists") or {"up": {}, "down": {}}
    key = p.set_index(["day", "symbol"]).index

    def lists_from(q: pd.DataFrame, src: pd.DataFrame) -> dict[str, float]:
        s = src[["day", "symbol"]].join(q, how="inner").set_index(["day", "symbol"])
        s = s.reindex(key)
        return {side: net(list_trades(p, side, pd.Series(s[h].to_numpy(), index=p.index)), *TEST)
                for side, h in (("up", "p_up"), ("dn", "p_dn"))}

    def put(kind: str, v: dict[str, float]) -> None:
        for side, name in (("up", "up"), ("dn", "down")):
            ev[name].setdefault(kind, []).append(v[side])
        r.save("evidence_lists", ev)

    while len(ev["up"].get("shifted", [])) < 1:
        put("shifted", lists_from(sf.walk_forward(late(pan, feats), feats, 2024, last, heads, log=lambda m: None), pan))
        log("lists: inputs a day late")
    while len(ev["up"].get("seeds", [])) < SEEDS - 1:
        s = len(ev["up"].get("seeds", [])) + 1
        put("seeds", lists_from(sf.walk_forward(pan, feats, 2024, last, heads, seed=s, log=lambda m: None), pan))
        log(f"lists: seed {s}")
    while len(ev["up"].get("shuffled", [])) < SHUFFLES:
        s = len(ev["up"].get("shuffled", [])) + 1
        put("shuffled", lists_from(sf.walk_forward(pan, feats, 2024, last, heads, seed=s, log=lambda m: None, shuffle=True), pan))
        log(f"lists: shuffled {s}")


def evidence_picker(r: Run) -> None:
    p, c = r.table("scored"), r.table("candidates")
    last = int(p["day"].dt.year.max())
    pk = r.read("evidence_picker") or {}
    pf = pr.features()
    if "shifted" not in pk:
        cols = [k for k in p.columns if k.startswith("f_")] + list(sf.HEADS) + ["atr_prev", "close", "normal_day", "turnover20"]
        cl = pr.candidates(late(p, cols))
        pk["shifted"] = [net(pr.top(cl, pr.walk_forward(cl, pf, 2024, last), PICK_K), *TEST)]
        r.save("evidence_picker", pk)
        log("picker: inputs a day late")
    while len(pk.get("seeds", [])) < SEEDS - 1:
        s = len(pk.get("seeds", [])) + 1
        pk.setdefault("seeds", []).append(net(pr.top(c, pr.walk_forward(c, pf, 2024, last, seed=100 + s), PICK_K), *TEST))
        r.save("evidence_picker", pk)
    while len(pk.get("shuffled", [])) < SHUFFLES:
        s = len(pk.get("shuffled", [])) + 1
        rng = np.random.default_rng(s)
        x = c.copy()
        take = np.arange(len(x))
        for ix in x.groupby("day").indices.values():
            take[ix] = rng.permutation(ix)
        x["r"] = c["r"].to_numpy()[take]
        pk.setdefault("shuffled", []).append(net(pr.top(c, pr.walk_forward(x, pf, 2024, last, seed=s), PICK_K), *TEST))
        r.save("evidence_picker", pk)
        log(f"picker: shuffled {s}")


def as_result(name: str, t: pd.DataFrame, evid: dict, nearby: list[float], tuned: int, notes: list[str], bars: dict) -> dict:
    base = net(t, *TEST)
    nxt = {s: d.index for s, d in bars.items()}
    trades = []
    for x in t.itertuples():
        i = nxt[x.symbol].searchsorted(x.day)
        entry = nxt[x.symbol][min(i + 1, len(nxt[x.symbol]) - 1)]
        cost = x.cost_r * sf.RS_PER_R
        trades.append({"day": x.day.date().isoformat(), "net": x.r * sf.RS_PER_R, "costs": cost, "slippage": cost / 2, "side": x.side,
                       "signal_ts": x.day.strftime("%Y-%m-%dT15:30"), "entry_ts": entry.strftime("%Y-%m-%dT09:15"), "overnight": True})
    return {"name": name, "capital": CAPITAL, "acceptable_fall": ACCEPTABLE,
            "acceptable_fall_note": "stand-in from step 1 (the 10% pause of 2.5 lakh) until the owner sets it",
            "periods": {"choose": list(CHOOSE), "test": list(TEST)}, "trades": trades,
            "evidence": {"settings_tuned": tuned, "tries": tuned,
                         "seeds": {"results": [base] + evid["seeds"], "base": base},
                         "shuffled": {"base": base, "results": evid["shuffled"]},
                         "shifted": {"base": base, "shifted": evid["shifted"][0]},
                         "nearby": {"base": base, "results": nearby}},
            "notes": notes + [f"Each trade risks {reviewer.rs(sf.RS_PER_R)} at its stop: in at the next open, stop 1 ATR, target 2 ATRs, out "
                              "after 5 sessions, 0.1% costs both ways, gaps through the stop filled at the open.",
                              "Priced on the stock itself, not on its option: no stock option quotes are recorded yet.",
                              "The stock list is today's F&O list, which leans towards survivors."]}


def review(r: Run) -> None:
    p, c, ev, st = r.table("scored"), r.table("candidates"), {**r.read("evidence_lists"), "picker": r.read("evidence_picker")}, r.stocks()[0]
    OUT.mkdir(parents=True, exist_ok=True)
    verdicts = {}
    for side, name, h in (("up", "up", "p_up"), ("dn", "down", "p_dn")):
        t = list_trades(p, side, p[h])
        nb = [net(list_trades(p, side, p[h], k), *TEST) * LIST_K / k for k in (5, 20)]
        rv = reviewer.review(as_result(f"{name} breakout list: the standard trade on its top {LIST_K} a day", t, ev[name], nb, 1,
                                       ["The list is a forecast; this is what blindly trading its top names would have made."], st))
        reviewer.write(rv, OUT / f"list_{name}_review")
        verdicts[f"list_{name}"] = rv
    t = pr.top(c[c["day"] >= CHOOSE[0]], c["s_v1"], PICK_K)
    nb = [net(pr.top(c[c["day"] >= CHOOSE[0]], c["s_v1"], k), *TEST) * PICK_K / k for k in (3, 10)]
    rv = reviewer.review(as_result(f"picker version 1 (learned ranking on the forecasts): top {PICK_K} a day", t, ev["picker"], nb, 2,
                                   ["Two rankings were trained, with and without the forecasts."], st))
    reviewer.write(rv, OUT / "picker_v1_review")
    verdicts["picker_v1"] = rv
    r.save("verdicts", {k: {"verdict": v["verdict"], "counts": v["counts"],
                            "failed": [x["name"] for x in v["checks"] if x["status"] == "fail"]} for k, v in verdicts.items()})
    log(", ".join(f"{k}: {v['verdict']}" for k, v in verdicts.items()))


def index_book(r: Run) -> None:
    """The roll-up judged as the repo judges every index risk model (tools/run_chart_model.py): how much its forecasts
    save when they pick which short ranges to skip, beyond as many random skips. And the results-night rule: what
    halving Bank Nifty's overnight range saves on heavy nights."""
    sys.path.insert(0, str(ROOT / "tools"))
    import run_chart_model as rc
    from optionselling import chart_model as cm

    d = r.table("index_days")
    names = cm.output_names()
    pred = {k: r.table(k) for k in ("rollup_without", "rollup_with", "rollup_luck")}
    ix = pred["rollup_with"].index
    e = d.loc[ix]
    x = [c for c in d.columns if c.startswith("x_")]
    ev = cm.Dataset(np.zeros((len(e), 1, 1), np.float32), e[x].to_numpy(np.float32), e[cm.TARGET_COLS].to_numpy(np.float32),
                    e["market"].to_numpy(str), e["day"].to_numpy().astype("datetime64[D]"),
                    {"long": e["r_long"].to_numpy(), "short": e["r_short"].to_numpy()}, x)
    early = ev.day <= np.datetime64("2023-12-21")
    books, out = {"trend": rc.trend_book(ev), "short_vol": rc.short_vol_book(ev, rc.range_credit(ev, early))}, {}
    loss = {k: ru.day_losses(d, p) for k, p in pred.items()}
    yr = e["day"].dt.year
    for k in pred:
        skill = 1 - loss[k]
        out[k] = {"skill": {n: {t: float(v) for t, v in skill[yr.between(a, b)].mean().items()} | {"mean": float(skill[yr.between(a, b)].mean().mean())}
                            for n, (a, b) in (("2017-23", (2017, 2023)), ("2024", (2024, 2024)), ("2025", (2025, 2025)), ("2026", (2026, 2026)))},
                  "filter": {n: {"share": f["share"], **{p: v for p, v in f["lift"].items()}, "test": f["test_lift"]}
                             for n, bk in books.items() for f in [rc.filter_result(ev, bk, pred[k][names].to_numpy())]}}
    gain = (loss["rollup_without"] - loss["rollup_with"]).mean(axis=1)[yr >= 2025]
    day_gain = gain.groupby(e.loc[gain.index, "day"]).mean().dropna().to_numpy()
    rng = np.random.default_rng(4)
    blocks = day_gain[: len(day_gain) // 5 * 5].reshape(-1, 5).mean(axis=1)
    sims = blocks[rng.integers(0, len(blocks), (5000, len(blocks)))].mean(axis=1)
    out["gain_2025_26"] = {"mean": float(day_gain.mean()), "low": float(np.quantile(sims, 0.05)), "high": float(np.quantile(sims, 0.95))}
    for n, bk in books.items():
        f = rc.filter_result(ev, bk, pred["rollup_with"][names].to_numpy())
        ok = f["skip"] & bk["ok"] & (ev.day >= np.datetime64(CHOOSE[0]))
        t = [{"day": str(ev.day[i]), "net": float(bk["excess"][i])} for i in np.flatnonzero(ok)]
        sc = bk["score"](pred["rollup_with"][names].to_numpy())
        near = [rc.lift(ev, bk, rc.skipped(ev, sc, rc.thresholds(ev, sc, bk, s)), TEST) for s in rc.SKIP_SHARES
                if s != f["share"] and abs(s - f["share"]) < 0.11]
        base = out["rollup_without"]["filter"][n]["test"]
        rv = reviewer.review({
            "name": f"index roll-up in the index risk model, as a filter on the {n} book", "capital": CAPITAL, "acceptable_fall": ACCEPTABLE,
            "acceptable_fall_note": "stand-in from step 1 (the 10% pause of 2.5 lakh) until the owner sets it",
            "periods": {"choose": list(CHOOSE), "test": list(TEST)}, "trades": t,
            "evidence": {"settings_tuned": 1, "tries": len(rc.SKIP_SHARES), "nearby": {"base": f["test_lift"], "results": near},
                         "lead": {"kept": f["test_lift"] > base, "note": f"With the roll-up {reviewer.rs(f['test_lift'])} saved in 2025-26, the same "
                                  f"model without it {reviewer.rs(base)}, with the roll-up columns shuffled {reviewer.rs(out['rollup_luck']['filter'][n]['test'])}."}},
            "notes": ["Each 'trade' is a day the filter skipped; its result is what the skip saved beyond a random skip.",
                      "A proxy on the index itself, with no option legs: the fill checks do not apply."]})
        reviewer.write(rv, OUT / f"rollup_{n}_review")
        out[f"verdict_{n}"] = rv["verdict"]
    r.save("rollup", out)

    # results nights: a short overnight range on Bank Nifty, fair on ordinary nights, halved when 20% of the weight reports
    c, dates = r.closes(), rn.dates()
    b = r.bars("banknifty").loc["2014":]
    n = rn.nights(b, r.vix())
    n["load"] = rn.load(iw.daily("banknifty", c.reindex(b.index).ffill(limit=5)), dates)
    n = n.loc["2018":].dropna(subset=["abs_gap"])
    quiet = n[n["load"] == 0]
    fair = quiet.groupby(quiet["days_shut"] > 1)["abs_gap"].mean()
    n["saved"] = 0.5 * (n["abs_gap"] - (n["days_shut"] > 1).map(fair)) * sf.RS_PER_R

    def saved(th: float, a: str) -> float:
        return float(n.loc[(n["load"] >= th) & (n.index >= a), "saved"].sum())

    rng, luck = np.random.default_rng(9), []
    late_n = n[n.index >= "2024"]
    k = int((late_n["load"] >= 0.2).sum())
    for _ in range(200):
        luck.append(float(late_n["saved"].to_numpy()[rng.choice(len(late_n), k, replace=False)].sum()))
    base = saved(0.2, "2024")
    rv = reviewer.review({
        "name": "results nights: half size on Bank Nifty's overnight trades when 20% of its weight reports", "capital": CAPITAL,
        "acceptable_fall": ACCEPTABLE, "acceptable_fall_note": "stand-in from step 1 until the owner sets it",
        "periods": {"choose": ["2018-01-01", "2023-12-31"], "test": ["2024-01-01", "2026-12-31"]},
        "trades": [{"day": t.date().isoformat(), "net": float(v)} for t, v in n.loc[n["load"] >= 0.2, "saved"].items()],
        "evidence": {"settings_tuned": 1, "nearby": {"base": base, "results": [saved(0.12, "2024"), saved(0.28, "2024")]},
                     "shuffled": {"base": base, "results": luck}},
        "notes": ["Each 'trade' is a heavy results night; its result is what half size saved on a short range that is fairly priced on "
                  "ordinary nights (Rs 2,500 for one expected daily move).", "A proxy on the index, with no option legs."]})
    reviewer.write(rv, OUT / "results_night_review")
    r.save("results_review", {"verdict": rv["verdict"], "failed": [x["name"] for x in rv["checks"] if x["status"] == "fail"],
                              "saved_2018_23": saved(0.2, "2018") - base, "saved_2024_26": base})
    log(f"roll-up: {out['verdict_trend']} / {out['verdict_short_vol']}; results nights: {rv['verdict']}")


def baselines(p: pd.DataFrame) -> dict[str, dict[str, pd.Series]]:
    """Plain rules for the same two lists: a 20-day break on volume, 20-day momentum, a volume spike, a quiet spell."""
    v = np.clip((np.exp(p["f_volx"]) - 1) / 2, 0, 1)
    up = (p["f_hi20"] > 0) * (1 + v) + (p["f_hi55"] > 0) * 0.5 + p["f_cloc"] * 0.1
    dn = (p["f_lo20"] < 0) * (1 + v) + (p["f_lo55"] < 0) * 0.5 + (1 - p["f_cloc"]) * 0.1
    return {"up": {"breakout on volume": up, "momentum": p["f_rk_ret20"], "volume spike": p["f_volx"], "quiet spell": -p["f_rk_vol20_250"]},
            "dn": {"breakdown on volume": dn, "momentum": -p["f_rk_ret20"], "volume spike": p["f_volx"], "quiet spell": -p["f_rk_vol20_250"]}}


def scores(p: pd.DataFrame, s: pd.Series, side: str) -> dict:
    other = "dn" if side == "up" else "up"
    d = p.assign(score=s)
    out = {}
    for n, (a, b) in PERIODS.items():
        x = between(d, a, b)
        out[n] = sf.day_scores(x, "score", f"y_{side}", LIST_K, f"y_{other}")
        t = x[x[f"r_{side}"].notna()]
        top = t[t.groupby("day")["score"].rank(ascending=False, method="first") <= LIST_K]
        out[n]["trade_r"] = float((top[f"r_{side}"] - top["cost_r"]).mean())
        out[n]["trade_r_any_stock"] = float((t[f"r_{side}"] - t["cost_r"]).mean())
    return out


def report(r: Run) -> None:
    p, c = r.table("scored"), r.table("candidates")
    out = {"rows": len(p), "stocks": int(p["symbol"].nunique()), "first": str(p["day"].min().date()), "last": str(p["day"].max().date()),
           "big_normal_days": sf.BIG, "horizon": sf.HORIZON, "lists": {}}
    base = baselines(p)
    for side, h in (("up", "p_up"), ("dn", "p_dn")):
        out["lists"][side] = {"forecaster": scores(p, p[h], side), **{k: scores(p, v, side) for k, v in base[side].items()},
                              "calibration_2024_26": sf.calibration(p[p["day"] >= "2024"], h, f"y_{side}")}
    ic = p.dropna(subset=["ret1", "t_own1"]).groupby("day")[["ret1", "t_own1"]].apply(lambda x: x["ret1"].corr(x["t_own1"], method="spearman"))
    out["next_day_rank_correlation"] = {n: float(ic[(ic.index.year >= a) & (ic.index.year <= b)].mean()) for n, (a, b) in PERIODS.items()}
    if (r.cache / "image.parquet").exists():
        im = r.table("image")
        d = p[p["day"] >= "2024"].merge(im, on=["day", "symbol"])
        lo = lambda x: np.log(np.clip(x, 1e-4, 1 - 1e-4) / (1 - np.clip(x, 1e-4, 1 - 1e-4)))  # noqa: E731
        out["image"] = {side: {n: {str(y): sf.day_scores(between(d.assign(score=s), y, y), "score", f"y_{side}", LIST_K) for y in (2024, 2025, 2026)}
                               for n, s in (("trees", d[f"p_{side}"]), ("image", d[f"i_{side}"]),
                                            ("trees and image", lo(d[f"p_{side}"]) + 0.5 * lo(d[f"i_{side}"])))} for side in ("up", "dn")}
    c = c[c["day"].dt.year >= 2017]
    out["picker"] = {}
    for k in ("s_v1", "s_v1_no_forecast", "s_v0", "s_volume_spike", "s_random"):
        t = pr.top(c, c[k], PICK_K)
        g = t.groupby(t["day"].dt.year)["r"]
        out["picker"][k[2:]] = {"by_year": {int(y): float(v) for y, v in g.mean().items()}, "all": float(t["r"].mean()), "trades": len(t),
                                "won_2025_26": float((t.loc[t["day"] >= "2025", "r"] > 0).mean()), "r_2025_26": float(t.loc[t["day"] >= "2025", "r"].mean())}
    for k in ("weights", "results", "filings", "rollup", "results_review", "verdicts", "evidence_lists", "evidence_picker"):
        out[k] = r.read(k)
    OUT.mkdir(parents=True, exist_ok=True)
    (OUT / "summary.json").write_text(json.dumps(out, indent=1, default=float))


STEPS = {"weights": weights, "results": results, "panel": panel, "forecast": forecast, "image": image, "filings": filing_tags, "picker": picker,
         "rollup": rollup, "evidence_lists": evidence_lists, "evidence_picker": evidence_picker, "review": review, "index_book": index_book, "report": report}


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--chart-dir", type=Path, default=md.DEFAULT_DIR)
    ap.add_argument("--cache", type=Path, default=ROOT / "data" / "lab" / "stocks")
    ap.add_argument("--steps", default=",".join(STEPS))
    ap.add_argument("--image-seeds", type=int, default=2)
    ap.add_argument("--image-rows", type=int, default=90_000, help="pictures a network trains on (the full set is about 450,000)")
    ap.add_argument("--image-epochs", type=int, default=6)
    a = ap.parse_args(argv)
    r = Run(a.chart_dir, a.cache, (a.image_seeds, a.image_rows, a.image_epochs))
    for s in a.steps.split(","):
        t = time.time()
        STEPS[s](r)
        log(f"{s}: {time.time() - t:.0f} s")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
