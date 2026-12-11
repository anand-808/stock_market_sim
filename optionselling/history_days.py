"""Real past days for the History tab: fetch on demand, label, and keep the last few trading days.

Where each piece comes from:

* NSE's end-of-day F&O file ("bhavcopy") gives the closing option chain of any trading day,
  every strike and expiry, with OI. Free, no login, back many years. Two formats: the new
  "UDiFF" file (from July 2024) and the older CSV (before that).
* NSE's daily index file gives Nifty 50 and India VIX open and close for a day.
* INDstocks (the broker the desk already logs in to) gives 5-minute candles for the Nifty index,
  India VIX and option contracts, both still-trading and expired ones. Candles carry no OI, so
  intraday snapshots use the previous day's closing OI from NSE (what was known that morning).

Whatever is not available for a day is left out and reported, never estimated: a day can be a
full 5-minute replay, or just the closing chain when no intraday option prices exist.

Which days stay: the last `Settings.history_recent_days` trading days (5) are always on the desk and roll
forward by themselves (the desk fetches them; a day drops off once it is older than that). Any other day,
fetched on demand from the calendar, stays until the next day. Keep pins a day until the user deletes it.
"""

from __future__ import annotations

import csv
import io
import json
import logging
import math
import urllib.error
import urllib.request
import zipfile
from dataclasses import dataclass, field
from datetime import date, datetime, timedelta
from typing import Callable

from .clock import market_zone, next_operating_day, now_local, previous_trading_days, session_bounds
from .config import DEFAULT, Settings
from .model import ChainFrame, ChainRow, Kind

log = logging.getLogger(__name__)

NSE_UDIFF_URL = "https://nsearchives.nseindia.com/content/fo/BhavCopy_NSE_FO_0_0_0_{ymd}_F_0000.csv.zip"
NSE_OLD_URL = ("https://nsearchives.nseindia.com/content/historical/DERIVATIVES/{yyyy}/{mon}/"
               "fo{dd}{mon}{yyyy}bhav.csv.zip")
NSE_INDEX_URL = "https://nsearchives.nseindia.com/content/indices/ind_close_all_{dmy}.csv"
UDIFF_FROM = date(2024, 7, 8)     # NSE's first UDiFF F&O file; older days use the old format
NSE_HEADERS = {"User-Agent": "Mozilla/5.0", "Accept": "*/*"}   # NSE stalls on unusual agents

INDEX_CODES = {"NIFTY": "NIDX_40000001", "VIX": "NIDX_40000107"}
LIVE_BATCH = 5        # INDstocks: scrip codes per live-candle request
EXPIRED_BATCH = 50    # INDstocks: trading symbols per expired-candle request
SOURCE_INTRADAY = "fetched:indstocks"
SOURCE_EOD = "fetched:nse"

HttpGet = Callable[[str], "bytes | None"]


# ---- NSE -------------------------------------------------------------------------------------

def nse_get(url: str, timeout: float = 20.0) -> bytes | None:
    """Download one NSE archive file; None when NSE has no file for that day (404)."""
    req = urllib.request.Request(url, headers=NSE_HEADERS)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return resp.read()
    except urllib.error.HTTPError as err:
        if err.code == 404:
            return None
        raise


@dataclass
class EodRow:
    """One Nifty option's closing line from NSE's end-of-day file."""

    expiry: date
    strike: float
    kind: Kind
    open: float
    high: float
    low: float
    close: float
    volume: float
    oi: float
    underlying: float = math.nan


def _num(text) -> float:
    try:
        value = float(str(text).strip().replace(",", ""))
    except (TypeError, ValueError):
        return math.nan
    return value


def _kind(option_type: str) -> Kind | None:
    side = str(option_type).strip().upper()
    return Kind.UPPER if side == "CE" else Kind.LOWER if side == "PE" else None


