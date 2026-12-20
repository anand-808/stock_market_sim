"""Feeds for the data logger, the simulator, and the live desk.

BrokerFeed is the contract: fetch_frame(now) returns a ChainFrame. Live broker feeds
also expose status(), search_instruments(), fetch_quote(), watch(), and live_ticks()
through a uniform provider interface so the UI and CLI stay broker-agnostic.

IndstocksFeed connects to Indstocks REST + WebSocket APIs (handling daily 07:00 IST
token expiry). Kite and Groww remain adapters ready to wire their client SDKs.
ManualFeed, FileFeed, and SyntheticFeed provide offline/simulated fallbacks.
"""
from __future__ import annotations

import base64
import csv
import io
import json
import logging
import math
import os
import random
import re
import threading
import time as _wallclock
from abc import ABC, abstractmethod
from datetime import date, datetime, time, timedelta
from pathlib import Path
from typing import Callable

from .clock import is_operating_day, localize, market_zone, now_local, session_bounds, tau_years
from .config import DEFAULT, Settings
from .model import ChainFrame, ChainRow, Kind, as_float, finite
from .underlyings import ACTIVE as _ACTIVE_UNDERLYING
from .pricing import black_76_value

log = logging.getLogger(__name__)


class BrokerError(RuntimeError):
    """Base error for live broker feed failures."""


class BrokerConfigError(BrokerError):
    """Raised when a broker is unknown, unimplemented, or missing required settings."""


class TokenExpiredError(BrokerError):
    """Raised when a broker access token is missing, past its daily expiry, or rejected (401/403)."""


class BrokerFeed(ABC):
    name = "feed"

    @abstractmethod
    def fetch_frame(self, now: datetime) -> ChainFrame:
        """Full chain snapshot with spot, futures and VIX as of `now`."""

    def fetch_tick(self, now: datetime) -> tuple[float, float, float] | None:
        """(spot, futures, VIX) for a light-weight tick; None when the feed has no cheap tick."""
        return None

    def fetch_global_cues(self, now: datetime) -> dict[str, float] | None:
        """{"gift_nifty": level, "us_close": level} for carry-trade decisions; None when unavailable."""
        return None

    def supports_live_stream(self) -> bool:
        """True when this feed can push/cache real-time updates (e.g. WebSocket)."""
        return False

    def status(self) -> dict:
        """Current connection, stream, and credential status for UI/monitoring."""
        return {
            "broker": self.name,
            "connected": True,
            "stream_active": False,
            "token_present": True,
            "token_status": "not_required",
            "token_expires_at": None,
            "last_tick_at": None,
            "last_error": None,
            "subscribed_count": 0,
        }

    def search_instruments(self, query: str, limit: int = 25) -> list[dict]:
        """Search stocks, indices, and option contracts matching `query`."""
        return []

    def fetch_quote(self, instrument: dict | str) -> dict:
        """Fetch latest quote for a single stock, index, or option contract."""
        raise NotImplementedError(f"{self.name}: live quote lookup is not implemented")

    def fetch_day_bar(self) -> dict | None:
        """Today's official Nifty open, high, low and close and the VIX close, as the exchange publishes them
        (read after the close). None when the feed cannot give them."""
        return None

    def watch(self, instruments: list[dict | str]) -> None:
        """Subscribe to real-time updates for the given instruments."""

    def live_ticks(self) -> dict[str, dict]:
        """Snapshot of latest cached real-time ticks keyed by instrument code."""
        return {}

    def close(self) -> None:
        """Release any background streams or network connections."""


def frame_from_payload(payload: dict, now: datetime, source: str) -> ChainFrame:
    """Normalise the generic payload both broker adapters must return.

    {
      "ts": "2026-12-01T10:15:00+05:30",    # optional, defaults to `now`
      "spot": 24350.5, "futures": 24410.0, "vix": 13.2,
      "rows": [
        {"expiry": "2026-12-02", "strike": 24300, "kind": "U", "ltp": 152.3,
         "bid": 152.0, "ask": 152.6, "bid_qty": 1500, "ask_qty": 900,
         "volume": 1830000, "oi": 5420000, "iv": 0.131},
        ...
      ]
    }
    """
    ts = datetime.fromisoformat(payload["ts"]) if payload.get("ts") else now
    rows = [ChainRow.from_record(r) for r in payload.get("rows", [])]
    return ChainFrame(
        ts=ts,
        spot=payload.get("spot"),
        rows=rows,
        futures=payload.get("futures"),
        vix=payload.get("vix"),
        source=source,
    )


class _APIFeed(BrokerFeed):
    """Shared shape of the broker adapters. Subclasses fill _fetch_payload."""

    def __init__(self, client=None, expiries: int = 2, strikes_each_side: int = 20):
        self.client = client
        self.expiries = expiries
        self.strikes_each_side = strikes_each_side

    def fetch_frame(self, now: datetime) -> ChainFrame:
        return frame_from_payload(self._fetch_payload(now), now, self.name)

    def _fetch_payload(self, now: datetime) -> dict:
        raise NotImplementedError(
            f"{self.name}: connect the broker API client here and return the payload "
            "shape documented in frame_from_payload (nearest `expiries` expiries, "
            "`strikes_each_side` strikes around the spot, both kinds)."
        )


class Kite(_APIFeed):
    name = "kite"


class Groww(_APIFeed):
    name = "groww"


# --------------------------------------------------------------------------------------------
# Indstocks live feed (REST option chain / quotes + WebSocket real-time ticks)
# --------------------------------------------------------------------------------------------

_MONTHS = {
    m: i
    for i, m in enumerate(
        ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"],
        1,
    )
}
_EXPIRY_FORMATS = (
    "%d %b %Y",
    "%m/%d/%Y %H:%M",
    "%m/%d/%Y %H:%M:%S",
    "%m/%d/%Y",
    "%Y-%m-%d %H:%M:%S",
    "%Y-%m-%d",
    "%d-%b-%Y",
    "%d-%B-%Y",
)
_OLD_OPT_RE = re.compile(r"^([A-Z]+)(\d{2})([A-Z]{3})(\d{2})(\d+(?:\.\d+)?)(CE|PE)$")


def parse_ws_message(raw) -> dict | None:
    """Decode Indstocks WebSocket frames (often JSON inside a JSON string)."""
    try:
        msg = json.loads(raw)
        if isinstance(msg, str):
            msg = json.loads(msg)
        return msg if isinstance(msg, dict) else None
    except (TypeError, ValueError):
        return None


def _parse_expiry(value) -> date | None:
    text = str(value or "").strip()
    if not text:
        return None
    for fmt in _EXPIRY_FORMATS:
        try:
            return datetime.strptime(text, fmt).date()
        except ValueError:
            continue
    try:
        return date.fromisoformat(text[:10])
    except ValueError:
        return None


def _decode_jwt_exp(token: str, cfg: Settings = DEFAULT) -> datetime | None:
    """Read an unverified JWT `exp` claim if the token is a JWT, purely for expiry display."""
    parts = token.strip().split(".")
    if len(parts) != 3:
        return None
    try:
        padded = parts[1] + "=" * (-len(parts[1]) % 4)
        payload = json.loads(base64.urlsafe_b64decode(padded.encode("ascii")).decode("utf-8"))
        exp = payload.get("exp")
        if isinstance(exp, (int, float)) and exp > 0:
            return datetime.fromtimestamp(float(exp), tz=market_zone(cfg))
    except Exception:
        return None
    return None


