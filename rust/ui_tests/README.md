# Page tests

They open the pages in `ui_static` as they are on disk in Electron and use them the way a person would.

1. A desk with no broker: `optionselling-rs ui --no-login --port 8799 --db /tmp/desk.db`
   For the Stocks area and the recorders' figures, fill sample recorder files beside that database first:
   `python3 seed_recorder.py FOLDER_OF_THE_DB` (never on a real desk's folder: it writes made-up readings).
2. The stand-in broker: `node stand_in.js 8801 http://127.0.0.1:8799`. It serves the pages, answers search, quotes and the
   opening model (moving, old, failing), the stock picks and their books, and passes everything else to the desk.
3. `NODE_PATH=<electron's node_modules> electron areas.test.js --no-sandbox` (under `xvfb-run -a` with no screen).
   The others are `order_box.test.js`, `opening.test.js`, `stock_page.test.js`, `strategies.test.js`, `basket.test.js`, `indexmap.test.js`, `backups.test.js` and `upkeep.test.js` (`SHOTS=folder` also takes its pictures). `PAGE_URL` names another stand-in, `ONLY=text` runs the tests whose name has it.

`payoff.test.js` and `tab_rows.test.js` (rows of tabs scrolled and pressed by finger while prices come in) need a desk with an empty simulator.

`settings.test.js` needs the desk started with `--indices sensex,finnifty,midcpnifty`, as the servers run it.

`groww_status.test.js` (Groww shown on every index, and no real order from another index's page) needs the same `--indices`, with `banknifty` first.

`login.test.js` needs the desk started with a login (no `--no-login`) and the same `--indices`; its first lines say how.

`guard.test.js` (the guarded login) needs a desk with a login, a new database and `OPTIONSELLING_LOGIN_GUARD=1`. With `PLAIN_URL`
naming a stand-in before a desk without the guard it also checks that nothing changes there.

`algo_books.test.js` (Profile 5's same-day and held books) needs a desk whose database has trades of the intraday model in `p5i`, `p5d` and `p5s`.

`repeats.test.js` (the same trade taken again, on the Algo page and in the report) brings its own trades and needs any desk.

`guest.test.js` (the guest login: every page, index and search, on a computer and a phone) opens a desk with a login,
`OPTIONSELLING_LOGIN_GUARD=1` and the same `--indices` directly (`PAGE_URL`), with no stand-in before it. `LIVE=1` says that the desk
has a broker, or one played on this computer.
