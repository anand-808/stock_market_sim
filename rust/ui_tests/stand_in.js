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
  market_open: true, prices_open: false, stream: "rest", reads: 0, sent: [], asked: [], view: null, routes: {},
});
let state = start();

// The opening model's answers. state.opening: "ran" (before the open), "scored", "waiting" (yesterday's shows), "failed",
// "part" (scored without the nearest expiry), "late" (failed and the market has opened), "first" (nothing yet), "closing" (9:14:58 when first asked, then 9:15).
function opening(body) {
  const mode = state.opening || "scored";
  const day = (n) => new Date(Date.now() + 330 * 60000 + n * 86400000).toISOString().slice(0, 10);
  const before = mode === "ran" || mode === "closing", again = state.refetched && before;
  const last = before || mode === "scored" || mode === "part" ? 0 : -1;
  const scoredDay = (n) => !(n === 0 && before);
  const make = (n) => {
    const close = 25180 - n * 12, gap = [45, -82, 6, 120, -31, 18, -140, 64, 22, -9][n % 10] + (n === 0 && again ? 24 : 0), fwd = close + gap;
    const runs = ["2026-12-29", "2027-01-05", "2027-01-27"].map((expiry, e) => {
      const rows = [];
      for (let k = 24400; k <= 26000; k += 50) for (const kind of ["CE", "PE"]) {
        const t = 150 + 90 * e, val = (f) => { const x = kind === "CE" ? f - k : k - f; return Math.max(0.6, x / 2 + Math.sqrt(x * x / 4 + t * t / 6)); };
        const point = val(fwd), prev = val(close), miss = 1 + (body && body.action === "rescore" ? 0.042 : 0.05) * Math.sin(k / 70 + n + (kind === "CE" ? 0 : 2));
        const r = (x) => Math.round(x * 100) / 100;
        rows.push({ strike: k, kind, point: r(point), p10: r(point * 0.93), p50: r(point), p90: r(point * 1.08), prev_close: r(prev), actual: scoredDay(n) && !(mode === "part" && n === 0 && e === 0 && !(body && body.action === "rescore")) ? r(point * miss) : null });
      }
      const s = rows.filter((x) => x.actual !== null), tot = s.reduce((a, x) => a + x.actual, 0), sum = (k) => s.reduce((a, x) => a + Math.abs(x[k] - x.actual), 0);
      return { run_id: n * 10 + e, expiry, rows, summary: s.length ? { scored: s.length, mae: { model: sum("point") / s.length, prev_close: sum("prev_close") / s.length },
        pct: { model: sum("point") / tot, prev_close: sum("prev_close") / tot, median: 0.03 }, in_band: s.filter((x) => x.p10 <= x.actual && x.actual <= x.p90).length } : { scored: 0 } };
    });
    return { batch_id: 100 - n, open_time: `${day(last - n)}T09:15:00`, made_at: `${day(last - n)}T09:${n === 0 && again ? "13:20" : "10:04"}`, source: n === 0 && again ? "again" : "auto", scored_at: scoredDay(n) ? `${day(last - n)}T09:21:00` : null,
      score_source: "first trades: 09:15 one-minute candles (broker)", inputs: { fut_close: close, fut_preopen: fwd }, runs };
  };
  if (body && body.action === "batch") return make(100 - body.batch_id);
  if (body && body.action === "rescore") return Object.assign(make(100 - body.batch_id), { rescored: { at: `${day(0)}T10:32:05+05:30`, source: "first trades: 09:15 one-minute candles (broker)" } });
  const n = mode === "first" ? 0 : 8;
  const all = Array.from({ length: n }, (_, i) => make(i));
  const failed = mode === "failed" || mode === "late";
  if (mode === "closing" && !state.close_at) state.close_at = Date.now() + 2000;
  const left = mode === "closing" ? Math.max(0, Math.ceil((state.close_at - Date.now()) / 1000)) : 240;
  const open = !!left && ["ran", "failed", "closing"].includes(mode);
  const desk = { now: `${day(0)}T${mode === "first" ? "08:20:00" : mode === "closing" ? (left ? "09:14:58" : "09:15:00") : open ? "09:11:00" : "10:32:00"}`, fetch_left: open ? left : 0,
    no_fetch: open ? null : mode === "first" ? "Works from 9:00, when pre-open prices start, to 9:15." : "Closed at 9:15. The market is open, so a new run would not be a forecast." };
  const auto = Object.assign({ enabled: true, live: mode !== "first", at: "09:10", next_run: `${day(mode === "waiting" || mode === "failed" || mode === "first" ? 0 : 1)}T09:10:00`, score_from: `${day(0)}T09:15:20`, ...desk },
    failed ? { state: "error", job: "predict", at_time: `${day(0)}T09:11:05+05:30`, message: "The broker sent no pre-open price for Nifty futures." } : { state: "waiting" });
  if (body && body.action === "fetch") { state.opening = "ran"; state.refetched = true; return opening({ action: "batch", batch_id: 100 }); }
  return { batches: all.map((b) => Object.assign({}, b, { runs: b.runs.map(({ rows, ...r }) => r) })), auto,
    scores: all.filter((b) => b.scored_at).flatMap((b) => b.runs.filter((r) => r.summary.scored).map((r) => ({ open_date: b.open_time.slice(0, 10), expiry: r.expiry, gap: b.inputs.fut_preopen - b.inputs.fut_close, contracts: r.summary.scored,
      pct_model: r.summary.pct.model, pct_prev_close: r.summary.pct.prev_close, pct_median: 0.03, mae_model: r.summary.mae.model, mae_prev_close: r.summary.mae.prev_close, bias_model: 0.2, in_band: r.summary.in_band, source: b.score_source }))) };
}

