"use strict";

// The index this desk trades, and the Nifty | Bank Nifty switch shown on every page.
//
// Each index runs as its own desk process (own algo, own capital, own login); on the server one URL serves both
// and the reverse proxy picks the process from the `desk_index` cookie. The switch only sets that cookie and
// reloads. The page's own texts say "Nifty"; on the Bank Nifty desk this file rewrites them before the rest of
// the page's scripts run, and the scripts read window.DESK for the texts they build.
(function () {
  const DESKS = {
    nifty: { key: "nifty", symbol: "NIFTY", label: "Nifty", index_name: "Nifty 50", strike_step: 50, example: 25000 },
    banknifty: { key: "banknifty", symbol: "BANKNIFTY", label: "Bank Nifty", index_name: "Nifty Bank", strike_step: 100, example: 55000 },
  };
  const COOKIE = "desk_index";

  function cookieDesk() {
    const m = document.cookie.match(/(?:^|;\s*)desk_index=([a-z]+)/);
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
  DESK.isNifty = () => DESK.key === "nifty";

  // "Nifty 50" -> "Nifty Bank", "NIFTY 25000" -> "BANKNIFTY 55000", "Nifty" -> "Bank Nifty", "NIFTY" -> "BANKNIFTY".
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
    for (const e of root.querySelectorAll('a[href*="NSE%3ANIFTY"]')) e.href = e.href.replace("NSE%3ANIFTY", "NSE%3A" + DESK.symbol);
    for (const e of root.querySelectorAll('a[href$="/charts/indices/nifty"]')) e.href = e.href.replace(/nifty$/, "nifty-bank");
  }
  DESK.relabel = relabel;

  function switchTo(key) {
    if (!DESKS[key] || key === DESK.key) return;
    setCookie(key);
    location.reload();
  }
  DESK.switchTo = switchTo;

  function buildSwitch() {
    const box = document.createElement("div");
    box.className = "seg small desk-switch";
    box.setAttribute("role", "tablist");
    box.setAttribute("aria-label", "Index");
    for (const d of [DESKS.nifty, DESKS.banknifty]) {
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
  function placeSwitch() {
    if (document.querySelector(".desk-switch")) return;
    const spot = document.querySelector(".top-actions") || document.querySelector(".login-head") || document.querySelector("[data-desk-switch]");
    if (!spot) return;
    const sw = buildSwitch();
    if (spot.classList.contains("top-actions")) spot.insertBefore(sw, spot.firstChild);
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