def parse_bhavcopy(raw: bytes, underlying: str = "NIFTY") -> list[EodRow]:
    """Option rows for one underlying from either NSE file format (zip or plain CSV)."""
    if raw[:2] == b"PK":
        with zipfile.ZipFile(io.BytesIO(raw)) as z:
            raw = z.read(z.namelist()[0])
    reader = csv.DictReader(io.StringIO(raw.decode("utf-8", errors="replace")))
    reader.fieldnames = [str(f).strip() for f in (reader.fieldnames or [])]
    out: list[EodRow] = []
    udiff = "TckrSymb" in reader.fieldnames
    for r in reader:
        if udiff:
            if r.get("TckrSymb") != underlying or r.get("FinInstrmTp") != "IDO":
                continue
            expiry, side = date.fromisoformat(r["XpryDt"].strip()), r.get("OptnTp")
            close, settle = _num(r.get("ClsPric")), _num(r.get("SttlmPric"))
            values = dict(open=_num(r.get("OpnPric")), high=_num(r.get("HghPric")), low=_num(r.get("LwPric")),
                          volume=_num(r.get("TtlTradgVol")), oi=_num(r.get("OpnIntrst")),
                          underlying=_num(r.get("UndrlygPric")))
            strike = _num(r.get("StrkPric"))
        else:
            if (r.get("SYMBOL") or "").strip() != underlying or (r.get("INSTRUMENT") or "").strip() != "OPTIDX":
                continue
            expiry = datetime.strptime(r["EXPIRY_DT"].strip(), "%d-%b-%Y").date()
            side = r.get("OPTION_TYP")
            close, settle = _num(r.get("CLOSE")), _num(r.get("SETTLE_PR"))
            values = dict(open=_num(r.get("OPEN")), high=_num(r.get("HIGH")), low=_num(r.get("LOW")),
                          volume=_num(r.get("CONTRACTS")), oi=_num(r.get("OPEN_INT")))
            strike = _num(r.get("STRIKE_PR"))
        kind = _kind(side)
        if kind is None or not math.isfinite(strike):
            continue
        # An untraded contract shows 0 as its close; NSE's settlement price is the official mark then.
        price = close if close > 0 else settle
        out.append(EodRow(expiry=expiry, strike=strike, kind=kind, close=price, **values))
    return out


def nse_bhavcopy(day: date, http_get: HttpGet = nse_get) -> list[EodRow] | None:
    """NSE's closing option chain for a day, or None if NSE has no file (holiday, or not out yet)."""
    if day >= UDIFF_FROM:
        urls = [NSE_UDIFF_URL.format(ymd=day.strftime("%Y%m%d"))]
    else:
        urls = []
    mon = day.strftime("%b").upper()
    urls.append(NSE_OLD_URL.format(yyyy=day.year, mon=mon, dd=day.strftime("%d")))
    for url in urls:
        raw = http_get(url)
        if not raw:
            continue
        try:
            rows = parse_bhavcopy(raw)
        except (zipfile.BadZipFile, KeyError, ValueError) as err:
            log.warning("NSE file %s could not be read: %s", url, err)
            continue
        if rows:
            return rows
    return None


def nse_index_close(day: date, http_get: HttpGet = nse_get) -> dict:
    """Nifty 50 and India VIX open, high, low, close and previous close for a day from NSE's daily index file
    ({} when absent). The previous close is the close less NSE's points change."""
    raw = http_get(NSE_INDEX_URL.format(dmy=day.strftime("%d%m%Y")))
    if not raw:
        return {}
    out = {}
    for r in csv.DictReader(io.StringIO(raw.decode("utf-8", errors="replace"))):
        name = (r.get("Index Name") or "").strip().upper()
        key = "nifty" if name == "NIFTY 50" else "vix" if name == "INDIA VIX" else None
        if key:
            close, change = _num(r.get("Closing Index Value")), _num(r.get("Points Change"))
            out[key] = {"open": _num(r.get("Open Index Value")), "high": _num(r.get("High Index Value")),
                        "low": _num(r.get("Low Index Value")), "close": close,
                        "prev_close": close - change if math.isfinite(close) and math.isfinite(change) else math.nan}
    return out


# ---- INDstocks -------------------------------------------------------------------------------