// The stock picker with a broker connected, and the two books' trades. state.picks: "live"; state.books: true.
function picks() {
  // each leg is a contract with a code, whose quote is its price here
  const contract = (symbol, l) => {
    const id = `${symbol}${l.strike}${l.option_type}`;
    state.quotes[`NFO:${id}`] = state.quotes[`NFO:${id}`] || { ltp: l.price };
    return { id, symbol: `${symbol}-Jan2027-${l.strike}-${l.option_type}`, name: `${symbol} 27 JAN ${l.strike} ${l.option_type === "CE" ? "CALL" : "PUT"}`, segment: "FNO", exchange: "NSE", instrument_type: "OPT", expiry: "2027-01-27",
      strike: l.strike, option_type: l.option_type, ws_code: `NFO:${id}`, rest_code: `NFO_${id}`, lot_size: 500 };
  };
  const leg = (side, strike, option_type, price) => ({ side, strike, option_type, price, instrument: {} });
  const p = (rank, symbol, sector, direction, close, atr, trade, legs, lots, risk, blocked, reason) => ({ rank, symbol, sector, direction, close, atr, score: 1.2 - rank / 10, confidence: 0.5, stock_stop: close - atr, stock_target: close + 2 * atr,
    lot_size: 500, expiry: "2027-01-27", chain: "live", choice: { trade, legs: legs.map((l) => Object.assign({}, l, { instrument: contract(symbol, l) })), reason: reason || "" }, size: { lots, risk, outlay: risk * 2 }, blocked: blocked || [], can_trade: trade !== "none" && !(blocked || []).length });
  const day = new Date().toISOString().slice(0, 10);
  const rule = [p(1, "BSE", "Exchanges", "up", 2814, 88, "long_call", [leg("buy", 2800, "CE", 68.4)], 1, 1180), p(2, "TATACHEM", "Chemicals", "down", 798, 16.8, "put_debit_spread", [leg("buy", 790, "PE", 17.2), leg("sell", 760, "PE", 6.9)], 1, 1240),
    p(3, "MCX", "Exchanges", "up", 10240, 305, "long_call", [leg("buy", 10200, "CE", 312)], 1, 2750), p(4, "KALYANKJIL", "Consumer", "up", 498, 14, "none", [], 0, 0, [], "in the F&O ban list")];
  const model = [p(1, "PERSISTENT", "IT", "up", 6420, 142, "call_debit_spread", [leg("buy", 6400, "CE", 171), leg("sell", 6700, "CE", 74)], 1, 1210), p(2, "BSE", "Exchanges", "up", 2814, 88, "long_call", [leg("buy", 2800, "CE", 68.4)], 1, 1180),
    p(3, "RBLBANK", "Banks", "down", 288, 7.4, "long_put", [leg("buy", 290, "PE", 7.9)], 1, 1090), p(4, "COFORGE", "IT", "up", 1905, 46, "long_call", [leg("buy", 1900, "CE", 58)], 1, 1230, ["reports results on 24 Dec"])];
  return { live: true, source: "indstocks", at: ist(Date.now()), scanned: 214, listed: 218, picks: rule, learned: { ready: true, day, picks: model },
    settings: { bucket: 250000, risk_pct: 0.5, max_open: 5, per_sector: 2, top_n: 10, every_pick: 1, hold_days: 5 }, book: {} };
}
function books() {
  const t = (trade_id, title, side, strike, option_type, qty, entry, last, sl_price, target_price, dir, status) => ({ trade_id, title, side, qty, entry, last, sl_price, target_price, kind: "option", price_source: "live", status: status || "open",
    instrument: { name: title.split(" · ")[1], strike, option_type, lot_size: qty }, opened_at: ist(Date.now() - 7200000), last_ts: ist(Date.now()), closed_at: status ? ist(Date.now()) : null, exit_price: status ? last : null, exit_reason: status ? "target" : "",
    pnl: Math.round((last - entry) * qty * (side === "buy" ? 1 : -1) * 100) / 100, value: last * qty, advice: { side: dir } });
  const positions = [t("B1", "Picker · BSE · Exchanges · long call", "buy", 2800, "CE", 375, 68.4, 85.5, 41, 118, "up"), t("B2", "Learned picker · BSE · Exchanges · long call", "buy", 2800, "CE", 375, 68.4, 85.5, 41, 118, "up"),
    t("B3", "Learned picker · RBLBANK · Banks · long put", "buy", 290, "PE", 3175, 7.9, 8.55, 5.1, 13.4, "down"), t("B4", "Picker · TATACHEM · Chemicals · put debit spread", "buy", 790, "PE", 650, 17.2, 14.6, null, null, "down"),
    t("B5", "Picker · TATACHEM · Chemicals · put debit spread", "sell", 760, "PE", 650, 6.9, 6.1, null, null, "down"), t("B6", "Picker · HAL · Defence · long call", "buy", 4900, "CE", 150, 92, 61, 55, 160, "up", "closed")];
  const sum = (s) => positions.filter((p) => p.status === s).reduce((a, p) => a + p.pnl, 0);
  return { positions, open_count: 5, open_pnl: sum("open"), realized_pnl: sum("closed"), total_pnl: sum("open") + sum("closed"), market_open: true, now: ist(Date.now()) };
}

