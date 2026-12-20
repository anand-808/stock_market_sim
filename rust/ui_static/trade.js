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
  function lotSize() {
    const a = app();
    const d = a && a.ui.data;
    return (d && d.settings && d.settings.unit_multiple) || desk.lot || 75;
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
    acts.append(btn("Chart", () => { closeSearch(); openChart(r); }, "quiet small-btn"));
    if (kind === "option" || kind === "stock") {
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
    if (!r.local) {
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
    };
    if (window.deskCharts) window.deskCharts.open(spec);
    if (window.deskShowPage) window.deskShowPage("charts");
  }

  // ---------------------------------------------------------------- the order gateway

  const gw = { legs: [], title: "", source: "", sl: null, target: null, trail: true, preview: null, verdict: null, busy: false, seq: 0,
    quoteTimer: null, quoting: false, quotedAt: null, previewAt: 0, fromBasket: false };
  const HOLDS = ["intraday", "btst", "swing", "expiry"];

  function gwAlert(msg, kind) {
    const a = byId("gw-alert");
    a.hidden = !msg;
    a.textContent = msg || "";
    a.className = "notice modal-alert" + (kind ? " " + kind : "");
  }

  function openGateway(order) {
    gw.legs = (order.legs || []).map((l) => Object.assign({}, l, { units: Number(l.units || 1), strike: Number(l.strike) }));
    gw.title = order.title || "Order";
    gw.source = order.source || "";
    gw.exit = order.exitRules || null;
    gw.sl = null;
    gw.target = null;
    gw.trail = true;
    // The same holding time as the basket (shared), and the SL and target the basket showed, so the two agree.
    const a0 = app();
    const hold = order.holding || (a0 && a0.orderHold ? a0.orderHold() : "intraday");
    byId("gw-hold").value = HOLDS.includes(hold) ? hold : "intraday";
    const lv = order.levels;
    gw.fromBasket = !!(lv && (isNum(lv.sl_gd) || isNum(lv.target_gd)));
    if (lv && isNum(lv.sl_gd) && lv.sl_gd < 0) gw.sl = lv.sl_gd;
    if (lv && isNum(lv.target_gd) && lv.target_gd > 0) gw.target = lv.target_gd;
    gw.preview = null;
    gw.verdict = null;
    const why = byId("gw-why");
    if (why) why.value = "";
    for (const l of gw.legs) {
      if (!isNum(l.entry) || l.entry <= 0) {
        const c = chainCell(l.expiry, l.strike, l.kind);
        if (c) {
          l.entry = isNum(c.value) ? c.value : (isNum(c.ltp) ? c.ltp : 0);
          if (isNum(c.iv)) l.entry_iv = c.iv;
        }
      }
    }
    byId("gw-backdrop").hidden = false;
    gwAlert("");
    gw.quotedAt = null;
    priceNote("Reading the live prices…");
    renderGateway();
    // the prices now first, then the risk and the verdict on them; again every 5 seconds while it is open
    quoteNow().finally(() => refreshGateway());
    clearInterval(gw.quoteTimer);
    gw.quoteTimer = setInterval(() => { if (!document.hidden) quoteNow(true); }, 5000);
  }

  function closeGateway() {
    if (gw.busy) return;
    clearInterval(gw.quoteTimer);
    gw.quoteTimer = null;
    byId("gw-backdrop").hidden = true;
  }

  function priceNote(text) {
    const n = byId("gw-price-note");
    if (n) n.textContent = text || "";
  }

  // Each leg at the market's price now (the server's freshest chain with the stream's ticks), except a price you
  // typed. While open, a price that moved updates the table, and the risk and verdict follow at most every 30 s.
  async function quoteNow(again) {
    const a = app();
    if (!a || !a.quoteLegs || !gw.legs.length || gw.quoting) return;
    if (a.ui.mode === "stored") { priceNote("Prices from the stored history at the time shown."); return; }
    gw.quoting = true;
    const legs = gw.legs;
    try {
      const q = await a.quoteLegs(legs);
      if (legs !== gw.legs || byId("gw-backdrop").hidden) return;
      const moved = a.applyQuotes(legs, q);
      const missing = (q.legs || []).filter((x) => !isNum(x.price)).length;
      gw.quotedAt = q.ts || null;
      const when = q.ts ? String(q.ts).slice(11, 19) : "";
      const where = q.mode === "live" ? "Live prices" : "Practice-market prices";
      const typed = legs.some((l) => l.entry_typed);
      priceNote(`${where}${when ? " at " + when : ""}${isNum(q.spot) ? ` (${desk.label} ${num(q.spot, 2)})` : ""}, updated every 5 seconds.`
        + (typed ? " A price you typed stays." : " Type a price to fix it.")
        + (missing ? ` ${missing} leg${missing === 1 ? "" : "s"} not in the chain: priced as shown.` : ""));
      if (moved) {
        if (document.activeElement && byId("gw-legs").contains(document.activeElement)) return;
        renderLegs();
        if (again && Date.now() - gw.previewAt > 30000 && !gw.busy) refreshGateway(true);
      }
    } catch (e) {
      priceNote(`Could not read the prices now (${e.message}); the prices shown are the last ones read.`);
    } finally {
      gw.quoting = false;
    }
  }

  // A different order: an SL or target typed for the old one no longer fits.
  function orderChanged() {
    gw.sl = null;
    gw.target = null;
    gw.fromBasket = false;
    renderGateway();
    refreshGateway();
  }

  function renderLegs() {
    const t = byId("gw-legs");
    t.replaceChildren();
    const hr = t.createTHead().insertRow();
    for (const h of ["Action", "Contract", "Lots", "Qty", "Price", ""]) hr.append(el("th", h === "Contract" || h === "Action" ? "text" : "", h));
    const tb = t.createTBody();
    const mult = lotSize();
    gw.legs.forEach((l, i) => {
      const tr = tb.insertRow();
      const s = tr.insertCell();
      s.append(btn(l.side === "direct" ? "BUY" : "SELL", () => { l.side = l.side === "direct" ? "inverse" : "direct"; orderChanged(); },
        "quiet row-btn " + (l.side === "direct" ? "act-buy" : "act-sell"), "Switch buy or sell"));
      const c = tr.insertCell();
      c.className = "text";
      c.textContent = `${desk.symbol} ${expLabel(l.expiry)} ${num(l.strike)} ${KINDS[l.kind]}`;
      const u = tr.insertCell();
      const ui = el("input");
      ui.type = "number"; ui.min = "1"; ui.max = "1000"; ui.step = "1"; ui.value = String(l.units); ui.style.width = "4.5em";
      ui.addEventListener("change", () => { l.units = Math.max(1, Math.round(Number(ui.value) || 1)); orderChanged(); });
      u.append(ui);
      tr.insertCell().textContent = String(l.units * mult);
      const p = tr.insertCell();
      const pi = el("input");
      pi.type = "number"; pi.min = "0"; pi.step = "0.05"; pi.value = isNum(l.entry) ? String(Number(l.entry.toFixed(2))) : ""; pi.style.width = "6em";
      pi.addEventListener("change", () => {
        // a price you type stays; an emptied box follows the market again
        l.entry_typed = pi.value.trim() !== "";
        l.entry = Math.max(0, Number(pi.value) || 0);
        if (!l.entry_typed) quoteNow().finally(() => refreshGateway()); else refreshGateway();
      });
      p.append(pi);
      const x = tr.insertCell();
      if (gw.legs.length > 1) x.append(btn("×", () => { gw.legs.splice(i, 1); orderChanged(); }, "quiet row-btn", "Remove leg"));
    });
  }

  function renderGateway() {
    byId("gw-title").textContent = `Order gateway · ${gw.title}`;
    renderLegs();
    const a = app();
    const groww = a && a.ui.groww && a.ui.groww.status;
    byId("gw-groww").textContent = groww && groww.connected ? "Execute in Groww" : "Execute in Groww (connect first)";
    byId("gw-groww").title = groww && groww.connected
      ? "Checks margin on Groww and shows the orders; nothing is placed until you confirm there"
      : "Connect Groww in Settings to send real orders";
    const days = byId("gw-gtt-row");
    days.hidden = !byId("gw-use-gtt").checked;
  }

  function renderVerdict() {
    const box = byId("gw-verdict");
    box.replaceChildren();
    const v = gw.verdict;
    if (!v) { box.append(el("div", "note", "Checking the order with the entry evaluator…")); return; }
    if (v.error) { box.append(el("div", "carry-verdict skip", v.error)); return; }
    const head = el("div", "carry-verdict " + (v.take ? "carry" : "no"), `${v.take ? "✓ Take it" : "✗ Avoid it"}: ${v.side === "buying" ? "buying" : "selling"} trade`);
    box.append(head);
    const n = v.numbers || {};
    const stats = el("div", "stats");
    const stat = (label, value) => { const s = el("div", "stat"); s.append(el("div", "label", label), el("div", "value", value)); return s; };
    stats.append(
      stat("Chance of profit", isNum(n.prob_profit) ? `${num(n.prob_profit * 100)}%` : "–"),
      stat("Chance of SL", isNum(n.prob_sl) ? `${num(n.prob_sl * 100)}%` : "–"),
      stat("Expected value", num(n.expected_value)),
      stat("Worst case", num(n.worst_case)),
    );
    box.append(stats);
    const why = [...new Set([].concat(v.breaches || [], (!v.take && v.reasons) || []))].slice(0, 4);
    if (why.length) box.append(el("div", "note", why.join(" · ")));
  }

  function renderLevels() {
    const p = gw.preview;
    const risk = byId("gw-risk");
    risk.replaceChildren();
    if (!p) {
      risk.append(el("div", "note", "Working out margin, max profit and loss…"));
      // never leave the last order's levels in the boxes
      byId("gw-sl").value = gw.sl !== null ? String(Math.round(gw.sl)) : "";
      byId("gw-target").value = gw.target !== null ? String(Math.round(gw.target)) : "";
      byId("gw-levels-note").textContent = "";
      return;
    }
    const stat = (label, value) => { const s = el("div", "stat"); s.append(el("div", "label", label), el("div", "value", value)); return s; };
    const stats = el("div", "stats");
    stats.append(
      stat("Max profit", isNum(p.max_profit) ? `₹${num(p.max_profit)}` : "unbounded"),
      stat("Max loss", isNum(p.max_loss) ? `₹${num(p.max_loss)}` : "unbounded"),
      stat("Margin (estimate)", `₹${num(p.margin_required)}`),
      stat("Net premium", isNum(p.net_premium) ? signed(p.net_premium) : "–"),
    );
    risk.append(stats);
    const sl = byId("gw-sl");
    const tg = byId("gw-target");
    if (document.activeElement !== sl) sl.value = String(Math.round(gw.sl !== null ? gw.sl : p.sl_gd));
    if (document.activeElement !== tg) tg.value = String(Math.round(gw.target !== null ? gw.target : p.target_gd));
    byId("gw-levels-note").textContent = (gw.fromBasket && (gw.sl !== null || gw.target !== null)
      ? "SL and target as the basket showed them. " : "") + levelsNote(p);
  }

  // Where the suggested SL and target come from, in a sentence or two.
  function levelsNote(p) {
    const l = p.levels;
    if (!l) return `Suggested from the combined max profit and loss: SL ${signed(p.sl_gd)} and target ${signed(p.target_gd)} rupees on the whole order. Change them before you send.`;
    const over = l.to_expiry ? "by expiry" : { intraday: l.next_session ? "in the next session" : "in what is left of today",
      btst: l.next_session ? "by the end of the session after next" : "by tomorrow's close", swing: "over the next 3 sessions" }[l.holding];
    const swing = `${desk.label} normally moves about ${num(l.swing_points)} points either way ${over}. `;
    const oneWay = isNum(l.nifty_sl) && isNum(l.nifty_target);
    const why = oneWay
      ? `SL ${signed(p.sl_gd)} (${desk.label} near ${num(l.nifty_sl)}) is half of what that move costs if it goes against you; target ${signed(p.target_gd)} (${desk.label} near ${num(l.nifty_target)}) is what it makes if it goes your way. `
      : `SL ${signed(p.sl_gd)} is half of the worst result between that move and a quiet market; target ${signed(p.target_gd)} is the best result. `;
    return `${swing}${why}Charges and slippage are about ₹${num(l.costs)}. You can type your own.`;
  }

  // quiet: a refresh for moved prices, which keeps the last risk and verdict on screen until the new ones come
  async function refreshGateway(quiet) {
    const a = app();
    if (!a || !gw.legs.length) return;
    const seq = ++gw.seq;
    gw.previewAt = Date.now();
    if (!quiet) {
      gw.preview = null;
      gw.verdict = null;
      renderVerdict();
      renderLevels();
    }
    const rules = gw.exit || {};
    const holding = byId("gw-hold").value || "intraday";
    const preview = await a.getJson("/data/simlab", {
      method: "POST", headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ action: "preview_basket", legs: gw.legs, unit_multiple: lotSize(), holding, sl_multiple: rules.sl_multiple, target_fraction: rules.target_fraction }),
    }).catch((e) => ({ error: e.message }));
    if (seq !== gw.seq) return;
    gw.preview = preview && !preview.error ? preview : null;
    if (preview && preview.error) gwAlert("Could not size the order: " + preview.error, "err");
    renderLevels();
    await refreshVerdict(seq, quiet);
  }

  // The verdict: the desk's entry evaluator on these legs as a custom strategy, on their own expiry, judged on the SL
  // and target shown and the holding time chosen.
  async function refreshVerdict(seq, quiet) {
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
        if (!d.evaluation) return { error: "The evaluator needs some market history first (practice or live market with history)." };
        const v = Object.assign({}, d.evaluation);
        if (mixed && !v.error) v.reasons = ["legs have different expiries: judged on the first leg's expiry"].concat(v.reasons || []);
        return v;
      })
      .catch((e) => ({ error: "Evaluator: " + e.message }));
    if (seq !== gw.seq) return;
    gw.verdict = verdict;
    renderVerdict();
  }

  // The SL or target was typed over: judge the order again on them.
  function levelsEdited() {
    if (!gw.preview) return;
    gw.verdict = null;
    renderVerdict();
    refreshVerdict(++gw.seq);
  }

  function levelsNow() {
    const p = gw.preview || {};
    const sl = -Math.abs(Number(byId("gw-sl").value)) || p.sl_gd;
    const tg = Math.abs(Number(byId("gw-target").value)) || p.target_gd;
    return { sl_gd: isNum(sl) ? sl : null, target_gd: isNum(tg) ? tg : null, trailing_sl: byId("gw-trail").checked };
  }

  // What the gateway said when the trade was taken, kept with the trade for the journal.
  function adviceNow(lv) {
    const v = gw.verdict || {};
    const n = v.numbers || {};
    const p = gw.preview || {};
    const out = { via: "gateway", sl_gd: lv.sl_gd, target_gd: lv.target_gd };
    const why = byId("gw-why") ? byId("gw-why").value.trim() : "";
    if (why) out.why = why;
    if (v.error) out.verdict_error = String(v.error);
    else if (typeof v.take === "boolean") {
      out.take = v.take;
      if (v.side) out.side = v.side;
      for (const k of ["prob_profit", "prob_sl", "expected_value", "worst_case"]) if (isNum(n[k])) out[k] = n[k];
      const rs = [...new Set([].concat(v.breaches || [], v.reasons || []))].filter((r) => typeof r === "string").slice(0, 5);
      if (rs.length) out.reasons = rs;
    }
    if (isNum(p.sl_gd)) out.suggested_sl = p.sl_gd;
    if (isNum(p.target_gd)) out.suggested_target = p.target_gd;
    return out;
  }

  async function executeSim() {
    const a = app();
    const lv = levelsNow();
    const live = a.orderLive ? a.orderLive() : a.ui.mode === "live";
    gw.busy = true;
    byId("gw-sim").disabled = true;
    try {
      if (byId("gw-use-gtt").checked) {
        const val = Number(byId("gw-gtt-value").value);
        if (!Number.isFinite(val) || val <= 0) throw new Error("enter the trigger price for the GTT");
        await a.simlabCall({ action: "place_gtt", title: gw.title, trigger_type: byId("gw-gtt-type").value, trigger_value: val,
          legs: gw.legs, sl_gd: lv.sl_gd, target_gd: lv.target_gd, trailing_sl: lv.trailing_sl, unit_multiple: lotSize() });
        a.setNotice(`GTT placed in the simulator: ${gw.title} opens when the trigger is met.`);
      } else {
        const done = await a.simlabCall({ action: "execute", title: gw.title, legs: gw.legs, source_mode: live ? "live" : "synthetic", unit_multiple: lotSize(),
          live_mode: live, sl_gd: lv.sl_gd, target_gd: lv.target_gd, trailing_sl: lv.trailing_sl, advice: adviceNow(lv),
          holding: byId("gw-hold").value || "intraday" });
        a.setNotice(`${gw.title} is open in the simulator.` + (done && done.day_rules_note ? ` ${done.day_rules_note}.` : ""));
      }
      gw.busy = false;
      if (gw.source === "basket" && a.clearBasket) a.clearBasket();
      closeGateway();
      if (window.deskShowPage) window.deskShowPage("simulation");
    } catch (e) {
      gwAlert("Simulator: " + e.message, "err");
    } finally {
      gw.busy = false;
      byId("gw-sim").disabled = false;
    }
  }

  function executeGroww() {
    const a = app();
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
    a.previewGrowwBasket();
  }

  function setupGateway() {
    if (!byId("gw-backdrop")) return;
    byId("gw-close").addEventListener("click", closeGateway);
    byId("gw-cancel").addEventListener("click", closeGateway);
    byId("gw-sim").addEventListener("click", executeSim);
    byId("gw-groww").addEventListener("click", executeGroww);
    byId("gw-basket").addEventListener("click", () => {
      const lv = levelsNow();
      app().loadBasket(gw.legs, gw.title, gw.exit, lv, true);
      closeGateway();
      app().setNotice(`${gw.title} added to the order basket on the Strategies page.`);
    });
    byId("gw-use-gtt").addEventListener("change", () => {
      byId("gw-gtt-row").hidden = !byId("gw-use-gtt").checked;
      byId("gw-sim").textContent = byId("gw-use-gtt").checked ? "Place GTT in simulator" : "Execute in simulator";
      const a = app();
      const v = byId("gw-gtt-value");
      if (!v.value && a && a.ui.data) v.placeholder = String(Math.round(a.ui.data.spot || 0));
    });
    // an SL is a loss: 1500 means -1500; an emptied box goes back to the suggestion
    byId("gw-sl").addEventListener("change", () => { const v = Number(byId("gw-sl").value); gw.sl = v ? -Math.abs(v) : null; gw.fromBasket = false; renderLevels(); levelsEdited(); });
    byId("gw-target").addEventListener("change", () => { const v = Number(byId("gw-target").value); gw.target = v > 0 ? v : null; gw.fromBasket = false; renderLevels(); levelsEdited(); });
    byId("gw-hold").addEventListener("change", () => {
      gw.sl = null; gw.target = null; gw.fromBasket = false;
      const a = app();
      if (a && a.setOrderHold) a.setOrderHold(byId("gw-hold").value);   // the basket follows the same choice
      refreshGateway();
    });
    document.addEventListener("keydown", (e) => { if (e.key === "Escape" && !byId("gw-backdrop").hidden) closeGateway(); });
    byId("gw-backdrop").addEventListener("pointerdown", (e) => { if (e.target === byId("gw-backdrop")) closeGateway(); });
  }

  // ---------------------------------------------------------------- other instruments in the simulator

  // A stock, a stock option or another index's option bought or sold from search: a simulator trade priced by its
  // own quotes (the server reads the live price when the broker is connected, else the price typed here). The
  // desk's own index options still go through the order gateway above.
  const ox = { inst: null, side: "buy", busy: false, timer: null };

  function oxAlert(msg) {
    const a = byId("ox-alert");
    a.hidden = !msg;
    a.textContent = msg || "";
  }
  function oxSide(side) {
    ox.side = side;
    for (const b of byId("ox-side").querySelectorAll("button")) b.setAttribute("aria-selected", String(b.dataset.side === side));
    byId("ox-place").textContent = `${side === "buy" ? "Buy" : "Sell"} in simulator`;
  }
  async function openOutright(r, side) {
    ox.inst = r;
    byId("ox-title").textContent = r.name || r.symbol || "Simulated order";
    byId("ox-sub").textContent = `${instrumentKind(r)}${r.exchange ? " · " + r.exchange : ""} · a practice trade in the simulator, nothing is sent to the broker.`;
    oxSide(side);
    oxAlert("");
    const lot = Number(r.lot_size || r.lot || 0);
    byId("ox-qty").value = lot > 0 ? lot : 1;
    for (const id of ["ox-price", "ox-sl", "ox-target"]) byId(id).value = "";
    byId("ox-price-note").textContent = "Looking up the live price…";
    byId("ox-backdrop").hidden = false;
    const code = r.ws_code || r.rest_code || r.id;
    let ltp = null;
    if (code) {
      try {
        const q = await app().getJson(`/data/quote?code=${encodeURIComponent(code)}`);
        ltp = [q.ltp, q.last_price, q.close].map(Number).find((x) => isNum(x) && x > 0) || null;
      } catch (e) { ltp = null; }
    }
    if (ox.inst !== r) return;
    if (ltp) {
      byId("ox-price").value = ltp;
      byId("ox-price-note").textContent = `Live price ${num(ltp, 2)}. The trade opens at the live price when you place it.`;
    } else {
      byId("ox-price-note").textContent = "No live price here, so type the price to trade at. You can update it later from the simulator.";
    }
  }
  function closeOutright() {
    if (ox.busy) return;
    byId("ox-backdrop").hidden = true;
    ox.inst = null;
  }
  async function outrightCall(payload) {
    const res = await app().getJson("/data/simlab", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(payload) });
    const a = app();
    if (a.ui.simlab) a.ui.simlab.outrights = res.outrights;
    renderOutrights(res.outrights);
    return res;
  }
  async function placeOutright() {
    if (!ox.inst || ox.busy) return;
    const n = (id) => { const v = Number(byId(id).value); return byId(id).value !== "" && isNum(v) && v > 0 ? v : null; };
    const qty = n("ox-qty");
    if (!qty) { oxAlert("Type a quantity above zero."); return; }
    ox.busy = true;
    oxAlert("");
    try {
      const name = ox.inst.name || ox.inst.symbol || "";
      await outrightCall({ action: "outright_execute", instrument: ox.inst, side: ox.side, qty, price: n("ox-price"),
        sl_price: n("ox-sl"), target_price: n("ox-target"), title: `${ox.side === "buy" ? "Buy" : "Sell"} ${name}` });
      ox.busy = false;
      closeOutright();
      app().setNotice(`Simulator: ${ox.side === "buy" ? "bought" : "sold"} ${num(qty)} ${name}. It's under Stocks & other instruments on the Simulation page.`);
    } catch (e) {
      ox.busy = false;
      oxAlert(e.message);
    }
  }

  function renderOutrights(v) {
    const card = byId("ox-card");
    if (!card) return;
    const rows = (v && v.positions) || [];
    card.hidden = !rows.length;
    clearInterval(ox.timer);
    ox.timer = null;
    if (!rows.length) return;
    const tiles = byId("ox-tiles");
    const tone = (x) => (x > 0 ? "ox-pos" : x < 0 ? "ox-neg" : "");
    const tile = (label, value, cls) => { const t = el("div", "tile " + (cls === "ox-pos" ? "tile-pos" : cls === "ox-neg" ? "tile-neg" : "")); t.append(el("div", "label", label), el("div", "value", value), el("div", "sub", "")); return t; };
    tiles.replaceChildren(tile("Open P&L", signed(v.open_pnl), tone(v.open_pnl)), tile("Booked P&L", signed(v.realized_pnl), tone(v.realized_pnl)),
      tile("Open trades", num(v.open_count)));
    const t = byId("ox-table");
    t.replaceChildren();
    const head = el("tr");
    for (const h of ["Instrument", "Side", "Qty", "Entry", "Last", "Stop", "Target", "P&L", ""]) head.append(el("th", "", h));
    t.append(el("thead"));
    t.tHead.append(head);
    const body = el("tbody");
    for (const p of rows) {
      const tr = el("tr");
      const name = el("td");
      name.append(el("b", "", (p.instrument && (p.instrument.name || p.instrument.symbol)) || p.title),
        el("div", "muted", p.status === "open" ? `${p.kind} · price ${p.price_source === "live" ? "live" : p.price_source === "sim" ? "simulated" : "typed in"}` : `closed at ${num(p.exit_price, 2)} (${p.exit_reason})`));
      const last = el("td", "", num(p.last, 2));
      const acts = el("td");
      if (p.status === "open") {
        acts.append(btn("Price", async () => {
          const v2 = window.prompt(`New price for ${p.title}`, String(p.last));
          if (v2 === null) return;
          try { await outrightCall({ action: "outright_price", trade_id: p.trade_id, price: Number(v2) }); } catch (e) { app().setNotice(e.message); }
        }, "quiet row-btn"), btn("Levels", async () => {
          const sl = window.prompt("Stop price (empty for none)", p.sl_price === null ? "" : String(p.sl_price));
          if (sl === null) return;
          const tg = window.prompt("Target price (empty for none)", p.target_price === null ? "" : String(p.target_price));
          if (tg === null) return;
          try { await outrightCall({ action: "outright_levels", trade_id: p.trade_id, sl_price: sl ? Number(sl) : null, target_price: tg ? Number(tg) : null }); } catch (e) { app().setNotice(e.message); }
        }, "quiet row-btn"), btn("Exit", async () => {
          try { await outrightCall({ action: "outright_exit", trade_id: p.trade_id }); } catch (e) { app().setNotice(e.message); }
        }, "quiet row-btn"));
      } else {
        acts.append(btn("Remove", async () => {
          if (!window.confirm(`Remove ${p.title} from the simulator?`)) return;
          try { await outrightCall({ action: "outright_remove", trade_id: p.trade_id }); } catch (e) { app().setNotice(e.message); }
        }, "quiet row-btn"));
      }
      tr.append(name, el("td", "", p.side === "buy" ? "Buy" : "Sell"), el("td", "", num(p.qty)), el("td", "", num(p.entry, 2)), last,
        el("td", "", isNum(p.sl_price) ? num(p.sl_price, 2) : "–"), el("td", "", isNum(p.target_price) ? num(p.target_price, 2) : "–"),
        el("td", tone(p.pnl), signed(p.pnl)), acts);
      body.append(tr);
    }
    t.append(body);
    // open trades follow their live price every 15 seconds while the Simulation page shows
    if (v.open_count > 0) {
      ox.timer = setInterval(() => {
        if (document.hidden || card.offsetParent === null) return;
        outrightCall({ action: "outright_refresh" }).catch(() => {});
      }, 15000);
    }
  }

  function setupOutright() {
    if (!byId("ox-backdrop")) return;
    byId("ox-close").addEventListener("click", closeOutright);
    byId("ox-cancel").addEventListener("click", closeOutright);
    byId("ox-place").addEventListener("click", placeOutright);
    for (const b of byId("ox-side").querySelectorAll("button")) b.addEventListener("click", () => oxSide(b.dataset.side));
    byId("ox-backdrop").addEventListener("pointerdown", (e) => { if (e.target === byId("ox-backdrop")) closeOutright(); });
    document.addEventListener("keydown", (e) => { if (e.key === "Escape" && !byId("ox-backdrop").hidden) closeOutright(); });
    byId("ox-refresh").addEventListener("click", () => outrightCall({ action: "outright_refresh" }).catch((e) => app().setNotice(e.message)));
  }

  // isNiftyOption: the older name of isDeskOption, kept for callers.
  window.deskTrade = { openGateway, openChart, legText, parseOptionQuery, isDeskOption, isNiftyOption: isDeskOption, instrumentKind,
    desk, deskReady, openOutright, renderOutrights };

  function start() {
    if (!window.deskApp) { setTimeout(start, 50); return; }
    setupSearch();
    setupGateway();
    setupOutright();
  }
  start();
})();
