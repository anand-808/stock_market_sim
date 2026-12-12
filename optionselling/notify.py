"""Telegram notifications for the desk and the unattended paper.

Setup (once): make a bot with Telegram's @BotFather, then trade

    python -m optionselling.cli telegram-setup

It asks for the bot token (hidden), checks it, waits for you to send the bot any message to learn
your chat, and keeps both outside the project in ~/.config/optionselling/telegram.json (owner-only), or
the path in OPTIONSELLING_TELEGRAM_FILE. The environment can give them instead:
OPTIONSELLING_TELEGRAM_TOKEN and OPTIONSELLING_TELEGRAM_CHAT_ID. The token is never written to the project,
logged, shown on the desk or included in an error message.

What is sent comes from the simulator journal (trades placed and exited, alerts, news alerts, trade
generator events, refused orders), plus desk login lockouts and broker feed trouble. Each kind is a
category that can be switched on or off; see CATEGORIES.

Messages go out from a background thread, so a slow or unreachable Telegram never holds up the desk.
Repeats of the same message inside a cooldown are dropped, sending stays under a per-minute cap, and
Telegram's own "retry after" answers are honoured.
"""
from __future__ import annotations

import json
import logging
import math
import os
import queue
import threading
import time
import urllib.error
import urllib.request
from collections import deque
from dataclasses import dataclass, field
from datetime import datetime
from pathlib import Path

log = logging.getLogger(__name__)

TELEGRAM_BASE = "https://api.telegram.org"
TOKEN_ENV = "OPTIONSELLING_TELEGRAM_TOKEN"
CHAT_ENV = "OPTIONSELLING_TELEGRAM_CHAT_ID"
FILE_ENV = "OPTIONSELLING_TELEGRAM_FILE"
DEFAULT_FILE = Path("~/.config/optionselling/telegram.json")
MAX_TEXT = 3500                       # Telegram allows 4096 characters per message

CATEGORIES = {
    "trades": "trades placed and exited",
    "alerts": "exit-manager alerts, safe Exit and underlying SL",
    "news": "news alerts and the pause they start",
    "generator": "trade generator: proposals, shutdown, resume, daily loss limit",
    "limits": "orders refused by the hard rules or the risk limits",
    "login": "desk login lockouts",
    "feed": "broker token expired or the feed failing",
    "sl_moves": "every SL, target and booking change (busy)",
    "overnight": "overnight plans before the close",
    "opening": "opening-price model: the 9:10 prediction and its score after the open",
    "algo": "algo paper trader: book entries and exits, the daily report, failures",
}
DEFAULT_ON = frozenset(CATEGORIES) - {"sl_moves", "overnight"}


class TelegramError(RuntimeError):
    def __init__(self, message: str, status: int | None = None, retry_after: float | None = None):
        super().__init__(message)
        self.status = status
        self.retry_after = retry_after


class TelegramConfigError(ValueError):
    """The Telegram settings file or environment is missing a part or holds something unreadable."""


# ---------------------------------------------------------------------------------------------
# Settings, kept outside the project
# ---------------------------------------------------------------------------------------------


@dataclass(frozen=True)
class TelegramConfig:
    token: str = field(repr=False)
    chat_id: str
    categories: frozenset = DEFAULT_ON
    source: str = ""

    def masked_chat(self) -> str:
        c = str(self.chat_id)
        return c if len(c) <= 4 else "…" + c[-4:]


def settings_path(path: str | Path | None = None, env=None) -> Path:
    env = os.environ if env is None else env
    return Path(path or env.get(FILE_ENV) or DEFAULT_FILE).expanduser()


def _categories(value) -> frozenset:
    if value is None:
        return DEFAULT_ON
    chosen = frozenset(str(v) for v in value)
    unknown = chosen - set(CATEGORIES)
    if unknown:
        raise TelegramConfigError(f"unknown notification categories: {', '.join(sorted(unknown))}")
    return chosen