class IndstocksHistory:
    """The INDstocks history endpoints, through the desk's logged-in IndstocksFeed (its `_get`)."""

    def __init__(self, feed, cfg: Settings = DEFAULT):
        self.feed = feed
        self.cfg = cfg

    def _json(self, path: str, params: dict) -> dict:
        return self.feed._get(path, params=params, timeout=45.0).json()

    def _window(self, day: date) -> tuple[int, int]:
        open_dt, close_dt = session_bounds(day, self.cfg)
        return int(open_dt.timestamp() * 1000), int((close_dt + timedelta(minutes=1)).timestamp() * 1000)

    def _candles(self, payload: dict) -> dict[str, list[dict]]:
        data = payload.get("data") or {}
        return {key: list((value or {}).get("candles") or []) for key, value in data.items()}

    def candles(self, codes: list[str], day: date, interval: int) -> dict[str, list[dict]]:
        start, end = self._window(day)
        out: dict[str, list[dict]] = {}
        for i in range(0, len(codes), LIVE_BATCH):
            batch = codes[i:i + LIVE_BATCH]
            out.update(self._candles(self._json(f"/market/historical/{interval}minute",
                                                {"scrip-codes": ",".join(batch), "start_time": start, "end_time": end})))
        return out

    def expired_candles(self, symbols: list[str], day: date, interval: int) -> dict[str, list[dict]]:
        start, end = self._window(day)
        out: dict[str, list[dict]] = {}
        for i in range(0, len(symbols), EXPIRED_BATCH):
            batch = symbols[i:i + EXPIRED_BATCH]
            out.update(self._candles(self._json(f"/market/historical/expired/{interval}minute",
                                                {"trading-symbols": ",".join(batch), "start_time": start,
                                                 "end_time": end})))
        return out

    def expiries(self, day: date, today: date, underlying: str = "NIFTY") -> list[date]:
        """Expiries on or after `day`: past ones from the expired list, then the upcoming ones."""
        found: list[date] = []
        if day < today:
            to = min(today - timedelta(days=1), day + timedelta(days=60))
            data = self._json("/market/instruments/expired/expiries",
                              {"underlying": underlying, "segment": "DERIVATIVE",
                               "expiry_from": day.isoformat(), "expiry_to": to.isoformat()}).get("data") or []
            found += [date.fromisoformat(str(d)[:10]) for d in data]
        data = self._json("/market/instruments/expiries",
                          {"underlying": underlying, "segment": "DERIVATIVE"}).get("data") or []
        found += [date.fromisoformat(str(d)[:10]) for d in data]
        return sorted({d for d in found if d >= day})

    def contracts(self, expiry: date, today: date, underlying: str = "NIFTY") -> dict[tuple[float, Kind], str]:
        """(strike, kind) -> how to ask for its candles: a trading symbol (expired) or NFO_<id> (live)."""
        out: dict[tuple[float, Kind], str] = {}
        if expiry < today:
            rows = self._json("/market/instruments/expired/contracts",
                              {"underlying": underlying, "segment": "DERIVATIVE", "expiry": expiry.isoformat(),
                               "instrument_type": "OPTIDX"}).get("data") or []
            for r in rows:
                kind = _kind(r.get("option_type"))
                if kind is not None and r.get("trading_symbol"):
                    out[(float(r["strike_price"]), kind)] = str(r["trading_symbol"])
            return out
        page = 1
        while True:
            data = self._json("/market/instruments/search",
                              {"underlying": underlying, "segment": "DERIVATIVE", "instrument_type": "OPTIDX",
                               "expiry": expiry.isoformat(), "page": page, "page_size": 100}).get("data") or {}
            for r in data.get("instruments") or []:
                kind = _kind(r.get("option_type"))
                if kind is not None and r.get("security_id"):
                    out[(float(r["strike_price"]), kind)] = f"NFO_{r['security_id']}"
            if page * 100 >= int(data.get("count") or 0) or not data.get("instruments"):
                return out
            page += 1


# ---- building a day --------------------------------------------------------------------------

@dataclass
class FetchedDay:
    day: date
    frames: list[tuple[ChainFrame, str]] = field(default_factory=list)   # (frame, capture kind)
    available: dict = field(default_factory=dict)
    notes: list[str] = field(default_factory=list)
    index_bar: dict | None = None    # the day's Nifty open/high/low/close, for the stored daily bars

    def summary(self) -> dict:
        return {"day": self.day.isoformat(), "snapshots": len(self.frames), "available": self.available,
                "notes": self.notes}


def _by_bucket(candles: list[dict], cfg: Settings) -> dict[datetime, dict]:
    zone = market_zone(cfg)
    out = {}
    for c in candles:
        try:
            out[datetime.fromtimestamp(int(c["ts"]), tz=zone)] = c
        except (KeyError, TypeError, ValueError):
            continue
    return out


