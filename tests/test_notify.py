"""Telegram notifications: settings outside the project, the bot client against a local fake
Telegram, the notifier (categories, cooldown, pacing, retries), journal messages, and the desk.

Bot tokens here are made up at trade time; nothing talks to the real Telegram.
"""
import io
import json
import os
import secrets
import stat
import threading
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest

from optionselling.desk_login import DeskLogin, LockoutRules, LoginSL, hash_password
from optionselling.notify import (
    CATEGORIES,
    CHAT_ENV,
    DEFAULT_ON,
    TOKEN_ENV,
    Notifier,
    TelegramClient,
    TelegramConfigError,
    TelegramError,
    describe,
    find_chat,
    load_telegram,
    save_categories,
    save_telegram,
)
from optionselling.simulator import Simulator
from optionselling.webui import make_server


def _made_up_token() -> str:
    return f"{secrets.randbelow(10 ** 9)}:TEST{secrets.token_urlsafe(16)}"


class FakeTelegram:
    """A local stand-in for Telegram's bot service: getMe, sendMessage and getUpdates."""

    def __init__(self, token):
        self.token = token
        self.sent: list[dict] = []
        self.updates: list[dict] = []
        self.offsets: list = []
        self.fail_next: list[tuple[int, dict]] = []   # (status, body) answers to use first
        fake = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def do_POST(self):  # noqa: N802
                length = int(self.headers.get("Content-Length") or 0)
                payload = json.loads(self.rfile.read(length) or b"{}")
                prefix = f"/bot{fake.token}/"
                if not self.path.startswith(prefix):
                    return self._answer(401, {"ok": False, "error_code": 401, "description": "Unauthorized"})
                if fake.fail_next:
                    return self._answer(*fake.fail_next.pop(0))
                method = self.path[len(prefix):]
                if method == "getMe":
                    return self._answer(200, {"ok": True, "result": {"id": 1, "is_bot": True, "username": "desk_test_bot"}})
                if method == "sendMessage":
                    fake.sent.append(payload)
                    return self._answer(200, {"ok": True, "result": {"message_id": len(fake.sent)}})
                if method == "getUpdates":
                    fake.offsets.append(payload.get("offset"))
                    off = payload.get("offset") or 0
                    return self._answer(200, {"ok": True, "result": [u for u in fake.updates if u["update_id"] >= off]})
                return self._answer(404, {"ok": False, "description": "Not Found"})

            def _answer(self, status, body):
                data = json.dumps(body).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        threading.Thread(None, self.server.serve_forever, daemon=True).start()

    def texts(self):
        return [m["text"] for m in self.sent]

    def close(self):
        self.server.shutdown()
        self.server.server_close()


@pytest.fixture
def token():
    return _made_up_token()


@pytest.fixture
def telegram(token):
    fake = FakeTelegram(token)
    yield fake
    fake.close()


class Clock:
    def __init__(self):
        self.now = 0.0
        self.slept: list[float] = []

    def __call__(self):
        return self.now

    def sleep(self, seconds):
        self.slept.append(seconds)
        self.now += seconds


def test_settings_file_and_environment(tmp_path, token):
    path = tmp_path / "cfg" / "telegram.json"
    assert load_telegram(path, env={}) is None
    save_telegram(token, 4242, path, env={}, categories=["trades", "news"])
    assert stat.S_IMODE(os.stat(path).st_mode) == 0o600
    cfg = load_telegram(path, env={})
    assert cfg.chat_id == "4242" and cfg.categories == {"trades", "news"} and cfg.source == str(path)
    assert token not in repr(cfg) and cfg.masked_chat() == "4242"
    save_categories(["alerts"], path, env={})
    again = load_telegram(path, env={})
    assert again.categories == {"alerts"} and again.token == token        # the token stays as it was

    env = {TOKEN_ENV: token, CHAT_ENV: "-100987654321"}
    from_env = load_telegram(tmp_path / "missing.json", env=env)
    assert from_env.source == "environment" and from_env.masked_chat() == "…4321" and from_env.categories == DEFAULT_ON
    with pytest.raises(TelegramConfigError):
        load_telegram(path, env={TOKEN_ENV: token})
    with pytest.raises(TelegramConfigError):
        save_telegram(token, 1, path, env={}, categories=["nonsense"])
    path.write_text("[1, 2]")
    with pytest.raises(TelegramConfigError):
        load_telegram(path, env={})
    path.write_text(json.dumps({"token": token}))
    with pytest.raises(TelegramConfigError):
        load_telegram(path, env={})
    assert "sl_moves" not in DEFAULT_ON and "overnight" not in DEFAULT_ON and "trades" in DEFAULT_ON