def load_telegram(path: str | Path | None = None, env=None) -> TelegramConfig | None:
    """Token and chat from the environment pair, else from the settings file; None when neither is set."""
    env = os.environ if env is None else env
    token, chat = env.get(TOKEN_ENV, "").strip(), env.get(CHAT_ENV, "").strip()
    file = settings_path(path, env)
    stored: dict = {}
    if file.exists():
        try:
            stored = json.loads(file.read_text(encoding="utf-8"))
            if not isinstance(stored, dict):
                raise ValueError("not a JSON object")
        except (OSError, ValueError) as err:
            raise TelegramConfigError(f"cannot read the Telegram settings file {file}: {err}") from err
    if token or chat:
        if not (token and chat):
            raise TelegramConfigError(f"set both {TOKEN_ENV} and {CHAT_ENV}, or neither")
        return TelegramConfig(token, chat, _categories(stored.get("categories")), "environment")
    if not stored:
        return None
    token, chat = str(stored.get("token", "")).strip(), str(stored.get("chat_id", "")).strip()
    if not token or not chat:
        raise TelegramConfigError(f"the Telegram settings file {file} needs a token and a chat_id")
    return TelegramConfig(token, chat, _categories(stored.get("categories")), str(file))


def save_telegram(token: str, chat_id: str | int, path: str | Path | None = None, env=None,
                  categories=None) -> Path:
    """Write token, chat and categories to the settings file, readable by the owner only."""
    token, chat_id = token.strip(), str(chat_id).strip()
    if not token or not chat_id:
        raise ValueError("a token and a chat id are both needed")
    file = settings_path(path, env)
    file.parent.mkdir(parents=True, exist_ok=True)
    body = {"token": token, "chat_id": chat_id, "categories": sorted(_categories(categories))}
    fd = os.open(file, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as fh:
        fh.write(json.dumps(body, indent=2) + "\n")
    os.chmod(file, 0o600)
    return file


# ---------------------------------------------------------------------------------------------
# Telegram bot client
# ---------------------------------------------------------------------------------------------


class TelegramClient:
    """The few Telegram bot methods we need, over HTTPS with the standard library."""

    def __init__(self, token: str, base_url: str = TELEGRAM_BASE, timeout: float = 10.0, opener=None):
        if not token:
            raise ValueError("empty bot token")
        self._token = token
        self.base_url = base_url.rstrip("/")
        self.timeout = timeout
        self._open = opener or urllib.request.urlopen

    def __repr__(self) -> str:
        return f"TelegramClient(base_url={self.base_url!r})"

    def _clean(self, text: str) -> str:
        return str(text).replace(self._token, "<token>")

    def call(self, method: str, payload: dict | None = None, timeout: float | None = None) -> object:
        url = f"{self.base_url}/bot{self._token}/{method}"
        data = json.dumps(payload or {}).encode("utf-8")
        req = urllib.request.Request(url, data=data, method="POST",
                                     headers={"Content-Type": "application/json"})
        try:
            with self._open(req, timeout=timeout or self.timeout) as res:
                body = json.loads(res.read() or b"{}")
        except urllib.error.HTTPError as err:
            try:
                body = json.loads(err.read() or b"{}")
            except ValueError:
                body = {}
            wait = (body.get("parameters") or {}).get("retry_after")
            text = body.get("description") or f"HTTP {err.code}"
            raise TelegramError(self._clean(f"Telegram refused {method}: {text}"), err.code, wait) from None
        except urllib.error.URLError as err:
            raise TelegramError(self._clean(f"cannot reach Telegram: {err.reason}")) from None
        except (OSError, ValueError) as err:
            raise TelegramError(self._clean(f"Telegram call {method} failed: {type(err).__name__}: {err}")) from None
        if not body.get("ok"):
            raise TelegramError(self._clean(f"Telegram refused {method}: {body.get('description', 'no reason given')}"))
        return body.get("result")

    def get_me(self) -> dict:
        return self.call("getMe")

    def send_message(self, chat_id: str | int, text: str) -> dict:
        return self.call("sendMessage", {"chat_id": chat_id, "text": text[:MAX_TEXT],
                                         "disable_web_page_preview": True})

    def get_updates(self, offset: int | None = None, wait_seconds: int = 0) -> list[dict]:
        payload = {"timeout": wait_seconds, "allowed_updates": ["message"]}
        if offset is not None:
            payload["offset"] = offset
        return self.call("getUpdates", payload, timeout=self.timeout + wait_seconds) or []


def find_chat(client: TelegramClient, wait_seconds: float = 120.0, clock=time.monotonic) -> dict | None:
    """The chat of the newest message sent to the bot, waiting up to `wait_seconds` for one.
    Returns {"id", "name"} or None."""
    deadline = clock() + wait_seconds
    offset = None
    found = None
    while True:
        left = max(0, int(deadline - clock()))
        updates = client.get_updates(offset, wait_seconds=min(left, 25))
        for up in updates:
            offset = up["update_id"] + 1
            chat = (up.get("message") or {}).get("chat") or {}
            if "id" in chat:
                name = chat.get("title") or " ".join(x for x in (chat.get("first_name"), chat.get("last_name")) if x)
                found = {"id": str(chat["id"]), "name": name or chat.get("username") or str(chat["id"])}
        if found or clock() >= deadline:
            if offset is not None:                      # mark them read so they are not seen again
                client.get_updates(offset, wait_seconds=0)
            return found


# ---------------------------------------------------------------------------------------------
# Notifier
# ---------------------------------------------------------------------------------------------


class Notifier:
    """Queues messages per category and sends them from a background thread (or at once with
    `sync=True`, for tests and one-off commands)."""

    def __init__(self, client: TelegramClient, chat_id: str | int, categories=DEFAULT_ON,
                 prefix: str = "Option selling desk", cooldown_seconds: float = 60.0, per_minute: int = 20,
                 queue_size: int = 200, retries: int = 3, sync: bool = False, clock=time.monotonic,
                 sleep=time.sleep):
        self.client = client
        self.chat_id = str(chat_id)
        self.categories = set(_categories(categories))
        self.prefix = prefix
        self.cooldown_seconds = cooldown_seconds
        self.per_minute = per_minute
        self.retries = retries
        self.sync = sync
        self.clock = clock
        self.sleep = sleep
        self.sent = self.failed = self.dropped = 0
        self.last_error: str | None = None
        self.last_sent_at: str | None = None
        self._recent: dict[str, float] = {}
        self._times: deque = deque()
        self._lock = threading.Lock()
        self._queue: queue.Queue = queue.Queue(maxsize=queue_size)
        self._stop = threading.Event()
        self._thread = None
        if not sync:
            self._thread = threading.Thread(None, self._trade, "telegram-notifier", daemon=True)
            self._thread.start()

    @classmethod
    def from_config(cls, cfg: TelegramConfig, **kw) -> "Notifier":
        base_url = kw.pop("base_url", TELEGRAM_BASE)
        return cls(TelegramClient(cfg.token, base_url), cfg.chat_id, cfg.categories, **kw)

    # -- what to send --------------------------------------------------------------------------
    def wants(self, category: str) -> bool:
        return category in self.categories

    def set_categories(self, chosen: dict) -> None:
        """{"trades": true, "sl_moves": false, ...}; unknown names are an error."""
        unknown = set(chosen) - set(CATEGORIES)
        if unknown:
            raise ValueError(f"unknown notification categories: {', '.join(sorted(unknown))}")
        with self._lock:
            for name, on in chosen.items():
                (self.categories.add if on else self.categories.discard)(name)

    def notify(self, category: str, text: str, key: str | None = None, cooldown: float | None = None) -> bool:
        """Queue a message; False when its category is off, it repeats within the cooldown, or the
        queue is full."""
        if category not in CATEGORIES:
            raise ValueError(f"unknown notification category {category!r}")
        if not self.wants(category):
            return False
        key = key or text
        now = self.clock()
        with self._lock:
            last = self._recent.get(key)
            if last is not None and now - last < (self.cooldown_seconds if cooldown is None else cooldown):
                return False
            self._recent[key] = now
            if len(self._recent) > 1000:
                for k, t in sorted(self._recent.items(), key=lambda kv: kv[1])[:500]:
                    del self._recent[k]
        message = f"{self.prefix} · {text}" if self.prefix else text
        if self.sync:
            self._deliver(message)
            return True
        try:
            self._queue.put_nowait(message)
        except queue.Full:
            with self._lock:
                self.dropped += 1
            return False
        return True

    def send_now(self, text: str) -> None:
        """Send at once and raise on failure (the test message)."""
        self.client.send_message(self.chat_id, f"{self.prefix} · {text}" if self.prefix else text)
        with self._lock:
            self.sent += 1
            self.last_sent_at = datetime.now().isoformat(timespec="seconds")
            self.last_error = None

    def status(self) -> dict:
        with self._lock:
            return {"configured": True, "chat": "…" + self.chat_id[-4:] if len(self.chat_id) > 4 else self.chat_id,
                    "categories": {name: name in self.categories for name in CATEGORIES},
                    "labels": dict(CATEGORIES), "sent": self.sent, "failed": self.failed,
                    "dropped": self.dropped, "waiting": self._queue.qsize(), "last_error": self.last_error,
                    "last_sent_at": self.last_sent_at}

    # -- delivery ------------------------------------------------------------------------------
    def _pace(self) -> None:
        while True:
            now = self.clock()
            while self._times and now - self._times[0] >= 60.0:
                self._times.popleft()
            if len(self._times) < self.per_minute:
                self._times.append(now)
                return
            self.sleep(max(0.05, 60.0 - (now - self._times[0])))

    def _deliver(self, message: str) -> bool:
        for attempt in range(self.retries + 1):
            self._pace()
            try:
                self.client.send_message(self.chat_id, message)
            except TelegramError as err:
                with self._lock:
                    self.last_error = str(err)
                retryable = err.retry_after is not None or err.status is None or err.status >= 500
                if attempt >= self.retries or not retryable:
                    break
                self.sleep(min(float(err.retry_after), 60.0) if err.retry_after is not None else 2.0 ** attempt)
                continue
            with self._lock:
                self.sent += 1
                self.last_sent_at = datetime.now().isoformat(timespec="seconds")
                self.last_error = None
            return True
        with self._lock:
            self.failed += 1
        log.warning("telegram message not sent: %s", self.last_error)
        return False

    def _trade(self) -> None:
        while not self._stop.is_set() or not self._queue.empty():
            try:
                message = self._queue.get(timeout=0.25)
            except queue.Empty:
                continue
            try:
                self._deliver(message)
            except Exception:  # never let the thread die
                log.exception("telegram notifier failed")
            finally:
                self._queue.task_done()

    def flush(self, timeout: float = 10.0) -> bool:
        """Wait until the queue is empty (or the timeout passes)."""
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            if self._queue.unfinished_tasks == 0:
                return True
            time.sleep(0.02)
        return self._queue.unfinished_tasks == 0

    def close(self, timeout: float = 5.0) -> None:
        if self._thread is not None:
            self.flush(timeout)
            self._stop.set()
            self._thread.join(timeout)


# ---------------------------------------------------------------------------------------------
# Journal records to messages
# ---------------------------------------------------------------------------------------------


def _n(value, spec: str = ",.0f") -> str:
    try:
        x = float(value)
    except (TypeError, ValueError):
        return "-"
    if math.isinf(x):
        return "none"
    return "-" if math.isnan(x) else format(x, spec)


def _hhmm(iso: str | None) -> str:
    try:
        return datetime.fromisoformat(iso).strftime("%H:%M")
    except (TypeError, ValueError):
        return "?"


GENERATOR_TEXT = {
    "shutdown": lambda d: f"trade generator: kill switch ({d.get('reason', 'by hand')}); "
                          f"{len(d.get('exited') or [])} open trade(s) exited, no new trades until resumed.",
    "resume": lambda d: "trade generator resumed.",
    "daily_loss_limit": lambda d: f"trade generator: daily loss limit reached (P and L {_n(d.get('day_gd'))}, "
                                   f"limit {_n(d.get('limit'))}); {len(d.get('exited') or [])} open trade(s) "
                                   f"exited, no new trades today.",
    "proposed": lambda d: "trade generator: proposals ready" + (
        f"; top {d['top'][0]['label']} (score {_n(d['top'][0].get('score'), '.2f')})" if d.get("top") else "") + ".",
}


def describe(record: dict) -> tuple[str, str, str | None] | None:
    """(category, text, dedupe key) for a simulator journal record, or None when it is not sent."""
    action, trade_id, d = record.get("action"), record.get("trade_id"), record.get("detail") or {}
    at = _hhmm(record.get("ts"))
    if action == "place":
        return ("trades", f"{at} trade {trade_id} placed: {d.get('strategy')} ({d.get('family')}, {d.get('holding')}). "
                        f"Net premium {_n(d.get('net_premium'))}, SL {_n(d.get('sl'))}, target {_n(d.get('target'))}.",
                f"place-{trade_id}")
    if action == "exit":
        return ("trades", f"{at} trade {trade_id} exited ({d.get('reason')}): P and L {_n(d.get('gd'), '+,.0f')}.",
                f"exit-{trade_id}")
    if action == "alert":
        return "alerts", f"{at} trade {trade_id} alert: {d.get('reason')}", None
    if action == "safe_exit_armed":
        return "alerts", f"{at} trade {trade_id}: safe Exit armed at P and L {_n(d.get('gd'), '+,.0f')}.", None
    if action == "underlying_sl":
        return ("alerts", f"{at} trade {trade_id}: underlying SL {_n(d.get('old'))} -> {_n(d.get('new'))} "
                          f"({d.get('reason')}).", None)
    if action in ("sl", "target"):
        name = "SL" if action == "sl" else "target"
        return ("sl_moves", f"{at} trade {trade_id}: {name} {_n(d.get('old'))} -> {_n(d.get('new'))} ({d.get('reason')}).",
                None)
    if action in ("book", "milestone", "hedge", "abandon"):
        why = d.get("reason") or d.get("milestone") or ""
        return "sl_moves", f"{at} trade {trade_id}: {action} {why}".rstrip() + ".", None
    if action == "refused":
        reasons = "; ".join(str(r) for r in (d.get("reasons") or [])) or "no reason given"
        return "limits", f"{at} order refused: {d.get('strategy')}: {reasons}", None
    if action == "news_alert":
        return ("news", f"{at} news alert: {d.get('headline')} ({d.get('topic')}, importance {d.get('importance')}). "
                        f"New trades paused until {_hhmm(d.get('paused_until'))}; "
                        f"{len(d.get('actions') or [])} trade(s) acted on.", f"news-{d.get('headline')}")
    if action == "overnight_plan":
        return "overnight", f"{at} trade {trade_id} overnight plan: {d.get('plan')} ({d.get('reason')}).", None
    if action == "generator":
        payoff = d.get("payoff")
        if payoff == "refused":
            reasons = "; ".join(str(r) for r in (d.get("reasons") or [])) or "no reason given"
            return "limits", f"{at} trade generator refused by the risk limits: {reasons}", None
        text = GENERATOR_TEXT.get(payoff)
        if text is None:
            return None
        return "generator", f"{at} {text(d)}", None
    return None


def journal_listener(notifier: Notifier):
    """A callable for Simulator.listeners that sends each wanted journal record."""
    def listen(record: dict) -> None:
        found = describe(record)
        if found is not None:
            category, text, key = found
            notifier.notify(category, text, key=key)
    return listen


def save_categories(categories, path: str | Path | None = None, env=None) -> Path | None:
    """Keep the chosen categories in the settings file; the token and chat in it stay as they are.
    None when there is no settings file (settings from the environment)."""
    file = settings_path(path, env)
    if not file.exists():
        return None
    data = json.loads(file.read_text(encoding="utf-8"))
    data["categories"] = sorted(_categories(categories))
    fd = os.open(file, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as fh:
        fh.write(json.dumps(data, indent=2) + "\n")
    os.chmod(file, 0o600)
    return file