def next_daily_reset(issued_at: datetime, reset_clock: time = time(7, 0), cfg: Settings = DEFAULT) -> datetime:
    """Next daily token invalidation boundary (e.g. 07:00 IST for Indstocks)."""
    issued = localize(issued_at, cfg)
    boundary = datetime.combine(issued.date(), reset_clock, issued.tzinfo)
    if issued >= boundary:
        boundary += timedelta(days=1)
    return boundary


def _normalize_iv(raw) -> float:
    val = as_float(raw)
    if not finite(val) or val <= 0:
        return math.nan
    return val / 100.0 if val > 3.0 else val


def _pick(d: dict, *keys, default=None):
    for k in keys:
        if k in d and d[k] is not None and d[k] != "":
            return d[k]
    return default


def _first_number(d: dict, *keys) -> float:
    for k in keys:
        if k in d and d[k] is not None and d[k] != "":
            val = as_float(d[k])
            if finite(val):
                return val
    return math.nan


def _underlying_prefix(symbol: str) -> str:
    return re.split(r"[-\s\d]", symbol.strip().upper(), maxsplit=1)[0]


def _parse_instrument_row(row: dict, source: str) -> dict | None:
    """Normalise one CSV row from Indstocks `/market/instruments` across fno, index, equity."""
    sid = str(_pick(row, "SECURITY_ID", "security_id", "TOKEN", "token", default="")).strip()
    if not sid:
        return None
    exchange = str(_pick(row, "EXCH", "EXCHANGE", "EXCH_ID", "exchange", default="NSE")).strip().upper() or "NSE"

    if source == "index":
        sym = str(_pick(row, "TRADING_SYMBOL", "SYMBOL", "SEGMENT", "trading_symbol", "symbol", default="")).strip().upper()
        if not sym:
            return None
        name = str(_pick(row, "SYMBOL_NAME", "SEGMENT", "NAME", default=sym)).strip()
        ws_prefix = "NIDX" if exchange.startswith("N") else "BIDX"
        return {
            "id": sid,
            "symbol": sym,
            "name": name,
            "underlying": _underlying_prefix(sym),
            "segment": "INDEX",
            "exchange": exchange,
            "instrument_type": "INDEX",
            "expiry": None,
            "strike": None,
            "option_type": None,
            "ws_code": f"{ws_prefix}:{sid}",
            "rest_code": f"{ws_prefix}_{sid}",
        }

    sym = str(_pick(row, "TRADING_SYMBOL", "SYMBOL", "trading_symbol", "symbol", default="")).strip().upper()
    if not sym:
        return None
    name = str(_pick(row, "CUSTOM_SYMBOL", "SYMBOL_NAME", "NAME", "company_name", default=sym)).strip()

    if source == "fno":
        opt = str(_pick(row, "OPTION_TYPE", "option_type", default="")).strip().upper()
        if opt not in ("CE", "PE"):
            m_end = re.search(r"[\d-](CE|PE)$", sym)
            opt = m_end.group(1) if m_end else ""
        exp = _parse_expiry(_pick(row, "EXPIRY_CODE", "EXPIRY_DATE", "expiry"))
        strike = _first_number(row, "STRIKE_PRICE", "strike_price", "strike")
        m_old = _OLD_OPT_RE.match(sym)
        if m_old:
            _, yy, mon, dd, k, opt_m = m_old.groups()
            if exp is None and mon in _MONTHS:
                exp = date(2000 + int(yy), _MONTHS[mon], int(dd))
            if not finite(strike):
                strike = float(k)
            if not opt:
                opt = opt_m

        ws_prefix = "BFO" if exchange.startswith("B") else "NFO"
        inst_type = "OPT" if opt in ("CE", "PE") else str(_pick(row, "INSTRUMENT_TYPE", "INSTRUMENT", default="FUT")).upper()
        return {
            "id": sid,
            "symbol": sym,
            "name": name,
            "underlying": _underlying_prefix(sym),
            "segment": "FNO",
            "exchange": exchange,
            "instrument_type": inst_type,
            "expiry": exp.isoformat() if exp else None,
            "strike": float(strike) if finite(strike) and strike > 0 else None,
            "option_type": opt or None,
            "ws_code": f"{ws_prefix}:{sid}",
            "rest_code": f"{ws_prefix}_{sid}",
        }

    ws_prefix = "BSE" if exchange.startswith("B") else "NSE"
    return {
        "id": sid,
        "symbol": sym,
        "name": name,
        "underlying": _underlying_prefix(sym),
        "segment": "EQUITY",
        "exchange": exchange,
        "instrument_type": "EQ",
        "expiry": None,
        "strike": None,
        "option_type": None,
        "ws_code": f"{ws_prefix}:{sid}",
        "rest_code": f"{ws_prefix}_{sid}",
    }


