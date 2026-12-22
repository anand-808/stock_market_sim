"use strict";

// The index this desk trades, and the index selector shown on every page (Nifty | Bank Nifty, and Sensex,
// Fin Nifty, Midcap Select, Next 50 when the server lists them).
//
// One desk: each index runs as its own engine (own algo, own capital, own database) behind the Nifty desk, which
// forwards the page's requests to it, Bank Nifty included. The `desk_index` cookie names the index, and the
// selector only sets it and reloads.
// The page's own texts say "Nifty"; on another index's desk this file rewrites them before the rest of the
// page's scripts run, and the scripts read window.DESK for the texts they build.
(function () {
  const DESKS = {
    nifty: { key: "nifty", symbol: "NIFTY", label: "Nifty", index_name: "Nifty 50", strike_step: 50, example: 25000,
      tradingview: "NSE:NIFTY", groww: "nifty" },
    banknifty: { key: "banknifty", symbol: "BANKNIFTY", label: "Bank Nifty", index_name: "Nifty Bank", strike_step: 100, example: 55000,
      tradingview: "NSE:BANKNIFTY", groww: "nifty-bank" },
    sensex: { key: "sensex", symbol: "SENSEX", label: "Sensex", index_name: "Sensex", strike_step: 100, example: 80000,
      tradingview: "BSE:SENSEX", groww: "sp-bse-sensex" },
    finnifty: { key: "finnifty", symbol: "FINNIFTY", label: "Fin Nifty", index_name: "Nifty Fin Service", strike_step: 50, example: 27000,
      tradingview: "NSE:CNXFINANCE", groww: "nifty-financial-services" },
    midcpnifty: { key: "midcpnifty", symbol: "MIDCPNIFTY", label: "Midcap Select", index_name: "Nifty Midcap Select", strike_step: 25, example: 13500,
      tradingview: "NSE:NIFTY_MID_SELECT", groww: "nifty-midcap-select" },
    niftynxt50: { key: "niftynxt50", symbol: "NIFTYNXT50", label: "Next 50", index_name: "Nifty Next 50", strike_step: 100, example: 68000,
      tradingview: "NSE:NIFTYJR", groww: "nifty-next-50" },
  };
  // A request the desk does not answer must not hold the page. Every page script keeps one request of its own at
  // a time (the "Updating…" line, the algo, risk and chart tabs), so one answer that never came stopped that tab
  // for good: no more live updates until a reload. Reads (GET) and the market view get a time limit; a request
  // past it fails like any other error and the next update tries again. Actions (orders, history, training)
  // are left alone, since they may take minutes and must not look failed while the desk still does them.
  const READ_LIMIT_MS = 45000;
  const LIMITED_POSTS = ["/data/view"];
  (function limitFetch() {
    const native = window.fetch;
    if (typeof native !== "function" || typeof AbortController === "undefined") return;
    window.fetch = function (input, init) {
      if (typeof input !== "string" || (init && init.signal)) return native.call(window, input, init);
      const method = String((init && init.method) || "GET").toUpperCase();
      const path = input.split("?")[0];
      const limited = path.startsWith("/data/") && (method === "GET" || (method === "POST" && LIMITED_POSTS.includes(path)));
      if (!limited) return native.call(window, input, init);
      // the limit covers the whole answer, its body included (the timer is not cleared when the headers come)
      const ctl = new AbortController();
      const msg = `the desk did not answer within ${READ_LIMIT_MS / 1000} seconds`;
      setTimeout(() => { try { ctl.abort(new Error(msg)); } catch (e) { ctl.abort(); } }, READ_LIMIT_MS);
      return native.call(window, input, Object.assign({}, init || {}, { signal: ctl.signal })).catch((err) => {
        throw ctl.signal.aborted ? new Error(msg) : err;
      });
    };
  })();

  const COOKIE = "desk_index";
  // the selector's indices as the server last listed them (kept, so the selector shows at once on the next page)
  const LIST_KEY = "desk-indices";
  function knownList() {
    try {
      const v = JSON.parse(localStorage.getItem(LIST_KEY) || "null");
      if (Array.isArray(v) && v.every((k) => DESKS[k])) return v;
    } catch (e) { /* no storage */ }
    return ["nifty", "banknifty"];
  }

  function cookieDesk() {
    const m = document.cookie.match(/(?:^|;\s*)desk_index=([a-z0-9]+)/);
    return m && DESKS[m[1]] ? m[1] : "nifty";
  }
  function setCookie(key) {
    const secure = location.protocol === "https:" ? "; Secure" : "";
    document.cookie = `${COOKIE}=${key}; path=/; max-age=31536000; SameSite=Strict${secure}`;
  }

  const DESK = Object.assign({}, DESKS[cookieDesk()]);
  window.DESK = DESK;
  // short names the page scripts use in the texts they build
  window.IXL = DESK.label;
  window.IXS = DESK.symbol;
  window.IXN = DESK.index_name;
  // the index cards on Market: every index the selector offers, by symbol
  DESK.choices = () => knownList().map((k) => ({ key: k, symbol: DESKS[k].symbol, label: DESKS[k].index_name }));
  DESK.isNifty = () => DESK.key === "nifty";

  // "Nifty 50" -> "Nifty Bank", "NIFTY 25000" -> "BANKNIFTY 55000", "Nifty" -> "Bank Nifty", "NIFTY" -> "BANKNIFTY"
  // (and the same for Sensex, Fin Nifty, Midcap Select and Next 50).
  function relabelText(s) {
    if (DESK.key === "nifty" || !s || !/nifty/i.test(s)) return s;
    return s
      .replace(/\bNifty 50\b/g, DESK.index_name)
      .replace(/\bNIFTY 25000\b/g, `${DESK.symbol} ${DESK.example}`)
      .replace(/\bNIFTY\b(?! ?BANK)/g, DESK.symbol)
      .replace(/(^|[^A-Za-z])Nifty\b(?! Bank)/g, (m, pre) => pre + DESK.label);
  }
  DESK.text = relabelText;

  function relabel(root) {
    if (DESK.key === "nifty" || !root) return;
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
    const nodes = [];
    for (let n = walker.nextNode(); n; n = walker.nextNode()) {
      const p = n.parentNode && n.parentNode.nodeName;
      if (p !== "SCRIPT" && p !== "STYLE" && /nifty/i.test(n.nodeValue)) nodes.push(n);
    }
    for (const n of nodes) n.nodeValue = relabelText(n.nodeValue);
    for (const e of root.querySelectorAll("[placeholder],[aria-label],[title]")) {
      for (const a of ["placeholder", "aria-label", "title"]) {
        const v = e.getAttribute(a);
        if (v && /nifty/i.test(v)) e.setAttribute(a, relabelText(v));
      }
    }
    if (/nifty/i.test(document.title)) document.title = relabelText(document.title);
    const tv = encodeURIComponent(DESK.tradingview || "NSE:" + DESK.symbol);
    for (const e of root.querySelectorAll('a[href*="symbol=NSE%3ANIFTY"]')) e.href = e.href.replace(/symbol=NSE%3ANIFTY\b/, "symbol=" + tv);
    for (const e of root.querySelectorAll('a[href$="/charts/indices/nifty"]')) e.href = e.href.replace(/nifty$/, DESK.groww || "nifty");
    for (const e of root.querySelectorAll('a[href$="/options/nifty"]')) e.href = e.href.replace(/nifty$/, DESK.groww || "nifty");
  }
  DESK.relabel = relabel;

  function switchTo(key) {
    if (!DESKS[key] || key === DESK.key) return;
    setCookie(key);
    location.reload();
  }
  DESK.switchTo = switchTo;

  function buildSwitch(keys) {
    const list = keys.filter((k) => DESKS[k]);
    if (!list.includes(DESK.key)) list.push(DESK.key);
    if (list.length > 2) {
      // more indices than fit as buttons on a phone: one drop-down
      const sel = document.createElement("select");
      sel.className = "desk-switch desk-select";
      sel.setAttribute("aria-label", "Index");
      sel.title = "Pick the index this desk shows";
      for (const k of list) {
        const o = document.createElement("option");
        o.value = k;
        o.textContent = DESKS[k].label;
        o.selected = k === DESK.key;
        sel.appendChild(o);
      }
      sel.addEventListener("change", () => switchTo(sel.value));
      return sel;
    }
    const box = document.createElement("div");
    box.className = "seg small desk-switch";
    box.setAttribute("role", "tablist");
    box.setAttribute("aria-label", "Index");
    for (const d of list.map((k) => DESKS[k])) {
      const b = document.createElement("button");
      b.type = "button";
      b.setAttribute("role", "tab");
      b.dataset.desk = d.key;
      b.textContent = d.label;
      b.setAttribute("aria-selected", String(d.key === DESK.key));
      b.title = d.key === DESK.key ? `${d.label} desk (open)` : `Open the ${d.label} desk`;
      b.addEventListener("click", () => switchTo(d.key));
      box.appendChild(b);
    }
    return box;
  }
  function placeSwitch(keys) {
    const old = document.querySelector(".desk-switch");
    const spot = old ? old.parentNode : document.querySelector(".top-actions") || document.querySelector(".login-head") || document.querySelector("[data-desk-switch]");
    if (!spot) return;
    const sw = buildSwitch(keys || knownList());
    if (old) spot.replaceChild(sw, old);
    else if (spot.classList.contains("top-actions")) spot.insertBefore(sw, spot.firstChild);
    else spot.appendChild(sw);
  }

  function start() {
    relabel(document.body);
    placeSwitch();
  }
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", start);
  else start();

  // The server is the truth on which index this process runs. If the cookie disagrees (no proxy in front, or the
  // proxy not routing yet), follow the server so every label matches what is traded.
  DESK.ready = fetch("/data/underlying", { credentials: "same-origin" })
    .then((r) => (r.ok ? r.json() : null))
    .then((u) => {
      if (!u || !u.key || !DESKS[u.key]) return DESK;
      if (typeof u.algo_capital === "number") DESK.algo_capital = u.algo_capital;
      if (u.lot) DESK.lot = u.lot;
      if (u.exchange) DESK.exchange = u.exchange;
      if (Array.isArray(u.desks)) {
        const keys = u.desks.map((d) => d && d.key).filter((k) => DESKS[k]);
        if (keys.length && keys.join() !== knownList().join()) {
          try { localStorage.setItem(LIST_KEY, JSON.stringify(keys)); } catch (e) { /* no storage */ }
          const redo = () => placeSwitch(keys);
          if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", redo);
          else redo();
        }
      }
      if (u.key !== DESK.key) {
        setCookie(u.key);
        if (!sessionStorage.getItem("desk-index-fixed")) {
          sessionStorage.setItem("desk-index-fixed", "1");
          location.reload();
        }
      } else {
        sessionStorage.removeItem("desk-index-fixed");
      }
      return DESK;
    })
    .catch(() => DESK);
})();
