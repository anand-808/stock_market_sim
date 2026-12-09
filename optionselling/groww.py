"""Groww Trading API client for real order execution, margins, orders, positions, and holdings.

Live market data (option chain, spot, WebSocket ticks) remains on IndstocksFeed; GrowwTrader
handles order placement and portfolio management via https://api.groww.in/v1 and resolves NSE
F&O trading symbols from Groww's master instrument CSV.
"""
from __future__ import annotations

import csv
import hashlib
import io
import itertools
import math
import time
from datetime import date, datetime, time as dtime, timedelta
from pathlib import Path
from typing import Callable

import requests

from .clock import localize, now_local
from .config import DEFAULT, Settings
from .feeds import BrokerConfigError, BrokerError, TokenExpiredError
from .model import Kind, as_day

GROWW_API_BASE = "https://api.groww.in/v1"
GROWW_INSTRUMENT_CSV_URL = "https://growwapi-assets.groww.in/instruments/instrument.csv"
GROWW_API_VERSION = "1.0"
GROWW_TOKEN_EXPIRY_CLOCK = dtime(6, 0)

HttpRequestFn = Callable[..., tuple[int, dict]]
HttpGetFn = Callable[[str], str]


def _default_http_request(
    method: str,
    url: str,
    *,
    headers: dict | None = None,
    params: dict | None = None,
    json_body=None,
    timeout: float = 15.0,
) -> tuple[int, dict]:
    resp = requests.request(
        method,
        url,
        headers=headers,
        params=params,
        json=json_body,
        timeout=timeout,
    )
    try:
        data = resp.json() if resp.content else {}
    except ValueError:
        data = {"message": resp.text[:400]}
    if not isinstance(data, dict):
        data = {"payload": data}
    return resp.status_code, data


def _default_http_get_text(url: str, timeout: float = 30.0) -> str:
    resp = requests.get(url, timeout=timeout)
    resp.raise_for_status()
    return resp.text


def generate_checksum(secret: str, timestamp: str) -> str:
    """SHA-256 hex digest of `secret + timestamp` required by Groww token exchange."""
    return hashlib.sha256((secret + timestamp).encode("utf-8")).hexdigest()


def request_access_token(
    api_key: str,
    api_secret: str,
    *,
    http_request: HttpRequestFn | None = None,
    now_epoch: int | None = None,
) -> str:
    """Exchange Groww API Key + Secret for a daily trading access token."""
    key = str(api_key or "").strip()
    secret = str(api_secret or "").strip()
    if not key or not secret:
        raise BrokerConfigError("Both Groww API key and API secret are required to generate a token.")
    ts = str(int(now_epoch if now_epoch is not None else time.time()))
    checksum = generate_checksum(secret, ts)
    req_fn = http_request or _default_http_request
    status, data = req_fn(
        "POST",
        f"{GROWW_API_BASE}/token/api/access",
        headers={
            "Authorization": f"Bearer {key}",
            "Content-Type": "application/json",
            "Accept": "application/json",
        },
        json_body={
            "key_type": "approval",
            "checksum": checksum,
            "timestamp": ts,
        },
        timeout=15.0,
    )
    if status in (401, 403):
        msg = _extract_error(data, "Groww API key/secret authentication failed.")
        raise BrokerConfigError(msg)
    if status >= 400 or str(data.get("status", "")).upper() == "FAILURE":
        raise BrokerError(_extract_error(data, f"Groww token exchange failed (HTTP {status})"))
    payload = data.get("payload") if isinstance(data.get("payload"), dict) else data
    token = payload.get("token") or payload.get("access_token") or data.get("token") or data.get("access_token")
    if not token:
        raise BrokerError("Groww token response did not include an access token.")
    return str(token).strip()


def _extract_error(data: dict, fallback: str) -> str:
    if not isinstance(data, dict):
        return fallback
    err = data.get("error")
    if isinstance(err, dict):
        return str(err.get("message") or err.get("code") or fallback)
    if isinstance(err, str) and err:
        return err
    for k in ("message", "errorMessage", "detail"):
        if data.get(k):
            return str(data[k])
    return fallback