class IndstocksFeed(_APIFeed):
    """Live broker adapter for Indstocks REST + WebSocket APIs.

    * Handles daily 07:00 IST token expiry and 401/403 rejections cleanly.
    * Maintains a background WebSocket stream for subscribed underlying, option contracts,
      and searched/watched equities or options.
    * Overlays live WebSocket ticks onto REST option chain snapshots in `fetch_frame`.
    """

    name = "indstocks"
    BASE_URL = "https://api.indstocks.com"
    WS_URL = "wss://ws-prices.indstocks.com/api/v1/ws/prices"
    NIFTY_INDEX_ID = "40000001"
    INDEX_IDS = {"NIFTY": "40000001", "BANKNIFTY": "40000003"}   # NIDX scrip ids of the option underlyings
    # The index strip at the top of the market page: (key, name, REST scrip code).
    INDEX_QUOTES = (("NIFTY", "Nifty 50", "NIDX_40000001"), ("BANKNIFTY", "Bank Nifty", "NIDX_40000003"),
                    ("SENSEX", "Sensex", "BIDX_40000006"))
    TOKEN_RESET_CLOCK = time(7, 0)

    def __init__(
        self,
        token: str | None = None,
        underlying: str | None = None,
        underlying_id: str | None = None,
        expiries: int = 2,
        strikes_each_side: int = 20,
        cache_dir: str | Path = "data/instruments",
        token_set_at: datetime | None = None,
        cfg: Settings = DEFAULT,
        http_get: Callable | None = None,
        ws_factory: Callable | None = None,
        on_tick: Callable[[dict], None] | None = None,
        auto_stream: bool = True,
    ):
        super().__init__(client=None, expiries=expiries, strikes_each_side=strikes_each_side)
        self.cfg = cfg
        self.underlying = (underlying or _ACTIVE_UNDERLYING.fo_symbol).upper()
        self.underlying_id = str(underlying_id or self.INDEX_IDS.get(self.underlying, self.NIFTY_INDEX_ID))
        self.cache_dir = Path(cache_dir)
        self._http_get = http_get
        self._sleep = _wallclock.sleep   # replaced in tests
        self._ws_factory = ws_factory
        self._on_tick = on_tick
        self.auto_stream = auto_stream

        self._lock = threading.RLock()
        self._instruments: list[dict] = []
        self._by_id: dict[str, dict] = {}
        self._by_rest_code: dict[str, dict] = {}
        self._by_ws_code: dict[str, dict] = {}
        self._fno_contracts: dict[tuple[date, float, Kind], dict] = {}
        self._vix_id: str | None = "40000107"
        self._fut_id: str | None = None
        self._instruments_day: date | None = None

        self._ticks: dict[str, dict] = {}
        self._watched: set[str] = {f"NIDX:{self.underlying_id}"} | {c.replace("_", ":") for _, _, c in self.INDEX_QUOTES}
        self.extra_expiries: set[date] = set()   # later expiries the page asked for, fetched with the nearest ones
        self._index_prev: dict[str, float] = {}  # previous closes of the index strip (they do not change in a day)
        self._ws = None
        self._ws_thread: threading.Thread | None = None
        self._ws_stop = threading.Event()
        self._stream_connected = False
        self._last_tick_at: datetime | None = None
        self._last_error: str | None = None
        self._token_rejected = False

        self.token = ""
        self.token_set_at: datetime | None = None
        self.token_expires_at: datetime | None = None

        initial_token = (token if token is not None else os.environ.get("INDSTOCKS_TOKEN", "")).strip()
        if initial_token:
            self.set_token(initial_token, set_at=token_set_at, start_stream=False)

    # ---- token lifecycle -----------------------------------------------------------------

    def set_token(
        self,
        token: str,
        set_at: datetime | None = None,
        start_stream: bool | None = None,
    ) -> None:
        cleaned = str(token or "").strip()
        if not cleaned:
            raise BrokerConfigError("Indstocks token cannot be empty")
        now = localize(set_at or now_local(self.cfg), self.cfg)
        daily_exp = next_daily_reset(now, self.TOKEN_RESET_CLOCK, self.cfg)
        jwt_exp = _decode_jwt_exp(cleaned, self.cfg)
        expires_at = min(daily_exp, jwt_exp) if jwt_exp is not None else daily_exp
        with self._lock:
            self.stop_stream()
            self.token = cleaned
            self.token_set_at = now
            self.token_expires_at = expires_at
            self._token_rejected = False
            self._last_error = None
        should_stream = self.auto_stream if start_stream is None else start_stream
        if should_stream and not self.is_token_expired(now):
            self.start_stream()

    def token_status(self, now: datetime | None = None) -> str:
        if not self.token:
            return "missing"
        if self._token_rejected:
            return "expired"
        current = localize(now or now_local(self.cfg), self.cfg)
        if self.token_expires_at is not None and current >= self.token_expires_at:
            return "expired"
        return "active"

    def is_token_expired(self, now: datetime | None = None) -> bool:
        return self.token_status(now) != "active"

    def _require_token(self, now: datetime | None = None) -> str:
        status = self.token_status(now)
        if status == "missing":
            raise TokenExpiredError("Indstocks access token is missing. Enter today's token in Broker settings.")
        if status == "expired":
            raise TokenExpiredError(
                "Indstocks access token has expired (tokens expire daily at 07:00 IST). "
                "Please enter today's new token in Broker settings."
            )
        return self.token

    def _mark_token_rejected(self, detail: str = "") -> None:
        with self._lock:
            self._token_rejected = True
            self._stream_connected = False
            self._last_error = detail or "Token rejected (401/403) — enter today's fresh token."
            self._ws_stop.set()

    def status(self) -> dict:
        with self._lock:
            t_status = self.token_status()
            masked = f"••••{self.token[-6:]}" if len(self.token) >= 6 else ("••••" if self.token else "")
            return {
                "broker": self.name,
                "label": BROKER_SPECS[self.name]["label"],
                "connected": t_status == "active" and (self._stream_connected or self._last_error is None),
                "stream_active": self._stream_connected and not self._ws_stop.is_set(),
                "token_present": bool(self.token),
                "token_masked": masked,
                "token_status": t_status,
                "token_set_at": self.token_set_at.isoformat() if self.token_set_at else None,
                "token_expires_at": self.token_expires_at.isoformat() if self.token_expires_at else None,
                "daily_token_expiry": "07:00 IST",
                "last_tick_at": self._last_tick_at.isoformat() if self._last_tick_at else None,
                "last_error": self._last_error,
                "subscribed_count": len(self._watched),
                "instruments_loaded": len(self._instruments),
            }

    # ---- HTTP client ---------------------------------------------------------------------

    RATE_LIMIT_RETRIES = (1.0, 2.5, 5.0)   # seconds to wait after each HTTP 429 before trying again
    EXPIRY_GAP_SECONDS = 0.35               # pause between the option-chain calls of one snapshot

    def _get(self, path: str, params: dict | None = None, timeout: float = 20.0):
        token = self._require_token()
        for wait in (*self.RATE_LIMIT_RETRIES, None):
            if self._http_get is not None:
                resp = self._http_get(self.BASE_URL + path, headers={"Authorization": token}, params=params, timeout=timeout)
            else:
                # One kept-open HTTPS connection to the broker: a new TCP and TLS handshake for every call costs a
                # round trip or three and noticeable CPU on a small cloud server.
                session = getattr(self, "_http_session", None)
                if session is None:
                    import requests

                    session = self._http_session = requests.Session()
                resp = session.get(
                    self.BASE_URL + path,
                    headers={"Authorization": token},
                    params=params,
                    timeout=timeout,
                )
            if getattr(resp, "status_code", 200) != 429 or wait is None:
                break
            # Rate limited: wait (as the broker asks, when it says) and try again.
            try:
                asked = float((getattr(resp, "headers", None) or {}).get("Retry-After") or 0)
            except (TypeError, ValueError):
                asked = 0.0
            self._sleep(min(max(wait, asked), 10.0))
        if getattr(resp, "status_code", 200) in (401, 403):
            self._mark_token_rejected(f"HTTP {resp.status_code}: token rejected or expired")
            raise TokenExpiredError(
                "Indstocks rejected the token (401/403). Tokens expire daily at 07:00 IST — enter a fresh token."
            )
        if getattr(resp, "status_code", 200) != 200:
            text = getattr(resp, "text", "")[:200]
            raise BrokerError(f"Indstocks {path} failed: HTTP {resp.status_code} {text}")
        return resp

    # ---- instrument master & search ------------------------------------------------------

    def _load_source_csv(self, source: str, day: date) -> str | None:
        self.cache_dir.mkdir(parents=True, exist_ok=True)
        cache_file = self.cache_dir / f"indstocks_{source}_{day.isoformat()}.csv"
        if cache_file.exists():
            return cache_file.read_text(encoding="utf-8", errors="replace")
        try:
            resp = self._get("/market/instruments", params={"source": source}, timeout=45.0)
        except TokenExpiredError:
            raise
        except Exception as err:
            if source in ("fno", "index"):
                raise
            log.debug("Optional Indstocks instrument source %s unavailable: %s", source, err)
            return None
        text = resp.text
        cache_file.write_text(text, encoding="utf-8")
        return text

    def ensure_instruments(self, now: datetime | None = None) -> None:
        day = localize(now or now_local(self.cfg), self.cfg).date()
        with self._lock:
            if self._instruments_day == day and self._instruments:
                return
        items: list[dict] = []
        by_id: dict[str, dict] = {}
        by_rest: dict[str, dict] = {}
        by_ws: dict[str, dict] = {}
        fno_map: dict[tuple[date, float, Kind], dict] = {}

        for source in ("index", "equity", "fno"):
            text = self._load_source_csv(source, day)
            if not text:
                continue
            for raw in csv.DictReader(io.StringIO(text)):
                inst = _parse_instrument_row(raw, source)
                if not inst:
                    continue
                items.append(inst)
                by_id[inst["id"]] = inst
                by_rest[inst["rest_code"]] = inst
                by_ws[inst["ws_code"]] = inst
                if (
                    inst["segment"] == "FNO"
                    and inst["underlying"] == self.underlying
                    and inst["option_type"] in ("CE", "PE")
                    and inst["expiry"]
                    and inst["strike"]
                ):
                    kind = Kind.UPPER if inst["option_type"] == "CE" else Kind.LOWER
                    fno_map[(date.fromisoformat(inst["expiry"]), float(inst["strike"]), kind)] = inst

        with self._lock:
            self._instruments = items
            self._by_id = by_id
            self._by_rest_code = by_rest
            self._by_ws_code = by_ws
            self._fno_contracts = fno_map
            self._instruments_day = day
            vix_inst = next((i for i in items if i["segment"] == "INDEX" and "VIX" in i["symbol"]), None)
            if vix_inst:
                self._vix_id = vix_inst["id"]
                self._watched.add(vix_inst["ws_code"])
            today_iso = day.isoformat()
            futs = [
                i for i in items
                if i["segment"] == "FNO"
                and i["underlying"] == self.underlying
                and i["instrument_type"] == "FUT"
                and i.get("expiry")
                and i["expiry"] >= today_iso
            ]
            futs.sort(key=lambda i: i["expiry"])
            if futs:
                self._fut_id = futs[0]["id"]
                self._watched.add(futs[0]["ws_code"])

    def _resolve_instrument(self, ref: dict | str) -> dict | None:
        if isinstance(ref, dict) and ref.get("ws_code"):
            return ref
        key = str(ref).strip()
        with self._lock:
            return (
                self._by_ws_code.get(key)
                or self._by_rest_code.get(key)
                or self._by_id.get(key)
            )

    def search_instruments(self, query: str, limit: int = 25) -> list[dict]:
        q = str(query or "").strip().upper()
        if not q:
            return []
        self._require_token()
        self.ensure_instruments()
        terms = [t for t in re.split(r"\s+", q) if t]
        today_iso = now_local(self.cfg).date().isoformat()
        scored: list[tuple[int, str, float, str, dict]] = []
        with self._lock:
            pool = list(self._instruments)
            spot_tick = self._ticks.get(self.underlying_id)
            spot_hint = spot_tick.get("ltp") if spot_tick else None
        for inst in pool:
            if inst.get("expiry") and inst["expiry"] < today_iso:
                continue
            hay = " ".join(
                str(x)
                for x in (
                    inst["symbol"],
                    inst["name"],
                    inst["underlying"],
                    inst.get("strike") or "",
                    inst.get("option_type") or "",
                    inst.get("expiry") or "",
                    inst["segment"],
                )
            ).upper()
            if not all(t in hay for t in terms):
                continue
            sym = inst["symbol"]
            is_spot_seg = inst["segment"] in ("EQUITY", "INDEX")
            if sym == q or (inst["underlying"] == q and is_spot_seg):
                rank = 0
            elif is_spot_seg and sym.startswith(terms[0]):
                rank = 1
            elif is_spot_seg:
                rank = 2
            elif sym.startswith(terms[0]):
                rank = 3
            else:
                rank = 4
            dist = abs(float(inst["strike"]) - float(spot_hint)) if (spot_hint and inst.get("strike")) else 0.0
            scored.append((rank, inst.get("expiry") or "", dist, sym, inst))
        scored.sort(key=lambda item: (item[0], item[1], item[2], item[3]))
        return [item[4] for item in scored[:limit]]

    # ---- WebSocket real-time streaming ---------------------------------------------------

    def supports_live_stream(self) -> bool:
        return True

    def watch(self, instruments: list[dict | str]) -> None:
        new_codes: list[str] = []
        with self._lock:
            for ref in instruments:
                if isinstance(ref, dict):
                    code = ref.get("ws_code")
                    if ref.get("id") and code:
                        self._by_id.setdefault(str(ref["id"]), ref)
                        self._by_ws_code.setdefault(code, ref)
                else:
                    inst = self._resolve_instrument(ref)
                    code = inst["ws_code"] if inst else str(ref).strip()
                if code and code not in self._watched:
                    self._watched.add(code)
                    new_codes.append(code)
            ws = self._ws
            connected = self._stream_connected
        if ws is not None and connected and new_codes:
            try:
                ws.send(json.dumps({"action": "subscribe", "mode": "quote", "instruments": new_codes}))
            except Exception as err:
                log.debug("WS incremental subscribe failed: %s", err)

    def start_stream(self) -> None:
        with self._lock:
            if self.is_token_expired():
                return
            if self._ws_thread is not None and self._ws_thread.is_alive():
                return
            self._ws_stop.clear()
            self._ws_thread = threading.Thread(target=self._run_stream, name="indstocks-ws", daemon=True)
            self._ws_thread.start()

    def stop_stream(self) -> None:
        self._ws_stop.set()
        with self._lock:
            ws = self._ws
            self._stream_connected = False
        if ws is not None:
            try:
                ws.close()
            except Exception:
                pass

    def close(self) -> None:
        self.stop_stream()

    def _handle_ws_raw(self, raw) -> None:
        msg = parse_ws_message(raw)
        if not msg:
            return
        inst_id = msg.get("instrument")
        data = msg.get("data")
        if inst_id is None or not isinstance(data, dict):
            return
        sid = str(inst_id).strip()
        ltp = _first_number(data, "ltp", "live_price", "last_price", "close")
        now_dt = now_local(self.cfg)
        ts_ms = msg.get("timestamp")
        lag_ms = int(_wallclock.time() * 1000 - float(ts_ms)) if ts_ms else None
        tick = {
            "id": sid,
            "ltp": ltp if finite(ltp) else None,
            "bid": _first_number(data, "bid", "bid_price", "best_bid_price", "top_bid_price"),
            "ask": _first_number(data, "ask", "ask_price", "best_ask_price", "top_ask_price"),
            "bid_qty": _first_number(data, "bid_qty", "best_bid_quantity", "top_bid_quantity"),
            "ask_qty": _first_number(data, "ask_qty", "best_ask_quantity", "top_ask_quantity"),
            "volume": _first_number(data, "volume", "vol", "volume_traded"),
            "oi": _first_number(data, "oi", "open_interest"),
            "high": _first_number(data, "high", "day_high"),
            "low": _first_number(data, "low", "day_low"),
            "prev_close": _first_number(data, "prev_close", "previous_close"),
            "iv": _normalize_iv(data.get("iv")),
            "lag_ms": lag_ms,
            "ts": now_dt.isoformat(),
        }
        # Clean non-finite numbers to None for JSON safety.
        for k, v in list(tick.items()):
            if isinstance(v, float) and not math.isfinite(v):
                tick[k] = None
        with self._lock:
            meta = self._by_id.get(sid)
            if meta:
                tick["symbol"] = meta["symbol"]
                tick["ws_code"] = meta["ws_code"]
                tick["rest_code"] = meta["rest_code"]
            prev = self._ticks.get(sid)
            if prev:
                if tick["ltp"] is None:
                    tick["ltp"] = prev.get("ltp")
                if tick["prev_close"] is None:
                    tick["prev_close"] = prev.get("prev_close")
            self._ticks[sid] = tick
            self._last_tick_at = now_dt
            self._last_error = None
        if self._on_tick is not None:
            try:
                self._on_tick(tick)
            except Exception:
                pass

    def _run_stream(self) -> None:
        backoff = 1.0
        while not self._ws_stop.is_set():
            if self.is_token_expired():
                self._mark_token_rejected("Token expired (07:00 IST). Enter a new token.")
                break
            token = self.token

            def on_open(ws):
                with self._lock:
                    self._stream_connected = True
                    self._last_error = None
                    instruments = sorted(self._watched)
                if instruments:
                    ws.send(json.dumps({"action": "subscribe", "mode": "quote", "instruments": instruments}))

            def on_message(ws, raw):
                self._handle_ws_raw(raw)

            def on_error(ws, err):
                status_code = getattr(err, "status_code", None)
                if status_code in (401, 403):
                    self._mark_token_rejected(
                        f"WebSocket rejected token (HTTP {status_code}). Enter today's new token."
                    )
                else:
                    with self._lock:
                        self._last_error = str(err)

            def on_close(ws, code, reason):
                with self._lock:
                    self._stream_connected = False

            connected_at = _wallclock.time()
            try:
                if self._ws_factory is not None:
                    ws = self._ws_factory(
                        self.WS_URL,
                        header=[f"Authorization: {token}"],
                        on_open=on_open,
                        on_message=on_message,
                        on_error=on_error,
                        on_close=on_close,
                    )
                else:
                    import websocket

                    ws = websocket.WebSocketApp(
                        self.WS_URL,
                        header=[f"Authorization: {token}"],
                        on_open=on_open,
                        on_message=on_message,
                        on_error=on_error,
                        on_close=on_close,
                    )
                with self._lock:
                    self._ws = ws
                ws.run_forever(ping_interval=20, ping_timeout=10)
            except Exception as err:
                with self._lock:
                    self._last_error = str(err)
                    self._stream_connected = False
            if self._ws_stop.is_set():
                break
            if _wallclock.time() - connected_at > 60:
                backoff = 1.0
            self._ws_stop.wait(backoff)
            backoff = min(backoff * 2.0, 30.0)

    def live_ticks(self) -> dict[str, dict]:
        with self._lock:
            return {k: dict(v) for k, v in self._ticks.items()}

    # ---- single quote lookup -------------------------------------------------------------

    def fetch_day_bar(self) -> dict | None:
        """Nifty's day open, high, low and last price and the India VIX last price from /market/quotes/full
        (the exchange's own figures; after the close the last price is the close)."""
        self._require_token()
        nifty, vix = f"NIDX_{self.underlying_id}", f"NIDX_{self._vix_id or '40000107'}"
        resp = self._get("/market/quotes/full", params={"scrip-codes": f"{nifty},{vix}"}, timeout=15.0)
        data = (resp.json() or {}).get("data") or {}
        n, v = data.get(nifty) or {}, data.get(vix) or {}
        bar = {"open": _first_number(n, "day_open", "open"), "high": _first_number(n, "day_high", "high"),
               "low": _first_number(n, "day_low", "low"), "close": _first_number(n, "live_price", "ltp", "close"),
               "prev_close": _first_number(n, "prev_close"), "vix_close": _first_number(v, "live_price", "ltp")}
        if not all(finite(bar[k]) and bar[k] > 0 for k in ("open", "high", "low", "close")):
            return None
        if not bar["low"] <= min(bar["open"], bar["close"]) <= max(bar["open"], bar["close"]) <= bar["high"]:
            return None
        return bar

    def fetch_quote(self, instrument: dict | str) -> dict:
        self._require_token()
        inst = self._resolve_instrument(instrument)
        if inst is None:
            raw = str(instrument).strip()
            rest_code = raw.replace(":", "_")
            ws_code = raw.replace("_", ":")
            sid = raw.split(":")[-1].split("_")[-1]
            inst = {"id": sid, "symbol": raw, "name": raw, "segment": "", "exchange": "", "ws_code": ws_code, "rest_code": rest_code}

        self.watch([inst])
        if self.auto_stream:
            self.start_stream()

        with self._lock:
            cached = dict(self._ticks[inst["id"]]) if inst["id"] in self._ticks else None

        # Always try REST quote if cache lacks a price or to hydrate metadata (change, prev close, etc.).
        rest_data = {}
        for endpoint in ("/market/quotes/full", "/market/quotes/ltp"):
            try:
                resp = self._get(endpoint, params={"scrip-codes": inst["rest_code"]}, timeout=15.0)
                body = resp.json()
                data_map = body.get("data") if isinstance(body, dict) else None
                if isinstance(data_map, dict) and inst["rest_code"] in data_map:
                    rest_data = data_map[inst["rest_code"]] or {}
                    break
            except TokenExpiredError:
                raise
            except Exception as err:
                log.debug("Indstocks quote %s failed for %s: %s", endpoint, inst["rest_code"], err)

        ltp = (cached or {}).get("ltp")
        if ltp is None:
            v = _first_number(rest_data, "live_price", "ltp", "last_price", "close")
            ltp = v if finite(v) else None
        prev_close = _first_number(rest_data, "prev_close", "previous_close", "previous_close_price")
        if not finite(prev_close) and cached and cached.get("prev_close") is not None:
            prev_close = float(cached["prev_close"])
        change = (ltp - prev_close) if (ltp is not None and finite(prev_close) and prev_close > 0) else None
        change_pct = (change / prev_close * 100.0) if (change is not None and finite(prev_close) and prev_close > 0) else None

        # Top-of-queue bid and ask from the depth block of /market/quotes/full, when present.
        depth_bid = depth_ask = math.nan
        depth_root = rest_data.get("market_depth") if isinstance(rest_data, dict) else None
        if isinstance(depth_root, dict):
            book = depth_root.get(inst["rest_code"]) or next(iter(depth_root.values()), None)
            if isinstance(book, dict) and isinstance(book.get("depth"), list) and book["depth"]:
                top = book["depth"][0] or {}
                depth_bid = as_float((top.get("buy") or {}).get("price"))
                depth_ask = as_float((top.get("sell") or {}).get("price"))

        def _num_or_none(val):
            return float(val) if isinstance(val, (int, float)) and math.isfinite(val) else None

        return {
            **inst,
            "ltp": _num_or_none(ltp),
            "prev_close": _num_or_none(prev_close),
            "change": _num_or_none(change),
            "change_pct": _num_or_none(change_pct),
            "bid": (cached or {}).get("bid") or _num_or_none(_first_number(rest_data, "bid", "bid_price", "best_bid_price", "top_bid_price")) or _num_or_none(depth_bid),
            "ask": (cached or {}).get("ask") or _num_or_none(_first_number(rest_data, "ask", "ask_price", "best_ask_price", "top_ask_price")) or _num_or_none(depth_ask),
            "volume": (cached or {}).get("volume") or _num_or_none(_first_number(rest_data, "volume", "volume_traded")),
            "oi": (cached or {}).get("oi") or _num_or_none(_first_number(rest_data, "oi", "open_interest")),
            "high": (cached or {}).get("high") or _num_or_none(_first_number(rest_data, "high", "day_high")),
            "low": (cached or {}).get("low") or _num_or_none(_first_number(rest_data, "low", "day_low")),
            "lag_ms": (cached or {}).get("lag_ms"),
            "ts": (cached or {}).get("ts") or now_local(self.cfg).isoformat(),
            "stream": "websocket" if cached and cached.get("ltp") is not None else "rest",
        }

    # ---- full option chain snapshot ------------------------------------------------------

    def _upcoming_expiries(self, now: datetime) -> list[date]:
        now = localize(now, self.cfg)
        with self._lock:
            all_exp = sorted({exp for (exp, _, _) in self._fno_contracts})
        live = [exp for exp in all_exp if tau_years(now, exp, self.cfg) > 0]
        return live[: self.expiries] + sorted(e for e in self.extra_expiries if e in live[self.expiries:])

    def available_expiries(self, now: datetime) -> list[date]:
        """Every option expiry still running, from the instrument master (fetched or not)."""
        now = localize(now, self.cfg)
        self.ensure_instruments(now)
        with self._lock:
            all_exp = sorted({exp for (exp, _, _) in self._fno_contracts})
        return [exp for exp in all_exp if tau_years(now, exp, self.cfg) > 0]

    def fetch_indices(self) -> list[dict]:
        """Nifty 50, Bank Nifty and Sensex: live price (the stream's last tick, else REST) and the day's change."""
        self._require_token()
        rest: dict = {}
        try:
            resp = self._get("/market/quotes/full",
                             params={"scrip-codes": ",".join(c for _, _, c in self.INDEX_QUOTES)}, timeout=10.0)
            body = resp.json()
            rest = (body.get("data") if isinstance(body, dict) else None) or {}
        except TokenExpiredError:
            raise
        except Exception as err:
            log.debug("Indstocks index quotes failed: %s", err)
        out = []
        for key, name, code in self.INDEX_QUOTES:
            sid = code.split("_")[1]
            with self._lock:
                tick = dict(self._ticks.get(sid) or {})
            data = rest.get(code) or {}
            ltp = tick.get("ltp")
            if ltp is None:
                v = _first_number(data, "live_price", "ltp", "last_price")
                ltp = v if finite(v) else None
            prev = _first_number(data, "prev_close", "previous_close", "previous_close_price")
            if not finite(prev):
                prev = tick.get("prev_close") or self._index_prev.get(key, math.nan)
            if finite(prev) and prev > 0:
                self._index_prev[key] = prev
            else:
                prev = None
            change = ltp - prev if ltp is not None and prev else None
            th, tl = tick.get("high"), tick.get("low")      # the stream's day high/low, when it sends them
            day = {"open": _first_number(data, "open", "day_open", "open_price"),
                   "high": th if isinstance(th, (int, float)) and finite(th)
                   else _first_number(data, "high", "day_high", "high_price"),
                   "low": tl if isinstance(tl, (int, float)) and finite(tl)
                   else _first_number(data, "low", "day_low", "low_price")}
            out.append({"key": key, "name": name, "ltp": ltp, "prev_close": prev, "change": change,
                        "change_pct": change / prev * 100.0 if change is not None else None,
                        **{k: v if finite(v) else None for k, v in day.items()}})
        if any(it["open"] is None or it["high"] is None or it["low"] is None for it in out):
            bars = self._index_day_bars()
            for it in out:
                bar = bars.get(it["key"]) or {}
                for k in ("open", "high", "low"):
                    if it[k] is None and finite(bar.get(k, math.nan)):
                        it[k] = bar[k]
        return out

    def _index_day_bars(self) -> dict[str, dict]:
        """Today's open, high and low of each strip index from its 5-minute candles (cached a minute): for when the
        quote does not carry them. {} before the open, on a closed day, or when the call fails."""
        now = now_local(self.cfg)
        cached = getattr(self, "_index_bars_cache", None)
        if cached and _wallclock.monotonic() - cached[0] < 60.0 and cached[2] == now.date():
            return cached[1]
        out: dict[str, dict] = {}
        open_dt, _ = session_bounds(now.date(), self.cfg)
        if now.weekday() < 5 and now >= open_dt:
            try:
                codes = {code: key for key, _, code in self.INDEX_QUOTES}
                resp = self._get("/market/historical/5minute", params={
                    "scrip-codes": ",".join(codes), "start_time": int(open_dt.timestamp() * 1000),
                    "end_time": int(now.timestamp() * 1000)}, timeout=10.0)
                data = (resp.json() or {}).get("data") or {}
                for code, key in codes.items():
                    candles = (data.get(code) or {}).get("candles") or []
                    if candles:
                        candles = sorted(candles, key=lambda c: c.get("ts", 0))
                        out[key] = {"open": as_float(candles[0].get("o")),
                                    "high": max(as_float(c.get("h")) for c in candles),
                                    "low": min(as_float(c.get("l")) for c in candles)}
            except TokenExpiredError:
                raise
            except Exception as err:
                log.debug("Indstocks index candles failed: %s", err)
        self._index_bars_cache = (_wallclock.monotonic(), out, now.date())
        return out

    def _extract_chain_payload(self, data: dict, expiry: date, rows_out: list[dict], watch_list: list[dict]) -> tuple[float, float, float]:
        spot = _first_number(data, "underlying_ltp", "spot", "spot_price")
        futures = _first_number(data, "futures", "future_ltp", "futures_ltp")
        vix = _first_number(data, "vix", "india_vix")
        inner = data.get("data") if isinstance(data.get("data"), dict) else None
        if inner:
            if not finite(spot):
                spot = _first_number(inner, "underlying_ltp", "spot", "spot_price")
            if not finite(futures):
                futures = _first_number(inner, "futures", "future_ltp", "futures_ltp")
            if not finite(vix):
                vix = _first_number(inner, "vix", "india_vix")

        raw_entries = None
        for container in (data, inner or {}):
            for key in ("strikes", "option_chain", "chain", "rows", "data"):
                cand = container.get(key)
                if isinstance(cand, list):
                    raw_entries = cand
                    break
                if isinstance(cand, dict) and key == "strikes":
                    raw_entries = [
                        {"strike_price": k, **v} if isinstance(v, dict) else {}
                        for k, v in cand.items()
                    ]
                    break
            if raw_entries is not None:
                break
        if raw_entries is None and isinstance(data.get("data"), list):
            raw_entries = data["data"]

        with self._lock:
            ticks = dict(self._ticks)
            fno_map = self._fno_contracts

        def add_option_row(strike_val: float, kind: Kind, item: dict) -> None:
            if not isinstance(item, dict) or not finite(strike_val):
                return
            sid = str(_pick(item, "security_id", "SECURITY_ID", "token", default="")).strip()
            contract = fno_map.get((expiry, strike_val, kind))
            if not sid and contract:
                sid = contract["id"]
            if contract:
                watch_list.append(contract)
            tick = ticks.get(sid) if sid else None

            has_ws_ltp = tick is not None and tick.get("ltp") is not None
            ltp = tick["ltp"] if has_ws_ltp else _first_number(item, "ltp", "last_price", "live_price")
            bid = tick["bid"] if tick and tick.get("bid") is not None else (math.nan if has_ws_ltp else _first_number(item, "top_bid_price", "bid", "bid_price", "best_bid_price"))
            ask = tick["ask"] if tick and tick.get("ask") is not None else (math.nan if has_ws_ltp else _first_number(item, "top_ask_price", "ask", "ask_price", "best_ask_price"))
            bid_qty = tick["bid_qty"] if tick and tick.get("bid_qty") is not None else _first_number(item, "top_bid_quantity", "bid_qty", "best_bid_quantity")
            ask_qty = tick["ask_qty"] if tick and tick.get("ask_qty") is not None else _first_number(item, "top_ask_quantity", "ask_qty", "best_ask_quantity")
            volume = tick["volume"] if tick and tick.get("volume") is not None else _first_number(item, "volume", "vol", "volume_traded")
            oi = tick["oi"] if tick and tick.get("oi") is not None else _first_number(item, "oi", "open_interest")
            iv = tick["iv"] if tick and tick.get("iv") is not None else _normalize_iv(_pick(item, "iv", "implied_volatility"))

            rows_out.append({
                "expiry": expiry.isoformat(),
                "strike": float(strike_val),
                "kind": kind.value,
                "ltp": ltp,
                "bid": bid,
                "ask": ask,
                "bid_qty": 0.0 if not finite(bid_qty) else bid_qty,
                "ask_qty": 0.0 if not finite(ask_qty) else ask_qty,
                "volume": 0.0 if not finite(volume) else volume,
                "oi": 0.0 if not finite(oi) else oi,
                "iv": iv,
            })

        for entry in raw_entries or []:
            if not isinstance(entry, dict):
                continue
            strike = _first_number(entry, "strike", "strike_price", "STRIKE_PRICE")
            if any(k in entry for k in ("ce", "CE", "call", "CALL", "pe", "PE", "put", "PUT")):
                ce = _pick(entry, "ce", "CE", "call", "CALL")
                pe = _pick(entry, "pe", "PE", "put", "PUT")
                if isinstance(ce, dict):
                    add_option_row(strike, Kind.UPPER, ce)
                if isinstance(pe, dict):
                    add_option_row(strike, Kind.LOWER, pe)
            else:
                opt_raw = str(_pick(entry, "option_type", "OPTION_TYPE", "kind", "instrument_type", default="")).strip().upper()
                if opt_raw in ("CE", "CALL", "U", "UPPER"):
                    add_option_row(strike, Kind.UPPER, entry)
                elif opt_raw in ("PE", "PUT", "L", "LOWER"):
                    add_option_row(strike, Kind.LOWER, entry)

        return spot, futures, vix

    def _fetch_payload(self, now: datetime) -> dict:
        now = localize(now, self.cfg)
        self._require_token(now)
        self.ensure_instruments(now)
        expiries = self._upcoming_expiries(now)
        if not expiries:
            raise BrokerError(f"No upcoming {self.underlying} option expiries found in instrument master.")

        rows: list[dict] = []
        watch_contracts: list[dict] = []
        spot = futures = vix = math.nan

        for n, expiry in enumerate(expiries):
            if n:
                self._sleep(self.EXPIRY_GAP_SECONDS)   # stay under the broker's rate limit
            resp = self._get(
                "/market/option-chain",
                params={
                    "exchange": "NSE",
                    "segment": "INDEX",
                    "underlying-scrip": self.underlying_id,
                    "expiry": expiry.isoformat(),
                    "strike_count": self.strikes_each_side,
                },
                timeout=20.0,
            )
            s, f, v = self._extract_chain_payload(resp.json(), expiry, rows, watch_contracts)
            if not finite(spot) and finite(s):
                spot = s
            if not finite(futures) and finite(f):
                futures = f
            if not finite(vix) and finite(v):
                vix = v

        # Overlay fresher WebSocket spot / VIX / futures ticks if available.
        with self._lock:
            spot_tick = self._ticks.get(self.underlying_id)
            vix_tick = self._ticks.get(self._vix_id) if self._vix_id else None
            fut_tick = self._ticks.get(self._fut_id) if self._fut_id else None
            vix_id, fut_id = self._vix_id, self._fut_id
        if spot_tick and spot_tick.get("ltp") is not None:
            spot = float(spot_tick["ltp"])
        if vix_tick and vix_tick.get("ltp") is not None:
            vix = float(vix_tick["ltp"])
        if fut_tick and fut_tick.get("ltp") is not None:
            futures = float(fut_tick["ltp"])
        # Fetch VIX / Futures LTP once via REST if not yet streamed.
        if (not finite(vix) and vix_id) or (not finite(futures) and fut_id):
            codes = [c for ok, c in ((not finite(vix) and vix_id, f"NIDX_{vix_id}"), (not finite(futures) and fut_id, f"NFO_{fut_id}")) if ok]
            if codes:
                try:
                    qresp = self._get("/market/quotes/ltp", params={"scrip-codes": ",".join(codes)}, timeout=10.0)
                    qdata = (qresp.json() or {}).get("data") or {}
                    if vix_id and not finite(vix):
                        v_val = _first_number(qdata.get(f"NIDX_{vix_id}") or {}, "live_price", "ltp")
                        if finite(v_val):
                            vix = v_val
                    if fut_id and not finite(futures):
                        f_val = _first_number(qdata.get(f"NFO_{fut_id}") or {}, "live_price", "ltp")
                        if finite(f_val):
                            futures = f_val
                except TokenExpiredError:
                    raise
                except Exception:
                    pass

        # Subscribe WebSocket to ATM-nearest contracts so subsequent ticks stream in real time.
        if watch_contracts and finite(spot):
            near = sorted(watch_contracts, key=lambda c: (c.get("expiry") or "", abs((c.get("strike") or 0) - spot)))
            self.watch(near[:40])
        if self.auto_stream:
            self.start_stream()

        return {
            "ts": now.isoformat(),
            "spot": spot if finite(spot) else None,
            "futures": futures if finite(futures) else None,
            "vix": vix if finite(vix) else None,
            "rows": rows,
        }