def test_client_against_fake_telegram_never_shows_the_token(telegram, token):
    client = TelegramClient(token, telegram.url)
    assert token not in repr(client)
    assert client.get_me()["username"] == "desk_test_bot"
    client.send_message("77", "x" * 5000)
    assert telegram.sent[0]["chat_id"] == "77" and len(telegram.sent[0]["text"]) == 3500
    with pytest.raises(TelegramError) as err:
        TelegramClient(token + "x", telegram.url).get_me()
    assert err.value.status == 401 and token not in str(err.value)
    telegram.fail_next.append((429, {"ok": False, "description": "Too Many Requests", "parameters": {"retry_after": 7}}))
    with pytest.raises(TelegramError) as err:
        client.send_message("77", "hi")
    assert err.value.retry_after == 7 and err.value.status == 429
    with pytest.raises(TelegramError) as err:
        TelegramClient(token, "http://127.0.0.1:9", timeout=2).get_me()
    assert "cannot reach Telegram" in str(err.value) and token not in str(err.value)


def test_find_chat_takes_the_newest_message_and_marks_it_read(telegram, token):
    client = TelegramClient(token, telegram.url)
    clock = Clock()
    assert find_chat(client, wait_seconds=0, clock=clock) is None
    telegram.updates = [
        {"update_id": 10, "message": {"chat": {"id": 111, "first_name": "Old"}}},
        {"update_id": 11, "message": {"chat": {"id": 222, "first_name": "Desk", "last_name": "Owner"}}},
    ]
    assert find_chat(client, wait_seconds=0, clock=clock) == {"id": "222", "name": "Desk Owner"}
    assert telegram.offsets[-1] == 12


def test_notifier_categories_cooldown_pacing_and_retries(telegram, token):
    clock = Clock()
    n = Notifier(TelegramClient(token, telegram.url), 55, categories={"trades", "alerts"}, sync=True,
                 cooldown_seconds=60, per_minute=3, retries=2, clock=clock, sleep=clock.sleep)
    assert n.notify("trades", "one") and not n.notify("news", "off by category")
    assert not n.notify("trades", "one")                                   # same text inside the cooldown
    clock.now += 61
    assert n.notify("trades", "one")
    assert n.notify("alerts", "two") and n.notify("alerts", "three") and clock.slept == []
    assert n.notify("alerts", "four")                                    # a fourth inside the same minute waits
    assert clock.slept == [pytest.approx(60.0)]
    assert telegram.texts()[0] == "Option selling desk · one" and n.sent == 5
    with pytest.raises(ValueError):
        n.notify("nonsense", "x")

    telegram.fail_next.append((429, {"ok": False, "description": "slow down", "parameters": {"retry_after": 3}}))
    assert n.notify("trades", "after a retry")
    assert 3 in clock.slept and telegram.texts()[-1].endswith("after a retry")
    telegram.fail_next.extend([(400, {"ok": False, "description": "Bad Request: chat not found"})])
    n.notify("trades", "bad chat")
    assert n.failed == 1 and "chat not found" in n.status()["last_error"]
    telegram.fail_next.extend([(502, {"ok": False, "description": "Bad Gateway"})] * 3)
    n.notify("trades", "three gateways")
    assert n.failed == 2 and n.sent == 6

    n.set_categories({"news": True, "trades": False})
    st = n.status()
    assert st["categories"]["news"] and not st["categories"]["trades"] and set(st["labels"]) == set(CATEGORIES)
    with pytest.raises(ValueError):
        n.set_categories({"nonsense": True})


def test_background_notifier_sends_and_drops_when_full(telegram, token):
    n = Notifier(TelegramClient(token, telegram.url), 55, categories={"trades"}, queue_size=50)
    for i in range(5):
        n.notify("trades", f"message {i}")
    assert n.flush(10)
    assert telegram.texts() == [f"Option selling desk · message {i}" for i in range(5)]
    n.close()

    blocked = Notifier(TelegramClient(token, "http://127.0.0.1:9", timeout=1), 55, categories={"trades"}, queue_size=1,
                       retries=0)
    results = [blocked.notify("trades", f"m{i}") for i in range(4)]
    assert results[0] and not all(results) and blocked.status()["dropped"] >= 1
    blocked.close(timeout=3)