def _index_bar(index: dict, nifty_candles: dict, complete: bool) -> dict | None:
    """The day's Nifty bar: from NSE's index file, else from INDstocks' candles (only for a day that is over, so a
    half day is never stored as the day's bar)."""
    n, v = index.get("nifty") or {}, index.get("vix") or {}
    vix_close = v.get("close", math.nan)
    if all(math.isfinite(n.get(k, math.nan)) for k in ("open", "high", "low", "close")):
        return {"open": n["open"], "high": n["high"], "low": n["low"], "close": n["close"],
                "vix_close": vix_close, "source": "nse"}
    if nifty_candles and complete:
        cs = [nifty_candles[k] for k in sorted(nifty_candles)]
        vals = {k: [_num(c.get(k)) for c in cs] for k in ("o", "h", "l", "c")}
        if all(math.isfinite(x) for k in vals for x in vals[k]):
            return {"open": vals["o"][0], "high": max(vals["h"]), "low": min(vals["l"]), "close": vals["c"][-1],
                    "vix_close": vix_close, "source": "indstocks"}
    return None


def _previous_close_oi(day: date, expiry: date, http_get: HttpGet) -> tuple[dict, date | None]:
    """OI at the previous trading day's close (what the market knew that morning)."""
    for back in range(1, 8):
        prev = day - timedelta(days=back)
        if prev.weekday() >= 5:
            continue
        rows = nse_bhavcopy(prev, http_get)
        if rows:
            return {(r.strike, r.kind): r.oi for r in rows if r.expiry == expiry}, prev
    return {}, None


def _nearest(strikes, center: float, each_side: int) -> list[float]:
    ranked = sorted(set(strikes), key=lambda k: (abs(k - center), k))
    return sorted(ranked[: 2 * each_side + 1])