# --------------------------------------------------------------------------------------------
# Broker registry
# --------------------------------------------------------------------------------------------

BROKER_SPECS: dict[str, dict] = {
    "indstocks": {
        "key": "indstocks",
        "label": "Indstocks (Indmoney)",
        "description": "Live option chain over REST + real-time WebSocket ticks.",
        "implemented": True,
        "daily_token_expiry": "07:00 IST",
        "fields": [
            {
                "name": "token",
                "label": "Daily access token",
                "type": "password",
                "required": True,
                "placeholder": "Paste today's Indstocks token…",
                "help": "Indstocks tokens expire every day at 07:00 IST; enter a fresh token each day.",
            }
        ],
    },
    "kite": {
        "key": "kite",
        "label": "Zerodha Kite",
        "description": "Kite Connect adapter (wire KiteConnect SDK in feeds.Kite to enable).",
        "implemented": False,
        "daily_token_expiry": "06:00 IST",
        "fields": [
            {"name": "api_key", "label": "API key", "type": "text", "required": True, "placeholder": "Kite API key"},
            {"name": "access_token", "label": "Access token", "type": "password", "required": True, "placeholder": "Daily access token"},
        ],
    },
    "groww": {
        "key": "groww",
        "label": "Groww",
        "description": "Groww adapter (wire Groww client SDK in feeds.Groww to enable).",
        "implemented": False,
        "daily_token_expiry": None,
        "fields": [
            {"name": "access_token", "label": "Access token", "type": "password", "required": True, "placeholder": "Groww access token"},
        ],
    },
}


