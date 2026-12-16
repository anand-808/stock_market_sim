"""Download the free data the shared chart model trains on, into one folder (layout: optionselling/market_data.py).

Run on the laptop (Yahoo and NSE are reachable there). Every download is kept as raw JSON or CSV in --raw-dir, so
--offline rebuilds the folder without the network.

    # world indices, commodities, currencies and large world stocks: daily since 1990, hourly for the last 730 days
    python tools/fetch_chart_data.py world --out ~/Downloads/optionselling_training_data/chart

    # the NSE F&O stock list (NSE's lot file) and each stock's daily (and hourly) bars from Yahoo (SYMBOL.NS)
    python tools/fetch_chart_data.py stocks --out ...

    # today's Nifty and Bank Nifty weights from NSE (free-float market cap); run it monthly to build real history
    python tools/fetch_chart_data.py weights --out ...

    # weights typed in from a factsheet: CSV with day,index,symbol,weight (weight in % or as a share)
    python tools/fetch_chart_data.py weights --factsheet factsheets.csv --out ...

    # the history the repo already ships (Nifty and Bank Nifty OHLC, overseas closes), no network needed
    python tools/fetch_chart_data.py repo --out ...

    python tools/fetch_chart_data.py all --out ...    # repo, world, stocks, weights

Sources and their limits:
* Yahoo Finance's chart endpoint (query1.finance.yahoo.com/v8/finance/chart): split-adjusted OHLC, dividends not
  taken out. Hourly bars only go back 730 days. Some old index histories are close-only; those rows keep the
  close and lose open/high/low (the trainer masks what needs them).
* NSE's lot file (nsearchives.nseindia.com/content/fo/fo_mktlots.csv): today's F&O list only, so stocks that left
  F&O are missing (the earlier years lean towards today's survivors; the risk plan's data step notes this).
* NSE's equity-stockIndices API (www.nseindia.com/api/...): today's constituents and free-float caps. NSE wants a
  cookie from its home page first. Past weights come from monthly runs or factsheets; days between are drifted
  with prices (market_data.drift_weights).
"""
from __future__ import annotations

import argparse
import csv
import http.cookiejar
import json
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import date
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from optionselling import market_data as md  # noqa: E402

UA = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36"
YAHOO = "https://query1.finance.yahoo.com/v8/finance/chart/{sym}?period1={p1}&period2={p2}&interval={iv}"
YAHOO_RANGE = "https://query1.finance.yahoo.com/v8/finance/chart/{sym}?range={rng}&interval={iv}"
NSE_HOME = "https://www.nseindia.com/"
NSE_LOTS = "https://nsearchives.nseindia.com/content/fo/fo_mktlots.csv"
NSE_INDEX = "https://www.nseindia.com/api/equity-stockIndices?index={name}"
DAILY_FROM = 631152000  # 1990-01-01


def get(url: str, path: Path, offline: bool, pause: float, opener=None, refresh: bool = False,
        headers: dict | None = None) -> bytes | None:
    """Fetch `url` into `path` (kept as the raw copy). With offline, or when the file exists and refresh is off,
    the saved copy is read instead. Returns None when the server has nothing (404) or the network fails twice."""
    if path.exists() and (offline or not refresh):
        return path.read_bytes()
    if offline:
        return None
    req = urllib.request.Request(url, headers={"User-Agent": UA, "Accept": "*/*", **(headers or {})})
    for attempt in range(3):
        try:
            with (opener or urllib.request.build_opener()).open(req, timeout=60) as r:
                data = r.read()
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
            time.sleep(pause)
            return data
        except urllib.error.HTTPError as err:
            time.sleep(pause)
            if err.code in (400, 404):
                return None
            time.sleep(2 + 4 * attempt)
        except (urllib.error.URLError, TimeoutError):
            time.sleep(2 + 4 * attempt)
    return None


def yahoo_bars(key: str, sym: str, out: Path, raw: Path, offline: bool, pause: float, hourly: bool,
               refresh: bool) -> tuple[int, int]:
    q = urllib.parse.quote(sym, safe="")
    p2 = int(time.time()) + 86400
    n_d = n_h = 0
    data = get(YAHOO.format(sym=q, p1=DAILY_FROM, p2=p2, iv="1d"), raw / "yahoo" / f"{key}_1d.json", offline, pause,
               refresh=refresh)
    if data:
        try:
            df = md.parse_yahoo_chart(json.loads(data), "daily")
        except (KeyError, TypeError, IndexError, ValueError):
            df = None
        if df is not None and len(df):
            md.write_bars(out, key, df)
            n_d = len(df)
    if hourly and n_d:
        data = get(YAHOO_RANGE.format(sym=q, rng="730d", iv="60m"), raw / "yahoo" / f"{key}_60m.json", offline,
                   pause, refresh=refresh)
        if data:
            try:
                h = md.parse_yahoo_chart(json.loads(data), "hourly")
            except (KeyError, TypeError, IndexError, ValueError):
                h = None
            if h is not None and len(h):
                md.write_bars(out, key, h, "hourly")
                n_h = len(h)
    return n_d, n_h