def fetch_day(day: date, *, feed=None, cfg: Settings = DEFAULT, http_get: HttpGet = nse_get,
              today: date | None = None, interval: int | None = None,
              strikes_each_side: int | None = None) -> FetchedDay:
    """Everything that exists for one past day, as History snapshots, plus what was missing.

    `feed` is a logged-in IndstocksFeed (5-minute candles); without it only NSE's closing data is used."""
    interval = interval or cfg.history_interval_minutes
    each_side = strikes_each_side or cfg.history_strikes_each_side
    today = today or now_local(cfg).date()
    out = FetchedDay(day=day)
    avail = out.available
    avail.update({"interval": interval, "nifty_intraday": False, "vix_intraday": False, "options_intraday": 0,
                  "options_wanted": 0, "eod_chain": False, "start_oi_from": None, "expiry": None})
    if day > today:
        raise ValueError("that day has not happened yet")
    if day.weekday() >= 5:
        raise ValueError(f"{day.isoformat()} is a {day.strftime('%A')}: the market was closed")

    eod = nse_bhavcopy(day, http_get)
    index = nse_index_close(day, http_get)
    if eod is None:
        if day == today:
            out.notes.append("NSE's closing file for today is not out yet (it comes after about 6 pm).")
        else:
            out.notes.append("NSE has no closing file for this day: probably a market holiday.")

    hist = IndstocksHistory(feed, cfg) if feed is not None else None
    if hist is None:
        out.notes.append("INDstocks is not connected, so there are no 5-minute prices: "
                         "connect it in Settings and fetch again for a full replay.")

    # Expiry: the nearest one on or after the day.
    expiry = None
    if eod:
        expiry = min((r.expiry for r in eod if r.expiry >= day), default=None)
    if expiry is None and hist is not None:
        try:
            expiry = next(iter(hist.expiries(day, today)), None)
        except Exception as err:
            out.notes.append(f"INDstocks expiry list failed: {err}")
    if expiry is None:
        out.notes.append("No option expiry found for this day, so there is nothing to show.")
        return out
    avail["expiry"] = expiry.isoformat()

    # Index candles.
    nifty, vix = {}, {}
    if hist is not None:
        try:
            got = hist.candles([INDEX_CODES["NIFTY"], INDEX_CODES["VIX"]], day, interval)
            nifty = _by_bucket(got.get(INDEX_CODES["NIFTY"], []), cfg)
            vix = _by_bucket(got.get(INDEX_CODES["VIX"], []), cfg)
        except Exception as err:
            out.notes.append(f"INDstocks index candles failed: {err}")
    avail["nifty_intraday"], avail["vix_intraday"] = bool(nifty), bool(vix)
    out.index_bar = _index_bar(index, nifty, complete=day < today)

    # Strikes around the opening price.
    center = math.nan
    if nifty:
        center = _num(nifty[min(nifty)].get("o"))
    if not math.isfinite(center):
        center = (index.get("nifty") or {}).get("open", math.nan)
    if not math.isfinite(center) and eod:
        center = next((r.underlying for r in eod if math.isfinite(r.underlying)), math.nan)

    eod_rows = [r for r in (eod or []) if r.expiry == expiry]
    contracts: dict[tuple[float, Kind], str] = {}
    if hist is not None and nifty:
        try:
            contracts = hist.contracts(expiry, today)
        except Exception as err:
            out.notes.append(f"INDstocks contract list failed: {err}")
    strike_pool = {r.strike for r in eod_rows} or {k for k, _ in contracts}
    if not strike_pool or not math.isfinite(center):
        out.notes.append("Could not tell which strikes to use for this day.")
        return out
    strikes = _nearest(strike_pool, center, each_side)

    # Intraday option candles.
    series: dict[tuple[float, Kind], dict[datetime, dict]] = {}
    wanted = {(k, kind): contracts[(k, kind)] for k in strikes for kind in (Kind.UPPER, Kind.LOWER)
              if (k, kind) in contracts}
    avail["options_wanted"] = len(strikes) * 2
    if wanted:
        try:
            ids = list(wanted.values())
            got = (hist.expired_candles(ids, day, interval) if expiry < today
                   else hist.candles(ids, day, interval))
            for key, ident in wanted.items():
                if got.get(ident):
                    series[key] = _by_bucket(got[ident], cfg)
        except Exception as err:
            out.notes.append(f"INDstocks option candles failed: {err}")
    avail["options_intraday"] = len(series)
    if nifty and not series:
        out.notes.append("INDstocks has no 5-minute option prices for this day (only Nifty), "
                         "so History shows NSE's closing chain for it.")

    # Intraday snapshots: one at the open, then one at the end of each candle.
    if nifty and series:
        start_oi, oi_day = _previous_close_oi(day, expiry, http_get)
        avail["start_oi_from"] = oi_day.isoformat() if oi_day else None
        if oi_day is None:
            out.notes.append("No previous-day OI found, so intraday snapshots show OI as 0.")
        open_dt, close_dt = session_bounds(day, cfg)
        step = timedelta(minutes=interval)
        buckets = []
        slot = open_dt
        while slot < close_dt:
            buckets.append(slot)
            slot += step
        last_px: dict = {}
        vol: dict = {}
        spot = vix_now = math.nan

        def frame_at(ts: datetime, kind: str) -> tuple[ChainFrame, str]:
            rows = [ChainRow(expiry=expiry, strike=k, kind=kd, ltp=px, volume=vol.get((k, kd), 0.0),
                             oi=start_oi.get((k, kd), 0.0))
                    for (k, kd), px in sorted(last_px.items(), key=lambda kv: (kv[0][0], kv[0][1].value))]
            return ChainFrame(ts=ts, spot=spot, vix=vix_now, rows=rows, source=SOURCE_INTRADAY), kind

        first = buckets[0]
        if first in nifty:
            spot = _num(nifty[first].get("o"))
            vix_now = _num(vix[first].get("o")) if first in vix else math.nan
            for key, s in series.items():
                if first in s:
                    last_px[key] = _num(s[first].get("o"))
            if last_px:
                out.frames.append(frame_at(first, "intraday"))
        for b in buckets:
            if b in nifty:
                spot = _num(nifty[b].get("c"))
            if b in vix:
                vix_now = _num(vix[b].get("c"))
            for key, s in series.items():
                if b in s:
                    last_px[key] = _num(s[b].get("c"))
                    vol[key] = vol.get(key, 0.0) + max(_num(s[b].get("v")), 0.0)
            if last_px and math.isfinite(spot):
                out.frames.append(frame_at(b + step, "intraday"))

    # The closing chain from NSE.
    if eod_rows:
        avail["eod_chain"] = True
        spot_eod = (index.get("nifty") or {}).get("close", math.nan)
        if not math.isfinite(spot_eod):
            spot_eod = next((r.underlying for r in eod_rows if math.isfinite(r.underlying)), math.nan)
        vix_eod = (index.get("vix") or {}).get("close", math.nan)
        keep = set(strikes)
        rows = [ChainRow(expiry=r.expiry, strike=r.strike, kind=r.kind, ltp=r.close, volume=r.volume, oi=r.oi)
                for r in eod_rows if r.strike in keep]
        close_dt = session_bounds(day, cfg)[1]
        out.frames.append((ChainFrame(ts=close_dt + timedelta(minutes=cfg.eod_capture_delay_minutes),
                                      spot=spot_eod, vix=vix_eod, rows=rows, source=SOURCE_EOD), "eod"))
    elif out.frames:
        frame, _ = out.frames[-1]
        out.frames[-1] = (frame, "eod")   # no NSE file: the last candle's prices are the close
    return out


