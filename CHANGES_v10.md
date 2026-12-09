# optionselling_sprint1 v10: changes on top of v8

Base: optionselling_sprint1_v8.zip. Only changed and added files are in this archive, at their project
paths. Roadmap unchanged: 21 of 24 done, and steps 17 and 18 are left for a later plan.

## Telegram notifications
- optionselling/notify.py (new).
  - **Where the settings live.** Outside the project, never in code:
    - a settings file, by default ~/.config/optionselling/telegram.json (or the path in
      OPTIONSELLING_TELEGRAM_FILE, or `--telegram-file`), readable by its owner only; or
    - the environment: OPTIONSELLING_TELEGRAM_TOKEN and OPTIONSELLING_TELEGRAM_CHAT_ID.
  - **The token stays private.** It is never logged, never sent to the desk page, and taken out of
    every error message.
  - **What is sent.** Each kind of message is a category that can be switched on or off:
    - trades placed and exited (with the net premium, SL and target, or the exit reason and P and L);
    - exit-manager alerts, safe Exit and underlying SL;
    - news alerts and the pause they start;
    - trade generator: proposals, kill switch, resume, daily loss limit;
    - orders refused by the hard rules or the risk limits;
    - desk login lockouts (with the address that tried);
    - broker token expired, or the live feed failing;
    - every SL, target and booking change (off by default: busy);
    - overnight plans before the close (off by default).
  - **Delivery.**
    - Messages go out from a background thread, so a slow or unreachable Telegram never holds up the
      desk.
    - The same message is not repeated within 60 seconds.
    - At most 20 messages a minute are sent.
    - Telegram's "retry after" answers and server errors are retried (3 times). A message Telegram
      refuses outright (for example a wrong chat) is counted as failed and shown on the desk.
- simulator.py: `Simulator.listeners`, callables given every journal record. A failing listener is
  logged and never breaks the journal.
- desk_login.py: `LoginSL.on_lockout`, called when a lockout starts. `attempt()` takes the
  address that tried.
- webui.py
  - The desk sends journal records, login lockouts and feed trouble to Telegram when it is set up.
  - The token-expired message is sent at most once every 3 hours, and the feed-failing message at
    most once every 30 minutes.
  - New routes: `GET /data/notify` (set up?, chat ending, categories, sent, failed, last error) and
    `POST /data/notify` with `{"action": "test"}` or `{"action": "categories", "categories": {...}}`.
    A change of categories is kept in the settings file; the token in it is left as it is.
- index.html, app.js, style.css: a "Telegram: on/off" button in the desk header. It opens a panel
  with:
  - the chat, counts and last send;
  - a switch for each category;
  - "Send test message".
  When Telegram is not set up, the panel shows how to set it up.

## CLI
- `telegram-setup`:
  - asks for the bot token (hidden) and checks it with Telegram;
  - waits for you to send the bot any message, to learn your chat (or give `--chat-id`);
  - saves the settings and sends a confirmation message.
  - Options: `--categories`, `--wait`, `--token-stdin`, `--telegram-file`.
- `telegram-test [--text ...]`: sends a test message.
- `ui` and `paper` send notifications when Telegram is set up. `--no-telegram` turns them off, and
  `--telegram-file` picks the settings. `paper --simulate-days` sends nothing.

## Setting it up
1. In Telegram, open @BotFather, send /newbot and follow the steps; it gives you a bot token.
2. Trade `python -m optionselling.cli telegram-setup`, paste the token when asked, then send your new bot
   any message.
3. Restart the desk. The header shows "Telegram: on"; use "Send test message" to check.

## Tests
- Added: tests/test_notify.py (11 tests). They trade against a local fake Telegram server, so nothing
  reaches the real one. They cover:
  - the settings file and the environment;
  - the client, with the token never in errors;
  - finding the chat;
  - categories, cooldown, the per-minute cap, retries and failures;
  - the background queue;
  - journal messages;
  - simulator listeners;
  - the desk: trade messages, the test message, categories kept in the file, the login lockout message,
    and the panel without a set-up;
  - `telegram-setup` and `telegram-test`.
- Bot tokens in the tests are made up at trade time.
- v8: 429 passed, 8 skipped. v10 (this delivery): 440 passed, 8 skipped.
