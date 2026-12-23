"use strict";

// Charts page: Nifty candles with the algo's indicators, drawn with TradingView Lightweight Charts
// (lightweight-charts.js, Apache 2.0). The server sends 1-minute bars (GET /data/chart, see
// optionselling/chart_data.py); candles of other lengths and every indicator are computed here, by the same
// rules as optionselling/indicators.py (Wilder RSI and ATR, EMA from the first bar, Supertrend 10/3,
// Bollinger 20/2, session VWAP from the typical price with equal weights: index bars carry no volume).
(function () {
  const byId = (id) => document.getElementById(id);
  const mainEl = byId("chart-main");
  if (!mainEl || !window.LightweightCharts) return;
  const LW = window.LightweightCharts;
  const app = byId("app");
  const STORE = "desk.charts.v1";
  const st = { tf: 5, days: 5, ema: true, vwap: true, st: false, bb: false, lower: "rsi", shadow: true, bt: "" };
  try { Object.assign(st, JSON.parse(localStorage.getItem(STORE) || "{}")); } catch (e) { /* ignore */ }
  const keep = () => { try { localStorage.setItem(STORE, JSON.stringify(st)); } catch (e) { /* ignore */ } };
  let data = null, timer = null, busy = false, offset = 19800, priceLines = [];
  // Another instrument (an option, a stock or an index from the search or the chain) instead of Nifty 50.
  let inst = null;
  const INTERVAL = { 1: "1minute", 5: "5minute", 15: "15minute", 60: "60minute", D: "1day" };

  // ---------------------------------------------------------------- indicators

  function ema(x, n) {
    const out = new Array(x.length).fill(null);
    const a = 2 / (n + 1);
    let y = null, seen = 0;
    for (let i = 0; i < x.length; i++) {
      if (x[i] === null) continue;
      y = y === null ? x[i] : y + a * (x[i] - y);
      seen += 1;
      if (seen >= n) out[i] = y;
    }
    return out;
  }
  function sma(x, n) {
    const out = new Array(x.length).fill(null);
    let s = 0;
    for (let i = 0; i < x.length; i++) {
      s += x[i];
      if (i >= n) s -= x[i - n];
      if (i >= n - 1) out[i] = s / n;
    }
    return out;
  }
  function wilder(x, n) {
    const out = new Array(x.length).fill(null);
    let start = x.findIndex((v) => v !== null);
    if (start < 0 || start + n > x.length) return out;
    let s = 0;
    for (let i = start; i < start + n; i++) s += x[i];
    let prev = s / n;
    out[start + n - 1] = prev;
    for (let i = start + n; i < x.length; i++) {
      if (x[i] !== null) prev = prev + (x[i] - prev) / n;
      out[i] = prev;
    }
    return out;
  }
  function rsi(c, n) {
    const up = c.map((v, i) => (i === 0 ? null : Math.max(v - c[i - 1], 0)));
    const dn = c.map((v, i) => (i === 0 ? null : Math.max(c[i - 1] - v, 0)));
    const g = wilder(up, n), l = wilder(dn, n);
    return g.map((gv, i) => (gv === null ? null : l[i] === 0 ? 100 : 100 - 100 / (1 + gv / l[i])));
  }
  function trueRange(b) {
    return b.map((x, i) => (i === 0 ? x.h - x.l
      : Math.max(x.h - x.l, Math.abs(x.h - b[i - 1].c), Math.abs(x.l - b[i - 1].c))));
  }
  function supertrend(b, n, mult) {
    const a = wilder(trueRange(b), n);
    const line = new Array(b.length).fill(null), dir = new Array(b.length).fill(null);
    let fu = null, fl = null;
    for (let i = 0; i < b.length; i++) {
      if (a[i] === null) continue;
      const hl2 = (b[i].h + b[i].l) / 2, up = hl2 + mult * a[i], lo = hl2 - mult * a[i];
      if (fu === null) { fu = up; fl = lo; dir[i] = 1; line[i] = fl; continue; }
      const c1 = b[i - 1].c;
      fu = up < fu || c1 > fu ? up : fu;
      fl = lo > fl || c1 < fl ? lo : fl;
      dir[i] = dir[i - 1] > 0 ? (b[i].c < fl ? -1 : 1) : (b[i].c > fu ? 1 : -1);
      line[i] = dir[i] > 0 ? fl : fu;
    }
    return { line, dir };
  }
  function bollinger(c, n, k) {
    const mid = sma(c, n), upper = [], lower = [];
    for (let i = 0; i < c.length; i++) {
      if (mid[i] === null) { upper.push(null); lower.push(null); continue; }
      let v = 0;
      for (let j = i - n + 1; j <= i; j++) v += (c[j] - mid[i]) ** 2;
      const sd = Math.sqrt(v / n);
      upper.push(mid[i] + k * sd); lower.push(mid[i] - k * sd);
    }
    return { mid, upper, lower };
  }
  function vwap(b) {
    const out = [];
    let day = null, s = 0, n = 0;
    for (const x of b) {
      if (x.day !== day) { day = x.day; s = 0; n = 0; }
      s += (x.h + x.l + x.c) / 3; n += 1;
      out.push(s / n);
    }
    return out;
  }
  function macd(c) {
    const f = ema(c, 12), s = ema(c, 26);
    const line = c.map((_, i) => (f[i] === null || s[i] === null ? null : f[i] - s[i]));
    const sig = ema(line, 9);
    return { line, sig, hist: line.map((v, i) => (v === null || sig[i] === null ? null : v - sig[i])) };
  }

  // ---------------------------------------------------------------- bars

  function toBars(raw) {
    return raw.map(([t, o, h, l, c]) => {
      const local = t + offset;
      return { t, local, day: Math.floor(local / 86400), m: Math.floor((local % 86400) / 60) - 555, o, h, l, c };
    });
  }
  function resample(b, tf) {
    if (tf === 1) return b.map((x) => ({ ...x, time: x.local }));
    const out = [];
    let cur = null, key = null;
    for (const x of b) {
      const k = tf === "D" ? x.day : x.day * 10000 + Math.floor(Math.max(x.m, 0) / tf);
      if (k !== key) {
        if (cur) out.push(cur);
        key = k;
        const start = tf === "D" ? x.day * 86400 : x.day * 86400 + (555 + Math.floor(Math.max(x.m, 0) / tf) * tf) * 60;
        cur = { time: start, day: x.day, o: x.o, h: x.h, l: x.l, c: x.c };
      } else {
        cur.h = Math.max(cur.h, x.h); cur.l = Math.min(cur.l, x.l); cur.c = x.c;
      }
    }
    if (cur) out.push(cur);
    return out;
  }

  // ---------------------------------------------------------------- drawing

  const css = (name, fallback) => getComputedStyle(document.documentElement).getPropertyValue(name).trim() || fallback;
  function theme() {
    return {
      layout: { background: { type: "solid", color: "transparent" }, textColor: css("--text-secondary", "#44475b"),
        fontFamily: getComputedStyle(document.body).fontFamily },
      grid: { vertLines: { color: css("--grid", "#eceef2") }, horzLines: { color: css("--grid", "#eceef2") } },
      rightPriceScale: { borderColor: css("--axis", "#d3d6de") },
      timeScale: { borderColor: css("--axis", "#d3d6de"), timeVisible: true, secondsVisible: false },
      crosshair: { mode: LW.CrosshairMode.Normal },
    };
  }
  const main = LW.createChart(mainEl, { autoSize: true, ...theme() });
  const lowerEl = byId("chart-lower");
  const lower = LW.createChart(lowerEl, { autoSize: true, ...theme() });
  const candles = main.addCandlestickSeries({ upColor: css("--good", "#00b386"), downColor: css("--critical", "#eb5b3c"),
    borderVisible: false, wickUpColor: css("--good", "#00b386"), wickDownColor: css("--critical", "#eb5b3c") });
  const lineOpts = (color, width) => ({ color, lineWidth: width || 1, priceLineVisible: false, lastValueVisible: false,
    crosshairMarkerVisible: false });
  const lines = {
    ema9: main.addLineSeries(lineOpts("#5367ff")), ema21: main.addLineSeries(lineOpts("#eb6834")),
    ema50: main.addLineSeries(lineOpts("#9b59b6")), vwap: main.addLineSeries(lineOpts("#c9a227", 2)),
    stUp: main.addLineSeries(lineOpts(css("--good", "#00b386"), 2)), stDn: main.addLineSeries(lineOpts(css("--critical", "#eb5b3c"), 2)),
    bbUp: main.addLineSeries(lineOpts("#8b8d99")), bbMid: main.addLineSeries(lineOpts("#b0b2bb")),
    bbLo: main.addLineSeries(lineOpts("#8b8d99")),
  };
  const low = {
    rsi: lower.addLineSeries(lineOpts("#5367ff", 2)),
    macd: lower.addLineSeries(lineOpts("#5367ff")), sig: lower.addLineSeries(lineOpts("#eb6834")),
    hist: lower.addHistogramSeries({ priceLineVisible: false, lastValueVisible: false }),
  };
  low.rsi.createPriceLine({ price: 70, color: "#8b8d99", lineWidth: 1, lineStyle: LW.LineStyle.Dashed, axisLabelVisible: true });
  low.rsi.createPriceLine({ price: 30, color: "#8b8d99", lineWidth: 1, lineStyle: LW.LineStyle.Dashed, axisLabelVisible: true });
  let syncing = false;
  const sync = (from, to) => from.timeScale().subscribeVisibleLogicalRangeChange((r) => {
    if (syncing || !r) return;
    syncing = true; to.timeScale().setVisibleLogicalRange(r); syncing = false;
  });
  sync(main, lower); sync(lower, main);

  const series = (bars, vals) => bars.map((b, i) => (vals[i] === null || vals[i] === undefined
    ? { time: b.time } : { time: b.time, value: vals[i] }));

  function draw(fit) {
    if (!data) return;
    const bars = resample(toBars(data.bars), st.tf);
    const c = bars.map((b) => b.c);
    candles.setData(bars.map((b) => ({ time: b.time, open: b.o, high: b.h, low: b.l, close: b.c })));
    const show = (s, on, vals) => s.setData(on ? series(bars, vals) : []);
    show(lines.ema9, st.ema, ema(c, 9)); show(lines.ema21, st.ema, ema(c, 21)); show(lines.ema50, st.ema, ema(c, 50));
    show(lines.vwap, st.vwap && st.tf !== "D", vwap(bars));
    const sp = supertrend(bars, 10, 3);
    show(lines.stUp, st.st, sp.line.map((v, i) => (sp.dir[i] > 0 ? v : null)));
    show(lines.stDn, st.st, sp.line.map((v, i) => (sp.dir[i] < 0 ? v : null)));
    const bb = bollinger(c, 20, 2);
    show(lines.bbUp, st.bb, bb.upper); show(lines.bbMid, st.bb, bb.mid); show(lines.bbLo, st.bb, bb.lower);
    if (st.lower === "rsi") {
      low.rsi.setData(series(bars, rsi(c, 14)));
      low.macd.setData([]); low.sig.setData([]); low.hist.setData([]);
    } else {
      const m = macd(c);
      low.rsi.setData([]);
      low.macd.setData(series(bars, m.line)); low.sig.setData(series(bars, m.sig));
      low.hist.setData(bars.map((b, i) => (m.hist[i] === null ? { time: b.time }
        : { time: b.time, value: m.hist[i], color: m.hist[i] >= 0 ? "rgba(0,179,134,0.5)" : "rgba(235,91,60,0.5)" })));
    }
    const snap = (t) => { const local = t + offset; const b = bars.findLast((x) => x.time <= local); return b ? b.time : null; };
    // the algo's paper trades (book in blue, shadow lighter) and the chosen rule's backtest trades (gold)
    const where = (kind, side) => (kind === "entry" ? (side > 0 ? "belowBar" : "aboveBar") : (side > 0 ? "aboveBar" : "belowBar"));
    const algo = (data.markers || []).filter((mk) => !mk.shadow || st.shadow).map((mk) => ({
      time: snap(mk.time), position: where(mk.kind, mk.side),
      color: mk.kind === "entry" ? (mk.shadow ? "#9aa5ff" : "#5367ff") : "#8b8d99",
      shape: mk.kind === "entry" ? (mk.side > 0 ? "arrowUp" : "arrowDown") : "circle",
      text: (mk.shadow ? "shadow · " : "") + mk.text,
    }));
    const tested = (data.backtest || []).flatMap((t) => [
      { time: snap(t.entry), position: where("entry", t.side), color: "#c9a227", shape: t.side > 0 ? "arrowUp" : "arrowDown",
        text: `test ${t.trade} ${Math.round(t.strike)} ${t.kind}` },
      { time: snap(t.exit), position: where("exit", t.side), color: "#c9a227", shape: "square",
        text: `test ${t.reason} ${t.net >= 0 ? "+" : ""}${Math.round(t.net)}` },
    ]);
    candles.setMarkers([...algo, ...tested].filter((mk) => mk.time !== null).sort((a, b) => a.time - b.time));
    // open trades: stop (it moves when it trails) and target, on Nifty
    priceLines.forEach((line) => candles.removePriceLine(line));
    priceLines = [];
    for (const lv of data.levels || []) {
      if (lv.shadow && !st.shadow) continue;
      const tag = (lv.shadow ? "shadow " : "") + lv.source;
      const line = (price, color, title) => priceLines.push(candles.createPriceLine({ price, color, lineWidth: 1,
        lineStyle: LW.LineStyle.Dashed, axisLabelVisible: true, title }));
      if (lv.stop) line(lv.stop, css("--critical", "#eb5b3c"), `${tag} ${lv.trailing ? "trail" : "stop"}`);
      if (lv.target) line(lv.target, css("--good", "#00b386"), `${tag} target`);
    }
    const last = bars[bars.length - 1];
    byId("chart-legend").textContent = last
      ? `${inst ? inst.name : `${IXN}`} · ${st.tf === "D" ? "daily" : st.tf + "-minute"} · last ${last.c.toLocaleString("en-IN", { maximumFractionDigits: 2 })}`
      : "No bars yet.";
    if (fit) { main.timeScale().fitContent(); lower.timeScale().fitContent(); }
  }

  async function load(fit) {
    if (busy) return;
    busy = true;
    const pill = byId("chart-status");
    try {
      if (inst) { await loadInstrument(fit); return; }
      if (onStocks()) return;   // waiting for a stock to be picked
      const rule = st.bt ? `&rule=${encodeURIComponent(st.bt)}` : "";
      const res = await fetch(`/data/chart?days=${Math.min(st.days, 20)}${rule}`, { cache: "no-store" });
      const body = await res.json();
      if (res.status === 401 && body.login) { window.location.href = "/login"; return; }
      if (!res.ok || body.error) throw new Error(body.error || res.statusText);
      data = body;
      offset = Number(body.tz_offset_seconds || 19800);
      byId("chart-groww").href = body.links.groww;
      byId("chart-tv").href = body.links.tradingview;
      const pick = byId("chart-bt");
      const names = body.backtest_rules || [];
      if (pick.options.length !== names.length + 1) {
        pick.innerHTML = '<option value="">None</option>' + names.map((n) => `<option value="${n}">${n}</option>`).join("");
      }
      if (st.bt && !names.includes(st.bt)) st.bt = "";
      pick.value = st.bt;
      const btNote = st.bt ? `Gold: ${st.bt}'s backtest trades (lab run ${String(body.backtest_built || "").slice(0, 10)}).` : "";
      byId("chart-note").textContent = [body.note || "", btNote].filter(Boolean).join(" ");
      pill.textContent = body.bars.length ? `Source: ${body.source}` : "No data";
      draw(fit);
    } catch (e) {
      pill.textContent = "Error";
      byId("chart-note").textContent = String(e.message || e);
    } finally {
      busy = false;
    }
  }

  // ---------------------------------------------------------------- another instrument

  const DK = window.DESK || {};
  const GROWW_NIFTY = "https://groww.in/charts/indices/" + (DK.groww || "nifty");
  const TV_INDEX = String(DK.tradingview || "NSE:NIFTY").replace(":", "%3A");
  function growwLink(spec) {
    if (spec.kind === "option" && /NIFTY/i.test(spec.underlying || spec.name || "") && !/BANK|FIN|MID/i.test(spec.underlying || spec.name || "")) {
      return "https://groww.in/options/nifty";
    }
    if (spec.kind === "index") return GROWW_NIFTY;
    return "https://groww.in/search?q=" + encodeURIComponent(spec.symbol || spec.name || "");
  }
  function tvLink(spec) {
    const sym = String(spec.symbol || "").replace(/[^A-Za-z0-9_&-]/g, "");
    return spec.kind === "stock" && sym ? `https://www.tradingview.com/chart/?symbol=NSE%3A${encodeURIComponent(sym)}`
      : `https://www.tradingview.com/chart/?symbol=${TV_INDEX}`;
  }
  function isNiftyOptionSpec(spec) {
    return spec && spec.kind === "option" && spec.expiry && spec.strike !== null && spec.option_type &&
      (!window.deskTrade || window.deskTrade.isNiftyOption(spec));
  }

  function drawHead() {
    const bar = byId("chart-inst-bar"), stock = isStockSpec(inst);
    byId("chart-title").textContent = inst ? inst.name : onStocks() ? "Pick a stock" : `${IXN}`;
    byId("chart-sub").hidden = !!inst;
    bar.hidden = !inst;
    byId("chart-back").hidden = onStocks();
    byId("chart-chain").hidden = !stock;
    // Algo overlays belong to the Nifty chart only.
    byId("chart-bt").closest(".inp").hidden = !!inst;
    byId("chart-shadow").closest(".inp").hidden = !!inst;
    if (!inst) {
      byId("chart-groww").href = GROWW_NIFTY;
      return;
    }
    const tradable = isNiftyOptionSpec(inst) || (stock && !!inst.inst);
    byId("chart-buy").hidden = !tradable;
    byId("chart-sell").hidden = !tradable;
    byId("chart-inst-note").textContent = tradable
      ? stock ? "Buy or Sell opens the order gateway, for the simulator or Groww."
      : "Buy or Sell opens the order gateway: the desk's verdict, a suggested stop and target, then the simulator or Groww."
      : `The simulator and the order gateway trade ${(window.deskTrade && window.deskTrade.desk && window.deskTrade.desk.label) || "Nifty"} options on this desk; for this one the chart and the Groww link are here.`;
    byId("chart-groww").href = growwLink(inst);
    byId("chart-tv").href = tvLink(inst);
  }

  async function loadInstrument(fit) {
    const pill = byId("chart-status");
    const q = new URLSearchParams();
    if (inst.code) q.set("code", inst.code);
    if (inst.expiry) q.set("expiry", inst.expiry);
    if (inst.strike !== null && inst.strike !== undefined) q.set("strike", String(inst.strike));
    if (inst.option_type) q.set("option_type", inst.option_type);
    q.set("name", inst.name || "");
    q.set("days", String(st.days));
    q.set("interval", INTERVAL[st.tf] || "5minute");
    const res = await fetch(`/data/instrument_chart?${q}`, { cache: "no-store" });
    const body = await res.json();
    if (res.status === 401 && body.login) { window.location.href = "/login"; return; }
    if (!res.ok || body.error) throw new Error(body.error || res.statusText);
    data = { bars: body.bars || [], markers: [], levels: [], backtest: [] };
    offset = Number(body.tz_offset_seconds || 19800);
    byId("chart-note").textContent = body.note || "";
    pill.textContent = data.bars.length ? `Source: ${body.source || "broker"}` : "No data";
    draw(fit);
  }

  // The desk's own index under any of its names (its chart is the main chart, not another instrument).
  const OWN_INDEX = {
    nifty: /^NIFTY( 50)?$/i, banknifty: /^(BANKNIFTY|NIFTY BANK|BANK NIFTY)$/i, sensex: /^(S&P )?(BSE )?SENSEX$/i,
    finnifty: /^(FINNIFTY|NIFTY FIN SERVICE|NIFTY FINANCIAL SERVICES|FIN NIFTY)$/i,
    midcpnifty: /^(MIDCPNIFTY|NIFTY MID SELECT|NIFTY MIDCAP SELECT|MIDCAP SELECT)$/i,
    niftynxt50: /^(NIFTYNXT50|NIFTY NEXT 50|NEXT 50)$/i,
  };
  function isOwnIndex(name) {
    return (OWN_INDEX[DK.key || "nifty"] || OWN_INDEX.nifty).test(String(name).trim());
  }

  function openInstrument(spec) {
    if (!spec || (spec.kind === "index" && isOwnIndex(spec.name || spec.symbol || ""))) {
      inst = null;
    } else {
      inst = Object.assign({}, spec);
    }
    data = null;
    if (isStockSpec(inst) && inst.kind === "stock") { try { localStorage.setItem(LAST, window.deskTrade.stockName({ symbol: inst.symbol, name: inst.name })); } catch (e) { /* private mode */ } }
    if (inst && st.tf === 1 && st.days > 5) st.days = 5;
    syncControls();
    drawHead();
    candles.setData([]);
    load(true);
  }
  window.deskCharts = { open: openInstrument };

  // Each side of the desk keeps its own chart: F&O the index or an option on it, Stocks the stock you last looked at.
  function onStocks() { return app.dataset.area === "stocks"; }
  function isStockSpec(spec) { return !!(spec && window.deskTrade && window.deskTrade.stockSide(spec)); }
  const LAST = "desk.charts.stock";
  async function pickStock(symbol) {
    const sym = String(symbol || "").trim().toUpperCase();
    if (!sym) return;
    try {
      const v = await window.deskApp.getJson("/data/search?q=" + encodeURIComponent(sym));
      const hit = (v.results || []).find((r) => window.deskTrade.instrumentKind(r) === "stock" && window.deskTrade.stockName(r) === sym);
      if (!hit) throw new Error(`The broker's list has no stock called ${sym}.`);
      if (onStocks() && app.dataset.current === "charts") window.deskTrade.openChart(hit);
    } catch (e) {
      byId("chart-note").textContent = e.message;
      byId("chart-status").textContent = "No data";
    }
  }
  function sideChart() {
    if (app.dataset.current !== "charts") return;
    if (!onStocks()) { if (isStockSpec(inst)) openInstrument(null); else drawHead(); return; }
    if (isStockSpec(inst)) return;
    let last = null;
    try { last = localStorage.getItem(LAST) || (JSON.parse(localStorage.getItem("desk.stocks.recent") || "[]")[0]); } catch (e) { /* private mode */ }
    inst = null;
    data = { bars: [], markers: [], levels: [], backtest: [] };
    drawHead();
    draw(true);
    byId("chart-legend").textContent = "";
    byId("chart-status").textContent = last ? "Loading" : "No stock yet";
    byId("chart-note").textContent = last ? "" : "Type a stock above to see its chart.";
    if (last) pickStock(last);
  }
  document.addEventListener("desk-area", sideChart);
  byId("chart-pick").addEventListener("change", (e) => { pickStock(e.target.value); e.target.value = ""; });
  byId("chart-chain").addEventListener("click", () => {
    if (inst) window.deskStocks.show({ symbol: window.deskTrade.stockName({ underlying: inst.underlying, symbol: inst.symbol, name: inst.name }), what: "chain", expiry: inst.expiry || undefined });
  });

  byId("chart-back").addEventListener("click", () => openInstrument(null));
  const trade = (side) => {
    if (!inst || !window.deskTrade) return;
    if (isStockSpec(inst)) { window.deskTrade.openOutright(inst.inst, side === "direct" ? "buy" : "sell"); return; }
    const kind = String(inst.option_type).toUpperCase() === "CE" ? "U" : "L";
    window.deskTrade.openGateway({ title: `${side === "direct" ? "Buy" : "Sell"} ${inst.name}`, source: "chart",
      legs: [{ kind, side, strike: Number(inst.strike), expiry: inst.expiry, units: 1, entry: 0, entry_iv: null }] });
  };
  byId("chart-buy").addEventListener("click", () => trade("direct"));
  byId("chart-sell").addEventListener("click", () => trade("inverse"));

  // ---------------------------------------------------------------- controls

  const press = (groupId, attr, value) => byId(groupId).querySelectorAll("button").forEach((b) =>
    b.setAttribute("aria-pressed", String(b.dataset[attr] === String(value))));
  function syncControls() {
    press("chart-tf", "tf", st.tf); press("chart-lower-pick", "lower", st.lower);
    byId("chart-days").value = String(st.days);
    for (const k of ["ema", "vwap", "st", "bb", "shadow"]) byId(`chart-${k}`).checked = !!st[k];
  }
  byId("chart-tf").addEventListener("click", (e) => {
    const b = e.target.closest("button"); if (!b) return;
    st.tf = b.dataset.tf === "D" ? "D" : Number(b.dataset.tf); keep(); syncControls(); draw(true);
  });
  byId("chart-lower-pick").addEventListener("click", (e) => {
    const b = e.target.closest("button"); if (!b) return;
    st.lower = b.dataset.lower; keep(); syncControls(); draw(false);
  });
  byId("chart-days").addEventListener("change", (e) => { st.days = Number(e.target.value); keep(); load(true); });
  for (const k of ["ema", "vwap", "st", "bb", "shadow"]) {
    byId(`chart-${k}`).addEventListener("change", (e) => { st[k] = e.target.checked; keep(); draw(false); });
  }
  byId("chart-bt").addEventListener("change", (e) => { st.bt = e.target.value; keep(); load(false); });
  syncControls();
  drawHead();

  // the chart is drawn on a canvas, so its colours are set again when light changes to dark
  document.addEventListener("desk-theme", () => {
    const t = theme(), up = css("--good", "#00b386"), down = css("--critical", "#eb5b3c");
    main.applyOptions(t);
    lower.applyOptions(t);
    candles.applyOptions({ upColor: up, downColor: down, wickUpColor: up, wickDownColor: down });
    lines.stUp.applyOptions({ color: up });
    lines.stDn.applyOptions({ color: down });
    if (data) draw(false);
  });

  function onPage() { return app.dataset.current === "charts" && !document.hidden; }
  function schedule() {
    clearTimeout(timer);
    timer = setTimeout(async () => { if (onPage()) await load(false); schedule(); }, 60000);
  }
  new MutationObserver(() => { if (onPage()) { sideChart(); load(!data); schedule(); } })
    .observe(app, { attributes: true, attributeFilter: ["data-current"] });
  document.addEventListener("visibilitychange", () => { if (onPage()) load(false); });
  if (onPage()) { sideChart(); load(true); schedule(); }
})();
