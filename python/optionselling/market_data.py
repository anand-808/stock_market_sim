"""The shared market dataset for the chart model: world markets, F&O stocks and index weights in one layout.

Step 3 of the Option Desk build order. tools/fetch_chart_data.py downloads into this layout (on the laptop, where
Yahoo and NSE are reachable) and `import_repo` fills it from the history the repo already ships, so the same
training code runs on either.

Layout under one data folder (default Downloads/optionselling_training_data/chart):

    markets.csv                 key, kind, region, symbol, source, ohlc (1 when open/high/low are real), first, last, rows
    bars/daily/<key>.csv        day, open, high, low, close, volume       (the exchange's own date)
    bars/hourly/<key>.csv       ts (UTC, ISO), open, high, low, close, volume
    fo_stocks.csv               symbol, lot, listed_on (the day NSE's lot file was read)
    weights/<index>.csv         day, symbol, weight (share of the index, 0..1), source
                                (snapshot: NSE's own figures that day; factsheet: typed in from a factsheet;
                                 drifted: carried back from the nearest real weights with each stock's price)

Nothing here is a model: plain loading, merging and the weight drift.
"""
from __future__ import annotations

import csv
import math
from dataclasses import dataclass, field
from pathlib import Path

import numpy as np
import pandas as pd

DEFAULT_DIR = Path.home() / "Downloads" / "optionselling_training_data" / "chart"
BAR_COLS = ("open", "high", "low", "close", "volume")
MARKET_COLS = ("key", "kind", "region", "symbol", "source", "ohlc", "first", "last", "rows")

# kinds: index, stock (world large caps), fo_stock (NSE F&O), commodity, fx, vol (a volatility index: an input,
# never a chart the model learns to read)
CHART_KINDS = ("index", "stock", "fo_stock", "commodity", "fx")


@dataclass(frozen=True)
class Market:
    key: str
    symbol: str          # Yahoo symbol
    kind: str
    region: str
    hourly: bool = True


# Free daily (decades) and hourly (last 730 days) bars from Yahoo's chart endpoint. Names, not prices or symbols,
# are what the trainer keys on; none of these names reach the model itself.
WORLD: tuple[Market, ...] = tuple(Market(*row) for row in (
    # India (the desk's own markets, also fetched here so the layout is complete without Kite)
    ("nifty", "^NSEI", "index", "india"), ("banknifty", "^NSEBANK", "index", "india"),
    ("sensex", "^BSESN", "index", "india"), ("india_vix", "^INDIAVIX", "vol", "india"),
    # Americas
    ("spx", "^GSPC", "index", "us"), ("ndx", "^NDX", "index", "us"), ("dji", "^DJI", "index", "us"),
    ("rut", "^RUT", "index", "us"), ("tsx", "^GSPTSE", "index", "americas"), ("bovespa", "^BVSP", "index", "americas"),
    ("us_vix", "^VIX", "vol", "us"), ("vxn", "^VXN", "vol", "us"),
    # Europe
    ("dax", "^GDAXI", "index", "europe"), ("ftse", "^FTSE", "index", "europe"), ("cac", "^FCHI", "index", "europe"),
    ("stoxx50", "^STOXX50E", "index", "europe"),
    # Asia Pacific
    ("nikkei", "^N225", "index", "asia"), ("hsi", "^HSI", "index", "asia"), ("kospi", "^KS11", "index", "asia"),
    ("taiwan", "^TWII", "index", "asia"), ("asx", "^AXJO", "index", "asia"), ("shanghai", "000001.SS", "index", "asia"),
    # commodities and currencies
    ("gold", "GC=F", "commodity", "world"), ("silver", "SI=F", "commodity", "world"),
    ("crude", "CL=F", "commodity", "world"), ("copper", "HG=F", "commodity", "world"),
    ("eurusd", "EURUSD=X", "fx", "world"), ("usdjpy", "JPY=X", "fx", "world"), ("gbpusd", "GBPUSD=X", "fx", "world"),
    ("usdinr", "INR=X", "fx", "world"), ("audusd", "AUDUSD=X", "fx", "world"),
    # large, liquid world stocks
    ("aapl", "AAPL", "stock", "us"), ("msft", "MSFT", "stock", "us"), ("amzn", "AMZN", "stock", "us"),
    ("googl", "GOOGL", "stock", "us"), ("nvda", "NVDA", "stock", "us"), ("meta", "META", "stock", "us"),
    ("jpm", "JPM", "stock", "us"), ("xom", "XOM", "stock", "us"), ("jnj", "JNJ", "stock", "us"),
    ("wmt", "WMT", "stock", "us"), ("tsla", "TSLA", "stock", "us"), ("bac", "BAC", "stock", "us"),
    ("asml", "ASML", "stock", "europe"), ("sap", "SAP", "stock", "europe"), ("tsm", "TSM", "stock", "asia"),
    ("toyota", "7203.T", "stock", "asia"), ("tencent", "0700.HK", "stock", "asia"),
    ("samsung", "005930.KS", "stock", "asia"),
))