def test_journal_records_become_messages():
    place = {"ts": "2026-12-09T10:00:00+05:30", "trade_id": "R0001", "action": "place",
             "detail": {"strategy": "long_call", "family": "buying", "holding": "intraday",
                        "net_premium": -1234.5, "sl": -600.0, "target": float("inf")}}
    cat, text, key = describe(place)
    assert cat == "trades" and key == "place-R0001"
    assert text == ("10:00 trade R0001 placed: long_call (buying, intraday). Net premium -1,234, "
                    "SL -600, target none.")
    exit = {"ts": "2026-12-09T11:30:00+05:30", "trade_id": "R0001", "action": "exit",
               "detail": {"reason": "time_stop", "gd": 1520.0}}
    assert describe(exit)[1] == "11:30 trade R0001 exited (time_stop): P and L +1,520."
    news = {"ts": "2026-12-09T11:31:00+05:30", "trade_id": None, "action": "news_alert",
            "detail": {"headline": "Shares slide", "topic": "market", "importance": 3,
                       "paused_until": "2026-12-09T13:31:00+05:30", "actions": [{"trade_id": "R0002"}]}}
    assert describe(news)[:2] == ("news", "11:31 news alert: Shares slide (market, importance 3). "
                                          "New trades paused until 13:31; 1 trade(s) acted on.")
    gen = lambda payoff, **d: {"ts": "2026-12-09T12:00:00+05:30", "trade_id": None, "action": "generator",
                                "detail": {"payoff": payoff, **d}}
    assert describe(gen("shutdown", reason="by hand", exited=["R1", "R2"]))[0] == "generator"
    assert "2 open trade(s) exited" in describe(gen("shutdown", reason="by hand", exited=["R1", "R2"]))[1]
    assert "daily loss limit reached (P and L -10,500, limit 10,000)" in \
        describe(gen("daily_loss_limit", day_gd=-10500, limit=10000, exited=[]))[1]
    assert "top fwd (score 0.42)" in describe(gen("proposed", top=[{"label": "fwd", "score": 0.42}]))[1]
    assert describe(gen("refused", reasons=["cool-off"]))[0] == "limits"
    assert describe(gen("placed")) is None and describe(gen("skip")) is None
    sl = {"ts": "2026-12-09T12:05:00+05:30", "trade_id": "R3", "action": "sl",
             "detail": {"old": -800, "new": 0, "reason": "trail"}}
    assert describe(sl) == ("sl_moves", "12:05 trade R3: SL -800 -> 0 (trail).", None)
    refused = {"ts": "2026-12-09T12:06:00+05:30", "trade_id": None, "action": "refused",
               "detail": {"strategy": "long_call", "reasons": ["weekly premium cap", "cool-off"]}}
    assert describe(refused)[1] == "12:06 order refused: long_call: weekly premium cap; cool-off"
    assert describe({"action": "mode", "detail": {}}) is None


def test_simulator_listeners_get_every_record_and_never_break_the_journal(cfg):
    sim = Simulator(cfg)
    seen = []
    sim.listeners.append(lambda record: 1 / 0)
    sim.listeners.append(seen.append)
    record = sim.note("news_alert", None, headline="x")
    assert seen == [record] and sim.actions == [record]


@pytest.fixture
def desk_with_telegram(tmp_path, cfg, telegram, token):
    path = tmp_path / "telegram.json"
    save_telegram(token, 999001, path, env={})
    tg = load_telegram(path, env={})
    notifier = Notifier.from_config(tg, base_url=telegram.url)
    password = "t-" + secrets.token_urlsafe(10)
    sl = LoginSL(DeskLogin("desk_user", hash_password(password, 1000)), LockoutRules(max_failures=2))
    server = make_server(cfg, "127.0.0.1", 0, str(tmp_path / "desk.db"), seed=5, login_sl=sl,
                         notifier=notifier, notify_settings_file=str(path))
    threading.Thread(None, server.serve_forever, daemon=True).start()
    yield {"base": f"http://127.0.0.1:{server.server_address[1]}", "password": password, "path": path,
           "notifier": notifier}
    server.shutdown()
    server.server_close()


def _post(base, path, body, cookie=None):
    headers = {"Content-Type": "application/json"}
    if cookie:
        headers["Cookie"] = cookie
    req = urllib.request.Request(base + path, data=json.dumps(body).encode(), method="POST", headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=30) as res:
            return res.status, dict(res.headers), json.loads(res.read())
    except urllib.error.HTTPError as err:
        return err.code, dict(err.headers), json.loads(err.read())


def _get(base, path, cookie):
    req = urllib.request.Request(base + path, headers={"Cookie": cookie})
    with urllib.request.urlopen(req, timeout=30) as res:
        return json.loads(res.read())


def test_desk_login_lockout_is_sent(desk_with_telegram, telegram):
    d = desk_with_telegram
    status, _, _ = _post(d["base"], "/auth/login", {"username": "desk_user", "password": "wrong"})
    assert status == 401 and d["notifier"].flush(10) and telegram.texts() == []   # one wrong try sends nothing
    status, _, _ = _post(d["base"], "/auth/login", {"username": "desk_user", "password": "wrong"})
    assert status == 429 and d["notifier"].flush(10)
    assert telegram.texts() == ["Option selling desk · desk login locked for 60 s after repeated wrong passwords "
                                "(from 127.0.0.1)."]
    assert d["password"] not in json.dumps(telegram.sent)


