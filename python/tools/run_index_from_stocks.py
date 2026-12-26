"""Test the stock-led index forecast (optionselling/index_from_stocks.py) by walking forward in time.

    python tools/run_index_from_stocks.py --chart-dir DIR --bars daily  --out DIR
    python tools/run_index_from_stocks.py --chart-dir DIR --bars hourly --out DIR
    python tools/run_index_from_stocks.py --chart-dir DIR --bars 5min --minute-dir DIR --out DIR   (laptop: broker minutes)

--minute-dir holds one Parquet file of 1-minute candles per stock, SYMBOL_1m.parquet (or SYMBOL.parquet), with ts (IST),
open, high, low, close, volume, and nifty_1m.parquet, banknifty_1m.parquet. Those prices are the broker's: they stay on
the laptop. What this writes (--out) is scores and forecasts of moves, never prices: scores.json, and preds.npz for `trade`.

Each test year's models (each half-year's, on broker minutes: 20251 is January to June 2025) are fitted on the sessions before it only. --models picks the families, --seeds the random
starts, --years the test years, --smoke a two-minute check of the whole path.
"""
from __future__ import annotations

import argparse
import json
import sys
import time
from pathlib import Path

import numpy as np
import pandas as pd

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from optionselling import index_from_stocks as fs  # noqa: E402
from optionselling import index_weights as iw  # noqa: E402
from optionselling import market_data as md  # noqa: E402
from optionselling import stock_forecaster as sf  # noqa: E402

INDICES = ("nifty", "banknifty")
SPANS = {"daily": (1, 2, 5, 10, 20, 60, 120), "hourly": (1, 2, 3, 7, 14, 35, 140), "5min": (1, 2, 3, 6, 12, 24, 75, 375),
         "1min": (1, 2, 3, 5, 10, 15, 30, 60, 375)}
HORIZONS = {"daily": ["next1", "next2", "next5"], "hourly": ["1", "2", "3", "close", "next"], "5min": ["1", "3", "6", "12", "close", "next"],
            "1min": ["1", "2", "3", "5"]}
MODELS = ("sum_so_far", "ridge", "trees", "crowd", "old_target", "stock_trees", "stock_trees_luck", "net", "net_attention")


def log(m: str) -> None:
    print(time.strftime("%H:%M:%S"), m, flush=True)


def members(root: Path) -> list[str]:
    days = pd.bdate_range("2012-01-01", pd.Timestamp.today().normalize())
    s = set()
    for ix in INDICES:
        m = iw.members(ix, days)
        s |= set(m.columns[m.any()])
    return sorted(s)


def daily_closes(root: Path) -> tuple[dict, pd.DataFrame, pd.Series]:
    st, _, vix = sf.load(root)
    return st, pd.DataFrame({s: d["close"] for s, d in st.items()}).sort_index(), vix


def _sectors(syms: list[str]) -> np.ndarray:
    m = sf.sectors()
    names = [m.get(s, "?" + s) for s in syms]
    return pd.factorize(np.array(names))[0]


def _panel(frames: dict[str, pd.DataFrame], cols: list[str], index: pd.DatetimeIndex, field: str) -> np.ndarray:
    return np.column_stack([frames[k][field].reindex(index).to_numpy(np.float32) if k in frames else np.full(len(index), np.nan, np.float32)
                            for k in cols])


def _weights(syms, days: pd.DatetimeIndex, closes: pd.DataFrame, lag: int) -> np.ndarray:
    """(days, S, I): `lag` sessions old, from lists already published on that day."""
    out = np.zeros((len(days), len(syms), len(INDICES)), np.float32)
    for i, ix in enumerate(INDICES):
        w = iw.daily(ix, closes, live=True).reindex(columns=syms).fillna(0.0)
        full = w.index.union(days)
        w = w.reindex(full).ffill(limit=5).shift(lag).reindex(days).fillna(0.0)
        out[:, :, i] = w.div(w.sum(axis=1).replace(0, np.nan), axis=0).fillna(0).to_numpy(np.float32)
    return out