# NSE index names as NSE's own pages spell them, for the weight snapshots
INDEX_NAMES = {"nifty": "NIFTY 50", "banknifty": "NIFTY BANK"}


def yahoo_fo_symbol(symbol: str) -> str:
    """NSE symbol to Yahoo's: RELIANCE -> RELIANCE.NS (M&M -> M&M.NS; Yahoo keeps NSE's spelling)."""
    return f"{symbol.strip().upper()}.NS"


# ---- bars ---------------------------------------------------------------------------------------------------------

def bars_path(root: Path, key: str, interval: str = "daily") -> Path:
    return Path(root) / "bars" / interval / f"{key}.csv"


def write_bars(root: Path, key: str, df: pd.DataFrame, interval: str = "daily") -> Path:
    """Write bars (index: day or UTC timestamp), merging with what is already there: new rows win."""
    path = bars_path(root, key, interval)
    path.parent.mkdir(parents=True, exist_ok=True)
    df = df.copy()
    if path.exists():
        old = read_bars(root, key, interval)
        df = pd.concat([old[~old.index.isin(df.index)], df]).sort_index()
    for col in BAR_COLS:
        if col not in df:
            df[col] = np.nan
    df = df[list(BAR_COLS)]
    df.index.name = "day" if interval == "daily" else "ts"
    df.to_csv(path, float_format="%.6g")
    return path


def read_bars(root: Path, key: str, interval: str = "daily") -> pd.DataFrame:
    path = bars_path(root, key, interval)
    idx = "day" if interval == "daily" else "ts"
    df = pd.read_csv(path)
    df[idx] = pd.to_datetime(df[idx], utc=(interval != "daily"))
    return df.set_index(idx).sort_index()


def clean_daily(df: pd.DataFrame) -> pd.DataFrame:
    """Drop rows with no close, repair impossible bars, and mark close-only rows.

    A row whose open/high/low are missing, or all equal to the close (some Yahoo histories before the 2000s,
    and the repo's overseas closes), keeps its close and gets NaN open/high/low: the trainer then masks the
    targets that need them instead of learning from fake zero ranges."""
    df = df[pd.to_numeric(df["close"], errors="coerce") > 0].copy()
    for c in BAR_COLS:
        df[c] = pd.to_numeric(df.get(c), errors="coerce")
    flat = (df["open"] == df["close"]) & (df["high"] == df["close"]) & (df["low"] == df["close"])
    bad = df[["open", "high", "low"]].isna().any(axis=1) | flat
    df.loc[bad, ["open", "high", "low"]] = np.nan
    ok = ~bad
    hi = df.loc[ok, ["open", "high", "low", "close"]].max(axis=1)
    lo = df.loc[ok, ["open", "high", "low", "close"]].min(axis=1)
    df.loc[ok, "high"], df.loc[ok, "low"] = hi, lo
    df = df[~df.index.duplicated(keep="last")].sort_index()
    return df


