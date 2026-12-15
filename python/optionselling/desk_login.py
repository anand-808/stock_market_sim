"""Login for the desk UI.

The username and a salted PBKDF2 hash of the password live outside the project:

* a login file, by default ~/.config/optionselling/desk_login.json (or the path in OPTIONSELLING_DESK_LOGIN,
  or --login-file), written by `python -m optionselling.cli set-login`; or
* the environment: OPTIONSELLING_DESK_USER and OPTIONSELLING_DESK_PASSWORD_HASH (a hash from set-login).

The password itself is never stored, logged or accepted on the command line.

Wrong passwords lock the login for a while: after `max_failures` wrong tries in a row it is locked
for `lockout_seconds`, and each further lockout before a good login doubles that (up to
`max_lockout_seconds`). While locked, every try is refused, the right password included, and the page
shows the time left. A good login clears the count.

Sessions are random tokens in an HttpOnly, SameSite=Strict cookie, kept in memory and ended by
logout, by their age limit, or by a restart of the desk. A token starts with the username and a dot
("name.<random>"), so the server's front door (Caddy, cloud/server_setup.sh) can send each person's
requests to their own desk when several people have one; it is only a routing hint: each desk accepts
only tokens it gave out itself.
"""
from __future__ import annotations

import hashlib
import hmac
import json
import os
import re
import secrets
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path

LOGIN_FILE_ENV = "OPTIONSELLING_DESK_LOGIN"
USER_ENV = "OPTIONSELLING_DESK_USER"
HASH_ENV = "OPTIONSELLING_DESK_PASSWORD_HASH"
DEFAULT_LOGIN_FILE = Path("~/.config/optionselling/desk_login.json")
COOKIE_NAME = "desk_session"
HASH_SCHEME = "pbkdf2_sha256"
DEFAULT_ITERATIONS = 600_000
MIN_PASSWORD_LENGTH = 8
ROUTABLE_NAME = re.compile(r"[a-z0-9_-]{1,32}")


class LoginConfigError(ValueError):
    """The login file or environment is missing a part or holds something unreadable."""


def hash_password(password: str, iterations: int = DEFAULT_ITERATIONS, salt: bytes | None = None) -> str:
    """'pbkdf2_sha256$iterations$salt$hash' with a random 16-byte salt."""
    if not password:
        raise ValueError("empty password")
    salt = salt if salt is not None else secrets.token_bytes(16)
    digest = hashlib.pbkdf2_hmac("sha256", password.encode("utf-8"), salt, iterations)
    return f"{HASH_SCHEME}${iterations}${salt.hex()}${digest.hex()}"


def verify_password(password: str, stored: str) -> bool:
    try:
        scheme, iterations, salt, expected = stored.split("$")
        if scheme != HASH_SCHEME:
            return False
        digest = hashlib.pbkdf2_hmac("sha256", password.encode("utf-8"), bytes.fromhex(salt), int(iterations))
    except (ValueError, AttributeError):
        return False
    return hmac.compare_digest(digest.hex(), expected)


@dataclass(frozen=True)
class DeskLogin:
    username: str
    password_hash: str
    source: str = ""

    def check(self, username: str, password: str) -> bool:
        """Both parts are always checked, so a wrong username takes as long as a wrong password."""
        name_ok = hmac.compare_digest(username.encode("utf-8"), self.username.encode("utf-8"))
        password_ok = verify_password(password, self.password_hash)
        return name_ok and password_ok


def login_file_path(path: str | Path | None = None, env=None) -> Path:
    env = os.environ if env is None else env
    chosen = path or env.get(LOGIN_FILE_ENV) or DEFAULT_LOGIN_FILE
    return Path(chosen).expanduser()


def load_login(path: str | Path | None = None, env=None) -> DeskLogin | None:
    """The login from the environment pair, else from the login file; None when neither is set."""
    env = os.environ if env is None else env
    user, stored = env.get(USER_ENV, "").strip(), env.get(HASH_ENV, "").strip()
    if user or stored:
        if not (user and stored):
            raise LoginConfigError(f"set both {USER_ENV} and {HASH_ENV}, or neither")
        if not stored.startswith(HASH_SCHEME + "$"):
            raise LoginConfigError(f"{HASH_ENV} must be a hash made by set-login, not a password")
        return DeskLogin(user, stored, "environment")
    file = login_file_path(path, env)
    if not file.exists():
        return None
    try:
        data = json.loads(file.read_text(encoding="utf-8"))
        user, stored = str(data["username"]).strip(), str(data["password_hash"]).strip()
    except (OSError, ValueError, KeyError, TypeError) as err:
        raise LoginConfigError(f"cannot read the login file {file}: {err}") from err
    if not user or not stored.startswith(HASH_SCHEME + "$"):
        raise LoginConfigError(f"the login file {file} needs a username and a password hash")
    return DeskLogin(user, stored, str(file))


