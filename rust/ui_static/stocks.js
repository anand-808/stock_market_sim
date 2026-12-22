"use strict";

// The stock option chain on the Market page: pick any F&O stock and see its calls and puts, live from the broker
// (INDstocks) or simulated around a price (Black-Scholes, when no broker is connected or Simulated is picked).
// B and S on a row open the simulator's order box for that contract (trade.js openOutright); nothing goes to the
// broker. The chain refreshes every 20 seconds while it is on screen.
(function () {
  const byId = (id) => document.getElementById(id);
  const isNum = (v) => typeof v === "number" && Number.isFinite(v);
  const sc = { stocks: [], live: false, loadedList: false, mode: "live", view: null, timer: null, busy: false, asked: "" };

  function app() { return window.deskApp; }
  function el(tag, cls, text) {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined && text !== null) e.textContent = text;
    return e;
  }
  function num(v, d = 2) {
    if (!isNum(v)) return "–";
    return v.toLocaleString("en-IN", { minimumFractionDigits: d, maximumFractionDigits: d });
  }
  function compact(v) {
    if (!isNum(v)) return "–";
    const a = Math.abs(v);
    if (a >= 1e7) return (v / 1e7).toFixed(2) + " Cr";
    if (a >= 1e5) return (v / 1e5).toFixed(2) + " L";
    return Math.round(v).toLocaleString("en-IN");
  }
  function status(text) { byId("sc-status").textContent = text || ""; }
  function niceDate(iso) {
    const d = new Date(iso + "T00:00:00");
    return isNaN(d) ? iso : d.toLocaleDateString("en-IN", { day: "numeric", month: "short", year: "numeric" });
  }

  function setMode(mode) {
    sc.mode = mode;
    for (const b of byId("sc-mode").querySelectorAll("button")) b.setAttribute("aria-selected", String(b.dataset.mode === mode));
    for (const e of document.querySelectorAll("#sc-card .sc-sim")) e.hidden = mode !== "sim";
  }

  async function loadStocks() {
    if (sc.loadedList) return;
    sc.loadedList = true;
    try {
      const res = await app().getJson("/data/fno_stocks");
      sc.stocks = res.stocks || [];
      sc.live = !!res.live;
      const dl = byId("sc-stocks");
      dl.replaceChildren(...sc.stocks.map((s) => { const o = el("option"); o.value = s.symbol; o.label = s.name || s.symbol; return o; }));
      if (!sc.live) {
        setMode("sim");
        byId("sc-mode").querySelector('[data-mode="live"]').disabled = true;
        status(res.needs_token ? `${res.error || "The broker token has expired."} Simulated prices work meanwhile.` : (res.hint || ""));
      } else {
        byId("sc-mode").querySelector('[data-mode="live"]').disabled = false;
        status(`${sc.stocks.length} F&O stocks from ${res.source}. Type one and press Show chain.`);
      }
    } catch (e) {
      sc.loadedList = false;
      status(e.message);
    }
  }

  function fillExpiries(view) {
    const sel = byId("sc-expiry");
    const keep = view.expiry || sel.value;
    sel.replaceChildren(...(view.expiries || []).map((e) => { const o = el("option", "", niceDate(e)); o.value = e; return o; }));
    if (!sel.options.length) sel.append(el("option", "", "Nearest"));
    sel.value = keep;
  }

  async function show(opts) {
    const quiet = opts && opts.quiet;
    const symbol = byId("sc-symbol").value.trim().toUpperCase();
    if (!symbol) { status("Type a stock symbol first, for example RELIANCE."); return; }
    if (sc.busy) return;
    if (symbol !== sc.asked) byId("sc-expiry").value = "";   // a new stock starts on its nearest expiry
    const q = new URLSearchParams({ symbol, mode: sc.mode, strikes: byId("sc-strikes").value });
    const exp = byId("sc-expiry").value;
    if (exp && symbol === sc.asked) q.set("expiry", exp);
    if (sc.mode === "sim") {
      if (byId("sc-spot").value) q.set("spot", byId("sc-spot").value);
      if (byId("sc-iv").value) q.set("iv", byId("sc-iv").value);
    }
    sc.busy = true;
    if (!quiet) status(`Loading ${symbol}…`);
    try {
      const v = await app().getJson(`/data/stock_chain?${q}`);
      sc.view = v;
      sc.asked = symbol;
      fillExpiries(v);
      render(v);
      schedule();
    } catch (e) {
      if (!quiet) {
        status(e.message);
        byId("sc-wrap").hidden = true;
        sc.view = null;
      }
    } finally {
      sc.busy = false;
    }
  }

  function trade(inst, side) {
    if (!inst) return;
    if (!window.deskTrade || !window.deskTrade.openOutright) { app().setNotice("The simulator's order box is still loading. Try again in a moment."); return; }
    window.deskTrade.openOutright(inst, side);
  }

  function bsCell(leg) {
    const td = el("td", "sc-bs");
    if (!leg || !leg.instrument) return td;
    const b = el("button", "chain-bs buy", "B");
    b.type = "button";
    b.title = `Buy ${leg.instrument.symbol || ""} in the simulator`;
    b.addEventListener("click", () => trade(leg.instrument, "buy"));
    const s = el("button", "chain-bs sell", "S");
    s.type = "button";
    s.title = `Sell ${leg.instrument.symbol || ""} in the simulator`;
    s.addEventListener("click", () => trade(leg.instrument, "sell"));
    td.append(b, s);
    return td;
  }
  function priceCell(leg, itm) {
    const td = el("td", itm ? "sc-itm" : "");
    if (!leg) { td.textContent = "–"; return td; }
    td.append(el("b", "", num(leg.ltp)));
    if (isNum(leg.change)) {
      const c = el("span", "sc-chg " + (leg.change > 0 ? "ox-pos" : leg.change < 0 ? "ox-neg" : ""), `${leg.change > 0 ? "+" : ""}${num(leg.change)}`);
      td.append(c);
    }
    return td;
  }
  function ivText(leg) { return leg && isNum(leg.iv) ? (leg.iv * 100).toFixed(1) : "–"; }

  function render(v) {
    const t = byId("sc-table");
    t.replaceChildren();
    const head = el("tr");
    for (const h of ["OI", "IV", "Call LTP", "", "Strike", "", "Put LTP", "IV", "OI"]) head.append(el("th", "", h));
    t.append(el("thead"));
    t.tHead.append(head);
    const body = el("tbody");
    const spot = v.spot;
    let atmMarked = false;
    for (const r of v.rows || []) {
      const tr = el("tr");
      if (!atmMarked && isNum(spot) && r.strike >= spot) { tr.classList.add("sc-atm"); atmMarked = true; }
      const callItm = isNum(spot) && r.strike < spot;
      const putItm = isNum(spot) && r.strike > spot;
      tr.append(el("td", callItm ? "sc-itm" : "", compact(r.ce && r.ce.oi)), el("td", callItm ? "sc-itm" : "", ivText(r.ce)), priceCell(r.ce, callItm),
        bsCell(r.ce), el("td", "sc-strike", num(r.strike, r.strike % 1 ? 2 : 0)), bsCell(r.pe),
        priceCell(r.pe, putItm), el("td", putItm ? "sc-itm" : "", ivText(r.pe)), el("td", putItm ? "sc-itm" : "", compact(r.pe && r.pe.oi)));
      body.append(tr);
    }
    t.append(body);
    byId("sc-wrap").hidden = false;
    const src = v.mode === "sim"
      ? `Simulated prices (Black-Scholes, ${num((v.sim_iv || 0) * 100, 0)}% IV) around ${num(spot)}${v.spot_from === "live" ? ", the live price" : ""}. Only time moves these prices after you trade.${v.expiries_from === "estimated" ? " Expiries are estimated as each month's last Tuesday." : ""}`
      : `Live from ${v.source}, ${new Date(v.ts).toLocaleTimeString("en-IN", { hour: "2-digit", minute: "2-digit" })}.`;
    const lot = isNum(v.lot_size) ? ` Lot ${num(v.lot_size, 0)}.` : "";
    status(`${v.name || v.symbol} at ${num(spot)}, expiry ${niceDate(v.expiry)}.${lot} ${src}`);
    // scroll the at-the-money row into the middle of the table
    const atm = t.querySelector("tr.sc-atm");
    const wrap = byId("sc-wrap");
    if (atm && wrap.scrollHeight > wrap.clientHeight) wrap.scrollTop = atm.offsetTop - wrap.clientHeight / 2;
  }

  function schedule() {
    clearInterval(sc.timer);
    sc.timer = setInterval(() => {
      if (!sc.view || document.hidden || byId("sc-card").offsetParent === null) return;
      show({ quiet: true });
    }, 20000);
  }

  function start() {
    if (!window.deskApp || !byId("sc-card")) { setTimeout(start, 50); return; }
    for (const b of byId("sc-mode").querySelectorAll("button")) b.addEventListener("click", () => { if (!b.disabled) { setMode(b.dataset.mode); if (sc.view) show(); } });
    byId("sc-go").addEventListener("click", () => show());
    byId("sc-symbol").addEventListener("keydown", (e) => { if (e.key === "Enter") show(); });
    byId("sc-symbol").addEventListener("focus", loadStocks);
    byId("sc-expiry").addEventListener("change", () => { if (sc.view) show(); });
    byId("sc-strikes").addEventListener("change", () => { if (sc.view) show(); });
    setMode("live");
    // the list loads when the card first shows (or the box gets focus)
    const io = new IntersectionObserver((entries) => { if (entries.some((x) => x.isIntersecting)) { loadStocks(); io.disconnect(); } });
    io.observe(byId("sc-card"));
  }
  start();
})();