def ohlc_share(df: pd.DataFrame) -> float:
    return float(df["open"].notna().mean()) if len(df) else 0.0


# ---- registry -----------------------------------------------------------------------------------------------------

def read_markets(root: Path) -> list[dict]:
    path = Path(root) / "markets.csv"
    if not path.exists():
        return []
    with open(path, newline="", encoding="utf-8") as fh:
        return list(csv.DictReader(fh))


def register(root: Path, key: str, kind: str, region: str, symbol: str, source: str) -> dict:
    """Add or refresh one market's row in markets.csv from its daily file."""
    root = Path(root)
    df = read_bars(root, key)
    row = {"key": key, "kind": kind, "region": region, "symbol": symbol, "source": source,
           "ohlc": f"{ohlc_share(df):.3f}", "first": df.index.min().date().isoformat() if len(df) else "",
           "last": df.index.max().date().isoformat() if len(df) else "", "rows": str(len(df))}
    rows = [r for r in read_markets(root) if r["key"] != key] + [row]
    rows.sort(key=lambda r: (r["kind"], r["key"]))
    with open(root / "markets.csv", "w", newline="", encoding="utf-8") as fh:
        w = csv.DictWriter(fh, fieldnames=MARKET_COLS)
        w.writeheader()
        w.writerows(rows)
    return row


# ---- Yahoo chart JSON ------------------------------------------------------------------------------------------------

def parse_yahoo_chart(payload: dict, interval: str = "daily", drop_open_session: bool = True) -> pd.DataFrame:
    """Bars from Yahoo's /v8/finance/chart JSON. Daily bars are dated by the exchange's own calendar; hourly bars
    keep their UTC start time. OHLC are Yahoo's split-adjusted figures (dividends are not taken out, which is
    what a chart shows). The session still trading when the file was fetched is dropped."""
    r = payload["chart"]["result"][0]
    ts = r.get("timestamp") or []
    q = r["indicators"]["quote"][0]
    tz = r["meta"].get("exchangeTimezoneName", "UTC")
    df = pd.DataFrame({c: q.get(c, [None] * len(ts)) for c in BAR_COLS}, dtype="float64")
    t = pd.to_datetime(pd.Series(ts, dtype="int64"), unit="s", utc=True)
    if interval == "daily":
        local = t.dt.tz_convert(tz)
        df.index = pd.DatetimeIndex(local.dt.tz_localize(None).dt.normalize(), name="day")
        if drop_open_session and len(df):
            now_local = pd.Timestamp.now(tz=tz).tz_localize(None).normalize()
            df = df[df.index < now_local]
    else:
        df.index = pd.DatetimeIndex(t, name="ts")
        if drop_open_session and len(df):
            df = df[df.index < pd.Timestamp.now(tz="UTC").floor("h")]
    df = df[df["close"].notna()]
    return clean_daily(df) if interval == "daily" else df[~df.index.duplicated(keep="last")]


# ---- NSE lot file and index weights -----------------------------------------------------------------------------------

def parse_fo_lots(text: str) -> list[dict]:
    """NSE's fo_mktlots.csv: the F&O stock list with the current month's lot. Index rows are left out."""
    rows = list(csv.reader(text.splitlines()))
    head = next((i for i, r in enumerate(rows) if len(r) > 2 and r[1].strip().upper() == "SYMBOL"), None)
    if head is None:
        raise ValueError("no SYMBOL header in the lot file")
    out = []
    for r in rows[head + 1:]:
        if len(r) < 3 or not r[1].strip():
            continue
        name, sym = r[0].strip().upper(), r[1].strip().upper()
        if "INDEX" in name or sym in ("NIFTY", "BANKNIFTY", "FINNIFTY", "MIDCPNIFTY", "NIFTYNXT50"):
            continue
        lot = next((c.strip() for c in r[2:] if c.strip().isdigit()), "")
        out.append({"symbol": sym, "lot": lot})
    return out


