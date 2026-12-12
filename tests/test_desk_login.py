"""Desk login: password hash, login file and environment, timed lockout, sessions, and the HTTP gate.

Test passwords are made up here at trade time; no real login is used.
"""
import http.client
import io
import json
import os
import secrets
import stat
import threading

import pytest

from optionselling.desk_login import (
    COOKIE_NAME,
    HASH_ENV,
    USER_ENV,
    DeskLogin,
    LockoutRules,
    LoginConfigError,
    LoginSL,
    cookie_token,
    hash_password,
    load_login,
    save_login,
    verify_password,
)
from optionselling.webui import make_server

FAST = 1_000   # hash iterations for tests only


def _made_up_password() -> str:
    return "t-" + secrets.token_urlsafe(12)


class FakeClock:
    def __init__(self):
        self.now = 1000.0

    def __call__(self):
        return self.now


@pytest.fixture
def secret():
    return _made_up_password()


@pytest.fixture
def login(secret):
    return DeskLogin("desk_user", hash_password(secret, FAST))


def test_hash_and_verify(secret):
    stored = hash_password(secret, FAST)
    assert stored.startswith("pbkdf2_sha256$1000$") and secret not in stored
    assert verify_password(secret, stored)
    assert not verify_password(secret + "x", stored)
    assert not verify_password(secret, "not-a-hash") and not verify_password(secret, "md5$1$00$00")
    assert hash_password(secret, FAST) != stored                    # a new salt every time
    with pytest.raises(ValueError):
        hash_password("")


def test_check_needs_both_parts(login, secret):
    assert login.check("desk_user", secret)
    assert not login.check("other", secret)
    assert not login.check("desk_user", "wrong")


def test_login_file_and_environment(tmp_path, secret):
    path = tmp_path / "cfg" / "login.json"
    assert load_login(path, env={}) is None
    saved = save_login(" desk_user ", secret, path, env={}, iterations=FAST)
    assert saved == path and stat.S_IMODE(os.stat(path).st_mode) == 0o600
    text = path.read_text()
    assert secret not in text and json.loads(text)["username"] == "desk_user"
    loaded = load_login(path, env={})
    assert loaded.username == "desk_user" and loaded.check("desk_user", secret) and loaded.source == str(path)
    assert load_login(env={"OPTIONSELLING_DESK_LOGIN": str(path)}).username == "desk_user"
    with pytest.raises(ValueError):
        save_login("desk_user", "short", path, env={})

    stored = hash_password(secret, FAST)
    from_env = load_login(path, env={USER_ENV: "env_user", HASH_ENV: stored})
    assert from_env.username == "env_user" and from_env.source == "environment"
    with pytest.raises(LoginConfigError):
        load_login(path, env={USER_ENV: "env_user"})
    with pytest.raises(LoginConfigError):
        load_login(path, env={USER_ENV: "env_user", HASH_ENV: secret})   # a password, not a hash
    path.write_text("{not json")
    with pytest.raises(LoginConfigError):
        load_login(path, env={})
    path.write_text(json.dumps({"username": "u", "password_hash": "plain"}))
    with pytest.raises(LoginConfigError):
        load_login(path, env={})


def test_lockout_after_wrong_tries_refuses_even_the_right_password(login, secret):
    clock = FakeClock()
    sl = LoginSL(login, LockoutRules(max_failures=3, lockout_seconds=60, growth=2, max_lockout_seconds=150),
                       clock=clock)
    first = sl.attempt("desk_user", "wrong")
    assert not first.ok and first.attempts_left == 2 and "2 tries left" in first.message
    assert sl.attempt("nobody", secret).attempts_left == 1
    locked = sl.attempt("desk_user", "wrong")
    assert not locked.ok and locked.retry_after == 60 and "locked for 1 min" in locked.message
    assert sl.status()["locked"] and sl.status()["retry_after"] == 60

    clock.now += 59
    during = sl.attempt("desk_user", secret)
    assert not during.ok and during.retry_after == pytest.approx(1) and during.token is None

    clock.now += 1
    for _ in range(3):
        again = sl.attempt("desk_user", "wrong")
    assert again.retry_after == 120                                   # the second lockout doubles
    clock.now += 120
    for _ in range(3):
        third = sl.attempt("desk_user", "wrong")
    assert third.retry_after == 150                                   # capped
    clock.now += 150

    good = sl.attempt("desk_user", secret)
    assert good.ok and good.token and sl.valid(good.token)
    assert sl.status(good.token) == {"logged_in": True, "locked": False, "retry_after": 0.0, "attempts_left": 3}
    for _ in range(3):
        after = sl.attempt("desk_user", "wrong")
    assert after.retry_after == 60                                    # a good login starts the doubling again