def save_login(username: str, password: str, path: str | Path | None = None, env=None,
               iterations: int = DEFAULT_ITERATIONS) -> Path:
    """Write the username and the password hash to the login file, readable by the owner only."""
    username = username.strip()
    if not username:
        raise ValueError("empty username")
    if len(password) < MIN_PASSWORD_LENGTH:
        raise ValueError(f"the password needs at least {MIN_PASSWORD_LENGTH} characters")
    file = login_file_path(path, env)
    file.parent.mkdir(parents=True, exist_ok=True)
    body = json.dumps({"username": username, "password_hash": hash_password(password, iterations)}, indent=2)
    fd = os.open(file, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as fh:
        fh.write(body + "\n")
    os.chmod(file, 0o600)
    return file


@dataclass(frozen=True)
class LockoutRules:
    max_failures: int = 5
    lockout_seconds: float = 60.0
    growth: float = 2.0
    max_lockout_seconds: float = 3600.0
    session_hours: float = 12.0

    def __post_init__(self):
        if self.max_failures < 1 or self.lockout_seconds <= 0 or self.growth < 1 or self.session_hours <= 0:
            raise ValueError("max_failures >= 1, lockout_seconds > 0, growth >= 1 and session_hours > 0")


@dataclass
class LoginResult:
    ok: bool
    token: str | None = None
    retry_after: float = 0.0           # seconds left in a lockout
    attempts_left: int | None = None   # wrong tries left before the next lockout
    message: str = ""


@dataclass
class LoginSL:
    """Checks logins, counts wrong tries, applies the timed lockout and keeps the sessions."""
    login: DeskLogin
    rules: LockoutRules = field(default_factory=LockoutRules)
    clock: object = time.monotonic
    on_lockout: object = None   # function(seconds, client) called when a lockout starts (notifications)

    def __post_init__(self):
        self._lock = threading.Lock()
        self._failures = 0
        self._lockouts = 0
        self._locked_until = 0.0
        self._sessions: dict[str, float] = {}

    # -- lockout ------------------------------------------------------------------------------
    def retry_after(self) -> float:
        with self._lock:
            return max(0.0, self._locked_until - self.clock())

    def status(self, token: str | None = None) -> dict:
        wait = self.retry_after()
        return {"logged_in": self.valid(token), "locked": wait > 0, "retry_after": round(wait, 1),
                "attempts_left": None if wait > 0 else self.rules.max_failures - self._failures}

    def attempt(self, username: str, password: str, client: str | None = None) -> LoginResult:
        result = self._attempt(username, password)
        if result.retry_after > 0 and result.message.startswith("too many") and self.on_lockout is not None:
            try:
                self.on_lockout(result.retry_after, client)
            except Exception:
                pass   # a notification problem never blocks the login page
        return result

    def _attempt(self, username: str, password: str) -> LoginResult:
        with self._lock:
            now = self.clock()
            if now < self._locked_until:
                wait = self._locked_until - now
                return LoginResult(False, retry_after=wait, message=f"locked; try again in {_say(wait)}")
        good = self.login.check(str(username), str(password))   # the slow hash trades outside the lock
        with self._lock:
            now = self.clock()
            if now < self._locked_until:      # another try locked it meanwhile
                wait = self._locked_until - now
                return LoginResult(False, retry_after=wait, message=f"locked; try again in {_say(wait)}")
            if good:
                self._failures = self._lockouts = 0
                token = new_token(self.login.username)
                self._sessions[token] = now + self.rules.session_hours * 3600.0
                return LoginResult(True, token=token, message="logged in")
            self._failures += 1
            if self._failures >= self.rules.max_failures:
                wait = min(self.rules.lockout_seconds * self.rules.growth ** self._lockouts,
                           self.rules.max_lockout_seconds)
                self._lockouts += 1
                self._failures = 0
                self._locked_until = now + wait
                return LoginResult(False, retry_after=wait,
                                   message=f"too many wrong tries; locked for {_say(wait)}")
            left = self.rules.max_failures - self._failures
            return LoginResult(False, attempts_left=left,
                               message=f"wrong username or password; {left} {'try' if left == 1 else 'tries'} left")

    # -- sessions -----------------------------------------------------------------------------
    def valid(self, token: str | None) -> bool:
        if not token:
            return False
        with self._lock:
            expires = self._sessions.get(token)
            if expires is None:
                return False
            if self.clock() >= expires:
                del self._sessions[token]
                return False
            return True

    def logout(self, token: str | None) -> None:
        with self._lock:
            self._sessions.pop(token or "", None)

    def session_seconds(self) -> int:
        return int(self.rules.session_hours * 3600)


def new_token(username: str) -> str:
    """A random session token, led by the lower-cased username when it is a plain name (see the module text)."""
    name = username.strip().lower()
    body = secrets.token_urlsafe(32)
    return f"{name}.{body}" if ROUTABLE_NAME.fullmatch(name) else body


def _say(seconds: float) -> str:
    s = int(seconds + 0.999)
    if s < 60:
        return f"{s} s"
    m, s = divmod(s, 60)
    return f"{m} min {s} s" if s else f"{m} min"


def cookie_token(header: str | None) -> str | None:
    """The session token from a Cookie header, if any."""
    for part in (header or "").split(";"):
        name, _, value = part.strip().partition("=")
        if name == COOKIE_NAME and value:
            return value
    return None


def _secure() -> str:
    """'; Secure' behind HTTPS (the cloud server sets OPTIONSELLING_SECURE_COOKIE=1): never sent over plain HTTP."""
    return "; Secure" if os.environ.get("OPTIONSELLING_SECURE_COOKIE") == "1" else ""


def session_cookie(token: str, max_age: int) -> str:
    return f"{COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{_secure()}"


def cleared_cookie() -> str:
    return f"{COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0{_secure()}"
