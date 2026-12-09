# optionselling_sprint1 v8: changes on top of v7

Base: optionselling_sprint1_v7.zip. Only changed and added files are in this archive, at their project
paths. Roadmap unchanged: 21 of 24 done, the intraday time stop stays at 60 minutes, and steps 17 and
18 are left for a later plan.

## Desk login
- optionselling/desk_login.py (new).
  - **Where the login lives.** Outside the project, never in code:
    - a login file, by default ~/.config/optionselling/desk_login.json (or the path in
      OPTIONSELLING_DESK_LOGIN, or `--login-file`), readable by its owner only; or
    - the environment: OPTIONSELLING_DESK_USER and OPTIONSELLING_DESK_PASSWORD_HASH.
  - **Password.** Only a salted PBKDF2-SHA256 hash (600,000 iterations) is kept. The password is never
    stored, logged or taken on the command line. The username and the password are always both
    checked, in constant time, so a wrong username looks the same as a wrong password.
  - **Lockout on a timer.** After 5 wrong tries in a row the login locks for 60 seconds. Each further
    lockout before a good login doubles it (2, 4, 8 minutes...), up to 1 hour. While locked every
    try is refused, the right password included. A good login clears the count and the doubling.
  - **Sessions.** A random token in an HttpOnly, SameSite=Strict cookie, valid for 12 hours. Logout,
    the age limit or a restart of the desk ends it.
- webui.py
  - With a login set, every page and /data/ route needs a session. Only the login page, its script,
    the stylesheet and /auth/ are open. The desk page sends you to /login; data calls answer 401.
  - New routes: `GET /login`, `GET /auth/status` (logged in, lockout seconds left, tries left),
    `POST /auth/login` (401 when wrong, 429 with Retry-After when locked), `POST /auth/logout`.
  - `make_server(..., login_sl=None)` keeps the desk open without a login, as before, for tests.
- login.html, login.js (new): the login page.
  - Username and password fields, with Show/Hide for the password.
  - The tries left after a wrong password.
  - During a lockout, a live countdown with the form disabled. The countdown is still there after a
    reload.
  - Follows the desk's theme.
- index.html, app.js, style.css: a Log out button on the desk. An ended session (logout in another
  tab, age limit or restart) sends the desk back to the login page. Login page styles.

## CLI
- `set-login --username NAME`: asks for the password twice (hidden) and writes the login file.
  `--password-stdin` reads it from standard input for scripts. `--login-file` picks another place.
- `ui` now needs a login. Without one it says how to set it and does not start. Options:
  - `--login-file`;
  - `--max-tries` (5) and `--lockout-seconds` (60) for the lockout;
  - `--session-hours` (12);
  - `--no-login` to serve without a login, as before.
- The desk is plain HTTP. On anything other than this machine, put it behind HTTPS.

## Setup on this machine
- The login is set in ~/.config/optionselling/desk_login.json, outside the project.
- On a new machine, trade `python -m optionselling.cli set-login --username NAME` once, then start `ui`.

## Tests
- Added: tests/test_desk_login.py (9 tests). It covers:
  - the hash, the login file and the environment;
  - the lockout: refusing the right password while locked, doubling and the cap;
  - the session age limit and logout;
  - the HTTP gate: redirect, 401, cookie flags, 429 with Retry-After;
  - the open desk without a login;
  - the `set-login` and `ui` commands.
- Test passwords are made up at trade time; no real login is in the project.
- v7: 420 passed, 8 skipped. v8 (this delivery): 429 passed, 8 skipped.