def describe(available: dict) -> str:
    """One line for the page, e.g. "Nifty 5-min ✓ · options 5-min 82/82 · NSE closing chain ✓"."""
    if not available:
        return ""
    mark = lambda ok: "✓" if ok else "✗"  # noqa: E731
    step = available.get("interval", 5)
    parts = [f"Nifty {step}-min {mark(available.get('nifty_intraday'))}",
             f"VIX {step}-min {mark(available.get('vix_intraday'))}"]
    wanted = available.get("options_wanted") or 0
    got = available.get("options_intraday") or 0
    parts.append(f"options {step}-min {got}/{wanted}" if wanted else f"options {step}-min ✗")
    parts.append(f"NSE closing chain {mark(available.get('eod_chain'))}")
    if available.get("start_oi_from"):
        parts.append(f"OI from {available['start_oi_from']} close")
    if available.get("expiry"):
        parts.append(f"expiry {available['expiry']}")
    return " · ".join(parts)


# ---- the day list: labels, arrival, keep, rotation -------------------------------------------

SCHEMA = """
CREATE TABLE IF NOT EXISTS history_days (
    day TEXT PRIMARY KEY,
    source TEXT NOT NULL,
    arrived_at TEXT NOT NULL,
    keep INTEGER NOT NULL DEFAULT 0,
    available TEXT
);
"""
LABELS = {"recorded": "Recorded", "fetched": "Fetched", "demo": "Demo"}


def _ensure(store) -> None:
    store.conn.executescript(SCHEMA)


def _guess_source(store, day: date) -> str:
    rows = store.conn.execute("SELECT DISTINCT source FROM snapshots WHERE ts_local LIKE ?",
                              (day.isoformat() + "%",)).fetchall()
    sources = {str(r["source"] or "") for r in rows}
    if sources and all(s.startswith("fetched") for s in sources):
        return "fetched"
    if sources and all(s == "synthetic" for s in sources):
        return "demo"
    return "recorded"


def register_day(store, day: date, source: str, now: datetime, available: dict | None = None,
                 replace: bool = False) -> None:
    """Note when a day arrived. Recording adds to a day without moving its arrival time."""
    _ensure(store)
    with store.conn:
        if replace:
            store.conn.execute(
                "INSERT INTO history_days (day, source, arrived_at, keep, available) VALUES (?, ?, ?, 0, ?) "
                "ON CONFLICT(day) DO UPDATE SET source = excluded.source, arrived_at = excluded.arrived_at, "
                "available = excluded.available",
                (day.isoformat(), source, now.isoformat(), json.dumps(available or {})))
        else:
            store.conn.execute(
                "INSERT OR IGNORE INTO history_days (day, source, arrived_at, keep, available) VALUES (?, ?, ?, 0, ?)",
                (day.isoformat(), source, now.isoformat(), json.dumps(available or {})))


def recent_days(today: date, cfg: Settings = DEFAULT, holidays=frozenset()) -> list[date]:
    """The last `history_recent_days` trading days, today included when it is one, oldest first."""
    return previous_trading_days(today, max(cfg.history_recent_days, 0), holidays) if cfg.history_recent_days else []


def _leaves_recent(day: date, cfg: Settings, holidays) -> date:
    """The first date on which `day` is no longer one of the last `history_recent_days` trading days."""
    out = day
    for _ in range(max(cfg.history_recent_days, 1)):
        out = next_operating_day(out, holidays)
    return out