// The stock picks card on the Market page (plan Part 2b): GET /data/stock_picks scans every F&O stock's daily
// candles, ranks those moving more than usual, and gives each pick an option trade, its size and room in the stock
// options book. "Trade" opens the pick in the simulator (POST /data/stock_picks); nothing goes to the broker.
(function () {
  const byId = (id) => document.getElementById(id);
  const isNum = (v) => typeof v === "number" && Number.isFinite(v);
  const sp = { busy: false, loaded: false, view: null };
  const TRADE_NAMES = { long_call: "Buy call", long_put: "Buy put", call_debit_spread: "Call debit spread",
    put_debit_spread: "Put debit spread", none: "No trade" };

  function app() { return window.deskApp; }
  function el(tag, cls, text) {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined && text !== null) e.textContent = text;
    return e;
  }
  function num(v, d = 2) {
    if (!isNum(v)) return "–";
    return v.toLocaleString("en-IN", { minimumFractionDigits: d, maximumFractionDigits: d });
  }
  function rupees(v) { return isNum(v) ? "Rs " + Math.round(v).toLocaleString("en-IN") : "–"; }
  function status(text) { byId("sp-status").textContent = text || ""; }
  async function call(method, body) {
    const opts = method === "GET" ? {} : { method, headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) };
    return app().getJson(method === "GET" ? `/data/stock_picks${body ? "?refresh=1" : ""}` : "/data/stock_picks", opts);
  }

  function fillSettings(s) {
    if (!s) return;
    byId("sp-bucket").value = s.bucket;
    byId("sp-risk").value = s.risk_pct;
    byId("sp-maxopen").value = s.max_open;
    byId("sp-persector").value = s.per_sector;
    byId("sp-topn").value = s.top_n;
  }

  function tradeCell(p) {
    const td = el("td", "sp-trade");
    const c = p.choice || {};
    td.append(el("b", "", TRADE_NAMES[c.trade] || c.trade || "–"));
    if (c.trade && c.trade !== "none") {
      const legs = (c.legs || []).map((l) => `${l.side === "buy" ? "Buy" : "Sell"} ${num(l.strike, l.strike % 1 ? 2 : 0)} ${l.option_type} at ${num(l.price)}`);
      td.append(el("span", "sp-sub", legs.join(", ")));
      td.append(el("span", "sp-sub", `${p.expiry ? "Expiry " + p.expiry + ", " : ""}${p.chain === "live" ? "live prices" : "simulated prices"}${c.iv_high ? ", IV high" : ""}`));
    } else if (c.reason) {
      td.append(el("span", "sp-sub", c.reason));
    }
    return td;
  }

  function sizeCell(p) {
    const td = el("td");
    const z = p.size || {};
    if (!p.choice || p.choice.trade === "none") { td.textContent = "–"; return td; }
    td.append(el("b", "", `${z.lots || 0} lot${z.lots === 1 ? "" : "s"}`));
    td.append(el("span", "sp-sub", `Cost ${rupees(z.outlay)}, risk ${rupees(z.risk)}`));
    td.append(el("span", "sp-sub", `Per lot: ${rupees(p.choice.debit_per_lot)}, risk ${rupees(p.choice.risk_per_lot)}`));
    return td;
  }

  function actionCell(p) {
    const td = el("td");
    const b = el("button", "chain-bs buy", "Trade");
    b.type = "button";
    b.disabled = !p.can_trade;
    b.title = p.can_trade ? `Open ${p.symbol}'s option trade in the simulator` : "Not tradable now";
    b.addEventListener("click", () => trade(p, b));
    td.append(b);
    for (const why of p.blocked || []) td.append(el("span", "sp-blocked", why));
    return td;
  }

  function render(v) {
    sp.view = v;
    fillSettings(v.settings);
    const t = byId("sp-table");
    t.replaceChildren();
    if (!v.live) {
      byId("sp-wrap").hidden = true;
      status(v.hint || "The picker needs INDstocks connected.");
      return;
    }
    const head = el("tr");
    for (const h of ["#", "Stock", "Move", "Score", "Why", "Option trade", "Size", ""]) head.append(el("th", "", h));
    t.append(el("thead"));
    t.tHead.append(head);
    const body = el("tbody");
    for (const p of v.picks || []) {
      const tr = el("tr");
      const stock = el("td");
      stock.append(el("b", "", p.symbol), el("span", "sp-sub", `${p.sector}, ${num(p.close)}`));
      const move = el("td", p.direction === "up" ? "ox-pos" : "ox-neg");
      move.append(el("b", "", p.direction === "up" ? "Up" : "Down"),
        el("span", "sp-sub", `Stop ${num(p.stock_stop)}, target ${num(p.stock_target)}`));
      const score = el("td");
      score.append(el("b", "", num(p.score)), el("span", "sp-sub", `${num(p.expected_move_atr, 1)} ATR × ${num(p.confidence)}`));
      tr.append(el("td", "", String(p.rank)), stock, move, score, el("td", "sp-why", p.why), tradeCell(p), sizeCell(p), actionCell(p));
      body.append(tr);
    }
    t.append(body);
    byId("sp-wrap").hidden = !(v.picks || []).length;
    const book = v.book || {};
    const at = v.at ? new Date(v.at).toLocaleTimeString("en-IN", { hour: "2-digit", minute: "2-digit" }) : "";
    const lines = [
      `${v.scanned} of ${v.listed} F&O stocks scanned at ${at}: ${v.filtered} filtered out, ${v.moving} moving, ${(v.picks || []).length} picked (${v.version}).`,
      `Book: ${(book.open || []).length} of ${book.max_open} trades open, ${rupees(book.used)} of ${rupees(book.bucket)} in use.`,
    ];
    if (v.no_candles) lines.push(`${v.no_candles} stocks had no candles from ${v.source}.`);
    if ((v.not_checked || []).length) lines.push(`Not checked yet: ${v.not_checked.join(", ")}.`);
    status(lines.join(" "));
  }

  async function load(refresh) {
    if (sp.busy) return;
    sp.busy = true;
    status(refresh ? "Scanning every F&O stock…" : "Loading picks…");
    try {
      render(await call("GET", refresh));
      sp.loaded = true;
    } catch (e) {
      status(e.message);
    } finally {
      sp.busy = false;
    }
  }

  async function trade(p, button) {
    const c = p.choice || {};
    const ok = window.confirm(`Open ${TRADE_NAMES[c.trade] || c.trade} on ${p.symbol}, ${p.size.lots} lot(s), in the simulator?`);
    if (!ok) return;
    button.disabled = true;
    try {
      const r = await call("POST", { action: "trade", symbol: p.symbol });
      app().setNotice(`${r.title}: ${r.lots} lot(s) opened in the simulator. ${(r.notes || []).join(" ")}`);
      await load(false);
    } catch (e) {
      app().setNotice(e.message);
      button.disabled = false;
    }
  }

  async function save() {
    const body = { action: "settings", bucket: byId("sp-bucket").value, risk_pct: byId("sp-risk").value,
      max_open: byId("sp-maxopen").value, per_sector: byId("sp-persector").value, top_n: byId("sp-topn").value };
    try {
      await call("POST", body);
      byId("sp-settings-note").textContent = "Saved.";
      await load(false);
    } catch (e) {
      byId("sp-settings-note").textContent = e.message;
    }
  }

  function start() {
    if (!window.deskApp || !byId("sp-card")) { setTimeout(start, 50); return; }
    byId("sp-scan").addEventListener("click", () => load(true));
    byId("sp-save").addEventListener("click", save);
    const io = new IntersectionObserver((entries) => { if (entries.some((x) => x.isIntersecting) && !sp.loaded) { load(false); io.disconnect(); } });
    io.observe(byId("sp-card"));
  }
  start();
})();