def test_sessions_expire_and_end_on_logout(login, secret):
    clock = FakeClock()
    sl = LoginSL(login, LockoutRules(session_hours=1), clock=clock)
    token = sl.attempt("desk_user", secret).token
    other = sl.attempt("desk_user", secret).token
    assert token != other and sl.valid(token) and not sl.valid(None) and not sl.valid("made-up")
    sl.logout(other)
    assert not sl.valid(other) and sl.valid(token)
    clock.now += 3600
    assert not sl.valid(token)
    assert sl.session_seconds() == 3600
    assert cookie_token(f"a=1; {COOKIE_NAME}=abc; b=2") == "abc" and cookie_token(None) is None
    with pytest.raises(ValueError):
        LockoutRules(max_failures=0)


@pytest.fixture
def desk(tmp_path, cfg, login):
    sl = LoginSL(login, LockoutRules(max_failures=2, lockout_seconds=30))
    server = make_server(cfg, "127.0.0.1", 0, str(tmp_path / "desk.db"), seed=5, login_sl=sl)
    thread = threading.Thread(None, server.serve_forever, daemon=True)
    thread.start()
    yield server.server_address[1]
    server.shutdown()
    server.server_close()


def _call(port, method, path, body=None, cookie=None):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
    headers = {"Content-Type": "application/json"}
    if cookie:
        headers["Cookie"] = cookie
    conn.request(method, path, json.dumps(body).encode() if body is not None else None, headers)
    res = conn.getresponse()
    data = res.read()
    conn.close()
    return res.status, dict(res.getheaders()), data


def test_http_gate_login_and_logout(desk, secret):
    status, headers, _ = _call(desk, "GET", "/")
    assert status == 303 and headers["Location"] == "/login"
    status, _, page = _call(desk, "GET", "/login")
    assert status == 200 and b'id="login-form"' in page
    assert _call(desk, "GET", "/login.js")[0] == 200 and _call(desk, "GET", "/style.css")[0] == 200
    for path in ("/app.js", "/data/synthetic", "/data/captures"):
        status, _, data = _call(desk, "GET", path)
        assert status == 401 and json.loads(data) == {"error": "login needed", "login": True}
    status, _, data = _call(desk, "POST", "/data/view", {})
    assert status == 401
    status, _, data = _call(desk, "GET", "/auth/status")
    assert json.loads(data) == {"login_required": True, "logged_in": False, "locked": False, "retry_after": 0.0,
                                "attempts_left": 2}

    status, _, data = _call(desk, "POST", "/auth/login", {"username": "desk_user", "password": "wrong"})
    assert status == 401 and json.loads(data)["attempts_left"] == 1
    status, headers, data = _call(desk, "POST", "/auth/login", {"username": "desk_user", "password": secret})
    assert status == 200 and json.loads(data) == {"ok": True}
    cookie = headers["Set-Cookie"]
    assert "HttpOnly" in cookie and "SameSite=Strict" in cookie and "Path=/" in cookie and "Max-Age=43200" in cookie
    session = cookie.split(";")[0]
    assert session.startswith("desk_session=desk_user.")   # the username leads, for the server's front door

    assert _call(desk, "GET", "/", cookie=session)[0] == 200
    status, headers, _ = _call(desk, "GET", "/login", cookie=session)
    assert status == 303 and headers["Location"] == "/"
    assert _call(desk, "GET", "/data/synthetic", cookie=session)[0] == 200
    assert json.loads(_call(desk, "GET", "/auth/status", cookie=session)[2])["logged_in"] is True

    status, headers, _ = _call(desk, "POST", "/auth/logout", {}, cookie=session)
    assert status == 200 and "Max-Age=0" in headers["Set-Cookie"]
    assert _call(desk, "GET", "/data/synthetic", cookie=session)[0] == 401


