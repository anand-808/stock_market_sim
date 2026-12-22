// A stand-in for the live desk, for the page tests: serves the pages from ui_static as they are now, sends /data to a
// real desk (DESK_URL, started with `ui --no-login` and no broker) and answers for the broker: search, quotes that
// move, go old or fail, and the F&O stock list. Tests steer it with POST /__test (a JSON patch of `state`).
//   node stand_in.js PORT DESK_URL
"use strict";
const http = require("http");
const fs = require("fs");
const path = require("path");

const root = path.join(__dirname, "..", "ui_static");
const [port, desk] = [Number(process.argv[2] || 8801), new URL(process.argv[3] || "http://127.0.0.1:8799")];
const TYPES = { ".html": "text/html; charset=utf-8", ".js": "text/javascript; charset=utf-8", ".css": "text/css; charset=utf-8", ".svg": "image/svg+xml", ".png": "image/png" };

const opt = { id: "80006", symbol: "RELIANCE-Dec2026-2960-CE", name: "RELIANCE 29 DEC 2960 CALL", segment: "FNO", exchange: "NSE", instrument_type: "OPT",
  expiry: "2026-12-29", strike: 2960, option_type: "CE", ws_code: "NFO:80006", rest_code: "NFO_80006" };
const stock = { id: "2885", symbol: "RELIANCE", name: "RELIANCE INDUSTRIES LTD", segment: "EQUITY", exchange: "NSE", ws_code: "NSE:2885", rest_code: "NSE_2885" };
const bank = { id: "91001", symbol: "BANKNIFTY-Dec2026-59500-PE", name: "BANKNIFTY 29 DEC 59500 PUT", segment: "FNO", exchange: "NSE", instrument_type: "OPT",
  expiry: "2026-12-29", strike: 59500, option_type: "PE", ws_code: "NFO:91001", rest_code: "NFO_91001" };
const other = { id: "95555", symbol: "ZYDUS-Dec2026-1000-CE", name: "ZYDUS 29 DEC 1000 CALL", segment: "FNO", exchange: "NSE", instrument_type: "OPT",
  expiry: "2026-12-29", strike: 1000, option_type: "CE", ws_code: "NFO:95555", rest_code: "NFO_95555" };

const start = () => ({
  results: [opt, stock, bank, other],
  quotes: { "NFO:80006": { ltp: 31.5, bid: 31.2, ask: 31.8 }, "NSE:2885": { ltp: 2955, bid: 2954.9, ask: 2955.1 }, "NFO:91001": { ltp: 410, bid: 409, ask: 412 }, "NFO:95555": { ltp: 12 } },
  step: 0,           // added to every price at each read
  fail: "",          // every quote fails with this text
  old: 0,            // the quote's time is this many seconds ago
  market_open: true, stream: "rest", reads: 0, sent: [], view: null, routes: {},
});
let state = start();

// The opening model's answers. state.opening: "ran" (before the open), "scored", "waiting" (yesterday's shows), "failed",
// "late" (failed and the market has opened), "first" (nothing yet).
function opening(body) {
  const mode = state.opening || "scored";
  const day = (n) => new Date(Date.now() + 330 * 60000 + n * 86400000).toISOString().slice(0, 10);
  const last = mode === "ran" || mode === "scored" ? 0 : -1;
  const scoredDay = (n) => !(n === 0 && mode === "ran");
  const make = (n) => {
    const close = 25180 - n * 12, gap = [45, -82, 6, 120, -31, 18, -140, 64, 22, -9][n % 10], fwd = close + gap;
    const runs = ["2026-12-29", "2027-01-05", "2027-01-27"].map((expiry, e) => {
      const rows = [];
      for (let k = 24400; k <= 26000; k += 50) for (const kind of ["CE", "PE"]) {
        const t = 150 + 90 * e, val = (f) => { const x = kind === "CE" ? f - k : k - f; return Math.max(0.6, x / 2 + Math.sqrt(x * x / 4 + t * t / 6)); };
        const point = val(fwd), prev = val(close), miss = 1 + 0.05 * Math.sin(k / 70 + n + (kind === "CE" ? 0 : 2));
        const r = (x) => Math.round(x * 100) / 100;
        rows.push({ strike: k, kind, point: r(point), p10: r(point * 0.93), p50: r(point), p90: r(point * 1.08), prev_close: r(prev), actual: scoredDay(n) ? r(point * miss) : null });
      }
      const s = rows.filter((x) => x.actual !== null), tot = s.reduce((a, x) => a + x.actual, 0), sum = (k) => s.reduce((a, x) => a + Math.abs(x[k] - x.actual), 0);
      return { run_id: n * 10 + e, expiry, rows, summary: s.length ? { scored: s.length, mae: { model: sum("point") / s.length, prev_close: sum("prev_close") / s.length },
        pct: { model: sum("point") / tot, prev_close: sum("prev_close") / tot, median: 0.03 }, in_band: s.filter((x) => x.p10 <= x.actual && x.actual <= x.p90).length } : { scored: 0 } };
    });
    return { batch_id: 100 - n, open_time: `${day(last - n)}T09:15:00`, made_at: `${day(last - n)}T09:10:04`, source: "auto", scored_at: scoredDay(n) ? `${day(last - n)}T09:21:00` : null,
      score_source: "first trades: 09:15 one-minute candles (broker)", inputs: { fut_close: close, fut_preopen: fwd }, runs };
  };
  if (body && body.action === "batch") return make(100 - body.batch_id);
  const n = mode === "first" ? 0 : 8;
  const all = Array.from({ length: n }, (_, i) => make(i));
  const failed = mode === "failed" || mode === "late";
  const auto = Object.assign({ enabled: true, live: mode !== "first", at: "09:10", next_run: `${day(mode === "waiting" || mode === "failed" || mode === "first" ? 0 : 1)}T09:10:00`, can_retry: mode === "failed" },
    failed ? { state: "error", job: "predict", at_time: `${day(0)}T09:11:05+05:30`, message: "The broker sent no pre-open price for Nifty futures." } : { state: "waiting" });
  if (body && body.action === "predict") { state.opening = "ran"; return opening({ action: "batch", batch_id: 100 }); }
  return { batches: all.map((b) => Object.assign({}, b, { runs: b.runs.map(({ rows, ...r }) => r) })), auto,
    scores: all.filter((b) => b.scored_at).flatMap((b) => b.runs.map((r) => ({ open_date: b.open_time.slice(0, 10), expiry: r.expiry, gap: b.inputs.fut_preopen - b.inputs.fut_close, contracts: r.summary.scored,
      pct_model: r.summary.pct.model, pct_prev_close: r.summary.pct.prev_close, pct_median: 0.03, mae_model: r.summary.mae.model, mae_prev_close: r.summary.mae.prev_close, bias_model: 0.2, in_band: r.summary.in_band, source: b.score_source }))) };
}