def parse_nse_index_json(payload: dict) -> list[dict]:
    """Weights from NSE's equity-stockIndices JSON: each constituent's free-float market cap over the sum.

    The first row of `data` is the index itself; constituents carry `ffmc` (free-float market cap, Rs crore)."""
    rows = [d for d in payload.get("data", []) if d.get("symbol") and d.get("ffmc") not in (None, "", "-")
            and d.get("priority", 0) == 0 and d["symbol"] != payload.get("name")]
    caps = {d["symbol"]: float(d["ffmc"]) for d in rows}
    total = sum(caps.values())
    if total <= 0:
        raise ValueError("no free-float caps in the index file")
    return [{"symbol": s, "weight": c / total} for s, c in sorted(caps.items(), key=lambda kv: -kv[1])]


def weights_path(root: Path, index: str) -> Path:
    return Path(root) / "weights" / f"{index}.csv"


def read_weights(root: Path, index: str) -> pd.DataFrame:
    path = weights_path(root, index)
    if not path.exists():
        return pd.DataFrame(columns=["day", "symbol", "weight", "source"])
    df = pd.read_csv(path, dtype={"symbol": str, "source": str})
    df["day"] = pd.to_datetime(df["day"])
    return df


def add_weights(root: Path, index: str, day, rows: list[dict], source: str) -> Path:
    """Store one day's real weights (a snapshot or a factsheet); that day's earlier rows are replaced."""
    df = read_weights(root, index)
    day = pd.Timestamp(day).normalize()
    df = df[df["day"] != day]
    new = pd.DataFrame([{"day": day, "symbol": r["symbol"], "weight": float(r["weight"]), "source": source}
                        for r in rows])
    df = pd.concat([d for d in (df, new) if len(d)], ignore_index=True)
    df["day"] = pd.to_datetime(df["day"])
    df = df.sort_values(["day", "weight"], ascending=[True, False])
    path = weights_path(root, index)
    path.parent.mkdir(parents=True, exist_ok=True)
    df.assign(day=df["day"].dt.strftime("%Y-%m-%d")).to_csv(path, index=False, float_format="%.6f")
    return path


def drift_weights(anchors: pd.DataFrame, closes: pd.DataFrame) -> pd.DataFrame:
    """Daily weights from a few real ones, by price drift.

    anchors: day, symbol, weight (real weights on some days). closes: a frame of daily closes (columns: symbols).
    Each day takes the nearest real weights at or before it (or the first ones, for days before any) and moves
    each stock's weight with its price since that anchor, renormalised:
        w_i(t) = w_i(a) * P_i(t) / P_i(a) / sum_j(...)
    That holds while the share counts and the members stay as they were, which is why real weights should be
    added whenever they are known (a monthly snapshot or factsheet). Days before the first anchor are carried
    back from it and keep the anchor's members: membership changes before it are not known here.
    Returns a long frame: day, symbol, weight, source (drifted, or the anchor's own source on its day)."""
    if anchors.empty or closes.empty:
        return pd.DataFrame(columns=["day", "symbol", "weight", "source"])
    a_days = sorted(anchors["day"].unique())
    out = []
    for day in closes.index:
        before = [d for d in a_days if d <= day]
        a = before[-1] if before else a_days[0]
        w = anchors[anchors["day"] == a].set_index("symbol")["weight"]
        syms = [s for s in w.index if s in closes.columns]
        if not syms:
            continue
        pa = closes.loc[:a, syms].ffill().iloc[-1] if a >= closes.index[0] else closes[syms].bfill().iloc[0]
        pt = closes.loc[:day, syms].ffill().iloc[-1]
        raw = w[syms] * (pt / pa)
        raw = raw[np.isfinite(raw) & (raw > 0)]
        if raw.empty:
            continue
        raw = raw / raw.sum()
        src = anchors[anchors["day"] == a]["source"].iloc[0] if day == a else "drifted"
        out += [{"day": day, "symbol": s, "weight": float(v), "source": src} for s, v in raw.items()]
    return pd.DataFrame(out)


