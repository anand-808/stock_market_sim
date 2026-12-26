"use strict";

// The Stocks side's own pages of one stock. The Option chain page is a list of the F&O stocks; a stock tapped there, on
// Option trades, Breakouts, Today or in the search opens its page: the price and a graph from a day to all the broker
// has, and its option chain, in the index chain's layout (app.js priceChain). Nothing is read for a stock until it is
// opened. The back button, the browser's own and a phone's swipe all go one step back, to the same place in the list.
// B and S open the order box (trade.js). Also the waiting orders of the Stocks simulator (GTT), at the end.
(function () {
  const byId = (id) => document.getElementById(id);
  const isNum = (v) => typeof v === "number" && Number.isFinite(v);
  const sc = { stocks: [], live: false, loadedList: false, why: "" };

  function app() { return window.deskApp; }
  function el(tag, cls, text) {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined && text !== null) e.textContent = text;
    return e;
  }
  function btn(cls, text, fn) { const b = el("button", cls, text); b.type = "button"; b.addEventListener("click", fn); return b; }
  function num(v, d = 2) {
    if (!isNum(v)) return "–";
    return v.toLocaleString("en-IN", { minimumFractionDigits: d, maximumFractionDigits: d });
  }
  function niceDate(iso) {
    const d = new Date(iso + "T00:00:00");
    return isNaN(d) ? iso : d.toLocaleDateString("en-IN", { day: "numeric", month: "short", year: "numeric" });
  }
  const keepLocal = (k, v) => { try { if (v === undefined) return localStorage.getItem(k); localStorage.setItem(k, v); } catch (e) { /* private mode */ } return null; };

  // ---- the list of stocks (the Option chain page)

  async function loadStocks() {
    if (sc.loadedList) return;
    sc.loadedList = true;
    try {
      const res = await app().getJson("/data/fno_stocks");
      sc.stocks = res.stocks || [];
      sc.live = !!res.live;
      sc.why = res.needs_token ? "The INDstocks token has expired. Save today's in Settings." : res.live ? "" : "The list of stocks needs INDstocks connected in Settings. You can still type a stock and use simulated prices.";
      byId("sc-stocks").replaceChildren(...sc.stocks.map((s) => { const o = el("option"); o.value = s.symbol; o.label = s.name || s.symbol; return o; }));
      if (!sc.live) sc.loadedList = false;   // asked again the next time, in case it is connected by then
    } catch (e) {
      sc.loadedList = false;
      sc.why = e.message;
    }
  }
  const RECENT = "desk.stocks.recent";
  const recent = () => { try { return JSON.parse(keepLocal(RECENT) || "[]").filter((x) => typeof x === "string").slice(0, 8); } catch (e) { return []; } };
  const seen = (symbol) => keepLocal(RECENT, JSON.stringify([symbol, ...recent().filter((x) => x !== symbol)].slice(0, 8)));

  function drawList() {
    const typed = byId("sc-symbol").value.trim().toUpperCase(), box = byId("sc-list");
    const of = new Map(sc.stocks.map((s) => [s.symbol, s]));
    const row = (symbol) => {
      const s = of.get(symbol) || {}, b = btn("sc-row", "", () => open({ symbol, what: "chain" }));
      const name = el("span", "sc-name");
      name.append(el("b", "", symbol), el("span", "note", s.name && s.name !== symbol ? s.name : ""));
      b.append(name, el("span", "note", isNum(s.lot_size) ? `Lot ${num(s.lot_size, 0)}` : ""), el("span", "chev"));
      return b;
    };
    const parts = [];
    if (typed) {
      const hits = sc.stocks.filter((s) => s.symbol.startsWith(typed)).concat(sc.stocks.filter((s) => !s.symbol.startsWith(typed) && `${s.symbol} ${s.name || ""}`.toUpperCase().includes(typed)));
      parts.push(...hits.slice(0, 60).map((s) => row(s.symbol)));
      if (!hits.length && sc.live) parts.push(el("div", "note", `No F&O stock matches ${typed}.`));
      else if (!hits.length && /^[A-Z0-9&_-]{1,30}$/.test(typed)) parts.push(row(typed));
    } else {
      const last = recent();
      if (last.length) parts.push(el("div", "eyebrow", "You looked at"), ...last.map(row));
      if (sc.stocks.length) parts.push(el("div", "eyebrow", `All ${sc.stocks.length} F&O stocks`), ...sc.stocks.map((s) => row(s.symbol)));
    }
    byId("sc-note").textContent = sc.why || "Tap a stock for its option chain. A chain loads only when you open it.";
    box.replaceChildren(...parts);
  }

  // ---- one stock's page

  const page = byId("stk-page");
  // the steps taken since the page the first stock was opened from: [{symbol, name, inst, what, contract, expiry}]
  const steps = [];
  let from = null;            // {page, side, y}: where the first one was opened
  const top = () => steps[steps.length - 1];
  const here = () => byId("app").dataset.current === "stock";
  const sameView = (a, b) => a && b && a.symbol === b.symbol && a.what === b.what && (a.contract || {}).ws_code === (b.contract || {}).ws_code;

  // order: {symbol, what: "chain" | "graph", name, inst (the share, from the search), contract (an option on it), expiry}
  function open(order) {
    const e = Object.assign({ what: "graph" }, order);
    e.symbol = String(e.symbol || "").toUpperCase();
    if (!e.symbol) return;
    if (here() && sameView(e, top())) return;
    if (here() && sameView(e, steps[steps.length - 2])) { back(); return; }   // the one before this: go back to it, not round
    if (!here()) {
      steps.length = 0;
      from = { page: byId("app").dataset.current || "stockchain", side: byId("app").dataset.area, y: window.scrollY };
    }
    steps.push(e);
    seen(e.symbol);
    try { history.pushState({ stock: steps.length }, ""); } catch (x) { /* no history: the button still works */ }
    if (!here()) window.deskShowPage("stock", { from: from.page });
    draw();
    window.scrollTo(0, 0);
  }
  function back() {
    if ((history.state || {}).stock === steps.length) history.back();   // popstate does the rest
    else stepTo(steps.length - 1);
  }
  function stepTo(n) {
    if (!here() || n >= steps.length) return;
    steps.length = Math.max(0, n);
    if (steps.length) { draw(); window.scrollTo(0, 0); return; }
    stop();
    const f = from || { page: "stockchain", side: "stocks", y: 0 };
    if (window.deskSetArea) window.deskSetArea(f.side);
    window.deskShowPage(f.page, { keepScroll: true });
    window.scrollTo(0, f.y);
    requestAnimationFrame(() => { if (!here()) window.scrollTo(0, f.y); });
  }
  window.addEventListener("popstate", (e) => stepTo((e.state || {}).stock || 0));
  // left by the menu: the steps are over
  new MutationObserver(() => { if (!here() && steps.length) { steps.length = 0; stop(); } }).observe(byId("app"), { attributes: true, attributeFilter: ["data-current"] });

  const RANGES = [["1D", "today"], ["1W", "past week"], ["1M", "past month"], ["3M", "past 3 months"], ["6M", "past 6 months"], ["1Y", "past year"], ["ALL", ""]];
  const sp = { range: "1D", candles: keepLocal("desk.stock.candles") === "1", data: null, price: null, quoteTs: null, quoteTimer: null, dataTimer: null, seq: 0, chart: null, facts: 0 };
  const pageName = (p) => { const b = document.querySelector(`.nav-item[data-go="${p}"] > span`); return b ? b.firstChild.textContent.trim() : "Back"; };

  function frame() {
    page.innerHTML = `<section class="card stk">
      <button type="button" class="link stk-back" id="stk-back"></button>
      <div class="stk-head"><div class="stk-id"><div class="eyebrow" id="stk-sym"></div><div class="h2" id="stk-name" role="heading" aria-level="2"></div>
          <div class="stk-price" id="stk-price" aria-live="off"></div><div class="stk-move" id="stk-move-line"></div></div>
        <button type="button" class="stk-pill" id="stk-pill"></button></div>
      <div id="stk-graph-pane">
        <div class="stk-graph" id="stk-graph"></div>
        <div class="stk-none" id="stk-none" hidden></div>
        <div class="stk-ranges" id="stk-ranges" role="tablist" aria-label="Graph over"></div>
        <div class="note" id="stk-graph-note"></div>
        <div class="stk-facts" id="stk-facts"></div>
      </div>
      <div id="stk-chain-pane">
        <div class="tabs-scroll chain-expiries"><div class="seg" id="stk-expiries" role="tablist" aria-label="Expiry"></div></div>
        <div class="bk-over"><div class="stk-status" id="sc-status"></div>
          <button type="button" class="bk-switch" id="sc-basket-on" aria-pressed="false" hidden><svg class="ico" viewBox="0 0 24 24" aria-hidden="true"><path d="M4 9h16l-1.6 10H5.6z"/><path d="M8 9l3-5M16 9l-3-5M9.5 13v3M14.5 13v3"/></svg><span>Basket</span><i></i></button></div>
        <div class="sc-controls" id="sc-sim" hidden>
          <label class="inp"><span>Stock price</span><input id="sc-spot" type="number" step="any" min="0"></label>
          <label class="inp"><span>IV %</span><input id="sc-iv" type="number" step="any" min="5" max="300" value="30"></label>
          <button type="button" id="sc-go">Show simulated prices</button></div>
        <div class="bk-grid">
          <div class="table-wrap chain-wrap" id="sc-wrap" hidden><table id="sc-table" class="num"></table></div>
          <aside class="bk-panel" aria-label="Basket" hidden></aside>
        </div>
        <div class="note" id="stk-chain-note"></div>
        <div class="btns" id="stk-chain-more"></div>
      </div>
      <div class="stk-foot" id="stk-foot"></div></section>`;
    byId("stk-back").addEventListener("click", back);
    byId("stk-pill").addEventListener("click", () => { const e = top(); open(e.what === "chain" ? { symbol: e.symbol, name: e.name, inst: e.inst, what: "graph" } : { symbol: e.symbol, name: e.name, inst: e.inst, what: "chain", expiry: e.contract ? e.contract.expiry : undefined }); });
    byId("sc-go").addEventListener("click", () => { ch.mode = "sim"; loadChain(); });
    for (const id of ["sc-spot", "sc-iv"]) byId(id).addEventListener("keydown", (e) => { if (e.key === "Enter") byId("sc-go").click(); });
    byId("stk-expiries").addEventListener("click", (e) => { const b = e.target.closest("[data-exp]"); if (b) chooseExpiry(b.dataset.exp); });
    byId("stk-ranges").addEventListener("click", (e) => {
      const b = e.target.closest("button");
      if (!b) return;
      if (b.dataset.candles) { sp.candles = !sp.candles; keepLocal("desk.stock.candles", sp.candles ? "1" : "0"); drawRanges(); plot(true); return; }
      sp.range = b.dataset.range;
      drawRanges();
      loadGraph();
    });
  }

  const CHAIN_ICON = '<svg class="ico" viewBox="0 0 24 24" aria-hidden="true"><path d="M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1"/><path d="M14 10a4 4 0 0 0-5.7 0l-3 3A4 4 0 0 0 11 18.7l1-1"/></svg>';
  const GRAPH_ICON = '<svg class="ico" viewBox="0 0 24 24" aria-hidden="true"><path d="M3 17l5-6 4 4 8-9"/></svg>';
  const contractName = (c) => `${niceDate(String(c.expiry).slice(0, 10)).replace(/ \d{4}$/, "")} ${num(Number(c.strike), Number(c.strike) % 1 ? 2 : 0)} ${String(c.option_type).toUpperCase()}`;

  function draw() {
    const e = top(), prev = steps[steps.length - 2];
    stop();
    sp.data = null;
    sp.price = null;
    sp.seq += 1;
    byId("page-title").textContent = e.symbol;
    document.title = `${e.symbol} · Option Desk`;
    byId("stk-back").textContent = `‹ ${prev ? (prev.symbol === e.symbol ? (prev.what === "chain" ? "Option chain" : prev.contract ? contractName(prev.contract) : "Graph") : prev.symbol) : pageName(from.page)}`;
    byId("stk-sym").textContent = e.contract ? `${e.symbol}, option` : `${e.symbol} · NSE`;
    drawName();
    byId("stk-graph-pane").hidden = e.what !== "graph";
    byId("stk-chain-pane").hidden = e.what !== "chain";
    const pill = byId("stk-pill");
    pill.innerHTML = e.what === "chain" ? `${GRAPH_ICON}<span>Graph</span>` : `${CHAIN_ICON}<span>Chain</span>`;
    pill.setAttribute("aria-label", e.what === "chain" ? `Graph of ${e.symbol}` : `Option chain of ${e.symbol}`);
    pill.hidden = e.options === false;
    drawFoot();
    drawPrice();
    if (e.what === "graph") {
      if (e.contract && !["1D", "1W", "1M", "3M"].includes(sp.range)) sp.range = "1M";
      drawRanges();
      loadGraph();
      loadFacts();
    } else {
      Object.assign(ch, { view: null, expiry: e.expiry || null, more: false, failed: "" });
      ch.mode = e.sim ? "sim" : "live";
      byId("sc-spot").value = e.sim ? e.sim.spot : "";
      byId("sc-iv").value = e.sim ? e.sim.iv : "30";
      byId("sc-sim").hidden = !e.sim;
      byId("sc-wrap").hidden = true;
      window.deskBasket.hide("stock");
      byId("stk-expiries").replaceChildren();
      byId("stk-chain-note").textContent = "";
      byId("stk-chain-more").replaceChildren();
      loadChain();
      loadGraph();   // the day's change beside the price
    }
    sp.quoteTimer = setInterval(() => { if (!document.hidden) quote(); }, 5000);
    sp.dataTimer = setInterval(() => {
      if (document.hidden) return;
      if (top().what === "chain") { if (ch.view) loadChain(true); } else if (sp.range === "1D") loadGraph(true);
    }, 20000);
    quote();
  }
  function stop() {
    clearInterval(sp.quoteTimer);
    clearInterval(sp.dataTimer);
  }
  function drawName() {
    const e = top();
    byId("stk-name").textContent = e.contract ? contractName(e.contract) : String(e.name || e.symbol).replace(/\s+(LTD|LIMITED)\.?$/i, "");
  }

  function drawFoot() {
    const e = top(), foot = byId("stk-foot"), what = e.contract ? "this option" : "shares";
    foot.hidden = e.what !== "graph";
    const go = (side) => {
      const inst = e.contract || e.inst;
      if (!inst) { app().setNotice(`${e.symbol} can't be traded from here now: the broker's list is not loaded. Connect INDstocks in Settings.`); return; }
      window.deskTrade.openOutright(inst, side);
    };
    const sell = btn("act-sell-btn", "Sell", () => go("sell")), buy = btn("act-buy-btn", "Buy", () => go("buy"));
    sell.setAttribute("aria-label", `Sell ${what}`);
    buy.setAttribute("aria-label", `Buy ${what}`);
    foot.replaceChildren(sell, buy);
  }

  // the price, read every 5 seconds, and its move over the graph's range
  async function quote() {
    const e = top(), code = e && ((e.contract || e.inst || {}).ws_code), mine = sp.seq;
    if (!code) return;
    try {
      const q = await app().getJson(`/data/quote?code=${encodeURIComponent(code)}&book=stocks`);
      if (mine !== sp.seq) return;
      const px = [q.ltp, q.last_price, q.close].map(Number).find((x) => x > 0);
      if (!px) return;
      sp.price = px;
      sp.open = q.market_open;
      sp.moving = q.prices_open === true;
      drawPrice();
      live();
    } catch (err) { /* the last price stays; the graph says what is wrong */ }
  }
  function drawPrice(hover) {
    const bars = (sp.data && sp.data.bars) || [], e = top();
    const last = isNum(sp.price) ? sp.price : bars.length ? bars[bars.length - 1][4] : ch.view && e && e.what === "chain" ? ch.view.spot : null;
    byId("stk-price").textContent = isNum(hover ? hover.value : last) ? `₹${num(hover ? hover.value : last)}` : "–";
    const line = byId("stk-move-line");
    if (hover) { line.textContent = hover.when; line.className = "stk-move muted"; return; }
    const range = sp.data ? sp.data.range : null;
    const base = !sp.data ? null : range === "1D" && isNum(sp.data.prev_close) ? sp.data.prev_close : bars.length ? bars[0][4] : null;
    if (!isNum(base) || !isNum(last)) { line.textContent = ""; return; }
    const d = last - base, word = range === "ALL" ? `since ${niceDate(sp.data.from)}` : range === "1D" && sp.data.day !== istDay() ? `on ${niceDate(sp.data.day)}` : RANGES.find((r) => r[0] === range)[1];
    line.className = `stk-move ${d > 0 ? "pos" : d < 0 ? "neg" : ""}`;
    line.replaceChildren(`${d > 0 ? "+" : d < 0 ? "−" : ""}${num(Math.abs(d))} (${num(Math.abs(d / base) * 100)}%) `, el("span", "muted", word));
  }
  const istDay = () => new Date(Date.now() + 330 * 60000).toISOString().slice(0, 10);

  // ---- the graph

  function drawRanges() {
    const e = top(), list = e.contract ? RANGES.slice(0, 4) : RANGES;
    byId("stk-ranges").innerHTML = list.map(([k, w]) => `<button type="button" role="tab" data-range="${k}" aria-selected="${k === sp.range}" aria-label="${w || "All the broker has"}">${k === "ALL" ? "All" : k}</button>`).join("")
      + `<button type="button" class="stk-candles" data-candles="1" aria-pressed="${sp.candles}" aria-label="${sp.candles ? "Show a line" : "Show candles"}"><svg class="ico" viewBox="0 0 24 24" aria-hidden="true"><path d="M7 4v3M7 17v3M17 4v2M17 15v5"/><rect x="4.5" y="7" width="5" height="10" rx="1"/><rect x="14.5" y="6" width="5" height="9" rx="1"/></svg></button>`;
  }

  async function loadGraph(quiet) {
    const e = top(), mine = sp.seq, range = e.what === "chain" ? "1D" : sp.range;
    if (!quiet) sp.data = null;
    const q = new URLSearchParams({ range });
    if (e.contract) { q.set("code", e.contract.rest_code || e.contract.ws_code || ""); q.set("name", e.contract.name || ""); } else {
      q.set("symbol", e.symbol);
      if (e.inst && (e.inst.rest_code || e.inst.ws_code)) q.set("code", e.inst.rest_code || e.inst.ws_code);
      if (e.name) q.set("name", e.name);
    }
    if (!quiet && e.what === "graph") { say("Loading…"); byId("stk-graph-note").textContent = ""; }
    let v;
    try { v = await app().getJson(`/data/stock_chart?${q}`); } catch (err) { v = { bars: [], range, note: err.message, failed: true }; }
    if (mine !== sp.seq || range !== (e.what === "chain" ? "1D" : sp.range)) return;
    if (quiet && !v.bars.length && sp.data && sp.data.bars.length) return;   // a refresh that failed leaves the graph as it is
    if (v.connected !== undefined) sc.live = v.connected;
    if (!e.contract) {
      if (v.instrument && !e.inst) { e.inst = v.instrument; quote(); }
      if (v.name && v.name !== v.symbol) { e.name = v.name; drawName(); }
      if (v.has_options) e.lot = v.lot_size;
      else if (v.connected) { e.options = false; byId("stk-pill").hidden = e.what === "graph"; }
    }
    sp.data = v;
    drawPrice();
    if (e.what !== "graph") return;
    say(v.bars.length ? "" : v.note || "No prices in this time.");
    byId("stk-graph-note").textContent = !v.bars.length ? "" : range === "ALL" ? `INDstocks has prices from ${niceDate(v.from)}.` : e.options === false ? "No options trade on this stock." : "";
    plot(!quiet);
    drawFacts();
  }
  function say(text) {
    const none = byId("stk-none");
    none.hidden = !text;
    none.textContent = text;
    byId("stk-graph").classList.toggle("off", !!text);
  }

  const css = (k) => getComputedStyle(document.documentElement).getPropertyValue(k).trim();
  function makeChart() {
    const LW = window.LightweightCharts;
    const chart = LW.createChart(byId("stk-graph"), { autoSize: true, handleScroll: false, handleScale: false });
    const line = chart.addLineSeries({ lineWidth: 2, lastValueVisible: false, priceLineVisible: false });
    const candles = chart.addCandlestickSeries({ borderVisible: false, lastValueVisible: false, priceLineVisible: false });
    chart.subscribeCrosshairMove((p) => {
      if (!p || !p.time || !p.point || !sp.data) { drawPrice(); return; }
      const x = p.seriesData.get(sp.candles ? candles : line);
      if (!x) return;
      const t = new Date(p.time * 1000), long = !["1D", "1W", "1M"].includes(sp.data.range);
      const day = t.toLocaleDateString("en-IN", { day: "numeric", month: "short", year: long ? "numeric" : undefined, timeZone: "UTC" });
      const at = t.toLocaleTimeString("en-IN", { hour: "numeric", minute: "2-digit", timeZone: "UTC" }).toUpperCase();
      drawPrice({ value: x.value === undefined ? x.close : x.value, when: long ? day : sp.data.range === "1D" ? at : `${day}, ${at}` });
    });
    sp.chart = { LW, chart, line, candles, base: null };
    paint();
  }
  // the graph is drawn on a canvas, so its colours are set again when light changes to dark
  function paint() {
    if (!sp.chart) return;
    const { chart, candles } = sp.chart, wide = window.matchMedia("(min-width: 960px)").matches;
    chart.applyOptions({ layout: { background: { type: "solid", color: "transparent" }, textColor: css("--text-muted"), fontFamily: "inherit" },
      grid: { vertLines: { visible: false }, horzLines: { color: css("--grid"), visible: wide } }, rightPriceScale: { visible: wide, borderVisible: false },
      timeScale: { borderVisible: false, timeVisible: true, secondsVisible: false }, crosshair: { horzLine: { visible: false, labelVisible: false }, vertLine: { labelVisible: false } } });
    candles.applyOptions({ upColor: css("--good"), downColor: css("--critical"), wickUpColor: css("--good"), wickDownColor: css("--critical") });
  }
  document.addEventListener("desk-theme", () => { paint(); if (here() && sp.data) plot(false); });
  window.matchMedia("(min-width: 960px)").addEventListener("change", paint);

  function plot(fit) {
    if (!window.LightweightCharts || !sp.data) return;
    if (!sp.chart) makeChart();
    const { LW, chart, line, candles } = sp.chart, off = Number(sp.data.tz_offset_seconds || 19800), bars = sp.data.bars;
    const base = sp.data.range === "1D" && isNum(sp.data.prev_close) ? sp.data.prev_close : null;
    const up = bars.length ? bars[bars.length - 1][4] >= (base === null ? bars[0][4] : base) : true;
    // the line the day is measured from is always in view
    const fitBase = (own) => { const r = own(); if (r && r.priceRange && base !== null) { r.priceRange.minValue = Math.min(r.priceRange.minValue, base); r.priceRange.maxValue = Math.max(r.priceRange.maxValue, base); } return r; };
    line.applyOptions({ visible: !sp.candles, color: css(up ? "--good" : "--critical"), autoscaleInfoProvider: fitBase });
    candles.applyOptions({ visible: sp.candles, autoscaleInfoProvider: fitBase });
    line.setData(bars.map((b) => ({ time: b[0] + off, value: b[4] })));
    candles.setData(bars.map((b) => ({ time: b[0] + off, open: b[1], high: b[2], low: b[3], close: b[4] })));
    if (sp.chart.base) { sp.chart.base.on.removePriceLine(sp.chart.base.line); sp.chart.base = null; }
    // yesterday's close, which the day is measured from
    const on = sp.candles ? candles : line;
    if (base !== null) sp.chart.base = { on, line: on.createPriceLine({ price: base, color: css("--text-muted"), lineWidth: 1, lineStyle: LW.LineStyle.Dashed, axisLabelVisible: false, title: "" }) };
    if (fit) chart.timeScale().fitContent();
  }
  // the newest price moves the last point of today's graph
  function live() {
    const d = sp.data;
    if (!sp.chart || !d || d.range !== "1D" || !d.bars.length || d.day !== istDay() || sp.open === false || top().what !== "graph") return;
    const last = d.bars[d.bars.length - 1], t = Math.max(last[0], Math.floor(Date.now() / 60000) * 60);
    if (t > last[0]) d.bars.push([t, sp.price, sp.price, sp.price, sp.price]);
    else { last[4] = sp.price; last[2] = Math.max(last[2], sp.price); last[3] = Math.min(last[3], sp.price); }
    plot(false);
    drawPrice();
  }

  // ---- a few facts under the graph: the day's range, the lot, results and bans, the model's call, your open trades
  async function loadFacts() {
    const mine = sp.seq;
    sp.extra = null;
    drawFacts();
    const [notes, lab] = await Promise.all([window.deskAreas ? window.deskAreas.aboutStock(top().symbol).catch(() => null) : null, app().getJson("/data/simlab?book=stocks").catch(() => null)]);
    if (mine !== sp.seq) return;
    sp.extra = { notes: notes || [], trades: ((lab && lab.positions) || []).filter((p) => p.status === "open" && p.underlying === top().symbol) };
    drawFacts();
  }
  function drawFacts() {
    const e = top(), box = byId("stk-facts"), d = sp.data, x = sp.extra || { notes: [], trades: [] }, out = [];
    const fact = (k, v, cls) => { const f = el("div"); f.append(el("span", "", k), el("b", cls || "", v)); out.push(f); };
    if (d && d.bars.length) {
      const lo = Math.min(...d.bars.map((b) => b[3])), hi = Math.max(...d.bars.map((b) => b[2]));
      fact(d.range === "1D" ? "Low to high of the day" : "Low to high shown", `₹${num(lo)} to ₹${num(hi)}`);
    }
    if (isNum(e.lot) && !e.contract) fact("Option lot", `${num(e.lot, 0)} shares`);
    for (const [k, v, cls] of x.notes) fact(k, v, cls);
    if (x.trades.length) {
      const pnl = x.trades.reduce((a, p) => a + (p.total_pnl || 0), 0);
      fact("Your trades here", `${x.trades.length} open, ${pnl < 0 ? "−" : ""}₹${num(Math.abs(pnl), 0)}`, pnl < 0 ? "neg" : pnl > 0 ? "pos" : "");
    }
    box.replaceChildren(...out);
    if (d && d.bars.length) box.append(btn("quiet", "Chart with indicators", () => window.deskTrade.openChart(e.contract || e.inst)));
  }

  // ---- the option chain, in the index chain's layout

  const ch = { mode: "live", view: null, expiry: null, more: false, failed: "", table: null, busy: 0, at: 0 };
  function asChain(v) {
    const side = (l) => (l ? { ltp: l.ltp, value: l.ltp, bid: l.bid, ask: l.ask, oi: l.oi, iv: l.iv, day_change_pct: l.change_pct,
      day_oi_change_pct: isNum(l.oi_change) && l.oi - l.oi_change > 0 ? (l.oi_change / (l.oi - l.oi_change)) * 100 : null, instrument: l.instrument } : null);
    const rows = (v.rows || []).map((r) => ({ strike: r.strike, upper: side(r.ce), lower: side(r.pe) }));
    const wall = (k) => rows.reduce((a, r) => (r[k] && r[k].oi > 0 && (!a || r[k].oi > a[k].oi) ? r : a), null) || {};
    return { mode: `${v.symbol}|${v.mode}`, chain: rows, spot: v.spot, expiry: v.expiry, chain_expiry: v.expiry, chain_expiries: v.expiries, chain_central_strike: v.atm_strike,
      chain_walls: { call_wall: wall("upper").strike, put_wall: wall("lower").strike }, lot: v.lot_size };
  }

  // Each stock's own basket (basket.js), kept in this browser till its options expire. The Stocks side's baskets have
  // nothing to do with the index's. Simulated prices have a basket of their own: they are no contracts of the broker's.
  const BASKETS = "desk.stock.baskets.v1";
  const baskets = (() => {
    const out = {};
    try {
      for (const [k, legs] of Object.entries(JSON.parse(keepLocal(BASKETS) || "{}"))) {
        const live = legs.filter((l) => l && l.instrument && isNum(l.strike) && isNum(l.units) && (l.kind === "U" || l.kind === "L") && String(l.expiry) >= istDay());
        if (live.length) out[k] = live;
      }
    } catch (e) { /* nothing usable was kept */ }
    return out;
  })();
  const basketKey = () => `${top().symbol}${ch.mode === "sim" ? "|sim" : ""}`;
  function setBasket(key, legs) {
    if (legs.length) baskets[key] = legs; else delete baskets[key];
    keepLocal(BASKETS, JSON.stringify(baskets));
    window.deskBasket.redraw();
  }
  const stockBasket = {
    id: "stock", button: "sc-basket-on",
    open: () => !!top(),
    title: () => `${top().symbol} basket`,
    legs: () => (top() && baskets[basketKey()]) || [],
    leg: (l, c) => Object.assign(l, { instrument: c.instrument }),
    change(fn) { const legs = this.legs(); fn(legs); setBasket(basketKey(), legs); },
    review() {
      const key = basketKey(), legs = this.legs();
      if (!legs.length) return;
      window.deskTrade.openStock({ legs: legs.map((l) => ({ instrument: l.instrument, side: l.side === "direct" ? "buy" : "sell", units: l.units })), title: legs.length > 1 ? this.title() : undefined, lot: ch.view && ch.view.lot_size,
        source: "basket", placed: () => setBasket(key, []),
        // the order window's own changes, taken back into the basket
        kept: (now) => setBasket(key, now.map((x) => { const l = legs.find((y) => y.instrument === x.instrument); return Object.assign({}, l, { side: x.side, units: x.units }); })) });
    },
  };
  // the basket's options of another expiry than the one on show: the chain has no price for them
  let restAt = 0;
  async function basketRest() {
    const legs = stockBasket.legs().filter((l) => l.expiry !== (ch.view && ch.view.expiry)), mine = sp.seq;
    if (!legs.length || Date.now() - restAt < 15000) return;
    restAt = Date.now();
    let moved = false;
    for (const l of legs) {
      try {
        const q = await app().getJson(`/data/quote?code=${encodeURIComponent(l.instrument.ws_code || l.instrument.rest_code)}&book=stocks`);
        const px = q.bid > 0 && q.ask > 0 ? (q.bid + q.ask) / 2 : [q.ltp, q.last_price, q.close].map(Number).find((x) => x > 0);
        if (px && px !== l.entry) { l.entry = px; moved = true; }
      } catch (e) { /* the last price stays */ }
      if (mine !== sp.seq) return;
    }
    if (moved) window.deskBasket.redraw();
  }

  function chainTable() {
    ch.table = ch.table || app().priceChain({ table: byId("sc-table"), wrap: byId("sc-wrap"), note: byId("stk-chain-note"), expiryRow: byId("stk-expiries").parentElement,
      sym: () => top().symbol, label: () => top().symbol, choose: chooseExpiry, lot: (d) => d.lot, expiry: (x) => app().expiryLabel(x), basket: stockBasket,
      move: () => { const b = sp.data && sp.data.prev_close, p = isNum(sp.price) ? sp.price : ch.view.spot; return ch.mode === "live" && isNum(b) ? { change: p - b, change_pct: ((p - b) / b) * 100 } : null; },
      trade: (d, strike, kind, c, side) => window.deskTrade.openOutright(c.instrument, side === "direct" ? "buy" : "sell"),
      chart: (d, strike, kind, c) => (ch.mode === "sim" ? app().setNotice("A simulated option has no past prices to draw.") : open({ symbol: top().symbol, name: top().name, inst: top().inst, what: "graph", contract: c.instrument })) });
    return ch.table;
  }
  function chooseExpiry(exp) {
    ch.expiry = exp;
    top().expiry = exp;   // coming back shows the same one
    loadChain();
  }
  async function loadChain(quiet) {
    const e = top(), mine = ++ch.busy, seq = sp.seq, status = byId("sc-status");
    const q = new URLSearchParams({ symbol: e.symbol, mode: ch.mode, strikes: ch.more ? "50" : "15" });
    if (ch.expiry) q.set("expiry", ch.expiry);
    if (ch.mode === "sim") {
      if (byId("sc-spot").value) q.set("spot", byId("sc-spot").value);
      if (byId("sc-iv").value) q.set("iv", byId("sc-iv").value);
    }
    if (!quiet) { status.className = "stk-status"; status.textContent = `Loading ${e.symbol}'s option chain…`; }
    try {
      const v = await app().getJson(`/data/stock_chain?${q}`);
      if (mine !== ch.busy || seq !== sp.seq) return;
      ch.view = v;
      ch.expiry = v.expiry;
      ch.at = Date.now();
      e.sim = ch.mode === "sim" ? { spot: v.spot, iv: byId("sc-iv").value } : null;   // kept for when you come back to it
      if (v.name && v.name !== v.symbol && !e.name) { e.name = v.name; drawName(); }
      drawChain();
    } catch (err) {
      if (mine !== ch.busy || seq !== sp.seq) return;
      if (quiet) { status.textContent = `Last read at ${clockAt(ch.at)}. Trying again every 20 seconds.`; return; }
      ch.view = null;
      byId("sc-wrap").hidden = true;
      window.deskBasket.hide("stock");
      const need = /INDstocks|Broker settings|connect|Simulated/i.test(err.message) && !sc.live;
      status.className = "stk-status empty";
      status.replaceChildren(el("b", "", need ? "Live option prices need INDstocks" : "The option chain did not load"), el("span", "", need ? "Save today's token in Settings, or type a price below to practise with simulated ones." : err.message));
      if (!need) status.append(btn("quiet", "Try again", () => { ch.mode = "live"; loadChain(); }));
      byId("sc-sim").hidden = false;
      if (!byId("sc-spot").value && isNum(sp.price)) byId("sc-spot").value = sp.price;
    }
  }
  const clockAt = (ms) => new Date(ms).toLocaleTimeString("en-IN", { hour: "numeric", minute: "2-digit", timeZone: "Asia/Kolkata" }).toUpperCase();
  function drawChain() {
    const v = ch.view, status = byId("sc-status"), sim = v.mode === "sim";
    byId("stk-expiries").replaceChildren(...(v.expiries || []).map((x) => { const b = el("button", "", app().expiryLabel(x)); b.type = "button"; b.setAttribute("role", "tab"); b.dataset.exp = x; b.setAttribute("aria-selected", String(x === v.expiry)); return b; }));
    byId("sc-sim").hidden = !sim;
    byId("sc-wrap").hidden = !(v.rows || []).length;
    status.className = "stk-status note";
    const lot = isNum(v.lot_size) ? ` One lot is ${num(v.lot_size, 0)} shares.` : "";
    const shut = sim || sp.open !== false ? "" : sp.moving ? " Orders ended at 15:30; option prices move until 15:45." : " The market is closed, so these are the last prices.";
    status.textContent = !(v.rows || []).length ? "The broker sent no option for this expiry." : sim ? `Simulated prices around ₹${num(v.spot)}, not the market's.${lot}` : `Read at ${clockAt(ch.at)}, again every 20 seconds.${lot}${shut}`;
    drawPrice();
    if ((v.rows || []).length) chainTable().draw(asChain(v)); else window.deskBasket.hide("stock");
    basketRest();
    const more = [];
    if (!ch.more && (v.rows || []).length > 25) more.push(btn("quiet", "More strikes", () => { ch.more = true; loadChain(); }));
    if (sim) more.push(btn("quiet", "Live prices", () => { ch.mode = "live"; byId("sc-sim").hidden = true; loadChain(); }));
    else more.push(btn("quiet", "Simulated prices", () => { byId("sc-sim").hidden = false; byId("sc-spot").value = byId("sc-spot").value || v.spot; byId("sc-go").focus(); }));
    byId("stk-chain-more").replaceChildren(...more);
  }

  function start() {
    if (!window.deskApp || !window.deskOnShow || !byId("sc-card")) { setTimeout(start, 50); return; }
    byId("sc-symbol").addEventListener("input", drawList);
    byId("sc-symbol").addEventListener("keydown", (e) => { if (e.key === "Enter") { const b = byId("sc-list").querySelector(".sc-row"); if (b) b.click(); } });
    window.deskOnShow.stockchain = () => { drawList(); loadStocks().then(drawList); };
    byId("chart-pick").addEventListener("focus", loadStocks);
    startGtt();
    try { if ((history.state || {}).stock) history.replaceState(null, ""); } catch (e) { /* no history */ }
    if (byId("app").dataset.current === "stockchain") window.deskOnShow.stockchain();
  }
  // ---- GTT entries on the Stocks simulator: the contract comes from the stock's own chain
  const sg = { view: null, asked: "", timer: null, busy: 0 };
  const sgNote = (text) => { byId("sg-note").textContent = text; };
  async function sgLoad(expiry) {
    const symbol = byId("sg-symbol").value.trim().toUpperCase();
    if (!symbol) { sg.view = null; sg.asked = ""; sgNote("Type a stock to load its strikes."); return; }
    const mine = ++sg.busy;
    sgNote(`Loading ${symbol}…`);
    try {
      const q = new URLSearchParams({ symbol, strikes: "25" });
      if (expiry) q.set("expiry", expiry);
      const v = await app().getJson(`/data/stock_chain?${q}`);
      if (mine !== sg.busy) return;
      sg.view = v;
      sg.asked = symbol;
      const opt = (value, text) => { const o = el("option", "", text); o.value = value; return o; };
      const keep = byId("sg-strike").value;
      byId("sg-expiry").replaceChildren(...(v.expiries || []).map((e) => opt(e, niceDate(e))));
      byId("sg-expiry").value = v.expiry;
      byId("sg-strike").replaceChildren(...(v.rows || []).map((r) => opt(String(r.strike), num(r.strike, r.strike % 1 ? 2 : 0))));
      const near = (v.rows || []).reduce((a, r) => (a === null || Math.abs(r.strike - v.spot) < Math.abs(a - v.spot) ? r.strike : a), null);
      byId("sg-strike").value = expiry && (v.rows || []).some((r) => String(r.strike) === keep) ? keep : String(near);
      sgPrice();
    } catch (e) {
      if (mine !== sg.busy) return;
      sg.view = null;
      sgNote(/Type .*price/.test(e.message) ? "Live strikes need INDstocks connected. Without it, open the Option chain with simulated prices, press B or S and tick Open it later." : e.message);
    }
  }
  const sgLeg = () => {
    const r = sg.view && (sg.view.rows || []).find((x) => String(x.strike) === byId("sg-strike").value);
    return r ? r[byId("sg-kind").value.toLowerCase()] : null;
  };
  function sgPrice() {
    const l = sgLeg(), v = sg.view;
    if (v) sgNote(`${v.symbol} at ${num(v.spot)}. ${l ? `This option is at ${num(l.ltp)} now${isNum(v.lot_size) ? `, a lot is ${num(v.lot_size, 0)}` : ""}.` : "This strike has no such option."}`);
  }
  async function sgPlace() {
    const symbol = byId("sg-symbol").value.trim().toUpperCase();
    if (symbol && symbol !== sg.asked) await sgLoad();
    const l = sgLeg(), at = Number(byId("sg-trigger").value), lots = Math.max(1, Math.round(Number(byId("sg-lots").value) || 1));
    if (!l || !l.instrument) { sgNote(sg.view ? "This strike has no such option. Pick another." : byId("sg-note").textContent || "Type a stock first."); return; }
    if (!(at > 0)) { sgNote("Type the price that should open it."); return; }
    const side = byId("sg-side").value, rupees = (id) => (byId(id).value.trim() === "" ? null : Math.abs(Number(byId(id).value)));
    try {
      const lot = Number(l.instrument.lot_size) || Number(sg.view.lot_size) || 1;
      await app().stockCall({ action: "place_gtt", title: `${side === "buy" ? "Buy" : "Sell"} ${l.instrument.name || l.instrument.symbol}`, trigger_type: byId("sg-trigger-type").value, trigger_value: at,
        instrument: Object.assign({}, l.instrument, { lot_size: lot }), side, qty: lots * lot, sl_gd: rupees("sg-sl"), target_gd: rupees("sg-target"), trailing_sl: byId("sg-trail").checked });
      byId("sg-trigger").value = "";
      sgNote("Placed. It opens when the price is reached.");
    } catch (e) { sgNote(e.message); }
  }
  function startGtt() {
    byId("sg-symbol").addEventListener("focus", loadStocks);
    byId("sg-symbol").addEventListener("change", () => sgLoad());
    byId("sg-expiry").addEventListener("change", () => sgLoad(byId("sg-expiry").value));
    for (const id of ["sg-strike", "sg-kind"]) byId(id).addEventListener("change", sgPrice);
    byId("sg-place").addEventListener("click", sgPlace);
  }

  // Opens a stock's page: its option chain, or "graph".
  window.deskStocks = { open: (symbol, what) => open({ symbol, what: what || "chain" }), show: open, back };
  frame();
  start();
})();