const send = (res, code, body, type) => { res.writeHead(code, { "Content-Type": type || "application/json", "Cache-Control": "no-store" }); res.end(typeof body === "string" || Buffer.isBuffer(body) ? body : JSON.stringify(body)); };
const ist = (ms) => new Date(ms + 330 * 60000).toISOString().slice(0, 19) + "+05:30";
const read = (req) => new Promise((ok) => { const b = []; req.on("data", (c) => b.push(c)); req.on("end", () => ok(Buffer.concat(b))); });

function forward(req, res, body) {
  const out = http.request({ host: desk.hostname, port: desk.port, method: req.method, path: req.url, headers: Object.assign({}, req.headers, { host: desk.host, origin: desk.origin, referer: desk.origin + "/", "content-length": body.length }) },
    (r) => { res.writeHead(r.statusCode, r.headers); r.pipe(res); });
  out.on("error", (e) => send(res, 502, { error: e.message }));
  out.end(body);
}

http.createServer(async (req, res) => {
  const url = new URL(req.url, "http://x");
  const body = await read(req);
  if (url.pathname === "/__test") {
    if (req.method === "POST") { const p = JSON.parse(body.toString() || "{}"); if (p.reset) state = start(); delete p.reset; Object.assign(state, p); }
    return send(res, 200, state);
  }
  if (url.pathname === "/data/search") return send(res, 200, { results: state.results.filter((r) => url.searchParams.get("q").toUpperCase().split(/\s+/).every((t) => (r.name + " " + r.symbol).toUpperCase().includes(t))) });
  if (url.pathname === "/data/fno_stocks") return send(res, 200, { live: true, count: 1, stocks: [{ symbol: "RELIANCE", name: "RELIANCE INDUSTRIES LTD", lot_size: 500 }] });
  if (url.pathname === "/data/quote") {
    const code = url.searchParams.get("code");
    if (!code.startsWith("SIM")) {
      state.reads += 1;
      if (state.fail) return send(res, 400, { error: state.fail });
      const q = state.quotes[code];
      if (!q) return send(res, 400, { error: "unknown instrument" });
      for (const k of ["ltp", "bid", "ask"]) if (q[k]) q[k] = Math.round((q[k] + state.step) * 100) / 100;
      const now = Date.now();
      return send(res, 200, Object.assign({ ws_code: code, ts: ist(now - state.old * 1000), now: ist(now), market_open: state.market_open, stream: state.stream }, q));
    }
  }
  if (req.method === "POST" && url.pathname === "/data/simlab") state.sent.push(JSON.parse(body.toString()));
  if (url.pathname === "/data/opening" && state.opening) {
    const b = body.length ? JSON.parse(body.toString()) : null;
    if (b) state.sent.push(b);
    if (!b || ["batch", "predict"].includes(b.action)) return send(res, 200, opening(b));
  }
  if (state.routes[url.pathname]) return send(res, 200, state.routes[url.pathname]);
  if (url.pathname.startsWith("/data") || url.pathname.startsWith("/auth")) return forward(req, res, body);
  const file = path.join(root, url.pathname === "/" ? "index.html" : path.normalize(url.pathname));
  if (!file.startsWith(root) || !fs.existsSync(file) || !fs.statSync(file).isFile()) return forward(req, res, body);
  send(res, 200, fs.readFileSync(file), TYPES[path.extname(file)]);
}).listen(port, "127.0.0.1", () => console.log("stand-in on", port));
