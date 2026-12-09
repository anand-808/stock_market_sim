"""Glue for running the desk inside the phone's browser (Pyodide, in a Web Worker).

* A small stand-in for the ``requests`` package that sends broker calls through your own relay
  (relay/worker.js on Cloudflare) using synchronous XMLHttpRequest, which Web Workers allow.
  Browsers refuse direct calls to the broker APIs, and only the three broker hosts are allowed.
* The INDstocks live WebSocket stream is switched off (a browser has no threads for it);
  prices refresh when you refresh the chain.
* Real orders are switched off: Groww accepts orders only from a whitelisted static IP, which
  the relay does not have, and the relay refuses to forward them anyway. Two independent locks.

With no relay configured the app is the offline version: synthetic, stored history, simulation.
"""
from __future__ import annotations

import json as _json
import sys
import types
from datetime import date
from pathlib import Path
from urllib.parse import urlencode, urlsplit

INSTRUMENT_DIR = "/persist/instruments"

# Broker origin -> route name on the relay (must match relay/worker.js UPSTREAMS).
UPSTREAMS = {
    "https://api.indstocks.com": "indstocks",
    "https://api.groww.in": "groww",
    "https://growwapi-assets.groww.in": "groww-assets",
}

ORDERS_OFF = (
    "Orders are turned off in the phone app. Groww accepts orders only from your whitelisted "
    "static IP (SEBI rule from 1 April 2026), which the relay does not have. Place orders from "
    "the desk on your laptop, or in the Groww app."
)

_relay = {"url": "", "key": ""}


def configure(url: str | None, key: str | None) -> None:
    _relay["url"] = str(url or "").strip().rstrip("/")
    _relay["key"] = str(key or "").strip()


def relay_configured() -> bool:
    return bool(_relay["url"] and _relay["key"])


# ---- `requests` stand-in ----------------------------------------------------------------------

class RequestException(Exception):
    pass


class HTTPError(RequestException):
    def __init__(self, message: str, response: "Response | None" = None):
        super().__init__(message)
        self.response = response


class ConnectionError(RequestException):  # noqa: A001 - same name as requests'
    pass


class Timeout(RequestException):
    pass


class _Headers(dict):
    def get(self, key, default=None):
        return super().get(str(key).lower(), default)

    def __getitem__(self, key):
        return super().__getitem__(str(key).lower())

    def __contains__(self, key):
        return super().__contains__(str(key).lower())


class Response:
    def __init__(self, status_code: int, text: str, headers: dict, url: str):
        self.status_code = status_code
        self.text = text
        self.headers = _Headers(headers)
        self.url = url

    @property
    def content(self) -> bytes:
        return self.text.encode("utf-8")

    @property
    def ok(self) -> bool:
        return self.status_code < 400

    def json(self):
        return _json.loads(self.text)

    def raise_for_status(self) -> None:
        if self.status_code >= 400:
            raise HTTPError(f"HTTP {self.status_code} for {self.url}", response=self)


def _relay_url(url: str) -> str:
    for origin, name in UPSTREAMS.items():
        if url == origin or url.startswith(origin + "/"):
            return f"{_relay['url']}/{name}{url[len(origin):]}"
    raise RequestException(f"Blocked: {urlsplit(url).netloc or url} is not a broker host this app may contact.")


def _parse_headers(raw: str) -> dict:
    out = {}
    for line in (raw or "").splitlines():
        name, sep, value = line.partition(":")
        if sep:
            out[name.strip().lower()] = value.strip()
    return out


def request(method, url, params=None, headers=None, json=None, data=None, timeout=None, **_ignored):
    if not relay_configured():
        raise ConnectionError("No relay is set up, so live broker data is unavailable. Open Relay settings in the app.")
    target = _relay_url(str(url))
    if params:
        clean = {k: v for k, v in dict(params).items() if v is not None}
        if clean:
            target += ("&" if "?" in target else "?") + urlencode(clean, doseq=True)

    send_headers = {str(k): str(v) for k, v in (headers or {}).items()}
    body = None
    if json is not None:
        body = _json.dumps(json)
        send_headers.setdefault("Content-Type", "application/json")
    elif data is not None:
        body = data if isinstance(data, str) else _json.dumps(data) if isinstance(data, (dict, list)) else str(data)

    from js import XMLHttpRequest  # only exists inside the browser

    xhr = XMLHttpRequest.new()
    xhr.open(str(method).upper(), target, False)  # synchronous: fine inside a Web Worker
    if timeout:
        xhr.timeout = int(float(timeout) * 1000)
    for name, value in send_headers.items():
        xhr.setRequestHeader(name, value)
    xhr.setRequestHeader("X-Relay-Key", _relay["key"])
    try:
        xhr.send(body)
    except Exception as err:
        if "timeout" in str(err).lower():
            raise Timeout(f"The relay did not answer within {timeout} s.") from None
        raise ConnectionError("Could not reach the relay. Check the internet connection and Relay settings.") from None
    if xhr.status == 0:
        raise ConnectionError("The relay refused the request or could not be reached (check the relay key).")
    resp = Response(int(xhr.status), str(xhr.responseText or ""), _parse_headers(xhr.getAllResponseHeaders()), str(url))
    if resp.headers.get("x-relay-error"):
        # The relay itself refused (wrong key, blocked call...): say so, rather than letting the
        # broker code read a 401 as "your broker token expired".
        try:
            reason = resp.json().get("error") or f"HTTP {resp.status_code}"
        except ValueError:
            reason = f"HTTP {resp.status_code}"
        raise ConnectionError(f"Relay: {reason}")
    return resp