# ---- the repo's own history ----------------------------------------------------------------------------------------

@dataclass
class ImportReport:
    markets: list[dict] = field(default_factory=list)


def import_repo(root: Path, trained_dir: Path | None = None) -> ImportReport:
    """Fill the layout from history the repo ships: Nifty and Bank Nifty daily OHLC with the India VIX close,
    and the S&P 500, Nasdaq 100, Nikkei and US VIX closes (closes only, so those markets train only the
    close-based heads). Existing files are merged; rows from a real download are kept over these."""
    from .trained import HERE as TRAINED

    trained_dir = Path(trained_dir or TRAINED)
    root = Path(root)
    rep = ImportReport()
    for key, path in (("nifty", trained_dir / "nifty_vix_daily.csv"),
                      ("banknifty", trained_dir / "banknifty" / "banknifty_vix_daily.csv")):
        if not path.exists():
            continue
        df = pd.read_csv(path, parse_dates=["day"]).set_index("day")
        bars = clean_daily(df[["open", "high", "low", "close"]].assign(volume=np.nan))
        _merge_keep_existing(root, key, bars)
        rep.markets.append(register(root, key, "index", "india", INDEX_NAMES[key], "repo:kite_daily"))
        if key == "nifty":
            vix = df[["vix_close"]].dropna().rename(columns={"vix_close": "close"})
            _merge_keep_existing(root, "india_vix", clean_daily(vix.assign(open=np.nan, high=np.nan, low=np.nan,
                                                                          volume=np.nan)))
            rep.markets.append(register(root, "india_vix", "vol", "india", "INDIA VIX", "repo:kite_daily"))
    g = trained_dir / "global_daily.csv"
    if g.exists():
        gd = pd.read_csv(g, parse_dates=["day"]).set_index("day")
        for key, kind, region in (("spx", "index", "us"), ("ndx", "index", "us"), ("nikkei", "index", "asia"),
                                  ("us_vix", "vol", "us")):
            s = gd[key].dropna()
            # global_daily.csv repeats the last close on the other markets' holidays; keep only real changes
            s = s[s.diff().fillna(1) != 0]
            bars = clean_daily(pd.DataFrame({"close": s, "open": np.nan, "high": np.nan, "low": np.nan,
                                             "volume": np.nan}))
            _merge_keep_existing(root, key, bars)
            sym = next(m.symbol for m in WORLD if m.key == key)
            rep.markets.append(register(root, key, kind, region, sym, "repo:yahoo_close"))
    return rep


def _merge_keep_existing(root: Path, key: str, bars: pd.DataFrame) -> None:
    path = bars_path(root, key)
    if path.exists():
        old = read_bars(root, key)
        bars = bars[~bars.index.isin(old.index)]
        if bars.empty:
            return
        bars = pd.concat([old, bars]).sort_index()
        path.unlink()
    write_bars(root, key, bars)


def load_daily(root: Path, kinds=CHART_KINDS, min_rows: int = 300) -> dict[str, tuple[dict, pd.DataFrame]]:
    """Every registered market of the given kinds with at least `min_rows` daily bars: {key: (row, bars)}."""
    out = {}
    for row in read_markets(root):
        if row["kind"] not in kinds:
            continue
        df = clean_daily(read_bars(root, row["key"]))
        if len(df) >= min_rows:
            out[row["key"]] = (row, df)
    return out


def finite(x) -> bool:
    try:
        return math.isfinite(float(x))
    except (TypeError, ValueError):
        return False
