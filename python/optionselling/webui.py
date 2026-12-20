"""Local desk UI server.

A small HTTP server (standard library only) that serves the page from ui_static/ and JSON
under /data/. With a login set (see desk_login.py) every page and /data/ route needs a session;
only the login page, its script, the stylesheet and /auth/ are open:

    GET  /login                                    login page (straight to the desk when logged in)
    GET  /auth/status                              logged in?, lockout seconds left, tries left
    POST /auth/login                               {"username", "password"}: sets the session cookie;
                                                   401 wrong, 429 locked (Retry-After header)
    POST /auth/logout                              ends the session

    POST /data/view                                everything, with the page's inputs (JSON body below)
    GET  /data/synthetic?advance=1&seed=7&reset=1   synthetic market, stepping one capture interval
    GET  /data/stored?at=2026-12-01T11:07          replay the stored chain at a past minute
    GET  /data/captures?day=2026-12-01             stored snapshots for a day, plus all days
    GET  /data/coverage?start=...&end=...          gap reports per operating day
    POST /data/fill-demo?days=3                    write synthetic history into the store
    GET  /data/broker                              broker catalog, selected broker & token status
    POST /data/broker                              switch broker, update daily token, or disconnect
    GET  /data/search?q=...                        search stocks, indices & options
    GET  /data/quote?code=...                      live quote lookup for one instrument
    POST /data/watch                               add/remove/refresh watched live quotes
    GET  /data/stream                              Server-Sent Events stream of live price ticks
    GET  /data/notify                              Telegram notifications: set up?, categories, counts
    GET  /data/footprint?code=&tf=&row=&count=&ratio=  footprint candles from the live ticks (code=DEMO: practice)
    POST /data/notify                              {"action": "test"} | {"action": "categories", "categories": {...}}

POST /data/view body:
    {"source": {"mode": "synthetic", "action": "none" | "step" | "reset", "seed": 7, "market": {...}}
             | {"mode": "stored", "at": "2026-12-01T11:07:00+05:30"}
             | {"mode": "live", "action": "none" | "refresh"},
     "settings": {"unit_multiple": 75, "carry_rate": 0.065, ...},
     "templates": {"iron_condor": {<template dict>, "units": 2}},
     "custom": {"legs": [{"kind": "U", "side": "inverse", "strike": 24000, "units": 1, "entry": ""}],
                "exit": {"sl_multiple": 0.5, "target_fraction": 0.5, "time_exit_minutes": 30}},
     "after_days": 1,
     "simulator": {"action": "place", "key": "long_call", "units": 1, "holding": "intraday"}
                | {"action": "exit", "trade_id": "R0001"} | {"action": "exit_all"}
                | {"action": "generator_stage", "stage": "proposals" | "paper"}
                | {"action": "generator_place", "key": "...", "style": "atm", "holding": "intraday"}
                | {"action": "generator_shutdown"} | {"action": "generator_resume"},
     "generator": {"show": true, "sizing": "volatility" | "fixed_fraction", "max_open": 2,
                   "daily_loss_limit": 10000}}
"""
from __future__ import annotations

import dataclasses
import gzip
import json
import logging
import math
import mimetypes
import signal
import threading
import time as _wallclock
from datetime import date, datetime, timedelta
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

from .desk_login import LoginSL, cleared_cookie, cookie_token, session_cookie
from .notify import CATEGORIES, Notifier, TelegramError, journal_listener, save_categories
from .buyer import GuardrailError, LimitBreach, RiskBook
from .clock import capture_grid, day_bounds, is_operating_day, localize, now_local, previous_trading_days, session_bounds
from .config import DEFAULT, Settings
from .desk import CUSTOM_KEY, custom_build, desk_view, jsonable, news_view, parse_template_overrides, settings_with
from .generator import SIZINGS, STAGES, TradeGenerator, PaperTrader
from .news import NewsSL, NewsItem, NewsRules, make_item, news_between, save_news
from .overnight import OvernightPlanner
from .exits import ExitManager, ExitManagerRules
from .footprint import DEMO_CODE, FootprintBook, demo_book
from .feeds import (
    BROKER_SPECS,
    BrokerConfigError,
    BrokerError,
    BrokerFeed,
    SyntheticFeed,
    TokenExpiredError,
    available_brokers,
    create_broker_feed,
)
from .groww import GrowwTrader
from . import history_days as hist
from .model import ChainFrame, ChainRow, Kind, finite
from .pricing import price_chain
from .desk_merge import MAX_IMPORT_BYTES, export_bundle, import_bundle
from .opening_auto import OpeningAuto
from .algo_auto import AlgoAuto
from .algo_credit import CreditShadow
from .option_fetch import OptionMinutesAuto
from .private_files import broker_file, write_private
from .session_store import SESSION_ATTRS, restore_session, save_session
from .simlab import SimulationSession
from .simulator import Simulator
from .strategies import FULL_LIBRARY, HOLDINGS, build, pick_expiry, with_holding
from .telemetry import TelemetryStore
from .volatility import synthetic_daily_bars

log = logging.getLogger(__name__)

STATIC_DIR = Path(__file__).parent / "ui_static"
STATIC_FILES = {"/": "index.html", "/index.html": "index.html", "/app.js": "app.js", "/style.css": "style.css",
                "/shell.js": "shell.js", "/footprint.js": "footprint.js", "/charts.js": "charts.js",
                "/lightweight-charts.js": "lightweight-charts.js", "/algo.js": "algo.js",
                "/algo-report": "algo_report.html",
                "/login": "login.html", "/login.html": "login.html", "/login.js": "login.js"}
OPEN_PATHS = {"/login", "/login.html", "/login.js", "/style.css", "/auth/status", "/auth/login", "/auth/logout"}
MAX_BODY_BYTES = 1_000_000
LIVE_CHAIN_TTL_SECONDS = 15.0
GZIP_MIN_BYTES = 2048            # JSON answers larger than this go out gzipped when the browser accepts it
INDEX_TTL_SECONDS = 3.0          # the index strip's REST quote, between stream ticks

# Background running (server only). Wall-clock seconds between the server's own synthetic steps:
# "fast" matches the page's Auto step; "realtime" takes one 3-minute step every 3 minutes.
AUTORUN_PACES = {"fast": 4.0, "realtime": 180.0}
AWAY_LOG_LIMIT = 500          # background events kept for the "while you were away" card
SESSION_SAVE_SECONDS = 15.0   # how often the server saves its session to disk when it changed

# Synthetic market inputs from the page: (type, lowest, highest).
MARKET_LIMITS = {
    "spot": (float, 100.0, 1e7),
    "vix": (float, 1.0, 150.0),
    "strike_step": (float, 0.5, 1e5),
    "strikes_each_side": (int, 5, 60),
    "expiry_days": (int, 0, 60),
    "second_expiry_days": (int, 1, 120),
    "slope": (float, -5.0, 5.0),
    "curvature": (float, 0.0, 50.0),
}
DEFAULT_MARKET = {
    "spot": 24000.0,
    "vix": 13.0,
    "strike_step": 50.0,
    "strikes_each_side": 20,
    "expiry_days": 2,
    "second_expiry_days": 9,
    "slope": -0.6,
    "curvature": 3.0,
}

RISK_LIMIT_FIELDS = {
    "capital": (float, 1_000.0, 1e10),
    "risk_per_trade_pct": (float, 0.0001, 0.1),
    "max_premium_per_trade": (float, 0.0, 1e9),
    "daily_loss_limit": (float, 0.0, 1e9),
    "weekly_loss_limit": (float, 0.0, 1e9),
    "max_open_carry_trades": (int, 0, 50),
}


def risk_limits_with(limits, raw: dict):
    """Copy of the step 24 limits with range-checked values from the page."""
    changes = {}
    for name, value in (raw or {}).items():
        if value is None or value == "":
            continue
        if name not in RISK_LIMIT_FIELDS:
            raise ValueError(f"unknown risk limit {name}")
        kind, lo, hi = RISK_LIMIT_FIELDS[name]
        number = kind(float(value))
        if not (lo <= number <= hi):
            raise ValueError(f"{name.replace('_', ' ')} must be between {lo:g} and {hi:g}")
        changes[name] = number
    return dataclasses.replace(limits, **changes) if changes else limits


def market_params(raw: dict | None) -> dict:
    """Defaults merged with range-checked market inputs."""
    params = dict(DEFAULT_MARKET)
    for name, value in (raw or {}).items():
        if value is None or value == "":
            continue
        if name not in MARKET_LIMITS:
            raise ValueError(f"unknown market input {name}")
        kind, lo, hi = MARKET_LIMITS[name]
        try:
            number = kind(float(value))
        except (TypeError, ValueError):
            raise ValueError(f"{name} must be a number") from None
        if not (lo <= number <= hi):
            raise ValueError(f"{name.replace('_', ' ')} must be between {lo:g} and {hi:g}")
        params[name] = number
    if params["second_expiry_days"] <= params["expiry_days"]:
        raise ValueError("second expiry must be later than the first")
    return params


def _session_start(cfg: Settings, when: datetime) -> datetime:
    """A sensible synthetic clock start: now if in session, else the next session's first slot."""
    when = localize(when, cfg)
    day = when.date()
    open_dt, close_dt = session_bounds(day, cfg)
    if is_operating_day(day) and open_dt <= when <= close_dt:
        return when.replace(second=0, microsecond=0)
    if is_operating_day(day) and when < open_dt:
        return open_dt + timedelta(minutes=15)
    day += timedelta(days=1)
    while not is_operating_day(day):
        day += timedelta(days=1)
    return session_bounds(day, cfg)[0] + timedelta(minutes=15)


# Actions on /data/groww that send something to the broker's order endpoints.
ORDER_ACTIONS = frozenset({"place_order", "place_basket", "modify_order", "cancel_order", "square_off"})


class LiveOrdersDisabled(BrokerConfigError):
    """An order action was refused because real orders are off or the order was not confirmed."""