def test_http_lockout_answers_429_with_retry_after(desk, secret):
    for _ in range(2):
        status, headers, data = _call(desk, "POST", "/auth/login", {"username": "desk_user", "password": "wrong"})
    assert status == 429 and headers["Retry-After"] == "30"
    body = json.loads(data)
    assert body["locked"] and body["retry_after"] == 30
    status, headers, data = _call(desk, "POST", "/auth/login", {"username": "desk_user", "password": secret})
    assert status == 429 and "Set-Cookie" not in headers
    status, _, data = _call(desk, "GET", "/auth/status")
    assert json.loads(data)["locked"] is True and 0 < json.loads(data)["retry_after"] <= 30


def test_desk_without_a_login_stays_open(tmp_path, cfg):
    server = make_server(cfg, "127.0.0.1", 0, str(tmp_path / "desk.db"), seed=5)
    thread = threading.Thread(None, server.serve_forever, daemon=True)
    thread.start()
    try:
        port = server.server_address[1]
        assert _call(port, "GET", "/")[0] == 200
        assert json.loads(_call(port, "GET", "/auth/status")[2])["login_required"] is False
        assert _call(port, "GET", "/login")[0] == 303
    finally:
        server.shutdown()
        server.server_close()


def test_set_login_and_ui_commands(tmp_path, monkeypatch, capsys, secret):
    from optionselling.cli import main

    path = tmp_path / "login.json"
    monkeypatch.delenv(USER_ENV, raising=False)
    monkeypatch.delenv(HASH_ENV, raising=False)
    monkeypatch.setattr("sys.stdin", io.StringIO(secret + "\n"))
    main(["set-login", "--username", "desk_user", "--login-file", str(path), "--password-stdin"])
    out = capsys.readouterr().out
    assert "login saved for desk_user" in out and secret not in out and secret not in path.read_text()
    assert load_login(path, env={}).check("desk_user", secret)

    monkeypatch.setattr("sys.stdin", io.StringIO("short\n"))
    main(["set-login", "--username", "desk_user", "--login-file", str(tmp_path / "b.json"), "--password-stdin"])
    assert "at least 8 characters" in capsys.readouterr().out and not (tmp_path / "b.json").exists()

    main(["ui", "--login-file", str(tmp_path / "missing.json"), "--port", "0"])
    assert "no login is set" in capsys.readouterr().out
    (tmp_path / "bad.json").write_text("{")
    main(["ui", "--login-file", str(tmp_path / "bad.json"), "--port", "0"])
    assert "login not usable" in capsys.readouterr().out


def test_cookie_is_secure_only_on_the_https_server(monkeypatch):
    from optionselling.desk_login import cleared_cookie, session_cookie

    monkeypatch.delenv("OPTIONSELLING_SECURE_COOKIE", raising=False)
    assert "Secure" not in session_cookie("abc", 60) and "Secure" not in cleared_cookie()
    monkeypatch.setenv("OPTIONSELLING_SECURE_COOKIE", "1")
    assert session_cookie("abc", 60).endswith("; Secure") and cleared_cookie().endswith("; Secure")


def test_large_json_answers_go_out_gzipped_when_the_browser_accepts_it(tmp_path, cfg):
    import gzip

    server = make_server(cfg, "127.0.0.1", 0, str(tmp_path / "desk.db"), seed=5)
    thread = threading.Thread(None, server.serve_forever, daemon=True)
    thread.start()
    try:
        port = server.server_address[1]
        body = json.dumps({"source": {"mode": "synthetic", "action": "none"}})
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=60)
        conn.request("POST", "/data/view", body=body,
                     headers={"Content-Type": "application/json", "Accept-Encoding": "gzip, deflate"})
        res = conn.getresponse()
        raw = res.read()
        assert res.status == 200 and res.getheader("Content-Encoding") == "gzip"
        view = json.loads(gzip.decompress(raw))
        assert len(raw) < len(json.dumps(view)) / 2 and view["strategies"]
        conn.request("POST", "/data/view", body=body, headers={"Content-Type": "application/json"})
        plain = conn.getresponse()
        assert plain.getheader("Content-Encoding") is None and json.loads(plain.read())["strategies"]
        conn.close()
    finally:
        server.shutdown()
        server.server_close()


def test_tokens_start_with_a_plain_username():
    from optionselling.desk_login import new_token
    assert new_token("Bharat").startswith("bharat.") and len(new_token("bharat")) > 40
    assert new_token("bharat") != new_token("bharat")
    assert "." not in new_token("two words") and "." not in new_token("a;b=c")   # not a routable name: no prefix