def available_brokers() -> list[dict]:
    return [dict(spec) for spec in BROKER_SPECS.values()]


def create_broker_feed(
    broker: str,
    credentials: dict | None = None,
    cfg: Settings = DEFAULT,
    **kwargs,
) -> BrokerFeed:
    key = str(broker or "").strip().lower()
    creds = credentials or {}
    if key in ("indstocks", "indmoney"):
        return IndstocksFeed(token=creds.get("token"), cfg=cfg, **kwargs)
    if key in ("kite", "alpha"):
        return Kite(**kwargs)
    if key in ("groww", "beta"):
        return Groww(**kwargs)
    raise BrokerConfigError(f"Unknown broker {broker!r}; expected one of {sorted(BROKER_SPECS)}")


# --------------------------------------------------------------------------------------------
# Offline / synthetic feeds
# --------------------------------------------------------------------------------------------


class ManualFeed(BrokerFeed):
    """Manual-price mode: prices are typed in or pushed by the simulator."""

    name = "manual"

    def __init__(self, spot: float, rows: list[ChainRow] | None = None, vix: float = math.nan,
                 futures: float = math.nan):
        self.spot = spot
        self.rows = list(rows or [])
        self.vix = vix
        self.futures = futures

    def set_prices(self, spot: float | None = None, rows: list[ChainRow] | None = None,
                   vix: float | None = None, futures: float | None = None) -> None:
        if spot is not None:
            self.spot = spot
        if rows is not None:
            self.rows = list(rows)
        if vix is not None:
            self.vix = vix
        if futures is not None:
            self.futures = futures

    def fetch_frame(self, now: datetime) -> ChainFrame:
        rows = [ChainRow.from_record(r.to_record()) for r in self.rows]
        return ChainFrame(ts=now, spot=self.spot, rows=rows, futures=self.futures, vix=self.vix, source=self.name)

    def fetch_tick(self, now: datetime) -> tuple[float, float, float]:
        return (self.spot, self.futures, self.vix)