def cmd_world(a) -> None:
    for m in md.WORLD:
        n_d, n_h = yahoo_bars(m.key, m.symbol, a.out, a.raw_dir, a.offline, a.pause, m.hourly and not a.no_hourly,
                              a.refresh)
        if n_d:
            row = md.register(a.out, m.key, m.kind, m.region, m.symbol, "yahoo")
            print(f"{m.key:10s} {m.symbol:10s} daily {n_d:6d} ({row['first']} to {row['last']}, ohlc "
                  f"{float(row['ohlc']):.0%}), hourly {n_h}")
        else:
            print(f"{m.key:10s} {m.symbol:10s} nothing")


def nse_opener(offline: bool):
    jar = http.cookiejar.CookieJar()
    opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))
    if not offline:
        try:
            opener.open(urllib.request.Request(NSE_HOME, headers={"User-Agent": UA}), timeout=30).read()
        except (urllib.error.URLError, TimeoutError):
            pass
    return opener


def cmd_stocks(a) -> None:
    lots_raw = a.raw_dir / "nse" / f"fo_mktlots_{date.today():%Y%m%d}.csv"
    if a.offline:
        saved = sorted((a.raw_dir / "nse").glob("fo_mktlots_*.csv"))
        lots_raw = saved[-1] if saved else lots_raw
    data = get(NSE_LOTS, lots_raw, a.offline, a.pause, headers={"Referer": NSE_HOME})
    if not data:
        sys.exit("could not read NSE's lot file (fo_mktlots.csv)")
    stocks = md.parse_fo_lots(data.decode("utf-8", errors="replace"))
    with open(a.out / "fo_stocks.csv", "w", newline="", encoding="utf-8") as fh:
        w = csv.DictWriter(fh, fieldnames=["symbol", "lot", "listed_on"])
        w.writeheader()
        for s in stocks:
            w.writerow({**s, "listed_on": lots_raw.stem.rsplit("_", 1)[1]})
    print(f"{len(stocks)} F&O stocks")
    for i, s in enumerate(stocks[: a.limit or None], 1):
        key = "fo_" + s["symbol"].lower().replace("&", "and").replace("-", "_")
        n_d, n_h = yahoo_bars(key, md.yahoo_fo_symbol(s["symbol"]), a.out, a.raw_dir, a.offline, a.pause,
                              not a.no_hourly, a.refresh)
        if n_d:
            md.register(a.out, key, "fo_stock", "india", s["symbol"], "yahoo")
        print(f"[{i}/{len(stocks)}] {s['symbol']:12s} daily {n_d:6d} hourly {n_h}")


def cmd_weights(a) -> None:
    if a.factsheet:
        by = {}
        with open(a.factsheet, newline="", encoding="utf-8") as fh:
            for r in csv.DictReader(fh):
                w = float(r["weight"])
                by.setdefault((r["index"], r["day"]), []).append({"symbol": r["symbol"].upper(), "weight": w})
        for (index, day), rows in by.items():
            total = sum(r["weight"] for r in rows)
            rows = [{**r, "weight": r["weight"] / total} for r in rows]  # % or shares, either way
            md.add_weights(a.out, index, day, rows, "factsheet")
            print(f"{index} {day}: {len(rows)} weights from the factsheet file (summed to {total:.2f} before scaling)")
        return
    opener = nse_opener(a.offline)
    today = date.today()
    for index, name in md.INDEX_NAMES.items():
        raw = a.raw_dir / "nse" / f"index_{index}_{today:%Y%m%d}.json"
        data = get(NSE_INDEX.format(name=urllib.parse.quote(name)), raw, a.offline, a.pause, opener=opener,
                   headers={"Referer": NSE_HOME, "Accept": "application/json"})
        if not data:
            print(f"{index}: NSE gave nothing (try again after opening nseindia.com in a browser)")
            continue
        rows = md.parse_nse_index_json(json.loads(data))
        md.add_weights(a.out, index, today, rows, "snapshot")
        top = ", ".join(f"{r['symbol']} {r['weight']:.1%}" for r in rows[:5])
        print(f"{index} {today}: {len(rows)} stocks; top 5 {top}")


def cmd_repo(a) -> None:
    for row in md.import_repo(a.out).markets:
        print(f"{row['key']:10s} {row['rows']:>6s} days {row['first']} to {row['last']} ohlc {float(row['ohlc']):.0%}"
              f" ({row['source']})")


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("what", choices=["world", "stocks", "weights", "repo", "all"])
    p.add_argument("--out", type=Path, default=md.DEFAULT_DIR)
    p.add_argument("--raw-dir", type=Path, default=None, help="raw downloads (default <out>/raw)")
    p.add_argument("--offline", action="store_true", help="read only the saved raw files")
    p.add_argument("--refresh", action="store_true", help="download again even when a raw file is saved")
    p.add_argument("--no-hourly", action="store_true")
    p.add_argument("--pause", type=float, default=0.6, help="seconds between requests")
    p.add_argument("--limit", type=int, default=0, help="stocks: only the first N (for a quick try)")
    p.add_argument("--factsheet", type=Path, help="weights: CSV of day,index,symbol,weight to add")
    a = p.parse_args()
    a.out.mkdir(parents=True, exist_ok=True)
    a.raw_dir = a.raw_dir or a.out / "raw"
    steps = {"world": [cmd_world], "stocks": [cmd_stocks], "weights": [cmd_weights], "repo": [cmd_repo],
             "all": [cmd_repo, cmd_world, cmd_stocks, cmd_weights]}[a.what]
    for step in steps:
        step(a)


if __name__ == "__main__":
    main()
