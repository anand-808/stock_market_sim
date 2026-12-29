"use strict";

// Trading helpers shared by every page: the search bar in the top bar, the order gateway that every trade goes
// through (verdict, suggested SL and target, then the simulator or Groww), the instrument chart hand-off and the
// press feedback on buttons. app.js exposes what this needs as window.deskApp.
(function () {
  const byId = (id) => document.getElementById(id);
  const isNum = (v) => typeof v === "number" && Number.isFinite(v);
  const KINDS = { U: "CE", L: "PE" };
  const MONTHS = ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"];

  function app() { return window.deskApp; }

  // The desk's own index (one process, one underlying): Nifty unless the server says otherwise. Only its options
  // are traded through the simulator and the order gateway; anything else is charted and watched only.
  const desk = { key: "nifty", symbol: "NIFTY", label: "Nifty", strike_step: 50 };
  if (window.DESK) Object.assign(desk, { key: window.DESK.key, symbol: window.DESK.symbol, label: window.DESK.label, strike_step: window.DESK.strike_step });
  const deskReady = fetch("/data/underlying", { credentials: "same-origin" })
    .then((r) => (r.ok ? r.json() : null))
    .then((u) => { if (u && u.symbol) Object.assign(desk, u); })
    .catch(() => {});
  // The index an option row or query names (NIFTY, BANKNIFTY, SENSEX, FINNIFTY, MIDCPNIFTY, NIFTYNXT50), or ""
  // when it names another or none.
  function indexOf(text) {
    const u = String(text || "").toUpperCase().replace(/\s+/g, "");
    if (u.startsWith("BANKNIFTY") || u.startsWith("NIFTYBANK")) return "BANKNIFTY";
    if (u.startsWith("FINNIFTY") || u.startsWith("NIFTYFIN")) return "FINNIFTY";
    if (u.startsWith("MIDCPNIFTY") || u.startsWith("NIFTYMID")) return "MIDCPNIFTY";
    if (u.startsWith("NIFTYNXT") || u.startsWith("NIFTYNEXT")) return "NIFTYNXT50";
    if (u.startsWith("SENSEX") || u.startsWith("BSESENSEX")) return "SENSEX";
    if (u.startsWith("NIFTY")) return "NIFTY";
    return "";
  }
  function num(v, d = 0) {
    if (!isNum(v)) return "–";
    if (Number(v.toFixed(d)) === 0) v = 0;
    return v.toLocaleString("en-US", { minimumFractionDigits: d, maximumFractionDigits: d });
  }
  function signed(v, d = 0) {
    if (!isNum(v)) return "–";
    return (v > 0 ? "+" : v < 0 ? "−" : "±") + num(Math.abs(v), d);
  }
  function el(tag, cls, text) {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined) e.textContent = text;
    return e;
  }
  function btn(text, onClick, cls, title) {
    const b = el("button", cls, text);
    b.type = "button";
    if (title) b.title = title;
    b.addEventListener("click", onClick);
    return b;
  }
  function expLabel(iso) {
    if (!iso) return "";
    const [y, m, d] = String(iso).split("-").map(Number);
    return `${d} ${MONTHS[m - 1].charAt(0)}${MONTHS[m - 1].slice(1).toLowerCase()}` + (y !== new Date().getFullYear() ? ` ${String(y).slice(2)}` : "");
  }
  function legText(l) {
    return `${l.side === "direct" ? "BUY" : "SELL"} ${l.units || 1} × ${desk.symbol} ${expLabel(l.expiry)} ${num(Number(l.strike))} ${KINDS[l.kind] || l.kind}`;
  }
  // Units in one lot of the desk's index: the one you set in Settings, else the exchange's (the server knows it).
  function lotSize() {
    const a = app();
    const d = a && a.ui.data;
    return Number(a && a.ui.settings && a.ui.settings.unit_multiple) || desk.lot || (d && d.settings && d.settings.unit_multiple) || 75;
  }

  // ---------------------------------------------------------------- press feedback

  // A short ripple from where the button was pressed, plus a slight press-in (style.css), so every press shows.
  const PRESSABLE = "button, .nav-item, .chain-click, .gs-row, [role='tab'], .chain-bs, a.chart-link, .strat-card";
  document.addEventListener("pointerdown", (e) => {
    if (e.button !== undefined && e.button !== 0) return;
    const t = e.target.closest(PRESSABLE);
    if (!t || t.disabled || t.closest("svg")) return;
    if (window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    const r = t.getBoundingClientRect();
    const size = Math.max(r.width, r.height) * 1.2;
    const dot = el("span", "press-ripple");
    dot.style.width = dot.style.height = `${size}px`;
    dot.style.left = `${e.clientX - r.left - size / 2}px`;
    dot.style.top = `${e.clientY - r.top - size / 2}px`;
    t.classList.add("has-ripple");
    t.append(dot);
    setTimeout(() => dot.remove(), 520);
  }, { passive: true });

  // ---------------------------------------------------------------- local option finder

  // "25000 ce", "nifty 24800 pe 23 dec", "24800pe": an option on the chain the page has, which also works in the
  // practice market (no broker search there). A query that names another index than the desk's finds nothing here.
  function parseOptionQuery(q) {
    const up = q.toUpperCase();
    const named = /BANK\s*NIFTY|NIFTY\s*BANK/.test(up) ? "BANKNIFTY" : /NIFTY/.test(up) ? "NIFTY" : "";
    if (named && named !== desk.symbol) return null;
    const s = up.replace(/BANK\s*NIFTY|NIFTY\s*BANK|NIFTY\s*50|NIFTY/g, " ").replace(/\s+/g, " ").trim();
    const m = s.match(/(\d{4,6}(?:\.\d+)?)\s*(CE|PE|CALL|PUT)\b/) || s.match(/\b(CE|PE|CALL|PUT)\s*(\d{4,6}(?:\.\d+)?)/);
    if (!m) return null;
    const strike = Number(/^\d/.test(m[1]) ? m[1] : m[2]);
    const typ = /^\d/.test(m[1]) ? m[2] : m[1];
    const kind = typ === "CE" || typ === "CALL" ? "U" : "L";
    let day = null, month = null;
    const dm = s.match(/\b(\d{1,2})\s*(JAN|FEB|MAR|APR|MAY|JUN|JUL|AUG|SEP|OCT|NOV|DEC)\b/);
    if (dm) { day = Number(dm[1]); month = MONTHS.indexOf(dm[2]) + 1; }
    return { strike, kind, day, month };
  }

  function localOptionResults(q) {
    const a = app();
    const d = a && a.ui.data;
    const p = parseOptionQuery(q);
    if (!d || !p) return [];
    let expiries = d.expiries || [];
    if (p.day) expiries = expiries.filter((e) => { const [, m, dd] = e.split("-").map(Number); return m === p.month && dd === p.day; });
    else expiries = expiries.slice(0, 4);
    return expiries.map((e) => ({
      local: true, segment: "OPTION", underlying: desk.symbol, expiry: e, strike: p.strike, option_type: KINDS[p.kind], kind: p.kind,
      name: `${desk.symbol} ${expLabel(e)} ${num(p.strike)} ${KINDS[p.kind]}`,
    }));
  }

  // ---------------------------------------------------------------- search in the top bar

  function instrumentKind(r) {
    const seg = String(r.segment || r.instrument_type || "").toUpperCase();
    const typ = String(r.option_type || "").toUpperCase();
    if (typ === "CE" || typ === "PE" || seg.includes("OPT")) return "option";
    if (seg.includes("FUT")) return "future";
    if (seg.includes("IND") || /^(NIFTY|BANKNIFTY|FINNIFTY|MIDCPNIFTY|SENSEX|INDIA VIX)/.test(String(r.symbol || r.name || "").toUpperCase()) && !r.expiry) return "index";
    return "stock";
  }

  // An option on the desk's own index (Nifty on the Nifty desk, Bank Nifty on the Bank Nifty desk).
  function isDeskOption(r) {
    if (instrumentKind(r) !== "option") return false;
    return indexOf(r.underlying || r.symbol || r.name) === desk.symbol;
  }

  function optionLegFrom(r, side) {
    const kind = r.kind || (String(r.option_type).toUpperCase() === "CE" ? "U" : "L");
    return { kind, side, strike: Number(r.strike), expiry: String(r.expiry).slice(0, 10), units: 1, entry: 0, entry_iv: null };
  }

  function chainCell(expiry, strike, kind) {
    const a = app();
    const d = a && a.ui.data;
    if (!d || !d.chain || (d.chain_expiry || d.expiry) !== expiry) return null;
    const row = d.chain.concat(d.chain_far || []).find((r) => r.strike === strike);
    return row ? (kind === "U" ? row.upper : row.lower) : null;
  }

  let searchTimer = null;
  let searchSeq = 0;
  function closeSearch() {
    const box = byId("gs-results");
    if (box) box.hidden = true;
  }

  async function runSearch(q) {
    const box = byId("gs-results");
    const seq = ++searchSeq;
    q = q.trim();
    if (q.length < 2) { box.hidden = true; return; }
    const local = localOptionResults(q);
    let remote = [];
    let err = "";
    try {
      const res = await app().getJson(`/data/search?q=${encodeURIComponent(q)}&limit=12`);
      remote = res.results || [];
    } catch (e) {
      err = e.message;
    }
    if (seq !== searchSeq) return;
    // a broker result for the same option on the desk's index replaces the local one (it can also chart)
    const key = (r) => `${String(r.expiry || "").slice(0, 10)}|${Number(r.strike)}|${String(r.option_type || "").toUpperCase()}`;
    const remoteKeys = new Set(remote.filter(isDeskOption).map(key));
    const rows = local.filter((r) => !remoteKeys.has(key(r))).concat(remote);
    box.replaceChildren();
    if (!rows.length) {
      box.append(el("div", "gs-empty", err ? `Search needs the live broker: ${err}` :
        `Nothing found. Try a stock name, an index, or an option like ${desk.symbol} ${desk.symbol === "NIFTY" ? "25000" : "55000"} CE.`));
      box.hidden = false;
      return;
    }
    for (const r of rows.slice(0, 16)) box.append(searchRow(r));
    box.hidden = false;
  }

  function searchRow(r) {
    const kind = instrumentKind(r);
    const row = el("div", "gs-row");
    const left = el("div", "gs-name");
    left.append(el("b", "", r.name || r.symbol || "?"),
      el("span", "muted", [kind, r.exchange, r.expiry ? `exp ${String(r.expiry).slice(0, 10)}` : "", r.local ? "from the chain" : ""].filter(Boolean).join(" · ")));
    const acts = el("div", "gs-acts");
    // a stock, or an option on one, opens on the stock's own page: its graph, or its option chain
    const stk = !r.local && stockSide(r) && (kind === "stock" || kind === "option") && window.deskStocks;
    const symbol = stk ? stockName(r) : "";
    const see = (what) => { closeSearch(); window.deskStocks.show(kind === "stock" ? { symbol, name: r.name, inst: r, what } : { symbol, what, contract: what === "graph" ? r : undefined, expiry: String(r.expiry || "").slice(0, 10) || undefined }); };
    acts.append(btn("Chart", () => { if (stk) see("graph"); else { closeSearch(); openChart(r); } }, "quiet small-btn"));
    if (stk) acts.append(btn("Chain", () => see("chain"), "quiet small-btn"));
    else if (isDeskOption(r) || (kind === "index" && indexOf(r.symbol || r.name) === desk.symbol)) {
      acts.append(btn("Chain", () => { closeSearch(); if (window.deskShowPage) window.deskShowPage("market"); const c = byId("chain-wrap"); if (c) c.closest(".card").scrollIntoView({ block: "start" }); }, "quiet small-btn"));
    }
    if (stk) { left.classList.add("tap"); left.addEventListener("click", () => see(kind === "stock" ? "graph" : "chain")); }
    if ((kind === "option" || kind === "stock") && !window.DESK_GUEST) {
      const trade = async (side) => {
        closeSearch();
        await deskReady;
        if (!(r.local || isDeskOption(r))) {
          // a stock or another index's option: a simulator trade valued at its own price
          openOutright(r, side === "direct" ? "buy" : "sell");
          return;
        }
        openGateway({ title: `${side === "direct" ? "Buy" : "Sell"} ${r.name || r.symbol}`, legs: [optionLegFrom(r, side)], source: "search" });
      };
      acts.append(btn("Buy", () => trade("direct"), "small-btn act-buy-btn"), btn("Sell", () => trade("inverse"), "small-btn act-sell-btn"));
    }
    if (!r.local && !window.DESK_GUEST) {
      acts.append(btn("Watch", async () => {
        try {
          await app().getJson("/data/watch", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ instrument: r }) });
          app().setNotice(`Watching ${r.name || r.symbol}.`);
        } catch (e) { app().setNotice("Could not watch: " + e.message); }
      }, "quiet small-btn"));
    }
    row.append(left, acts);
    return row;
  }

  function setupSearch() {
    const input = byId("gs-input");
    if (!input) return;
    // Enter searches; the form (there only to keep browsers' sign-in autofill away) never submits
    const form = byId("gs-form");
    if (form) form.addEventListener("submit", (e) => e.preventDefault());
    input.addEventListener("input", () => {
      clearTimeout(searchTimer);
      searchTimer = setTimeout(() => runSearch(input.value), 250);
    });
    input.addEventListener("keydown", (e) => {
      if (e.key === "Enter") { clearTimeout(searchTimer); runSearch(input.value); }
      if (e.key === "Escape") { closeSearch(); input.blur(); }
    });
    input.addEventListener("focus", () => { if (input.value.trim().length >= 2) runSearch(input.value); });
    document.addEventListener("pointerdown", (e) => {
      if (!e.target.closest(".global-search")) closeSearch();
    });
    document.addEventListener("keydown", (e) => {
      if (e.key === "/" && !/INPUT|TEXTAREA|SELECT/.test((document.activeElement || {}).tagName || "")) {
        e.preventDefault();
        input.focus();
      }
    });
  }

  // ---------------------------------------------------------------- charts hand-off

  async function resolveOptionCode(r) {
    if (r.rest_code || r.ws_code || r.id) return r;
    try {
      const sym = indexOf(r.underlying || r.name) || desk.symbol;
      const q = `${sym} ${num(r.strike)} ${r.option_type}`;
      const res = await app().getJson(`/data/search?q=${encodeURIComponent(q)}&limit=25`);
      const hit = (res.results || []).find((x) => instrumentKind(x) === "option" && indexOf(x.underlying || x.symbol || x.name) === sym && Number(x.strike) === Number(r.strike)
        && String(x.option_type).toUpperCase() === r.option_type && String(x.expiry || "").slice(0, 10) === r.expiry);
      return hit || r;
    } catch (e) {
      return r;
    }
  }

  async function openChart(r) {
    const inst = instrumentKind(r) === "option" ? await resolveOptionCode(r) : r;
    const spec = {
      code: inst.rest_code || inst.ws_code || inst.id || "",
      name: inst.name || inst.symbol || r.name,
      symbol: inst.symbol || "",
      kind: instrumentKind(inst),
      expiry: inst.expiry ? String(inst.expiry).slice(0, 10) : null,
      strike: isNum(Number(inst.strike)) && inst.strike !== null ? Number(inst.strike) : null,
      option_type: inst.option_type || null,
      underlying: inst.underlying || "",
      inst: r.local ? null : inst,
    };
    if (window.deskCharts) window.deskCharts.open(spec);
    if (window.deskShowPage) window.deskShowPage("charts");
  }

  // ---------------------------------------------------------------- the order box

  // One box for every order. kind "index": option legs on the desk's own index, priced from its chain, judged by the
  // entry evaluator, sent to the simulator, the basket or Groww. kind "stock": shares or options on one stock, each leg
  // priced by its own quote, with its margin, levels and chances worked out by the server, sent to the Stocks simulator
  // or to Groww. kind "other": another index's option, priced by its own quote, simulator only. All read their price again while the box is open, say
  // how old it is, and take the stop and the target in rupees on the whole order.
  const gw = { kind: "index", legs: [], title: "", source: "", inst: null, lot: 1, lotKnown: true, unitWord: "Lots",
    sl: null, target: null, preview: null, verdict: null, busy: false, seq: 0, open: 0, quote: null, quoteTimer: null,
    ageTimer: null, quoting: false, failedAt: 0, failText: "", previewAt: 0, fromBasket: false, rows: [] };
  const HOLDS = ["intraday", "btst", "swing", "expiry"];
  const QUOTE_EVERY = { index: 5000, other: 3000, stock: 3000 };
  const OLD_AFTER_S = 30;      // a price older than this, by the server's clock, is an old price
  const BLOCK_AFTER_S = 20;    // with no fresh price for this long, an order needs a price you typed

  const rs = (v, d) => (isNum(v) ? `₹${num(v, d === undefined ? (Math.abs(v) < 1000 && Math.round(v * 100) % 100 ? 2 : 0) : d)}` : "–");
  const pos = (v) => (isNum(Number(v)) && Number(v) > 0 ? Number(v) : null);
  const clock = (ts) => { const m = String(ts || "").match(/T(\d\d:\d\d:\d\d)/); return m ? m[1] : ""; };
  const nowClock = (ms) => new Date(ms).toLocaleTimeString("en-GB", { timeZone: "Asia/Kolkata", hour12: false });
  const isOther = () => gw.kind === "other";
  const isStock = () => gw.kind === "stock";
  // Shares, or an option or future on a stock: these trades are the Stocks side's (the server decides the same way).
  function stockSide(r) {
    const kind = instrumentKind(r);
    if (kind === "index" || /^(MCX|NCDEX|CDS|BCD|NCO|BCO)$/i.test(String(r.exchange || ""))) return false;
    if (kind === "stock") return true;
    const name = String(r.underlying || r.symbol || r.name || "").toUpperCase().split(/[\s-]/)[0];
    return !indexOf(name) && !/^(NIFTYNXT|SENSEX50|BANKEX|INDIAVIX)/.test(name);
  }
  // The stock's own name in a contract's symbol: "BAJAJ-AUTO-Dec2026-9000-CE" is on BAJAJ-AUTO.
  const stockName = (r) => String(r.underlying || r.symbol || r.name || "").toUpperCase().split(/\s/)[0].replace(/-(?=\d{1,2}[A-Z]{3}|[A-Z]{3}\d{4}).*$/, "").replace(/-EQ$/, "");
  const buying = (l) => l.side === "direct";

  // The exchange's hours by India's clock; the server's own word wins when it says.
  function marketOpen(q) {
    if (q && typeof q.market_open === "boolean") return q.market_open;
    const p = {};
    for (const x of new Intl.DateTimeFormat("en-GB", { timeZone: "Asia/Kolkata", weekday: "short", hour: "2-digit", minute: "2-digit", hour12: false }).formatToParts(new Date())) p[x.type] = x.value;
    const m = Number(p.hour) * 60 + Number(p.minute);
    return !["Sat", "Sun"].includes(p.weekday) && m >= 555 && m < 930;
  }

  // Orders end at 15:30 here and option prices move on to 15:45: the server says which of the two it is.
  const pricesOpen = (q) => marketOpen(q) || !!(q && q.prices_open);

  // A quote as the desk trades it: the middle of the best buying and selling price, or the last trade with no such pair.
  function readQuote(q) {
    const bid = pos(q.bid);
    const ask = pos(q.ask);
    const last = pos(q.ltp) || pos(q.last_price) || pos(q.close);
    const both = bid && ask && ask >= bid;
    return { bid: both ? bid : null, ask: both ? ask : null, last, price: both && q.stream !== "close" ? Math.round((bid + ask) * 50) / 100 : last };
  }

  function gwAlert(msg, kind) {
    const a = byId("gw-alert");
    a.hidden = !msg;
    a.textContent = msg || "";
    a.className = "notice modal-alert" + (kind ? " " + kind : "");
  }

  // ---- opening it

  function openBox() {
    gw.open += 1;
    gw.busy = false;
    gw.quote = null;
    gw.quoting = false;
    gw.failedAt = 0;
    gw.failText = "";
    gw.preview = null;
    gw.verdict = null;
    gw.seq += 1;
    gw.openedAt = Date.now();
    // nothing carries over from the last order: a GTT left ticked would hold the next one back without a word
    byId("gw-use-gtt").checked = false;
    byId("gw-gtt-row").hidden = true;
    byId("gw-gtt-value").value = "";
    byId("gw-trail").checked = true;
    byId("gw-why").value = "";
    byId("gw-options").open = false;
    byId("gw-levels-more").open = false;
    byId("gw-sl").value = "";
    byId("gw-target").value = "";
    gwAlert("");
    const spot = isStock() ? "Stock price" : `${desk.label} spot`;
    const when = byId("gw-gtt-type");
    [`${spot} ≥`, `${spot} ≤`, isStock() ? "Its price ≥" : "Premium ≥", isStock() ? "Its price ≤" : "Premium ≤"].forEach((t, i) => { when.options[i].textContent = t; });
    byId("gw-backdrop").hidden = false;
    document.body.classList.add("modal-open");
    renderBox();
    const body = byId("gw-backdrop").querySelector(".gw-body");
    if (body) body.scrollTop = 0;
    clearInterval(gw.quoteTimer);
    clearInterval(gw.ageTimer);
    gw.quoteTimer = setInterval(() => { if (!document.hidden) quoteNow(true); }, QUOTE_EVERY[gw.kind]);
    gw.ageTimer = setInterval(() => { drawQuote(); drawFoot(); }, 1000);
  }

  function openGateway(order) {
    if (window.DESK_GUEST) return;
    gw.kind = "index";
    gw.inst = null;
    gw.lot = lotSize();
    gw.lotKnown = true;
    gw.unitWord = "Lots";
    gw.legs = (order.legs || []).map((l) => Object.assign({}, l, { units: Number(l.units || 1), strike: Number(l.strike) }));
    gw.title = order.title || "Order";
    gw.source = order.source || "";
    gw.placed = gw.kept = null;
    gw.exit = order.exitRules || null;
    gw.sl = null;
    gw.target = null;
    // The same holding time as the basket (shared), and the SL and target the basket showed, so the two agree.
    const a0 = app();
    const hold = order.holding || (a0 && a0.orderHold ? a0.orderHold() : "intraday");
    byId("gw-hold").value = HOLDS.includes(hold) ? hold : "intraday";
    const lv = order.levels;
    gw.fromBasket = !!(lv && (isNum(lv.sl_gd) || isNum(lv.target_gd)));
    if (lv && isNum(lv.sl_gd) && lv.sl_gd < 0) gw.sl = lv.sl_gd;
    if (lv && isNum(lv.target_gd) && lv.target_gd > 0) gw.target = lv.target_gd;
    for (const l of gw.legs) {
      const c = chainCell(l.expiry, l.strike, l.kind);
      if (c && (!isNum(l.entry) || l.entry <= 0)) {
        l.entry = isNum(c.value) ? c.value : (isNum(c.ltp) ? c.ltp : 0);
        if (isNum(c.iv)) l.entry_iv = c.iv;
      }
    }
    openBox();
    // the prices now first, then the risk and the verdict on them
    quoteNow().finally(() => refreshGateway());
  }

  // An order on a stock: shares, an option, or a pick's spread. legs: [{ instrument, side, units }].
  async function openStock(order) {
    if (window.DESK_GUEST) return;
    const inst = order.legs[0].instrument;
    const kind = instrumentKind(inst);
    gw.kind = "stock";
    gw.inst = inst;
    gw.legs = order.legs.map((l) => ({ side: l.side === "sell" || l.side === "inverse" ? "inverse" : "direct", units: Math.max(1, Math.round(Number(l.units) || 1)), entry: 0, inst: l.instrument, side0: l.side === "sell" || l.side === "inverse" ? "inverse" : "direct",
      name: l.instrument.name || l.instrument.symbol || "?" }));
    gw.title = order.title || inst.name || inst.symbol || "Order";
    gw.tradeTitle = order.tradeTitle || null;
    gw.advice = order.advice || null;
    gw.source = order.source || "search";
    // a stock's basket: emptied once the order is placed, and it takes back what was changed here
    gw.placed = order.placed || null;
    gw.kept = order.kept || null;
    gw.exit = null;
    gw.sl = null;
    gw.target = null;
    gw.fromBasket = false;
    const lot = kind === "stock" ? 1 : pos(order.lot) || pos(inst.lot_size) || pos(inst.lot);
    gw.lot = lot || 1;
    gw.lotKnown = !!lot;
    gw.unitWord = kind === "stock" ? "Shares" : lot ? "Lots" : "Quantity";
    const a = app();
    const hold = order.holding || (a && a.orderHold ? a.orderHold() : "intraday");
    byId("gw-hold").value = HOLDS.includes(hold) ? hold : "intraday";
    openBox();
    const mine = gw.open;
    if (order.trailing === false) byId("gw-trail").checked = false;
    quoteNow().finally(() => { if (mine === gw.open) refreshGateway(); });
    if (lot) return;
    const found = await lotFor(inst);
    if (mine !== gw.open || !found) return;
    gw.lot = found;
    gw.lotKnown = true;
    gw.unitWord = "Lots";
    renderBox();
    refreshGateway();
  }

  // A stock, a stock option or another index's option from search, the stock option chain or a chart.
  async function openOutright(r, side) {
    if (window.DESK_GUEST) return;
    if (stockSide(r)) return openStock({ legs: [{ instrument: r, side }] });
    gw.kind = "other";
    gw.inst = r;
    const kind = instrumentKind(r);
    gw.legs = [{ side: side === "sell" || side === "inverse" ? "inverse" : "direct", units: 1, entry: 0, name: r.name || r.symbol || "?" }];
    gw.title = r.name || r.symbol || "Order";
    gw.source = "search";
    gw.placed = gw.kept = null;
    gw.exit = null;
    gw.sl = null;
    gw.target = null;
    gw.fromBasket = false;
    const lot = kind === "stock" ? 1 : pos(r.lot_size) || pos(r.lot);
    gw.lot = lot || 1;
    gw.lotKnown = !!lot;
    gw.unitWord = kind === "stock" ? "Shares" : lot ? "Lots" : "Quantity";
    openBox();
    const mine = gw.open;
    quoteNow();
    if (lot) return;
    const found = await lotFor(r);
    if (mine !== gw.open || !found) return;
    gw.lot = found;
    gw.lotKnown = true;
    gw.unitWord = "Lots";
    renderBox();
  }

  // The lot size when the search result has none: the broker's F&O stock list, or the desk's own indices.
  let fnoLots = null;
  async function lotFor(r) {
    const index = indexOf(r.underlying || r.symbol || r.name);
    if (index) {
      await deskReady;
      const d = (desk.desks || []).concat(desk.search_only || []).find((x) => x.symbol === index);
      return d ? pos(d.lot) : null;
    }
    try {
      if (!fnoLots) {
        const v = await app().getJson("/data/fno_stocks");
        const m = new Map((v.stocks || []).filter((s) => pos(s.lot_size)).map((s) => [String(s.symbol).toUpperCase(), pos(s.lot_size)]));
        if (m.size) fnoLots = m;
        else return null;
      }
      const words = [r.underlying, r.symbol, r.name].filter(Boolean).map((x) => String(x).toUpperCase());
      for (const w of words) {
        for (const key of [w, w.split(/[\s]/)[0], w.split(/-(?=\d|[A-Z]{3}\d{4})/)[0]]) if (fnoLots.has(key)) return fnoLots.get(key);
      }
    } catch (e) { /* unknown: the box says so */ }
    return null;
  }

  function closeGateway() {
    if (gw.busy) return;
    clearInterval(gw.quoteTimer);
    clearInterval(gw.ageTimer);
    gw.quoteTimer = null;
    gw.ageTimer = null;
    gw.open += 1;
    byId("gw-backdrop").hidden = true;
    document.body.classList.remove("modal-open");
  }

  // ---- the price: read again and again while the box is open

  async function quoteNow(again) {
    const a = app();
    if (!a || !gw.legs.length || gw.quoting) return;
    if (!isOther() && !isStock() && a.ui.mode === "stored") { gw.quote = { mode: "stored" }; drawQuote(); drawFoot(); return; }
    gw.quoting = true;
    const mine = gw.open;
    try {
      const moved = isStock() ? await quoteStock(mine) : isOther() ? await quoteOther(mine) : await quoteIndex(mine);
      if (mine !== gw.open) return;
      gw.failedAt = 0;
      gw.failText = "";
      drawQuote();
      patchRows();
      if (isOther()) drawRisk();
      else if (moved && again && Date.now() - gw.previewAt > 30000 && !gw.busy) refreshGateway(true);
      drawLevels();
      drawFoot();
    } catch (e) {
      if (mine !== gw.open) return;
      if (!gw.failedAt) gw.failedAt = Date.now();
      gw.failText = e.message;
      drawQuote();
      drawFoot();
    } finally {
      if (mine === gw.open) gw.quoting = false;
    }
  }

  async function quoteOther(mine) {
    const r = gw.inst;
    const code = r.ws_code || r.rest_code || r.id;
    if (!code) throw new Error("the broker gives no price for it");
    const q = await app().getJson(`/data/quote?code=${encodeURIComponent(code)}`);
    if (mine !== gw.open) return false;
    const x = readQuote(q);
    if (!x.price) throw new Error("no price came back");
    const ts = Date.parse(q.ts);
    const server = Date.parse(q.now);
    gw.quote = { mode: String(code).startsWith("SIM") ? "sim" : "live", ts: q.ts, readAt: Date.now(),
      age: isNum(ts) ? Math.max(0, ((isNum(server) ? server : Date.now()) - ts) / 1000) : 0, onlyClose: q.stream === "close", open: marketOpen(q), moving: pricesOpen(q), ...x };
    const l = gw.legs[0];
    const moved = !l.entry_typed && l.entry !== x.price;
    if (!l.entry_typed) l.entry = x.price;
    return moved;
  }

  // Every leg of a stock order by its own quote. The oldest leg says how old the prices are.
  async function quoteStock(mine) {
    const legs = gw.legs;
    const got = await Promise.all(legs.map((l) => {
      const code = l.inst.ws_code || l.inst.rest_code || l.inst.id;
      if (!code) throw new Error("the broker gives no price for it");
      return app().getJson(`/data/quote?code=${encodeURIComponent(code)}`).then((q) => ({ q, x: readQuote(q), sim: String(code).startsWith("SIM") }));
    }));
    if (mine !== gw.open || legs !== gw.legs) return false;
    if (got.some((g) => !g.x.price)) throw new Error("no price came back");
    const age = ({ q }) => { const t = Date.parse(q.ts), s = Date.parse(q.now); return isNum(t) ? Math.max(0, ((isNum(s) ? s : Date.now()) - t) / 1000) : 0; };
    const oldest = got.reduce((a, b) => (age(b) > age(a) ? b : a));
    let moved = false;
    got.forEach(({ x }, i) => {
      const l = legs[i];
      Object.assign(l, { bid: x.bid, ask: x.ask, last: x.last, market: x.price });
      if (!l.entry_typed && l.entry !== x.price) { l.entry = x.price; moved = true; }
    });
    const one = legs.length === 1 ? got[0].x : {};
    gw.quote = { mode: got.every((g) => g.sim) ? "sim" : "live", ts: oldest.q.ts, readAt: Date.now(), age: age(oldest), onlyClose: got.some((g) => g.q.stream === "close"),
      open: marketOpen(oldest.q), moving: pricesOpen(oldest.q), price: one.price || null, bid: one.bid, ask: one.ask, last: one.last };
    return moved;
  }

  async function quoteIndex(mine) {
    const a = app();
    const legs = gw.legs;
    const q = await a.quoteLegs(legs);
    if (mine !== gw.open || legs !== gw.legs) return false;
    const moved = a.applyQuotes(legs, q);
    (q.legs || []).forEach((x, i) => {
      const l = legs[i];
      if (!l) return;
      const c = chainCell(l.expiry, l.strike, l.kind) || {};
      l.bid = pos(x.bid) || pos(c.bid);
      l.ask = pos(x.ask) || pos(c.ask);
      l.last = pos(x.last) || pos(c.ltp);
      l.missing = !isNum(x.price);
      l.market = isNum(x.price) ? x.price : null;
    });
    const ts = Date.parse(q.ts);
    const server = Date.parse(q.now);
    const one = legs.length === 1 ? legs[0] : {};
    gw.quote = { mode: q.mode === "live" ? "live" : "practice", ts: q.ts, readAt: Date.now(), spot: q.spot, open: marketOpen(q), moving: pricesOpen(q),
      age: q.mode === "live" && isNum(ts) ? Math.max(0, ((isNum(server) ? server : Date.now()) - ts) / 1000) : 0,
      price: one.market || null, bid: one.bid, ask: one.ask, last: one.last, missing: legs.filter((l) => l.missing).length };
    return moved;
  }

  // What the price is, in one word and one line: live, old, closed, simulated, or none yet.
  function priceState() {
    const q = gw.quote;
    if (q && q.mode === "stored") return { key: "sim", chip: "From history", line: "Prices as stored at the time shown on the page." };
    if (!q) {
      if (!gw.failedAt) return { key: "wait", chip: "Reading", line: "Reading the price…" };
      return { key: "none", chip: "No price", line: `The desk can't read a price for this now (${gw.failText}). Type one to trade it in the simulator.` };
    }
    const since = (Date.now() - q.readAt) / 1000;
    const at = clock(q.ts) || nowClock(q.readAt);
    if (q.mode === "sim") return { key: "sim", chip: "Simulated", line: `A made-up price from the simulated chain, worked out at ${at}.` };
    if (q.mode === "practice") return { key: "sim", chip: "Practice market", line: `Practice-market price at ${at}.` };
    if (gw.failedAt) return { key: "old", chip: "Old price", line: `Last read at ${at}. Trying again every ${QUOTE_EVERY[gw.kind] / 1000} seconds.`, blocked: since > BLOCK_AFTER_S };
    if (q.onlyClose) return { key: "old", chip: "Last close", line: "Nothing has traded today, so this is the previous close.", blocked: q.open };
    if (!q.open && q.moving) return { key: "closed", chip: "Orders ended", line: `Price at ${at}, still moving until 15:45. Stops and targets wait for the next session.` };
    if (!q.open) return { key: "closed", chip: "Market closed", line: `The last price of the session. A practice trade opens at it.` };
    if (q.age + since > OLD_AFTER_S) return { key: "old", chip: "Old price", line: `This price is from ${at}. Waiting for a newer one.`, blocked: true };
    return { key: "live", chip: "Live", line: `${at}, updates every ${QUOTE_EVERY[gw.kind] / 1000} seconds.` };
  }

  // ---- drawing

  // The day all legs expire, or that they do not share one.
  function legDays() {
    const days = [...new Set(gw.legs.map((l) => l.expiry))].sort();
    return days.length === 1 ? `expires ${expLabel(days[0])}` : `different expiries: ${days.map(expLabel).join(", ")}`;
  }

  function renderBox() {
    const other = isOther();
    const l = gw.legs[0] || {};
    const one = gw.legs.length === 1;
    const stk = isStock();
    const kind = other || stk ? instrumentKind(gw.inst) : "option";
    byId("gw-title").textContent = one && !other && !stk ? `${desk.symbol} ${expLabel(l.expiry)} ${num(l.strike)} ${KINDS[l.kind]}` : gw.title;
    const word = { stock: "Stock", option: "Option", future: "Future", index: "Index" }[kind] || "Instrument";
    const lotLine = kind === "stock" ? "" : gw.lotKnown ? `1 lot is ${num(gw.lot)}` : "Lot size not known here, so check the quantity";
    byId("gw-sub").textContent = (other || stk ? [one ? (stk && kind === "option" ? "Stock option" : word) : `${gw.legs.length} legs`, gw.inst.exchange, gw.inst.expiry && gw.legs.every((x) => !x.inst || x.inst.expiry === gw.inst.expiry) ? `expires ${expLabel(String(gw.inst.expiry).slice(0, 10))}` : "", lotLine]
      : [one ? "Index option" : `${gw.legs.length} legs`, gw.source === "basket" || gw.source === "algo" ? gw.title : "", one ? "" : legDays(), lotLine]).filter(Boolean).join(" · ");
    for (const id of ["gw-hold-wrap", "gw-trail-wrap", "gw-gtt-wrap", "gw-levels-more"]) byId(id).hidden = other;
    // a stock's option goes into a basket on its own chain
    byId("gw-basket").hidden = other || (stk && !gw.kept);
    byId("gw-basket").textContent = gw.source === "basket" ? "Update basket" : "Add to basket";
    byId("gw-groww").hidden = other;
    if (stk && !one) byId("gw-gtt-wrap").hidden = true;
    byId("gw-options-label").textContent = other ? "Add a note for the journal" : stk && !one ? "Add a note for the journal" : "Open it later, or add a note";
    const a = app();
    const groww = a && a.ui.groww && a.ui.groww.status;
    const g = byId("gw-groww");
    // on a stock order the button says why when it can't go: a phone shows no title
    g.classList.toggle("plain", stk);
    const away = !stk && a && !a.growwHere();   // another index's order: it can't go from this page
    g.textContent = stk ? "Send to Groww, real money" : away ? "Real orders: Nifty page only" : "Send to Groww";
    g.disabled = !stk && (away || !(groww && groww.connected));
    g.title = away ? a.GROWW_ELSEWHERE : stk ? "Checks it with Groww first. Nothing is placed until you confirm there." : groww && groww.connected ? "Checks margin on Groww and shows the orders. Nothing is placed until you confirm there." : "Groww is not connected. Connect it on the Groww orders page.";
    drawQuote();
    renderLegs();
    drawRisk();
    drawLevels();
    renderVerdict();
    drawFoot();
  }

  function drawQuote() {
    const box = byId("gw-quote");
    if (byId("gw-backdrop").hidden) return;
    const st = priceState();
    const q = gw.quote || {};
    box.dataset.state = st.key;
    const chip = el("span", `gw-state ${st.key}`, st.chip);
    const parts = [];
    if (gw.legs.length === 1 && isNum(q.price)) {
      const top = el("div", "gw-quote-top");
      top.append(el("span", "gw-quote-price", rs(q.price, 2)), chip);
      parts.push(top);
      const sides = el("div", "gw-quote-sides");
      const cell = (k, v) => { const d = el("div"); d.append(el("span", "", k), el("b", "", v)); return d; };
      if (q.bid && q.ask) {
        const gap = q.ask - q.bid;
        sides.append(cell("Buyers pay", rs(q.bid, 2)), cell("Sellers ask", rs(q.ask, 2)),
          cell("Gap", `${rs(gap, 2)} (${num(gap / ((q.ask + q.bid) / 2) * 100, 1)}%)`));
        if (q.last && Math.abs(q.last - q.price) >= 0.01) sides.append(cell("Last trade", rs(q.last, 2)));
      } else if (gw.quote && q.mode !== "stored") {
        sides.append(el("div", "note", q.mode === "sim" ? "Simulated prices have no buying and selling price." : "The broker sent no buying or selling price, so this is the last trade."));
      }
      parts.push(sides);
    } else {
      const top = el("div", "gw-quote-top");
      if (gw.legs.length > 1 && isNum(q.spot)) top.append(el("span", "gw-quote-spot", `${desk.label} ${num(q.spot, 2)}`));
      top.append(chip);
      parts.push(top);
    }
    const line = el("div", "note gw-price-note", st.line + (q.missing ? ` ${q.missing} leg${q.missing === 1 ? " is" : "s are"} not in the chain, so check the price.` : ""));
    if (st.blocked && gw.legs.length === 1 && isNum(q.price) && !gw.legs[0].entry_typed) {
      line.append(" ", btn(`Use ${rs(q.price, 2)} anyway`, () => typePrice(0, q.price), "linkish"));
    }
    parts.push(line);
    box.replaceChildren(...parts);
  }

  // One row per leg. The rows stay while prices move, so a box you are typing in is never drawn over.
  function renderLegs() {
    const box = byId("gw-legs");
    box.classList.toggle("one", gw.legs.length === 1);
    gw.rows = gw.legs.map((l, i) => {
      const row = el("div", "gw-leg");
      const seg = el("div", "seg small gw-side");
      seg.setAttribute("role", "group");
      seg.setAttribute("aria-label", "Buy or sell");
      const mk = (side, text) => {
        const b = btn(text, () => { if (l.side === side) return; l.side = side; orderChanged(); }, side === "direct" ? "is-buy" : "is-sell");
        b.setAttribute("aria-selected", String(l.side === side));
        return b;
      };
      seg.append(mk("direct", "Buy"), mk("inverse", "Sell"));
      const name = el("div", "gw-leg-name", isOther() || isStock() ? l.name : `${expLabel(l.expiry)} ${num(l.strike)} ${KINDS[l.kind]}`);
      // quantity
      const qty = el("label", "gw-field");
      qty.append(el("span", "", gw.unitWord));
      const step = el("div", "gw-step");
      const ui = el("input");
      ui.type = "number"; ui.min = "1"; ui.max = "100000"; ui.step = "1"; ui.inputMode = "numeric"; ui.value = String(l.units);
      ui.setAttribute("aria-label", gw.unitWord);
      const setUnits = (n) => { const v = Math.min(100000, Math.max(1, Math.round(Number(n)) || 1)); const was = l.units; l.units = v; ui.value = String(v); if (v !== was) unitsChanged(v / was); };
      ui.addEventListener("change", () => setUnits(ui.value));
      step.append(btn("−", () => setUnits(l.units - 1), "quiet", "One less"), ui, btn("+", () => setUnits(l.units + 1), "quiet", "One more"));
      const units = el("small");
      qty.append(step, units);
      // price
      const price = el("label", "gw-field");
      price.append(el("span", "", "Price"));
      const pi = el("input");
      pi.type = "number"; pi.min = "0"; pi.step = "0.05"; pi.inputMode = "decimal";
      pi.setAttribute("aria-label", "Price");
      pi.addEventListener("change", () => (pos(pi.value) ? typePrice(i, Number(pi.value)) : marketPrice(i)));
      const under = el("small");
      price.append(pi, under);
      row.append(seg, name, qty, price);
      if (gw.legs.length > 1) row.append(btn("×", () => { gw.legs.splice(i, 1); orderChanged(); }, "quiet row-btn gw-leg-x", "Remove this leg"));
      return { row, units, pi, under };
    });
    box.replaceChildren(...gw.rows.map((r) => r.row));
    patchRows();
  }

  function patchRows() {
    gw.rows.forEach((r, i) => {
      const l = gw.legs[i];
      if (!l) return;
      if (document.activeElement !== r.pi) r.pi.value = pos(l.entry) ? String(Number(l.entry.toFixed(2))) : "";
      r.units.textContent = gw.unitWord === "Lots" ? `${num(l.units * gw.lot)} units` : "";
      r.under.replaceChildren();
      if (l.entry_typed) r.under.append("Typed. ", btn("Follow the market", () => marketPrice(i), "linkish"));
      else r.under.append(l.missing ? "Not in the chain" : "Follows the market");
    });
  }

  function typePrice(i, v) {
    const l = gw.legs[i];
    l.entry = v;
    l.entry_typed = true;
    afterPrice();
  }
  function marketPrice(i) {
    const l = gw.legs[i];
    l.entry_typed = false;
    if (isOther()) l.entry = gw.quote ? gw.quote.price : 0;
    else if (isNum(l.market)) l.entry = l.market;
    quoteNow();
    afterPrice();
  }
  function afterPrice() {
    drawQuote();
    patchRows();
    if (isOther()) { drawRisk(); drawLevels(); } else refreshGateway();
    drawFoot();
  }
  function unitsChanged(times) {
    if (isOther()) {
      // the stop and the target stay at the same price of the option, so their rupees grow with the order
      for (const id of ["gw-sl", "gw-target"]) { const v = Number(byId(id).value); if (v) byId(id).value = String(Math.round(v * times)); }
      patchRows();
      drawRisk();
      drawLevels();
      drawFoot();
      return;
    }
    orderChanged();
  }
  // A different order: a stop or target typed for the old one no longer fits.
  function orderChanged() {
    gw.sl = null;
    gw.target = null;
    gw.fromBasket = false;
    if (isStock()) gw.tradeTitle = gw.legs.length && gw.tradeTitle && gw.legs.every((l) => l.side === l.side0) ? gw.tradeTitle : null;
    if (isOther()) { byId("gw-sl").value = ""; byId("gw-target").value = ""; }
    renderBox();
    if (!isOther()) refreshGateway();
  }

  // ---- what it costs and what can go wrong

  const legQty = (l) => l.units * gw.lot;
  // What the order pays (+) or takes in (−) at the prices shown.
  function premium() {
    return gw.legs.reduce((s, l) => s + (buying(l) ? 1 : -1) * (Number(l.entry) || 0) * legQty(l), 0);
  }
  function gapCost() {
    const src = isOther() ? [{ bid: gw.quote && gw.quote.bid, ask: gw.quote && gw.quote.ask, units: gw.legs[0].units }] : gw.legs;
    if (!src.every((l) => l.bid && l.ask)) return null;
    return src.reduce((s, l) => s + (l.ask - l.bid) * l.units * gw.lot, 0);
  }

  function otherRisk() {
    const l = gw.legs[0];
    const r = gw.inst;
    const kind = instrumentKind(r);
    const px = Number(l.entry) || 0;
    const qty = legQty(l);
    const call = String(r.option_type).toUpperCase() === "CE";
    const strike = Number(r.strike);
    const total = px * qty;
    if (!px) return [];
    const out = [];
    if (buying(l)) {
      out.push(["You pay", rs(total, 0)], ["Most you can lose", rs(total, 0)]);
      if (kind === "option" && strike) out.push(["Breaks even at", num(call ? strike + px : strike - px, 2)]);
    } else {
      out.push([kind === "option" ? "You receive" : "Sold for", rs(total, 0)]);
      out.push(["Most you can lose", kind === "option" && !call && strike ? rs(Math.max(0, strike - px) * qty, 0) : "No limit"]);
      if (kind === "option" && strike) out.push(["Breaks even at", num(call ? strike + px : strike - px, 2)]);
    }
    return out;
  }

  function statRow(rows) {
    const box = el("div", "gw-stats");
    for (const [label, value] of rows) { const s = el("div"); s.append(el("span", "", label), el("b", "", value)); box.append(s); }
    return box;
  }

  function drawRisk() {
    const risk = byId("gw-risk");
    const gap = gapCost();
    const gapRow = gap === null ? [] : [["Lost to the price gap", rs(gap, 0)]];
    if (isOther()) {
      const rows = otherRisk();
      risk.replaceChildren(rows.length ? statRow(rows.concat(gapRow)) : el("div", "note", "What it costs shows once there is a price."));
      return;
    }
    const p = gw.preview;
    if (!p) { risk.replaceChildren(el("div", "note", "Working out margin, most profit and most loss…")); return; }
    risk.replaceChildren(statRow([
      ["Most you can make", isNum(p.max_profit) ? rs(p.max_profit, 0) : "No limit"],
      ["Most you can lose", isNum(p.max_loss) ? rs(Math.abs(p.max_loss), 0) : "No limit"],
      ["Margin, estimated", rs(p.margin_required, 0)]].concat(isStock() ? stockBreakEven() : [], gapRow)));
  }

  // The price of the stock at which a one-option order ends level.
  function stockBreakEven() {
    const l = gw.legs[0];
    if (gw.legs.length !== 1 || instrumentKind(l.inst) !== "option" || !pos(l.entry) || !Number(l.inst.strike)) return [];
    return [["Breaks even at", num(Number(l.inst.strike) + (String(l.inst.option_type).toUpperCase() === "CE" ? 1 : -1) * l.entry, 2)]];
  }

  function levelsNow() {
    const p = gw.preview || {};
    if (isStock()) {
      // 0: "None" was picked, so there is no stop (or target)
      const of = (own, given) => (own === 0 ? null : own !== null ? own : isNum(given) ? given : null);
      return { sl_gd: of(gw.sl, p.sl_gd), target_gd: of(gw.target, p.target_gd), trailing_sl: byId("gw-trail").checked };
    }
    const sl = -Math.abs(Number(byId("gw-sl").value)) || (isOther() ? null : p.sl_gd);
    const tg = Math.abs(Number(byId("gw-target").value)) || (isOther() ? null : p.target_gd);
    return { sl_gd: isNum(sl) ? sl : null, target_gd: isNum(tg) ? tg : null, trailing_sl: byId("gw-trail").checked };
  }

  // The price of a one-leg order at which it has made this many rupees.
  function priceAt(gd) {
    if (gw.legs.length !== 1 || !isNum(gd)) return null;
    const l = gw.legs[0];
    if (!pos(l.entry)) return null;
    return l.entry + (buying(l) ? 1 : -1) * gd / legQty(l);
  }

  function drawLevels() {
    const p = gw.preview;
    const sl = byId("gw-sl");
    const tg = byId("gw-target");
    const other = isOther();
    if (!other) {
      const show = (v) => (isNum(v) && (v !== 0 || !isStock()) ? String(Math.round(Math.abs(v))) : "");
      if (document.activeElement !== sl) sl.value = show(gw.sl !== null ? gw.sl : p && p.sl_gd);
      if (document.activeElement !== tg) tg.value = show(gw.target !== null ? gw.target : p && p.target_gd);
      byId("gw-levels-note").textContent = p ? (gw.fromBasket && (gw.sl !== null || gw.target !== null) ? "SL and target as the basket showed them. " : "") + levelsNote(p) : "";
    }
    const lv = levelsNow();
    const l = gw.legs[0] || {};
    const total = Math.abs((Number(l.entry) || 0) * legQty(l));
    const chips = (id, fracs, input, key) => {
      const box = byId(id);
      if (!(other || isStock()) || !total) { box.replaceChildren(); return; }
      const none = () => {
        input.value = "";
        if (!isStock()) { setLevel(key); return; }
        gw[key] = 0;
        drawLevels();
        levelsEdited();
      };
      box.replaceChildren(...fracs.map((f) => btn(`${num(f * 100)}%`, () => { input.value = String(Math.round(total * f)); setLevel(key); }, "gw-chip", `${rs(total * f, 0)}, ${num(f * 100)}% of the order's value`)),
        btn("None", none, "gw-chip"));
    };
    const shares = (other || isStock()) && instrumentKind(gw.inst) === "stock";
    const sig = `${gw.open}|${total}|${gw.kind}`;
    if (sig !== gw.chipSig) {
      gw.chipSig = sig;
      chips("gw-sl-chips", shares ? [0.02, 0.05] : [0.25, 0.5], sl, "sl");
      chips("gw-target-chips", shares ? [0.05, 0.1] : [0.5, 1], tg, "target");
    }
    const at = (id, gd, what) => {
      const n = byId(id);
      if (gd === null) { n.textContent = other || (isStock() && gw.legs.some((l) => pos(l.entry))) ? `No ${what}: only you close it.` : ""; return; }
      const x = priceAt(gd);
      n.textContent = x === null ? "" : x <= 0 ? "That is past a price of zero, so it can't be reached." : `At a price of ${rs(x, 2)}.`;
    };
    at("gw-sl-at", lv.sl_gd, "stop");
    at("gw-target-at", lv.target_gd, "target");
  }
  function setLevel(key) {
    if (isOther()) { drawLevels(); drawFoot(); return; }
    // a stop is a loss: 1500 means −1500; an emptied box goes back to the suggestion
    const v = Math.abs(Number(byId(key === "sl" ? "gw-sl" : "gw-target").value));
    if (key === "sl") gw.sl = v ? -v : null; else gw.target = v || null;
    gw.fromBasket = false;
    drawLevels();
    levelsEdited();
  }

  // Where the suggested SL and target come from, in a sentence or two.
  function levelsNote(p) {
    const l = p.levels;
    if (!l) return `Suggested from the most you can make and lose: a stop at ${signed(p.sl_gd)} and a target at ${signed(p.target_gd)} rupees on the whole order. Change them before you send.`;
    const over = l.to_expiry ? "by expiry" : { intraday: l.next_session ? "in the next session" : "in what is left of today",
      btst: l.next_session ? "by the end of the session after next" : "by tomorrow's close", swing: "over the next 3 sessions" }[l.holding];
    const name = isStock() ? "the stock" : desk.label;
    const Name = isStock() ? "The stock" : desk.label;
    const places = isStock() && l.spot < 1000 ? 1 : 0;
    const swing = `${Name} normally moves about ${num(l.swing_points, isStock() && l.swing_points < 10 ? 1 : 0)} ${isStock() ? "rupees" : "points"} either way ${over}${l.usual_iv ? ", taking a usual 30% a year because there is no option price to read it from" : ""}. `;
    const oneWay = isNum(l.nifty_sl) && isNum(l.nifty_target);
    const why = oneWay
      ? `The stop, ${signed(p.sl_gd)} (${name} near ${num(l.nifty_sl, places)}), is half of what that move costs if it goes against you. The target, ${signed(p.target_gd)} (${name} near ${num(l.nifty_target, places)}), is what it makes if it goes your way. `
      : `The stop, ${signed(p.sl_gd)}, is half of the worst result between that move and a quiet market. The target, ${signed(p.target_gd)}, is the best result. `;
    return `${swing}${why}Charges and slippage are about ₹${num(l.costs)}. You can type your own.`;
  }

  function renderVerdict() {
    const box = byId("gw-verdict");
    box.replaceChildren();
    if (isOther()) {
      box.append(el("div", "note", "The desk's checker only reads options on the index you are on, so it has no answer here. Judge this one by the figures above."));
      return;
    }
    if (isStock()) { renderOdds(box); return; }
    const v = gw.verdict;
    if (!v) { box.append(el("div", "note", "Checking the order…")); return; }
    if (v.error) { box.append(el("div", "note", v.error)); return; }
    box.append(el("div", "gw-say " + (v.take ? "yes" : "no"), v.take ? "Yes, the checker would take it" : "No, the checker would avoid it"));
    const n = v.numbers || {};
    box.append(statRow([
      ["Chance of profit", isNum(n.prob_profit) ? `${num(n.prob_profit * 100)}%` : "–"],
      ["Chance the stop hits", isNum(n.prob_sl) ? `${num(n.prob_sl * 100)}%` : "–"],
      ["Average result", isNum(n.expected_value) ? `${n.expected_value < 0 ? "−" : "+"}${rs(Math.abs(n.expected_value), 0)}` : "–"],
      ["Worst case", isNum(n.worst_case) ? `${n.worst_case < 0 ? "−" : "+"}${rs(Math.abs(n.worst_case), 0)}` : "–"],
    ]));
    const why = [...new Set([].concat(v.breaches || [], (!v.take && v.reasons) || []))].slice(0, 4);
    if (why.length) { const ul = el("ul", "gw-why-list"); for (const w of why) ul.append(el("li", "", w)); box.append(ul); }
  }

  // A stock order's chances. No model says yes or no to one, and the box says so.
  function renderOdds(box) {
    const p = gw.preview;
    if (!p) { box.append(el("div", "note", "Working out the chances…")); return; }
    if (!p.odds) { box.append(el("div", "note", p.why || "There are no chances to show for this order.")); return; }
    const o = p.odds, lv = levelsNow();
    const money = (v) => (isNum(v) ? `${v < 0 ? "−" : "+"}${rs(Math.abs(v), 0)}` : "–");
    box.append(statRow([
      ["Chance of profit", `${num(o.prob_profit * 100)}%`],
      ["Chance the stop hits", lv.sl_gd === null ? "No stop" : `${num(o.prob_sl * 100)}%`],
      ["Average result", money(o.expected_value)],
      ["Worst in 100", money(o.worst_case)],
    ]), el("div", "note", `No model has passed the test for stocks, so there is no yes or no here. These chances come from ${p.levels && p.levels.usual_iv ? "a usual move of 30% a year" : "the option's own IV"} over the time you picked, after charges.`));
  }

  // Can it be placed now? The reason when it cannot.
  function notReady() {
    if (!gw.legs.length) return "No leg to trade";
    if (gw.legs.some((l) => !pos(l.entry))) return gw.quote || gw.failedAt ? "Type a price first" : "Waiting for a price";
    if (priceState().blocked && !gw.legs.every((l) => l.entry_typed)) return "Waiting for a fresh price";
    return "";
  }

  function drawFoot() {
    if (byId("gw-backdrop").hidden) return;
    const why = notReady();
    const sum = byId("gw-foot-sum");
    const p = premium();
    const one = gw.legs.length === 1;
    const l = gw.legs[0] || {};
    const gtt = !isOther() && byId("gw-use-gtt").checked;
    sum.replaceChildren(el("span", "", why || (p >= 0 ? "You pay" : "You receive")), el("b", "", why ? "" : rs(Math.abs(p), 0)));
    sum.classList.toggle("wait", !!why);
    const b = byId("gw-sim");
    b.disabled = !!why || gw.busy;
    b.textContent = gw.busy ? "Placing…" : gtt ? "Set it to open later" : one ? `${buying(l) ? "Buy" : "Sell"} in simulator` : "Place in simulator";
    b.classList.toggle("is-sell", one && !gtt && !buying(l));
  }

  // ---- the index order's risk and verdict

  // quiet: a refresh for moved prices, which keeps the last risk and verdict on screen until the new ones come
  async function refreshGateway(quiet) {
    const a = app();
    if (!a || !gw.legs.length || isOther() || byId("gw-backdrop").hidden) return;
    const seq = ++gw.seq;
    gw.previewAt = Date.now();
    if (!quiet) {
      gw.preview = null;
      gw.verdict = null;
      renderVerdict();
      drawRisk();
      drawLevels();
    }
    const rules = gw.exit || {};
    const holding = byId("gw-hold").value || "intraday";
    if (isStock()) { await refreshStock(seq, quiet); return; }
    const preview = await a.getJson("/data/simlab", {
      method: "POST", headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ action: "preview_basket", legs: gw.legs, unit_multiple: gw.lot, holding, sl_multiple: rules.sl_multiple, target_fraction: rules.target_fraction }),
    }).catch((e) => ({ error: e.message }));
    if (seq !== gw.seq) return;
    gw.preview = preview && !preview.error ? preview : null;
    gwAlert(preview && preview.error ? "Could not work out the risk: " + preview.error : "", "err");
    drawRisk();
    drawLevels();
    await refreshVerdict(seq);
  }

  const stockOrderLegs = () => gw.legs.map((l) => ({ instrument: Object.assign({}, l.inst, gw.lotKnown && gw.unitWord === "Lots" ? { lot_size: gw.lot } : {}), side: buying(l) ? "buy" : "sell", qty: legQty(l), entry: l.entry, entry_typed: !!l.entry_typed }));

  // A stock order's margin, limits, suggested levels and chances, from the server. The chances are for the levels shown.
  async function refreshStock(seq) {
    if (!gw.legs.every((l) => pos(l.entry))) return;
    const body = { action: "preview", legs: stockOrderLegs(), holding: byId("gw-hold").value || "intraday" };
    if (gw.sl) body.sl_gd = gw.sl;
    if (gw.target) body.target_gd = gw.target;
    const p = await app().askStocks(body).catch((e) => ({ error: e.message }));
    if (seq !== gw.seq) return;
    gw.preview = p.error ? null : p;
    gwAlert(p.error ? "Could not work out the risk: " + p.error : "", "err");
    drawRisk();
    drawLevels();
    renderVerdict();
  }

  // The verdict: the desk's entry evaluator on these legs as a custom strategy, on their own expiry, judged on the SL
  // and target shown and the holding time chosen.
  async function refreshVerdict(seq) {
    const a = app();
    const expiry = gw.legs[0].expiry;
    const body = a.requestBody("none");
    // On the Simulation and Groww pages the desk's own source is not a market: judge on the market the
    // simulator follows (live or practice), without stepping it.
    if (!["synthetic", "live", "stored"].includes(a.ui.mode)) {
      body.source = { mode: a.ui.simlabPrevMode === "synthetic" ? "synthetic" : "live", action: "none" };
    }
    body.custom = { legs: gw.legs.map((l) => ({ kind: l.kind, side: l.side, strike: l.strike, units: l.units, entry: isNum(l.entry) && l.entry > 0 ? l.entry : "" })),
      exit: Object.assign({ sl_multiple: 0.5, target_fraction: 0.5, time_exit_minutes: 30 }, gw.exit || {}) };
    body.evaluate = { key: "custom", holding: byId("gw-hold").value || "intraday" };
    if (gw.preview) {
      const lv = levelsNow();
      body.evaluate.levels = { sl_gd: lv.sl_gd, target_gd: lv.target_gd };
    }
    body.strategy_expiry = expiry;
    const verdict = await a.getJson("/data/view", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) })
      .then((d) => {
        const mixed = gw.legs.some((l) => l.expiry !== expiry);
        if (!d.evaluation) return { error: "The checker needs some market history first." };
        const v = Object.assign({}, d.evaluation);
        if (mixed && !v.error) v.reasons = ["legs have different expiries: judged on the first leg's expiry"].concat(v.reasons || []);
        return v;
      })
      .catch((e) => ({ error: "The checker could not answer: " + e.message }));
    if (seq !== gw.seq) return;
    gw.verdict = verdict;
    renderVerdict();
  }

  // The SL or target was typed over: judge the order again on them.
  function levelsEdited() {
    if (isStock()) { refreshStock(++gw.seq); return; }
    if (!gw.preview) return;
    gw.verdict = null;
    renderVerdict();
    refreshVerdict(++gw.seq);
  }

  // What the box said when the trade was taken, kept with the trade for the journal.
  function adviceNow(lv) {
    const v = gw.verdict || {};
    const n = v.numbers || {};
    const p = gw.preview || {};
    const out = Object.assign({ via: "gateway" }, isStock() && gw.advice ? gw.advice : {});
    if (isNum(lv.sl_gd)) out.sl_gd = lv.sl_gd;
    if (isNum(lv.target_gd)) out.target_gd = lv.target_gd;
    const why = byId("gw-why").value.trim();
    if (why) out.why = why;
    if (isStock()) {
      for (const [k, x] of Object.entries(p.odds || {})) if (["prob_profit", "prob_sl", "expected_value", "worst_case"].includes(k) && isNum(x)) out[k] = x;
    } else if (v.error) out.verdict_error = String(v.error);
    else if (typeof v.take === "boolean") {
      out.take = v.take;
      if (v.side) out.side = v.side;
      for (const k of ["prob_profit", "prob_sl", "expected_value", "worst_case"]) if (isNum(n[k])) out[k] = n[k];
      const rs2 = [...new Set([].concat(v.breaches || [], v.reasons || []))].filter((r) => typeof r === "string").slice(0, 5);
      if (rs2.length) out.reasons = rs2;
    }
    if (isNum(p.sl_gd)) out.suggested_sl = p.sl_gd;
    if (isNum(p.target_gd)) out.suggested_target = p.target_gd;
    return out;
  }

  // ---- placing it

  async function placeOther(lv) {
    const l = gw.legs[0];
    const qty = legQty(l);
    const side = buying(l) ? "buy" : "sell";
    // the stop and the target go both ways: as rupees, worked out again on the price it really opens at, and as the
    // price shown here for a server that only knows prices
    const level = (gd) => { const x = priceAt(gd); return x && x > 0 ? Math.round(x * 100) / 100 : null; };
    const inst = Object.assign({}, gw.inst, gw.lotKnown && gw.unitWord === "Lots" ? { lot_size: gw.lot } : {});
    const res = await outrightCall({ action: "outright_execute", instrument: inst, side, qty, price: l.entry, price_typed: !!l.entry_typed,
      sl_price: level(lv.sl_gd), target_price: level(lv.target_gd), sl_rs: lv.sl_gd === null ? null : Math.abs(lv.sl_gd), target_rs: lv.target_gd,
      title: `${side === "buy" ? "Buy" : "Sell"} ${gw.title}`, advice: adviceNow(lv) });
    const all = (res.outrights && res.outrights.positions) || [];
    const p = (res.trade_id && all.find((x) => x.trade_id === res.trade_id)) || all[all.length - 1] || {};
    ox.fresh = p.trade_id || null;
    app().setNotice(`${side === "buy" ? "Bought" : "Sold"} ${num(qty)} ${gw.title} in the simulator at ${rs(p.entry, 2)}.`);
  }

  async function placeStock(lv) {
    const a = app();
    // pressed before the suggested stop and target came: wait for them, so the trade is not left without a stop unasked
    if (!gw.preview) { await refreshStock(++gw.seq); lv = levelsNow(); }
    const l = gw.legs[0];
    const one = gw.legs.length === 1;
    const side = buying(l) ? "buy" : "sell";
    const title = gw.tradeTitle || (one ? `${side === "buy" ? "Buy" : "Sell"} ${l.name}` : gw.title);
    if (one && byId("gw-use-gtt").checked) {
      const val = Number(byId("gw-gtt-value").value);
      if (!Number.isFinite(val) || val <= 0) { byId("gw-options").open = true; throw new Error("type the price that should open it"); }
      const s = stockOrderLegs()[0];
      await a.stockCall({ action: "place_gtt", title, trigger_type: byId("gw-gtt-type").value, trigger_value: val, instrument: s.instrument, side, qty: s.qty,
        sl_gd: lv.sl_gd, target_gd: lv.target_gd, trailing_sl: lv.trailing_sl, advice: adviceNow(lv) });
      a.setNotice(`${title} will open in the Stocks simulator when the price is reached.`);
      return;
    }
    const res = await a.stockCall({ action: "execute", title, legs: stockOrderLegs(), sl_gd: lv.sl_gd, target_gd: lv.target_gd, trailing_sl: lv.trailing_sl, advice: adviceNow(lv) });
    a.ui.stockFresh = res.trade_id;
    a.ui.simlabBook = "open";
    const p = res.positions.find((x) => x.trade_id === res.trade_id);
    a.setNotice(one && p ? `${side === "buy" ? "Bought" : "Sold"} ${num(p.legs[0].qty)} ${l.name} in the Stocks simulator at ${rs(p.legs[0].entry, 2)}.` : `${title} is open in the Stocks simulator.`);
  }

  async function placeIndex(lv) {
    const a = app();
    const live = a.orderLive ? a.orderLive() : a.ui.mode === "live";
    if (byId("gw-use-gtt").checked) {
      const val = Number(byId("gw-gtt-value").value);
      if (!Number.isFinite(val) || val <= 0) { byId("gw-options").open = true; throw new Error("type the price that should open it"); }
      await a.simlabCall({ action: "place_gtt", title: gw.title, trigger_type: byId("gw-gtt-type").value, trigger_value: val,
        legs: gw.legs, sl_gd: lv.sl_gd, target_gd: lv.target_gd, trailing_sl: lv.trailing_sl, unit_multiple: gw.lot });
      a.setNotice(`${gw.title} will open in the simulator when the price is reached.`);
      return;
    }
    await a.simlabCall({ action: "execute", title: gw.title, legs: gw.legs, source_mode: live ? "live" : "synthetic", unit_multiple: gw.lot,
      live_mode: live, sl_gd: lv.sl_gd, target_gd: lv.target_gd, trailing_sl: lv.trailing_sl, advice: adviceNow(lv),
      holding: byId("gw-hold").value || "intraday" });
    a.setNotice(`${gw.title} is open in the simulator.`);
  }

  async function executeSim() {
    if (gw.busy || notReady()) return;
    const other = isOther();
    const lv = levelsNow();
    gw.busy = true;
    gwAlert("");
    drawFoot();
    try {
      const stk = isStock();
      if (stk) await placeStock(lv); else if (other) await placeOther(lv); else await placeIndex(lv);
      gw.busy = false;
      if (gw.placed) gw.placed();
      else if (!stk && gw.source === "basket" && app().clearBasket) app().clearBasket();
      closeGateway();
      // the trade is in its own side's simulator, wherever the order was opened from
      const notice = byId("notice").textContent;
      if (window.deskSetArea) window.deskSetArea(stk ? "stocks" : "fno");
      if (window.deskShowPage) window.deskShowPage("simulation");
      if (notice) app().setNotice(notice);
      if (stk) showStockTrade(); else if (other) showOutrights();
    } catch (e) {
      gw.busy = false;
      gwAlert("It was not placed: " + e.message, "err");
      drawFoot();
    }
  }

  // Why this stock order can't go to Groww as it stands.
  function growwStop() {
    const st = priceState();
    if (st.key === "sim") return "This is a made-up price, so it can't go to Groww. Open the live option chain.";
    if (byId("gw-use-gtt").checked) return "Groww gets the order at once. Untick \"open it later\" to send it, or keep it in the simulator.";
    if (instrumentKind(gw.inst) === "option" && !gw.lotKnown) return "The lot size isn't known here, so this can't go to Groww.";
    const why = notReady();
    return why ? `${why}, then send it to Groww.` : "";
  }

  // A stock order to Groww: its connection is asked again each time, and the Groww window checks the margin and shows
  // the order. Nothing is placed until Confirm there, and the server takes no order unless real orders are on.
  async function stockToGroww() {
    const a = app();
    const stop = growwStop();
    if (stop) { gwAlert(stop, "err"); return; }
    const mine = gw.open;
    gwAlert("Asking Groww…", "ok");
    const st = await a.getJson("/data/groww?book=stocks").then((v) => v.status).catch((e) => ({ error: e.message }));
    if (mine !== gw.open) return;
    if (!st || !st.connected) {
      gwAlert(st && st.error ? `Groww could not be asked: ${st.error}. Nothing was sent.` : "Groww is not connected. Connect it in Settings, then send this again. Nothing was sent.", "err");
      return;
    }
    const l = gw.legs[0];
    const job = { legs: stockOrderLegs(), shares: instrumentKind(gw.inst) === "stock", title: gw.legs.length === 1 ? `${buying(l) ? "Buy" : "Sell"} ${l.name}` : gw.title, levels: levelsNow(), placed: gw.placed };
    closeGateway();
    a.openGrowwWindow(job);
  }

  function executeGroww() {
    if (isStock()) { stockToGroww(); return; }
    const a = app();
    if (!a.growwHere()) { gwAlert(`${a.GROWW_ELSEWHERE} Nothing was sent.`, "err"); return; }
    const st = a.ui.groww && a.ui.groww.status;
    if (!st || !st.connected) {
      gwAlert("Groww is not connected. Connect it on the Groww orders page; nothing was sent.", "err");
      return;
    }
    const lv = levelsNow();
    // The Groww window works on the basket: the gateway's legs become the basket, then Groww checks margin and
    // shows the orders. Nothing is placed until you press Confirm there.
    a.loadBasket(gw.legs, gw.title, gw.exit, lv);
    closeGateway();
    a.openGrowwWindow(null);
  }

  function setupGateway() {
    if (!byId("gw-backdrop")) return;
    byId("gw-close").addEventListener("click", closeGateway);
    byId("gw-sim").addEventListener("click", executeSim);
    byId("gw-groww").addEventListener("click", executeGroww);
    byId("gw-basket").addEventListener("click", () => {
      if (gw.kept) { gw.kept(gw.legs.map((l) => ({ instrument: l.inst, side: l.side, units: l.units }))); closeGateway(); return; }
      const lv = levelsNow(), again = gw.source === "basket";
      app().loadBasket(gw.legs, gw.title, gw.exit, lv, !again);   // the basket itself is replaced, not added to itself
      closeGateway();
      if (!again) app().setNotice(`${gw.title} added to the ${desk.label} basket, beside the option chain and on the Strategies page.`);
    });
    byId("gw-use-gtt").addEventListener("change", () => {
      byId("gw-gtt-row").hidden = !byId("gw-use-gtt").checked;
      const v = byId("gw-gtt-value");
      const a = app();
      if (!v.value && a && a.ui.data) v.placeholder = String(Math.round(a.ui.data.spot || 0));
      drawFoot();
    });
    for (const [id, key] of [["gw-sl", "sl"], ["gw-target", "target"]]) {
      byId(id).addEventListener("change", () => setLevel(key));
      byId(id).addEventListener("input", () => { if (isOther()) drawLevels(); });
    }
    byId("gw-hold").addEventListener("change", () => {
      gw.sl = null; gw.target = null; gw.fromBasket = false;
      const a = app();
      if (a && a.setOrderHold) a.setOrderHold(byId("gw-hold").value);   // the basket follows the same choice
      refreshGateway();
    });
    document.addEventListener("keydown", (e) => { if (e.key === "Escape" && !byId("gw-backdrop").hidden) closeGateway(); });
    byId("gw-backdrop").addEventListener("pointerdown", (e) => { if (e.target === byId("gw-backdrop")) closeGateway(); });
  }

  // ---------------------------------------------------------------- other instruments' trades on the Simulation page

  // fresh: the trade just placed, shown first and marked. edit: the trade whose stop, target or price is being typed.
  const ox = { timer: null, fresh: null, edit: null, view: null, failed: "" };

  async function outrightCall(payload) {
    const res = await app().getJson("/data/simlab", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(payload) });
    const a = app();
    if (a.ui.simlab) a.ui.simlab.outrights = res.outrights;
    ox.failed = "";
    renderOutrights(res.outrights);
    return res;
  }

  function showStockTrade() {
    app().loadStockLab();   // drawn again with the new trade marked
    setTimeout(() => {
      const card = byId("simlab-pos-" + app().ui.stockFresh);
      if (card && card.offsetParent !== null) card.scrollIntoView({ block: "center", behavior: "smooth" });
    }, 60);
  }

  function showOutrights() {
    setTimeout(() => {
      const card = byId("ox-card");
      if (card && !card.hidden && card.offsetParent !== null) card.scrollIntoView({ block: "start", behavior: "smooth" });
    }, 60);
  }

  // How sure a trade's price is: live, simulated, typed, or too old to trust (stops wait on it).
  function tradePrice(p) {
    if (p.price_source === "sim") return { key: "sim", text: `Simulated, ${clock(p.last_ts)}` };
    if (p.price_source !== "live") return { key: "typed", text: `Typed at ${clock(p.last_ts)}` };
    const age = (Date.now() - Date.parse(p.last_ts)) / 1000;
    if (!pricesOpen(ox.view)) return { key: "closed", text: `Last price, ${clock(p.last_ts)}` };
    if (age > 60) return { key: "old", text: `Old price, from ${clock(p.last_ts)}` };
    return { key: "live", text: `Live, ${clock(p.last_ts)}` };
  }

  // Where the price is between the stop (left) and the target (right), bought or sold.
  function meter(p) {
    const [from, to] = [p.sl_price, p.target_price];
    if (!isNum(from) || !isNum(to) || from === to) return null;
    const at = (x) => `${Math.min(100, Math.max(0, (x - from) / (to - from) * 100)).toFixed(1)}%`;
    const m = el("div", "ox-meter");
    const e = el("i", "entry"); e.style.left = at(p.entry); e.title = `Entry ${num(p.entry, 2)}`;
    const n = el("i", "now"); n.style.left = at(p.last); n.title = `Now ${num(p.last, 2)}`;
    m.append(e, n);
    return m;
  }

  function editRow(p) {
    const box = el("div", "ox-edit");
    const field = (label, key, value) => {
      const w = el("label", "gw-field");
      const i = el("input");
      i.type = "number"; i.min = "0"; i.step = "0.05"; i.inputMode = "decimal"; i.placeholder = "none";
      i.value = ox.edit[key] !== undefined ? ox.edit[key] : isNum(value) ? String(value) : "";
      i.addEventListener("input", () => { ox.edit[key] = i.value; });
      w.append(el("span", "", label), i);
      box.append(w);
      return i;
    };
    const sl = field("Stop price", "sl", p.sl_price);
    const tg = field("Target price", "tg", p.target_price);
    const px = p.price_source === "live" || p.price_source === "sim" ? null : field("Price now", "px", p.last);
    const err = el("div", "note ox-err");
    const save = btn("Save", async () => {
      const up = p.side === "buy";
      const now = px ? pos(px.value) || p.last : p.last;
      const s = pos(sl.value);
      const t = pos(tg.value);
      if (s && (up ? s >= now : s <= now)) { err.textContent = `The stop has to be ${up ? "below" : "above"} the price now, ${num(now, 2)}.`; return; }
      if (t && (up ? t <= now : t >= now)) { err.textContent = `The target has to be ${up ? "above" : "below"} the price now, ${num(now, 2)}.`; return; }
      try {
        const newPx = px && pos(px.value);
        ox.edit = null;
        await outrightCall({ action: "outright_levels", trade_id: p.trade_id, sl_price: s, target_price: t });
        if (newPx && newPx !== p.last) await outrightCall({ action: "outright_price", trade_id: p.trade_id, price: newPx });
      } catch (e) { app().setNotice(e.message); }
    }, "small-btn primary");
    const acts = el("div", "ox-edit-acts");
    acts.append(btn("Cancel", () => { ox.edit = null; renderOutrights(ox.view); }, "quiet small-btn"), save);
    box.append(acts, err);
    return box;
  }

  function tradeCard(p) {
    const open = p.status === "open";
    const card = el("article", "ox-trade" + (p.trade_id === ox.fresh ? " fresh" : "") + (open ? "" : " done"));
    const inst = p.instrument || {};
    const lot = pos(inst.lot_size);
    const top = el("div", "ox-top");
    const who = el("div");
    const lots = lot && lot > 1 && p.qty % lot === 0 ? `, ${num(p.qty / lot)} lot${p.qty === lot ? "" : "s"}` : "";
    who.append(el("b", "", inst.name || inst.symbol || p.title), el("div", "note", `${p.side === "buy" ? "Bought" : "Sold"} ${num(p.qty)}${lots} at ${rs(p.entry, 2)}`));
    const pnl = el("div", "ox-pnl " + (p.pnl > 0 ? "ox-pos" : p.pnl < 0 ? "ox-neg" : ""), signed(p.pnl));
    top.append(who, pnl);
    card.append(top);
    if (!open) {
      const why = { stop: "The stop closed it", target: "The target closed it", manual: "You closed it" }[p.exit_reason] || "Closed";
      const foot = el("div", "ox-line");
      foot.append(el("span", "note", `${why} at ${rs(p.exit_price, 2)}${p.closed_at ? `, ${clock(p.closed_at)}` : ""}`));
      foot.append(btn("Remove", async () => {
        try { await outrightCall({ action: "outright_remove", trade_id: p.trade_id }); } catch (e) { app().setNotice(e.message); }
      }, "quiet small-btn"));
      card.append(foot);
      return card;
    }
    const st = tradePrice(p);
    const now = el("div", "ox-now");
    now.append(el("span", "ox-now-price", rs(p.last, 2)), el("span", `gw-state ${st.key}`, st.text));
    card.append(now);
    const m = meter(p);
    if (m) card.append(m);
    const lv = el("div", "ox-levels");
    const lvl = (label, x) => { const s = el("span", "", `${label} `); s.append(el("b", "", isNum(x) ? rs(x, 2) : "none")); return s; };
    lv.append(lvl("Stop", p.sl_price), lvl("Target", p.target_price));
    card.append(lv);
    if (ox.edit && ox.edit.id === p.trade_id) { card.append(editRow(p)); return card; }
    const acts = el("div", "ox-acts");
    acts.append(btn(st.key === "typed" ? "Change stop, target or price" : "Change stop or target", () => { ox.edit = { id: p.trade_id }; renderOutrights(ox.view); }, "quiet small-btn"),
      btn("Exit now", async (e) => {
        const b = e.currentTarget;
        b.disabled = true;
        try {
          const res = await outrightCall({ action: "outright_exit", trade_id: p.trade_id });
          const done = ((res.outrights && res.outrights.positions) || []).find((x) => x.trade_id === p.trade_id) || {};
          app().setNotice(`Closed ${inst.name || p.title} at ${rs(done.exit_price, 2)}, ${signed(done.pnl)} rupees.`);
        } catch (err) { b.disabled = false; app().setNotice(err.message); }
      }, "small-btn ox-exit"));
    card.append(acts);
    return card;
  }

  function renderOutrights(v) {
    const card = byId("ox-card");
    if (!card) return;
    // stock trades have the Stocks simulator; here are the other indices' options
    const mine = ((v && v.positions) || []).filter((p) => p.book !== "stocks");
    const sum = (st) => mine.filter((p) => (p.status === "open") === st).reduce((a, p) => a + p.pnl, 0);
    if (v) v = Object.assign({}, v, { positions: mine, open_count: mine.filter((p) => p.status === "open").length, open_pnl: sum(true), realized_pnl: sum(false) });
    ox.view = v;
    const rows = mine.slice().reverse();
    card.hidden = !rows.length;
    clearInterval(ox.timer);
    ox.timer = null;
    if (!rows.length) return;
    // a stop or target being typed is not drawn over: the numbers come back on the next refresh
    const typing = document.activeElement && byId("ox-list").contains(document.activeElement) && document.activeElement.tagName === "INPUT" && ox.edit;
    if (!typing) {
      const tone = (x) => (x > 0 ? "tile-pos" : x < 0 ? "tile-neg" : "");
      const tile = (label, value, cls) => { const t = el("div", "tile " + (cls || "")); t.append(el("div", "label", label), el("div", "value", value)); return t; };
      byId("ox-tiles").replaceChildren(tile("Open now", signed(v.open_pnl), tone(v.open_pnl)), tile("Closed trades", signed(v.realized_pnl), tone(v.realized_pnl)),
        tile("Open trades", num(v.open_count)));
      const order = rows.filter((p) => p.status === "open").concat(rows.filter((p) => p.status !== "open"));
      const list = order.map(tradeCard);
      if (ox.failed) list.unshift(el("div", "note ox-err", `Prices could not be read again: ${ox.failed}`));
      byId("ox-list").replaceChildren(...list);
    }
    // open trades follow their price every 15 seconds while the Simulation page shows; the server watches them too
    if (v.open_count > 0) {
      ox.timer = setInterval(() => {
        if (document.hidden || card.offsetParent === null) return;
        outrightCall({ action: "outright_refresh" }).catch((e) => { ox.failed = e.message; renderOutrights(ox.view); });
      }, 15000);
    }
  }

  function setupOutrights() {
    const b = byId("ox-refresh");
    if (b) b.addEventListener("click", () => outrightCall({ action: "outright_refresh" }).catch((e) => app().setNotice(e.message)));
  }

  // isNiftyOption: the older name of isDeskOption, kept for callers.
  window.deskTrade = { openGateway, openChart, legText, parseOptionQuery, isDeskOption, isNiftyOption: isDeskOption, instrumentKind,
    desk, deskReady, openOutright, openStock, stockSide, stockName, renderOutrights };

  function start() {
    if (!window.deskApp) { setTimeout(start, 50); return; }
    setupSearch();
    setupGateway();
    setupOutrights();
    // the first market view may have gone out before the real lot size was known
    deskReady.then(() => {
      const a = app();
      const d = a.ui.data;
      if (desk.lot && !a.ui.settings.unit_multiple && d && d.settings && d.settings.unit_multiple !== desk.lot) a.refresh("none", null, { silent: true });
    });
  }
  start();
})();
