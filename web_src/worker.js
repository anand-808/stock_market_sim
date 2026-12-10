// Runs Python (Pyodide) off the main thread so the page stays responsive.
// Protocol: main -> {config:{url,key}} once, then {id, method, path, body};
//           worker -> {id, status, text} | {progress} | {ready, live} | {fatal}.
importScripts("pyodide/pyodide.js");

let py = null;
let handle = null;
let syncTimer = null;
let gotConfig;
const configReady = new Promise((resolve) => (gotConfig = resolve));

function persist() {
  // Save the SQLite file, broker settings and instrument cache to IndexedDB shortly after changes.
  clearTimeout(syncTimer);
  syncTimer = setTimeout(() => py.FS.syncfs(false, () => {}), 800);
}

async function init() {
  stage = "Loading Python"; postMessage({ progress: "Loading Python…" });
  py = await loadPyodide({ indexURL: "pyodide/" });
  stage = "Loading numpy"; postMessage({ progress: "Loading numpy…" });
  await py.loadPackage(["numpy", "sqlite3"]);

  stage = "Loading the app"; postMessage({ progress: "Loading the app…" });
  const zipRes = await fetch("optionselling.zip");
  if (!zipRes.ok) throw new Error(`could not download the app (${zipRes.status}${zipRes.status === 401 ? ": logged out, reload to log in" : ""})`);
  const zip = await zipRes.arrayBuffer();
  py.unpackArchive(zip, "zip", { extractDir: "/pkg" });

  // IndexedDB-backed folder: stored history, broker settings and instrument lists survive restarts.
  py.FS.mkdirTree("/persist");
  py.FS.mount(py.FS.filesystems.IDBFS, {}, "/persist");
  await new Promise((resolve, reject) => py.FS.syncfs(true, (e) => (e ? reject(e) : resolve())));

  const config = await configReady;
  py.globals.set("RELAY_URL", config.url || "");
  py.globals.set("RELAY_KEY", config.key || "");

  stage = "Starting the desk"; postMessage({ progress: "Starting the desk…" });
  py.runPython(`
import sys, json
sys.path.insert(0, "/pkg")

import browser_runtime
browser_runtime.configure(RELAY_URL, RELAY_KEY)
browser_runtime.install_requests()   # broker calls go through your relay

from optionselling.clock import now_local
from optionselling.config import DEFAULT
from optionselling.webui import DeskState, handle_request

import os, time, traceback
BOOT_NOTES = []

try:
    browser_runtime.tidy_instrument_cache(now_local(DEFAULT).date())
except Exception as err:
    BOOT_NOTES.append(f"instrument cache: {err}")

def open_desk():
    return DeskState(DEFAULT, "/persist/desk.db", 7,
                     feed_factory=browser_runtime.feed_factory,
                     groww_factory=browser_runtime.groww_factory)

try:
    state = open_desk()
except Exception as err:
    # Data left by an older version of the app that this one cannot open: keep it aside, start clean.
    traceback.print_exc()
    BOOT_NOTES.append(f"old stored data set aside ({type(err).__name__}: {err})")
    stamp = time.strftime("%Y%m%d-%H%M%S")
    for name in ("desk.db", "session.pickle"):
        if os.path.exists("/persist/" + name):
            os.replace("/persist/" + name, f"/persist/{name}.old-{stamp}")
    state = open_desk()
state.session_path = browser_runtime.SESSION_FILE  # so Export trades also finds sessions set aside

try:
    state.fill_demo(3)  # synthetic history for the stored-data view, only written if missing
except Exception as err:
    BOOT_NOTES.append(f"demo history: {err}")
RESTORED = browser_runtime.restore_session(state)  # market, paper trades, simulation lab from last time
for note in BOOT_NOTES:
    print("[desk] startup:", note)

def handle(method, path, body):
    offline = not browser_runtime.relay_configured()
    status, payload = handle_request(state, method, path, body.encode("utf-8"), offline=offline)
    if method == "POST" or path.startswith(("/data/synthetic", "/data/simlab")):
        browser_runtime.save_session(state)  # so a reload continues from here
    return json.dumps([int(status), payload], allow_nan=False)
`);
  handle = py.globals.get("handle");
  persist();
  postMessage({ ready: true, live: Boolean(config.url && config.key), restored: py.globals.get("RESTORED") });
}

let stage = "Starting";
const starting = init().catch((err) => {
  // A Python error's message is its traceback; its last line says what went wrong.
  const text = String((err && err.message) || err);
  const lines = text.trim().split("\n").filter((l) => l.trim());
  postMessage({ fatal: lines[lines.length - 1] || text, stage, detail: text + "\n\n" + String((err && err.stack) || "") });
});

onmessage = async (e) => {
  if (e.data && e.data.config) {
    gotConfig(e.data.config);
    return;
  }
  await starting;
  if (!handle) return;
  const { id, method, path, body } = e.data;
  try {
    const [status, payload] = JSON.parse(handle(method, path, body || ""));
    postMessage({ id, status, text: JSON.stringify(payload) });
  } catch (err) {
    postMessage({ id, status: 500, text: JSON.stringify({ error: String(err) }) });
  }
  persist();
};
