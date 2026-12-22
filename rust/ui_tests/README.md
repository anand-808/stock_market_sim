# Page tests

They open the pages in `ui_static` as they are on disk in Electron and use them the way a person would.

1. A desk with no broker: `optionselling-rs ui --no-login --port 8799 --db /tmp/desk.db`
2. The stand-in broker: `node stand_in.js 8801 http://127.0.0.1:8799`. It serves the pages, answers search, quotes and the
   opening model (moving, old, failing), and passes everything else to the desk.
3. `NODE_PATH=<electron's node_modules> electron order_box.test.js --no-sandbox` (under `xvfb-run -a` with no screen).
   `PAGE_URL` names another stand-in, `ONLY=text` runs the tests whose name has it.