def _mask_token(tok: str | None) -> str:
    s = str(tok or "").strip()
    if not s:
        return ""
    if len(s) <= 10:
        return "••••" + s[-4:]
    return s[:4] + "••••" + s[-4:]


def _next_daily_expiry(set_at: datetime, cfg: Settings = DEFAULT) -> datetime:
    local = localize(set_at, cfg)
    cutoff = localize(datetime.combine(local.date(), GROWW_TOKEN_EXPIRY_CLOCK), cfg)
    if local >= cutoff:
        cutoff += timedelta(days=1)
    return cutoff


def _parse_csv_expiry(value: str) -> date | None:
    text = str(value or "").strip()
    if not text:
        return None
    for fmt in ("%Y-%m-%d", "%d-%m-%Y", "%d-%b-%Y", "%Y-%m-%d %H:%M:%S"):
        try:
            return datetime.strptime(text, fmt).date()
        except ValueError:
            continue
    try:
        return date.fromisoformat(text[:10])
    except ValueError:
        return None


def _kind_to_option_type(kind_raw) -> str:
    if isinstance(kind_raw, Kind):
        return "CE" if kind_raw is Kind.UPPER else "PE"
    text = str(kind_raw or "").strip().upper()
    if text in ("U", "CE", "CALL", "UPPER"):
        return "CE"
    if text in ("L", "PE", "PUT", "LOWER"):
        return "PE"
    raise ValueError(f"Unknown option type/kind: {kind_raw!r}")


def _side_to_txn(side_raw) -> str:
    if side_raw in (1, "1", "direct", "DIRECT", "BUY", "buy"):
        return "BUY"
    if side_raw in (-1, "-1", "inverse", "INVERSE", "SELL", "sell"):
        return "SELL"
    raise ValueError(f"Unknown leg side: {side_raw!r}")