def cube_daily(root: Path, first: str) -> fs.Cube:
    st, closes, vix = daily_closes(root)
    syms = [s for s in members(root) if s in st]
    ix = {k: md.clean_daily(md.read_bars(root, k)) for k in INDICES}
    days = ix["nifty"].loc[first:].index
    fr = {**{s: st[s] for s in syms}, **ix}
    cols = syms + list(INDICES)
    a = {k: _panel(fr, cols, days, k) for k in ("open", "high", "low", "close", "volume")}
    for k in ("open", "high", "low"):
        a[k] = np.where(np.isfinite(a[k]), a[k], a["close"])
    vx = vix.reindex(days.union(vix.index)).ffill(limit=5).reindex(days).to_numpy(np.float32)
    n = len(days)
    return fs.Cube(days.to_numpy(), np.arange(n), np.zeros(n, int), syms, list(INDICES), a["open"], a["high"], a["low"], a["close"], a["volume"],
                   a["close"], _weights(syms, days, closes, 0), vx, _sectors(syms), daily=True)


def cube_intraday(root: Path, minute_dir: Path | None, bars: str, first: str) -> fs.Cube:
    """Hourly (public bars, first minute dropped into the next bar's open as the entry price) or resampled broker minutes."""
    _, closes, _ = daily_closes(root)
    syms, fr, entry = members(root), {}, {}
    if bars == "hourly":
        for k in syms + list(INDICES):
            key = k if k in INDICES else md_key(root, k)
            p = md.bars_path(root, key, "hourly") if key else None
            if p is None or not p.exists():
                continue
            d = md.read_bars(root, key, "hourly")
            d.index = d.index.tz_convert("Asia/Kolkata").tz_localize(None)
            t = d.index.time
            d = d[(t >= pd.Timestamp("09:15").time()) & (t < pd.Timestamp("15:30").time())]
            fr[k] = d[d["close"] > 0].loc[first:]
        grid = fr["nifty"].index
    else:
        step = int(bars.replace("min", ""))
        for k in syms + list(INDICES):
            p = next((q for q in (minute_dir / f"{k}_1m.parquet", minute_dir / f"{k}.parquet") if q.exists()), None)
            if p is None:
                continue
            d = pd.read_parquet(p, columns=["ts", "open", "high", "low", "close", "volume"])
            ts = pd.to_datetime(d["ts"])
            d.index = pd.DatetimeIndex(ts.dt.tz_convert("Asia/Kolkata").dt.tz_localize(None) if ts.dt.tz is not None else ts).floor("min")
            d = d[~d.index.duplicated()].sort_index().drop(columns="ts").astype(np.float32).loc[first:]
            mn = d.index.hour * 60 + d.index.minute - 555
            d = d[(mn >= 0) & (mn < 375) & (d["close"] > 0)]
            mn = d.index.hour * 60 + d.index.minute - 555
            lab = d.index.normalize() + pd.to_timedelta(555 + (mn // step) * step, unit="m")
            g = d.groupby(lab)
            fr[k] = pd.DataFrame({"open": g["open"].first(), "high": g["high"].max(), "low": g["low"].min(), "close": g["close"].last(), "volume": g["volume"].sum()})
            # the price one minute after the bar ends: the first minute of the next bar
            e = d["close"][mn % step == 0]
            e.index = e.index - pd.Timedelta(minutes=step)
            entry[k] = e
        grid = fr["nifty"].index
    n_day = pd.Series(1, index=grid).groupby(grid.normalize()).size()
    full = int(n_day.mode().iloc[0])
    keep = n_day.index[n_day >= 0.9 * full]                # Muhurat and broken days out
    grid = grid[grid.normalize().isin(keep)]
    syms = [s for s in syms if s in fr and len(fr[s]) > 20 * full]
    cols = syms + list(INDICES)
    a = {k: _panel(fr, cols, grid, k) for k in ("open", "high", "low", "close", "volume")}
    day = pd.factorize(grid.normalize())[0]
    slot = pd.Series(1, index=grid).groupby(day).cumsum().to_numpy() - 1
    last = np.r_[day[1:] != day[:-1], True]
    if entry:
        en = np.column_stack([entry[k].reindex(grid).to_numpy(np.float32) for k in cols])
        en = np.where(last[:, None] | ~np.isfinite(en), a["close"], en)
    else:
        en = np.vstack([a["open"][1:], a["close"][-1:]])
        en = np.where(last[:, None] | ~np.isfinite(en), a["close"], en)
    vix = md.read_bars(root, "india_vix")["close"]
    days = pd.DatetimeIndex(keep)
    vd = vix.reindex(vix.index.union(days)).ffill(limit=5).shift(1).reindex(days).to_numpy(np.float32)
    w = _weights(syms, days, closes, 1)
    return fs.Cube(grid.to_numpy(), day, slot, syms, list(INDICES), a["open"], a["high"], a["low"], a["close"], a["volume"], en, w[day], vd[day],
                   _sectors(syms))


_KEYS: dict[str, str] = {}


def md_key(root: Path, sym: str) -> str | None:
    if not _KEYS:
        for r in md.read_markets(root):
            if r["kind"] == "fo_stock":
                _KEYS[r["symbol"].replace(".NS", "")] = r["key"]
    return _KEYS.get(sym)


def ceiling(d: fs.Data) -> dict:
    """What the adding up can do at best: the stocks' REAL next moves rolled up against the index's, and the first version's
    target (the shared move taken out) treated the same way."""
    S, out = d.cu.n_s, {}
    z = d.y[:, :S] / d.s[:, :S]
    z = np.where(fs.usable(d)[:, :, None], z, np.nan)
    old = z - np.nanmean(z, axis=1, keepdims=True)
    for name, q in (("real stock moves", z), ("old target", old)):
        r = fs.roll_up(d, q)
        out[name] = {f"{ix}|{h}": fs.score(d.cu.day, r[:, i, j], d.y[:, S + i, j], d.s[:, S + i, j], boots=50)
                     for i, ix in enumerate(d.cu.indices) for j, h in enumerate(d.horizons)}
    return out


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--chart-dir", type=Path, required=True)
    ap.add_argument("--minute-dir", type=Path)
    ap.add_argument("--bars", default="daily", choices=list(SPANS))
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--years", default="")
    ap.add_argument("--models", default=",".join(MODELS))
    ap.add_argument("--seeds", type=int, default=3)
    ap.add_argument("--seq", type=int, default=0)
    ap.add_argument("--epochs", type=int, default=8)
    ap.add_argument("--batch", type=int, default=256)
    ap.add_argument("--steps", type=int, default=0, help="gradient steps an epoch (0: one pass over the data)")
    ap.add_argument("--first", default="2009-01-01")
    ap.add_argument("--train-years", type=int, default=0, help="fit on this many years before each test year only (0: all)")
    ap.add_argument("--smoke", action="store_true")
    ap.add_argument("--list", action="store_true", help="print every past and present member's NSE symbol and stop")
    a = ap.parse_args(argv)
    if a.list:
        print(" ".join(members(a.chart_dir)))
        return 0
    a.out.mkdir(parents=True, exist_ok=True)
    cu = cube_daily(a.chart_dir, a.first) if a.bars == "daily" else cube_intraday(a.chart_dir, a.minute_dir, a.bars, a.first)
    log(f"{a.bars}: {len(cu.ts):,} bars, {len(np.unique(cu.day)):,} sessions {pd.Timestamp(cu.ts[0]).date()} to {pd.Timestamp(cu.ts[-1]).date()}, {cu.n_s} stocks")
    d = fs.build(cu, HORIZONS[a.bars], SPANS[a.bars])
    S = cu.n_s
    log(f"inputs {d.x.shape}, {d.x.nbytes / 1e9:.1f} GB")
    year = pd.DatetimeIndex(cu.ts).year.to_numpy()
    allv = np.unique(year)
    if a.bars not in ("daily", "hourly"):          # the broker keeps about two and a half years of minutes: refit every half-year
        year = year * 10 + (pd.DatetimeIndex(cu.ts).month.to_numpy() > 6) + 1
        allv = np.unique(year)
    years = [int(y) for y in a.years.split(",")] if a.years else [int(y) for y in allv[allv >= {"daily": 2018, "hourly": 2025}.get(a.bars, 99999)]]
    seq = a.seq or {"daily": 40, "hourly": 28, "5min": 48, "1min": 45}[a.bars]
    # moments when stocks holding 80% of Nifty's weight have prices and 20 sessions of history (the index's own prices can start years earlier)
    ready = np.isfinite(d.x[:, S, d.names.index("sig")]) & ((cu.w[:, :, 0] * fs.usable(d)).sum(1) > 0.8) & (np.arange(len(cu.ts)) >= seq)
    log(f"usable moments {ready.sum():,}, from {pd.Timestamp(cu.ts[np.argmax(ready)]).date()}")
    if not years:                 # broker minutes: test every half-year with at least about 100 usable sessions before it
        years = [int(y) for y in allv if len(np.unique(cu.day[ready & (year < y)])) >= 95 and (ready & (year == y)).any()]
    models = a.models.split(",")
    if a.smoke:
        years, a.seeds, a.epochs, a.steps = years[-1:], 1, 1, 5
    preds: dict[str, np.ndarray] = {}
    stock: dict[str, np.ndarray] = {}
    H = len(d.horizons)

    def put(name, te, idx=None, z=None):
        if name not in preds:
            preds[name] = np.full((len(cu.ts), len(INDICES), H), np.nan, np.float32)
        if z is not None:
            stock.setdefault(name, np.full((len(cu.ts), S, H), np.nan, np.float32))[te] = z
            idx = fs.roll_up_at(d, te, z)
        preds[name][te] = idx

    t00 = time.time()
    for y in years:
        te = np.flatnonzero((year == y) & ready)
        if not len(te):
            continue
        gap = 6 if a.bars == "daily" else 2
        lim = cu.day[te[0]] - gap
        tr = np.flatnonzero((cu.day < lim) & ready & (year >= (y - a.train_years if a.train_years else 0)))
        log(f"{y}: fit on {len(tr):,} moments, test {len(te):,}")
        for m in models:
            t0 = time.time()
            if m in ("sum_so_far", "ridge", "trees", "crowd"):
                put(m, te, fs.index_only(d, tr, te, m, a.seeds))
            elif m in ("stock_trees", "old_target", "stock_trees_luck"):
                z = [fs.stock_trees(d, tr, te, s, against_average=m == "old_target", shuffle=m.endswith("luck"),
                                    max_rows=100_000 if a.smoke else 1_500_000) for s in range(1 if m == "old_target" else a.seeds)]
                for s, q in enumerate(z):
                    put(f"{m}/s{s}", te, z=q)
                put(m, te, z=np.mean(z, 0))
            else:
                base, luck = m.replace("_luck", ""), m.endswith("_luck")
                z = [fs.fit_net(d, tr, te, base == "net_attention", s, seq, a.epochs, a.batch, steps=a.steps or None, shuffle=luck, log=log) for s in range(a.seeds)]
                for s, q in enumerate(z):
                    put(f"{m}/s{s}", te, z=q)
                put(m, te, z=np.mean(z, 0))
            log(f"  {m} {time.time() - t0:.0f}s")
        save(a, d, preds, stock, year, years)
    log(f"done in {time.time() - t00:.0f}s")
    return 0


def save(a, d: fs.Data, preds: dict, stock: dict, year: np.ndarray, years: list[int]) -> None:
    cu, S = d.cu, d.cu.n_s
    if "stock_trees" in preds and "net_attention" in preds and "net" in preds:
        preds["blend"] = np.mean([preds[k] for k in ("stock_trees", "net", "net_attention")], 0)
    out = {"bars": a.bars, "sessions": int(len(np.unique(cu.day))), "first": str(cu.ts[0])[:10], "last": str(cu.ts[-1])[:10], "stocks": cu.symbols,
           "horizons": d.horizons, "inputs": d.names, "test_years": years, "seeds": a.seeds, "variants_scored": len([k for k in preds if "/s" not in k and "luck" not in k]),
           "ceiling": ceiling(d), "index": {}, "stock": {}}
    cal, tested = pd.DatetimeIndex(cu.ts).year.to_numpy(), np.isin(year, years)
    spans = {str(y): year == y for y in years} | {f"year {y}": (cal == y) & tested for y in np.unique(cal[tested])} | {
        "all": tested, "2024 on": (cal >= 2024) & tested}
    for k, p in preds.items():
        for n, m in spans.items():
            if "/s" in k and n != "all":
                continue
            for i, ix in enumerate(cu.indices):
                for j, h in enumerate(d.horizons):
                    out["index"][f"{k}|{n}|{ix}|{h}"] = fs.score(cu.day[m], p[m, i, j], d.y[m, S + i, j], d.s[m, S + i, j])
    for k, z in stock.items():
        if "/s" in k:
            continue
        for n, m in spans.items():
            t = np.flatnonzero(m)
            for j, h in enumerate(d.horizons):
                out["stock"][f"{k}|{n}|{h}"] = fs.stock_score(d, t, z[t], j)
    (a.out / "scores.json").write_text(json.dumps(out, indent=1))
    keep = {k: p for k, p in preds.items() if "/s" not in k}
    np.savez_compressed(a.out / "preds.npz", ts=cu.ts.astype("datetime64[s]"), day=cu.day, slot=cu.slot, horizons=np.array(d.horizons),
                        y=d.y[:, S:], s=d.s[:, S:], names=np.array(list(keep)), p=np.stack(list(keep.values())))


if __name__ == "__main__":
    raise SystemExit(main())