// A stock page's graph. state.graph: "off" (no broker), "fail" (the broker's error), "yesterday" (the market has not opened).
function graph(q) {
  const range = q.get("range"), symbol = q.get("symbol") || "", now = Math.floor(Date.now() / 60000) * 60, midnight = Math.floor((now + 19800) / 86400) * 86400 - 19800;
  const base = { symbol, name: q.get("name") || (symbol === "RELIANCE" ? stock.name : symbol), code: q.get("code") || "NSE_2885", range, bars: [], prev_close: null, from: null, day: null, note: "", tz_offset_seconds: 19800,
    instrument: symbol === "RELIANCE" ? stock : null, lot_size: symbol === "RELIANCE" ? 500 : null, has_options: symbol === "RELIANCE", connected: state.graph !== "off" };
  if (state.graph === "off") return Object.assign(base, { note: "The graph needs INDstocks: save today's token in Settings." });
  if (state.graph === "fail") return Object.assign(base, { note: "INDstocks did not send this graph: too many requests" });
  const [step, count] = { "1D": [60, 375], "1W": [900, 125], "1M": [3600, 150], "3M": [86400, 64], "6M": [86400, 126], "1Y": [86400, 250], ALL: [604800, 152] }[range];
  const end = range === "1D" ? midnight + (state.graph === "yesterday" ? -86400 : 0) + 555 * 60 + (count - 1) * step : midnight + 930 * 60;
  const last = q.get("code") && q.get("code") !== "NSE_2885" ? 31.5 : 2955;
  let x = 1;
  const walk = Array.from({ length: count }, (_, i) => { x *= 1 + 0.0016 * Math.sin(i / 7) * Math.cos(i / 23) + 0.0009 * Math.sin(i * 1.7) + 0.0001; return x; });
  const r = (v) => Math.round(v * 20) / 20;
  base.bars = walk.map((v, i) => { const c = r((last * v) / x), o = r((last * (walk[i - 1] || v * 0.999)) / x); return [end - (count - 1 - i) * step, o, r(Math.max(o, c) * 1.0006), r(Math.min(o, c) * 0.9994), c]; });
  const day = (t) => new Date((t + 19800) * 1000).toISOString().slice(0, 10);
  return Object.assign(base, { prev_close: range === "1D" ? r(base.bars[0][4] * 0.991) : null, from: day(base.bars[0][0]), day: day(end) });
}