class GrowwTrader:
    """Groww Trading API v1 client for order placement, modification, cancellation, margins, and portfolio."""

    name = "groww"

    def __init__(
        self,
        access_token: str | None = None,
        *,
        api_key: str | None = None,
        api_secret: str | None = None,
        token_set_at: datetime | None = None,
        cache_dir: Path | str | None = None,
        cfg: Settings = DEFAULT,
        http_request: HttpRequestFn | None = None,
        http_get_text: HttpGetFn | None = None,
    ):
        self.cfg = cfg
        self._http_request = http_request or _default_http_request
        self._http_get_text = http_get_text or _default_http_get_text
        self._cache_dir = Path(cache_dir) if cache_dir else Path("data/instruments")
        self._api_key = str(api_key or "").strip()
        self._api_secret = str(api_secret or "").strip()
        self._access_token = str(access_token or "").strip()
        self._token_set_at = localize(token_set_at, cfg) if token_set_at else (now_local(cfg) if self._access_token else None)
        self._last_error: str | None = None
        self._last_verify_error: str | None = None
        self._fno_index: dict[tuple[str, date, float, str], dict] = {}
        self._fno_day: date | None = None
        self._seq = itertools.count(1)

        if not self._access_token and self._api_key and self._api_secret:
            self.refresh_access_token()

    def refresh_access_token(self) -> str:
        tok = request_access_token(self._api_key, self._api_secret, http_request=self._http_request)
        self._access_token = tok
        self._token_set_at = now_local(self.cfg)
        self._last_error = None
        return tok

    def is_token_expired(self, now: datetime | None = None) -> bool:
        if not self._access_token:
            return False
        if self._token_set_at is None:
            return False
        ref = localize(now or now_local(self.cfg), self.cfg)
        return ref >= _next_daily_expiry(self._token_set_at, self.cfg)

    def token_status(self, now: datetime | None = None) -> str:
        if not self._access_token:
            return "missing"
        if self.is_token_expired(now):
            return "expired"
        return "active"

    def status(self) -> dict:
        tstat = self.token_status()
        expires_at = _next_daily_expiry(self._token_set_at, self.cfg).isoformat() if self._token_set_at else None
        return {
            "broker": self.name,
            "label": "Groww (Orders & Portfolio)",
            "connected": tstat == "active",
            "token_present": bool(self._access_token),
            "token_masked": _mask_token(self._access_token),
            "token_status": tstat,
            "token_expires_at": expires_at,
            "daily_token_expiry": "06:00 IST",
            "has_api_key": bool(self._api_key and self._api_secret),
            "last_error": self._last_error,
        }

    def _headers(self, has_body: bool = False) -> dict[str, str]:
        if not self._access_token:
            raise TokenExpiredError("Groww access token is not set. Connect Groww in Broker settings.")
        if self.is_token_expired():
            raise TokenExpiredError("Groww daily token expired (06:00 IST). Refresh or enter today's token.")
        h = {
            "Accept": "application/json",
            "Authorization": f"Bearer {self._access_token}",
            "X-API-VERSION": GROWW_API_VERSION,
        }
        if has_body:
            h["Content-Type"] = "application/json"
        return h

    def _api(self, method: str, path: str, *, params: dict | None = None, json_body=None):
        headers = self._headers(has_body=json_body is not None)
        url = f"{GROWW_API_BASE}{path}"
        status, data = self._http_request(method, url, headers=headers, params=params, json_body=json_body, timeout=15.0)
        if status == 401:
            self._last_error = _extract_error(data, "Groww access token expired or invalid (HTTP 401).")
            raise TokenExpiredError(self._last_error)
        if status >= 400 or str(data.get("status", "")).upper() == "FAILURE":
            msg = _extract_error(data, f"Groww API error (HTTP {status})")
            self._last_error = msg
            raise BrokerError(msg)
        self._last_error = None
        return data.get("payload") if "payload" in data else data

    # ---- Instrument master ---------------------------------------------------------------

    def ensure_instruments(self, now: datetime | None = None, force: bool = False) -> dict[tuple[str, date, float, str], dict]:
        today = localize(now or now_local(self.cfg), self.cfg).date()
        if not force and self._fno_index and self._fno_day == today:
            return self._fno_index

        cache_file = self._cache_dir / f"groww_instruments_{today.isoformat()}.csv"
        csv_text: str | None = None
        if not force and cache_file.exists():
            try:
                csv_text = cache_file.read_text(encoding="utf-8")
            except OSError:
                csv_text = None

        if csv_text is None:
            csv_text = self._http_get_text(GROWW_INSTRUMENT_CSV_URL)
            try:
                self._cache_dir.mkdir(parents=True, exist_ok=True)
                cache_file.write_text(csv_text, encoding="utf-8")
            except OSError:
                pass

        index: dict[tuple[str, date, float, str], dict] = {}
        reader = csv.DictReader(io.StringIO(csv_text))
        for row in reader:
            seg = str(row.get("segment") or "").strip().upper()
            if seg != "FNO":
                continue
            itype = str(row.get("instrument_type") or "").strip().upper()
            if itype not in ("CE", "PE", "FUT"):
                continue
            underlying = str(row.get("underlying_symbol") or "").strip().upper()
            exp = _parse_csv_expiry(str(row.get("expiry_date") or ""))
            if not underlying or exp is None:
                continue
            try:
                strike = round(float(row.get("strike_price") or 0.0), 2)
            except ValueError:
                strike = 0.0
            try:
                lot_size = int(float(row.get("lot_size") or self.cfg.unit_multiple))
            except ValueError:
                lot_size = self.cfg.unit_multiple
            try:
                tick_size = float(row.get("tick_size") or 0.05)
            except ValueError:
                tick_size = 0.05
            tsym = str(row.get("trading_symbol") or "").strip()
            if not tsym:
                continue
            index[(underlying, exp, strike, itype)] = {
                "exchange": str(row.get("exchange") or "NSE").strip().upper(),
                "segment": seg,
                "trading_symbol": tsym,
                "groww_symbol": str(row.get("groww_symbol") or "").strip(),
                "underlying_symbol": underlying,
                "expiry_date": exp.isoformat(),
                "strike_price": strike,
                "instrument_type": itype,
                "lot_size": lot_size,
                "tick_size": tick_size,
            }
        self._fno_index = index
        self._fno_day = today
        return index

    def resolve_fno_contract(
        self,
        *,
        underlying: str = "NIFTY",
        expiry: date | str,
        strike: float,
        kind: str | Kind,
        trading_symbol: str | None = None,
    ) -> dict:
        if trading_symbol:
            return {
                "exchange": "NSE",
                "segment": "FNO",
                "trading_symbol": str(trading_symbol).strip(),
                "lot_size": self.cfg.unit_multiple,
                "tick_size": 0.05,
            }
        exp_day = as_day(expiry)
        opt = _kind_to_option_type(kind)
        u_key = str(underlying or "NIFTY").strip().upper()
        strike_key = round(float(strike), 2)
        idx = self.ensure_instruments()
        hit = idx.get((u_key, exp_day, strike_key, opt))
        if hit is not None:
            return hit
        raise BrokerError(
            f"Could not find Groww F&O instrument for {u_key} {exp_day.isoformat()} {strike_key:g} {opt} in master CSV."
        )

    # ---- Account, margins, orders, positions & holdings ----------------------------------

    def user_margin(self) -> dict:
        payload = self._api("GET", "/margins/detail/user")
        return payload if isinstance(payload, dict) else {}

    def margin_required(self, orders: list[dict], segment: str = "FNO") -> dict:
        if not orders:
            return {}
        payload = self._api("POST", "/margins/detail/orders", params={"segment": segment}, json_body=orders)
        return payload if isinstance(payload, dict) else {"raw": payload}

    def list_orders(self, segment: str = "FNO", page: int = 0, page_size: int = 100) -> list[dict]:
        payload = self._api(
            "GET",
            "/order/list",
            params={"segment": segment, "page": page, "page_size": page_size},
        )
        if isinstance(payload, list):
            return payload
        if isinstance(payload, dict):
            for k in ("order_list", "orders", "data"):
                if isinstance(payload.get(k), list):
                    return payload[k]
        return []

    def order_detail(self, groww_order_id: str, segment: str = "FNO") -> dict:
        oid = str(groww_order_id or "").strip()
        if not oid:
            raise ValueError("groww_order_id is required")
        payload = self._api("GET", f"/order/detail/{oid}", params={"segment": segment})
        return payload if isinstance(payload, dict) else {}

    def list_positions(self, segment: str = "FNO") -> list[dict]:
        payload = self._api("GET", "/positions/user", params={"segment": segment})
        if isinstance(payload, list):
            return payload
        if isinstance(payload, dict):
            for k in ("positions", "data"):
                if isinstance(payload.get(k), list):
                    return payload[k]
        return []

    def list_holdings(self) -> list[dict]:
        payload = self._api("GET", "/holdings/user")
        if isinstance(payload, list):
            return payload
        if isinstance(payload, dict):
            for k in ("holdings", "data"):
                if isinstance(payload.get(k), list):
                    return payload[k]
        return []

    def _next_ref_id(self) -> str:
        # Must be 8..20 alphanumeric chars with at most 2 hyphens.
        return f"OS-{int(time.time()) % 1_000_000:06d}-{next(self._seq):04d}"

    def place_order(
        self,
        *,
        trading_symbol: str,
        quantity: int,
        transaction_type: str,
        order_type: str = "MARKET",
        product: str = "NRML",
        exchange: str = "NSE",
        segment: str = "FNO",
        validity: str = "DAY",
        price: float | None = None,
        trigger_price: float | None = None,
        order_reference_id: str | None = None,
    ) -> dict:
        qty = int(quantity)
        if qty <= 0:
            raise ValueError(f"Order quantity must be positive, got {quantity}")
        txn = transaction_type.strip().upper()
        if txn not in ("BUY", "SELL"):
            raise ValueError(f"transaction_type must be BUY or SELL, got {transaction_type!r}")
        otype = order_type.strip().upper()
        if otype not in ("MARKET", "LIMIT", "SL", "SL_M", "SL-M"):
            raise ValueError(f"Unsupported order_type {order_type!r}")
        body: dict = {
            "trading_symbol": str(trading_symbol).strip(),
            "quantity": qty,
            "validity": str(validity or "DAY").strip().upper(),
            "exchange": str(exchange or "NSE").strip().upper(),
            "segment": str(segment or "FNO").strip().upper(),
            "product": str(product or "NRML").strip().upper(),
            "order_type": otype,
            "transaction_type": txn,
            "order_reference_id": str(order_reference_id or self._next_ref_id())[:20],
        }
        if price is not None and math.isfinite(float(price)) and float(price) > 0:
            body["price"] = round(float(price), 2)
        elif otype in ("LIMIT", "SL"):
            raise ValueError(f"{otype} order requires a positive limit price")
        if trigger_price is not None and math.isfinite(float(trigger_price)) and float(trigger_price) > 0:
            body["trigger_price"] = round(float(trigger_price), 2)
        elif otype in ("SL", "SL_M", "SL-M"):
            raise ValueError(f"{otype} order requires a positive trigger_price")

        payload = self._api("POST", "/order/create", json_body=body)
        return payload if isinstance(payload, dict) else {"result": payload}

    def modify_order(
        self,
        groww_order_id: str,
        *,
        segment: str = "FNO",
        quantity: int | None = None,
        price: float | None = None,
        trigger_price: float | None = None,
        order_type: str | None = None,
        validity: str = "DAY",
    ) -> dict:
        oid = str(groww_order_id or "").strip()
        if not oid:
            raise ValueError("groww_order_id is required")
        body: dict = {
            "groww_order_id": oid,
            "segment": str(segment or "FNO").strip().upper(),
            "validity": str(validity or "DAY").strip().upper(),
        }
        if quantity is not None:
            body["quantity"] = int(quantity)
        if price is not None:
            body["price"] = round(float(price), 2)
        if trigger_price is not None:
            body["trigger_price"] = round(float(trigger_price), 2)
        if order_type:
            body["order_type"] = str(order_type).strip().upper()
        payload = self._api("POST", "/order/modify", json_body=body)
        return payload if isinstance(payload, dict) else {"result": payload}

    def cancel_order(self, groww_order_id: str, *, segment: str = "FNO") -> dict:
        oid = str(groww_order_id or "").strip()
        if not oid:
            raise ValueError("groww_order_id is required")
        payload = self._api(
            "POST",
            "/order/cancel",
            json_body={"groww_order_id": oid, "segment": str(segment or "FNO").strip().upper()},
        )
        return payload if isinstance(payload, dict) else {"result": payload}

    # ---- Basket helpers (hedge-first safety) ---------------------------------------------

    def prepare_basket_orders(
        self,
        raw_legs: list[dict],
        *,
        product: str = "NRML",
        order_type: str = "MARKET",
        unit_multiple: int | None = None,
        underlying: str = "NIFTY",
        limit_buffer_pct: float = 0.0,
    ) -> list[dict]:
        """Resolve each basket leg into a Groww order payload, ordered BUY-first then SELL."""
        if not raw_legs:
            raise ValueError("Basket has no legs.")
        otype = str(order_type or "MARKET").strip().upper()
        prod = str(product or "NRML").strip().upper()
        prepared: list[dict] = []
        for raw in raw_legs:
            txn = _side_to_txn(raw.get("side") or raw.get("action") or "inverse")
            units = max(1, int(raw.get("units", 1)))
            contract = self.resolve_fno_contract(
                underlying=str(raw.get("underlying") or underlying),
                expiry=raw["expiry"],
                strike=float(raw["strike"]),
                kind=raw.get("kind", "U"),
                trading_symbol=raw.get("trading_symbol"),
            )
            lot = int(unit_multiple or contract.get("lot_size") or self.cfg.unit_multiple)
            qty = units * lot
            entry = raw.get("entry")
            limit_px = None
            if otype == "LIMIT":
                if entry is None or float(entry) <= 0:
                    raise ValueError(f"Limit order for {contract['trading_symbol']} requires a positive price")
                mult = (1.0 + limit_buffer_pct / 100.0) if txn == "BUY" else max(0.05, 1.0 - limit_buffer_pct / 100.0)
                tick = float(contract.get("tick_size") or 0.05)
                limit_px = round(round((float(entry) * mult) / tick) * tick, 2)
            prepared.append({
                "trading_symbol": contract["trading_symbol"],
                "exchange": contract.get("exchange", "NSE"),
                "segment": contract.get("segment", "FNO"),
                "transaction_type": txn,
                "quantity": qty,
                "units": units,
                "lot_size": lot,
                "product": prod,
                "order_type": otype,
                "price": limit_px,
                "validity": "DAY",
                "strike": float(raw["strike"]),
                "expiry": as_day(raw["expiry"]).isoformat(),
                "option_type": _kind_to_option_type(raw.get("kind", "U")),
            })
        # Execute BUY legs BEFORE SELL legs so NSE hedged margin applies and a BUY failure prevents naked SELLs.
        prepared.sort(key=lambda o: 0 if o["transaction_type"] == "BUY" else 1)
        return prepared

    def preview_basket(
        self,
        raw_legs: list[dict],
        *,
        product: str = "NRML",
        order_type: str = "MARKET",
        unit_multiple: int | None = None,
        underlying: str = "NIFTY",
        limit_buffer_pct: float = 0.0,
    ) -> dict:
        orders = self.prepare_basket_orders(
            raw_legs,
            product=product,
            order_type=order_type,
            unit_multiple=unit_multiple,
            underlying=underlying,
            limit_buffer_pct=limit_buffer_pct,
        )
        margin_payload = [
            {
                "trading_symbol": o["trading_symbol"],
                "transaction_type": o["transaction_type"],
                "quantity": o["quantity"],
                "product": o["product"],
                "order_type": o["order_type"],
                "exchange": o["exchange"],
                **({"price": o["price"]} if o.get("price") else {}),
            }
            for o in orders
        ]
        required = {}
        available = {}
        margin_error = None
        try:
            required = self.margin_required(margin_payload, segment="FNO")
        except BrokerError as err:
            margin_error = str(err)
        try:
            available = self.user_margin()
        except BrokerError as err:
            margin_error = margin_error or str(err)
        has_sell = any(o["transaction_type"] == "SELL" for o in orders)
        req_amt = None
        for k in ("total_requirement", "total_margin_required"):
            v = required.get(k)
            if v is not None:
                try:
                    req_amt = float(v)
                    break
                except (TypeError, ValueError):
                    pass
        if req_amt is None and required:
            parts = [required.get("span_required"), required.get("exposure_required"), required.get("option_buy_premium")]
            nums = [float(x) for x in parts if x is not None]
            if nums:
                req_amt = sum(nums)

        fno = available.get("fno_margin_details") if isinstance(available.get("fno_margin_details"), dict) else {}
        avail_amt = None
        preferred_key = "option_sell_balance_available" if has_sell else "option_buy_balance_available"
        for src, key in ((fno, preferred_key), (available, "clear_cash")):
            v = src.get(key) if isinstance(src, dict) else None
            if v is not None:
                try:
                    avail_amt = float(v)
                    break
                except (TypeError, ValueError):
                    pass

        clear_cash = None
        if available.get("clear_cash") is not None:
            try:
                clear_cash = float(available["clear_cash"])
            except (TypeError, ValueError):
                pass

        shortfall = None
        sufficient = False
        reason = None
        if margin_error:
            reason = margin_error
        elif req_amt is None or avail_amt is None:
            reason = "Groww did not return both required margin and available balance."
        elif avail_amt + 1e-6 < req_amt:
            shortfall = round(req_amt - avail_amt, 2)
            reason = f"Insufficient Groww funds: available ₹{avail_amt:,.2f} is less than required ₹{req_amt:,.2f} (shortfall ₹{shortfall:,.2f})."
        else:
            sufficient = True
            shortfall = 0.0

        margin_summary = {
            "available_amount": round(avail_amt, 2) if avail_amt is not None else None,
            "required_amount": round(req_amt, 2) if req_amt is not None else None,
            "clear_cash": round(clear_cash, 2) if clear_cash is not None else None,
            "span_required": required.get("span_required"),
            "exposure_required": required.get("exposure_required"),
            "option_buy_premium": required.get("option_buy_premium"),
            "brokerage_and_charges": required.get("brokerage_and_charges"),
            "sufficient": sufficient,
            "shortfall": shortfall,
            "surplus": round(avail_amt - req_amt, 2) if (avail_amt is not None and req_amt is not None) else None,
            "reason": reason,
        }

        return {
            "orders": orders,
            "required_margin": required,
            "user_margin": available,
            "margin_summary": margin_summary,
            "margin_error": margin_error,
        }

    def place_basket(
        self,
        raw_legs: list[dict],
        *,
        product: str = "NRML",
        order_type: str = "MARKET",
        unit_multiple: int | None = None,
        underlying: str = "NIFTY",
        limit_buffer_pct: float = 0.0,
    ) -> dict:
        orders = self.prepare_basket_orders(
            raw_legs,
            product=product,
            order_type=order_type,
            unit_multiple=unit_multiple,
            underlying=underlying,
            limit_buffer_pct=limit_buffer_pct,
        )
        results: list[dict] = []
        buy_orders = [o for o in orders if o["transaction_type"] == "BUY"]
        sell_orders = [o for o in orders if o["transaction_type"] == "SELL"]

        for o in buy_orders:
            try:
                res = self.place_order(
                    trading_symbol=o["trading_symbol"],
                    quantity=o["quantity"],
                    transaction_type="BUY",
                    order_type=o["order_type"],
                    product=o["product"],
                    exchange=o["exchange"],
                    segment=o["segment"],
                    price=o.get("price"),
                )
                results.append({"order": o, "ok": True, "response": res, "groww_order_id": res.get("groww_order_id")})
            except Exception as err:
                results.append({"order": o, "ok": False, "error": str(err)})
                return {
                    "ok": False,
                    "aborted_before_sell": True,
                    "placed_count": sum(1 for r in results if r["ok"]),
                    "total_count": len(orders),
                    "error": f"BUY hedge leg {o['trading_symbol']} failed ({err}); skipped SELL legs for safety.",
                    "results": results,
                }

        for o in sell_orders:
            try:
                res = self.place_order(
                    trading_symbol=o["trading_symbol"],
                    quantity=o["quantity"],
                    transaction_type="SELL",
                    order_type=o["order_type"],
                    product=o["product"],
                    exchange=o["exchange"],
                    segment=o["segment"],
                    price=o.get("price"),
                )
                results.append({"order": o, "ok": True, "response": res, "groww_order_id": res.get("groww_order_id")})
            except Exception as err:
                results.append({"order": o, "ok": False, "error": str(err)})

        failed = [r for r in results if not r["ok"]]
        return {
            "ok": not failed,
            "aborted_before_sell": False,
            "placed_count": sum(1 for r in results if r["ok"]),
            "total_count": len(orders),
            "error": failed[0]["error"] if failed else None,
            "results": results,
        }

    def square_off_position(
        self,
        *,
        trading_symbol: str,
        quantity: int,
        exchange: str = "NSE",
        segment: str = "FNO",
        product: str = "NRML",
    ) -> dict:
        qty = int(quantity)
        if qty == 0:
            raise ValueError("Position quantity is already zero.")
        txn = "SELL" if qty > 0 else "BUY"
        return self.place_order(
            trading_symbol=trading_symbol,
            quantity=abs(qty),
            transaction_type=txn,
            order_type="MARKET",
            product=product,
            exchange=exchange,
            segment=segment,
        )

    def account_snapshot(self, segment: str = "FNO") -> dict:
        """Fetch live margin, orders, positions, and holdings together (only trades/account endpoints)."""
        errors: list[str] = []
        margin: dict = {}
        orders: list[dict] = []
        positions: list[dict] = []
        holdings: list[dict] = []
        for name, fn in (
            ("margin", lambda: self.user_margin()),
            ("orders", lambda: self.list_orders(segment=segment)),
            ("positions", lambda: self.list_positions(segment=segment)),
            ("holdings", lambda: self.list_holdings()),
        ):
            try:
                val = fn()
                if name == "margin":
                    margin = val
                elif name == "orders":
                    orders = val
                elif name == "positions":
                    positions = val
                else:
                    holdings = val
            except TokenExpiredError:
                raise
            except Exception as err:
                errors.append(f"{name}: {err}")
        return {
            "status": self.status(),
            "margin": margin,
            "orders": orders,
            "positions": positions,
            "holdings": holdings,
            "errors": errors,
        }