def test_desk_notify_routes_and_trade_messages(tmp_path, cfg, telegram, token):
    path = tmp_path / "telegram.json"
    save_telegram(token, 999001, path, env={})
    notifier = Notifier.from_config(load_telegram(path, env={}), base_url=telegram.url)
    server = make_server(cfg, "127.0.0.1", 0, str(tmp_path / "desk.db"), seed=5, notifier=notifier,
                         notify_settings_file=str(path))
    threading.Thread(None, server.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{server.server_address[1]}"
    try:
        st = _get(base, "/data/notify", "")
        assert st["configured"] and st["chat"] == "…9001" and st["categories"]["trades"]
        assert token not in json.dumps(st)

        status, _, view = _post(base, "/data/view", {"simulator": {"action": "place", "key": "long_call",
                                                                   "holding": "intraday"}})
        assert status == 200 and notifier.flush(10)
        assert any(" placed: long_call (buying, intraday)" in t for t in telegram.texts())

        status, _, st = _post(base, "/data/notify", {"action": "test"})
        assert status == 200 and telegram.texts()[-1].endswith("test message from the desk. Notifications are working.")

        status, _, st = _post(base, "/data/notify", {"action": "categories", "categories": {"trades": False,
                                                                                            "overnight": True}})
        assert status == 200 and not st["categories"]["trades"] and st["categories"]["overnight"]
        saved = load_telegram(path, env={})
        assert "trades" not in saved.categories and "overnight" in saved.categories and saved.token == token

        status, _, err = _post(base, "/data/notify", {"action": "nonsense"})
        assert status == 400
        telegram.fail_next.append((400, {"ok": False, "description": "Bad Request: chat not found"}))
        status, _, err = _post(base, "/data/notify", {"action": "test"})
        assert status == 400 and "chat not found" in err["error"] and token not in err["error"]
    finally:
        server.shutdown()
        server.server_close()


def test_desk_without_telegram_says_how_to_set_it_up(tmp_path, cfg):
    server = make_server(cfg, "127.0.0.1", 0, str(tmp_path / "desk.db"), seed=5)
    threading.Thread(None, server.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{server.server_address[1]}"
    try:
        st = _get(base, "/data/notify", "")
        assert st["configured"] is False and "telegram-setup" in st["setup"]
        status, _, err = _post(base, "/data/notify", {"action": "test"})
        assert status == 400 and "not set up" in err["error"]
    finally:
        server.shutdown()
        server.server_close()


def test_setup_and_test_commands(tmp_path, monkeypatch, capsys, telegram, token):
    from optionselling.cli import main

    monkeypatch.delenv(TOKEN_ENV, raising=False)
    monkeypatch.delenv(CHAT_ENV, raising=False)
    path = tmp_path / "telegram.json"
    telegram.updates = [{"update_id": 5, "message": {"chat": {"id": 31337, "first_name": "Desk"}}}]
    monkeypatch.setattr("sys.stdin", io.StringIO(token + "\n"))
    main(["telegram-setup", "--token-stdin", "--wait", "0", "--telegram-file", str(path), "--bot-url", telegram.url,
          "--categories", "trades", "alerts"])
    out = capsys.readouterr().out
    assert "@desk_test_bot" in out and "found the chat with Desk" in out and "saved in" in out and token not in out
    saved = load_telegram(path, env={})
    assert saved.chat_id == "31337" and saved.categories == {"trades", "alerts"}
    assert stat.S_IMODE(os.stat(path).st_mode) == 0o600
    assert telegram.sent[-1]["chat_id"] == "31337" and "notifications are on" in telegram.sent[-1]["text"]

    main(["telegram-test", "--telegram-file", str(path), "--bot-url", telegram.url, "--text", "ping"])
    assert "sent to chat" in capsys.readouterr().out and telegram.texts()[-1] == "Option selling desk · ping"

    monkeypatch.setattr("sys.stdin", io.StringIO(token + "x\n"))
    main(["telegram-setup", "--token-stdin", "--wait", "0", "--telegram-file", str(tmp_path / "b.json"),
          "--bot-url", telegram.url])
    out = capsys.readouterr().out
    assert "the token did not work" in out and not (tmp_path / "b.json").exists() and token not in out

    telegram.updates = []
    monkeypatch.setattr("sys.stdin", io.StringIO(token + "\n"))
    main(["telegram-setup", "--token-stdin", "--wait", "0", "--telegram-file", str(tmp_path / "c.json"),
          "--bot-url", telegram.url])
    assert "no message reached the bot" in capsys.readouterr().out and not (tmp_path / "c.json").exists()

    main(["telegram-test", "--telegram-file", str(tmp_path / "none.json")])
    assert "not set up" in capsys.readouterr().out