def day_list(store, now: datetime, cfg: Settings = DEFAULT) -> list[dict]:
    """Every day History can show, newest first, with its label and when it will be removed."""
    _ensure(store)
    holidays = store.holidays()
    recent = {d.isoformat() for d in recent_days(now.date(), cfg, holidays)}
    known = {r["day"]: r for r in store.conn.execute("SELECT * FROM history_days").fetchall()}
    out = []
    for day in sorted(store.capture_days(), reverse=True):
        row = known.get(day.isoformat())
        if row is None:   # a day from before this list existed: it arrives now, so nothing vanishes at once
            register_day(store, day, _guess_source(store, day), now)
            row = store.conn.execute("SELECT * FROM history_days WHERE day = ?", (day.isoformat(),)).fetchone()
        arrived = datetime.fromisoformat(row["arrived_at"]).date()
        keep = bool(row["keep"])
        is_recent = day.isoformat() in recent
        expires = None
        if not keep:
            # A recent day goes once it is older than the last N trading days; any other day the day after it
            # arrived. Either way never on the day it arrived.
            gone = _leaves_recent(day, cfg, holidays) if is_recent else now.date() + timedelta(days=1)
            expires = max(gone, arrived + timedelta(days=1)).isoformat()
        available = json.loads(row["available"] or "{}")
        out.append({"day": day.isoformat(), "source": row["source"], "label": LABELS.get(row["source"], "Recorded"),
                    "arrived_at": row["arrived_at"], "keep": keep, "recent": is_recent, "expires": expires,
                    "available": available, "describe": describe(available)})
    return out


def set_keep(store, day: date, keep: bool) -> None:
    _ensure(store)
    with store.conn:
        cur = store.conn.execute("UPDATE history_days SET keep = ? WHERE day = ?", (int(bool(keep)), day.isoformat()))
    if cur.rowcount == 0:
        raise ValueError(f"no stored day {day.isoformat()}")


def delete_day(store, day: date) -> int:
    """Remove a day's snapshots (and its entry). Returns the number of snapshots removed."""
    _ensure(store)
    like = day.isoformat() + "%"
    with store.conn:
        ids = [r["capture_id"] for r in store.conn.execute(
            "SELECT capture_id FROM snapshots WHERE ts_local LIKE ?", (like,)).fetchall()]
        for i in range(0, len(ids), 500):
            chunk = ids[i:i + 500]
            marks = ",".join("?" * len(chunk))
            store.conn.execute(f"DELETE FROM chain_rows WHERE capture_id IN ({marks})", chunk)
        store.conn.execute("DELETE FROM snapshots WHERE ts_local LIKE ?", (like,))
        store.conn.execute("DELETE FROM market_ticks WHERE ts_local LIKE ?", (like,))
        store.conn.execute("DELETE FROM history_days WHERE day = ?", (day.isoformat(),))
    store._last_intraday = None
    return len(ids)


def rotate(store, now: datetime, cfg: Settings = DEFAULT) -> list[str]:
    """Remove the days that should go: not kept, not one of the last `history_recent_days` trading days, and
    not arrived today (a day fetched on demand stays until the next day). Returns the days removed."""
    removed = []
    today = now.date()
    for entry in day_list(store, now, cfg):
        if entry["keep"] or entry["recent"] or entry["day"] == today.isoformat():
            continue
        if datetime.fromisoformat(entry["arrived_at"]).date() < today:
            delete_day(store, date.fromisoformat(entry["day"]))
            removed.append(entry["day"])
    return removed


def save_fetched(store, fetched: FetchedDay, now: datetime) -> int:
    """Replace the day's snapshots with the fetched ones and note it as fetched."""
    if not fetched.frames:
        return 0
    delete_day(store, fetched.day)
    for frame, kind in fetched.frames:
        store.save_frame(frame, kind=kind)
    register_day(store, fetched.day, "fetched", now, fetched.available, replace=True)
    bar = fetched.index_bar
    if bar and not store.daily_bars(fetched.day, fetched.day):   # never replaces a bar already stored
        store.save_daily_bar(fetched.day, bar["open"], bar["high"], bar["low"], bar["close"],
                             bar.get("vix_close", math.nan), source=bar["source"])
    return len(fetched.frames)


__all__ = ["EodRow", "FetchedDay", "IndstocksHistory", "parse_bhavcopy", "nse_bhavcopy", "nse_index_close",
           "fetch_day", "describe", "register_day", "recent_days", "day_list", "set_keep", "delete_day", "rotate", "save_fetched"]