def get(url, params=None, **kwargs):
    return request("GET", url, params=params, **kwargs)


def post(url, data=None, json=None, **kwargs):
    return request("POST", url, data=data, json=json, **kwargs)


def install_requests() -> None:
    """Make `import requests` inside the desk's code use this module."""
    mod = types.ModuleType("requests")
    for name in ("request", "get", "post", "Response", "RequestException", "HTTPError", "ConnectionError", "Timeout"):
        setattr(mod, name, globals()[name])
    exc = types.ModuleType("requests.exceptions")
    for name in ("RequestException", "HTTPError", "ConnectionError", "Timeout"):
        setattr(exc, name, globals()[name])
    mod.exceptions = exc
    sys.modules["requests"] = mod
    sys.modules["requests.exceptions"] = exc


# ---- broker factories for DeskState -----------------------------------------------------------

def feed_factory(broker, credentials=None, cfg=None, **kwargs):
    """Like feeds.create_broker_feed, but INDstocks runs without its WebSocket thread."""
    from optionselling.config import DEFAULT
    from optionselling.feeds import IndstocksFeed, create_broker_feed

    cfg = cfg or DEFAULT

    class PhoneINDstocksFeed(IndstocksFeed):
        def supports_live_stream(self) -> bool:
            return False

        def start_stream(self) -> None:  # no threads in the browser
            return None

    if str(broker or "").strip().lower() in ("indstocks", "indmoney"):
        kwargs.pop("auto_stream", None)
        kwargs.setdefault("cache_dir", INSTRUMENT_DIR)
        return PhoneINDstocksFeed(token=(credentials or {}).get("token"), cfg=cfg, auto_stream=False, **kwargs)
    return create_broker_feed(broker, credentials, cfg, **kwargs)


def groww_factory(**kwargs):
    """GrowwTrader with every order-changing call refused (read-only: margins, orders list, positions)."""
    from optionselling.feeds import BrokerError
    from optionselling.groww import GrowwTrader

    class ReadOnlyGrowwTrader(GrowwTrader):
        def place_order(self, *args, **kw):
            raise BrokerError(ORDERS_OFF)

        def modify_order(self, *args, **kw):
            raise BrokerError(ORDERS_OFF)

        def cancel_order(self, *args, **kw):
            raise BrokerError(ORDERS_OFF)

    kwargs.setdefault("cache_dir", INSTRUMENT_DIR)
    return ReadOnlyGrowwTrader(**kwargs)


# ---- keep the desk's state across reloads ------------------------------------------------------
#
# In the browser, Python restarts whenever the page reloads. After every request the desk's
# working state (synthetic market, paper trades, simulation lab) is pickled to the phone's
# IndexedDB-backed folder and restored at startup. The saving itself is shared with the laptop
# server (optionselling/session_store.py); this file only adds itself to the code fingerprint.

SESSION_FILE = "/persist/session.pickle"


def save_session(state, path: str = SESSION_FILE) -> bool:
    from optionselling.session_store import save_session as _save

    return _save(state, path, extra_files=(Path(__file__),))


def restore_session(state, path: str = SESSION_FILE) -> bool:
    from optionselling.session_store import restore_session as _restore

    return _restore(state, path, extra_files=(Path(__file__),))


def tidy_instrument_cache(today: date) -> None:
    """Instrument lists are downloaded once per day (tens of MB); drop older days' copies."""
    folder = Path(INSTRUMENT_DIR)
    if not folder.exists():
        return
    stamp = today.isoformat()
    for f in folder.glob("*.csv"):
        if stamp not in f.name:
            try:
                f.unlink()
            except OSError:
                pass