// Groww, answered here: nothing leaves this machine. state.groww: { live_orders, orders }; what was asked is kept in state.sent.
function groww(b) {
  const g = state.groww, status = { connected: true, token_status: "active", token_masked: "tok…", live_orders: !!g.live_orders };
  if (b) state.sent.push(Object.assign({ to: "groww" }, b));
  const view = (l) => { const o = l.instrument.option_type; return { trading_symbol: o ? `RELIANCE26DEC${l.instrument.strike}${o}` : "RELIANCE", transaction_type: l.side.toUpperCase(), quantity: l.qty, units: o ? l.qty / 500 : l.qty, lot_size: o ? 500 : 1, product: b.product, order_type: b.order_type, price: b.order_type === "LIMIT" ? l.entry : null, segment: o ? "FNO" : "CASH" }; };
  if (b && b.action === "preview_basket") return { orders: b.legs.map(view), required_margin: {}, margin_summary: { sufficient: true, available_amount: 125000, required_amount: 15750, clear_cash: 125000, surplus: 109250 },
    // the stop as the desk works it out for one leg, and what keeps the order locked
    lock: g.lock || (b.stop ? [] : ["Set a stop loss first: a real trade needs one, and it waits at Groww."]), closes: false, stop_notes: [],
    stops: b.stop && b.legs.length === 1 ? b.legs.map((l) => { const d = (l.side === "buy" ? -1 : 1) * b.stop / l.qty; return { trading_symbol: view(l).trading_symbol, transaction_type: l.side === "buy" ? "SELL" : "BUY", quantity: l.qty, trigger: l.entry + d, limit: (l.entry + d) * (l.side === "buy" ? 0.9 : 1.1), target: b.target ? l.entry - d * b.target / b.stop : null }; }) : [] };
  if (b && b.action === "place_basket") g.orders = (g.orders || []).concat(b.legs.map((l, i) => Object.assign(view(l), { groww_order_id: `GMK${i + 1}`, order_status: "OPEN" })));
  return { status, margin: { clear_cash: 125000, equity_margin_details: { cnc_balance_available: 90000, mis_balance_available: 400000 }, fno_margin_details: { option_buy_balance_available: 125000, option_sell_balance_available: 110000 } }, orders: g.orders || [],
    positions: [], holdings: [], execution: b && b.action === "place_basket" ? { ok: true, placed_count: b.legs.length, total_count: b.legs.length, results: b.legs.map((l, i) => ({ ok: true, groww_order_id: `GMK${i + 1}` })) } : undefined };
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

// the desk's own answer with a part changed
function patch(req, res, body, change) {
  http.get({ host: desk.hostname, port: desk.port, path: req.url }, (r) => { const b = []; r.on("data", (c) => b.push(c)); r.on("end", () => send(res, r.statusCode, change(JSON.parse(Buffer.concat(b).toString())))); }).on("error", (e) => send(res, 502, { error: e.message }));
}

// The index simulator on live prices, with no broker: state.sim_live = { ms, by } moves the desk's practice price by up to
// `by` points every `ms` and sends the book on the stream the way the live desk does. Every figure is the desk's own.
// state.day_from: what the desk says the real moment is, for the days of the payoffs (the practice market has its own day).
const asLive = (v) => Object.assign(v, { live_mode: true, last_live_ts: ist(Date.now()) }, state.day_from ? { day_from: state.day_from, base_ts: "2026-12-21T10:01:00+05:30" } : {});
const lab = (payload) => new Promise((ok, no) => {
  const b = Buffer.from(JSON.stringify(payload));
  const r = http.request({ host: desk.hostname, port: desk.port, method: "POST", path: "/data/simlab", headers: { host: desk.host, origin: desk.origin, referer: desk.origin + "/", "content-type": "application/json", "content-length": b.length } },
    (x) => { const c = []; x.on("data", (d) => c.push(d)); x.on("end", () => ok(JSON.parse(Buffer.concat(c).toString()))); });
  r.on("error", no);
  r.end(b);
});
function stream(req, res) {
  let n = 0, busy = false;
  res.writeHead(200, { "Content-Type": "text/event-stream", "Cache-Control": "no-store" });
  res.write(": ok\n\n");
  const t = setInterval(async () => {
    if (busy || !state.sim_live) return;
    busy = true;
    const { by, base } = state.sim_live;
    const v = await lab({ action: "set_market", spot: Math.round((base + by * Math.sin(++n * 1.3)) * 100) / 100 }).catch(() => null);
    if (v && v.positions) res.write(`event: ticks\ndata: ${JSON.stringify({ simlab: asLive(v) })}\n\n`);
    busy = false;
  }, (state.sim_live && state.sim_live.ms) || 1000);
  req.on("close", () => clearInterval(t));
  res.on("close", () => clearInterval(t));
}

http.createServer(async (req, res) => {
  const url = new URL(req.url, "http://x");
  const body = await read(req);
  if (url.pathname === "/data/stream" && state.sim_live) return stream(req, res);
  if (url.pathname === "/__test") {
    if (req.method === "POST") { const p = JSON.parse(body.toString() || "{}"); if (p.reset) state = start(); delete p.reset; Object.assign(state, p); }
    return send(res, 200, state);
  }
  if (url.pathname === "/data/search") return send(res, 200, { results: state.results.filter((r) => url.searchParams.get("q").toUpperCase().split(/\s+/).every((t) => (r.name + " " + r.symbol).toUpperCase().includes(t))) });
  if (url.pathname === "/data/fno_stocks") return send(res, 200, { live: true, count: 1, stocks: [{ symbol: "RELIANCE", name: "RELIANCE INDUSTRIES LTD", lot_size: 500 }] });
  if (/^\/data\/stock_ch/.test(url.pathname)) state.asked.push(req.url);
  // state.groww.down: the main desk gives no answer. An order or a token sent from another index's page goes on to the real desk, which must turn it down
  if (url.pathname === "/data/groww" && state.groww && state.groww.down) return send(res, 502, { error: "the desk is not there" });
  const elsewhere = /desk_index=(?!nifty\b)\w/.test(req.headers.cookie || "") && url.searchParams.get("book") !== "stocks";
  if (url.pathname === "/data/groww" && state.groww && req.method === "POST" && elsewhere) { state.sent.push(Object.assign({ to: "elsewhere" }, JSON.parse(body.toString()))); return forward(req, res, body); }
  if (url.pathname === "/data/groww" && state.groww) return send(res, 200, groww(body.length ? JSON.parse(body.toString()) : null));
  if (url.pathname === "/data/stock_chart" && !state.routes[url.pathname]) return send(res, 200, graph(url.searchParams));
  if (url.pathname === "/data/quote") {
    const code = url.searchParams.get("code");
    if (!code.startsWith("SIM")) {
      state.reads += 1;
      if (state.fail) return send(res, 400, { error: state.fail });
      const q = state.quotes[code];
      if (!q) return send(res, 400, { error: "unknown instrument" });
      for (const k of ["ltp", "bid", "ask"]) if (q[k]) q[k] = Math.round((q[k] + state.step) * 100) / 100;
      const now = Date.now();
      return send(res, 200, Object.assign({ ws_code: code, ts: ist(now - state.old * 1000), now: ist(now), market_open: state.market_open, prices_open: state.market_open || state.prices_open, stream: state.stream }, q));
    }
  }
  if (req.method === "POST" && url.pathname === "/data/simlab") state.sent.push(JSON.parse(body.toString()));
  if (url.pathname === "/data/opening" && state.opening) {
    const b = body.length ? JSON.parse(body.toString()) : null;
    if (b) state.sent.push(b);
    if (!b || ["batch", "fetch", "rescore"].includes(b.action)) return send(res, 200, opening(b));
  }
  if (url.pathname === "/data/stock_picks" && state.picks) {
    if (req.method === "GET") { await new Promise((r) => setTimeout(r, state.picks_ms || 0)); return send(res, 200, picks()); }
    const b = JSON.parse(body.toString());
    state.sent.push(b);
    return send(res, 200, b.action === "trade" ? { title: `${b.ranking === "learned" ? "Learned picker" : "Picker"} · ${b.symbol}`, lots: 1, notes: [] } : { settings: b });
  }
  if (url.pathname === "/data/simlab" && req.method === "GET" && state.sim_live && !url.searchParams.get("book")) return patch(req, res, body, asLive);
  if (url.pathname === "/data/simlab" && req.method === "GET" && state.books) return patch(req, res, body, (v) => Object.assign(v, { outrights: books() }));
  if ((state.fail || []).includes(url.pathname)) return send(res, 502, { error: "not now" });
  if (url.pathname === "/data/upkeep/backup" && req.method === "POST" && state.routes[url.pathname]) {
    const b = JSON.parse(body.toString());
    state.sent.push(b);
    if (b.action === "key") return send(res, b.password === "right" ? 200 : 400, b.password === "right" ? { key: "ABCD-EFGH-JKLM-NPQR-STUV-WXYZ" } : { error: "That is not the desk's password." });
  }
  if (state.routes[url.pathname]) return send(res, 200, state.routes[url.pathname]);
  if (url.pathname.startsWith("/data") || url.pathname.startsWith("/auth")) return forward(req, res, body);
  const file = path.join(root, url.pathname === "/" ? "index.html" : path.normalize(url.pathname));
  if (!file.startsWith(root) || !fs.existsSync(file) || !fs.statSync(file).isFile()) return forward(req, res, body);
  send(res, 200, fs.readFileSync(file), TYPES[path.extname(file)]);
}).listen(port, "127.0.0.1", () => console.log("stand-in on", port));