class DeskState:
    """Synthetic market with its own clock, live broker feed manager, and SQLite replay."""

    def __init__(
        self,
        cfg: Settings = DEFAULT,
        db_path: str | None = None,
        seed: int = 7,
        feed_factory=None,
        groww_factory=None,
        live_orders: bool = False,
    ):
        self.cfg = cfg
        # Real broker orders are off unless the desk was started with --allow-live-orders, and
        # even then every order request must carry "confirm": true (the page sends it only after
        # the person confirms). Reading the account (margins, orders, positions) is always allowed.
        self.live_orders = bool(live_orders)
        self.session_path: Path | None = None   # where the session is saved (set by serve / the phone build)
        self.opening_auto = OpeningAuto(cfg)     # the 9:10 opening-price prediction (server only)
        self.algo_auto = AlgoAuto(cfg)           # the algo's paper trader (server only; never sends orders)
        self.option_minutes = OptionMinutesAuto(cfg)  # expired options' real minutes, after the close
        self.credit_shadow = CreditShadow(cfg)   # the ranker's credit trades as a shadow challenger (3.1)
        self.db_path = db_path or cfg.sqlite_path
        self.lock = threading.RLock()
        self.market = dict(DEFAULT_MARKET)
        self.sim: Simulator | None = None
        self.generator: PaperTrader | None = None       # step 16: trade generator (stage A or B) on the paper
        self.sim_message = ""
        self._feed_factory = feed_factory or create_broker_feed
        self._groww_factory = groww_factory or (lambda **kw: GrowwTrader(**kw))
        self.groww_trader: GrowwTrader | None = None

        # Live broker & real-time stream state.
        self.broker_name = "indstocks"
        self.live_feed: BrokerFeed | None = None
        self.live_frame: ChainFrame | None = None
        self.live_prev: ChainFrame | None = None
        self.live_last_fetch_wall: float = 0.0
        self._index_cache: tuple[float, dict] | None = None   # (monotonic time, index strip)
        self.live_day_spots: dict[date, list[float]] = {}
        self.live_daily_bars: list[dict] = []
        self._live_fallback_bars: tuple[date, list[dict]] | None = None
        self._stored_bars_cache: tuple[tuple, list[dict]] | None = None   # one list per history, so model caches hit
        self._own_bar_day: date | None = None    # last day the server built its own daily bar after the close
        self._own_bar_try = 0.0                  # wall time of the last attempt at today's bar (retried every 5 min)
        self._track_day: date | None = None      # last day the models' forecasts were saved for the track record
        self._track_try = 0.0
        self.track_replay = {"state": "idle", "done": 0, "total": 0, "written": 0}
        self._track_cache: tuple | None = None
        self._track_stop = threading.Event()
        self.simlab = SimulationSession(cfg)
        self.watched: dict[str, dict] = {}
        self._tick_seq = 0
        self._tick_cond = threading.Condition()
        self._closed = False
        self.footprint = FootprintBook()           # bid/ask volume per price inside each candle, from live ticks
        self._footprint_demo: tuple[date, FootprintBook] | None = None
        self.news = NewsSL([], NewsRules(), cfg)        # step 15: headlines and live alerts in the paper
        self.overnight = OvernightPlanner(cfg=cfg)         # step 14: plans for paper trades before the close

        # Background running. The server's runner thread (BackgroundRunner) reads these; the
        # in-browser build has no runner, so `background` stays False there.
        self.autorun = {"on": False, "pace": "fast"}
        self.autorun_steps = 0           # synthetic steps the server took on its own, all time
        self.away_log: list[dict] = []   # what happened in the background, oldest first
        self.away_seq = 0
        self.background = False
        self.dirty = False               # something changed since the session was last saved
        self._autorun_last_wall = 0.0
        self._simlab_last_wall = 0.0
        self._simlab_last_error = ""
        self._history_rotated_on: date | None = None    # old History days are removed once a day
        self._history_autofetch_on: date | None = None  # the evening fetch of the day just ended, once a day
        self._history_fetching = False
        # History's rotation and automatic fetches run from the server's background beat only when the real desk
        # server turns this on (serve()), so tests and the phone copy never download anything by themselves.
        self.history_auto = False
        self._history_backfill_on: date | None = None    # the day the tried list below belongs to
        self._history_backfill_tried: set[tuple[date, bool]] = set()  # (day, INDstocks connected) tried today
        self._guard_conn = None          # the desk's side of the exit guard process (optionselling/exit_guard.py)
        self._guard_beat_wall = 0.0
        self._guard_holder: str | None = None   # who exits live SimLab positions: "guard" or "desk"
        self.guard_info: dict = {}

        self.reset(seed)
        self.sim = Simulator(
            cfg,
            store=TelemetryStore(self.db_path, cfg, shared=True),
            mode="manual",
            risk=RiskBook(cfg=cfg),
        )
        self.generator = PaperTrader(self.sim, TradeGenerator(cfg=cfg))
        self.notifier: Notifier | None = None
        self.notify_settings_file: str | None = None
        self._restore_broker_state()
        self._restore_groww_state()

    # ---- notifications ------------------------------------------------------------------------

    def set_notifier(self, notifier: Notifier | None, settings_file: str | None = None) -> None:
        """Send journal records (trades, alerts, news, generator) and desk events to Telegram."""
        self.notifier = notifier
        self.notify_settings_file = settings_file
        if notifier is not None:
            self.sim.listeners.append(journal_listener(notifier))

    def _notify(self, category: str, text: str, key: str | None = None, cooldown: float | None = None) -> None:
        if self.notifier is not None:
            try:
                self.notifier.notify(category, text, key=key, cooldown=cooldown)
            except Exception:
                log.exception("notification failed")

    def notify_status(self) -> dict:
        if self.notifier is None:
            return {"configured": False, "labels": dict(CATEGORIES),
                    "setup": "python -m optionselling.cli telegram-setup, then restart the desk"}
        return self.notifier.status()

    def notify_action(self, body: dict) -> dict:
        if self.notifier is None:
            raise ValueError("Telegram is not set up: trade python -m optionselling.cli telegram-setup, then restart the desk")
        action = body.get("action")
        if action == "test":
            try:
                self.notifier.send_now("test message from the desk. Notifications are working.")
            except TelegramError as err:
                raise ValueError(str(err)) from None
        elif action == "categories":
            chosen = body.get("categories")
            if not isinstance(chosen, dict):
                raise ValueError("categories must be an object of name: true/false")
            self.notifier.set_categories({str(k): bool(v) for k, v in chosen.items()})
            if self.notify_settings_file:
                save_categories(sorted(self.notifier.categories), self.notify_settings_file)
        else:
            raise ValueError("action must be test or categories")
        return self.notify_status()

    # ---- opening-price model and desk health --------------------------------------------------

    def _opening_payload(self, preds, extra: dict | None = None) -> dict:
        from .opening import summarize

        return jsonable({**(extra or {}), "predictions": [p.to_dict() for p in preds], "summary": summarize(preds)})

    def opening_runs(self) -> dict:
        from .opening import model_version, runs
        from .opening_auto import AUTO_AT, batches

        from .opening import daily_scores

        store = self.sim.store if self.sim is not None else None
        with self.lock:
            listed = runs(store.conn) if store is not None else []
            grouped = batches(store.conn) if store is not None else []
            scores = daily_scores(store.conn, 90) if store is not None else []
        return jsonable({"batches": grouped, "scores": scores, "runs": [r for r in reversed(listed) if not r.get("batch_id")][:30],
                         "model_version": model_version(), "auto": dict(self.opening_auto.status,
                         enabled=self.opening_auto.enabled and self.background, at=AUTO_AT.strftime("%H:%M"),
                         live=self.live_feed is not None)})

    def _opening_rows(self, run_id: int) -> list[dict]:
        rows = self.sim.store.conn.execute(
            "SELECT contract, point, p10, p50, p90, prev_close, base_delta, iv, actual FROM opening_predictions "
            "WHERE run_id = ?", (run_id,)).fetchall()
        out = []
        for r in rows:
            d = dict(zip(("contract", "point", "p10", "p50", "p90", "prev_close", "base_delta", "iv", "actual"), r))
            d["strike"], d["kind"] = float(d["contract"][:-2]), d["contract"][-2:]
            out.append(d)
        return sorted(out, key=lambda d: (d["strike"], d["kind"]))

    def _opening_batch(self, batch_id: int) -> dict:
        from .opening_auto import batches

        conn = self.sim.store.conn
        item = next((b for b in batches(conn, 500) if b["batch_id"] == batch_id), None)
        if item is None:
            raise ValueError(f"no opening batch {batch_id}")
        for run in item["runs"]:
            rows = self._opening_rows(run["run_id"])
            run["rows"] = rows
            scored = [r for r in rows if r["actual"] is not None]
            if scored:
                n = len(scored)
                total = sum(r["actual"] for r in scored) or 1.0
                pcts = sorted(abs(r["point"] - r["actual"]) / r["actual"] for r in scored if r["actual"] > 0)
                run["summary"] = {"scored": n,
                                  "mae": {"model": sum(abs(r["point"] - r["actual"]) for r in scored) / n,
                                          "prev_close": sum(abs(r["prev_close"] - r["actual"]) for r in scored) / n},
                                  "pct": {"model": sum(abs(r["point"] - r["actual"]) for r in scored) / total,
                                          "prev_close": sum(abs(r["prev_close"] - r["actual"]) for r in scored) / total,
                                          "median": pcts[len(pcts) // 2] if pcts else None},
                                  "in_band": sum(r["p10"] <= r["actual"] <= r["p90"] for r in scored)}
            else:
                run["summary"] = {"scored": 0}
        return item

    def opening_action(self, body: dict) -> dict:
        """POST /data/opening: inputs (fetch them), predict (whole chain, every expiry), batch (show
        one), score (first trades), case (the guide's worked example)."""
        from .opening import OpeningParams, muhurat_case, predict_open, summarize
        from .opening_auto import fetch_live, first_prints_by_expiry, gather_inputs, predict_batch, \
            prints_from_frame, score_batch, score_timing

        action = str(body.get("action") or "")
        if action == "case":
            preds = predict_open(muhurat_case(), OpeningParams())
            return jsonable({"label": "Diwali Muhurat open, 8 Nov 2026 (in-sample)",
                             "predictions": [p.to_dict() for p in preds], "summary": summarize(preds)})
        store = self.sim.store if self.sim is not None else None
        if store is None:
            raise ValueError("this desk has no database")

        def num(name):
            value = body.get(name)
            return None if value in (None, "") else float(value)

        now = now_local(self.cfg)
        feed = self.live_feed
        if action in ("inputs", "predict"):
            open_date = date.fromisoformat(str(body["open_date"])) if body.get("open_date") else None
            live = None
            if feed is not None:
                try:
                    live = fetch_live(feed, now)   # network: outside the desk lock
                except Exception as err:
                    live, fetch_error = None, f"{type(err).__name__}: {err}"
                else:
                    fetch_error = None
            else:
                fetch_error = None
            kw = dict(fut_preopen=num("fut_preopen"), fut_close=num("fut_close"), vix_now=num("vix_now"), live=live)
            with self.lock:
                try:
                    inputs = gather_inputs(store, feed if live is not None else None, now, open_date, self.cfg, **kw)
                    missing = None
                except ValueError as err:
                    if action == "predict" or "pre-open" not in str(err):
                        raise
                    # Show what is known; the pre-open price has to be typed (no live broker).
                    kw["fut_preopen"] = 0.0
                    inputs = gather_inputs(store, feed if live is not None else None, now, open_date, self.cfg, **kw)
                    inputs.fut_preopen, inputs.sources["fut_preopen"] = None, str(err)
                    missing = str(err)
                if fetch_error:
                    inputs.warnings.append("live chain not fetched: " + fetch_error)
                if action == "inputs":
                    return jsonable({"inputs": inputs.describe(), "missing": missing})
                result = predict_batch(store.conn, store, inputs, now, "manual", cfg=self.cfg)
                return jsonable(dict(self._opening_batch(result["batch_id"]), late=result["late"]))
        if action == "errors":
            from .opening import error_rows

            with self.lock:
                columns, rows = error_rows(store.conn, date.fromisoformat(body["since"]) if body.get("since") else None)
            return jsonable({"columns": columns, "rows": [list(r) for r in rows]})
        if action == "batch":
            with self.lock:
                return jsonable(self._opening_batch(int(body.get("batch_id") or 0)))
        if action == "score":
            batch_id = int(body.get("batch_id") or 0)
            with self.lock:
                open_time = datetime.fromisoformat(self._opening_batch(batch_id)["open_time"])
            where = score_timing(open_time, now)     # refuses before the first trades are in
            prints, source = {}, ""
            from .opening_auto import CANDLE_SOURCE, has_candles, prints_from_candles, wanted_contracts

            if has_candles(feed):

                with self.lock:
                    wanted = wanted_contracts(store.conn, batch_id)
                try:
                    prints = prints_from_candles(feed, open_time.date(), wanted, self.cfg, now.date())
                    source = CANDLE_SOURCE
                except Exception as err:
                    log.info("opening score: no candles (%s)", err)
                    prints = {}
            if not any(prints.values()) and where == "live" and feed is not None:
                frame = fetch_live(feed, now)
                prints, source = prints_from_frame(frame), f"live chain at {frame.ts:%H:%M:%S}"
            with self.lock:
                if not any(prints.values()):
                    prints, source = first_prints_by_expiry(store, open_time.date(), self.cfg)
                if not any(prints.values()):
                    raise ValueError("no first trades found: connect the live broker between 9:15 and 9:45 on the "
                                     "open day, or let the logger store a snapshot within 3 minutes of the open")
                score_batch(store.conn, batch_id, prints, source, now)
                return jsonable(self._opening_batch(batch_id))
        raise ValueError("action must be inputs, predict, batch, score, errors or case")

    def health(self) -> dict:
        """Desk status for Settings: data logger, orders, notifications, broker connections."""
        from .watchdog import check

        db_ok = str(self.db_path) != ":memory:"
        logger = check(self.db_path, cfg=self.cfg) if db_ok else None
        with self.lock:
            feed = self.live_feed
            open_n = sum(1 for p in self.sim.positions.values() if p.status == "open") if self.sim else 0
        return jsonable({
            "live_orders": self.live_orders,
            "telegram": self.notifier is not None,
            "background": self.background,
            "broker": self.broker_name,
            "broker_connected": feed is not None,
            "groww_connected": self.groww_trader is not None,
            "open_positions": open_n,
            "db": str(self.db_path),
            "logger": None if logger is None else {"ok": logger.ok, "in_session": logger.in_session,
                                                   "reason": logger.reason, "last": logger.last_capture},
        })

    def trade_history(self, limit: int = 200) -> dict:
        """Paper trades in the database, newest first: this desk's and any imported ones."""
        store = self.sim.store if self.sim is not None else None
        if store is None:
            return {"trades": []}
        with self.lock:
            rows = store.conn.execute(
                "SELECT trade_id, opened_local, strategy, entry_premium, status, closed_local, exit_reason, gd "
                "FROM sim_trades ORDER BY opened_ts DESC LIMIT ?", (max(1, min(limit, 2000)),)).fetchall()
        trades = [dict(r) for r in rows]
        closed = [t for t in trades if t["status"] != "open" and t["gd"] is not None]
        return jsonable({"trades": trades, "closed": len(closed), "open": sum(t["status"] == "open" for t in trades),
                         "net": sum(t["gd"] for t in closed), "wins": sum(t["gd"] > 0 for t in closed)})

    def close(self) -> None:
        self._track_stop.set()
        if self.notifier is not None:
            self.notifier.close(timeout=3.0)
        with self._tick_cond:
            self._closed = True
            self._tick_cond.notify_all()
        with self.lock:
            if self._guard_conn is not None:
                try:
                    self._guard_conn.close()
                except Exception:
                    pass
                self._guard_conn = None
            if self.live_feed is not None:
                try:
                    self.live_feed.close()
                except Exception:
                    pass
                self.live_feed = None
            if self.sim is not None and self.sim.store is not None:
                try:
                    self.sim.store.close()
                except Exception:
                    pass

    # ---- broker persistence & lifecycle --------------------------------------------------

    def _broker_state_path(self) -> Path | None:
        return broker_file(self.db_path, "broker")

    def _save_broker_state(self, credentials: dict | None = None) -> None:
        path = self._broker_state_path()
        if path is None:
            return
        try:
            path.parent.mkdir(parents=True, exist_ok=True)
            existing = json.loads(path.read_text(encoding="utf-8")) if path.exists() else {}
            payload = {
                "broker": self.broker_name,
                "credentials": credentials if credentials is not None else existing.get("credentials", {}),
                "token_set_at": now_local(self.cfg).isoformat() if credentials else existing.get("token_set_at"),
            }
            write_private(path, json.dumps(payload, indent=2))
        except Exception as err:
            log.debug("Could not persist broker settings: %s", err)

    def _restore_broker_state(self) -> None:
        path = self._broker_state_path()
        saved: dict = {}
        if path is not None and path.exists():
            try:
                saved = json.loads(path.read_text(encoding="utf-8"))
            except Exception:
                saved = {}
        broker = saved.get("broker") or self.broker_name
        if broker not in BROKER_SPECS:
            broker = "indstocks"
        self.broker_name = broker
        creds = saved.get("credentials") or {}
        set_at_raw = saved.get("token_set_at")
        set_at = datetime.fromisoformat(set_at_raw) if set_at_raw else None
        try:
            kwargs = {"on_tick": self._on_live_tick}
            if broker == "indstocks" and set_at is not None:
                kwargs["token_set_at"] = set_at
            self.live_feed = self._feed_factory(broker, credentials=creds, cfg=self.cfg, **kwargs)
            # Only auto-start stream if token is still active (not past 07:00 IST).
            if self.live_feed.supports_live_stream() and hasattr(self.live_feed, "is_token_expired"):
                if not self.live_feed.is_token_expired() and hasattr(self.live_feed, "start_stream"):
                    self.live_feed.start_stream()
        except Exception as err:
            log.debug("Could not restore broker %s: %s", broker, err)
            self.live_feed = None

    # ---- Groww execution broker persistence & lifecycle ----------------------------------

    def _groww_state_path(self) -> Path | None:
        return broker_file(self.db_path, "groww")

    def _save_groww_state(
        self,
        *,
        access_token: str = "",
        api_key: str = "",
        api_secret: str = "",
        token_set_at: datetime | None = None,
    ) -> None:
        path = self._groww_state_path()
        if path is None:
            return
        try:
            path.parent.mkdir(parents=True, exist_ok=True)
            payload = {
                "access_token": access_token,
                "api_key": api_key,
                "api_secret": api_secret,
                "token_set_at": token_set_at.isoformat() if token_set_at else None,
            }
            write_private(path, json.dumps(payload, indent=2))
        except Exception as err:
            log.debug("Could not persist Groww execution settings: %s", err)

    def _restore_groww_state(self) -> None:
        path = self._groww_state_path()
        if path is None or not path.exists():
            return
        try:
            saved = json.loads(path.read_text(encoding="utf-8"))
        except Exception:
            return
        tok = str(saved.get("access_token") or "").strip()
        akey = str(saved.get("api_key") or "").strip()
        asec = str(saved.get("api_secret") or "").strip()
        if not tok and not (akey and asec):
            return
        set_at_raw = saved.get("token_set_at")
        set_at = datetime.fromisoformat(set_at_raw) if set_at_raw else None
        cache_dir = Path(self.db_path).parent / "instruments"
        try:
            self.groww_trader = self._groww_factory(
                access_token=tok,
                api_key=akey,
                api_secret=asec,
                token_set_at=set_at,
                cache_dir=cache_dir,
                cfg=self.cfg,
            )
        except Exception as err:
            log.debug("Could not restore Groww execution client: %s", err)
            self.groww_trader = None

    def groww_status(self) -> dict:
        with self.lock:
            trader = self.groww_trader
        if trader is None:
            return jsonable({
                "status": {
                    "broker": "groww",
                    "label": "Groww (Orders & Portfolio)",
                    "connected": False,
                    "token_present": False,
                    "token_masked": "",
                    "token_status": "missing",
                    "token_expires_at": None,
                    "daily_token_expiry": "06:00 IST",
                    "has_api_key": False,
                    "last_error": None,
                    "live_orders": self.live_orders,
                },
            })
        status = dict(trader.status())
        status["live_orders"] = self.live_orders
        return jsonable({"status": status})

    def _require_groww(self) -> GrowwTrader:
        with self.lock:
            trader = self.groww_trader
        if trader is None:
            raise BrokerConfigError("Groww order execution is not connected. Connect Groww in Settings first.")
        return trader

    def groww_action(self, body: dict) -> dict:
        if not isinstance(body, dict):
            raise ValueError("request body must be a JSON object")
        action = str(body.get("action") or "status").strip().lower()
        segment = str(body.get("segment") or "FNO").strip().upper()
        if action in ORDER_ACTIONS:
            if not self.live_orders:
                raise LiveOrdersDisabled(
                    "Real orders are off. Nothing was sent to Groww. To allow them, restart the desk "
                    "with --allow-live-orders.")
            if body.get("confirm") is not True:
                raise LiveOrdersDisabled("Order not confirmed. Nothing was sent to Groww.")

        if action in ("status", "state"):
            return self.groww_status()

        if action == "disconnect":
            with self.lock:
                self.groww_trader = None
                self._save_groww_state()
            return self.groww_status()

        if action == "connect":
            tok = str(body.get("access_token") or body.get("token") or "").strip()
            akey = str(body.get("api_key") or "").strip()
            asec = str(body.get("api_secret") or "").strip()
            if not tok and not (akey and asec):
                raise ValueError("Enter a Groww Access Token (or API Key + API Secret) to connect.")
            cache_dir = Path(self.db_path).parent / "instruments" if str(self.db_path) != ":memory:" else Path("data/instruments")
            trader = self._groww_factory(
                access_token=tok,
                api_key=akey,
                api_secret=asec,
                token_set_at=now_local(self.cfg) if tok else None,
                cache_dir=cache_dir,
                cfg=self.cfg,
            )
            with self.lock:
                self.groww_trader = trader
                self._save_groww_state(
                    access_token=trader._access_token,
                    api_key=akey,
                    api_secret=asec,
                    token_set_at=trader._token_set_at,
                )
            if body.get("verify", True):
                return jsonable(trader.account_snapshot(segment=segment))
            return jsonable({"status": trader.status()})

        trader = self._require_groww()
        if action == "sync":
            return jsonable(trader.account_snapshot(segment=segment))
        if action == "preview_basket":
            return jsonable(trader.preview_basket(
                body.get("legs") or [],
                product=str(body.get("product") or "NRML"),
                order_type=str(body.get("order_type") or "MARKET"),
                unit_multiple=body.get("unit_multiple"),
                underlying=str(body.get("underlying") or "NIFTY"),
                limit_buffer_pct=float(body.get("limit_buffer_pct") or 0.0),
            ))
        if action == "place_basket":
            res = trader.place_basket(
                body.get("legs") or [],
                product=str(body.get("product") or "NRML"),
                order_type=str(body.get("order_type") or "MARKET"),
                unit_multiple=body.get("unit_multiple"),
                underlying=str(body.get("underlying") or "NIFTY"),
                limit_buffer_pct=float(body.get("limit_buffer_pct") or 0.0),
            )
            snap = trader.account_snapshot(segment=segment)
            snap["execution"] = res
            return jsonable(snap)
        if action == "place_order":
            res = trader.place_order(
                trading_symbol=str(body.get("trading_symbol") or ""),
                quantity=int(body.get("quantity") or 0),
                transaction_type=str(body.get("transaction_type") or "BUY"),
                order_type=str(body.get("order_type") or "MARKET"),
                product=str(body.get("product") or "NRML"),
                exchange=str(body.get("exchange") or "NSE"),
                segment=segment,
                price=body.get("price"),
                trigger_price=body.get("trigger_price"),
            )
            snap = trader.account_snapshot(segment=segment)
            snap["execution"] = res
            return jsonable(snap)
        if action == "modify_order":
            res = trader.modify_order(
                str(body.get("groww_order_id") or ""),
                segment=segment,
                quantity=body.get("quantity"),
                price=body.get("price"),
                trigger_price=body.get("trigger_price"),
                order_type=body.get("order_type"),
            )
            snap = trader.account_snapshot(segment=segment)
            snap["execution"] = res
            return jsonable(snap)
        if action == "cancel_order":
            res = trader.cancel_order(str(body.get("groww_order_id") or ""), segment=segment)
            snap = trader.account_snapshot(segment=segment)
            snap["execution"] = res
            return jsonable(snap)
        if action == "square_off":
            res = trader.square_off_position(
                trading_symbol=str(body.get("trading_symbol") or ""),
                quantity=int(body.get("quantity") or 0),
                exchange=str(body.get("exchange") or "NSE"),
                segment=segment,
                product=str(body.get("product") or "NRML"),
            )
            snap = trader.account_snapshot(segment=segment)
            snap["execution"] = res
            return jsonable(snap)
        raise ValueError(f"unknown groww action {action!r}")

    def _on_live_tick(self, tick: dict) -> None:
        sid = str(tick.get("id") or "")
        try:
            self._record_footprint(tick)
        except Exception:
            log.exception("footprint tick failed")
        with self.lock:
            for code, item in list(self.watched.items()):
                if str(item.get("id")) == sid or code == tick.get("ws_code"):
                    if tick.get("ltp") is not None:
                        item["ltp"] = tick["ltp"]
                        prev = item.get("prev_close")
                        if isinstance(prev, (int, float)) and prev > 0:
                            item["change"] = tick["ltp"] - prev
                            item["change_pct"] = (item["change"] / prev) * 100.0
                    for fld in ("bid", "ask", "volume", "oi", "high", "low", "lag_ms", "ts"):
                        if tick.get(fld) is not None:
                            item[fld] = tick[fld]
                    item["stream"] = "websocket"
        with self._tick_cond:
            self._tick_seq += 1
            self._tick_cond.notify_all()

    def _record_footprint(self, tick: dict) -> None:
        code = str(tick.get("ws_code") or tick.get("id") or "")
        if not code or tick.get("ltp") is None:
            return
        ts = tick.get("ts")
        when = datetime.fromisoformat(ts) if isinstance(ts, str) else now_local(self.cfg)
        self.footprint.add_tick(code, when, tick["ltp"], tick.get("bid"), tick.get("ask"), tick.get("volume"),
                                symbol=str(tick.get("symbol") or ""))

    def footprint_view(self, query: dict) -> dict:
        def arg(name, default=None):
            v = query.get(name, [default])[0]
            return default if v in (None, "") else v
        listed = self.footprint.instruments()
        code = arg("code") or (listed[0]["code"] if listed else DEMO_CODE)
        row = arg("row", "auto")
        row = None if row == "auto" else float(row)
        tf, count, ratio = int(arg("tf", 5)), int(arg("count", 12)), float(arg("ratio", 3))
        if code == DEMO_CODE:
            today = now_local(self.cfg).date()
            if self._footprint_demo is None or self._footprint_demo[0] != today:
                self._footprint_demo = (today, demo_book(today, now_local(self.cfg).tzinfo))
            view = self._footprint_demo[1].view(DEMO_CODE, tf, row, count, ratio)
        else:
            view = self.footprint.view(code, tf, row, count, ratio)
        view["instruments"] = listed
        view["live"] = code != DEMO_CODE
        return jsonable(view)

    def broker_status(self) -> dict:
        with self.lock:
            spec = BROKER_SPECS.get(self.broker_name, BROKER_SPECS["indstocks"])
            if self.live_feed is not None:
                st = self.live_feed.status()
            else:
                st = {
                    "broker": self.broker_name,
                    "label": spec["label"],
                    "connected": False,
                    "stream_active": False,
                    "token_present": False,
                    "token_masked": "",
                    "token_status": "missing" if spec["implemented"] else "not_implemented",
                    "token_expires_at": None,
                    "daily_token_expiry": spec.get("daily_token_expiry"),
                    "last_tick_at": None,
                    "last_error": None if spec["implemented"] else spec["description"],
                    "subscribed_count": 0,
                }
            st["implemented"] = spec["implemented"]
            return jsonable({
                "broker": self.broker_name,
                "brokers": available_brokers(),
                "status": st,
                "watched": list(self.watched.values()),
            })

    def configure_broker(self, body: dict) -> dict:
        if not isinstance(body, dict):
            raise ValueError("request body must be a JSON object")
        action = str(body.get("action") or "connect").strip().lower()
        broker = str(body.get("broker") or self.broker_name).strip().lower()
        if broker not in BROKER_SPECS:
            raise ValueError(f"unknown broker {broker!r}")

        with self.lock:
            self.broker_name = broker
            if action == "disconnect":
                if self.live_feed is not None:
                    self.live_feed.close()
                self.live_feed = None
                self.live_frame = None
                self.live_prev = None
                self.live_last_fetch_wall = 0.0
                self._index_cache = None
                self._save_broker_state(credentials={})
                return self.broker_status()

            creds = body.get("credentials") or {}
            if not isinstance(creds, dict):
                raise ValueError("credentials must be an object")

            if self.live_feed is not None:
                self.live_feed.close()
                self.live_feed = None
            self.live_frame = None
            self.live_prev = None
            self.live_last_fetch_wall = 0.0

            spec = BROKER_SPECS[broker]
            if not spec["implemented"]:
                self._save_broker_state(credentials={})
                self.live_feed = self._feed_factory(broker, credentials=creds, cfg=self.cfg)
                return self.broker_status()

            token = str(creds.get("token") or "").strip()
            if not token:
                raise ValueError("Enter a daily access token to connect")

            feed = self._feed_factory(broker, credentials={"token": token}, cfg=self.cfg, on_tick=self._on_live_tick)
            self.live_feed = feed
            self._save_broker_state(credentials={"token": token})

            # Keep watched subscriptions alive on the new feed.
            if self.watched:
                feed.watch(list(self.watched.values()))

            # Optional quick verification if requested (catches expired/401 tokens immediately).
            if body.get("verify", True) and hasattr(feed, "ensure_instruments"):
                try:
                    feed.ensure_instruments(now_local(self.cfg))
                except TokenExpiredError as err:
                    # Keep the feed object so status shows token_status="expired" and last_error.
                    self._notify("feed", "the broker token has expired; enter today's token on the desk.",
                                 key="token-expired", cooldown=3 * 3600)
                    return {**self.broker_status(), "error": str(err)}
                except BrokerError as err:
                    with self.lock:
                        if hasattr(feed, "_last_error"):
                            feed._last_error = str(err)
            if feed.supports_live_stream() and hasattr(feed, "start_stream"):
                feed.start_stream()
        return self.broker_status()

    # ---- search & live watchlist ---------------------------------------------------------

    def search(self, query: str, limit: int = 25) -> dict:
        q = str(query or "").strip()
        if not q:
            return {"query": "", "results": [], "source": "none"}
        with self.lock:
            feed = self.live_feed
            synth_frame = self.frame
        if feed is not None and hasattr(feed, "token_status") and feed.token_status() == "active":
            try:
                results = feed.search_instruments(q, limit=limit)
                return jsonable({"query": q, "results": results, "source": feed.name})
            except TokenExpiredError as err:
                return jsonable({"query": q, "results": [], "source": feed.name, "needs_token": True, "error": str(err)})

        # Fallback: search strikes inside the current active frame so Search stays useful offline.
        q_up = q.upper()
        terms = [t for t in q_up.split() if t]
        results: list[dict] = []
        if synth_frame is not None:
            if all(t in "NIFTY SPOT INDEX" for t in terms):
                results.append({
                    "id": "SYNTH_SPOT",
                    "symbol": "NIFTY (Synthetic)",
                    "name": "Synthetic Nifty spot",
                    "segment": "SYNTHETIC",
                    "exchange": "SIM",
                    "instrument_type": "INDEX",
                    "expiry": None,
                    "strike": None,
                    "option_type": None,
                    "ws_code": "SIM:SPOT",
                    "rest_code": "SIM_SPOT",
                })
            for row in synth_frame.rows:
                opt = "CE" if row.kind is Kind.UPPER else "PE"
                sym = f"NIFTY {row.expiry.isoformat()} {row.strike:g} {opt}"
                if all(t in sym.upper() for t in terms):
                    results.append({
                        "id": f"SIM_{row.expiry.isoformat()}_{row.strike:g}_{opt}",
                        "symbol": sym,
                        "name": f"Synthetic {sym}",
                        "segment": "SYNTHETIC",
                        "exchange": "SIM",
                        "instrument_type": "OPT",
                        "expiry": row.expiry.isoformat(),
                        "strike": row.strike,
                        "option_type": opt,
                        "ws_code": f"SIM:{row.expiry.isoformat()}:{row.strike:g}:{opt}",
                        "rest_code": f"SIM_{row.expiry.isoformat()}_{row.strike:g}_{opt}",
                    })
                    if len(results) >= limit:
                        break
        return jsonable({
            "query": q,
            "results": results,
            "source": "synthetic",
            "hint": "Connect a live broker in Broker settings to search live NSE stocks and options.",
        })

    def lookup_quote(self, instrument: dict | str) -> dict:
        if isinstance(instrument, str) and instrument.startswith("SIM:"):
            return self._synthetic_quote(instrument)
        if isinstance(instrument, dict) and str(instrument.get("ws_code", "")).startswith("SIM:"):
            return self._synthetic_quote(instrument["ws_code"])
        with self.lock:
            feed = self.live_feed
        if feed is None:
            raise BrokerConfigError("No live broker feed connected")
        return jsonable(feed.fetch_quote(instrument))

    def _synthetic_quote(self, ws_code: str) -> dict:
        with self.lock:
            f = self.frame
        if ws_code == "SIM:SPOT":
            return {
                "id": "SYNTH_SPOT",
                "symbol": "NIFTY (Synthetic)",
                "segment": "SYNTHETIC",
                "ws_code": ws_code,
                "ltp": f.spot,
                "bid": None,
                "ask": None,
                "volume": None,
                "oi": None,
                "ts": f.ts.isoformat(),
                "stream": "synthetic",
            }
        parts = ws_code.split(":")
        exp = date.fromisoformat(parts[1])
        strike = float(parts[2])
        kind = Kind.UPPER if parts[3] == "CE" else Kind.LOWER
        row = f.lookup(exp, strike, kind)
        return {
            "id": ws_code,
            "symbol": f"NIFTY {parts[1]} {strike:g} {parts[3]}",
            "segment": "SYNTHETIC",
            "expiry": parts[1],
            "strike": strike,
            "option_type": parts[3],
            "ws_code": ws_code,
            "ltp": row.ltp if row else None,
            "bid": row.bid if row else None,
            "ask": row.ask if row else None,
            "volume": row.volume if row else None,
            "oi": row.oi if row else None,
            "ts": f.ts.isoformat(),
            "stream": "synthetic",
        }

    def watch_action(self, body: dict) -> dict:
        if not isinstance(body, dict):
            raise ValueError("request body must be a JSON object")
        action = str(body.get("action") or "add").strip().lower()
        if action == "remove":
            code = str(body.get("ws_code") or "").strip()
            with self.lock:
                self.watched.pop(code, None)
            return jsonable({"watched": list(self.watched.values())})
        if action == "refresh":
            with self.lock:
                items = list(self.watched.values())
            for item in items:
                try:
                    q = self.lookup_quote(item)
                    with self.lock:
                        self.watched[q["ws_code"]] = q
                except Exception:
                    pass
            return jsonable({"watched": list(self.watched.values())})
        if action != "add":
            raise ValueError("watch action must be add, remove or refresh")
        inst = body.get("instrument")
        if not inst:
            raise ValueError("instrument is required")
        quote = self.lookup_quote(inst)
        with self.lock:
            self.watched[quote["ws_code"]] = quote
            watched = list(self.watched.values())
        return jsonable({"quote": quote, "watched": watched})

    def stream_snapshot(self) -> dict:
        with self.lock:
            feed = self.live_feed
            watched = list(self.watched.values())
            for item in watched:
                if str(item.get("ws_code", "")).startswith("SIM:"):
                    try:
                        item.update(self._synthetic_quote(item["ws_code"]))
                    except Exception:
                        pass
            ticks = feed.live_ticks() if feed is not None else {}
            spot_tick = vix_tick = fut_tick = None
            if feed is not None:
                uid = str(getattr(feed, "underlying_id", ""))
                vid = str(getattr(feed, "_vix_id", "") or "")
                fid = str(getattr(feed, "_fut_id", "") or "")
                if uid and uid in ticks and ticks[uid].get("ltp") is not None:
                    spot_tick = ticks[uid]["ltp"]
                if vid and vid in ticks and ticks[vid].get("ltp") is not None:
                    vix_tick = ticks[vid]["ltp"]
                if fid and fid in ticks and ticks[fid].get("ltp") is not None:
                    fut_tick = ticks[fid]["ltp"]
            simlab_snap = None
            if self.simlab.live_mode and self.live_frame is not None and feed is not None:
                live_overlaid = self._overlay_live_ticks(self.live_frame, feed)
                prev_open = sum(1 for p in self.simlab.positions for l in p.legs if l.status == "open")
                self.simlab.sync_live_frame(live_overlaid, self.cfg)
                now_open = sum(1 for p in self.simlab.positions for l in p.legs if l.status == "open")
                if now_open > prev_open:
                    self._watch_simlab_open_legs()
                simlab_snap = self.simlab.state()
            status = self.broker_status()["status"]
        return jsonable({
            "seq": self._tick_seq,
            "status": status,
            "spot": spot_tick,
            "vix": vix_tick,
            "futures": fut_tick,
            "watched": watched,
            "ticks_count": len(ticks),
            "simlab": simlab_snap,
        })

    # ---- synthetic market ----------------------------------------------------------------

    def reset(self, seed: int, start: datetime | None = None, market: dict | None = None) -> None:
        """Fresh synthetic market. Two frames are taken so OI change is available from the start."""
        params = market_params(market) if market is not None else self.market
        with self.lock:
            self.seed = int(seed)
            self.market = params
            self.clock = _session_start(self.cfg, start or now_local(self.cfg))
            if self.sim is not None and self.sim.open_positions():
                self.sim.abandon_all("market_reset", self.clock)
            self.news = NewsSL([], self.news.rules, self.cfg)
            self.overnight = OvernightPlanner(self.overnight.rules, self.cfg)
            if self.generator is not None:
                self.generator.generator.reset()
            self.feed = SyntheticFeed(
                spot=params["spot"], vix=params["vix"], strike_step=params["strike_step"],
                strikes_each_side=params["strikes_each_side"],
                expiry_lead_days=(params["expiry_days"], params["second_expiry_days"]),
                slope=params["slope"], curvature=params["curvature"],
                seed=self.seed, move_spot=True, expiry_base=self.clock.date(), cfg=self.cfg,
            )
            self.prev = self.feed.fetch_frame(self.clock - timedelta(minutes=self.cfg.capture_interval_minutes))
            self.frame = self.feed.fetch_frame(self.clock)
            self.day_spots = {self.clock.date(): [self.prev.spot, self.frame.spot]}
            bars = synthetic_daily_bars(self.clock.date() - timedelta(days=440), 300, seed=self.seed,
                                        spot=params["spot"], long_trade_vol=params["vix"] / 100.0 / 1.1)
            scale = self.prev.spot / bars[-1]["close"]
            self.daily_bars = [dict(b, open=b["open"] * scale, high=b["high"] * scale, low=b["low"] * scale,
                                    close=b["close"] * scale) for b in bars]

    def adjust(self, market: dict | None) -> None:
        """Change the running synthetic market in place: the clock, open trades, news and the
        generator are kept, and the current snapshot is taken again with the new inputs.
        (A new seed is a different random path, so that one still goes through reset.)"""
        changes = {k: v for k, v in (market or {}).items() if k != "seed" and v not in (None, "")}
        with self.lock:
            feed = self.feed
            # Only the inputs that were changed move: spot and VIX start from where the market is now.
            current = dict(self.market, spot=feed.spot, vix=feed.vix)
            params = market_params(dict(current, **changes))
            if "spot" in changes:
                feed.spot = float(params["spot"])
            if "vix" in changes:
                feed.vix = float(params["vix"])
            feed.strike_step = params["strike_step"]
            feed.strikes_each_side = int(params["strikes_each_side"])
            feed.expiry_lead_days = (int(params["expiry_days"]), int(params["second_expiry_days"]))
            feed.slope = float(params["slope"])
            feed.curvature = float(params["curvature"])
            self.market = params
            # Same clock, so the walk adds no move: the snapshot shows exactly the inputs given.
            self.frame = feed.fetch_frame(self.clock)
            spots = self.day_spots.setdefault(self.clock.date(), [])
            if spots:
                spots[-1] = self.frame.spot
            else:
                spots.append(self.frame.spot)
            if self.sim is not None and self.sim.open_positions():
                priced = price_chain(self.frame, self.cfg, self.clock)
                self.sim.mark(priced, self.clock, self.events())
            self.dirty = True

    def advance(self, minutes: int | None = None) -> None:
        with self.lock:
            step = timedelta(minutes=minutes or self.cfg.capture_interval_minutes)
            nxt = self.clock + step
            close_dt = session_bounds(nxt.date(), self.cfg)[1]
            if nxt > close_dt:
                nxt = _session_start(self.cfg, close_dt + timedelta(minutes=1))
            done_day = self.clock.date()
            self.clock = nxt
            self.prev = self.frame
            self.frame = self.feed.fetch_frame(nxt)
            if nxt.date() != done_day and self.day_spots.get(done_day):
                a = self.day_spots[done_day]
                bar = {"day": done_day.isoformat(), "open": a[0], "high": max(a), "low": min(a), "close": a[-1],
                       "vix_close": self.frame.vix}
                self.daily_bars = self.daily_bars + [bar]
            self.day_spots.setdefault(nxt.date(), []).append(self.frame.spot)
            if self.sim is not None:
                priced = price_chain(self.frame, self.cfg, nxt)
                self.news.on_capture(self.sim, priced, nxt)       # headlines first, then the trades are marked
                if self.sim.open_positions():
                    self._feed_exit_manager_models()
                    self.sim.mark(priced, nxt, self.events())
                if self.generator is not None:                    # step 16: loss check, then stage B entries
                    made = self.generator.on_capture(priced, nxt, self.daily_bars, self.today(), self.events(),
                                                     list(self.news.items), self._news_pause(nxt))
                    if made is not None:
                        self.sim_message = self._generator_text(made)

    def _feed_exit_manager_models(self) -> None:
        """The exit manager's fall rule needs the fall-response model and today's regime (both trained on the
        real history when the desk has it)."""
        em = self.sim.exit_manager if self.sim is not None else None
        if em is None or not hasattr(em, "fall_table"):
            return
        from .fall_response import fall_table_cached
        from .regime import regime_view

        if em.fall_table is None:
            em.fall_table = fall_table_cached(self.daily_bars)
        try:
            view = regime_view(self.daily_bars)
        except Exception:
            view = None
        em.regime = view["regime"] if view else None

    def _news_pause(self, now: datetime) -> str | None:
        return f"news pause until {self.news.paused_until:%H:%M}" if self.news.paused(now) else None

    @staticmethod
    def _generator_text(made: dict) -> str:
        payoff = made.get("payoff")
        if payoff == "placed":
            return f"Trade generator placed {made['trade_id']}: {made['proposal']['label']} ({made.get('how')})."
        if payoff == "skip":
            return f"Trade generator: no new trade ({made.get('reason')})."
        if payoff == "no_trade":
            return "Trade generator proposes no trade: " + "; ".join(made.get("reasons") or [])
        if payoff in ("refused", "not_placed"):
            return "Trade generator: not placed: " + "; ".join(made.get("reasons") or [])
        if payoff == "proposed":
            top = (made.get("top") or [{}])[0]
            return f"Trade generator proposes {top.get('label')} (waiting for you)."
        return f"Trade generator: {payoff}."

    def set_generator(self, spec, cfg: Settings) -> None:
        """Step 16 settings from the page: sizing for selling, maximum open trades, daily loss limit."""
        if not isinstance(spec, dict):
            raise ValueError("generator must be an object")
        if self.generator is None:
            return
        with self.lock:
            trader = self.generator
            trader.generator.cfg = cfg
            sizing = spec.get("sizing")
            if sizing is not None:
                if sizing not in SIZINGS:
                    raise ValueError(f"sizing must be one of {SIZINGS}")
                if sizing != trader.generator.rules.sizing:
                    trader.generator.rules = dataclasses.replace(trader.generator.rules, sizing=sizing)
            max_open = spec.get("max_open")
            loss = spec.get("daily_loss_limit")
            if max_open is not None and not 1 <= int(max_open) <= 20:
                raise ValueError("max_open must be between 1 and 20")
            if loss is not None and not 0 < float(loss) <= 1e9:
                raise ValueError("daily_loss_limit must be above zero")
            trader.set_limits(self.clock, max_open, loss)

    def generator_view(self, cfg: Settings, show: bool) -> dict | None:
        """Trader status and, when asked, the proposals at this minute (not journaled)."""
        if self.generator is None or self.sim is None:
            return None
        with self.lock:
            out = {"status": self.generator.status(self.clock), "generation": None}
            if show:
                priced = price_chain(self.frame, cfg, self.clock)
                try:
                    gen = self.generator.generator.generate(
                        priced, self.daily_bars, self.clock, self.events(), list(self.news.items), risk=self.sim.risk,
                        open_trades=self.sim.open_positions(), book=self.book(), today=self.today())
                    out["generation"] = gen.summary()
                except ValueError as err:
                    out["generation"] = {"error": str(err)}
        return jsonable(out)

    def events(self) -> list:
        """Calendar items around the market's clock from the SQLite (add them with add-event)."""
        if self.sim is None or self.sim.store is None:
            return []
        day = self.clock.date()
        return self.sim.store.events_between(day - timedelta(days=1), day + timedelta(days=10))

    def add_headline(self, spec: dict) -> NewsItem:
        """A headline typed into the desk: scored, kept in the SQLite and acted on at once."""
        if not isinstance(spec, dict):
            raise ValueError("news must be an object")
        imp = spec.get("importance")
        item = make_item(self.clock, str(spec.get("headline", "")), "desk", int(imp) if imp not in (None, "", "auto") else None,
                         spec.get("topic") or None, cfg=self.cfg)
        with self.lock:
            if self.sim is not None and self.sim.store is not None:
                save_news(self.sim.store, item)
            self.news.add(item)
            if self.sim is not None:
                raised = self.news.on_capture(self.sim, price_chain(self.frame, self.cfg, self.clock), self.clock)
                self.sim_message = (f"Major headline: tightened {sum(len(a['actions']) for a in raised)} trade(s), "
                                    f"new trades paused until {self.news.paused_until:%H:%M}." if raised
                                    else f"Headline added ({item.topic}, importance {item.importance}, sentiment {item.sentiment:+.2f}).")
        return item

    def overnight_plans(self, cfg: Settings | None = None) -> list[dict]:
        """Step 14 plan for every open paper trade (shown at any time, applied on request)."""
        if self.sim is None or not self.sim.open_positions():
            return []
        cfg = cfg or self.cfg
        priced = price_chain(self.frame, cfg, self.clock)
        made = self.overnight.decide(self.sim, priced, self.clock, self.daily_bars, self.today(), self.events(),
                                     book=self.book(), news_alert=self.news.alert_today(self.clock))
        return [d.summary() for d in made]

    def today(self) -> dict:
        spots = self.day_spots.get(self.clock.date()) or [self.frame.spot]
        return {"day": self.clock.date().isoformat(), "open": spots[0], "high": max(spots), "low": min(spots),
                "close": spots[-1]}

    def book(self) -> dict:
        """What the hard rules need from the paper: today's realized P and L, open loss and margin."""
        today = self.clock.date()
        realized = sum(p.final_gd for p in self.sim.closed_positions() if p.exited_at and p.exited_at.date() == today)
        open_loss = open_margin = 0.0
        for p in self.sim.open_positions():
            m = p.last_mark
            if m is not None:
                open_loss += max(-m.gd, 0.0)
                open_margin += m.margin_used if p.family == "selling" else p.open_premium_paid()
        return {"realized_today": realized, "open_loss": open_loss, "open_margin": open_margin}

    # ---- background running (server only) ------------------------------------------------

    def _note(self, kind: str, text: str, **extra) -> None:
        """Remember something that happened in the background, for the "while you were away" card.
        Call with self.lock held."""
        self.away_seq += 1
        self.away_log.append(dict(seq=self.away_seq, wall=now_local(self.cfg).isoformat(timespec="seconds"),
                                  clock=self.clock.isoformat(), kind=kind, text=text, **extra))
        if len(self.away_log) > AWAY_LOG_LIMIT:
            del self.away_log[:-AWAY_LOG_LIMIT]

    def autorun_status(self, since: int | None = None) -> dict:
        """GET /data/autorun: is the server stepping on its own, and (with ?since=N) what it noted
        after event N."""
        with self.lock:
            sim = self.sim
            out = {
                "available": self.background,
                "on": bool(self.autorun.get("on")),
                "pace": self.autorun.get("pace", "fast"),
                "paces": dict(AUTORUN_PACES),
                "steps": self.autorun_steps,
                "clock": self.clock.isoformat(),
                "seq": self.away_seq,
                "simlab_watching": bool(self.simlab.live_mode and self.live_feed is not None),
                "exit_guard": dict(self.guard_info),
                "open_trades": len(sim.open_positions()) if sim is not None else 0,
                "realized_total": sum(p.final_gd or 0.0 for p in sim.closed_positions()) if sim is not None else 0.0,
                "open_gd": sum(p.last_mark.gd for p in sim.open_positions() if p.last_mark is not None)
                if sim is not None else 0.0,
            }
            if since is not None:
                events = [e for e in self.away_log if e["seq"] > since]
                first_kept = self.away_log[0]["seq"] if self.away_log else self.away_seq + 1
                out["events"] = events[-100:]
                out["events_total"] = len(events) + max(0, first_kept - 1 - since)
        return jsonable(out)

    def autorun_action(self, body: dict) -> dict:
        """POST /data/autorun {"on": bool, "pace": "fast"|"realtime"}: step on the server, page or no page."""
        if not isinstance(body, dict):
            raise ValueError("request body must be a JSON object")
        if not self.background:
            raise ValueError("Background running needs the desk server; this copy only runs while the page is open.")
        with self.lock:
            pace = body.get("pace")
            if pace is not None:
                if pace not in AUTORUN_PACES:
                    raise ValueError(f"pace must be one of {', '.join(AUTORUN_PACES)}")
                self.autorun["pace"] = pace
            if "on" in body:
                on = bool(body["on"])
                if on != bool(self.autorun.get("on")):
                    self.autorun["on"] = on
                    self._autorun_last_wall = _wallclock.monotonic()  # first step one full interval from now
                    self._note("autorun", "Server auto step turned " + ("on." if on else "off."))
            self.dirty = True
        return self.autorun_status()

    def background_tick(self, now_wall: float | None = None) -> int:
        """One beat of the server's runner: a synthetic step when one is due, then the SimLab
        live-paper check. Returns the number of synthetic steps taken (0 or 1)."""
        now_wall = _wallclock.monotonic() if now_wall is None else now_wall
        stepped = 0
        with self.lock:
            interval = AUTORUN_PACES.get(self.autorun.get("pace"), AUTORUN_PACES["fast"])
            if self.autorun.get("on") and now_wall - self._autorun_last_wall >= interval:
                before = len(self.sim.actions) if self.sim is not None else 0
                try:
                    self.advance()
                except Exception as err:
                    self.autorun["on"] = False
                    self._note("error", f"Server auto step stopped: {type(err).__name__}: {err}")
                    self.dirty = True
                    raise
                self.autorun_steps += 1
                self._autorun_last_wall = now_wall
                if self.sim is not None:
                    for record in self.sim.actions[before:]:
                        if record.get("action") == "generator" and (record.get("detail") or {}).get("payoff") in _QUIET_GENERATOR:
                            continue
                        self._note("trade", _describe_sim_action(record), at=record.get("ts"))
                self.dirty = True
                stepped = 1
        if stepped:
            with self._tick_cond:  # let the live stream push the new synthetic quotes
                self._tick_seq += 1
                self._tick_cond.notify_all()
        self._simlab_background_check(now_wall)
        try:
            self._exit_guard_beat(now_wall)
        except Exception:
            log.exception("exit guard hand-off failed")
        try:
            self.opening_auto.tick(self)
        except Exception:
            log.exception("opening model timer failed")
        try:
            self.algo_auto.tick(self)
        except Exception:
            log.exception("algo paper loop timer failed")
        try:
            self.option_minutes.tick(self)
        except Exception:
            log.exception("option minutes timer failed")
        try:
            self.credit_shadow.tick(self)
        except Exception:
            log.exception("credit shadow timer failed")
        if self.history_auto:
            try:
                self.history_housekeeping()
            except Exception:
                log.exception("history housekeeping failed")
        try:
            self._own_daily_bar()
        except Exception:
            log.exception("daily bar after the close failed")
        try:
            self._record_track_forecast()
        except Exception:
            log.exception("track record: saving today's forecasts failed")
        return stepped

    def _own_daily_bar(self) -> None:
        """After the close, add today's Nifty bar to the stored history so the models keep learning from new days:
        the exchange's own open, high, low and close from the broker; without a broker, the desk's own ticks, but
        only when they cover the whole session (ticks from when the page happened to be open give a wrong open,
        close and range). Retried every 5 minutes until one is saved. Never replaces an imported bar."""
        if str(self.db_path) == ":memory:":
            return
        now = now_local(self.cfg)
        today = now.date()
        if self._own_bar_day == today or not is_operating_day(today):
            return
        _, close_dt = session_bounds(today, self.cfg)
        if now < close_dt + timedelta(minutes=self.cfg.eod_capture_delay_minutes):
            return
        wall = _wallclock.time()
        if wall - self._own_bar_try < 300:
            return
        self._own_bar_try = wall
        bar = None
        feed = self.live_feed
        if feed is not None:
            try:
                bar = feed.fetch_day_bar()
            except Exception as err:
                log.warning("daily bar: the broker's day figures failed: %s", err)
        store = TelemetryStore(self.db_path, self.cfg)
        try:
            existing = store.conn.execute("SELECT source FROM daily_bars WHERE day = ?",
                                          (today.isoformat(),)).fetchone()
            if existing is not None and existing["source"] not in ("own", "broker"):
                self._own_bar_day = today          # imported already
            elif bar is not None:
                if store.save_official_bar(today, bar):
                    self._own_bar_day = today
                    log.info("daily bar for %s from the broker: close %.2f", today, bar["close"])
            elif store.build_daily_bar(today, full_session_minutes=20) is not None:
                self._own_bar_day = today
        finally:
            store.close()

    def _record_track_forecast(self) -> None:
        """After the close (and after today's own bar), save what the models say for the track record, once a
        day. Needs today's bar in the stored history; without it (no live data today) nothing is saved."""
        if str(self.db_path) == ":memory:":
            return
        from . import track_record as tr

        now = now_local(self.cfg)
        today = now.date()
        if self._track_day == today or not is_operating_day(today):
            return
        _, close_dt = session_bounds(today, self.cfg)
        if now < close_dt + timedelta(minutes=self.cfg.eod_capture_delay_minutes + 1):
            return
        wall = _wallclock.time()
        if wall - self._track_try < 120:
            return
        self._track_try = wall
        store = TelemetryStore(self.db_path, self.cfg)
        try:
            tr.ensure_schema(store.conn)
            bars = self.stored_bars_before(store, today + timedelta(days=1))
            if len(bars) < 300 or str(bars[-1]["day"])[:10] != today.isoformat():
                return                              # today's bar is not in yet: tried again in 2 minutes
            saved = store.conn.execute("SELECT payload FROM model_forecasts WHERE day = ? AND source = 'live'",
                                       (today.isoformat(),)).fetchone()
            close = float(bars[-1]["close"])
            if saved is not None and abs((json.loads(saved[0]).get("close") or 0) - close) < 0.01:
                self._track_day = today             # saved from this very bar
                return
            events = store.events_between(today - timedelta(days=1), today + timedelta(days=30))
            payload, made_at = tr.forecast_after_close(bars, self.cfg, events, frozenset(store.holidays()))
            if payload:
                tr.record(store.conn, today.isoformat(), "live", made_at, payload, tr.models_signature())
                self._track_day = today
                self._note("models", f"Track record: saved the models' forecasts for {today:%d %b}"
                                     f"{' (again, the day bar changed)' if saved is not None else ''}.")
            self._refresh_calibration(store)
        finally:
            store.close()

    def _refresh_calibration(self, store: TelemetryStore) -> None:
        """Set the gap and fall range widening from the scored track record (results before today only)."""
        from . import calibration
        from . import track_record as tr

        rows = tr.load(store.conn)
        if not rows:
            return
        cal = tr.walk_forward(tr.score_rows(rows, store.daily_bars()))
        g, f = cal["gap"], cal["fall"]
        calibration.set_scale("gap", g["scale"], nights=g["nights"], through=g["through"])
        calibration.set_scale("fall", f["scale"], falls=f["falls"])
        with self.lock:
            self._track_cache = None

    def start_track_replay(self) -> threading.Thread | None:
        """Replay the past year for the track record in a background thread (once per set of trained models;
        later starts only add missing days). Runs at low priority with short pauses so the desk stays quick."""
        if str(self.db_path) == ":memory:":
            return None

        def run() -> None:
            from . import track_record as tr

            try:
                import os
                os.setpriority(os.PRIO_PROCESS, threading.get_native_id(), 10)   # Linux: this thread only
            except (AttributeError, OSError):
                pass
            self.track_replay.update(state="running", done=0, total=0)

            def progress(done: int, total: int) -> None:
                self.track_replay.update(done=done, total=total)

            store = TelemetryStore(self.db_path, self.cfg)
            try:
                written = tr.replay(store, self.cfg, pause=0.05, stop=self._track_stop.is_set, progress=progress)
                self._refresh_calibration(store)
                self.track_replay.update(state="done", written=written)
                if written:
                    log.info("track record: replayed %d past days", written)
            except Exception:
                log.exception("track record: replay failed")
                self.track_replay.update(state="failed")
            finally:
                store.close()

        thread = threading.Thread(target=run, name="track-replay", daemon=True)
        thread.start()
        return thread

    def track_record_page(self) -> dict:
        """GET /data/track_record: the saved forecasts scored against what happened."""
        from . import track_record as tr

        if str(self.db_path) == ":memory:":
            return {"groups": [], "recent": [], "replay": dict(self.track_replay), "note": "no database"}
        store = TelemetryStore(self.db_path, self.cfg)
        try:
            tr.ensure_schema(store.conn)
            n, last = store.conn.execute("SELECT COUNT(*), MAX(made_at) FROM model_forecasts").fetchone()
            bars_n, bars_last = store.conn.execute("SELECT COUNT(*), MAX(day) FROM daily_bars").fetchone()
            key = (n, last, bars_n, bars_last)
            cached = self._track_cache
            if cached and cached[0] == key:
                card = cached[1]
            else:
                card = tr.scorecard(tr.load(store.conn), store.daily_bars(), tr.training_cutoff())
                self._track_cache = (key, card)
        finally:
            store.close()
        from .calibration import info

        return jsonable({**card, "replay": dict(self.track_replay), "applied": info()})

    def _exit_guard_beat(self, now_wall: float) -> None:
        """The desk's side of the exit guard: publish the open live positions, say the desk is alive, take the
        list of positions the guard is watching (their SL and target exits are left to it), and apply the exits
        it recorded, including any recorded while the desk was down."""
        if str(self.db_path) == ":memory:":
            return
        from . import exit_guard as eg

        if self._guard_conn is None:
            self._guard_conn = eg.connect(self.db_path)
        conn = self._guard_conn
        with self.lock:
            book = self.simlab.guard_book()
        eg.publish_book(conn, book)
        if now_wall - self._guard_beat_wall >= 5.0 or self._guard_beat_wall == 0.0:
            eg.beat(conn, eg.DESK, "running")
            self._guard_beat_wall = now_wall
        watching = eg.guard_watching(conn)
        events = eg.pending_exits(conn)
        hb = eg.heartbeat(conn, eg.GUARD)
        with self.lock:
            lab = self.simlab
            lab.guarded = watching
            self.guard_info = {"running": bool(hb and hb["age"] <= eg.GUARD_FRESH_SECONDS),
                               "status": (hb or {}).get("status") or "not running", "watching": sorted(watching)}
            holder = None
            if book:
                holder = "guard" if all(watching.get(p["trade_id"]) == p["version"] for p in book) else "desk"
            if holder != self._guard_holder and holder is not None:
                if holder == "guard":
                    self._note("simlab", f"Exit guard is watching SL and target for {len(book)} live SimLab "
                                         f"position(s), in its own process.")
                else:
                    self._note("simlab", f"Exit guard not watching every live position "
                                         f"({self.guard_info['status']}): the desk checks SL and target itself.")
                self.dirty = True
            self._guard_holder = holder
            for e in events:
                outcome = lab.apply_guard_exit(e)
                eg.mark_applied(conn, e["event_id"], outcome)
                pos = next((p for p in lab.positions if p.trade_id == e["trade_id"]), None)
                if outcome == "applied" and pos is not None:
                    text = (f"SimLab {pos.trade_id} ({pos.title}) closed by the exit guard: {e.get('note')} at "
                            f"{e.get('at', '')[11:16]}.")
                    self._note("simlab", text, gd=lab._position_pnl(pos))
                    self._notify("trades", text)
                else:
                    self._note("simlab", f"Exit guard's exit of {e['trade_id']} not applied: {outcome}.")
                self.dirty = True

    def models_page(self) -> dict:
        """GET /data/models: every trained model (status, validation, where the desk uses it), what they say about
        the market now and about each open SimLab position, and where each part of the desk runs."""
        from .models_view import market_now, model_cards, position_insights, runtime_map
        from .pricing import atm_iv

        now = now_local(self.cfg)
        with self.lock:
            lab = self.simlab
            frame = lab.last_live_frame if lab.live_mode and lab.last_live_frame is not None else self.live_frame
            practice_bars = list(self.daily_bars or ())
            guard = dict(self.guard_info)
            spot = lab.sim_spot if lab.live_mode else (frame.spot if frame is not None else math.nan)
            vix = lab.sim_vix if lab.live_mode else (frame.vix if frame is not None else math.nan)
        iv = expiry = None
        if frame is not None:
            try:
                priced = price_chain(frame, self.cfg, now)
                live = [e for e in priced.expiries() if priced.taus[e] > 0]
                if live:
                    expiry = live[0]
                    iv = atm_iv(priced, expiry)
            except Exception:
                log.exception("models page: pricing the live chain failed")
        # The real market: the stored daily history (the trained models' own data), as the live views use.
        # The practice market's made-up history only when nothing is stored.
        events, holidays, bars, source = [], frozenset(), [], "practice"
        if str(self.db_path) != ":memory:":
            store = TelemetryStore(self.db_path, self.cfg)
            try:
                events = store.events_between(now.date() - timedelta(days=1), now.date() + timedelta(days=30))
                holidays = frozenset(store.holidays())
                # After the close today's own bar counts (its close strength sets the gap model's bucket).
                after_close = now >= session_bounds(now.date(), self.cfg)[1]
                bars = self.stored_bars_before(store, now.date() + timedelta(days=1 if after_close else 0))
            finally:
                store.close()
        if len(bars) >= 60:
            source = "stored"
        else:
            bars = practice_bars
        if not finite(spot) and bars:
            spot, vix = float(bars[-1]["close"]), float(bars[-1].get("vix_close") or math.nan)
        market = market_now(bars, spot, vix, now, events, iv=iv, expiry=expiry, cfg=self.cfg, holidays=holidays)
        with self.lock:
            positions = position_insights(self.simlab, market, now, self.cfg)
        market = {k: v for k, v in market.items() if not k.startswith("_")}
        return jsonable({"models": model_cards(), "market": market, "positions": positions,
                         "simlab_live": bool(self.simlab.live_mode), "runtime": runtime_map(guard),
                         "exit_guard": guard, "history": {"days": len(bars), "source": source,
                                                          "first": bars[0]["day"] if bars else None,
                                                          "last": bars[-1]["day"] if bars else None}})

    def _simlab_background_check(self, now_wall: float) -> None:
        """SimLab in live paper mode: keep checking GTT triggers and SL/target against live prices
        during market hours, as the page does while it is open. Paper only: nothing is sent to a broker."""
        with self.lock:
            lab = self.simlab
            busy = any(p.status == "open" for p in lab.positions) or any(g.status == "pending" for g in lab.gtts)
            if not (lab.live_mode and self.live_feed is not None and busy):
                return
            if now_wall - self._simlab_last_wall < LIVE_CHAIN_TTL_SECONDS:
                return
        now = now_local(self.cfg)
        open_dt, close_dt = session_bounds(now.date(), self.cfg)
        if not (is_operating_day(now.date()) and open_dt <= now <= close_dt):
            return
        with self.lock:
            self._simlab_last_wall = now_wall
            open_before = {p.trade_id for p in lab.positions if p.status == "open"}
            pending_before = {g.gtt_id for g in lab.gtts if g.status == "pending"}
        try:
            frame = self._ensure_live_frame_for_simlab()  # network call: not under the lock
        except Exception as err:
            with self.lock:
                msg = f"SimLab live check failed: {err}"
                if msg != self._simlab_last_error:  # say it once, not every 15 seconds
                    self._simlab_last_error = msg
                    self._note("error", msg)
                    self.dirty = True
            return
        with self.lock:
            self._simlab_last_error = ""
            self._watch_simlab_open_legs()
            lab.sync_live_frame(frame, self.cfg)
            for g in lab.gtts:
                if g.gtt_id in pending_before and g.status == "triggered":
                    self._note("simlab", f"SimLab GTT triggered: {g.title} at spot {g.triggered_spot:,.0f}, "
                                         f"opened {g.trade_id}.")
            for p in lab.positions:
                if p.trade_id in open_before and p.status == "exited":
                    self._note("simlab", f"SimLab {p.trade_id} ({p.title}) closed: {p.sl_note}.",
                               gd=lab._position_pnl(p))
            self.dirty = True

    def synthetic_view(self, cfg: Settings | None = None, templates: dict | None = None,
                       custom: dict | None = None, after_days: float = 1.0, edge_window_days: float = 1.0,
                       carry_sessions: int = 1, evaluate: dict | None = None, picker: dict | None = None,
                       chain_expiry: date | None = None) -> dict:
        with self.lock:
            frame, prev, clock, seed, market = self.frame, self.prev, self.clock, self.seed, dict(self.market)
            bars = self.daily_bars
            carry_ctx = {"bars": bars, "today": self.today(), "sessions": carry_sessions}
            eval_ctx = None
            if evaluate and evaluate.get("key") and self.sim is not None:
                eval_ctx = {"key": evaluate["key"], "holding": evaluate.get("holding", "intraday"), "bars": bars,
                            "book": self.book()}
            events = self.events()
            news_items = list(self.news.items)
            if eval_ctx is not None:
                eval_ctx["news"] = news_items
            pick_ctx = {"bars": bars, "today": self.today(), "rank": bool((picker or {}).get("rank")),
                        "suggest": bool((picker or {}).get("suggest")),
                        "book": self.book() if self.sim is not None else None, "news": news_items}
            plans = self.overnight_plans(cfg)
            news_panel = news_view(news_items, events, clock, cfg or self.cfg, self.news)
            sim_state = jsonable(self.sim.state(clock)) if self.sim is not None else None
            message, self.sim_message = self.sim_message, ""
        view = desk_view(frame, cfg or self.cfg, prev=prev, now=clock, templates=templates, custom=custom,
                         after_days=after_days, volatility_bars=bars, edge_window_days=edge_window_days,
                         carry_context=carry_ctx, evaluation_context=eval_ctx, pick_context=pick_ctx, events=events,
                         chain_expiry=chain_expiry,
                         # A step, reset or adjust puts in a new frame; until then the slow sections are reused.
                         heavy_key=("synthetic", id(frame), frame.ts, frame.spot, frame.vix, clock, seed))
        view["news"] = news_panel
        # Spot and VIX as the market stands now (they move with every step), so editing starts from there.
        market.update(spot=round(frame.spot, 2), vix=round(frame.vix, 2))
        view.update({"mode": "synthetic", "seed": seed, "market": market, "market_defaults": DEFAULT_MARKET})
        if sim_state is not None:
            sim_state.update({"available": True, "message": message, "overnight": jsonable(plans),
                              "overnight_decide_at": self.overnight.rules.decide_at.isoformat(timespec="minutes")})
        view["simulator"] = sim_state
        return view

    # ---- live broker view ----------------------------------------------------------------

    def _overlay_live_ticks(self, frame: ChainFrame, feed: BrokerFeed) -> ChainFrame:
        ticks = feed.live_ticks()
        if not ticks:
            return frame
        spot, futures, vix = frame.spot, frame.futures, frame.vix
        uid = str(getattr(feed, "underlying_id", ""))
        vid = str(getattr(feed, "_vix_id", "") or "")
        fid = str(getattr(feed, "_fut_id", "") or "")
        if uid and uid in ticks and ticks[uid].get("ltp") is not None:
            spot = float(ticks[uid]["ltp"])
        if vid and vid in ticks and ticks[vid].get("ltp") is not None:
            vix = float(ticks[vid]["ltp"])
        if fid and fid in ticks and ticks[fid].get("ltp") is not None:
            futures = float(ticks[fid]["ltp"])
        fno_map = getattr(feed, "_fno_contracts", {})
        if not fno_map:
            return dataclasses.replace(frame, spot=spot, futures=futures, vix=vix, ts=now_local(self.cfg))
        new_rows: list[ChainRow] = []
        for r in frame.rows:
            contract = fno_map.get(r.key())
            tick = ticks.get(contract["id"]) if contract else None
            if tick:
                has_ws_ltp = tick.get("ltp") is not None
                new_rows.append(
                    ChainRow(
                        expiry=r.expiry,
                        strike=r.strike,
                        kind=r.kind,
                        ltp=tick["ltp"] if has_ws_ltp else r.ltp,
                        bid=tick["bid"] if tick.get("bid") is not None else (math.nan if has_ws_ltp else r.bid),
                        ask=tick["ask"] if tick.get("ask") is not None else (math.nan if has_ws_ltp else r.ask),
                        bid_qty=tick["bid_qty"] if tick.get("bid_qty") is not None else r.bid_qty,
                        ask_qty=tick["ask_qty"] if tick.get("ask_qty") is not None else r.ask_qty,
                        volume=tick["volume"] if tick.get("volume") is not None else r.volume,
                        oi=tick["oi"] if tick.get("oi") is not None else r.oi,
                        iv=tick["iv"] if tick.get("iv") is not None else r.iv,
                    )
                )
            else:
                new_rows.append(r)
        return ChainFrame(
            ts=now_local(self.cfg),
            spot=spot,
            rows=new_rows,
            futures=futures,
            vix=vix,
            source=frame.source,
        )

    def stored_bars_before(self, store: TelemetryStore, day: date) -> list[dict]:
        """Stored daily bars before `day`, as the same list object while the history is unchanged: the fitted
        models (volatility, regime, fall table, gap model) are cached on the list, so they are refitted only
        when a day is added, not on every refresh."""
        n, last = store.conn.execute("SELECT COUNT(*), MAX(day) FROM daily_bars WHERE day < ?",
                                     (day.isoformat(),)).fetchone()
        # The last bar's own figures too: a day bar replaced by the broker's keeps the count and the day.
        tail = store.conn.execute("SELECT open, high, low, close, vix_close, source FROM daily_bars WHERE day = ?",
                                  (last,)).fetchone() if last else None
        key = (str(store.path) if hasattr(store, "path") else id(store), day.isoformat(), n, last,
               tuple(tail) if tail else None)
        with self.lock:
            cached = self._stored_bars_cache
        if cached and cached[0] == key:
            return cached[1]
        bars = [b for b in store.daily_bars() if b["day"] < day.isoformat()]
        with self.lock:
            self._stored_bars_cache = (key, bars)
        return bars

    def _live_bars_for(self, frame: ChainFrame, store: TelemetryStore) -> tuple[list[dict], str]:
        bars = self.stored_bars_before(store, frame.ts.date())
        if len(bars) >= 60:
            return bars, "stored"
        day = frame.ts.date()
        with self.lock:
            cached = self._live_fallback_bars
        if cached and cached[0] == day:
            return cached[1], "calibrated_fallback"
        vol = float(frame.vix) / 100.0 / 1.1 if finite(frame.vix) and frame.vix > 0 else 0.13
        spot = float(frame.spot) if finite(frame.spot) and frame.spot > 0 else 24000.0
        synth = synthetic_daily_bars(day - timedelta(days=440), 300, seed=7, spot=spot, long_trade_vol=vol)
        scale = spot / synth[-1]["close"]
        scaled = [
            dict(b, open=b["open"] * scale, high=b["high"] * scale, low=b["low"] * scale, close=b["close"] * scale)
            for b in synth
        ]
        with self.lock:
            self._live_fallback_bars = (day, scaled)
        return scaled, "calibrated_fallback"

    def _record_live(self, frame: ChainFrame, store: TelemetryStore) -> bool:
        """Keep the live chain for the History tab: one snapshot per capture interval, in market
        hours only. Skipped when the store already has a recent one (for example from the logger)."""
        ts = localize(frame.ts, self.cfg)
        if not is_operating_day(ts.date()):
            return False
        open_dt, close_dt = session_bounds(ts.date(), self.cfg)
        if not (open_dt <= ts <= close_dt):
            return False
        try:
            latest = store.latest_capture_time()
            if latest is not None and abs((ts - localize(latest, self.cfg)).total_seconds()) < \
                    self.cfg.record_interval_minutes * 60:
                return False
            store.save_frame(frame)
            hist.register_day(store, ts.date(), "recorded", now_local(self.cfg))
            return True
        except Exception:   # recording is a convenience: never let it break the live view
            return False

    def live_view(
        self,
        cfg: Settings | None = None,
        templates: dict | None = None,
        custom: dict | None = None,
        after_days: float = 1.0,
        edge_window_days: float = 1.0,
        picker: dict | None = None,
        evaluate: dict | None = None,
        force_refresh: bool = False,
        chain_expiry: date | None = None,
    ) -> dict:
        broker_info = self.broker_status()
        with self.lock:
            feed = self.live_feed
        if feed is None:
            return {
                "mode": "live",
                "live_ready": False,
                "needs_token": True,
                "broker": broker_info,
                "error": "No live broker is connected. Open Broker settings to connect.",
                "simulator": {"available": False},
            }

        now = now_local(cfg or self.cfg)
        try:
            # A later expiry the page picked is fetched with the nearest ones until another is picked.
            wanted = {chain_expiry} if chain_expiry is not None else set()
            if hasattr(feed, "extra_expiries") and wanted != feed.extra_expiries:
                feed.extra_expiries = wanted
                with self.lock:
                    have = self.live_frame is not None and chain_expiry in self.live_frame.expiries()
                force_refresh = force_refresh or (chain_expiry is not None and not have)
            with self.lock:
                stale = (
                    force_refresh
                    or self.live_frame is None
                    or (_wallclock.monotonic() - self.live_last_fetch_wall) >= LIVE_CHAIN_TTL_SECONDS
                )
            if stale:
                fetched = feed.fetch_frame(now)
                with self.lock:
                    if self.live_frame is not None and self.live_frame.ts.date() == fetched.ts.date():
                        self.live_prev = self.live_frame
                    self.live_frame = fetched
                    self.live_last_fetch_wall = _wallclock.monotonic()
            with self.lock:
                frame = self._overlay_live_ticks(self.live_frame, feed)
                prev = self.live_prev
                # The broker's chain snapshot (refreshed every LIVE_CHAIN_TTL_SECONDS): the strategy library, picks
                # and models are worked out once per snapshot; the chain table and spot still follow every tick.
                heavy_key = ("live", id(self.live_frame), self.live_frame.ts, self.live_last_fetch_wall)
                if finite(frame.spot):
                    self.live_day_spots.setdefault(frame.ts.date(), []).append(frame.spot)
        except TokenExpiredError as err:
            self._notify("feed", "the broker token has expired; enter today's token on the desk.",
                         key="token-expired", cooldown=3 * 3600)
            return {
                "mode": "live",
                "live_ready": False,
                "needs_token": True,
                "broker": self.broker_status(),
                "error": str(err),
                "simulator": {"available": False},
            }
        except NotImplementedError as err:
            return {
                "mode": "live",
                "live_ready": False,
                "needs_token": False,
                "broker": self.broker_status(),
                "error": str(err),
                "simulator": {"available": False},
            }
        except Exception as err:
            self._notify("feed", f"live feed error ({type(err).__name__}); the live view is not updating.",
                         key="feed-error", cooldown=1800)
            return {
                "mode": "live",
                "live_ready": False,
                "needs_token": False,
                "broker": self.broker_status(),
                "error": f"Live feed error: {err}",
                "simulator": {"available": False},
            }

        if not frame.rows:
            return {
                "mode": "live",
                "live_ready": False,
                "needs_token": False,
                "broker": self.broker_status(),
                "error": "Live broker returned an empty option chain (market may be closed or no strikes matched).",
                "simulator": {"available": False},
            }

        store = self._store()
        try:
            self._record_live(frame, store)
            bars, bars_source = self._live_bars_for(frame, store)
            events = store.events_between(frame.ts.date(), frame.ts.date() + timedelta(days=10))
            news_items = news_between(store, frame.ts - timedelta(days=1), frame.ts)
        finally:
            store.close()
        # Step 15: stored headlines feed the evaluator and the picker here too (read only: alerts act on the paper).

        eval_ctx = None
        if evaluate and evaluate.get("key"):
            eval_ctx = {
                "key": evaluate["key"],
                "holding": evaluate.get("holding", "intraday"),
                "bars": bars,
                "news": news_items,
            }

        view = desk_view(
            frame,
            cfg or self.cfg,
            prev=prev,
            now=frame.ts,
            templates=templates,
            custom=custom,
            after_days=after_days,
            volatility_bars=bars,
            edge_window_days=edge_window_days,
            events=events,
            evaluation_context=eval_ctx,
            pick_context={"bars": bars, "rank": bool((picker or {}).get("rank")), "suggest": bool((picker or {}).get("suggest")), "news": news_items},
            chain_expiry=chain_expiry,
            heavy_key=heavy_key,
        )
        try:
            later = feed.available_expiries(now) if hasattr(feed, "available_expiries") else []
        except Exception:
            later = []
        if later:
            view["chain_expiries"] = [e.isoformat() for e in later]
        view["news"] = news_view(news_items, events, frame.ts, cfg or self.cfg)
        view.update({
            "mode": "live",
            "live_ready": True,
            "needs_token": False,
            "bars_source": bars_source,
            "broker": self.broker_status(),
            "simulator": {"available": False},
        })
        return view

    # ---- interactive simulation lab ------------------------------------------------------

    def _active_chain_for_simlab(self, prefer_mode: str | None = None) -> tuple[ChainFrame, str]:
        with self.lock:
            if prefer_mode == "live" and self.live_frame is not None:
                if self.live_feed is not None:
                    return self._overlay_live_ticks(self.live_frame, self.live_feed), "live"
                return self.live_frame, "live"
            if prefer_mode is None and self.live_frame is not None and self.live_feed is not None:
                return self._overlay_live_ticks(self.live_frame, self.live_feed), "live"
            return self.frame, "synthetic"

    def _ensure_live_frame_for_simlab(self) -> ChainFrame:
        with self.lock:
            feed = self.live_feed
        if feed is None:
            raise BrokerConfigError("No live broker connected. Connect your data broker in Settings first.")
        now = now_local(self.cfg)
        with self.lock:
            stale = (
                self.live_frame is None
                or (_wallclock.monotonic() - self.live_last_fetch_wall) >= LIVE_CHAIN_TTL_SECONDS
            )
        if stale:
            fetched = feed.fetch_frame(now)
            with self.lock:
                if self.live_frame is not None and self.live_frame.ts.date() == fetched.ts.date():
                    self.live_prev = self.live_frame
                self.live_frame = fetched
                self.live_last_fetch_wall = _wallclock.monotonic()
        with self.lock:
            return self._overlay_live_ticks(self.live_frame, feed)

    def _watch_simlab_open_legs(self) -> None:
        feed = self.live_feed
        if feed is None:
            return
        fno_map = getattr(feed, "_fno_contracts", None)
        if not fno_map:
            return
        contracts = []
        for pos in self.simlab.positions:
            for leg in pos.legs:
                if leg.status == "open":
                    c = fno_map.get((leg.expiry, leg.strike, leg.kind))
                    if c:
                        contracts.append(c)
        if contracts:
            feed.watch(contracts)

    def simlab_state(self, prefer_mode: str | None = None) -> dict:
        if self.simlab.live_mode:
            try:
                live_frame = self._ensure_live_frame_for_simlab()
                with self.lock:
                    self._watch_simlab_open_legs()
                    self.simlab.sync_live_frame(live_frame, self.cfg)
                    return jsonable(self.simlab.state())
            except Exception:
                pass
        frame, mode = self._active_chain_for_simlab(prefer_mode)
        with self.lock:
            self.simlab.ensure_seeded(frame, source_mode=mode, cfg=self.cfg)
            return jsonable(self.simlab.state())

    def simlab_action(self, body: dict) -> dict:
        if not isinstance(body, dict):
            raise ValueError("request body must be a JSON object")
        action = str(body.get("action") or "state").strip().lower()
        cfg = settings_with(self.cfg, body.get("settings"))
        source_mode = body.get("source_mode")
        if action == "set_live_mode":
            enabled = bool(body.get("live_mode"))
            if enabled:
                live_frame = self._ensure_live_frame_for_simlab()
                with self.lock:
                    self.simlab.set_live_mode(True)
                    self._watch_simlab_open_legs()
                    self.simlab.sync_live_frame(live_frame, cfg)
                    return jsonable(self.simlab.state())
            with self.lock:
                self.simlab.set_live_mode(False)
                return jsonable(self.simlab.state())

        frame, mode = self._active_chain_for_simlab(source_mode)
        with self.lock:
            if action == "seed":
                self.simlab.seed(frame, source_mode=mode, cfg=cfg, reset_scenario=True)
            elif action == "preview_basket":
                self.simlab.ensure_seeded(frame, source_mode=mode, cfg=cfg)
                return jsonable(self.simlab.preview_basket(
                    raw_legs=body.get("legs") or [],
                    unit_multiple=body.get("unit_multiple"),
                    sl_multiple=body.get("sl_multiple"),
                    target_fraction=body.get("target_fraction"),
                ))
            elif action == "execute":
                if body.get("reseed") or not self.simlab.positions:
                    self.simlab.seed(frame, source_mode=mode, cfg=cfg, reset_scenario=True)
                self.simlab.execute_basket(
                    title=body.get("title") or "Basket",
                    raw_legs=body.get("legs") or [],
                    frame=frame,
                    source_mode=mode,
                    unit_multiple=body.get("unit_multiple"),
                    cfg=cfg,
                    sl_gd=body.get("sl_gd"),
                    target_gd=body.get("target_gd"),
                    sl_multiple=body.get("sl_multiple"),
                    target_fraction=body.get("target_fraction"),
                    trailing_sl=body.get("trailing_sl", True),
                )
                if body.get("live_mode") is True and self.live_feed is not None and self.live_frame is not None:
                    self.simlab.set_live_mode(True)
                    self._watch_simlab_open_legs()
                    self.simlab.sync_live_frame(self._overlay_live_ticks(self.live_frame, self.live_feed), cfg)
            elif action == "place_gtt":
                self.simlab.ensure_seeded(frame, source_mode=mode, cfg=cfg)
                self.simlab.place_gtt(
                    title=body.get("title") or "GTT Order",
                    trigger_type=str(body.get("trigger_type") or "spot_above"),
                    trigger_value=float(body.get("trigger_value") or 0),
                    raw_legs=body.get("legs") or [],
                    sl_gd=body.get("sl_gd"),
                    target_gd=body.get("target_gd"),
                    sl_multiple=body.get("sl_multiple"),
                    target_fraction=body.get("target_fraction"),
                    trailing_sl=body.get("trailing_sl", True),
                    unit_multiple=body.get("unit_multiple"),
                )
            elif action == "cancel_gtt":
                self.simlab.cancel_gtt(str(body.get("gtt_id", "")))
            elif action == "rearm_gtt":
                self.simlab.rearm_gtt(str(body.get("gtt_id", "")))
            elif action == "set_market":
                self.simlab.ensure_seeded(frame, source_mode=mode, cfg=cfg)
                self.simlab.set_market(
                    spot=body.get("spot"),
                    vix=body.get("vix"),
                    days_forward=body.get("days_forward"),
                )
            elif action == "reset_market":
                self.simlab.ensure_seeded(frame, source_mode=mode, cfg=cfg)
                self.simlab.reset_market()
            elif action == "set_levels":
                self.simlab.set_position_levels(
                    str(body.get("trade_id", "")),
                    sl_gd=body.get("sl_gd"),
                    target_gd=body.get("target_gd"),
                    trailing_sl=body.get("trailing_sl"),
                )
            elif action == "set_auto_exit":
                enabled = bool(body.get("auto_exit", True))
                self.simlab.auto_exit_on_levels = enabled
                if enabled:
                    for pos in self.simlab.positions:
                        pos.auto_exit_armed = True
                self.simlab.evaluate_levels()
            elif action == "exit_leg":
                self.simlab.exit_leg(str(body.get("trade_id", "")), str(body.get("leg_id", "")))
            elif action == "exit_position":
                self.simlab.exit_position(str(body.get("trade_id", "")))
            elif action == "exit_all":
                self.simlab.exit_all()
            elif action == "remove_position":
                removed = self.simlab.remove_position(str(body.get("trade_id", "")))
                self._note("simlab", f"SimLab {removed.trade_id} ({removed.title}) removed"
                                     f"{' while open' if removed.status == 'open' else ''}.")
            elif action == "reopen_leg":
                self.simlab.reopen_leg(str(body.get("trade_id", "")), str(body.get("leg_id", "")))
                if self.simlab.live_mode:
                    self._watch_simlab_open_legs()
            elif action == "reopen_position":
                self.simlab.reopen_position(str(body.get("trade_id", "")))
                if self.simlab.live_mode:
                    self._watch_simlab_open_legs()
            elif action == "undo_exit":
                self.simlab.undo_exit()
                if self.simlab.live_mode:
                    self._watch_simlab_open_legs()
            elif action == "undo_all_exits":
                self.simlab.undo_all_exits()
                if self.simlab.live_mode:
                    self._watch_simlab_open_legs()
            elif action == "clear":
                self.simlab.clear()
                self.simlab.seed(frame, source_mode=mode, cfg=cfg, reset_scenario=True)
            elif action == "state":
                self.simlab.ensure_seeded(frame, source_mode=mode, cfg=cfg)
            else:
                raise ValueError(f"unknown simlab action {action!r}")
            return jsonable(self.simlab.state())

    def set_exit_manager(self, spec, cfg: Settings) -> None:
        """Switch the step 13 exit manager on or off for every paper trade, with its rule choices."""
        if not isinstance(spec, dict):
            raise ValueError("exit_manager must be an object")
        if self.sim is None:
            return
        with self.lock:
            if not spec.get("on"):
                self.sim.exit_manager = None
                return
            wall = spec.get("wall_break", "exit")
            event = spec.get("event_action", "tighten")
            rules = ExitManagerRules(wall_break=wall, event_action=event)
            current = self.sim.exit_manager
            if current is None or current.rules != rules:
                self.sim.exit_manager = ExitManager(rules, cfg)
            self._feed_exit_manager_models()

    def sim_action(self, spec: dict, cfg: Settings, templates: dict, custom: dict | None) -> None:
        """Place or exit a paper position on the synthetic market (manual price entry)."""
        action = spec.get("action")
        with self.lock:
            priced = price_chain(self.frame, cfg, self.clock)
            if action == "exit":
                trade_id = str(spec.get("trade_id", ""))
                self.sim.exit(trade_id, "manual", priced, self.clock)
                self.sim_message = f"Exited {trade_id}."
                return
            if action == "exit_all":
                for pos in self.sim.open_positions():
                    self.sim.exit(pos.trade_id, "manual", priced, self.clock)
                self.sim_message = "Exited every open position."
                return
            if isinstance(action, str) and action.startswith("generator_"):
                self._generator_action(spec, priced)
                return
            if action == "apply_overnight":
                made = self.overnight.decide_and_apply(self.sim, priced, self.clock, self.daily_bars, self.today(), self.events(),
                                          book=self.book(), news_alert=self.news.alert_today(self.clock))
                done = [f"{d.trade_id} {d.action.replace('_', ' ')}" for d in made if d.action != "none"]
                self.sim_message = ("Overnight plan applied: " + ", ".join(done) + ".") if done else "No trade to plan for tonight."
                return
            if action in ("place", "place_carry") and self.news.paused(self.clock):
                last = self.news.alerts[-1]["headline"] if self.news.alerts else "a major headline"
                self.sim_message = f"Paused by news until {self.news.paused_until:%H:%M}: no new trades after \"{last[:80]}\"."
                self.sim.log_refusal(spec.get("key", "carry"), ["news pause"], self.clock)
                return
            if action == "place_carry":
                from .carry import CarryRules, carry_decision, gap_model_cached

                sessions = int(spec.get("sessions", 1))
                if not 1 <= sessions <= 5:
                    raise ValueError("carry sessions must be between 1 and 5")
                rules = CarryRules(max_sessions=sessions, paths=400)
                decision = carry_decision(priced, self.daily_bars, self.today(), self.clock, cfg, rules,
                                          gap_model=gap_model_cached(self.daily_bars), risk=self.sim.risk)
                if not decision.carry:
                    self.sim_message = "Carry decision says skip: " + decision.reasons[-1]
                    return
                try:
                    pos = self.sim.place(decision.build, priced, self.clock, holding=decision.holding,
                                         buyer_rules=decision.buyer_rules)
                    self.sim_message = f"Placed {pos.trade_id}: {decision.build.title}, {decision.units} unit(s)."
                except LimitBreach as err:
                    self.sim_message = "Refused by risk limits: " + "; ".join(err.reasons)
                return
            if action != "place":
                raise ValueError("simulator action must be place, place_carry, exit, exit_all, apply_overnight, "
                                 "generator_stage, generator_place, generator_shutdown or generator_resume")
            key = spec.get("key")
            holding = spec.get("holding", "intraday")
            if holding not in HOLDINGS:
                raise ValueError(f"holding must be one of {HOLDINGS}")
            if key == CUSTOM_KEY:
                if not custom:
                    raise ValueError("the custom strategy has no legs yet")
                b = custom_build(custom, priced, priced.nearest_expiry(), cfg)
            elif key in FULL_LIBRARY:
                template, units = templates.get(key, (FULL_LIBRARY[key], 1))
                units = int(spec.get("units", units))
                if template.family == "buying":
                    template = with_holding(template, holding)
                expiry = pick_expiry(priced, template.expiry_rule) if template.expiry_rule else priced.nearest_expiry()
                b = build(template, priced, expiry, units=units, cfg=cfg)
            else:
                raise ValueError(f"unknown strategy {key}")
            from .evaluator import EvaluatorSettings, evaluate_entry
            from .regime import regime_view

            regime = regime_view(self.daily_bars)
            verdict = evaluate_entry(b, priced, self.daily_bars, self.clock, holding, cfg, EvaluatorSettings(paths=1000),
                                     regime=regime["regime"] if regime else None, book=self.book())
            if verdict.breaches:
                self.sim_message = "Refused by hard rules: " + "; ".join(verdict.breaches)
                self.sim.log_refusal(b.key, verdict.breaches, self.clock)
                return
            try:
                pos = self.sim.place(b, priced, self.clock, holding=holding)
                note = "" if verdict.take else f" The evaluator said skip: {verdict.reasons[0]}"
                self.sim_message = f"Placed {pos.trade_id}: {b.title} ({pos.family}).{note}"
            except LimitBreach as err:
                self.sim_message = "Refused by risk limits: " + "; ".join(err.reasons)

    def _generator_action(self, spec: dict, priced) -> None:
        """Step 16 actions on the paper: stage, place a proposal (stage A), kill switch, resume."""
        trader = self.generator
        if trader is None:
            raise ValueError("the trade generator needs the paper simulator")
        action = spec["action"]
        if action == "generator_stage":
            stage = spec.get("stage")
            if stage not in STAGES:
                raise ValueError(f"stage must be one of {STAGES} (the live stage is not built)")
            trader.set_stage(stage, self.clock)
            self.sim_message = ("Trade generator: stage B, it places the top proposal itself at "
                                + ", ".join(t.isoformat(timespec="minutes") for t in trader.rules.entry_times) + "."
                                if stage == "paper" else "Trade generator: stage A, proposals only; you decide.")
        elif action == "generator_place":
            key = spec.get("key")
            if key is None:
                gen = trader.propose(priced, self.daily_bars, self.clock, self.today(), self.events(), list(self.news.items))
                best = gen.best()
                if best is None:
                    self.sim_message = "Trade generator proposes no trade: " + "; ".join(gen.no_trade_reasons()[:2])
                    return
                key, style, holding = best.key, best.style, best.holding
            else:
                style, holding = spec.get("style", "as built"), spec.get("holding", "intraday")
            made = trader.approve(priced, self.clock, self.daily_bars, str(key), str(style), str(holding), self.today(),
                                  self.events(), list(self.news.items), self._news_pause(self.clock))
            self.sim_message = self._generator_text(made)
        elif action == "generator_shutdown":
            n = trader.shutdown(str(spec.get("reason") or "by hand"), priced, self.clock)
            self.sim_message = f"Kill switch: exited {n} trade(s); no new trades until you resume."
        elif action == "generator_resume":
            trader.resume(self.clock)
            self.sim_message = "Trade generator resumed."
        else:
            raise ValueError("generator action must be generator_stage, generator_place, generator_shutdown "
                             "or generator_resume")

    def index_strip(self, view: dict | None = None) -> dict:
        """Nifty 50, Bank Nifty and Sensex for the top of the market page: live from the broker (cached a few
        seconds), else Nifty from the view on screen. History shows Nifty's day on screen instead."""
        view = view or {}
        if view.get("mode") == "stored" and view.get("ts"):
            return self._history_index_strip(view)
        with self.lock:
            feed = self.live_feed
            cached = self._index_cache
        if feed is not None and hasattr(feed, "fetch_indices"):
            strip = None
            if cached is not None and _wallclock.monotonic() - cached[0] < INDEX_TTL_SECONDS:
                strip = cached[1]
            else:
                try:
                    strip = {"live": True, "items": feed.fetch_indices()}
                    with self.lock:
                        self._index_cache = (_wallclock.monotonic(), strip)
                except Exception as err:
                    log.debug("index quotes failed: %s", err)
            if strip is not None:
                note = {"live": "", "simlab": "Live index prices; the positions below are the simulation's.",
                        "stored": "Live index prices; the market below is stored history."}.get(
                    view.get("mode") or "synthetic", "Live index prices; the market below is the practice market.")
                return {**self._live_session(strip), "note": note}
        items = [{"key": key, "name": name, "ltp": None, "prev_close": None, "change": None, "change_pct": None}
                 for key, name in (("NIFTY", "Nifty 50"), ("BANKNIFTY", "Bank Nifty"), ("SENSEX", "Sensex"))]
        spot, prev = view.get("spot"), view.get("prev_spot")
        if isinstance(spot, (int, float)) and math.isfinite(spot):
            items[0]["ltp"] = spot
            if isinstance(prev, (int, float)) and math.isfinite(prev) and prev > 0:
                items[0].update(prev_close=prev, change=spot - prev, change_pct=(spot - prev) / prev * 100.0)
        mode = view.get("mode") or "synthetic"
        note = "Connect a broker in Settings for live index prices." + (
            " Nifty here is the practice market's." if mode == "synthetic"
            else " Nifty here is the simulation's." if mode == "simlab" and items[0]["ltp"] is not None else "")
        return {"live": False, "items": items, "note": note}

    def simlab_index_strip(self) -> dict:
        """The Simulation tab's index box: the same Nifty 50, Bank Nifty and Sensex as the live market page; without
        a broker, Nifty is the simulation's price."""
        with self.lock:
            spot = getattr(self.simlab, "sim_spot", None)
        return self.index_strip({"mode": "simlab", "spot": spot})

    def _live_session(self, strip: dict, now: datetime | None = None) -> dict:
        """The live strip's day: no open, high or low before 09:15, and no close until the 15:30 close (the price
        then is the close). On a weekend or holiday the last price is that session's close."""
        now = localize(now or now_local(self.cfg), self.cfg)
        open_dt, close_dt = session_bounds(now.date(), self.cfg)
        trading = is_operating_day(now.date(), self._holidays())
        session = "closed" if not trading or now >= close_dt else "open" if now >= open_dt else "pre"
        items = []
        for it in strip.get("items") or []:
            it = dict(it)
            if session == "pre":
                it.update(open=None, high=None, low=None, close=None)
            elif session == "open":
                it["close"] = None
                ltp = it.get("ltp")
                if isinstance(ltp, (int, float)):   # the day's range includes the price right now
                    if isinstance(it.get("high"), (int, float)):
                        it["high"] = max(it["high"], ltp)
                    if isinstance(it.get("low"), (int, float)):
                        it["low"] = min(it["low"], ltp)
            else:
                it["close"] = it.get("ltp")
            items.append(it)
        return {**strip, "items": items, "session": session}

    def _holidays(self):
        if str(self.db_path) == ":memory:":
            return frozenset()
        store = self._store()
        try:
            return store.holidays()
        finally:
            store.close()

    def _history_index_strip(self, view: dict) -> dict:
        """History: Nifty 50 on the day on screen. Previous close, open, high, low and close from the stored daily
        bars (NSE's figures; a day the desk recorded itself has its own bar after the close), else from the day's
        stored snapshots; the price is the snapshot's."""
        ts = localize(datetime.fromisoformat(str(view["ts"])), self.cfg)
        day = ts.date()
        item = {"key": "NIFTY", "name": "Nifty 50", "ltp": None, "prev_close": None, "change": None,
                "change_pct": None, "open": None, "high": None, "low": None, "close": None}
        spot = view.get("spot")
        if isinstance(spot, (int, float)) and math.isfinite(spot):
            item["ltp"] = spot
        source = ""
        store = self._store()
        try:
            bars = store.daily_bars(day - timedelta(days=15), day)
            bar = next((b for b in bars if b["day"] == day.isoformat()), None)
            prev = next((b for b in reversed(bars) if b["day"] < day.isoformat()), None)
            if bar:
                item.update({k: bar.get(k) for k in ("open", "high", "low", "close")})
                source = {"own": "the desk's own recording", "indstocks": "INDstocks candles"}.get(
                    bar.get("source"), "NSE")
            else:
                open_dt, close_dt = session_bounds(day, self.cfg)
                rows = store.conn.execute(
                    "SELECT ts, spot FROM market_ticks WHERE ts >= ? AND ts <= ? AND spot IS NOT NULL ORDER BY ts",
                    (int(open_dt.timestamp()), int(close_dt.timestamp()) + 3600)).fetchall()
                spots = [r["spot"] for r in rows]
                if len(spots) >= 2:                       # one closing snapshot alone says nothing about the day
                    item.update(open=spots[0], high=max(spots), low=min(spots),
                                close=spots[-1] if ts >= close_dt else None)
                    source = "the stored snapshots"
            if prev and isinstance(prev.get("close"), (int, float)):
                item["prev_close"] = prev["close"]
        finally:
            store.close()
        for k in ("open", "high", "low", "close", "prev_close"):
            v = item.get(k)
            item[k] = v if isinstance(v, (int, float)) and math.isfinite(v) else None
        if item["ltp"] is not None and item["prev_close"]:
            item["change"] = item["ltp"] - item["prev_close"]
            item["change_pct"] = item["change"] / item["prev_close"] * 100.0
        name = f"{day:%a} {day.day} {day:%b %Y}"
        note = (f"Nifty 50 on {name}: the price is this snapshot's; open, high, low and close are the day's, from "
                f"{source}." if source else f"Nifty 50 on {name}: no open, high, low or close stored for this day.")
        return {"live": False, "history": True, "day": day.isoformat(), "items": [item], "note": note}

    def view(self, body: dict) -> dict:
        """POST /data/view: apply the page's inputs to synthetic, live, or stored history."""
        if not isinstance(body, dict):
            raise ValueError("request body must be a JSON object")
        cfg = settings_with(self.cfg, body.get("settings"))
        if body.get("risk_limits") and self.sim is not None and self.sim.risk is not None:
            self.sim.risk.limits = risk_limits_with(self.sim.risk.limits, body["risk_limits"])
        templates = parse_template_overrides(body.get("templates"))
        custom = body.get("custom") or None
        if custom is not None and not isinstance(custom, dict):
            raise ValueError("custom must be an object")
        after_days = body.get("after_days", 1.0)
        edge_window = body.get("edge_window_days", 1.0)
        carry_sessions = body.get("carry_sessions", 1)
        evaluate = body.get("evaluate")
        if evaluate is not None and not isinstance(evaluate, dict):
            raise ValueError("evaluate must be an object")
        picker = body.get("picker")
        if picker is not None and not isinstance(picker, dict):
            raise ValueError("picker must be an object")
        if body.get("exit_manager") is not None:
            self.set_exit_manager(body["exit_manager"], cfg)
        generator = body.get("generator")
        if generator is not None:
            self.set_generator(generator, cfg)
        if body.get("news") is not None:
            if (body.get("source") or {}).get("mode", "synthetic") != "synthetic":
                raise ValueError("headlines are added on the synthetic market (use add-news for stored history)")
            self.add_headline(body["news"])
        chain_expiry = date.fromisoformat(body["chain_expiry"]) if body.get("chain_expiry") else None
        source = body.get("source") or {"mode": "synthetic"}
        mode = source.get("mode", "synthetic")
        view = self._view_for(mode, source, body, cfg, templates, custom, after_days, edge_window, carry_sessions,
                              evaluate, picker, generator, chain_expiry)
        if isinstance(view, dict):
            view.setdefault("chain_expiries", view.get("expiries") or [])
            view["indices"] = self.index_strip(view)
        return view

    def _view_for(self, mode, source, body, cfg, templates, custom, after_days, edge_window, carry_sessions,
                  evaluate, picker, generator, chain_expiry) -> dict:
        if mode == "synthetic":
            action = source.get("action", "none")
            if action == "reset":
                self.reset(source.get("seed", self.seed), market=source.get("market") or {})
            elif action == "adjust":
                self.adjust(source.get("market") or {})
            elif action == "step":
                self.advance()
            elif action != "none":
                raise ValueError("action must be none, step, adjust or reset")
            if body.get("simulator"):
                try:
                    self.sim_action(body["simulator"], cfg, templates, custom)
                except (KeyError, GuardrailError) as err:
                    self.sim_message = f"Not done: {err}"
            view = self.synthetic_view(cfg, templates, custom, after_days, edge_window, carry_sessions, evaluate, picker,
                                       chain_expiry=chain_expiry)
            view["generator"] = self.generator_view(cfg, bool((generator or {}).get("show")))
            return view
        if mode == "live":
            action = source.get("action", "none")
            if action not in ("none", "refresh"):
                raise ValueError("action must be none or refresh")
            return self.live_view(
                cfg,
                templates,
                custom,
                after_days,
                edge_window,
                picker,
                evaluate=evaluate,
                force_refresh=(action == "refresh"),
                chain_expiry=chain_expiry,
            )
        if mode == "stored":
            at = source.get("at")
            when = localize(datetime.fromisoformat(at), self.cfg) if at else None
            view = self.stored_view(when, cfg, templates, custom, after_days, edge_window, picker,
                                    chain_expiry=chain_expiry)
            view["simulator"] = {"available": False}
            return view
        raise ValueError("source mode must be synthetic, live or stored")

    # ---- stored history -----------------------------------------------------------------

    def _store(self) -> TelemetryStore:
        return TelemetryStore(self.db_path, self.cfg)

    def stored_view(self, at: datetime | None = None, cfg: Settings | None = None, templates: dict | None = None,
                    custom: dict | None = None, after_days: float = 1.0, edge_window_days: float = 1.0,
                    picker: dict | None = None, chain_expiry: date | None = None) -> dict:
        store = self._store()
        try:
            at = at or store.latest_capture_time()
            if at is None:
                return {"mode": "stored", "empty": True}
            hit = store.replay_chain(at)
            if hit is None:
                return {"mode": "stored", "empty": True, "at": jsonable(localize(at, self.cfg))}
            before = store.replay_chain(hit.frame.ts - timedelta(seconds=1), kinds=("intraday",))
            prev = before.frame if before and before.frame.ts.date() == hit.frame.ts.date() else None
            bars = self.stored_bars_before(store, hit.frame.ts.date())
            events = store.events_between(hit.frame.ts.date(), hit.frame.ts.date() + timedelta(days=10))
            news_items = news_between(store, hit.frame.ts - timedelta(days=1), hit.frame.ts)
        finally:
            store.close()
        view = desk_view(hit.frame, cfg or self.cfg, prev=prev, now=hit.frame.ts, templates=templates, custom=custom,
                         after_days=after_days, volatility_bars=bars if len(bars) >= 60 else None,
                         edge_window_days=edge_window_days, events=events,
                         pick_context={"bars": bars, "rank": bool((picker or {}).get("rank")), "suggest": bool((picker or {}).get("suggest")), "news": news_items}
                         if len(bars) >= 60 else None, chain_expiry=chain_expiry)
        view["news"] = news_view(news_items, events, hit.frame.ts, cfg or self.cfg)
        view.update({
            "mode": "stored",
            "capture_id": hit.capture_id,
            "capture_kind": hit.kind,
            "staleness_minutes": round(hit.staleness_seconds / 60.0, 2),
            "flags": hit.flags,
        })
        return view

    def captures(self, day: date | None = None) -> dict:
        store = self._store()
        try:
            day_info = hist.day_list(store, now_local(self.cfg), self.cfg)
            days = store.capture_days()
            day = day or (days[-1] if days else None)
            rows = []
            if day is not None:
                rows = store.captures_between(*day_bounds(day, self.cfg))
        finally:
            store.close()
        return jsonable({
            "days": days,
            "day_info": day_info,
            "recent_days": self.cfg.history_recent_days,
            "can_fetch": True,
            "fetching": self._history_fetching,
            "day": day,
            "captures": [{"capture_id": r["capture_id"], "ts": r["ts_local"], "kind": r["kind"],
                          "flags": r["flags"]} for r in rows],
        })

    def coverage(self, start: date | None = None, end: date | None = None) -> dict:
        store = self._store()
        try:
            days = store.capture_days()
            if not days and (start is None or end is None):
                return {"reports": []}
            start = start or days[0]
            end = end or days[-1]
            reports = store.coverage(start, end)
        finally:
            store.close()
        return jsonable({
            "reports": [
                {"day": r.day, "ok": r.ok, "expected": r.expected, "captured": r.captured,
                 "eod_present": r.eod_present, "flagged": r.flagged,
                 "gaps": [{"from": a, "to": b} for a, b in r.gaps]}
                for r in reports
            ],
        })

    def fill_demo(self, days: int = 3, seed: int | None = None) -> dict:
        """Write full synthetic sessions (intraday grid plus end-of-day) for recent trading days."""
        store = self._store()
        written = []
        try:
            today = now_local(self.cfg).date()
            feed = SyntheticFeed(seed=self.seed if seed is None else seed, move_spot=True, cfg=self.cfg)
            for day in previous_trading_days(today - timedelta(days=1), days, store.holidays()):
                if store.captures_between(*day_bounds(day, self.cfg)):
                    continue
                # Start each practice day where the real Nifty opened that day (and at its VIX), when the stored
                # daily history has the day, so a demo day is not thousands of points away from the real market.
                bars = store.daily_bars(day - timedelta(days=10), day)
                bar = next((b for b in reversed(bars) if b["day"] == day.isoformat()), None)
                if bar and bar.get("open"):
                    vix = bar.get("vix_close") or next((b["vix_close"] for b in reversed(bars) if b.get("vix_close")),
                                                       None) or feed.vix
                    feed = SyntheticFeed(spot=float(bar["open"]), vix=float(vix), move_spot=True, cfg=self.cfg,
                                         seed=(self.seed if seed is None else seed) + day.toordinal())
                for slot in capture_grid(day, self.cfg):
                    store.save_frame(feed.fetch_frame(slot))
                close_dt = session_bounds(day, self.cfg)[1]
                store.save_frame(
                    feed.fetch_frame(close_dt + timedelta(minutes=self.cfg.eod_capture_delay_minutes)), kind="eod"
                )
                hist.register_day(store, day, "demo", now_local(self.cfg), replace=True)
                written.append(day)
        finally:
            store.close()
        return jsonable({"written_days": written})

    # ---- Algo page (paper trader) -----------------------------------------------------------

    def algo_view(self) -> dict:
        """GET /data/algo: the paper loop's status, book, trades, today's decisions and the scoreboard."""
        if self.sim is None:
            raise ValueError("the desk is still starting")
        view = self.algo_auto.view(self)
        try:
            view["credit"] = self.credit_shadow.view(self.sim.store, self.lock)
        except Exception as err:                   # the page still shows the rest
            view["credit"] = {"error": str(err)[:200]}
        try:
            view["live"] = self.algo_auto.live_view(self)
        except Exception as err:
            view["live"] = {"error": str(err)[:200]}
        return jsonable(view)

    def algo_report(self, sim_id: str) -> dict:
        """GET /data/algo/report?sim=p5m: one profile book's full report (calendar, every trade, decisions)."""
        if self.sim is None:
            raise ValueError("the desk is still starting")
        events: dict[str, list[str]] = {}
        try:
            with self.lock:
                for e in self.sim.store.events_between(date(2026, 12, 1), date.today() + timedelta(days=7)):
                    if int(e.importance) >= 3:
                        events.setdefault(str(e.day)[:10], []).append(e.title)
        except Exception:
            log.exception("algo report: events not read")
        return jsonable(self.algo_auto._live(self).report(sim_id[:16], events))

    def algo_action(self, body: dict) -> dict:
        """POST /data/algo: switch the loop on or off, change the risk limits, or approve them."""
        if self.sim is None:
            raise ValueError("the desk is still starting")
        action = str(body.get("action") or "")
        conn = self.sim.store.conn
        if action == "enable":
            self.algo_auto.save_settings(conn, self.lock, enabled=bool(body.get("on", True)))
        elif action == "limits":
            self.algo_auto.save_settings(conn, self.lock, limits=dict(body.get("limits") or {}))
        elif action == "approve":
            self.algo_auto.save_settings(conn, self.lock, approve=bool(body.get("on", True)))
        else:
            raise ValueError(f"unknown action {action!r}")
        return self.algo_view()

    # ---- Charts page ------------------------------------------------------------------------

    def chart_data(self, days: int = 5, rule: str | None = None) -> dict:
        """Nifty 1-minute bars of the last `days` sessions for the Charts page (see chart_data.py), with `rule`'s
        backtest trades when one is asked for."""
        if getattr(self, "_chart_bars", None) is None:
            from .chart_data import ChartBars
            self._chart_bars = ChartBars(self.sim.store.conn, self._history_feed, self.cfg, lock=self.lock)
        return self._chart_bars.bars(days, rule=rule)

    # ---- History: real past days ------------------------------------------------------------

    def _history_feed(self):
        """The logged-in INDstocks feed for 5-minute candles, or None (then NSE's closing data only)."""
        feed = self.live_feed
        if feed is None or getattr(feed, "name", "") != "indstocks" or not hasattr(feed, "_get"):
            return None
        try:
            return None if feed.is_token_expired() else feed
        except Exception:
            return None

    def history_fetch(self, day: date, http_get=None) -> dict:
        """Fetch a real day (whatever exists for it) into History, replacing what was stored for it."""
        if self._history_fetching:
            raise ValueError("a fetch is already running; wait for it to finish")
        self._history_fetching = True
        try:
            kwargs = {"http_get": http_get} if http_get is not None else {}
            fetched = hist.fetch_day(day, feed=self._history_feed(), cfg=self.cfg, **kwargs)
            store = self._store()
            try:
                saved = hist.save_fetched(store, fetched, now_local(self.cfg))
            finally:
                store.close()
        finally:
            self._history_fetching = False
        summary = fetched.summary()
        summary.update(saved=saved, describe=hist.describe(fetched.available))
        if saved:
            with self.lock:
                self._note("info", f"History: fetched {day.isoformat()} ({saved} snapshots). {summary['describe']}")
        return jsonable(summary)

    def history_action(self, req: dict, offline: bool = False) -> dict:
        action = str(req.get("action") or "")
        day = date.fromisoformat(str(req.get("day") or "")[:10]) if req.get("day") else None
        if day is None:
            raise ValueError("day is required (YYYY-MM-DD)")
        if action == "fetch":
            if offline:
                raise ValueError("Fetching a real day needs the desk server (the phone-only version has no "
                                 "internet access to NSE or INDstocks). Fetch it on the desk; the phone shows it.")
            return self.history_fetch(day)
        store = self._store()
        try:
            if action in ("keep", "unkeep"):
                hist.set_keep(store, day, action == "keep")
            elif action == "delete":
                hist.delete_day(store, day)
            else:
                raise ValueError("action must be fetch, keep, unkeep or delete")
        finally:
            store.close()
        return self.captures()

    def history_housekeeping(self, now: datetime | None = None, http_get=None) -> dict:
        """Once a day: remove the days that should go (hist.rotate); after the evening time on a trading day,
        fetch the day just ended if nothing was stored for it (or add NSE's closing chain when only
        a live recording exists). Called by the server's background beat."""
        now = localize(now or now_local(self.cfg), self.cfg)
        done: dict = {}
        if self._history_rotated_on != now.date():
            self._history_rotated_on = now.date()
            store = self._store()
            try:
                removed = hist.rotate(store, now, self.cfg)
            finally:
                store.close()
            if removed:
                with self.lock:
                    self._note("info", f"History: removed {len(removed)} day(s): {', '.join(removed)}")
            done["removed"] = removed
        if (self._history_autofetch_on != now.date() and now.time() >= self.cfg.history_autofetch_at
                and is_operating_day(now.date())):
            self._history_autofetch_on = now.date()
            store = self._store()
            try:
                stored = store.captures_between(*day_bounds(now.date(), self.cfg))
            finally:
                store.close()
            try:
                if not stored or self._history_source(now.date()) == "demo":
                    done["fetched"] = self.history_fetch(now.date(), http_get=http_get)
                elif not any(c["kind"] == "eod" for c in stored):
                    done["eod"] = self._history_add_close(now.date(), http_get=http_get)
            except Exception as err:
                with self.lock:
                    self._note("error", f"History: evening fetch failed: {type(err).__name__}: {err}")
        else:
            backfill = self._history_backfill(now, http_get=http_get)
            if backfill:
                done["backfill"] = backfill
        return done

    def _history_source(self, day: date) -> str | None:
        store = self._store()
        try:
            hist.day_list(store, now_local(self.cfg), self.cfg)        # labels days stored before the list existed
            row = store.conn.execute("SELECT source FROM history_days WHERE day = ?", (day.isoformat(),)).fetchone()
        finally:
            store.close()
        return row["source"] if row else None

    def _history_backfill(self, now: datetime, http_get=None) -> dict | None:
        """Fill the past week with real days, one day per call (the background beat calls it again and again).

        One of the last `history_recent_days` trading days before today (today itself is the evening fetch's) is
        fetched when it has nothing stored, only
        demo data, or was fetched without 5-minute prices and INDstocks is connected now. A recorded day with no
        closing snapshot gets NSE's closing chain. Each day is tried once a day (once more after INDstocks
        connects), so a holiday or a file NSE has not published yet is not asked for over and over."""
        today = now.date()
        if self._history_backfill_on != today:
            self._history_backfill_on = today
            self._history_backfill_tried = set()
        if self._history_fetching:
            return None
        with_feed = self._history_feed() is not None
        store = self._store()
        try:
            recent = hist.recent_days(today, self.cfg, store.holidays())
            days = [d for d in reversed(recent) if d < today and (d, with_feed) not in self._history_backfill_tried]
            if not days:
                return None
            info = {d["day"]: d for d in hist.day_list(store, now, self.cfg)}
            stored_eod = {d: any(c["kind"] == "eod" for c in store.captures_between(*day_bounds(d, self.cfg)))
                          for d in days}
        finally:
            store.close()
        for day in days:                                   # newest first: yesterday comes before last week
            entry = info.get(day.isoformat())
            source = entry["source"] if entry else None
            intraday = (entry or {}).get("available", {}).get("options_intraday", 0)
            if entry is None or source == "demo":
                action = "fetch"
            elif source == "fetched" and not intraday and with_feed:
                action = "fetch"                           # INDstocks is connected now: get the 5-minute prices
            elif source == "recorded" and not stored_eod[day]:
                action = "close"
            else:
                continue
            self._history_backfill_tried.add((day, with_feed))
            try:
                if action == "fetch":
                    out = self.history_fetch(day, http_get=http_get)
                    return {"day": day.isoformat(), "action": action, "saved": out.get("saved", 0)}
                return {"day": day.isoformat(), "action": action,
                        "saved": self._history_add_close(day, http_get=http_get)}
            except Exception as err:
                with self.lock:
                    self._note("error", f"History: could not fetch {day.isoformat()}: {type(err).__name__}: {err}")
                return {"day": day.isoformat(), "action": action, "error": str(err)}
        return None

    def _history_add_close(self, day: date, http_get=None) -> int:
        """Add NSE's closing chain to a recorded day (keeps the recording)."""
        kwargs = {"http_get": http_get} if http_get is not None else {}
        fetched = hist.fetch_day(day, feed=None, cfg=self.cfg, **kwargs)
        eods = [(f, k) for f, k in fetched.frames if k == "eod"]
        if not eods:
            return 0
        store = self._store()
        try:
            for frame, kind in eods:
                store.save_frame(frame, kind=kind)
        finally:
            store.close()
        return len(eods)


_ACTION_WORDS = {"place": "placed", "exit": "closed", "book": "booked part", "book_skipped": "skipped booking",
                 "sl": "stop loss moved", "target": "target moved", "underlying_sl": "index stop moved",
                 "milestone": "milestone", "alert": "alert", "safe_exit_armed": "safe exit armed",
                 "abandon": "dropped", "refused": "refused", "hedge": "hedged", "news_alert": "news alert",
                 "generator": "trade generator"}
# Trade generator decisions made at every step that are not worth a line in the away card.
_QUIET_GENERATOR = ("skip", "no_trade")


def _describe_sim_action(record: dict) -> str:
    """One line for a paper-trade journal entry, e.g. "T3 closed: stop_loss, P&L -1,240"."""
    action = record.get("action", "")
    detail = record.get("detail") or {}
    who = record.get("trade_id") or detail.get("strategy") or "Paper trade"
    text = f"{who} {_ACTION_WORDS.get(action, action)}"
    if action == "generator":
        prop = detail.get("proposal") or {}
        text = f"Trade generator {str(detail.get('payoff', '')).replace('_', ' ')}"
        if record.get("trade_id"):
            text += f" {record['trade_id']}"
        if prop.get("label"):
            text += f": {prop['label']}"
        if detail.get("reasons"):
            text += " (" + "; ".join(str(r) for r in detail["reasons"][:2]) + ")"
        return text
    if action == "news_alert":
        return f"News alert: {detail.get('headline', '')} (new trades paused)"
    if action == "place":
        text += f": {detail.get('strategy', '')} ({detail.get('family', '')}, {detail.get('holding', '')})"
    elif action in ("sl", "target", "underlying_sl"):
        old, new = detail.get("old"), detail.get("new")
        if isinstance(old, (int, float)) and isinstance(new, (int, float)):
            text += f" {old:,.0f} → {new:,.0f}"
        if detail.get("reason"):
            text += f" ({detail['reason']})"
    elif action == "refused":
        text += ": " + "; ".join(str(r) for r in detail.get("reasons") or [])
    else:
        reason = detail.get("reason") or detail.get("milestone")
        if reason:
            text += f": {reason}"
    gd = detail.get("gd")
    if action == "exit" and isinstance(gd, (int, float)):
        text += f", P&L {gd:+,.0f}"
    return text


def _first(query: dict, name: str, default=None):
    values = query.get(name)
    return values[0] if values else default


# Endpoints that talk to a live broker. The offline phone build (web/) answers these with an
# explanation instead of trying to reach one.
BROKER_PATHS = ("/data/broker", "/data/groww", "/data/search", "/data/quote", "/data/watch", "/data/stream")


def handle_request(state: "DeskState", method: str, raw_path: str, body: bytes = b"",
                   *, offline: bool = False) -> tuple[int, dict]:
    """Route one request to the desk and return (status, JSON payload).

    Used by the HTTP handler below and, unchanged, by the in-browser build (web/), where there is
    no server: the page calls this function directly inside Pyodide, with offline=True."""
    url = urlparse(raw_path)
    query = parse_qs(url.query)
    path = url.path

    def read_json() -> dict:
        if len(body) > (MAX_IMPORT_BYTES if path == "/data/import" else MAX_BODY_BYTES):
            raise ValueError("request too large")
        return json.loads(body or b"{}")

    try:
        if offline and path in BROKER_PATHS:
            return HTTPStatus.NOT_IMPLEMENTED, {
                "error": "Live broker features are not available in the offline phone version "
                         "(it has no server to hold broker access). Use the server version for live data."}
        if method == "GET":
            if path == "/data/broker":
                return HTTPStatus.OK, state.broker_status()
            if path == "/data/groww":
                if _first(query, "sync") == "1":
                    seg = _first(query, "segment", "FNO")
                    return HTTPStatus.OK, state.groww_action({"action": "sync", "segment": seg})
                return HTTPStatus.OK, state.groww_status()
            if path == "/data/simlab":
                return HTTPStatus.OK, state.simlab_state(_first(query, "source_mode"))
            if path == "/data/autorun":
                since = _first(query, "since")
                return HTTPStatus.OK, state.autorun_status(int(since) if since not in (None, "") else None)
            if path == "/data/search":
                q = _first(query, "q", "")
                limit = max(1, min(int(_first(query, "limit", 25)), 60))
                return HTTPStatus.OK, state.search(q, limit=limit)
            if path == "/data/indices":
                if _first(query, "for", "simlab") != "simlab":
                    raise ValueError("indices: for must be simlab (the market pages get them with /data/view)")
                return HTTPStatus.OK, state.simlab_index_strip()
            if path == "/data/quote":
                code = _first(query, "code", "")
                if not code:
                    raise ValueError("code query parameter is required")
                return HTTPStatus.OK, state.lookup_quote(code)
            if path == "/data/synthetic":
                if _first(query, "reset") == "1" or _first(query, "seed") not in (None, str(state.seed)):
                    state.reset(int(_first(query, "seed", state.seed)))
                elif _first(query, "advance") == "1":
                    state.advance()
                return HTTPStatus.OK, state.synthetic_view()
            if path == "/data/models":
                return HTTPStatus.OK, state.models_page()
            if path == "/data/track_record":
                return HTTPStatus.OK, state.track_record_page()
            if path == "/data/stored":
                at = _first(query, "at")
                return HTTPStatus.OK, state.stored_view(localize(datetime.fromisoformat(at), state.cfg) if at else None)
            if path == "/data/notify":
                return HTTPStatus.OK, state.notify_status()
            if path == "/data/captures":
                day = _first(query, "day")
                view = state.captures(date.fromisoformat(day) if day else None)
                if offline:
                    view["can_fetch"] = False
                return HTTPStatus.OK, view
            if path == "/data/opening":
                return HTTPStatus.OK, state.opening_runs()
            if path == "/data/chart":
                return HTTPStatus.OK, state.chart_data(int(_first(query, "days", "5") or 5),
                                                       (_first(query, "rule", "") or "")[:64] or None)
            if path == "/data/algo":
                return HTTPStatus.OK, state.algo_view()
            if path == "/data/algo/report":
                return HTTPStatus.OK, state.algo_report(_first(query, "sim", "") or "")
            if path == "/data/footprint":
                return HTTPStatus.OK, state.footprint_view(query)
            if path == "/data/health":
                return HTTPStatus.OK, state.health()
            if path == "/data/export":
                return HTTPStatus.OK, export_bundle(state, _first(query, "source", "desk"))
            if path == "/data/trades":
                return HTTPStatus.OK, state.trade_history(int(_first(query, "limit", 200)))
            if path == "/data/coverage":
                start, end = _first(query, "start"), _first(query, "end")
                return HTTPStatus.OK, state.coverage(date.fromisoformat(start) if start else None,
                                                     date.fromisoformat(end) if end else None)
        elif method == "POST":
            if path == "/data/view":
                return HTTPStatus.OK, state.view(read_json())
            if path == "/data/broker":
                return HTTPStatus.OK, state.configure_broker(read_json())
            if path == "/data/groww":
                return HTTPStatus.OK, state.groww_action(read_json())
            if path == "/data/simlab":
                return HTTPStatus.OK, state.simlab_action(read_json())
            if path == "/data/autorun":
                return HTTPStatus.OK, state.autorun_action(read_json())
            if path == "/data/watch":
                return HTTPStatus.OK, state.watch_action(read_json())
            if path == "/data/notify":
                return HTTPStatus.OK, state.notify_action(read_json())
            if path == "/data/opening":
                return HTTPStatus.OK, state.opening_action(read_json())
            if path == "/data/algo":
                return HTTPStatus.OK, state.algo_action(read_json())
            if path == "/data/import":
                req = read_json()
                return HTTPStatus.OK, import_bundle(state, req.get("bundle") or req, req.get("prefix") or "P-")
            if path == "/data/history":
                return HTTPStatus.OK, state.history_action(read_json(), offline=offline)
            if path == "/data/fill-demo":
                days = max(1, min(int(_first(query, "days", 3)), 20))
                return HTTPStatus.OK, state.fill_demo(days)
        return HTTPStatus.NOT_FOUND, {"error": "not found"}
    except TokenExpiredError as err:
        return HTTPStatus.UNAUTHORIZED, {"error": str(err), "needs_token": True}
    except (ValueError, BrokerConfigError) as err:
        return HTTPStatus.BAD_REQUEST, {"error": str(err)}
    except Exception as err:  # surface the problem to the page instead of dropping the socket
        log.exception("desk request failed")
        return HTTPStatus.INTERNAL_SERVER_ERROR, {"error": f"{type(err).__name__}: {err}"}


def make_handler(state: DeskState, sl: LoginSL | None = None):
    class Handler(BaseHTTPRequestHandler):
        server_version = "OptionSellingDesk/0.2"

        def log_message(self, fmt, *args):  # keep the console quiet
            log.debug("desk: " + fmt, *args)

        def _send(self, status: int, body: bytes, content_type: str, headers: dict | None = None) -> None:
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            for name, value in (headers or {}).items():
                self.send_header(name, value)
            self.end_headers()
            self.wfile.write(body)

        def _json(self, payload, status: int = HTTPStatus.OK, headers: dict | None = None) -> None:
            body = json.dumps(payload, allow_nan=False).encode("utf-8")
            # The market view is a few hundred KB of numbers every few seconds: gzip it to about a quarter for
            # browsers that take it (all do), which matters on a phone and on the small cloud server.
            if len(body) > GZIP_MIN_BYTES and "gzip" in (self.headers.get("Accept-Encoding") or "").lower():
                body = gzip.compress(body, compresslevel=5)
                headers = {**(headers or {}), "Content-Encoding": "gzip", "Vary": "Accept-Encoding"}
            self._send(status, body, "application/json; charset=utf-8", headers)

        # -- login ---------------------------------------------------------------------------
        def _token(self) -> str | None:
            return cookie_token(self.headers.get("Cookie"))

        def _logged_in(self) -> bool:
            return sl is None or sl.valid(self._token())

        def _redirect(self, location: str) -> None:
            self.send_response(HTTPStatus.SEE_OTHER)
            self.send_header("Location", location)
            self.send_header("Content-Length", "0")
            self.send_header("Cache-Control", "no-store")
            self.end_headers()

        def _gate(self, path: str) -> bool:
            """True when the request may go on; otherwise the answer (login page or 401) is sent."""
            if path in ("/login", "/login.html"):
                if self._logged_in():
                    self._redirect("/")
                    return False
                return True
            if path in OPEN_PATHS or self._logged_in():
                return True
            if path in ("/", "/index.html"):
                self._redirect("/login")
            else:
                self._json({"error": "login needed", "login": True}, HTTPStatus.UNAUTHORIZED)
            return False

        def _auth_status(self) -> None:
            if sl is None:
                return self._json({"login_required": False, "logged_in": True, "locked": False, "retry_after": 0})
            return self._json({"login_required": True, **sl.status(self._token())})

        def _auth_login(self) -> None:
            if sl is None:
                return self._json({"ok": True, "login_required": False})
            body = self._read_json_body()
            result = sl.attempt(str(body.get("username", "")), str(body.get("password", "")),
                                   client=self.client_address[0] if self.client_address else None)
            if result.ok:
                return self._json({"ok": True}, HTTPStatus.OK,
                                  {"Set-Cookie": session_cookie(result.token, sl.session_seconds())})
            if result.retry_after > 0:
                wait = round(result.retry_after, 1)
                return self._json({"error": result.message, "locked": True, "retry_after": wait},
                                  HTTPStatus.TOO_MANY_REQUESTS, {"Retry-After": str(int(result.retry_after + 0.999))})
            return self._json({"error": result.message, "locked": False, "attempts_left": result.attempts_left},
                              HTTPStatus.UNAUTHORIZED)

        def _auth_logout(self) -> None:
            self._read_json_body()   # read what was sent: closing with unread bytes resets the connection (Windows)
            if sl is not None:
                sl.logout(self._token())
            self._json({"ok": True}, HTTPStatus.OK, {"Set-Cookie": cleared_cookie()})

        def _error(self, status: int, message: str) -> None:
            self._json({"error": message}, status)

        def _read_json_body(self) -> dict:
            length = int(self.headers.get("Content-Length") or 0)
            if length > MAX_BODY_BYTES:
                raise ValueError("request too large")
            return json.loads(self.rfile.read(length) or b"{}")

        def _static(self, path: str) -> bool:
            name = STATIC_FILES.get(path)
            if name is None:
                return False
            file = STATIC_DIR / name
            ctype = mimetypes.guess_type(file.name)[0] or "application/octet-stream"
            if ctype.startswith("text/") or ctype.endswith("javascript"):
                ctype += "; charset=utf-8"
            self._send(HTTPStatus.OK, file.read_bytes(), ctype)
            return True

        def _handle_sse(self) -> None:
            self.send_response(HTTPStatus.OK)
            self.send_header("Content-Type", "text/event-stream; charset=utf-8")
            self.send_header("Cache-Control", "no-cache")
            self.send_header("Connection", "keep-alive")
            self.end_headers()
            last_seq = -1
            last_heartbeat = _wallclock.monotonic()
            stop_event = getattr(self.server, "_stop_event", None)
            try:
                while not state._closed and not (stop_event and stop_event.is_set()):
                    snap = state.stream_snapshot()
                    now_wall = _wallclock.monotonic()
                    if snap["seq"] != last_seq:
                        last_seq = snap["seq"]
                        msg = f"event: ticks\ndata: {json.dumps(snap, allow_nan=False)}\n\n".encode("utf-8")
                        self.wfile.write(msg)
                        self.wfile.flush()
                        last_heartbeat = now_wall
                    elif now_wall - last_heartbeat >= 5.0:
                        msg = f"event: ticks\ndata: {json.dumps(snap, allow_nan=False)}\n\n".encode("utf-8")
                        self.wfile.write(msg)
                        self.wfile.flush()
                        last_heartbeat = now_wall
                    with state._tick_cond:
                        state._tick_cond.wait(timeout=0.75)
            except (BrokenPipeError, ConnectionResetError, OSError):
                return

        def _respond(self, result) -> None:
            status, payload = result
            self._json(payload, status)

        def do_GET(self):  # noqa: N802
            url = urlparse(self.path)
            try:
                if not self._gate(url.path):
                    return
                if url.path == "/auth/status":
                    return self._auth_status()
                if self._static(url.path):
                    return
                if url.path == "/data/stream":
                    return self._handle_sse()
                result = handle_request(state, "GET", self.path)
                if url.path.startswith(("/data/synthetic", "/data/simlab")):
                    state.dirty = True  # these can move the market or trigger levels
                self._respond(result)
            except (BrokenPipeError, ConnectionResetError):
                log.debug("desk: the page closed the connection before the answer (GET %s)", url.path)
            except Exception as err:  # handle_request answers its own errors; this is the page/static side
                log.exception("desk request failed")
                self._error(HTTPStatus.INTERNAL_SERVER_ERROR, f"{type(err).__name__}: {err}")

        def do_POST(self):  # noqa: N802
            url = urlparse(self.path)
            try:
                if not self._gate(url.path):
                    return
                if url.path == "/auth/login":
                    return self._auth_login()
                if url.path == "/auth/logout":
                    return self._auth_logout()
                length = int(self.headers.get("Content-Length") or 0)
                if length > (MAX_IMPORT_BYTES if url.path == "/data/import" else MAX_BODY_BYTES):
                    return self._error(HTTPStatus.BAD_REQUEST, "request too large")
                result = handle_request(state, "POST", self.path, self.rfile.read(length))
                state.dirty = True
                self._respond(result)
            except (BrokenPipeError, ConnectionResetError):
                log.debug("desk: the page closed the connection before the answer (POST %s)", url.path)
            except (ValueError, BrokerConfigError) as err:
                self._error(HTTPStatus.BAD_REQUEST, str(err))
            except Exception as err:
                log.exception("desk request failed")
                self._error(HTTPStatus.INTERNAL_SERVER_ERROR, f"{type(err).__name__}: {err}")

    return Handler


# What the server saves across restarts. Watched live quotes are left out: their broker
# subscriptions do not survive a restart, so the page adds them again.
SERVER_SESSION_ATTRS = tuple(a for a in SESSION_ATTRS if a != "watched")


def session_works(state: "DeskState") -> None:
    """Raises when a restored session cannot drive the desk (the page's main reads)."""
    state.simlab.state()
    for path in ("/data/trades", "/data/simlab"):
        status, payload = handle_request(state, "GET", path)[:2]
        if int(status) >= 500:
            raise RuntimeError(f"GET {path} failed after restore: {payload}")


class BackgroundRunner:
    """Server only: keeps the desk working while no page is open, and keeps it saved.

    Once a second it gives the desk a beat (DeskState.background_tick: a synthetic step when the
    server's auto step is due, and the SimLab live-paper check), and when something changed it
    saves the session at most every SESSION_SAVE_SECONDS, so a restart carries on where it was.
    Time while the computer sleeps does not count: the runner carries on when it wakes, without
    racing to catch up."""

    def __init__(self, state: DeskState, session_path: Path | None = None, beat: float = 1.0):
        self.state = state
        self.session_path = session_path
        self.beat = beat
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self._last_save = _wallclock.monotonic()

    def start(self) -> None:
        self.state.background = True
        self._thread = threading.Thread(target=self._run, name="desk-background", daemon=True)
        self._thread.start()

    def stop(self) -> None:
        self._stop.set()
        if self._thread is not None:
            self._thread.join(timeout=10)
            self._thread = None
        self.state.background = False
        self.save()

    def save(self) -> bool:
        if self.session_path is None:
            return False
        self.state.dirty = False
        ok = save_session(self.state, self.session_path, SERVER_SESSION_ATTRS)
        if not ok:
            self.state.dirty = True
        self._last_save = _wallclock.monotonic()
        return ok

    def _run(self) -> None:
        while not self._stop.wait(self.beat):
            try:
                self.state.background_tick()
            except Exception:
                log.exception("desk background beat failed")
            if self.state.dirty and _wallclock.monotonic() - self._last_save >= SESSION_SAVE_SECONDS:
                self.save()


class DeskHTTPServer(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, server_address, RequestHandlerClass, desk_state: DeskState, login_sl: LoginSL | None = None):
        self._stop_event = threading.Event()
        self.desk_state = desk_state
        self.login_sl = login_sl
        self.runner: BackgroundRunner | None = None
        super().__init__(server_address, RequestHandlerClass)

    def start_background(self, session_path: Path | None = None, beat: float = 1.0) -> BackgroundRunner:
        """Keep the desk running (and saved to session_path) while no page is open."""
        self.runner = BackgroundRunner(self.desk_state, session_path, beat)
        self.runner.start()
        return self.runner

    def _stop_background(self) -> None:
        runner, self.runner = self.runner, None
        if runner is not None:
            runner.stop()  # saves the session before the store is closed

    def shutdown(self) -> None:
        self._stop_event.set()
        self._stop_background()
        self.desk_state.close()
        super().shutdown()

    def server_close(self) -> None:
        self._stop_event.set()
        self._stop_background()
        self.desk_state.close()
        super().server_close()


def make_server(
    cfg: Settings = DEFAULT,
    host: str = "127.0.0.1",
    port: int = 8765,
    db_path: str | None = None,
    seed: int = 7,
    feed_factory=None,
    groww_factory=None,
    login_sl: LoginSL | None = None,
    notifier: Notifier | None = None,
    notify_settings_file: str | None = None,
    live_orders: bool = False,
) -> DeskHTTPServer:
    """`login_sl=None` serves the desk without a login (tests and `ui --no-login`); `notifier=None`
    sends no Telegram messages."""
    state = DeskState(cfg, db_path, seed, feed_factory=feed_factory, groww_factory=groww_factory,
                      live_orders=live_orders)
    state.set_notifier(notifier, notify_settings_file)
    if login_sl is not None and notifier is not None and login_sl.on_lockout is None:
        login_sl.on_lockout = lambda seconds, client: state._notify(
            "login", f"desk login locked for {int(seconds + 0.999)} s after repeated wrong passwords"
                     + (f" (from {client})" if client else "") + ".", cooldown=0)
    return DeskHTTPServer((host, port), make_handler(state, login_sl), state, login_sl)


def serve(cfg: Settings = DEFAULT, host: str = "127.0.0.1", port: int = 8765, db_path: str | None = None,
          seed: int = 7, fill_days: int = 0, login_sl: LoginSL | None = None,
          notifier: Notifier | None = None, notify_settings_file: str | None = None,
          live_orders: bool = False) -> None:
    if login_sl is None and host not in ("127.0.0.1", "localhost", "::1"):
        raise SystemExit(
            f"Refusing to listen on {host} without a login: this desk can place real broker orders.\n"
            "Set one with: python -m optionselling.cli set-login --username NAME, or use --host 127.0.0.1.")
    server = make_server(cfg, host, port, db_path, seed, login_sl=login_sl, notifier=notifier,
                         notify_settings_file=notify_settings_file, live_orders=live_orders)
    state = server.desk_state
    state.history_auto = str(state.db_path) != ":memory:"
    if str(state.db_path) != ":memory:":
        from .trained import seed_daily_bars, seed_events_and_cues

        store = TelemetryStore(state.db_path, cfg)
        try:
            added = seed_daily_bars(store)
            events, cues = seed_events_and_cues(store)
        finally:
            store.close()
        if added:
            print(f"added {added} days of Nifty and VIX history to the stored daily bars", flush=True)
        if events or cues:
            print(f"added {events} scheduled events (FOMC, RBI, Budget, elections) and the US close for {cues} days",
                  flush=True)
    if fill_days > 0:
        written = state.fill_demo(fill_days)["written_days"]
        if written:
            print(f"filled demo history for {', '.join(written)}")
    state.start_track_replay()
    session_path = None if str(state.db_path) == ":memory:" else Path(state.db_path).with_suffix(".session.pickle")
    state.session_path = session_path
    if session_path is not None and restore_session(state, session_path, SERVER_SESSION_ATTRS,
                                                    check=session_works):
        print(f"carried on from the saved session: market clock {state.clock:%Y-%m-%d %H:%M}, "
              f"server auto step {'on' if state.autorun.get('on') else 'off'}", flush=True)
    server.start_background(session_path)

    def _stop(signum, frame):  # a plain `kill` or a service stop saves the session too
        raise KeyboardInterrupt

    try:
        signal.signal(signal.SIGTERM, _stop)
    except ValueError:  # not the main thread
        pass
    print(f"Option selling desk on http://{host}:{server.server_address[1]}/  (Ctrl-C to stop)", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