class FileFeed(BrokerFeed):
    """Reads the generic payload from a JSON file on every fetch (manual-price fallback)."""

    name = "file"

    def __init__(self, path: str | Path):
        self.path = Path(path)

    def fetch_frame(self, now: datetime) -> ChainFrame:
        return frame_from_payload(json.loads(self.path.read_text()), now, self.name)


class SyntheticFeed(BrokerFeed):
    """Realistic synthetic chain: IV smile IV, Black-76 values, OI with a clear wall and trough.

    The call wall sits `wall_steps` strikes above the central strike and the put wall
    `trough_steps` below it. With move_spot=True the spot follows a random walk scaled by VIX
    and OI drifts between fetches, which gives the analyzer real changes to classify.
    """

    name = "synthetic"

    def __init__(self, spot: float = 24000.0, vix: float = 13.0, expiries: list[date] | None = None,
                 expiry_lead_days: tuple[int, ...] = (2, 9), strike_step: float = 50.0, strikes_each_side: int = 20,
                 slope: float = -0.6, curvature: float = 3.0, wall_steps: int = 4, trough_steps: int = -6,
                 rate: float | None = None, price_tick: float = 0.05, move_spot: bool = True, seed: int = 7,
                 expiry_base: date | None = None, realized_ratio: float = 1.0, cfg: Settings = DEFAULT):
        self.spot = float(spot)
        self.vix = float(vix)
        self.fixed_expiries = list(expiries) if expiries else None
        self.expiry_lead_days = expiry_lead_days
        self.strike_step = strike_step
        self.strikes_each_side = strikes_each_side
        self.slope = slope
        self.curvature = curvature
        self.wall_steps = wall_steps
        self.trough_steps = trough_steps
        self.rate = cfg.carry_rate if rate is None else rate
        self.price_tick = price_tick
        self.move_spot = move_spot
        self.cfg = cfg
        self.expiry_base = expiry_base
        self.realized_ratio = realized_ratio  # realized volatility of the spot as a share of VIX
        self.pending_drift = 0.0  # extra log move applied at the next fetch (used to seed overnight gaps)
        self.rng = random.Random(seed)
        self._oi: dict[tuple, float] = {}
        self._last_ts: datetime | None = None
        self._us_close = 6000.0

    def expiries_for(self, now: datetime) -> list[date]:
        if self.fixed_expiries:
            return sorted(self.fixed_expiries)
        if self.expiry_base is not None:
            # Weekly expiries anchored on expiry_base: stable from day to day, rolling futures as they pass.
            cands = set()
            for lead in self.expiry_lead_days:
                for week in range(0, 80):
                    day = self.expiry_base + timedelta(days=lead + 7 * week)
                    while not is_operating_day(day):
                        day += timedelta(days=1)
                    if day >= now.date():
                        cands.add(day)
            return sorted(cands)[: max(2, len(self.expiry_lead_days))]
        out = []
        for lead in self.expiry_lead_days:
            day = now.date() + timedelta(days=lead)
            while not is_operating_day(day):
                day += timedelta(days=1)
            out.append(day)
        return sorted(set(out))

    def iv_for(self, strike: float, fwd: float) -> float:
        k = math.log(strike / fwd)
        return max(0.03, self.vix / 100.0 + self.slope * k + self.curvature * k * k)

    def _tick_round(self, value: float) -> float:
        return max(self.price_tick, round(value / self.price_tick) * self.price_tick)

    def _oi_level(self, strike: float, kind: Kind, central: float) -> float:
        dist = (strike - central) / self.strike_step
        bell = math.exp(-0.5 * (dist / 8.0) ** 2)
        if kind is Kind.UPPER:
            side = 1.0 if dist >= 0 else 0.45
            bump = 1.6 * math.exp(-0.5 * ((dist - self.wall_steps) / 1.2) ** 2)
        else:
            side = 1.0 if dist <= 0 else 0.45
            bump = 1.4 * math.exp(-0.5 * ((dist - self.trough_steps) / 1.2) ** 2)
        return 1_000_000.0 * (0.3 + bell * side + bump)

    def fetch_frame(self, now: datetime) -> ChainFrame:
        now = localize(now, self.cfg)
        if self.move_spot and self._last_ts is not None:
            years = max((now - self._last_ts).total_seconds(), 0.0) / (365.0 * 86400.0)
            self.spot *= math.exp(self.rng.gauss(0.0, 1.0) * self.vix / 100.0 * self.realized_ratio * math.sqrt(years)
                                    + self.pending_drift)
            self.pending_drift = 0.0
        self._last_ts = now
        unit = self.cfg.unit_multiple
        central = round(self.spot / self.strike_step) * self.strike_step
        expiries = self.expiries_for(now)
        rows: list[ChainRow] = []
        fwd = self.spot
        for h_index, expiry in enumerate(expiries):
            tau = tau_years(now, expiry, self.cfg)
            fwd = self.spot * math.exp(self.rate * tau)
            for i in range(-self.strikes_each_side, self.strikes_each_side + 1):
                strike = central + i * self.strike_step
                iv = self.iv_for(strike, fwd)
                for kind in (Kind.UPPER, Kind.LOWER):
                    fair = black_76_value(fwd, strike, tau, iv, self.rate, kind)
                    ltp = self._tick_round(fair)
                    half = self._tick_round(0.004 * fair)
                    key = (expiry, strike, kind)
                    level = self._oi_level(strike, kind, central) * (1.0 if h_index == 0 else 0.5)
                    prev = self._oi.get(key)
                    if prev is None or not self.move_spot:
                        oi = level * (1.0 + 0.05 * self.rng.uniform(-1.0, 1.0))
                    else:
                        oi = max(0.0, prev * (1.0 + 0.03 * self.rng.uniform(-1.0, 1.0)))
                    oi = round(oi / unit) * unit
                    self._oi[key] = oi
                    volume = round(oi * (0.5 + self.rng.random()) * math.exp(-abs(strike - fwd) / (6 * self.strike_step)))
                    rows.append(
                        ChainRow(
                            expiry=expiry, strike=strike, kind=kind, ltp=ltp,
                            bid=max(self.price_tick, ltp - half), ask=ltp + half,
                            bid_qty=unit * self.rng.randint(1, 40), ask_qty=unit * self.rng.randint(1, 40),
                            volume=volume, oi=oi, iv=iv,
                        )
                    )
        return ChainFrame(ts=now, spot=round(self.spot, 2), rows=rows, futures=round(fwd, 2), vix=self.vix,
                           source=self.name)

    def fetch_tick(self, now: datetime) -> tuple[float, float, float]:
        return (round(self.spot, 2), math.nan, self.vix)

    def fetch_global_cues(self, now: datetime) -> dict[str, float]:
        """Synthetic GIFT Nifty (near the spot) and a drifting US market close."""
        self._us_close *= math.exp(self.rng.gauss(0.0, 0.01))
        return {
            "gift_nifty": round(self.spot * (1.0 + self.rng.gauss(0.0, 0.002)), 2),
            "us_close": round(self._us_close, 2),
        }
