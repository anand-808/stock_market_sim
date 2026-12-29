"use strict";

(function () {
  const SVG_NS = "http://www.w3.org/2000/svg";
  const byId = (id) => document.getElementById(id);
  const CUSTOM = "custom";
  const EMPTY_STORE = "No history yet. The desk records the live chain every 3 minutes while the Live market tab is open in market hours; for whole days keep the data logger running. To try it now, use Fill demo history.";
  const ui = {
    mode: "live",      // the first tab; a tab you chose before is remembered instead
    data: null,
    strategy: "short_straddle",
    chainView: "prices",
    captures: [],
    captureIndex: -1,
    timer: null,
    busy: false,
    queued: null,
    seed: 7,
    marketValues: null,
    marketChanges: {},   // practice-market inputs changed since the last update (sent as "adjust")
    marketDefaults: null,
    settings: {},
    edits: {},
    custom: null,
    inputsFor: null,
    family: "selling",
    afterDays: 1,
    holding: "intraday",
    riskLimits: {},
    edgeWindow: 1,
    pickRank: false,
    suggest: false,
    generator: { show: false },
    newsImportance: "auto",
    exitManager: { on: false, wall_break: "exit", event_action: "tighten" },
    brokerInfo: null,
    watched: [],
    eventSource: null,
    liveLastRefresh: 0,
    lastStreamSeq: -1,
    liveTimer: null,
    basket: [],
    basketTitle: "",
    basketExitRules: null,
    basketSLOverride: null,
    basketTargetOverride: null,
    basketTrailingSL: true,
    basketShown: null,   // the SL and target the basket shows now (typed or suggested), for the order gateway
    orderHold: null,     // how long an order is meant to be held: the basket and the order gateway share it
    gttLoadedLegs: null,
    gttLoadedTitle: "",
    simlab: null,
    stockLab: null,
    simIndices: null,  // the Simulation tab's index box (from /data/indices)
    simlabPrevMode: "synthetic",
    groww: null,
    autoStep: false,
  };

  // ------------------------------------------------------------------ keep choices across reloads
  // The page's own choices (tab, strategy, inputs, holding, basket, auto step) are kept in this
  // browser's localStorage, so a refresh continues where you were. Nothing leaves the device.
  const UI_STORE = "desk.ui.v1";
  const UI_KEEP = ["mode", "strategy", "chainView", "settings", "edits", "custom", "family", "afterDays",
    "holding", "riskLimits", "edgeWindow", "pickRank", "suggest", "gttLoadedLegs", "gttLoadedTitle",
    "simlabPrevMode", "autoStep", "orderHold"];
  // Each index has its own basket, and its own expiry picked for the strategies: a Nifty strike means nothing on Bank
  // Nifty's chain, nor does a weekly date.
  const BASKET_STORE = `desk.basket.v1.${(window.DESK && window.DESK.key) || "nifty"}`;
  const BASKET_KEEP = ["basket", "basketTitle", "basketExitRules", "basketSLOverride", "basketTargetOverride", "basketTrailingSL", "strategyExpiry"];
  const UI_MODES = ["synthetic", "live", "stored", "simlab", "groww"];
  // How long an order is meant to be held (the basket's and the order gateway's choice).
  const HOLD_CHOICES = [["intraday", "Today only"], ["btst", "Till tomorrow"], ["swing", "Up to 3 days"], ["expiry", "Until expiry"]];
  let uiConfirmed = false;  // becomes true once a request with the restored choices has worked

  function saveUi() {
    try {
      const keep = {};
      for (const k of UI_KEEP) keep[k] = ui[k];
      localStorage.setItem(UI_STORE, JSON.stringify(keep));
      const own = {};
      for (const k of BASKET_KEEP) own[k] = ui[k];
      localStorage.setItem(BASKET_STORE, JSON.stringify(own));
    } catch (e) { /* storage full or turned off: the page still works, it just will not remember */ }
  }

  function restoreUi() {
    try {
      const saved = JSON.parse(localStorage.getItem(UI_STORE) || "null");
      if (!saved || typeof saved !== "object") return false;
      for (const k of UI_KEEP) {
        if (!(k in saved) || saved[k] === undefined) continue;
        if (k === "mode" && !UI_MODES.includes(saved[k])) continue;
        ui[k] = saved[k];
      }
      // (before Dec 2026 one basket was kept for all: it goes to the index opened first)
      const own = JSON.parse(localStorage.getItem(BASKET_STORE) || "null") || saved;
      for (const k of BASKET_KEEP) if (own[k] !== undefined) ui[k] = own[k];
      if (!Array.isArray(ui.basket)) ui.basket = [];
      return true;
    } catch (e) {
      return false;
    }
  }

  function forgetUiAndReload() {
    // Saved choices that the desk now rejects (for example after an update): start clean, once.
    try {
      if (sessionStorage.getItem("desk.ui.reset")) return;
      sessionStorage.setItem("desk.ui.reset", "1");
      localStorage.removeItem(UI_STORE);
    } catch (e) { return; }
    location.reload();
  }

  const uiRestored = restoreUi();

  // ------------------------------------------------------------------ formatting

  const isNum = (v) => typeof v === "number" && Number.isFinite(v);

  function num(v, digits = 0) {
    if (!isNum(v)) return "–";
    if (Number(v.toFixed(digits)) === 0) v = 0; // no "-0" for values that round to zero
    return v.toLocaleString("en-US", { minimumFractionDigits: digits, maximumFractionDigits: digits });
  }

  function signed(v, digits = 0) {
    if (!isNum(v)) return "–";
    const sign = v > 0 ? "+" : v < 0 ? "−" : "±";
    return sign + num(Math.abs(v), digits);
  }

  const ivPct = (v, digits = 2) => (isNum(v) ? num(v * 100, digits) : "–");
  const money = (v) => (isNum(v) ? num(v, 0) : "unbounded");
  const clock = (ts) => (ts ? ts.slice(11, 16) : "");
  const stamp = (ts) => (ts ? ts.slice(0, 10) + " " + ts.slice(11, 16) : "");

  // One style per axis: in full under 10,000, compact on an axis that reaches it.
  function axisFormat(values) {
    const big = values.some((v) => Math.abs(v) >= 10000);
    return (v) => {
      if (v === 0) return "0";
      if (!big) return num(v, Math.abs(v) < 10 && v % 1 !== 0 ? 1 : 0);
      const a = Math.abs(v);
      if (a >= 1e6) return (v / 1e6).toFixed(a >= 1e7 ? 0 : 1).replace(/\.0$/, "") + "M";
      return (v / 1e3).toFixed(a >= 1e5 || v % 1000 === 0 ? 0 : 1).replace(/\.0$/, "") + "K";
    };
  }

  // ------------------------------------------------------------------ small DOM helpers

  function div(cls, text) {
    const item = document.createElement("div");
    if (cls) item.className = cls;
    if (text !== undefined) item.textContent = text;
    return item;
  }

  function button(text, onClick, cls, label) {
    const b = document.createElement("button");
    b.type = "button";
    b.textContent = text;
    if (cls) b.className = cls;
    if (label) b.setAttribute("aria-label", label);
    b.addEventListener("click", onClick);
    return b;
  }

  // ------------------------------------------------------------------ svg helpers

  function svgEl(tag, attrs, parent) {
    const item = document.createElementNS(SVG_NS, tag);
    if (attrs) for (const key of Object.keys(attrs)) item.setAttribute(key, attrs[key]);
    if (parent) parent.appendChild(item);
    return item;
  }

  function svgText(parent, x, y, str, attrs) {
    const t = svgEl("text", Object.assign({ x, y }, attrs || {}), parent);
    t.textContent = str;
    return t;
  }

  function linear(d0, d1, r0, r1) {
    const k = (r1 - r0) / ((d1 - d0) || 1);
    const f = (v) => r0 + (v - d0) * k;
    f.invert = (p) => d0 + (p - r0) / k;
    return f;
  }

  function niceTicks(min, max, count) {
    const span = max - min || Math.abs(max) || 1;
    const raw = span / Math.max(1, count);
    const mag = Math.pow(10, Math.floor(Math.log10(raw)));
    const norm = raw / mag;
    const step = (norm < 1.5 ? 1 : norm < 3 ? 2 : norm < 7 ? 5 : 10) * mag;
    const out = [];
    for (let v = Math.ceil(min / step) * step; v <= max + step * 1e-6; v += step) out.push(Math.round(v / step) * step);
    return out;
  }

  // Column with a 4px rounded data end, square at the zero line.
  function columnPath(x, w, y0, y1) {
    const h = Math.abs(y1 - y0);
    if (h < 0.5) return "";
    const r = Math.min(4, w / 2, h);
    if (y1 < y0) {
      return `M${x},${y0}V${y1 + r}Q${x},${y1} ${x + r},${y1}H${x + w - r}Q${x + w},${y1} ${x + w},${y1 + r}V${y0}Z`;
    }
    return `M${x},${y0}V${y1 - r}Q${x},${y1} ${x + r},${y1}H${x + w - r}Q${x + w},${y1} ${x + w},${y1 - r}V${y0}Z`;
  }

  function linePath(xs, ys, sx, sy) {
    let path = "";
    let pen = false;
    xs.forEach((x, i) => {
      if (!isNum(ys[i])) { pen = false; return; }
      path += (pen ? "L" : "M") + sx(x).toFixed(1) + "," + sy(ys[i]).toFixed(1);
      pen = true;
    });
    return path;
  }

  function newChart(box, label, aspect, minH, maxH) {
    // Measure first, then swap the old chart for the new in one step: measuring an empty box made the page
    // shorter for a moment, and the browser pulled the scroll up with it.
    const w = Math.max(260, Math.floor(box.clientWidth));
    const h = Math.round(Math.min(maxH, Math.max(minH, w * aspect)));
    const svg = svgEl("svg", { viewBox: `0 0 ${w} ${h}`, width: w, height: h, role: "img", "aria-label": label });
    box.replaceChildren(svg);
    return { svg, w, h };
  }

  function svgPointX(svg, w, evt) {
    const rect = svg.getBoundingClientRect();
    return (evt.clientX - rect.left) * (w / rect.width);
  }

  // ------------------------------------------------------------------ tooltip and legend

  const tip = byId("tip");

  function lineKey(series) {
    const s = svgEl("svg", { width: 14, height: 6, "aria-hidden": "true" });
    svgEl("line", { x1: 1, x2: 13, y1: 3, y2: 3, class: "line l" + series }, s);
    return s;
  }

  function showTip(pos, head, rows) {
    tip.replaceChildren(div("t-head", head));
    for (const r of rows) {
      const row = div("t-row");
      const value = document.createElement("b");
      value.textContent = r.value;
      const key = document.createElement("span");
      key.className = "t-key";
      if (r.series) key.append(lineKey(r.series));
      key.append(r.label);
      row.append(value, key);
      tip.append(row);
    }
    tip.hidden = false;
    const box = tip.getBoundingClientRect();
    let x = pos.x + 14;
    let y = pos.y + 14;
    if (x + box.width > window.innerWidth - 8) x = pos.x - box.width - 14;
    if (y + box.height > window.innerHeight - 8) y = pos.y - box.height - 14;
    tip.style.left = Math.max(8, x) + "px";
    tip.style.top = Math.max(8, y) + "px";
  }

  function hideTip() { tip.hidden = true; }

  // Hover with a mouse, tap or drag on touch, and the same readout on keyboard focus.
  function bindHover(item, build, onLeave) {
    item.setAttribute("tabindex", "0");
    const show = (e) => {
      const t = build(e);
      showTip({ x: e.clientX, y: e.clientY }, t.head, t.rows);
    };
    item.addEventListener("pointermove", show);
    item.addEventListener("pointerdown", show);
    item.addEventListener("focus", () => {
      const t = build(null);
      const r = item.getBoundingClientRect();
      showTip({ x: r.left + r.width / 2, y: r.top + 10 }, t.head, t.rows);
    });
    const leave = () => { hideTip(); if (onLeave) onLeave(); };
    item.addEventListener("pointerleave", leave);
    item.addEventListener("blur", leave);
  }

  function legend(box, items) {
    box.replaceChildren();
    for (const it of items) {
      const key = document.createElement("span");
      key.className = "key";
      const s = svgEl("svg", { width: 14, height: 10, "aria-hidden": "true" });
      if (it.mark === "line") svgEl("line", { x1: 1, x2: 13, y1: 5, y2: 5, class: "line l" + it.series }, s);
      else if (it.mark === "dot") svgEl("circle", { cx: 7, cy: 5, r: 4, class: "s" + it.series }, s);
      else svgEl("rect", { x: 2, y: 0, width: 10, height: 10, rx: 2, class: "s" + it.series }, s);
      key.append(s, it.label);
      box.append(key);
    }
  }

  // ------------------------------------------------------------------ input fields

  const MARKET_FIELDS = [
    { name: "spot", label: "Spot", step: 10, min: 100, max: 1e7 },
    { name: "vix", label: "VIX", step: 0.5, min: 1, max: 150 },
    { name: "strike_step", label: "Strike step", step: 1, min: 0.5, max: 1e5 },
    { name: "strikes_each_side", label: "Strikes each side", step: 1, min: 5, max: 60, int: true },
    { name: "expiry_days", label: "1st expiry, days ahead", step: 1, min: 0, max: 60, int: true },
    { name: "second_expiry_days", label: "2nd expiry, days ahead", step: 1, min: 1, max: 120, int: true },
    { name: "slope", label: "Curve slope", step: 0.05, min: -5, max: 5 },
    { name: "curvature", label: "Curve curvature", step: 0.5, min: 0, max: 50 },
    { name: "seed", label: "Seed", step: 1, min: 0, max: 1e6, int: true },
  ];
  const SETTING_FIELDS = [
    { name: "unit_multiple", label: "Unit multiple", step: 1, min: 1, max: 100000, int: true },
    { name: "carry_rate", label: "Carry rate %", step: 0.25, min: 0, max: 50, scale: 100 },
    { name: "scan_move_pct", label: "Margin scan move %", step: 0.5, min: 0.5, max: 50, scale: 100 },
    { name: "exposure_pct", label: "Exposure add-on %", step: 0.25, min: 0, max: 50, scale: 100 },
  ];
  const COST_FIELDS = [
    { name: "fee_per_order", label: "Brokerage per order", step: 1, min: 0, max: 1000 },
    { name: "levy_pct", label: "Taxes % of premium", step: 0.01, min: 0, max: 5, scale: 100 },
    { name: "slippage_points", label: "Slippage, points", step: 0.05, min: 0, max: 50 },
  ];
  const RISK_FIELDS = [
    { name: "capital", label: "Capital", step: 10000, min: 1000, max: 1e10 },
    { name: "risk_per_trade_pct", label: "Risk per trade %", step: 0.1, min: 0.01, max: 10, scale: 100 },
    { name: "max_premium_per_trade", label: "Max premium per trade", step: 1000, min: 0, max: 1e9 },
    { name: "daily_loss_limit", label: "Daily loss limit", step: 1000, min: 0, max: 1e9 },
    { name: "weekly_loss_limit", label: "Weekly loss limit", step: 1000, min: 0, max: 1e9 },
    { name: "max_open_carry_trades", label: "Max open carry trades", step: 1, min: 0, max: 50, int: true },
  ];
  const AFTER_FIELD = { name: "after_days", label: "Payoff after N days", step: 1, min: 0, max: 60 };
  const EDGE_FIELD = { name: "edge_window_days", label: "Holding window, days (edge check)", step: 0.25, min: 0.05, max: 30 };
  const UNITS_FIELD = { name: "units", label: "Units", step: 1, min: 1, max: 1000, int: true };
  const EXIT_FIELDS = [
    { name: "sl_multiple", label: "SL × net premium", step: 0.05, min: 0.01, max: 20 },
    { name: "target_fraction", label: "Target × max profit", step: 0.05, min: 0.01, max: 1 },
    { name: "time_exit_minutes", label: "Time exit, min before close", step: 5, min: 0, max: 600, int: true },
  ];
  const fieldInputs = {};

  function validNumber(raw, f) {
    if (raw === "") return f.allowEmpty ? "" : null;
    const v = Number(raw);
    if (!Number.isFinite(v)) return null;
    if (isNum(f.min) && v < f.min) return null;
    if (isNum(f.max) && v > f.max) return null;
    if (f.int && !Number.isInteger(v)) return null;
    return v;
  }

  function setFieldValue(input, value, f) {
    if (document.activeElement === input) return;
    if (!isNum(value)) { input.value = ""; return; }
    const shown = f.scale ? value * f.scale : value;
    input.value = String(Number(shown.toFixed(6)));
    input.setAttribute("aria-invalid", "false");
  }

  function numberInput(f, value, onChange) {
    const input = document.createElement("input");
    input.type = "number";
    input.inputMode = f.int ? "numeric" : "decimal";
    input.step = String(f.step || "any");
    if (isNum(f.min)) input.min = String(f.min);
    if (isNum(f.max)) input.max = String(f.max);
    if (f.placeholder) input.placeholder = f.placeholder;
    if (f.aria) input.setAttribute("aria-label", f.aria);
    setFieldValue(input, value, f);
    input.addEventListener("input", () => {
      const v = validNumber(input.value.trim(), f);
      input.setAttribute("aria-invalid", String(v === null));
      if (v !== null) onChange(v === "" ? "" : f.scale ? v / f.scale : v);
    });
    return input;
  }

  function numberField(container, f, value, onChange) {
    const wrap = document.createElement("label");
    wrap.className = "inp";
    const caption = document.createElement("span");
    caption.textContent = f.label;
    const input = numberInput(f, value, onChange);
    wrap.append(caption, input);
    container.append(wrap);
    return input;
  }

  function buildStaticFields() {
    const market = byId("market-fields");
    for (const f of MARKET_FIELDS) {
      fieldInputs["market." + f.name] = numberField(market, f, null, (v) => {
        if (f.name === "seed") {   // a new seed is a different random path: a new market
          ui.seed = v;
          schedule("reset");
          return;
        }
        marketChanged(f.name, v);
      });
    }
    const settings = byId("settings-fields");
    for (const f of SETTING_FIELDS) {
      fieldInputs["settings." + f.name] = numberField(settings, f, null, (v) => {
        ui.settings[f.name] = v;
        schedule("none");
      });
    }
    const costs = byId("cost-fields");
    for (const f of COST_FIELDS) {
      fieldInputs["settings." + f.name] = numberField(costs, f, null, (v) => {
        ui.settings[f.name] = v;
        schedule("none");
      });
    }
    const risk = byId("risk-fields");
    for (const f of RISK_FIELDS) {
      fieldInputs["risk." + f.name] = numberField(risk, f, null, (v) => {
        ui.riskLimits[f.name] = v;
        schedule("none");
      });
    }
  }

  // Practice market: a change moves the running market at once (time and open trades are kept),
  // and everything that depends on it (chain, IV smile, payoffs, evaluator, open trades) is redrawn.
  const PM_SPOT = { name: "spot", step: 10, min: 100, max: 1e7 };
  const PM_VIX = { name: "vix", step: 0.5, min: 1, max: 150 };

  function marketChanged(name, v) {
    ui.marketValues = ui.marketValues || {};
    ui.marketValues[name] = v;
    ui.marketChanges[name] = v;
    const f = MARKET_FIELDS.find((x) => x.name === name);   // keep both copies of the field in step
    if (f) setFieldValue(fieldInputs["market." + name], v, f);
    if (name === "spot") setFieldValue(byId("pm-spot"), v, PM_SPOT);
    if (name === "vix") setFieldValue(byId("pm-vix"), v, PM_VIX);
    schedule("adjust");
  }

  function currentMarket(name) {
    if (ui.marketChanges[name] !== undefined) return ui.marketChanges[name];
    const m = ui.data && ui.data.mode === "synthetic" ? ui.data.market : null;
    return m && isNum(m[name]) ? m[name] : (ui.marketValues || {})[name];
  }

  for (const [id, f] of [["pm-spot", PM_SPOT], ["pm-vix", PM_VIX]]) {
    const input = byId(id);
    input.addEventListener("input", () => {
      const v = validNumber(input.value.trim(), f);
      input.setAttribute("aria-invalid", String(v === null || v === ""));
      if (v !== null && v !== "") marketChanged(f.name, v);
    });
  }
  document.querySelectorAll("[data-pm-nudge]").forEach((b) => b.addEventListener("click", () => {
    const spot = currentMarket("spot");
    if (!isNum(spot)) return;
    marketChanged("spot", Math.max(PM_SPOT.min, Math.round(spot + Number(b.dataset.pmNudge))));
  }));
  byId("pm-restart").addEventListener("click", () => {
    const sim = ui.data && ui.data.simulator;
    const open = sim && Array.isArray(sim.positions) ? sim.positions.filter((p) => p.status === "open").length : 0;
    if (open && !window.confirm("Restart the practice market? Open paper trades are closed.")) return;
    refresh("reset");
  });

  function syncStaticFields(d) {
    if (d.mode === "synthetic" && d.market) {
      ui.marketDefaults = d.market_defaults || ui.marketDefaults;
      if (!pendingAction) {
        ui.marketValues = Object.assign({}, d.market);
        ui.seed = d.seed;
        for (const f of MARKET_FIELDS) {
          setFieldValue(fieldInputs["market." + f.name], f.name === "seed" ? d.seed : d.market[f.name], f);
        }
        setFieldValue(byId("pm-spot"), d.market.spot, PM_SPOT);
        setFieldValue(byId("pm-vix"), d.market.vix, PM_VIX);
      }
    }
    for (const f of SETTING_FIELDS.concat(COST_FIELDS)) setFieldValue(fieldInputs["settings." + f.name], d.settings[f.name], f);
    const limits = d.simulator && d.simulator.risk ? d.simulator.risk.limits : null;
    for (const f of RISK_FIELDS) {
      const input = fieldInputs["risk." + f.name];
      if (limits) setFieldValue(input, limits[f.name], f);
      input.disabled = !limits;
    }
    const nonSynth = ui.mode !== "synthetic";
    for (const f of MARKET_FIELDS) fieldInputs["market." + f.name].disabled = nonSynth;
    byId("market-note").textContent = ui.mode === "stored"
      ? "Market inputs apply to the practice market; History shows what was recorded."
      : ui.mode === "live"
      ? "Market inputs apply to the practice market; Live market uses the connected broker."
      : "Changes apply to the running market at once; the time and open trades are kept. A new seed starts a new market.";
  }

  // ------------------------------------------------------------------ requests

  const RANK = { none: 0, step: 1, adjust: 2, reset: 3 };
  const merge = (a, b) => (!a ? b : !b ? a : RANK[b] > RANK[a] ? b : a);
  let pendingTimer = null;
  let pendingAction = null;

  function schedule(action) {
    const keep = ui.mode === "synthetic" || (action !== "reset" && action !== "adjust");
    pendingAction = merge(pendingAction, keep ? action : "none");
    setStatus("Waiting for input…");
    clearTimeout(pendingTimer);
    pendingTimer = setTimeout(() => {
      const a = pendingAction;
      pendingAction = null;
      refresh(a);
    }, 350);
  }

  function setNotice(text) {
    const n = byId("notice");
    n.textContent = text || "";
    n.hidden = !text;
  }

  function setStatus(text) {
    const s = byId("status");
    s.textContent = text || "";
    s.hidden = !text;
  }

  const GUEST = !!window.DESK_GUEST;   // only looking (guest.js)

  function toLogin() {
    window.location.replace("/login");
  }

  async function getJson(url, opts) {
    const res = await fetch(url, Object.assign({ cache: "no-store" }, opts || {}));
    const body = await res.json();
    if (res.status === 401 && body.login) {   // session ended (logout elsewhere, age limit or restart)
      toLogin();
      throw new Error("login needed");
    }
    if (!res.ok) {
      const err = new Error(body.error || res.statusText);
      err.status = res.status;
      // the index's engine is starting or restarting (the selector's other desks): worth asking again soon
      err.starting = !!body.starting;
      err.retryAfter = Number(res.headers.get("Retry-After")) || 3;
      throw err;
    }
    return body;
  }

  function requestBody(action) {
    saveUi();
    const templates = {};
    for (const key of Object.keys(ui.edits)) {
      templates[key] = Object.assign({}, ui.edits[key].template, { units: ui.edits[key].units });
    }
    // the lot size is the exchange's (from the server) unless you set your own in Settings
    const lot = window.deskTrade && window.deskTrade.desk && window.deskTrade.desk.lot;
    const body = { settings: Object.assign(lot ? { unit_multiple: lot } : {}, ui.settings), templates, custom: ui.custom, after_days: ui.afterDays,
      risk_limits: ui.riskLimits, edge_window_days: ui.edgeWindow, carry_sessions: carrySessions(),
      evaluate: { key: ui.strategy, holding: ui.holding }, picker: { rank: ui.pickRank, suggest: ui.suggest },
      generator: Object.assign({}, ui.generator), chain_expiry: ui.chainExpiry || null,
      strategy_expiry: ui.strategyExpiry || (ui.data && ui.data.mode === ui.mode && ui.data.expiry) || null };
    if (ui.mode === "synthetic") {
      body.source = { mode: "synthetic", action };
      if (action === "reset") {
        body.source.seed = ui.seed;
        body.source.market = Object.assign({}, ui.marketValues || {}, ui.marketChanges);
        ui.marketChanges = {};
      } else if (action === "adjust") {
        body.source.market = Object.assign({}, ui.marketChanges);   // only what was changed
        ui.marketChanges = {};
      }
    } else if (ui.mode === "live") {
      body.source = { mode: "live", action };
    } else {
      const cap = ui.captures[ui.captureIndex];
      body.source = { mode: "stored", at: cap ? cap.ts : null };
    }
    return body;
  }

  async function refresh(action = "none", extra, opts) {
    const silent = !!(opts && opts.silent);
    if (ui.busy) {
      if (silent) return;
      if (extra) { setTimeout(() => refresh(action, extra, opts), 150); return; }
      ui.queued = merge(ui.queued, action);
      return;
    }
    ui.busy = true;
    if (!silent) {
      byId("main").classList.add("loading");
      setStatus("Updating…");
    }
    try {
      const d = await getJson("/data/view", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(Object.assign(requestBody(action), extra || {})),
      });
      uiConfirmed = true;
      if (d.broker) syncBrokerUI(d.broker);
      if (d.mode === "live" && !d.live_ready) {
        byId("stamp").textContent = "Live market · waiting for broker data";
        if (d.needs_token) {
          showTokenBanner(d.error || "Enter today's broker access token to stream live prices.");
          setNotice("");
        } else {
          hideTokenBanner();
          setNotice(d.error || "Live market unavailable.");
        }
      } else if (d.empty) {
        hideTokenBanner();
        setNotice(EMPTY_STORE);
      } else {
        hideTokenBanner();
        setNotice("");
        ui.data = d;
        if (d.mode === "live") ui.liveLastRefresh = Date.now();
        renderAll();
        syncStaticFields(d);
      }
      ui.startingTries = 0;
    } catch (err) {
      if (err.starting && (ui.startingTries || 0) < 40) {
        // Right after an index switch (or while that index's engine restarts) its desk answers 503 for a few
        // seconds. Ask again by itself, so the chain loads without a click, instead of showing an error.
        ui.startingTries = (ui.startingTries || 0) + 1;
        setNotice(err.message);
        clearTimeout(ui.startingTimer);
        ui.startingTimer = setTimeout(() => refresh(action, extra, { silent: true }), Math.min(10, err.retryAfter) * 1000);
      } else if (uiRestored && !uiConfirmed && ui.mode === "synthetic" && !err.starting) {
        return forgetUiAndReload();
      } else if (!silent) {
        setNotice("Could not update: " + err.message);
      }
    } finally {
      ui.busy = false;
      byId("main").classList.remove("loading");
      if (!silent) setStatus(pendingAction ? "Waiting for input…" : "");
      if (ui.queued) {
        const q = ui.queued;
        ui.queued = null;
        refresh(q);
      }
    }
  }

  // ------------------------------------------------------------------ tiles

  function tile(label, value, sub) {
    const item = div("tile");
    item.append(div("label", label), div("value", value), div("sub", sub || ""));
    return item;
  }

  function drawTiles(d) {
    const f = d.features;
    const dist = (pts, pc) => (isNum(pts) ? `${signed(pts)} pts · ${signed(pc, 2)}%` : "");
    byId("tiles").replaceChildren(
      tile("Spot", num(d.spot, 2), isNum(d.prev_spot) ? `${signed(d.spot - d.prev_spot, 2)} since last snapshot` : "first snapshot"),
      tile("VIX", num(d.vix, 2), isNum(d.prev_vix) ? `${signed(d.vix - d.prev_vix, 2)} since last` : ""),
      tile("Expiry", d.expiry, `${num(d.days_to_expiry, 2)} days · futures ${num(d.futures, 2)}`),
      ...regimeTiles(d),
      ...volatilityTiles(d),
      tile("Implied move", d.implied_move ? `±${num(d.implied_move.points, 1)}` : "–",
        d.implied_move ? `${num(d.implied_move.pct, 2)}% to expiry · 1 day ±${num(d.implied_move_day.points, 1)}` : ""),
      tile("Call wall", num(f.call_wall), dist(f.call_wall_distance, f.call_wall_distance_pct)),
      tile("Put wall", num(f.put_wall), dist(f.put_wall_distance, f.put_wall_distance_pct)),
      tile("PCR by OI", num(f.pcr_oi, 2), `by volume ${num(f.pcr_volume, 2)}`),
      tile("Max pain", num(f.max_pain), `${signed(f.max_pain_distance)} pts from spot`),
      tile("IV skew", isNum(f.asymmetry) ? signed(f.asymmetry * 100, 2) : "–",
        isNum(f.asymmetry) ? `IV pts · ${f.asymmetry > 0 ? "lower richer" : "upper richer"}` : ""),
      tile("Market depth imbalance", signed(f.queue_imbalance, 2),
        isNum(f.queue_imbalance) ? (f.queue_imbalance > 0 ? "bid heavier" : "ask heavier") : ""),
    );
  }

  function regimeTiles(d) {
    const sc = d.regime;
    if (!sc) return [];
    return [tile("Regime", `${sc.regime} ${num(sc.probability * 100)}%`,
      `hidden Markov model · rules say ${sc.rules || "–"}`)];
  }

  const STATUS_TEXT = { pass: "✓ pass", warn: "• warn", fail: "✗ fail", breach: "✗ hard rule" };

  function chip(label, value) {
    const c = div("chip");
    const b = document.createElement("b");
    b.textContent = value;
    c.append(label + " ", b);
    return c;
  }

  function drawPicks(d) {
    const box = byId("pick-box");
    const all = d.picks;
    const p = all && all[ui.family];
    box.hidden = !p;
    if (!p) return;
    byId("pick-rank").checked = !!all.rank;
    byId("pick-title").textContent = `Strategy picker: what fits now for ${ui.family === "selling" ? "selling" : "buying"}`;
    const s = p.situation;
    const trend = s.trend > 0 ? "up" : s.trend < 0 ? "down" : "none";
    const sit = byId("pick-situation");
    sit.replaceChildren(
      chip("Regime", `${s.regime}${isNum(s.regime_probability) ? " " + num(s.regime_probability * 100) + "%" : ""} (${s.regime_source})`),
      chip("Trend", `${trend}${isNum(s.trend_z) ? " · z " + signed(s.trend_z, 2) : ""}`),
      chip("IV vs forecast", `${ivPct(s.iv, 1)} / ${ivPct(s.forecast, 1)} · ${s.iv_verdict}`),
      chip("Put wall / wall", `${num(s.put_wall)} / ${num(s.call_wall)}${s.inside_range ? " · inside" : " · outside"}`),
      chip("Event ahead", s.event || "none"),
    );
    if (s.sharp_fall) sit.append(chip("Shock", "sharp fall"));
    if (s.iv_spiked) sit.append(chip("IV", "already spiked"));
    const list = byId("pick-list");
    list.replaceChildren();
    for (const c of p.candidates) {
      const row = div("pick-row" + (c.key === ui.strategy ? " current" : ""));
      const meter = div("meter");
      const fill = document.createElement("span");
      fill.style.width = `${Math.round(c.score * 100)}%`;
      meter.append(fill);
      meter.title = `rule score ${num(c.score, 2)}`;
      const why = div("pick-why", c.reasons.join(" · "));
      let action;
      if (c.key === "no_trade") {
        action = div("pick-eval", "");
      } else if (c.evaluation && c.evaluation.take !== undefined && p.candidates.some((x) => x.evaluation)) {
        const e = c.evaluation;
        action = div("pick-eval " + (e.take ? "take" : "skip"),
          (e.take ? "✓ take" : "✗ skip") + (isNum(e.expected_value) ? ` · EV ${num(e.expected_value)}` : ""));
        action.append(" ", button("Select", () => selectStrategy(c.key), "quiet row-btn", `Select ${c.title}`));
      } else {
        action = button("Select", () => selectStrategy(c.key), "quiet row-btn", `Select ${c.title}`);
      }
      row.append(div("pick-name" + (c.key === "no_trade" ? " none" : ""), c.title), meter, why, action);
      list.append(row);
    }
  }

  byId("pick-rank").addEventListener("change", () => { ui.pickRank = byId("pick-rank").checked; schedule("none"); });

  // Best for now: the three strategies of the whole library that suit this minute's market (optionselling/suggest.py).
  // On while the button is pressed; every refresh brings a new ranking as the market and the clock move.
  const SIDE_WORD = { selling: "Selling", buying: "Buying" };
  const escapeHtml = (t) => String(t).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);

  function useSuggestion(key, family) {
    if (family && ui.family !== family) {
      const tab = document.querySelector(`[data-family="${family}"]`);
      if (tab) tab.click();
    }
    selectStrategy(key);
    const build = byId("payoff-legend");
    const card = build && build.closest("section.card");
    if (card) card.scrollIntoView({ behavior: "smooth", block: "start" });
  }

  function suggestSituation(sg) {
    const s = sg.situation || {};
    const t = sg.time || {};
    const parts = [];
    const trend = s.trend > 0 ? "up" : s.trend < 0 ? "down" : "no clear trend";
    parts.push(`<b>${escapeHtml(s.regime || "–")}</b> market, ${s.trend ? "trend <b>" + trend + "</b>" : trend}${isNum(s.trend_z) ? " (z " + signed(s.trend_z, 2) + ")" : ""}`);
    if (isNum(s.iv)) parts.push(`IV ${ivPct(s.iv, 1)} vs forecast ${ivPct(s.forecast, 1)}: <b>${escapeHtml(s.iv_verdict)}</b>`);
    if (isNum(s.put_wall) && isNum(s.call_wall)) parts.push(`${s.inside_range ? "inside" : "outside"} the walls ${num(s.put_wall)}–${num(s.call_wall)}`);
    parts.push(s.event ? `event ahead: <b>${escapeHtml(s.event)}</b>` : "no major event in the next day");
    if (s.sharp_fall) parts.push("<b>sharp fall</b>" + (s.iv_spiked ? ", IV already spiked" : ""));
    if (isNum(t.sessions_to_expiry)) parts.push(`${t.sessions_to_expiry} session${t.sessions_to_expiry === 1 ? "" : "s"} to expiry`);
    if (isNum(t.minutes_left)) parts.push(t.minutes_left > 0 ? `${Math.floor(t.minutes_left / 60)}h ${t.minutes_left % 60}m of the session left` : "market closed");
    const at = sg.at ? sg.at.slice(11, 16) : "";
    return parts.join(" · ") + `. <span class="muted">As of ${escapeHtml(at)}: ${sg.considered} strategies scored, ` +
      `${sg.evaluated} simulated${sg.shown_once ? ", " + sg.shown_once + " with the same payoff as another shown once" : ""}.</span>`;
  }

  function suggestCard(d, x, i) {
    const card = div("suggest-card" + (x.key === ui.strategy ? " current" : "") + (x.blocked && x.blocked.length ? " blocked" : ""));
    const view = findStrategy(d, x.key);
    const icon = document.createElement("div");
    icon.innerHTML = payoffIconSvg(view && view.icon, "sg-" + x.key);
    const title = div("suggest-title", x.title);
    const side = document.createElement("span");
    side.className = "side";
    side.textContent = SIDE_WORD[x.family] || x.family;
    title.append(side);
    const meta = div("strat-meta");
    meta.innerHTML = view ? tileMeta(view) : "";
    const n = x.numbers || {};
    const nums = div("suggest-nums");
    if (isNum(x.expected_pct)) nums.insertAdjacentHTML("beforeend", `<span title="The history-trained ranker's expected result to expiry, as a share of the capital the trade ties up">History model <b>${x.expected_pct >= 0 ? "+" : "−"}${Math.abs(x.expected_pct).toFixed(1)}%</b></span>`);
    if (isNum(n.prob_profit)) nums.insertAdjacentHTML("beforeend", `<span>Chance of profit <b>${num(n.prob_profit * 100)}%</b></span>`);
    if (isNum(n.expected_value)) nums.insertAdjacentHTML("beforeend", `<span>Expected <b>${n.expected_value >= 0 ? "+" : "−"}₹${num(Math.abs(n.expected_value))}</b></span>`);
    if (isNum(n.tail_loss)) nums.insertAdjacentHTML("beforeend", `<span>Bad day (worst 5%) <b>−₹${num(Math.abs(n.tail_loss))}</b></span>`);
    const why = document.createElement("ul");
    why.className = "suggest-why";
    for (const r of (x.reasons || []).slice(0, 6)) {
      const li = document.createElement("li");
      if (isNum(r.points)) li.className = r.points > 0 ? "plus" : "minus";
      li.textContent = r.text;
      why.append(li);
    }
    card.append(div("suggest-rank", String(i + 1)), icon.firstChild, title, meta);
    if (nums.childNodes.length) card.append(nums);
    card.append(why);
    if (x.same_as && x.same_as.length) card.append(div("suggest-same", "Same payoff at expiry: " + x.same_as.join(", ")));
    const chosen = x.key === ui.strategy;
    const use = button(chosen ? "Selected" : "Use this", () => useSuggestion(x.key, x.family), "use-btn" + (chosen ? " quiet" : ""),
      `Use suggestion ${i + 1}: ${x.title}`);
    card.append(use);
    return card;
  }

  function suggestBasis(sg) {
    const m = sg.model;
    if (sg.ranked_by !== "model" || !m) {
      return "Ranked by rules: how each strategy's exposures fit the market now, and the entry evaluator's simulation.";
    }
    const yr = (s) => (s || "").slice(0, 4);
    let text = `Ranked by a model trained on ${IXL} history ${yr(m.first_day)}–${yr(m.last_day)}: it ranks the six core ` +
      "credit trades by their expected result and says when to stand aside. Tested year by year on unseen years, it beat " +
      `the rule-based pick in ${m.beats_rules_years} of ${m.years} years and always selling a straddle in ` +
      `${m.beats_straddle_years}`;
    if (m.real_days) text += `; checked on ${m.real_days} days of real NSE prices too`;
    const later = ui.data && pickedExpiry(ui.data) !== ui.data.expiry
      ? ` It learned on the nearest expiry, so on ${expiryLabel(pickedExpiry(ui.data))} take its order as a rough guide.` : "";
    return text + ". Ties keep its order. Other ideas below are ranked by rules." + later;
  }

  function drawSuggest(d) {
    const btn = byId("suggest-btn");
    const body = byId("suggest-body");
    btn.setAttribute("aria-pressed", String(!!ui.suggest));
    btn.textContent = ui.suggest ? "Hide suggestions" : "Suggest the best 3";
    body.hidden = !ui.suggest;
    if (!ui.suggest) { body.replaceChildren(); return; }
    const sg = d && d.picks && d.picks.suggest;
    if (!sg) { body.replaceChildren(div("note", "Working out the best three… (needs at least 10 days of history)")); return; }
    if (sg.error) { body.replaceChildren(div("note", "No suggestions: " + sg.error)); return; }
    const parts = [];
    const sit = div("suggest-situation");
    sit.innerHTML = suggestSituation(sg);
    parts.push(sit);
    parts.push(div("suggest-basis", suggestBasis(sg)));
    if (sg.no_trade && sg.no_trade.best) {
      const aside = div("suggest-aside");
      aside.innerHTML = "<b>Standing aside looks best right now.</b> " +
        escapeHtml((sg.no_trade.reasons || []).join("; ") || "nothing scores above no trade") +
        ". The three below are the best if you do trade.";
      parts.push(aside);
    }
    const grid = div("suggest-grid");
    sg.top.forEach((x, i) => grid.append(suggestCard(d, x, i)));
    parts.push(grid);
    if (sg.next && sg.next.length) {
      const next = div("suggest-next", "Next closest: ");
      for (const x of sg.next) next.append(button(x.title, () => useSuggestion(x.key, x.family), "quiet", `Use ${x.title}`));
      next.append("· or browse all of them below.");
      parts.push(next);
    }
    body.replaceChildren(...parts);
  }

  byId("suggest-btn").addEventListener("click", () => {
    ui.suggest = !ui.suggest;
    saveUi();
    drawSuggest(ui.data);
    if (ui.suggest) schedule("none");
  });

  function drawEvaluation(d) {
    const box = byId("eval-box");
    const e = onPickedExpiry(d) ? d.evaluation : null;
    box.hidden = !e;
    if (!e) return;
    const verdict = byId("eval-verdict");
    if (e.error) {
      verdict.className = "carry-verdict skip";
      verdict.textContent = e.error;
      byId("eval-stats").replaceChildren();
      byId("eval-checks").replaceChildren();
      byId("eval-reasons").textContent = "";
      return;
    }
    verdict.className = "carry-verdict " + (e.take ? "carry" : "no");
    verdict.textContent = `${e.take ? "✓ Take" : "✗ Avoid"}: ${e.title} (${e.side}${e.side === "buying" ? ", " + e.holding : ""})`;
    const n = e.numbers;
    const items = [
      stat("Chance of profit", `${num(n.prob_profit * 100)}%`),
      stat("Chance of SL", `${num(n.prob_sl * 100)}%`),
      stat("Expected value", num(n.expected_value)),
      stat("Tail loss (worst 5%)", num(n.tail_loss)),
      stat("Worst case", num(n.worst_case)),
      stat("Margin used", num(n.margin_used)),
      stat("Risk-reward", `${num(n.planned_risk_reward, 2)} planned · ${num(n.win_loss_ratio, 2)} simulated`),
      stat("Planned loss", num(n.planned_loss)),
    ];
    if (e.side === "buying") {
      items.push(
        stat("Past breakeven in window", `${num(n.prob_past_balance_in_window * 100)}%`),
        stat("Premium at risk", num(n.premium_at_risk)),
        stat("Scenario best / worst", `${num(n.scenario_best)} / ${num(n.scenario_worst)}`),
        stat("Latent vs forecast move", `${num(n.implied_move, 1)} / ${num(n.forecast_move, 1)}`),
      );
    }
    byId("eval-stats").replaceChildren(...items);
    const checks = byId("eval-checks");
    checks.replaceChildren();
    const rows = e.breaches.map((b) => ({ status: "breach", name: "Hard rule", detail: b })).concat(e.checks);
    if (!e.take && Array.isArray(e.reasons)) {
      const shown = new Set(rows.map((r) => `${r.name}: ${r.detail}`).concat(e.breaches));
      for (const r of e.reasons) {
        if (!shown.has(r)) rows.unshift({ status: "fail", name: "Avoid rule", detail: r });
      }
    }
    for (const c of rows) {
      const row = div("chk " + c.status);
      row.append(div("st", STATUS_TEXT[c.status] || c.status), div("", c.name), div("cd", c.detail));
      checks.append(row);
    }
    byId("eval-reasons").textContent = `${n.paths} simulated paths over ${num(n.sessions, 2)} session(s) (${n.method}); `
      + `regime ${e.regime || "n/a"}. Hard rules are always applied; no model can override them.`;
  }

  function volatilityTiles(d) {
    const v = d.volatility;
    if (!v) return [];
    const g = v.gap;
    const label = { rich: "IV rich: favours sellers", cheap: "IV cheap: favours buyers", fair: "IV fair" };
    return [tile("Volatility forecast", `${num(v.to_expiry * 100, 2)}%`,
      g ? `to expiry · IV gap ${signed(g.gap * 100, 2)} pts · ${label[g.verdict]}` : "to expiry")];
  }

  const VERDICT_TEXT = { cheap: "✓ cheap", fair: "• fair", rich: "! rich" };

  const carrySessions = () => (ui.holding === "swing" ? 3 : 1);

  function drawCarry(d) {
    const box = byId("carry-box");
    const c = d.carry;
    box.hidden = !(c && ui.family === "buying");
    if (box.hidden) return;
    const verdict = byId("carry-verdict");
    const kind = c.kind === "U" ? "long call" : "long put";
    verdict.className = "carry-verdict " + (c.carry ? "carry" : "skip");
    verdict.textContent = c.carry
      ? `✓ Carry: ${c.holding} ${kind}, strike ${num(c.strike)} on ${c.expiry}, ${c.units} unit(s)`
      : `• Skip the ${c.holding} trade`;
    const ev = c.ev || {};
    const odds = c.gap_odds || {};
    byId("carry-stats").replaceChildren(
      stat("EV one night", isNum(ev.one_night) ? `${signed(ev.one_night, 1)} pts/option` : "–"),
      stat("EV two nights", isNum(ev.two_nights) ? `${signed(ev.two_nights, 1)} pts/option` : "–"),
      stat("EV until target", isNum(ev.until_target) ? `${signed(ev.until_target, 1)} pts/option` : "–"),
      stat("Gap odds", isNum(odds.favourable)
        ? `${num(odds.favourable * 100)}% fav · ${num(odds.adverse * 100)}% adv` : "–"),
      stat("SL / target", c.carry ? `${num(c.sl_gd)} / ${num(c.target_gd)}` : "–"),
      stat("Size factor", `${num((c.size_factor || 1) * 100)}%`),
    );
    if (c.morning_plan && c.morning_plan.length) {
      simpleTable(byId("carry-plan"), [["Next-morning gap", "text"], ["Chance"], ["Plan", "text"]],
        c.morning_plan.map((p) => [p.gap, isNum(p.chance) ? `${num(p.chance * 100)}%` : "–", p.action]));
    } else {
      byId("carry-plan").replaceChildren();
    }
    byId("carry-reasons").textContent = (c.reasons || []).join(" · ") +
      " · Designed for the last part of the session; the holding toggle in the paper picks BTST (1 night) or swing (3 sessions).";
    byId("carry-place").disabled = !c.carry || !(d.simulator && d.simulator.available);
  }

  byId("carry-place").addEventListener("click", () => simAct({ action: "place_carry", sessions: carrySessions() }));

  function drawEdge(d) {
    const box = byId("edge-box");
    const v = onPickedExpiry(d) ? d.strategy_volatility || d.volatility : null;
    box.hidden = !(v && ui.family === "buying");
    if (box.hidden) return;
    const pctile = isNum(v.iv_percentile) ? ` · ATM IV at the ${num(v.iv_percentile)}th percentile of its history` : "";
    const richOnes = v.edges.filter((e) => e.verdict === "rich");
    byId("edge-note").textContent =
      `Options of the ${expiryLabel(pickedExpiry(d))} expiry. Holding window ${num(v.window_days, 2)} day(s), forecast volatility ${num(v.window_sigma * 100, 2)}% (${v.model.replace("_", " ")})${pctile}. ` +
      (richOnes.length ? richOnes[0].suggestion + "." : "No candidate is rich.") +
      " Trades flagged cheap should do better than trades flagged rich, after costs; check that in backtests.";
    simpleTable(byId("edge-table"),
      [["Style", "text"], ["Kind", "text"], ["Strike"], ["Premium"], ["Implied move"], ["Forecast move"], ["Balance move"],
        ["P(exceed)"], ["EV after costs"], ["Verdict", "text"]],
      v.edges.map((e) => [e.style, KINDS[e.kind] || e.kind, num(e.strike), num(e.premium, 2), num(e.implied_move, 1),
        num(e.forecast_move, 1), signed(e.balance_move, 1), `${num(e.prob_exceed * 100, 1)}%`, num(e.ev),
        VERDICT_TEXT[e.verdict] + (e.iv_crush_event ? " · IV crush risk" : "")]));
    byId("edge-table").querySelectorAll("tbody tr").forEach((tr, i) => {
      tr.lastChild.classList.add("verdict-" + v.edges[i].verdict);
      tr.lastChild.title = v.edges[i].reasons.join("; ");
    });
  }

  // ------------------------------------------------------------------ OI by strike

  function drawOI(d) {
    legend(byId("oi-legend"), [
      { label: "Upper OI (above)", series: 1 },
      { label: "Lower OI (below)", series: 2 },
    ]);
    const box = byId("oi-chart");
    const rows = d.chain;
    if (!rows.length) { box.replaceChildren(); return; }
    const narrow = box.clientWidth < 560;
    const { svg, w, h } = newChart(box, "Open interest by strike: upper above the zero line, lower below", 0.3, narrow ? 220 : 240, 340);
    const pad = { l: narrow ? 40 : 52, r: 8, t: 34, b: 30 };
    const up = rows.map((r) => (r.upper && isNum(r.upper.oi) ? r.upper.oi : 0));
    const lo = rows.map((r) => (r.lower && isNum(r.lower.oi) ? r.lower.oi : 0));
    const top = Math.max(1, ...up, ...lo);
    const tk = niceTicks(0, top, 3).filter((t) => t > 0);
    const reach = Math.max(top, tk.length ? tk[tk.length - 1] : top) * 1.12;
    const y = linear(-reach, reach, h - pad.b, pad.t);
    const plotW = w - pad.l - pad.r;
    const band = plotW / rows.length;
    const colW = Math.max(2, Math.min(24, band - 2));
    const fmt = axisFormat(tk);

    for (const t of tk) {
      for (const v of [t, -t]) {
        svgEl("line", { x1: pad.l, x2: w - pad.r, y1: y(v), y2: y(v), class: "grid-line" }, svg);
        svgText(svg, pad.l - 6, y(v) + 4, fmt(t), { "text-anchor": "end" });
      }
    }
    svgEl("line", { x1: pad.l, x2: w - pad.r, y1: y(0), y2: y(0), class: "axis-line" }, svg);
    svgText(svg, pad.l - 6, y(0) + 4, "0", { "text-anchor": "end" });

    const step = d.strike_step || (rows.length > 1 ? rows[1].strike - rows[0].strike : 1);
    const xOf = (value) => pad.l + band * ((value - rows[0].strike) / step) + band / 2;
    const every = Math.max(1, Math.ceil(rows.length / Math.max(1, Math.floor(plotW / 56))));
    const f = d.features;

    rows.forEach((r, i) => {
      const cx = xOf(r.strike);
      const upPath = columnPath(cx - colW / 2, colW, y(0) - 1, y(up[i]));
      if (upPath) svgEl("path", { d: upPath, class: "s1" }, svg);
      const loPath = columnPath(cx - colW / 2, colW, y(0) + 1, y(-lo[i]));
      if (loPath) svgEl("path", { d: loPath, class: "s2" }, svg);
      if (i % every === 0) svgText(svg, cx, h - pad.b + 16, num(r.strike), { "text-anchor": "middle" });
      if (r.strike === f.call_wall) svgText(svg, cx, y(up[i]) - 6, narrow ? "Wall" : "Call wall", { "text-anchor": "middle", class: "label-strong" });
      if (r.strike === f.put_wall) svgText(svg, cx, y(-lo[i]) + 14, narrow ? "Trough" : "Put wall", { "text-anchor": "middle", class: "label-strong" });
    });

    const ax = xOf(d.spot);
    svgEl("line", { x1: ax, x2: ax, y1: pad.t - 12, y2: h - pad.b, class: "marker-line" }, svg);
    svgText(svg, Math.min(Math.max(ax, pad.l + 50), w - pad.r - 50), 14, `Spot ${num(d.spot, 2)}`,
      { "text-anchor": "middle", class: "label-strong" });

    rows.forEach((r, i) => {
      const hit = svgEl("rect", { x: pad.l + band * i, y: pad.t, width: band, height: h - pad.t - pad.b, class: "hit" }, svg);
      const change = (cell) => (cell && isNum(cell.oi_change) ? signed(cell.oi_change) : "–");
      const tag = (cell) => (cell && cell.label ? ` · ${cell.label}` : "");
      bindHover(hit, () => ({
        head: `Strike ${num(r.strike)}`,
        rows: [
          { value: num(up[i]), label: "Upper OI", series: 1 },
          { value: change(r.upper), label: "change" + tag(r.upper) },
          { value: num(lo[i]), label: "Lower OI", series: 2 },
          { value: change(r.lower), label: "change" + tag(r.lower) },
        ],
      }));
    });
  }

  function drawBuildup(d) {
    const box = byId("buildup");
    if (!d.has_prev) {
      box.textContent = "OI change and build-up labels appear once there is an earlier snapshot.";
      return;
    }
    const c = d.buildup_counts;
    box.textContent = "OI change since the last snapshot: " + Object.keys(c).map((k) => `${k} ${c[k]}`).join(" · ");
  }

  // ------------------------------------------------------------------ IV smile

  function drawCurve(d) {
    legend(byId("curve-legend"), [
      { label: "Upper IV", series: 1, mark: "dot" },
      { label: "Lower IV", series: 2, mark: "dot" },
      { label: "IV smile", series: 3, mark: "line" },
    ]);
    const box = byId("curve-chart");
    const note = byId("curve-note");
    const rows = d.chain;
    const line = d.curve ? d.curve.line : [];
    const values = [];
    rows.forEach((r) => {
      if (r.strike >= d.futures && r.upper && isNum(r.upper.iv)) values.push(r.upper.iv * 100);
      if (r.strike <= d.futures && r.lower && isNum(r.lower.iv)) values.push(r.lower.iv * 100);
    });
    line.forEach((p) => values.push(p.iv * 100));
    if (!values.length || rows.length < 2) {
      box.replaceChildren();
      note.textContent = "No IV could be solved for this snapshot.";
      return;
    }
    const { svg, w, h } = newChart(box, "Implied volatility by strike with the fitted IV smile", 0.62, 220, 320);
    const pad = { l: 44, r: 12, t: 14, b: 30 };
    let lo = Math.min(...values);
    let hi = Math.max(...values);
    const spanY = Math.max(0.5, hi - lo);
    lo -= spanY * 0.08;
    hi += spanY * 0.08;
    const first = rows[0].strike;
    const last = rows[rows.length - 1].strike;
    const x = linear(first, last, pad.l, w - pad.r);
    const y = linear(lo, hi, h - pad.b, pad.t);

    for (const t of niceTicks(lo, hi, 4)) {
      svgEl("line", { x1: pad.l, x2: w - pad.r, y1: y(t), y2: y(t), class: "grid-line" }, svg);
      svgText(svg, pad.l - 6, y(t) + 4, num(t, spanY < 3 ? 1 : 0), { "text-anchor": "end" });
    }
    svgEl("line", { x1: pad.l, x2: w - pad.r, y1: h - pad.b, y2: h - pad.b, class: "axis-line" }, svg);
    for (const t of niceTicks(first, last, Math.max(2, Math.floor((w - pad.l - pad.r) / 80)))) {
      svgText(svg, x(t), h - pad.b + 16, num(t), { "text-anchor": "middle" });
    }
    svgText(svg, pad.l, pad.t - 4, "IV %", { "text-anchor": "start" });

    // Outer options only (upper at or above the futures, lower at or below): the two kinds share one IV
    // per strike, so plotting both would hide one series under the other.
    rows.forEach((r) => {
      if (r.strike >= d.futures && r.upper && isNum(r.upper.iv)) svgEl("circle", { cx: x(r.strike), cy: y(r.upper.iv * 100), r: 4, class: "dot s1" }, svg);
      if (r.strike <= d.futures && r.lower && isNum(r.lower.iv)) svgEl("circle", { cx: x(r.strike), cy: y(r.lower.iv * 100), r: 4, class: "dot s2" }, svg);
    });
    if (line.length) {
      svgEl("path", { d: linePath(line.map((p) => p.strike), line.map((p) => p.iv * 100), x, y), class: "line l3" }, svg);
    }

    const cross = svgEl("line", { x1: 0, x2: 0, y1: pad.t, y2: h - pad.b, class: "crosshair", visibility: "hidden" }, svg);
    const overlay = svgEl("rect", { x: pad.l, y: pad.t, width: w - pad.l - pad.r, height: h - pad.t - pad.b, class: "overlay" }, svg);
    const center = rows.find((r) => r.strike === d.central_strike) || rows[Math.floor(rows.length / 2)];
    const nearest = (evt) => {
      const value = x.invert(svgPointX(svg, w, evt));
      return rows.reduce((best, r) => (Math.abs(r.strike - value) < Math.abs(best.strike - value) ? r : best), rows[0]);
    };
    bindHover(overlay, (evt) => {
      const r = evt ? nearest(evt) : center;
      cross.setAttribute("x1", x(r.strike));
      cross.setAttribute("x2", x(r.strike));
      cross.setAttribute("visibility", "visible");
      const curveIV = (r.upper && r.upper.curve_iv) ?? (r.lower && r.lower.curve_iv);
      return {
        head: `Strike ${num(r.strike)}`,
        rows: [
          { value: ivPct(r.upper && r.upper.iv) + "%", label: "Upper IV", series: 1 },
          { value: ivPct(r.lower && r.lower.iv) + "%", label: "Lower IV", series: 2 },
          { value: ivPct(curveIV) + "%", label: "IV smile", series: 3 },
        ],
      };
    }, () => cross.setAttribute("visibility", "hidden"));

    note.textContent = d.curve
      ? `Degree ${d.curve.degree} fit on ${d.curve.points_used} outer options, weighted by vega · error ${num(d.curve.rmse * 100, 3)} IV pts`
      : "Too few outer options to fit a IV smile.";
  }

  // ------------------------------------------------------------------ analyzer summary

  function drawSummary(d) {
    const box = byId("summary");
    box.replaceChildren();
    d.summary.split("\n").filter((ln) => ln && !ln.startsWith("Cautions")).forEach((ln, i) => {
      box.append(div(i === 0 ? "first" : "", ln.replace(/ {2,}/g, " ")));
    });
  }

  // ------------------------------------------------------------------ Option chain table

  const PRICE_COLS = [
    ["oi", "OI", 0], ["oi_change", "OI chg", "signed"], ["volume", "Volume", 0],
    ["bid", "Bid", 2], ["ask", "Ask", 2], ["ltp", "LTP", 2],
  ];
  const SENS_COLS = [
    ["iv", "IV %", "iv"], ["delta", "Delta", 3], ["gamma", "Gamma", 5],
    ["theta", "Theta", 2], ["vega", "Noise-sens.", 2], ["gap", "Gap", 2],
  ];
  const PRICE_COLS_NARROW = [["oi", "OI", 0], ["ltp", "LTP", 2]];
  const SENS_COLS_NARROW = [["iv", "IV %", "iv"], ["delta", "Delta", 3]];

  function cellText(cell, col) {
    if (!cell) return "–";
    const v = cell[col[0]];
    if (col[2] === "signed") return signed(v);
    if (col[2] === "iv") return ivPct(v);
    return num(v, col[2]);
  }

  function addTh(row, text, span, cls) {
    const th = document.createElement("th");
    th.textContent = text;
    if (span) th.colSpan = span;
    if (cls) th.className = cls;
    row.append(th);
    return th;
  }

  function addTd(row, text, cls, title) {
    const td = row.insertCell();
    td.textContent = text;
    if (cls) td.className = cls;
    if (title) td.title = title;
    return td;
  }

  // Every strike the desk has for the expiry on show: the ones around the money and, above and below them, the rest
  // the broker sent.
  function chainRows(d) {
    return d.chain.concat(d.chain_far || []).sort((a, b) => a.strike - b.strike);
  }

  // The Prices view, laid out like a broker's option chain: calls on the left, the strike in the middle, puts mirrored
  // on the right, each with its price and the change on the day. OI and its change sit on the outside and as two bars
  // under the strike (calls left, puts right). Hover a row for Buy, Sell and Chart at the outer edges.
  // A phone has three columns (call price, strike with the bars, put price), the expiry picker in the header, and Buy,
  // Sell and Chart in a line of their own under the tapped strike, so they never cover a price; tap it again, tap
  // elsewhere or scroll and they go. Buy and Sell open the order gateway.
  // The desk's index as option symbols print it, and its short name (trade.js reads them from the server).
  function deskSym() { return (window.deskTrade && window.deskTrade.desk && window.deskTrade.desk.symbol) || "NIFTY"; }
  function deskLabel() { return (window.deskTrade && window.deskTrade.desk && window.deskTrade.desk.label) || "Nifty"; }

  function chainTrade(d, strike, kind, cell, side) {
    const exp = d.chain_expiry || d.expiry;
    const entry = isNum(cell.value) ? cell.value : (isNum(cell.ltp) ? cell.ltp : 0);
    const leg = { kind, side, strike, expiry: exp, units: 1, entry, entry_iv: isNum(cell.iv) ? cell.iv : null };
    if (window.deskTrade) {
      window.deskTrade.openGateway({ title: `${side === "direct" ? "Buy" : "Sell"} ${deskSym()} ${expiryLabel(exp)} ${num(strike)} ${KINDS[kind]}`,
        legs: [leg], source: "chain" });
    } else {
      addLegsToBasket([leg], `${deskSym()} ${num(strike)} ${KINDS[kind]}`, false, null);
    }
  }

  function chainChart(d, strike, kind) {
    const exp = d.chain_expiry || d.expiry;
    if (window.deskTrade) {
      window.deskTrade.openChart({ segment: "OPTION", underlying: deskSym(), expiry: exp, strike, option_type: KINDS[kind],
        kind, name: `${deskSym()} ${expiryLabel(exp)} ${num(strike)} ${KINDS[kind]}` });
    }
  }

  // The gap between the buying and the selling price, in percent of the price between them: what getting in and out costs.
  const WIDE_GAP = 1.2;
  function priceGap(c) {
    if (!c || !isNum(c.bid) || !isNum(c.ask) || c.bid <= 0 || c.ask < c.bid) return null;
    return ((c.ask - c.bid) / ((c.ask + c.bid) / 2)) * 100;
  }
  // both options at the money, in and out once, for one lot
  function gapNote(d, rows, lot) {
    const mid = d.chain_central_strike !== undefined ? d.chain_central_strike : d.central_strike;
    const r = rows.find((x) => x.strike === mid);
    if (!r || !lot || priceGap(r.upper) === null || priceGap(r.lower) === null) return "";
    const cost = (r.upper.ask - r.upper.bid + r.lower.ask - r.lower.bid) * lot;
    return `Gap is the difference between the buying and the selling price. Getting in and out of one lot of the ${num(mid)} call and put costs about ₹${inrWhole(cost)} in gaps. `;
  }
  const inrWhole = (v) => Math.round(v).toLocaleString("en-IN");

  const strikeText = (k) => num(k, Number.isInteger(k) ? 0 : 2);   // a stock's strikes can be halves: 292.50

  // One chain table in the Prices layout: the index's on Market, a stock's on its page (stocks.js). `o` says where it is
  // drawn and what its Buy, Sell, Chart and expiry picker do.
  function priceChain(o) {
    const { table, wrap } = o;
    // The row whose Buy and Sell are open (kept over redraws), and where the page stood when it was opened.
    const sel = { strike: null, top: 0, page: 0 };
    let chainShown = "";

    function closeRow() {
      if (sel.strike === null) return;
      sel.strike = null;
      table.querySelectorAll("tr.sel").forEach((x) => x.classList.remove("sel"));
      table.querySelectorAll("tr.gc-actrow").forEach((x) => {
        const above = x.offsetTop < wrap.scrollTop ? x.offsetHeight : 0;   // the rows on screen stay where they are
        x.remove();
        if (above) wrap.scrollTop -= above;
      });
    }
    const moved = () => {
      if (Math.abs(wrap.scrollTop - sel.top) > 12 || Math.abs(window.scrollY - sel.page) > 12) closeRow();
    };
    wrap.addEventListener("scroll", moved, { passive: true });
    window.addEventListener("scroll", moved, { passive: true });
    document.addEventListener("click", (e) => { if (!(table.contains(e.target) && e.target.closest(".gc-row, .gc-actrow"))) closeRow(); });

    function draw(d) {
      // the strike at the top of the list now, to come back to it when strikes were added or the spot line moved
      const headH = table.tHead ? table.tHead.offsetHeight : 0;
      const topRow = [...table.querySelectorAll("tr.gc-row")].find((x) => x.offsetTop + x.offsetHeight > wrap.scrollTop + headH);
      const anchor = topRow ? { strike: topRow.dataset.strike, off: topRow.offsetTop - wrap.scrollTop } : null;
      const narrow = (window.deskBasket ? window.deskBasket.layout(o) : wrap.parentElement.clientWidth) < 548;
      wrap.classList.toggle("bleed", narrow);
      o.expiryRow.classList.toggle("in-head", narrow);
      table.className = "num gchain" + (narrow ? " narrow" : "");
      const exp = d.chain_expiry || d.expiry;
      const exps = d.chain_expiries || d.expiries || [exp];
      // a refresh keeps the header, so an open expiry list on a phone stays open
      const headKey = `${narrow}|${exp}|${exps.join()}`;
      if (table.tHead && table.tHead.dataset.key === headKey) {
        [...table.tBodies].forEach((b) => b.remove());
      } else {
        table.replaceChildren();
        const head = table.createTHead().insertRow();
        table.tHead.dataset.key = headKey;
        if (narrow) {
          addTh(head, "Call Price");
          addTh(head, "");
          addTh(head, "Put Price");
          const pick = document.createElement("select");
          pick.className = "gc-expiry";
          pick.setAttribute("aria-label", "Expiry");
          pick.append(...exps.map((e) => new Option(expiryLabel(e), e, e === exp, e === exp)));
          pick.addEventListener("change", () => o.choose(pick.value));
          head.cells[1].append(pick);
        } else {
          for (const h of ["Call OI", "Call LTP", `${o.sym()} · ${expiryLabel(exp)}`, "Put LTP", "Put OI"]) addTh(head, h);
        }
      }
      const rows = chainRows(d);
      const maxOi = Math.max(1, ...rows.flatMap((r) => [r.upper && r.upper.oi, r.lower && r.lower.oi].filter(isNum)));
      const inr = (v, n) => (isNum(v) ? v.toLocaleString("en-IN", { minimumFractionDigits: n, maximumFractionDigits: n }) : "–");
      const change = (td, pct) => {
        if (!isNum(pct)) return;
        const sub = document.createElement("small");
        const flat = Math.abs(pct) < 0.005;
        sub.className = "gc-chg " + (flat ? "muted" : (pct > 0 ? "up" : "down"));
        sub.textContent = flat ? "0.00%" : `${signed(pct, 2)}%`;
        td.append(sub);
      };
      const body = table.createTBody();
      const spot = d.spot;
      const f = d.chain_walls || d.features || {};
      let spotTr = null;
      const spotRow = () => {
        spotTr = body.insertRow();
        spotTr.className = "gchain-spot";
        const td = spotTr.insertCell();
        td.colSpan = narrow ? 3 : 5;
        const tag = document.createElement("span");
        const ix = o.move(d);
        const move = ix && isNum(ix.change) && isNum(ix.change_pct) ? `${signed(ix.change, 2)} (${num(Math.abs(ix.change_pct), 2)}%)` : "";
        tag.textContent = move ? `${num(spot, 2)} ${narrow ? "\u2002" : " | "} ${move}` : `${o.label()} ${num(spot, 2)}`;
        td.append(tag);
      };
      const actsFor = (r, kind, c) => {
        const acts = document.createElement("span");
        acts.className = "chain-acts";
        const name = `${o.sym()} ${strikeText(r.strike)} ${KINDS[kind]}`;
        const mk = (text, cls, title, fn) => {
          const b = document.createElement("button");
          b.type = "button";
          b.className = `chain-bs ${cls}`;
          b.textContent = text;
          b.title = title;
          b.setAttribute("aria-label", title);
          b.addEventListener("click", (e) => { e.stopPropagation(); closeRow(); fn(); });
          return b;
        };
        acts.append(
          mk(narrow ? "Buy" : "B", "buy", `Buy ${name}`, () => o.trade(d, r.strike, kind, c, "direct")),
          mk(narrow ? "Sell" : "S", "sell", `Sell ${name}`, () => o.trade(d, r.strike, kind, c, "inverse")),
          mk(narrow ? "Chart" : "↗", "chart", `Chart of ${name}`, () => o.chart(d, r.strike, kind, c)),
        );
        return acts;
      };
      const edgeCell = (tr, r, kind, c, wall) => {
        const td = tr.insertCell();
        td.className = `gc-edge ${kind === "U" ? "call" : "put"}`;
        const val = document.createElement("span");
        val.className = "gc-oi" + (wall ? " wall" : "");
        val.textContent = c ? inr(c.oi, 0) : "–";
        const box = document.createElement("div");
        box.className = "gc-oibox";
        box.append(val);
        if (c) change(box, c.day_oi_change_pct);
        td.append(box);
        if (c) td.append(actsFor(r, kind, c));
      };
      // a phone's Buy, Sell and Chart: a line under the tapped strike, calls left and puts right
      const actRow = (tr, r) => {
        const x = body.insertRow(tr.sectionRowIndex + 1);
        x.className = "gc-actrow";
        const td = x.insertCell();
        td.colSpan = 3;
        const box = document.createElement("div");
        for (const [kind, c] of [["U", r.upper], ["L", r.lower]]) {
          const half = document.createElement("div");
          if (c) {
            const name = document.createElement("small");
            name.textContent = `${strikeText(r.strike)} ${KINDS[kind]}`;
            half.append(name, actsFor(r, kind, c));
          }
          box.append(half);
        }
        td.append(box);
      };
      const ltpCell = (tr, c, kind) => {
        const td = tr.insertCell();
        td.className = "gc-ltp";
        if (!c) { td.textContent = "–"; return; }
        td.dataset.kind = kind;   // a tap on the price puts it in the basket (basket.js)
        const val = document.createElement("span");
        val.className = "gc-val";
        const price = isNum(c.ltp) ? c.ltp : c.value;
        val.textContent = "₹" + inr(price, 2);
        td.append(val);
        change(td, c.day_change_pct);
        const g = priceGap(c);
        if (g !== null) {
          const sub = document.createElement("small");
          sub.className = "gc-gap" + (g > WIDE_GAP ? " wide" : "");
          sub.textContent = `${g > WIDE_GAP ? "wide gap" : "gap"} ${num(g, 1)}%`;
          td.append(sub);
        }
      };
      const oiBars = (td, r) => {
        const box = document.createElement("div");
        box.className = "gc-bars";
        for (const [c, cls] of [[r.upper, "call"], [r.lower, "put"]]) {
          const half = document.createElement("span");
          const bar = document.createElement("i");
          bar.className = cls;
          bar.style.width = `${c && isNum(c.oi) ? Math.max(c.oi > 0 ? 2 : 0, (100 * c.oi) / maxOi).toFixed(1) : 0}%`;
          half.append(bar);
          box.append(half);
        }
        td.append(box);
      };
      for (const r of rows) {
        if (!spotTr && isNum(spot) && r.strike > spot) spotRow();
        const tr = body.insertRow();
        tr.className = "gc-row" + (r.strike === sel.strike ? " sel" : "");
        tr.dataset.strike = r.strike;
        if (!narrow) edgeCell(tr, r, "U", r.upper, r.strike === f.call_wall);
        ltpCell(tr, r.upper, "U");
        const st = tr.insertCell();
        st.className = "strike-cell";
        st.textContent = strikeText(r.strike);
        oiBars(st, r);
        ltpCell(tr, r.lower, "L");
        if (!narrow) edgeCell(tr, r, "L", r.lower, r.strike === f.put_wall);
        if (narrow && r.strike === sel.strike) actRow(tr, r);
        tr.addEventListener("click", () => {
          const was = sel.strike === r.strike;
          closeRow();
          if (was) return;
          Object.assign(sel, { strike: r.strike, top: wrap.scrollTop, page: window.scrollY });
          tr.classList.add("sel");
          if (narrow) actRow(tr, r);
        });
      }
      if (!spotTr && isNum(spot)) spotRow();
      // A new expiry or market opens with the spot in the middle; a refresh stays where you scrolled to.
      const shown = `${d.mode}|${d.chain_expiry || d.expiry}`;
      if (shown !== chainShown && wrap.clientHeight && spotTr) {
        chainShown = shown;
        closeRow();
        wrap.scrollTop = spotTr.offsetTop - wrap.clientHeight / 2;
      } else if (anchor) {
        const back = table.querySelector(`tr.gc-row[data-strike="${anchor.strike}"]`);
        if (back) wrap.scrollTop = back.offsetTop - anchor.off;
        if (sel.strike !== null) sel.top = wrap.scrollTop;
      }
      o.note.textContent = gapNote(d, rows, o.lot(d)) + (narrow ? `Tap a strike to ${GUEST ? "" : "buy, sell or "}see its chart; tap it again or scroll to close. The bars show OI, calls left and puts right.`
        : `Hover a strike for ${GUEST ? "its chart (↗)" : "B (buy), S (sell) and ↗ (chart)"}. The bars show OI, calls left and puts right; bold OI marks the call and put walls.`)
        + " Scroll the list for further strikes.";
      if (window.deskBasket) window.deskBasket.drawn(o, d);
    }
    return { draw, close: closeRow };
  }

  // The index's order basket, shown beside its chain (basket.js). It is the one on the Strategies page.
  const indexBasket = {
    id: "index", button: "chain-basket-on",
    open: () => ui.chainView === "prices" && ui.mode !== "stored",   // a past day's prices can't be traded
    title: () => `${deskLabel()} basket`,
    legs: () => ui.basket,
    leg: (l) => l,
    change(fn) {
      fn(ui.basket);
      // other options than the stop, target and strategy were meant for
      ui.basketTitle = ui.basket.length === 1 ? `${deskSym()} ${num(ui.basket[0].strike)} ${KINDS[ui.basket[0].kind]}` : `${deskLabel()} basket`;
      ui.basketExitRules = null;
      ui.basketSLOverride = null;
      ui.basketTargetOverride = null;
      ui.basketShown = null;
      renderBasket();
    },
    review: () => basketToGateway(),
  };

  let indexChain = null;
  function drawGrowwChain(d) {
    indexChain = indexChain || priceChain({ table: byId("chain"), wrap: byId("chain-wrap"), note: byId("chain-note"), expiryRow: byId("chain-expiries").parentElement, sym: deskSym, label: deskLabel,
      choose: chooseChainExpiry, trade: chainTrade, chart: chainChart, move: (d) => ((d.indices && d.indices.items) || []).find((x) => x.key === deskSym()),
      lot: (d) => (window.DESK && window.DESK.lot) || (d.settings && d.settings.unit_multiple), expiry: expiryLabel, basket: indexBasket });
    indexChain.draw(d);
  }

  function drawChain(d) {
    drawChainExpiries(d);
    if (ui.chainView === "prices") { drawGrowwChain(d); return; }
    if (window.deskBasket) window.deskBasket.hide("index");
    byId("chain").className = "num";
    byId("chain-wrap").classList.remove("bleed");
    byId("chain-expiries").parentElement.classList.remove("in-head");
    const narrow = byId("chain").parentElement.clientWidth < 620;
    const prices = ui.chainView === "prices";
    const cols = narrow ? (prices ? PRICE_COLS_NARROW : SENS_COLS_NARROW) : (prices ? PRICE_COLS : SENS_COLS);
    const mirrored = cols.slice().reverse();
    const table = byId("chain");
    table.replaceChildren();
    const head = table.createTHead();
    const r1 = head.insertRow();
    addTh(r1, "Upper (CE)", cols.length, "side");
    addTh(r1, "", 1);
    addTh(r1, "Lower (PE)", cols.length, "side");
    const r2 = head.insertRow();
    cols.forEach((c) => addTh(r2, c[1]));
    addTh(r2, "Strike", 0, "side");
    mirrored.forEach((c) => addTh(r2, c[1]));
    const body = table.createTBody();
    const f = d.chain_walls || d.features;
    const center = d.chain_central_strike !== undefined ? d.chain_central_strike : d.central_strike;
    for (const r of chainRows(d)) {
      const tr = body.insertRow();
      if (r.strike === center) tr.className = "center";
      cols.forEach((c) => {
        const cls = (r.strike === f.call_wall && c[0] === "oi" ? "hl" : "") + (c[0] === "ltp" && r.upper ? " chain-click" : "");
        const td = addTd(tr, cellText(r.upper, c), cls.trim(),
          c[0] === "ltp" && r.upper ? "Click to add CE to Order Basket" : (c[0] === "oi_change" && r.upper && r.upper.label ? r.upper.label : ""));
        if (c[0] === "ltp" && r.upper) {
          td.addEventListener("click", () => addSingleChainLegToBasket(d, r.strike, "U", r.upper));
        }
      });
      addTd(tr, num(r.strike), "strike-cell");
      mirrored.forEach((c) => {
        const cls = (r.strike === f.put_wall && c[0] === "oi" ? "hl" : "") + (c[0] === "ltp" && r.lower ? " chain-click" : "");
        const td = addTd(tr, cellText(r.lower, c), cls.trim(),
          c[0] === "ltp" && r.lower ? "Click to add PE to Order Basket" : (c[0] === "oi_change" && r.lower && r.lower.label ? r.lower.label : ""));
        if (c[0] === "ltp" && r.lower) {
          td.addEventListener("click", () => addSingleChainLegToBasket(d, r.strike, "L", r.lower));
        }
      });
    }
    byId("chain-note").textContent = GUEST ? "Bold OI marks the call wall (CE) and put wall (PE)." : narrow
      ? "Narrow screen: key columns only. Tap any LTP to add to Basket."
      : "Bold OI marks the call wall (CE) and put wall (PE). Click any LTP to add that contract to the Order Basket.";
  }

  // ------------------------------------------------------------------ Strategies

  const SIDES = { inverse: "SELL", direct: "BUY" };
  const KINDS = { U: "CE", L: "PE" };
  const RULE_TEXT = {
    delta: "delta",
    distance_points: "points from futures",
    distance_pct: "fraction from futures",
    steps: "steps from central",
  };

  function findStrategy(d, key) { return d.strategies.find((s) => s.key === key); }
  function defaultTemplate(d, key) { return d.templates.find((t) => t.key === key); }

  function ensureEdit(d, key) {
    if (!ui.edits[key]) ui.edits[key] = { template: structuredClone(defaultTemplate(d, key)), units: 1 };
    return ui.edits[key];
  }

  function defaultCustom(d) {
    const c = d.central_strike;
    const side = ui.family === "buying" ? "direct" : "inverse";
    return {
      legs: [
        { kind: "U", side, strike: c, units: 1, entry: "" },
        { kind: "L", side, strike: c, units: 1, entry: "" },
      ],
      exit: { sl_multiple: 0.5, target_fraction: 0.5, time_exit_minutes: 30 },
    };
  }

  function stat(label, value, full) {
    const item = div("stat" + (full ? " full" : ""));
    item.append(div("label", label), div("value", value));
    return item;
  }

  const OUTLOOK_ORDER = ["neutral", "bullish", "bearish", "volatile"];
  const OUTLOOK_TITLES = { neutral: "Range-bound", bullish: "Bullish", bearish: "Bearish",
    volatile: "Big move either way", custom: "Your own" };
  const CUSTOM_ABOUT = "Your own legs: any strikes, sides and units, priced from the chain.";

  // A strategy's own payoff at expiry as a small picture: green where it ends in profit, red where in loss, the
  // zero line and today's spot. Colours come from the theme (style.css), so light and dark each get their own.
  function payoffIconSvg(icon, key) {
    const W = 100, H = 40, pad = 3;
    if (!icon || !icon.pnl || icon.pnl.length < 2) {
      return `<svg class="payoff-icon" viewBox="0 0 ${W} ${H}" aria-hidden="true">` +
        `<line class="pi-axis" x1="0" x2="${W}" y1="${H / 2}" y2="${H / 2}"/>` +
        `<path class="pi-plus" d="M${W / 2 - 7} ${H / 2}h14M${W / 2} ${H / 2 - 7}v14"/></svg>`;
    }
    const xs = icon.prices, ys = icon.pnl.map((v) => (isNum(v) ? v : 0));
    const lo = Math.min(0, ...ys), hi = Math.max(0, ...ys), span = hi - lo || 1;
    const x = (i) => (i / (ys.length - 1)) * W;
    const y = (v) => pad + (1 - (v - lo) / span) * (H - 2 * pad);
    const y0 = y(0).toFixed(2);
    const pts = ys.map((v, i) => `${x(i).toFixed(2)},${y(v).toFixed(2)}`).join(" ");
    const area = `0,${y0} ${pts} ${W},${y0}`;
    const sx = isNum(icon.spot) ? ((icon.spot - xs[0]) / (xs[xs.length - 1] - xs[0])) * W : null;
    const id = "pi-" + String(key).replace(/[^a-z0-9_-]/gi, "");
    return `<svg class="payoff-icon" viewBox="0 0 ${W} ${H}" preserveAspectRatio="none" aria-hidden="true">` +
      `<defs><clipPath id="${id}-up"><rect x="0" y="0" width="${W}" height="${y0}"/></clipPath>` +
      `<clipPath id="${id}-dn"><rect x="0" y="${y0}" width="${W}" height="${(H - y(0)).toFixed(2)}"/></clipPath></defs>` +
      `<polygon class="pi-gain" points="${area}" clip-path="url(#${id}-up)"/>` +
      `<polygon class="pi-loss" points="${area}" clip-path="url(#${id}-dn)"/>` +
      `<line class="pi-axis" x1="0" x2="${W}" y1="${y0}" y2="${y0}"/>` +
      (sx !== null && sx > 0 && sx < W ? `<line class="pi-spot" x1="${sx.toFixed(2)}" x2="${sx.toFixed(2)}" y1="0" y2="${H}"/>` : "") +
      `<polyline class="pi-line" points="${pts}"/></svg>`;
  }

  function tileMeta(s) {
    if (s.error) return s.key === CUSTOM ? "Add legs to see it" : "Not available on this chain";
    const prem = s.net_premium;
    const money = isNum(prem) ? (prem >= 0 ? `<span class="credit">Credit ₹${num(prem)}</span>`
      : `<span class="debit">Debit ₹${num(-prem)}</span>`) : "";
    // the strategy's own flag: a finite worst case can still be huge (Nifty cannot go below zero)
    const capped = typeof s.defined_risk === "boolean" ? s.defined_risk : isNum(s.max_loss);
    const risk = capped ? "risk capped" : "open risk";
    return money + (money ? " · " : "") + risk;
  }

  // The tiles are built once per set of strategies and then only refreshed in place: a live refresh every few
  // seconds does not rebuild them, so the page and the sideways rows on the phone keep their scroll.
  function drawStrategyTabs(d) {
    const box = byId("strategy-tabs");
    document.querySelectorAll("[data-family]").forEach((b) => b.setAttribute("aria-selected", String(b.dataset.family === ui.family)));
    const list = d.strategies.filter((s) => s.key !== CUSTOM && s.family === ui.family);
    const custom = Object.assign({}, findStrategy(d, CUSTOM) || { key: CUSTOM, error: "no legs" },
      { title: "Custom strategy", about: CUSTOM_ABOUT });
    const groups = OUTLOOK_ORDER.map((o) => [o, list.filter((s) => (s.outlook || "neutral") === o)]).filter(([, g]) => g.length);
    groups.push(["custom", [custom]]);
    const shape = groups.map(([o, g]) => o + ":" + g.map((s) => s.key).join(",")).join("|");
    if (box.dataset.shape !== shape) {
      box.dataset.shape = shape;
      const frag = document.createDocumentFragment();
      for (const [o, g] of groups) {
        const sec = div("strat-group");
        const grid = div("strat-grid");
        grid.setAttribute("role", "listbox");
        grid.setAttribute("aria-label", OUTLOOK_TITLES[o]);
        for (const s of g) {
          const t = document.createElement("button");
          t.type = "button";
          t.className = "strat-tile";
          t.dataset.key = s.key;
          t.setAttribute("role", "option");
          t.innerHTML = '<span class="pi-box"></span><span class="strat-name"></span><span class="strat-meta"></span>';
          t.addEventListener("click", () => selectStrategy(s.key));
          grid.append(t);
        }
        sec.append(div("strat-group-title", o === "custom" ? OUTLOOK_TITLES[o] : OUTLOOK_TITLES[o] + " · " + g.length), grid);
        frag.append(sec);
      }
      box.replaceChildren(frag);
    }
    let chosen = null;
    for (const [, g] of groups) {
      for (const s of g) {
        const t = box.querySelector(`[data-key="${s.key}"]`);
        if (!t) continue;
        const on = s.key === ui.strategy;
        if (on) chosen = s;
        t.setAttribute("aria-selected", String(on));
        t.classList.toggle("edited", !!s.edited && s.key !== CUSTOM);
        t.classList.toggle("unavailable", !!s.error && s.key !== CUSTOM);
        t.title = s.about || "";
        t.querySelector(".strat-name").textContent = s.title;
        t.querySelector(".strat-meta").innerHTML = tileMeta(s);
        const svg = payoffIconSvg(s.error ? null : s.icon, s.key);
        const holder = t.querySelector(".pi-box");
        if (holder.dataset.svg !== svg) { holder.dataset.svg = svg; holder.innerHTML = svg; }
      }
    }
    const about = byId("strategy-about");
    about.innerHTML = "";
    if (chosen && chosen.about) {
      const b = document.createElement("b");
      b.textContent = chosen.title;
      about.append(b, " · " + chosen.about);
    }
  }

  function selectStrategy(key) {
    ui.strategy = key;
    if (key === CUSTOM && !ui.custom && ui.data) {
      ui.custom = defaultCustom(ui.data);
      drawStrategy(ui.data);
      refresh("none");
      return;
    }
    drawStrategy(ui.data);
    drawPicks(ui.data);
    drawSuggest(ui.data);
    drawSimulator(ui.data);
    schedule("none");
  }

  function ruleField(spec, i, strikeStep) {
    const mode = spec.rule.mode;
    let what = RULE_TEXT[mode];
    if (mode === "steps_from") what = `steps from #${spec.rule.base + 1}`;
    if (mode === "chain_level") what = `steps from ${spec.rule.level.replace("_", " ")}`;
    const f = { name: `rule${i}`, label: `#${i + 1} ${KINDS[spec.kind]} ${spec.side} · ${what}` };
    if (mode === "delta") Object.assign(f, { step: 0.01, min: -1, max: 1 });
    else if (mode === "distance_points") Object.assign(f, { step: strikeStep || 1, min: 0, max: 1e6 });
    else if (mode === "distance_pct") Object.assign(f, { step: 0.005, min: 0, max: 0.5 });
    else Object.assign(f, { step: 1, min: -60, max: 60, int: true });
    return f;
  }

  function drawStrategyInputs(d) {
    const box = byId("strategy-inputs");
    box.replaceChildren();
    const fields = div("fields");
    box.append(div("group-title", "Strategy inputs"), fields);
    numberField(fields, AFTER_FIELD, ui.afterDays, (v) => { ui.afterDays = v; schedule("none"); });
    if (ui.family === "buying") {
      numberField(fields, EDGE_FIELD, ui.edgeWindow, (v) => { ui.edgeWindow = v; schedule("none"); });
    }
    if (ui.strategy === CUSTOM) {
      if (!ui.custom) return;
      const rel = ui.custom.exit;
      EXIT_FIELDS.forEach((f) => numberField(fields, f, rel[f.name], (v) => { rel[f.name] = v; schedule("none"); }));
      return;
    }
    const key = ui.strategy;
    const current = ui.edits[key] || { template: defaultTemplate(d, key), units: 1 };
    numberField(fields, UNITS_FIELD, current.units, (v) => { ensureEdit(d, key).units = v; schedule("none"); });
    EXIT_FIELDS.forEach((f) => numberField(fields, f, current.template.exit[f.name], (v) => {
      ensureEdit(d, key).template.exit[f.name] = v;
      schedule("none");
    }));
    current.template.specs.forEach((spec, i) => {
      if (spec.rule.mode === "central") {
        const fixed = div("inp fixed");
        fixed.append(div("", `#${i + 1} ${KINDS[spec.kind]} ${spec.side}`), div("fixed-value", "central strike"));
        fields.append(fixed);
        return;
      }
      numberField(fields, ruleField(spec, i, d.strike_step), spec.rule.value, (v) => {
        ensureEdit(d, key).template.specs[i].rule.value = v;
        schedule("none");
      });
    });
    box.append(button("Reset this strategy", () => {
      delete ui.edits[key];
      ui.inputsFor = null;
      refresh("none");
    }, "quiet small-btn"));
  }

  function drawCustomEditor(d) {
    const box = byId("custom-editor");
    box.replaceChildren();
    const head = div("crow chead");
    ["Kind", "Side", "Strike", "Units", "Entry", ""].forEach((t) => head.append(div("", t)));
    box.append(head);
    ui.custom.legs.forEach((c, i) => {
      const row = div("crow");
      const n = i + 1;
      const kindBtn = button(KINDS[c.kind], () => {
        c.kind = c.kind === "U" ? "L" : "U";
        kindBtn.textContent = KINDS[c.kind];
        schedule("none");
      }, "toggle", `Leg ${n} kind`);
      const sideBtn = button(SIDES[c.side], () => {
        if (ui.family === "buying") return;
        c.side = c.side === "inverse" ? "direct" : "inverse";
        sideBtn.textContent = SIDES[c.side];
        schedule("none");
      }, "toggle", `Leg ${n} side`);
      if (ui.family === "buying") sideBtn.disabled = true;
      const strikeIn = numberInput({ step: d.strike_step, min: 0.000001, max: 1e9, aria: `Leg ${n} strike` }, c.strike,
        (v) => { c.strike = v; schedule("none"); });
      const unitsIn = numberInput({ step: 1, min: 1, max: 1000, int: true, aria: `Leg ${n} units` }, c.units,
        (v) => { c.units = v; schedule("none"); });
      const entryIn = numberInput({ step: 0.05, min: 0, max: 1e9, allowEmpty: true, placeholder: "market mid", aria: `Leg ${n} entry` },
        c.entry === "" ? null : c.entry, (v) => { c.entry = v; schedule("none"); });
      entryIn.classList.add("entry-in");
      const remove = button("✕", () => {
        ui.custom.legs.splice(i, 1);
        drawCustomEditor(d);
        schedule("none");
      }, "quiet", `Remove leg ${n}`);
      row.append(kindBtn, sideBtn, strikeIn, unitsIn, entryIn, remove);
      box.append(row);
    });
    const actions = div("cactions");
    const add = button("+ Add leg", () => {
      const side = ui.family === "buying" ? "direct" : "inverse";
      ui.custom.legs.push({ kind: "U", side, strike: ui.data.central_strike, units: 1, entry: "" });
      drawCustomEditor(ui.data);
      schedule("none");
    });
    add.disabled = ui.custom.legs.length >= 12;
    actions.append(add, div("note", "Entry left blank takes the market mid at that strike. Strikes off the chain use the IV smile."));
    box.append(actions);
  }

  function updateCustomPlaceholders(d) {
    const s = findStrategy(d, CUSTOM);
    if (!s || s.error) return;
    document.querySelectorAll("#custom-editor .entry-in").forEach((input, i) => {
      if (s.legs[i]) input.placeholder = `mid ${num(s.legs[i].entry, 2)}`;
    });
  }

  function simpleTable(table, headers, rows) {
    table.replaceChildren();
    const hr = table.createTHead().insertRow();
    headers.forEach((hd) => addTh(hr, hd[0], 0, hd[1] || ""));
    const body = table.createTBody();
    for (const r of rows) {
      const tr = body.insertRow();
      r.forEach((v, i) => addTd(tr, v, headers[i][1] || ""));
    }
  }

  function drawStrategy(d) {
    drawStrategyTabs(d);
    byId("add-to-basket").textContent = `Add to basket for ${expiryLabel(pickedExpiry(d))}`;
    const isCustom = ui.strategy === CUSTOM;
    const editor = byId("custom-editor");
    editor.hidden = !isCustom;
    if (ui.inputsFor !== ui.strategy) {
      if (isCustom && ui.custom) drawCustomEditor(d);
      drawStrategyInputs(d);
      ui.inputsFor = ui.strategy;
    }
    if (isCustom) updateCustomPlaceholders(d);

    const stats = byId("strategy-stats");
    const ready = onPickedExpiry(d);
    const s = ready ? findStrategy(d, ui.strategy) : null;
    if (!s || s.error) {
      byId("add-to-basket").disabled = true;
      stats.replaceChildren(stat(s ? "Could not place this strategy" : ready ? "Building…" : "Waiting for prices", s ? s.error : ready ? "" : waitingFor(d), true));
      if (s) stats.firstChild.classList.add("error");
      byId("payoff-chart").replaceChildren();
      byId("legs").replaceChildren();
      byId("payoff-table").replaceChildren();
      return;
    }
    const sens = s.net_greeks;
    const buying = s.side === "buying";
    const sideStats = buying
      ? [
        stat("Premium paid", num(s.cost_estimate.premium_paid)),
        stat("Cost estimate", `${num(s.cost_estimate.total)} (costs ${num(s.cost_estimate.round_trip_costs)})`),
        stat("Max loss incl. costs", money(s.max_loss_with_costs)),
        stat("Margin", s.margin.total > 0 ? num(s.margin.total) : "none needed"),
      ]
      : [
        stat("Margin estimate (NSE/Groww)", num(isNum(s.margin.broker_total) ? s.margin.broker_total : s.margin.total)),
        stat("Scan / ELM / Hedge", `${num(s.margin.scan_loss)} / ${num(s.margin.gross_exposure || 0)} / ${num(s.margin.buy_premium || 0)}`),
      ];
    stats.replaceChildren(
      stat(buying ? "Net premium (paid)" : "Net premium", money(s.net_premium)),
      stat("Side · risk", `${buying ? "Buying" : "Selling"} · ${s.defined_risk ? "defined" : "open"}`),
      stat("Max profit", money(s.max_profit)),
      stat("Max loss", money(s.max_loss)),
      stat("Breakevens", s.breakevens.map((b) => num(b, 1)).join(" · ") || "none", true),
      ...sideStats,
      stat("SL at P and L", num(s.exit.sl_gd)),
      stat("Target at P and L", num(s.exit.target_gd)),
      stat("Time exit", clock(s.exit.time_exit)),
      stat("P and L now", num(s.gd_now)),
      stat("Net delta", num(sens.delta, 2)),
      stat("Net gamma", num(sens.gamma, 4)),
      stat("Theta / day", num(sens.theta)),
      stat("Vega / pt", num(sens.vega)),
    );
    renderLegsTable(byId("legs"), s, d);
    simpleTable(byId("payoff-table"),
      [["Move"], ["Spot"], ["At expiry"], ["Today"], [`After ${num(s.curve.after_days, 0)} d`]],
      s.table.map((r) => [signed(r.move_pct) + "%", num(r.price), num(r.at_expiry), num(r.today), num(r.after)]));
    byId("add-to-basket").disabled = !s.legs || !s.legs.length;
    drawPayoff(s, d);
  }

  function renderLegsTable(table, s, d) {
    table.replaceChildren();
    const hr = table.createTHead().insertRow();
    [["Action", "text"], ["Contract", "text"], ["Lots (Qty)"], ["Entry"], ["IV %"], ["", "text"]].forEach((h) => addTh(hr, h[0], 0, h[1] || ""));
    const body = table.createTBody();
    const mult = (d && d.settings && d.settings.unit_multiple) || 75;
    for (const c of s.legs) {
      const tr = body.insertRow();
      const isBuy = c.side === "direct";
      addTd(tr, isBuy ? "BUY" : "SELL", isBuy ? "text act-buy" : "text act-sell");
      const contract = `${expiryLabel(c.expiry)} · ${num(c.strike)} ${KINDS[c.kind] || c.kind}`;
      addTd(tr, contract, "text");
      addTd(tr, `${c.units} (${c.units * mult})`);
      addTd(tr, num(c.entry, 2));
      addTd(tr, ivPct(c.entry_iv));
      const cell = tr.insertCell();
      cell.append(button("+ Basket", () => addStrategyLegs([c], s.title), "quiet row-btn", `Add ${contract} to basket`));
    }
  }

  function drawPayoff(s, d) {
    legend(byId("payoff-legend"), [
      { label: "At expiry", series: 1, mark: "line" },
      { label: "Today", series: 2, mark: "line" },
      { label: `After ${num(s.curve.after_days, 0)} day${s.curve.after_days === 1 ? "" : "s"}`, series: 3, mark: "line" },
    ]);
    const box = byId("payoff-chart");
    const xs = s.curve.prices;
    const hs = s.curve.at_expiry;
    const ts = s.curve.today;
    const as = s.curve.after || [];
    const narrow = box.clientWidth < 520;
    const { svg, w, h } = newChart(box, `${s.title}: P and L across spot prices, at expiry and today`, 0.5, narrow ? 220 : 240, 360);
    const pad = { l: narrow ? 46 : 56, r: 10, t: 18, b: 30 };
    const vals = hs.concat(ts, as).filter(isNum);
    let lo = Math.min(0, ...vals);
    let hi = Math.max(0, ...vals);
    const sl = s.exit.sl_gd;
    const target = s.exit.target_gd;
    if (isNum(sl)) lo = Math.min(lo, sl);
    if (isNum(target)) hi = Math.max(hi, target);
    const span = hi - lo || 1;
    lo -= span * 0.08;
    hi += span * 0.1;
    const x = linear(xs[0], xs[xs.length - 1], pad.l, w - pad.r);
    const y = linear(lo, hi, h - pad.b, pad.t);

    const yt = niceTicks(lo, hi, 5);
    const fmt = axisFormat(yt);
    for (const t of yt) {
      svgEl("line", { x1: pad.l, x2: w - pad.r, y1: y(t), y2: y(t), class: t === 0 ? "axis-line" : "grid-line" }, svg);
      svgText(svg, pad.l - 6, y(t) + 4, fmt(t), { "text-anchor": "end" });
    }
    if (!yt.includes(0)) svgEl("line", { x1: pad.l, x2: w - pad.r, y1: y(0), y2: y(0), class: "axis-line" }, svg);
    for (const t of niceTicks(xs[0], xs[xs.length - 1], Math.max(2, Math.floor((w - pad.l - pad.r) / 90)))) {
      svgText(svg, x(t), h - pad.b + 16, num(t), { "text-anchor": "middle" });
    }

    if (isNum(sl)) {
      svgEl("line", { x1: pad.l, x2: w - pad.r, y1: y(sl), y2: y(sl), class: "threshold sl" }, svg);
      svgText(svg, w - pad.r, y(sl) + 14, `SL ${num(sl)}`, { "text-anchor": "end", class: "label-strong" });
    }
    if (isNum(target)) {
      svgEl("line", { x1: pad.l, x2: w - pad.r, y1: y(target), y2: y(target), class: "threshold target" }, svg);
      svgText(svg, w - pad.r, y(target) - 6, `Target ${num(target)}`, { "text-anchor": "end", class: "label-strong" });
    }
    const ax = x(d.spot);
    svgEl("line", { x1: ax, x2: ax, y1: pad.t - 6, y2: h - pad.b, class: "marker-line" }, svg);
    svgText(svg, ax + 4, pad.t - 6, "Spot", { "text-anchor": "start", class: "label-strong" });

    if (as.length) svgEl("path", { d: linePath(xs, as, x, y), class: "line l3" }, svg);
    svgEl("path", { d: linePath(xs, ts, x, y), class: "line l2" }, svg);
    svgEl("path", { d: linePath(xs, hs, x, y), class: "line l1" }, svg);

    // Breakeven labels go above the zero line, on the side where the curve stays clear.
    for (const b of s.breakevens) {
      if (b < xs[0] || b > xs[xs.length - 1]) continue;
      svgEl("circle", { cx: x(b), cy: y(0), r: 4, class: "dot s1" }, svg);
      const i = Math.max(1, xs.findIndex((v) => v >= b));
      const rising = hs[i] - hs[i - 1] > 0;
      svgText(svg, x(b) + (rising ? -8 : 8), y(0) - 8, num(b),
        { "text-anchor": rising ? "end" : "start", class: "label-strong" });
    }

    const cross = svgEl("line", { x1: 0, x2: 0, y1: pad.t, y2: h - pad.b, class: "crosshair", visibility: "hidden" }, svg);
    const dotH = svgEl("circle", { r: 4, class: "dot s1", visibility: "hidden" }, svg);
    const dotT = svgEl("circle", { r: 4, class: "dot s2", visibility: "hidden" }, svg);
    const overlay = svgEl("rect", { x: pad.l, y: pad.t, width: w - pad.l - pad.r, height: h - pad.t - pad.b, class: "overlay" }, svg);
    const mid = Math.floor(xs.length / 2);
    bindHover(overlay, (evt) => {
      let i = mid;
      if (evt) {
        const value = x.invert(svgPointX(svg, w, evt));
        i = Math.max(0, Math.min(xs.length - 1, Math.round((value - xs[0]) / (xs[1] - xs[0]))));
      }
      for (const [item, attrs] of [[cross, { x1: x(xs[i]), x2: x(xs[i]) }], [dotH, { cx: x(xs[i]), cy: y(hs[i]) }], [dotT, { cx: x(xs[i]), cy: y(ts[i]) }]]) {
        for (const k of Object.keys(attrs)) item.setAttribute(k, attrs[k]);
        item.setAttribute("visibility", "visible");
      }
      return {
        head: `Spot ${num(xs[i])} (${signed((xs[i] / d.spot - 1) * 100, 1)}%)`,
        rows: [
          { value: num(hs[i]), label: "At expiry", series: 1 },
          { value: num(ts[i]), label: "Today", series: 2 },
          { value: num(as[i]), label: `After ${num(s.curve.after_days, 0)} d`, series: 3 },
        ],
      };
    }, () => [cross, dotH, dotT].forEach((item) => item.setAttribute("visibility", "hidden")));
  }

  // ------------------------------------------------------------------ paper simulator

  const REASON_TEXT = {
    sl: "SL", premium_sl: "premium SL", trail_sl: "trailed SL", underlying_sl: "underlying SL",
    target: "target", safe_exit: "Safe Exit", time: "time exit", expiry: "expiry", manual: "by hand",
    time_stop: "time stop", decay_budget: "theta budget", expiry_close: "expiry close",
    final_day: "final day", intraday_close: "end of session", event: "event", gap_plan: "gap plan",
    market_reset: "market reset", overnight: "overnight plan", overnight_book: "overnight booking", news: "news alert",
    exit_time: "exit time on expiry day", near_expiry: "near expiry",
    sl_to_cost_after_decay: "SL to cost after decay", profit_lock: "profit lock", vix_rise: "VIX rise",
    vix_spike: "VIX spike", wall_break: "chain wall broke", end_of_history: "end of history",
    daily_loss_limit: "daily loss limit", kill_switch: "kill switch",
  };

  function riskTile(label, value, sub) {
    const t = tile(label, value, sub);
    return t;
  }

  function drawSimulator(d) {
    const sim = d.simulator;
    const card = byId("sim-card");
    const controls = byId("sim-controls");
    if (!sim || !sim.available) {
      byId("sim-mode").textContent = "";
      controls.hidden = true;
      byId("rm-controls").hidden = true;
      byId("sim-message").textContent = "The paper simulator works on the practice market. Switch to Practice market to place trades.";
      byId("sim-positions").replaceChildren();
      byId("sim-risk").replaceChildren();
      byId("sim-journal").replaceChildren();
      byId("gen-box").hidden = true;
      return;
    }
    controls.hidden = false;
    byId("rm-controls").hidden = false;
    card.hidden = false;
    byId("sim-mode").textContent = `Mode: ${sim.mode === "manual" ? "manual price entry" : "live feed"} · positions are marked at every step`;
    const rm = sim.exit_manager;
    ui.exitManager = rm ? { on: true, wall_break: rm.wall_break, event_action: rm.event_action }
      : Object.assign({}, ui.exitManager, { on: false });
    byId("rm-on").checked = !!rm;
    syncExitManagerButtons();
    byId("rm-note").textContent = rm
      ? `On for every trade: SL ×${rm.tighten_keep} within ${rm.tighten_days} day of expiry, exit ${rm.exit_before_close_minutes} min before the close on expiry day, profit lock at ${num(rm.lock_at * 100)}% of the maximum profit. SL only tightens; each change is in the journal.`
      : "Off: fixed SL and target (plus Safe Exit for selling, step 20 rules for buying).";
    const selected = findStrategy(d, ui.strategy);
    const placeBtn = byId("sim-place");
    placeBtn.textContent = selected ? `Place ${selected.title}` : "Place selected strategy";
    placeBtn.disabled = !selected || !!selected.error;
    document.querySelectorAll("[data-holding]").forEach((b) => {
      b.setAttribute("aria-selected", String(b.dataset.holding === ui.holding));
      b.disabled = !selected || selected.side !== "buying";
    });
    byId("sim-message").textContent = sim.message || (sim.positions.length ? "" : "No paper trades yet. Pick a strategy above and place it; step the market to see it tracked and exited.");

    const rows = sim.positions.slice(0, 30);
    const table = byId("sim-positions");
    table.replaceChildren();
    if (rows.length) {
      const hr = table.createTHead().insertRow();
      [["Trade", "text"], ["Strategy", "text"], ["Side", "text"], ["Units"], ["P and L"], ["Premium left"], ["SL"], ["Target"],
        ["To SL"], ["Held"], ["Status", "text"], [""]].forEach((h) => addTh(hr, h[0], 0, h[1] || ""));
      const body = table.createTBody();
      for (const p of rows) {
        const m = p.mark || {};
        const gd = p.status === "open" ? m.gd : p.final_gd;
        const tr = body.insertRow();
        addTd(tr, p.trade_id, "text");
        addTd(tr, p.strategy, "text");
        addTd(tr, p.family === "buying" ? `Buying · ${p.holding}` : "Selling", "text");
        addTd(tr, p.units_open.join("/"));
        addTd(tr, num(gd), isNum(gd) ? (gd >= 0 ? "gd-pos" : "gd-neg") : "");
        addTd(tr, p.family === "buying" && isNum(m.premium_left_pct) ? `${num(m.premium_left_pct, 0)}%` : "–");
        addTd(tr, num(p.sl_gd));
        addTd(tr, num(p.target_gd));
        addTd(tr, p.status === "open" ? num(m.distance_to_sl) : "–");
        addTd(tr, !isNum(m.days_held) ? "–" : m.days_held < 1 ? `${num(m.days_held * 1440)} min` : `${num(m.days_held, 1)} d`);
        addTd(tr, p.status === "open" ? "open" : `${REASON_TEXT[p.exit_reason] || p.exit_reason}`,
          p.status === "open" ? "text status-open" : "text");
        const cell = tr.insertCell();
        if (p.status === "open") {
          cell.append(button("Exit", () => simAct({ action: "exit", trade_id: p.trade_id }), "quiet row-btn", `Exit ${p.trade_id}`));
        }
      }
    }

    drawOvernight(sim);
    drawGenerator(d);

    const risk = sim.risk;
    const tiles = byId("sim-risk");
    tiles.replaceChildren();
    if (risk) {
      const lim = risk.limits;
      const met = risk.metrics || {};
      tiles.append(
        riskTile("Buying P and L today", num(risk.realized_day), `daily loss limit ${num(lim.daily_loss_limit)}`),
        riskTile("This week", num(risk.realized_week), `weekly limit ${num(lim.weekly_loss_limit)}`),
        riskTile("Premium paid today", num(risk.premium_day), `max ${num(lim.max_premium_per_day)} · week ${num(risk.premium_week)}`),
        riskTile("Open carry trades", `${risk.open_carry_trades}/${lim.max_open_carry_trades}`, `open risk ${num(risk.open_risk)}`),
        riskTile("Losing streak", String(risk.losing_streak), risk.size_factor < 1 ? `size cut to ${num(risk.size_factor * 100)}%` : "full size"),
        riskTile("Cool-off", isNum(risk.cooloff_minutes_left) && risk.cooloff_minutes_left > 0 ? `${num(risk.cooloff_minutes_left)} min` : "none", "after an SL hit"),
        riskTile("Expectancy / trade", num(met.expectancy), `${met.trades || 0} trades · win rate ${isNum(met.win_rate) ? num(met.win_rate * 100) + "%" : "–"}`),
        riskTile("Theta paid", num(met.decay_paid), `longest losing streak ${met.longest_losing_streak || 0}`),
      );
    }

    const journal = byId("sim-journal");
    journal.replaceChildren();
    for (const a of sim.journal.slice(0, 40)) {
      const row = div("jrow");
      const detail = a.detail || {};
      const words = detail.reason ? REASON_TEXT[detail.reason] || detail.reason
        : detail.strategy || detail.milestone || detail.mode || (detail.reasons ? detail.reasons.join("; ") : "");
      const extra = isNum(detail.gd) ? ` · P and L ${num(detail.gd)}` : isNum(detail.new) ? ` · ${num(detail.old)} → ${num(detail.new)}` : "";
      row.append(div("", stamp(a.ts).slice(5)), div("", a.trade_id || "–"), div("", a.action), div("jdetail", words + extra));
      journal.append(row);
    }
    if (!sim.journal.length) journal.textContent = "Nothing logged yet.";
  }

  // ------------------------------------------------------------------ trade generator (step 16)

  const GEN_PAYOFF = {
    placed: "placed", skip: "skipped", no_trade: "no trade", proposed: "proposed", refused: "refused by limits",
    not_placed: "not placed", shutdown: "kill switch", resume: "resumed", daily_loss_limit: "daily loss limit",
    stage: "stage changed", limits: "limits changed",
  };

  function drawGenerator(d) {
    const box = byId("gen-box");
    const g = d.generator;
    box.hidden = !g;
    if (!g) return;
    const st = g.status;
    byId("gen-show").checked = !!ui.generator.show;
    document.querySelectorAll("[data-gen-stage]").forEach((b) => b.setAttribute("aria-selected", String(b.dataset.genStage === st.stage)));
    document.querySelectorAll("[data-gen-sizing]").forEach((b) => b.setAttribute("aria-selected", String(b.dataset.genSizing === st.sizing)));
    const maxOpen = byId("gen-max-open");
    const loss = byId("gen-loss");
    if (document.activeElement !== maxOpen) maxOpen.value = st.max_open;
    if (document.activeElement !== loss) loss.value = st.daily_loss_limit;
    byId("gen-place").hidden = st.stage !== "proposals";
    byId("gen-resume").hidden = !st.halted;
    byId("gen-shutdown").disabled = !!st.halted;
    const status = byId("gen-status");
    status.replaceChildren(
      chip("Stage", st.stage === "paper" ? `B · places at ${st.entry_times.join(", ")}` : "A · proposals only"),
      chip("Open trades", `${st.open_trades}/${st.max_open}`),
      chip("P and L today", `${num(st.day_gd)} / limit −${num(st.daily_loss_limit)}`),
    );
    if (st.halted) status.append(Object.assign(chip("Shutdown", st.halted), { className: "chip alert" }));
    else if (st.blocked) status.append(Object.assign(chip("No new trades", st.blocked), { className: "chip alert" }));

    const list = byId("gen-list");
    list.replaceChildren();
    const gen = g.generation;
    let note = "";
    if (gen && gen.error) {
      note = gen.error;
    } else if (gen) {
      note = gen.best ? `Proposal: ${gen.best.label}. ${gen.counts.passed} passed, ${gen.counts.rejected} rejected.`
        : `No trade: ${(gen.no_trade || []).join("; ")}`;
      for (const p of gen.proposals) {
        const row = div("pick-row");
        const name = div("pick-name", p.label);
        const meter = div("meter");
        const fill = document.createElement("span");
        fill.style.width = `${Math.max(0, Math.min(100, Math.round((p.score + 1) * 50)))}%`;
        meter.append(fill);
        meter.title = `score ${signed(p.score, 2)} · edge ${signed(p.edge, 2)} · picker fit ${num(p.fit, 2)}`;
        const n = p.numbers || {};
        const z = p.sizing || {};
        const why = div("pick-why", `EV ${num(n.expected_value)} · tail ${num(n.tail_loss)} · size ${z.method}: ${num(z.per_unit)} a unit of ${num(z.cap)}`);
        const act = st.stage === "proposals"
          ? button("Place", () => simAct({ action: "generator_place", key: p.key, style: p.style, holding: p.holding }), "quiet row-btn", `Place ${p.label}`)
          : div("pick-eval take", "✓ passes");
        row.append(name, meter, why, act);
        list.append(row);
      }
    } else {
      note = "Tick Show proposals to see the ranked candidates at this minute.";
    }
    const recent = (st.decisions || []).slice(0, 4).map((x) => `${stamp(x.ts).slice(5)} ${GEN_PAYOFF[x.payoff] || x.payoff}${x.trade_id ? " " + x.trade_id : ""}${x.reason ? " (" + x.reason + ")" : ""}`);
    byId("gen-note").textContent = note + (recent.length ? `  Latest: ${recent.join(" · ")}` : "");
  }

  function generatorChanged(change) {
    ui.generator = Object.assign({}, ui.generator, change);
    refresh("none");
  }
  byId("gen-show").addEventListener("change", () => generatorChanged({ show: byId("gen-show").checked }));
  document.querySelectorAll("[data-gen-sizing]").forEach((b) => b.addEventListener("click", () => generatorChanged({ sizing: b.dataset.genSizing })));
  document.querySelectorAll("[data-gen-stage]").forEach((b) => b.addEventListener("click", () => simAct({ action: "generator_stage", stage: b.dataset.genStage })));
  byId("gen-max-open").addEventListener("change", () => {
    const v = Number(byId("gen-max-open").value);
    if (Number.isInteger(v) && v >= 1 && v <= 20) generatorChanged({ max_open: v });
  });
  byId("gen-loss").addEventListener("change", () => {
    const v = Number(byId("gen-loss").value);
    if (v > 0) generatorChanged({ daily_loss_limit: v });
  });
  byId("gen-place").addEventListener("click", () => simAct({ action: "generator_place" }));
  byId("gen-shutdown").addEventListener("click", () => simAct({ action: "generator_shutdown" }));
  byId("gen-resume").addEventListener("click", () => simAct({ action: "generator_resume" }));

  const PLAN_TEXT = { hold: "hold", hedge: "hedge", exit: "exit", book_part: "book part" };

  function drawOvernight(sim) {
    const box = byId("overnight-box");
    const plans = (sim.overnight || []).filter((p) => p.action !== "none");
    box.hidden = !plans.length;
    if (!plans.length) return;
    byId("overnight-title").textContent = `Overnight plan (made at ${sim.overnight_decide_at} in replays; shown now for the open trades)`;
    const table = byId("overnight-table");
    table.replaceChildren();
    const hr = table.createTHead().insertRow();
    [["Trade", "text"], ["Side", "text"], ["Plan", "text"], ["Mean change"], ["Theta"], ["Tail loss"],
      ["Through SL"], ["Gap sd"], ["Why", "text"]].forEach((h) => addTh(hr, h[0], 0, h[1] || ""));
    const body = table.createTBody();
    for (const p of plans) {
      const n = p.numbers || {};
      const tr = body.insertRow();
      addTd(tr, p.trade_id, "text");
      addTd(tr, p.side, "text");
      addTd(tr, PLAN_TEXT[p.action] || p.action, "text plan-" + p.action);
      addTd(tr, num(n.ev));
      addTd(tr, num(n.decay_night));
      addTd(tr, num(n.tail));
      addTd(tr, isNum(n.through_sl) ? `${num(n.through_sl * 100)}%` : "–");
      addTd(tr, isNum(n.gap_sd_pct) ? `${num(n.gap_sd_pct, 2)}%` : "–");
      addTd(tr, p.reasons[p.reasons.length - 1], "text", p.reasons.join(" · "));
    }
    const first = plans[0].numbers || {};
    byId("overnight-note").textContent = `Gap sample: ${first.basis || "–"} (${first.gaps || 0} past nights), regime ${first.regime || "–"}, `
      + `${num(first.night_hours, 1)} h to the next open${first.event_next ? ", major event next session: " + first.event_next : ""}. `
      + "Sold trades: hold, hedge or exit. Bought trades: hold, book part or exit.";
  }

  byId("overnight-apply").addEventListener("click", () => simAct({ action: "apply_overnight" }));

  // ------------------------------------------------------------------ news and calendar

  function drawNews(d) {
    const card = byId("news-card");
    const n = d.news;
    card.hidden = !n;
    if (!n) return;
    const synthetic = d.mode === "synthetic";
    byId("news-input").hidden = !synthetic;
    const cal = n.calendar || {};
    const nm = cal.next_major;
    byId("news-calendar").replaceChildren(
      chip("Next major event", nm ? `${nm.title} (${nm.category}) in ${num(nm.hours, 1)} h` : "none on the calendar"),
      chip("Major today", cal.major_today ? "yes" : "no"),
      chip("Major next session", cal.major_next_session ? "yes" : "no"),
      chip("Holiday within 3 days", cal.holiday_within_3_days ? "yes" : "no"),
    );
    const pause = byId("news-pause");
    pause.hidden = !n.paused_until;
    if (n.paused_until) {
      const last = n.alerts && n.alerts[0];
      pause.textContent = `New trades paused until ${stamp(n.paused_until).slice(11)}` + (last ? ` after: ${last.headline}` : "");
    }
    const f = n.features || {};
    byId("news-window").textContent = `last ${f.window_hours || 6} h`;
    byId("news-features").replaceChildren(
      chip("Headlines", String(f.count || 0)),
      chip("Major", String(f.major_count || 0)),
      chip("Weighted sentiment", signed(f.sentiment, 2)),
    );
    const list = byId("news-list");
    list.replaceChildren();
    for (const it of n.items || []) {
      const row = div("news-row" + (it.major ? " major" : ""));
      const aff = div("aff " + (it.sentiment < -0.05 ? "neg" : it.sentiment > 0.05 ? "pos" : ""), signed(it.sentiment, 2));
      row.append(div("", stamp(it.ts).slice(11)), div("", `${it.topic} · ${it.importance}`), aff,
        div("head", (it.major ? "▲ " : "") + it.headline));
      list.append(row);
    }
    if (!(n.items || []).length) list.textContent = synthetic ? "No headlines yet. Add one above to see the alert rules act on the paper." : "No stored headlines for this day (use add-news or import-news).";
  }

  function addHeadline() {
    const box = byId("news-headline");
    const text = box.value.trim();
    if (!text || ui.mode !== "synthetic") return;
    box.value = "";
    refresh("none", { news: { headline: text, importance: ui.newsImportance } });
  }
  byId("news-add").addEventListener("click", addHeadline);
  byId("news-headline").addEventListener("keydown", (ev) => { if (ev.key === "Enter") addHeadline(); });
  document.querySelectorAll("[data-importance]").forEach((b) => b.addEventListener("click", () => {
    ui.newsImportance = b.dataset.importance;
    document.querySelectorAll("[data-importance]").forEach((x) => x.setAttribute("aria-selected", String(x === b)));
  }));

  function simAct(spec) {
    if (ui.mode !== "synthetic") return;
    refresh("none", { simulator: spec });
  }

  byId("sim-place").addEventListener("click", () => {
    const d = ui.data;
    if (!d) return;
    const s = findStrategy(d, ui.strategy);
    const units = ui.edits[ui.strategy] ? ui.edits[ui.strategy].units : 1;
    simAct({ action: "place", key: ui.strategy, units, holding: s && s.side === "buying" ? ui.holding : "intraday", expiry: pickedExpiry(d) });
  });
  byId("sim-exit-all").addEventListener("click", () => simAct({ action: "exit_all" }));
  function syncExitManagerButtons() {
    const rm = ui.exitManager;
    document.querySelectorAll("[data-rm-wall]").forEach((b) => {
      b.setAttribute("aria-selected", String(b.dataset.rmWall === rm.wall_break));
      b.disabled = !rm.on;
    });
    document.querySelectorAll("[data-rm-event]").forEach((b) => {
      b.setAttribute("aria-selected", String(b.dataset.rmEvent === rm.event_action));
      b.disabled = !rm.on;
    });
  }
  function exitManagerChanged(change) {
    ui.exitManager = Object.assign({}, ui.exitManager, { on: byId("rm-on").checked }, change || {});
    syncExitManagerButtons();
    refresh("none", { exit_manager: ui.exitManager });  // the paper keeps it; sent only on change
  }
  byId("rm-on").addEventListener("change", () => exitManagerChanged());
  document.querySelectorAll("[data-rm-wall]").forEach((b) => b.addEventListener("click", () => exitManagerChanged({ wall_break: b.dataset.rmWall })));
  document.querySelectorAll("[data-rm-event]").forEach((b) => b.addEventListener("click", () => exitManagerChanged({ event_action: b.dataset.rmEvent })));
  document.querySelectorAll("[data-holding]").forEach((b) => b.addEventListener("click", () => {
    const before = carrySessions();
    ui.holding = b.dataset.holding;
    if (ui.data) drawSimulator(ui.data);
    if (before !== carrySessions() || ui.data) schedule("none");  // carry sessions and the verdict depend on it
  }));
  document.querySelectorAll("[data-family]").forEach((b) => b.addEventListener("click", () => {
    ui.family = b.dataset.family;
    if (!ui.data) return;
    if (ui.family === "buying" && ui.custom && Array.isArray(ui.custom.legs)) {
      ui.custom.legs.forEach((l) => { l.side = "direct"; });
    }
    const first = ui.data.strategies.find((s) => s.family === ui.family && s.key !== CUSTOM);
    if (ui.strategy !== CUSTOM && first) ui.strategy = first.key;
    ui.inputsFor = null;
    drawStrategy(ui.data);
    drawPicks(ui.data);
    drawEdge(ui.data);
    drawCarry(ui.data);
    drawSimulator(ui.data);
    schedule("none");
  }));

  // ------------------------------------------------------------------ render

  function headerStamp(d) {
    if (d.mode === "stored") {
      const flags = d.flags && d.flags.length ? ` · flags: ${d.flags.join(", ")}` : "";
      return `History · ${stamp(d.ts)} · snapshot #${d.capture_id} (${d.capture_kind})${flags}`;
    }
    if (d.mode === "live") {
      const label = d.broker && d.broker.status ? d.broker.status.label : "Live broker";
      return `Live market · ${stamp(d.ts)} · ${label}`;
    }
    return `Practice market · ${stamp(d.ts)} · seed ${d.seed}`;
  }

  function renderCharts() {
    if (ui.mode === "simlab") {
      if (bookNow()) drawSimlabChart(bookNow());
      return;
    }
    const d = ui.data;
    if (!d) return;
    drawOI(d);
    drawCurve(d);
    drawChain(d);
    const s = findStrategy(d, ui.strategy);
    if (s && !s.error) drawPayoff(s, d);
  }

  // ------------------------------------------------------------------ keep your place on redraw
  // Redrawing a part of the page above you changes its height. Chrome makes up for that itself,
  // iPhone Safari does not, so the page seemed to jump after every change. Before a redraw we note
  // where the field you are typing in (or the first marked block on screen) sits, and afterwards
  // scroll by however far it moved. The browser's own correction is switched off in style.css,
  // so the two never add up.
  let placeDepth = 0;
  const PLACE_SKIP = ".top, .side-nav, .bottom-nav, .nav-scrim, .modal-backdrop, #status";

  function placeAnchors() {
    const out = [];
    const a = document.activeElement;
    if (a && a !== document.body && a.matches("input, select, textarea, button")) {
      const r = a.getBoundingClientRect();
      if (r.height && r.bottom > 0 && r.top < window.innerHeight) out.push([a, a.id, r.top]);
    }
    const marked = [], spanning = [];
    for (const el of document.querySelectorAll("[id]")) {
      if (el.closest(PLACE_SKIP)) continue;   // the header and menus stay put on screen: no use as a marker
      const r = el.getBoundingClientRect();
      if (!r.height) continue;
      if (r.top >= 0 && r.top < window.innerHeight) marked.push([el, el.id, r.top]);
      else if (r.top < 0 && r.bottom > 0) spanning.push([el, el.id, r.top]);
    }
    marked.sort((x, y) => x[2] - y[2]);
    // No marked top on screen (one tall card fills it): fall back to the blocks that run across the top of the
    // screen, the innermost first.
    spanning.sort((x, y) => y[2] - x[2]);
    return out.concat(marked.slice(0, 12), spanning.slice(0, 6));
  }

  function keepPlace(fn) {
    return function (...args) {
      if (placeDepth > 0 || window.scrollY <= 0) return fn.apply(this, args);
      placeDepth += 1;
      const anchors = placeAnchors();
      try {
        return fn.apply(this, args);
      } finally {
        placeDepth -= 1;
        for (const [el, id, top] of anchors) {
          // a block the redraw built anew (a position card) is found again by its id
          const now = el.isConnected ? el : id ? document.getElementById(id) : null;
          if (!now) continue;
          const r = now.getBoundingClientRect();
          if (!r.height) continue;
          const moved = r.top - top;
          if (Math.abs(moved) >= 1) window.scrollBy(0, moved);
          break;
        }
      }
    };
  }
  window.deskKeepPlace = keepPlace;   // shell.js and footprint.js redraw parts of the page too

  const SHORT_MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
  function expiryLabel(iso) {
    const [y, m, day] = String(iso).split("-").map(Number);
    const now = new Date();
    return `${day} ${SHORT_MONTHS[m - 1]}` + (y !== now.getFullYear() ? ` ${String(y).slice(2)}` : "");
  }

  function drawChainExpiries(d) {
    const list = d.chain_expiries || d.expiries || [];
    const current = d.chain_expiry || d.expiry;
    const box = byId("chain-expiries");
    tabRow(box, "exp", list.map((e) => [e, escapeHtml(expiryLabel(e))]), current);
    box.parentElement.hidden = list.length < 2;
    const days = d.chain_days_to_expiry !== undefined ? d.chain_days_to_expiry : d.days_to_expiry;
    const fut = d.chain_futures !== undefined ? d.chain_futures : d.futures;
    byId("chain-expiry-note").textContent = current
      ? `Expiry ${expiryLabel(current)}` + (isNum(days) ? ` · ${num(days, 1)} days left` : "") +
        (isNum(fut) ? ` · futures ${num(fut, 1)}` : "") +
        (current !== d.expiry ? " · the rest of the page uses the nearest expiry" : "")
      : "";
  }

  function chooseChainExpiry(exp) {
    if (!ui.data) return;
    ui.chainExpiry = exp === ui.data.expiry ? null : exp;
    byId("chain-expiries").querySelectorAll("[data-exp]").forEach((x) => x.setAttribute("aria-selected", String(x.dataset.exp === exp)));
    refresh("none");
  }
  byId("chain-expiries").addEventListener("click", (e) => {
    const b = e.target.closest("[data-exp]");
    if (b) chooseChainExpiry(b.dataset.exp);
  });

  // The expiry the strategies page builds on (nearest by default): every strategy, the payoff, the evaluator
  // and the legs added to the basket use it.
  const pickedExpiry = (d) => ui.strategyExpiry || d.expiry;
  // The desk answers with the nearest expiry while it has no prices for the picked one, and until its answer comes the
  // page still holds the strategies of the last pick. Those are not the picked expiry's: they are not shown as its own
  // and nothing of them goes into the basket.
  const onPickedExpiry = (d) => !!d && (d.strategy_expiry || d.expiry) === pickedExpiry(d);

  function drawStrategyExpiries(d) {
    const box = byId("strategy-expiries");
    if (!box) return;
    // live, the desk lists every expiry worth offering; without that list it is the ones it has prices for
    const list = (d.strategy_expiries || d.expiries || []).slice();
    if (ui.strategyExpiry && !list.includes(ui.strategyExpiry)) {
      const runs = d.mode === "live" && !d.strategy_expiries && ui.strategyExpiry >= String(d.ts || "").slice(0, 10);
      if (runs) list.push(ui.strategyExpiry);
      else {
        setNotice(`${expiryLabel(ui.strategyExpiry)} is not offered here any more, so the strategies are back on the nearest expiry, ${expiryLabel(d.expiry)}.`);
        ui.strategyExpiry = null;
      }
    }
    const current = pickedExpiry(d);
    const ready = onPickedExpiry(d);
    tabRow(box, "exp", list.map((e) => [e, escapeHtml(expiryLabel(e) + (e === d.expiry ? " (nearest)" : ""))]), current);
    const days = d.strategy_days_to_expiry !== undefined ? d.strategy_days_to_expiry : d.days_to_expiry;
    drawBasketExpiry();
    byId("strategy-expiry-note").textContent = current && !ready ? waitingFor(d) : current
      ? `Strategies built for the ${expiryLabel(current)} expiry` + (isNum(days) ? ` · ${num(days, 1)} days left` : "") +
        ". Every strategy below, buying and selling, its payoff, the checks and the legs for the basket are on it."
      : "Pick the expiry first: every strategy below is built on it.";
  }
  const waitingFor = (d) => ui.expiryAsked || ui.queued ? `Getting the prices for ${expiryLabel(pickedExpiry(d))}…`
    : `The broker has not sent prices for ${expiryLabel(pickedExpiry(d))} yet. Trying again by itself; nothing can be added until they are here.`;

  byId("strategy-expiries").addEventListener("click", (e) => {
    const b = e.target.closest("[data-exp]");
    if (!b || !ui.data) return;
    ui.strategyExpiry = b.dataset.exp === ui.data.expiry ? null : b.dataset.exp;
    saveUi();
    ui.expiryAsked = true;
    refresh("none");
    drawStrategyExpiries(ui.data);   // until the answer is here, the last pick's strategies are taken away
    drawStrategy(ui.data);
    drawEvaluation(ui.data);
    drawEdge(ui.data);
  });

  // The day's figures under each index: previous close, open, high, low, close. Live, open/high/low wait for 09:15
  // and close for the 15:30 close; History shows the day's own.
  function indexDay(i, strip) {
    if (!("open" in i)) return "";
    const wait = { open: "Shown from the 09:15 open", high: "Shown from the 09:15 open",
      low: "Shown from the 09:15 open", close: "Shown after the 15:30 close" };
    const cell = (label, key) => {
      const v = i[key];
      const tip = !isNum(v) && strip.live && wait[key] ? ` title="${wait[key]}"` : "";
      return `<span class="idx-cell"${tip}><span class="idx-k">${label}</span>` +
        `<span class="idx-v">${isNum(v) ? num(v, 2) : "—"}</span></span>`;
    };
    return `<span class="idx-ohlc">${cell("Prev close", "prev_close")}${cell("Open", "open")}` +
      `${cell("High", "high")}${cell("Low", "low")}${cell("Close", "close")}</span>`;
  }

  // A row of tabs that scrolls sideways. Prices redraw the page every few seconds, and a phone drops the scroll or the
  // tap when the tab under the finger is replaced: so a tab stays the same button and only what changed in it is
  // written. items: [key, html]. The row moves by itself only when another tab is picked, to bring that one into view.
  // A tab with the class "pin" stays at the left edge.
  function tabRow(box, attr, items, current) {
    const old = new Map([...box.children].map((b) => [b.dataset[attr], b]));
    const keep = new Set(items.map(([key]) => key));
    old.forEach((b, key) => { if (!keep.has(key)) b.remove(); });
    let picked = null;
    items.forEach(([key, html], i) => {
      let b = old.get(key);
      if (!b) {
        b = document.createElement("button");
        b.type = "button";
        b.setAttribute("role", "tab");
        b.dataset[attr] = key;
      }
      if (box.children[i] !== b) box.insertBefore(b, box.children[i] || null);
      if (b.tabHtml !== html) b.innerHTML = b.tabHtml = html;
      const on = String(key === current);
      if (b.getAttribute("aria-selected") !== on) b.setAttribute("aria-selected", on);
      if (key === current) picked = b;
    });
    if (!picked || !box.clientWidth || box.dataset.shown === current) return;
    box.dataset.shown = current;
    if (picked.classList.contains("pin")) return;
    const row = box.closest(".tabs-scroll") || box, pin = box.querySelector(".pin");
    const r = row.getBoundingClientRect(), t = picked.getBoundingClientRect(), left = r.left + (pin ? pin.offsetWidth + 4 : 0);
    if (t.left < left || t.width > r.right - left) row.scrollLeft += t.left - left;
    else if (t.right > r.right) row.scrollLeft += t.right - r.right;
  }

  function drawIndexStrip(d) {
    // The Simulation tab has its own box (the same three indices), the market pages take it from the view.
    const strip = ui.mode === "simlab" ? ui.simIndices : d && d.indices;
    const box = byId("index-strip");
    if (!strip || !strip.items) { box.hidden = true; return; }
    box.hidden = false;
    const choices = ui.mode === "simlab" || !window.DESK ? [] : window.DESK.choices();
    box.classList.toggle("cards", !!choices.length);
    box.classList.toggle("with-day", !choices.length && strip.items.some((i) => "open" in i));
    // one card an index: the open one is marked, a tap on another opens that index's desk
    const desk = window.DESK || { symbol: "" };
    const items = strip.items.concat(choices.filter((c) => !strip.items.some((i) => i.key === c.symbol)).map((c) => ({ key: c.symbol, name: c.label, more: true })));
    const was = box.scrollLeft;
    box.innerHTML = items.map((i) => {
      const go = choices.find((c) => c.symbol === i.key);
      const el = go ? "button" : "div";
      const has = isNum(i.change);
      const cls = !has ? "" : i.change >= 0 ? "idx-up" : "idx-down";
      const chg = has ? `${signed(i.change, 2)} (${signed(i.change_pct, 2)}%)` : "";
      return `<${el} class="idx ${cls}"${go ? ` type="button" data-desk="${go.key}" aria-pressed="${i.key === desk.symbol}"` : ""}><span class="idx-name">${i.name}</span>` +
        (i.more ? `<span class="idx-open">Open its desk</span>` : `<span class="idx-price">${isNum(i.ltp) ? num(i.ltp, 2) : "—"}</span>` +
        `<span class="idx-chg">${chg}</span>${choices.length ? "" : indexDay(i, strip)}`) + `</${el}>`;
    }).join("") + (choices.length ? strip.items.filter((i) => i.key === desk.symbol).map((i) => indexDay(i, strip)).join("") : "") + (strip.note ? `<div class="idx-note">${strip.note}</div>` : "") +
      (strip.live ? '<span class="idx-live" title="Live from the broker">LIVE</span>' : "");
    box.scrollLeft = was;
  }

  byId("index-strip").addEventListener("click", (e) => {
    const b = e.target.closest("[data-desk]");
    if (b && window.DESK) window.DESK.switchTo(b.dataset.desk);
  });

  function renderAll() {
    const d = ui.data;
    if (!d) return;
    ui.expiryAsked = false;
    drawIndexStrip(d);
    byId("stamp").textContent = headerStamp(d);
    drawTiles(d);
    drawOI(d);
    drawBuildup(d);
    drawCurve(d);
    drawSummary(d);
    drawStrategyExpiries(d);
    drawStrategy(d);
    drawPicks(d);
    drawSuggest(d);
    drawEvaluation(d);
    drawEdge(d);
    drawCarry(d);
    drawSimulator(d);
    drawNews(d);
    drawChain(d);
    byId("caution").textContent = d.caution;
  }

  // ------------------------------------------------------------------ synthetic controls

  byId("step").addEventListener("click", () => refresh("step"));
  byId("auto").addEventListener("change", async () => {
    ui.autoStep = byId("auto").checked;
    saveUi();
    clearInterval(ui.timer);
    ui.timer = null;
    if (server.available) {  // the server steps, page or no page
      await setServerRun({ on: byId("auto").checked, pace: byId("auto-pace").value });
      return;
    }
    if (byId("auto").checked) {
      ui.timer = setInterval(() => { if (ui.mode === "synthetic" && !ui.busy && !pendingAction) refresh("step"); }, 4000);
    }
  });
  byId("auto-pace").addEventListener("change", () => setServerRun({ pace: byId("auto-pace").value }));

  // ------------------------------------------------------------------ background running
  // With the desk server, Auto step runs on the server itself: it keeps stepping the synthetic
  // market (and checking SimLab live-paper SL, target and GTT levels) while this page is closed.
  // Coming back, the "While you were away" card lists what happened since this browser last
  // looked. The phone's offline copy has no server, so there Auto step stays a timer in the page.

  const AWAY_STORE = "desk.away.v1";
  const server = { available: false, status: null, timer: null };

  function loadAwayCursor() {
    try { return JSON.parse(localStorage.getItem(AWAY_STORE) || "null"); } catch (e) { return null; }
  }

  function saveAwayCursor(st) {
    try {
      localStorage.setItem(AWAY_STORE, JSON.stringify({ seq: st.seq, steps: st.steps, clock: st.clock,
        realized: st.realized_total, wall: Date.now() }));
    } catch (e) { /* not remembered: the next visit just shows no card */ }
  }

  function showServerRun(st) {
    server.status = st;
    ui.autoStep = !!st.on;
    byId("auto").checked = !!st.on;
    byId("auto-pace").hidden = false;
    byId("auto-pace").value = st.pace;
    byId("auto-where").hidden = !st.on;
  }

  async function setServerRun(change) {
    try {
      const st = await getJson("/data/autorun", { method: "POST", headers: { "Content-Type": "application/json" },
        body: JSON.stringify(change) });
      showServerRun(st);
      saveAwayCursor(st);
    } catch (err) {
      if (server.status) showServerRun(server.status);
      setNotice("Could not change the server's auto step: " + err.message);
    }
  }

  function awayFor(ms) {
    const min = Math.round(ms / 60000);
    if (min < 1) return "under a minute";
    if (min < 60) return `${min} min`;
    const h = Math.floor(min / 60);
    if (h < 48) return `${h} h ${min % 60} min`;
    return `${Math.round(h / 24)} days`;
  }

  function showAway(cur, st) {
    const steps = st.steps - (cur.steps || 0);
    const events = st.events || [];
    if (steps <= 0 && !events.length) return;
    const parts = [`Away ${awayFor(Date.now() - (cur.wall || Date.now()))}.`];
    if (steps > 0) {
      parts.push(`The server took ${num(steps)} step${steps === 1 ? "" : "s"}: market clock ${stamp(cur.clock)} → ${stamp(st.clock)}.`);
    }
    const closed = st.realized_total - (cur.realized || 0);
    if (Math.abs(closed) >= 0.5) parts.push(`Closed paper P&L ${signed(closed)}.`);
    parts.push(st.open_trades
      ? `${st.open_trades} paper trade${st.open_trades === 1 ? "" : "s"} still open (${signed(st.open_gd)}).`
      : "No paper trades open.");
    if (!st.on) parts.push("Server auto step is off now.");
    byId("away-summary").textContent = parts.join(" ");
    const list = byId("away-events");
    list.replaceChildren();
    const shown = events.slice(-30);
    if (st.events_total > shown.length) {
      list.append(Object.assign(document.createElement("li"), { textContent: `…and ${num(st.events_total - shown.length)} earlier` }));
    }
    for (const e of shown) {
      const li = document.createElement("li");
      const when = document.createElement("span");
      when.className = "when";
      when.textContent = e.kind === "trade" ? "market " + stamp(e.at || e.clock) : stamp(e.wall);
      li.append(when, document.createTextNode(e.text));
      list.append(li);
    }
    byId("away").hidden = false;
  }
  byId("away-close").addEventListener("click", () => { byId("away").hidden = true; });

  // Ask the server what it did; with showCard, show what happened since this browser last looked.
  // Only while the page is on screen, so time spent away is not counted as seen.
  async function checkServer(showCard) {
    if (document.visibilityState === "hidden") return null;
    const cur = loadAwayCursor();
    let st;
    try {
      st = await getJson("/data/autorun" + (cur && Number.isInteger(cur.seq) ? `?since=${cur.seq}` : ""));
    } catch (e) {
      return null;
    }
    if (!st.available) return st;
    server.available = true;
    showServerRun(st);
    if (cur && showCard) showAway(cur, st);
    saveAwayCursor(st);
    return st;
  }

  function catchUp() {
    if (ui.busy || pendingAction) return;
    if (ui.mode === "synthetic") refresh("none", undefined, { silent: true });
    else if (ui.mode === "simlab") loadSimlab();
  }

  function followServer() {
    clearInterval(server.timer);
    server.timer = setInterval(async () => {
      const before = server.status ? server.status.steps : null;
      const st = await checkServer(false);
      if (st && st.available && st.steps !== before && ui.mode === "synthetic") catchUp();
    }, 4000);
    document.addEventListener("visibilitychange", async () => {
      if (document.visibilityState !== "visible") return;
      const st = await checkServer(true);
      if (st && st.available) catchUp();
    });
  }

  // ------------------------------------------------------------------ stored controls

  function showCapturePosition() {
    const cap = ui.captures[ui.captureIndex];
    const slider = byId("replay-slider");
    slider.max = String(Math.max(ui.captures.length - 1, 0));
    slider.value = String(Math.max(ui.captureIndex, 0));
    slider.disabled = ui.captures.length < 2;
    byId("replay-start").textContent = ui.captures.length ? clock(ui.captures[0].ts) : "";
    byId("replay-end").textContent = ui.captures.length ? clock(ui.captures[ui.captures.length - 1].ts) : "";
    byId("replay-play").disabled = ui.captures.length < 2;
    if (!cap) { byId("cap-label").textContent = ""; return; }
    byId("cap-time").value = clock(cap.ts);
    byId("cap-label").textContent = `${ui.captureIndex + 1} of ${ui.captures.length}${cap.kind !== "intraday" ? " · " + cap.kind : ""}${cap.flags ? " · flagged" : ""}`;
  }

  function loadCapture() {
    const cap = ui.captures[ui.captureIndex];
    showCapturePosition();
    if (!cap) return Promise.resolve();
    return refresh("none");
  }

  // Play the day: step through the day's snapshots one by one, as if the day were happening again.
  // Everything on the page (chain, tiles, IV smile, strategies, evaluator) follows each snapshot.
  const replay = { timer: null };

  function replayPlaying() { return replay.timer !== null; }

  function stopReplay() {
    clearTimeout(replay.timer);
    replay.timer = null;
    byId("replay-play").textContent = "▶ Play day";
    byId("replay-play").setAttribute("aria-label", "Play the day");
  }

  function replayTick() {
    if (ui.mode !== "stored") { stopReplay(); return; }
    if (ui.captureIndex >= ui.captures.length - 1) { stopReplay(); setNotice("End of the day reached."); return; }
    if (ui.busy) { replay.timer = setTimeout(replayTick, 150); return; }   // wait for the last snapshot
    ui.captureIndex += 1;
    loadCapture();
    replay.timer = setTimeout(replayTick, Number(byId("replay-speed").value) || 1000);
  }

  function startReplay() {
    if (ui.captures.length < 2) return;
    if (ui.captureIndex >= ui.captures.length - 1) ui.captureIndex = -1;   // at the end: start from the open
    setNotice("");
    byId("replay-play").textContent = "⏸ Pause";
    byId("replay-play").setAttribute("aria-label", "Pause the replay");
    replay.timer = setTimeout(replayTick, 0);
  }

  byId("replay-play").addEventListener("click", () => (replayPlaying() ? stopReplay() : startReplay()));
  byId("replay-slider").addEventListener("input", () => {
    stopReplay();
    ui.captureIndex = Number(byId("replay-slider").value);
    showCapturePosition();
    schedule("none");   // the slider moves freely; the snapshot loads once it rests
  });

  async function loadCoverage() {
    const list = byId("coverage");
    try {
      const c = await getJson("/data/coverage");
      list.replaceChildren();
      for (const r of c.reports) {
        const item = div("cov " + (r.ok ? "ok" : "bad"));
        const status = document.createElement("span");
        status.className = "status";
        status.textContent = r.ok ? "✓ No gaps" : "! Gaps";
        const text = document.createElement("span");
        const gaps = r.gaps.length ? " · gaps " + r.gaps.map((g) => `${clock(g.from)}–${clock(g.to)}`).join(", ") : "";
        text.textContent = `${r.day} · ${r.captured}/${r.expected} intraday · end-of-day ${r.eod_present ? "yes" : "no"} · flagged ${r.flagged}${gaps}`;
        item.append(status, text);
        list.append(item);
      }
      if (!c.reports.length) list.textContent = "No trading days with snapshots yet.";
    } catch (err) {
      list.textContent = "Could not load coverage: " + err.message;
    }
  }

  function localToday() {
    const now = new Date();   // this device's own date (toISOString would give the UTC date)
    return `${now.getFullYear()}-${String(now.getMonth() + 1).padStart(2, "0")}-${String(now.getDate()).padStart(2, "0")}`;
  }

  function dayName(iso) {
    if (iso === localToday()) return "Today";
    const d = new Date(iso + "T12:00:00");
    return d.toLocaleDateString(undefined, { day: "numeric", month: "short", year: "numeric" });
  }
  // A day tab's name: short for this year's days ("Thu 10 Dec"), with the year for older ones ("15 Dec 2017").
  function dayTabName(iso) {
    if (iso === localToday()) return "Today";
    const d = new Date(iso + "T12:00:00");
    if (iso.slice(0, 4) === localToday().slice(0, 4)) {
      return d.toLocaleDateString(undefined, { weekday: "short", day: "numeric", month: "short" });
    }
    return d.toLocaleDateString(undefined, { day: "numeric", month: "short", year: "numeric" });
  }

  // The selected day's label, what exists for it, and when it will be deleted.
  function showDayInfo(info) {
    const box = byId("day-info");
    ui.dayShown = info || null;
    if (!info) { box.hidden = true; return; }
    box.hidden = false;
    byId("day-tag").textContent = info.keep ? `${info.label} · kept` : info.label;
    byId("day-tag").dataset.source = info.source;
    const tomorrow = new Date(localToday() + "T12:00:00");
    tomorrow.setDate(tomorrow.getDate() + 1);
    const goes = !info.expires ? ""
      : info.expires === tomorrow.toLocaleDateString("en-CA") ? "removed tomorrow"
        : `removed on ${dayName(info.expires)}`;
    const when = info.keep ? "kept until you delete it"
      : info.recent ? `one of the last ${ui.recentDays || 5} trading days · ${goes}` : goes;
    byId("day-avail").textContent = [info.describe, when].filter(Boolean).join(" · ");
    byId("day-keep").textContent = info.keep ? "Stop keeping" : "Keep";
  }

  async function historyAction(action, day) {
    return getJson("/data/history", { method: "POST", headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ action, day }) });
  }

  async function loadCaptures(day) {
    try {
      const c = await getJson("/data/captures" + (day ? `?day=${encodeURIComponent(day)}` : ""));
      stopReplay();
      const days = byId("days");
      days.replaceChildren();
      const info = {};
      for (const d of c.day_info || []) info[d.day] = d;
      // Every stored day is a tab, oldest first: the last few trading days, plus any day fetched from the calendar
      // (gone the next day unless kept). The row scrolls sideways when they do not fit.
      ui.storedDays = new Set(c.days);
      let selectedTab = null;
      for (const dd of c.days) {
        const meta = info[dd];
        const b = button(dayTabName(dd), () => loadCaptures(dd));
        b.title = dayName(dd);                              // replaced below with the label when the day has one
        if (meta) {
          const tag = document.createElement("span");
          tag.className = "day-pill-tag";
          tag.dataset.source = meta.source;
          tag.textContent = meta.keep ? "kept" : meta.label.toLowerCase();
          if (meta.keep) tag.dataset.kept = "1";
          b.append(tag);
          b.title = `${dayName(dd)} · ${meta.label}${meta.keep ? " · kept" : ""}`;
        }
        b.setAttribute("role", "tab");
        b.setAttribute("aria-selected", String(dd === c.day));
        if (dd === c.day) selectedTab = b;
        days.append(b);
      }
      // Show the open day's tab: scroll the tab row (only the row, never the page) so it is in view.
      if (selectedTab) {
        days.scrollLeft = Math.max(0, selectedTab.offsetLeft + selectedTab.offsetWidth - days.clientWidth + 8);
      }
      ui.canFetch = c.can_fetch !== false;
      ui.recentDays = c.recent_days;
      showDayInfo(c.day ? info[c.day] : null);
      byId("fill").hidden = !ui.canFetch;
      byId("day-refetch").hidden = !ui.canFetch;
      byId("fetch-date").max = localToday();
      if (c.day) byId("fetch-date").value = c.day;
      ui.captures = c.captures;
      loadCoverage();
      if (!c.captures.length) { showCapturePosition(); setNotice(EMPTY_STORE); return; }
      ui.captureIndex = c.captures.length - 1;
      await loadCapture();
    } catch (err) {
      setNotice("Could not load stored history: " + err.message);
    }
  }

  // Replay semantics: the chain at a chosen minute is the latest snapshot at or before it.
  byId("cap-time").addEventListener("change", () => {
    const want = byId("cap-time").value;
    if (!want || !ui.captures.length) return;
    let pick = 0;
    ui.captures.forEach((cap, i) => { if (clock(cap.ts) <= want) pick = i; });
    ui.captureIndex = pick;
    stopReplay();
    loadCapture();
  });
  byId("cap-prev").addEventListener("click", () => {
    stopReplay();
    if (ui.captureIndex > 0) { ui.captureIndex -= 1; loadCapture(); }
  });
  byId("cap-next").addEventListener("click", () => {
    stopReplay();
    if (ui.captureIndex < ui.captures.length - 1) { ui.captureIndex += 1; loadCapture(); }
  });
  byId("day-keep").addEventListener("click", async () => {
    const info = ui.dayShown;
    if (!info) return;
    try {
      await historyAction(info.keep ? "unkeep" : "keep", info.day);
      await loadCaptures(info.day);
    } catch (err) {
      setNotice("Could not change Keep: " + err.message);
    }
  });
  byId("day-delete").addEventListener("click", async () => {
    const info = ui.dayShown;
    if (!info || !confirm(`Delete ${dayName(info.day)} from History?`)) return;
    try {
      await historyAction("delete", info.day);
      await loadCaptures();
    } catch (err) {
      setNotice("Could not delete the day: " + err.message);
    }
  });
  // Fetch a day from NSE and INDstocks (replacing what was stored for it), then open it.
  async function fetchDay(day, btn, idle) {
    const status = byId("fetch-status");
    btn.disabled = true;
    btn.textContent = "Fetching…";
    status.textContent = `Fetching ${dayName(day)} from NSE and INDstocks… this can take up to a minute.`;
    try {
      const r = await historyAction("fetch", day);
      const notes = (r.notes || []).join(" ");
      if (r.saved) {
        status.textContent = `${dayName(day)}: ${r.saved} snapshot${r.saved === 1 ? "" : "s"}. ${r.describe}. ${notes}`.trim();
        await loadCaptures(day);
      } else {
        status.textContent = `Nothing to show for ${dayName(day)}. ${notes}`.trim();
      }
    } catch (err) {
      status.textContent = "Could not fetch: " + err.message;
    } finally {
      btn.disabled = false;
      btn.textContent = idle;
    }
  }
  // The calendar: a stored day opens at once; any other day is fetched first (on the desk server only).
  async function openDay() {
    const day = byId("fetch-date").value;
    const status = byId("fetch-status");
    if (!day) { status.textContent = "Pick a day on the calendar first."; return; }
    if (ui.storedDays && ui.storedDays.has(day)) {
      status.textContent = `${dayName(day)} is stored: opened it.`;
      await loadCaptures(day);
      return;
    }
    const weekday = new Date(day + "T12:00:00").getDay();
    if (weekday === 0 || weekday === 6) {
      status.textContent = `${dayName(day)} is a ${weekday === 0 ? "Sunday" : "Saturday"}: the market was closed. Pick a weekday.`;
      return;
    }
    if (!ui.canFetch) {
      status.textContent = `${dayName(day)} is not stored here. This copy cannot fetch: fetch it on the desk, then it shows here too.`;
      return;
    }
    await fetchDay(day, byId("fetch-go"), "Open");
  }
  byId("fetch-go").addEventListener("click", openDay);
  byId("fetch-date").addEventListener("keydown", (ev) => { if (ev.key === "Enter") openDay(); });
  byId("day-refetch").addEventListener("click", () => {
    if (ui.dayShown) fetchDay(ui.dayShown.day, byId("day-refetch"), "Fetch again");
  });
  byId("fill").addEventListener("click", async () => {
    const btn = byId("fill");
    btn.disabled = true;
    btn.textContent = "Filling…";
    try {
      const r = await getJson("/data/fill-demo?days=3", { method: "POST" });
      await loadCaptures();
      setNotice(r.written_days.length ? `Wrote demo history for ${r.written_days.join(", ")}.` : "Demo history is already present.");
    } catch (err) {
      setNotice("Could not fill demo history: " + err.message);
    } finally {
      btn.disabled = false;
      btn.textContent = "Fill demo history";
    }
  });

  // ------------------------------------------------------------------ mode, chain view, inputs, theme

  function setMode(mode) {
    if (mode !== "stored") stopReplay();
    if (mode === "synthetic" || mode === "live") ui.simlabPrevMode = mode;
    ui.mode = mode;
    saveUi();
    document.querySelectorAll("[data-mode]").forEach((b) => b.setAttribute("aria-selected", String(b.dataset.mode === mode)));
    document.querySelectorAll("[data-for]").forEach((g) => { g.hidden = g.dataset.for !== mode; });
    byId("simlab-panel").hidden = mode !== "simlab";
    byId("groww-panel").hidden = mode !== "groww";
    byId("desk-layout").hidden = mode === "simlab" || mode === "groww";
    byId("coverage-card").hidden = mode !== "stored";
    drawIndexStrip(ui.data);   // the Simulation tab and the market pages each have their own index box
    setNotice("");
    if (mode !== "live") hideTokenBanner();
    if (mode === "synthetic") refresh("none");
    else if (mode === "live") refresh("refresh");
    else if (mode === "simlab") loadSimlab();
    else if (mode === "groww") loadGroww(true);
    else loadCaptures();
  }
  document.querySelectorAll("[data-mode]").forEach((b) => b.addEventListener("click", () => setMode(b.dataset.mode)));

  document.querySelectorAll("[data-view]").forEach((b) => b.addEventListener("click", () => {
    ui.chainView = b.dataset.view;
    saveUi();
    document.querySelectorAll("[data-view]").forEach((o) => o.setAttribute("aria-pressed", String(o === b)));
    if (ui.data) drawChain(ui.data);
  }));

  byId("inputs-reset").addEventListener("click", () => {
    ui.settings = {};
    ui.riskLimits = {};
    ui.afterDays = 1;
    ui.edits = {};
    ui.custom = null;
    if (ui.strategy === CUSTOM) ui.strategy = "short_straddle";
    ui.inputsFor = null;
    ui.marketValues = ui.marketDefaults ? Object.assign({}, ui.marketDefaults) : {};
    ui.seed = 7;
    for (const f of MARKET_FIELDS) {
      const input = fieldInputs["market." + f.name];
      input.blur();
      setFieldValue(input, f.name === "seed" ? 7 : ui.marketValues[f.name], f);
    }
    for (const f of SETTING_FIELDS) fieldInputs["settings." + f.name].blur();
    refresh(ui.mode === "synthetic" ? "reset" : "none");
  });

  // Light, dark, or whatever the device is set to. Kept in this browser; other open tabs of the desk follow at once.
  const THEMES = ["light", "dark", "auto"];
  const deviceDark = window.matchMedia("(prefers-color-scheme: dark)");
  function savedTheme() {
    try { const t = localStorage.getItem("desk-theme"); return THEMES.includes(t) ? t : "auto"; } catch (e) { return "auto"; }
  }
  function applyTheme(t) {
    const root = document.documentElement;
    if (t === "auto") delete root.dataset.theme;
    else root.dataset.theme = t;
    for (const b of byId("theme").querySelectorAll("[data-theme-pick]")) b.setAttribute("aria-pressed", String(b.dataset.themePick === t));
    byId("theme-note").textContent = t === "auto" ? `Follows this device, which is ${deviceDark.matches ? "dark" : "light"} now.` : "Kept on this device for every page.";
    // the phone browser's own bar takes the page's colour
    document.querySelector('meta[name="theme-color"]').content = getComputedStyle(root).getPropertyValue("--page").trim();
    document.dispatchEvent(new Event("desk-theme"));
  }
  applyTheme(savedTheme());
  deviceDark.addEventListener("change", () => { if (savedTheme() === "auto") applyTheme("auto"); });
  window.addEventListener("storage", (e) => { if (e.key === "desk-theme") applyTheme(savedTheme()); });

  fetch("/auth/status", { cache: "no-store" }).then((r) => r.json()).then((s) => {
    byId("logout").hidden = byId("account-card").hidden = !s.login_required;
  }).catch(() => {});
  // ---- Telegram notifications
  function notifyMessage(text, kind) {
    const el = byId("notify-msg");
    el.textContent = text || "";
    el.hidden = !text;
    el.className = "notice modal-alert" + (kind ? " " + kind : "");
  }

  function drawNotify(st) {
    const on = st.configured ? Object.values(st.categories || {}).filter(Boolean).length : 0;
    const pill = byId("notify-open");
    pill.textContent = st.configured ? "Telegram: on" : "Telegram: off";
    pill.classList.toggle("ok", !!st.configured);
    byId("notify-setup").hidden = !!st.configured && !ui.notifyChanging;
    byId("notify-change").hidden = !st.configured || !!ui.notifyChanging;
    byId("notify-remove").hidden = !st.configured;
    byId("notify-test").disabled = !st.configured;
    byId("notify-summary").textContent = st.configured
      ? "Chat " + st.chat + " · " + on + " of " + Object.keys(st.labels || {}).length + " kinds on · sent " + st.sent
        + (st.failed ? " · failed " + st.failed : "") + (st.last_sent_at ? " · last " + st.last_sent_at.slice(11, 16) : "")
      : "Messages from the desk to your phone.";
    const box = byId("notify-cats");
    box.querySelectorAll("label").forEach((n) => n.remove());
    let paper = byId("notify-paper");
    if (!paper) {
      paper = document.createElement("div");
      paper.id = "notify-paper";
      paper.className = "notify-paper";
      const text = document.createElement("span");
      text.textContent = "Paper trades (algo book and profiles): ";
      const sel = document.createElement("select");
      sel.id = "notify-paper-mode";
      [["digest", "one message every 30 minutes"], ["each", "one message per trade"]].forEach(([v, t]) => {
        const o = document.createElement("option");
        o.value = v;
        o.textContent = t;
        sel.appendChild(o);
      });
      sel.addEventListener("change", () => saveNotifyPaper(sel.value, sel));
      paper.append(text, sel);
      box.prepend(paper);
    }
    const sel = byId("notify-paper-mode");
    sel.value = st.paper === "each" ? "each" : "digest";
    sel.disabled = !st.configured;
    for (const name of Object.keys(st.labels || {})) {
      const label = st.labels[name];
      const row = document.createElement("label");
      row.className = "check";
      const cb = document.createElement("input");
      cb.type = "checkbox";
      cb.checked = !!(st.categories && st.categories[name]);
      cb.disabled = !st.configured;
      cb.addEventListener("change", () => saveNotifyCategory(name, cb.checked, cb));
      const text = document.createElement("span");
      text.textContent = label.charAt(0).toUpperCase() + label.slice(1);
      row.append(cb, text);
      box.appendChild(row);
    }
    if (st.configured && st.last_error) notifyMessage("Last send failed: " + st.last_error, "err");
  }

  async function connectNotify() {
    const token = byId("notify-token").value.trim();
    const chat = byId("notify-chat").value.trim();
    if (!token) { notifyMessage("Paste the bot token from @BotFather first.", "err"); return; }
    const btn = byId("notify-connect");
    btn.disabled = true;
    notifyMessage(chat ? "Checking the bot with Telegram…" : "Checking the bot and looking for your message to it. This can take up to 20 seconds…");
    try {
      const st = await getJson("/data/notify", { method: "POST", headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ action: "setup", token, chat_id: chat, wait: 20 }) });
      byId("notify-token").value = "";
      byId("notify-chat").value = "";
      ui.notifyChanging = false;
      drawNotify(st);
      notifyMessage("Connected to @" + (st.bot || "your bot") + (st.chat_name ? " for " + st.chat_name : "")
        + ". A confirmation is on its way to Telegram.", "ok");
    } catch (e) {
      notifyMessage("Not connected: " + e.message, "err");
    } finally {
      btn.disabled = false;
    }
  }

  async function removeNotify() {
    if (!confirm("Stop Telegram messages and forget this bot on the desk?")) return;
    try {
      ui.notifyChanging = false;
      drawNotify(await getJson("/data/notify", { method: "POST", headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ action: "remove" }) }));
      notifyMessage("Telegram is off. The saved token was deleted from the desk.", "ok");
    } catch (e) {
      notifyMessage(e.message, "err");
    }
  }

  async function loadNotify() {
    try { drawNotify(await getJson("/data/notify")); } catch (e) { /* the pill keeps its last text */ }
  }

  async function saveNotifyPaper(mode, sel) {
    sel.disabled = true;
    try {
      const st = await getJson("/data/notify", { method: "POST", headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ action: "paper", mode }) });
      drawNotify(st);
      notifyMessage(mode === "each" ? "Paper trades: one message per trade." : "Paper trades: one message every 30 minutes.", "ok");
    } catch (e) {
      sel.disabled = false;
      notifyMessage(e.message, "err");
    }
  }

  async function saveNotifyCategory(name, on, cb) {
    cb.disabled = true;
    try {
      const st = await getJson("/data/notify", { method: "POST", headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ action: "categories", categories: { [name]: on } }) });
      drawNotify(st);
      notifyMessage((on ? "On: " : "Off: ") + (st.labels[name] || name) + ".", "ok");
    } catch (e) {
      cb.checked = !on;
      cb.disabled = false;
      notifyMessage(e.message, "err");
    }
  }

  function openNotify() {
    notifyMessage("");
    byId("notify-modal-backdrop").hidden = false;
    loadNotify();
    byId("notify-close").focus();
  }
  function closeNotify() {
    ui.notifyChanging = false;
    byId("notify-token").value = "";
    byId("notify-modal-backdrop").hidden = true;
    byId("notify-open").focus();
  }
  byId("notify-open").addEventListener("click", openNotify);
  byId("notify-connect").addEventListener("click", connectNotify);
  byId("notify-token").addEventListener("keydown", (e) => { if (e.key === "Enter") connectNotify(); });
  byId("notify-remove").addEventListener("click", removeNotify);
  byId("notify-change").addEventListener("click", () => {
    ui.notifyChanging = true;
    byId("notify-setup").hidden = false;
    byId("notify-change").hidden = true;
    byId("notify-token").focus();
  });
  byId("notify-close").addEventListener("click", closeNotify);
  byId("notify-done").addEventListener("click", closeNotify);
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && !byId("notify-modal-backdrop").hidden) closeNotify();
  });
  byId("notify-test").addEventListener("click", async () => {
    const btn = byId("notify-test");
    btn.disabled = true;
    notifyMessage("Sending…");
    try {
      drawNotify(await getJson("/data/notify", { method: "POST", headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ action: "test" }) }));
      notifyMessage("Test message sent. Check Telegram.", "ok");
    } catch (e) {
      notifyMessage("Not sent: " + e.message, "err");
    } finally {
      btn.disabled = !byId("notify-remove").hidden ? false : true;
    }
  });
  loadNotify();

  byId("logout").addEventListener("click", () => {
    if (ui.eventSource) ui.eventSource.close();
    fetch("/auth/logout", { method: "POST", cache: "no-store" }).finally(toLogin);
  });

  byId("theme").addEventListener("click", (e) => {
    const b = e.target.closest("[data-theme-pick]");
    if (!b) return;
    try { localStorage.setItem("desk-theme", b.dataset.themePick); } catch (err) { /* no storage: this page only */ }
    applyTheme(b.dataset.themePick);
  });

  // Charts follow their containers (window resize, rotation, the inputs panel opening or closing).
  let lastWidth = 0;
  let resizeTimer = null;
  new ResizeObserver((items) => {
    const width = Math.round(items[0].contentRect.width);
    if (width === lastWidth) return;
    lastWidth = width;
    clearTimeout(resizeTimer);
    resizeTimer = setTimeout(renderCharts, 120);
  }).observe(byId("main"));
  // shell.js shows one page at a time: charts drawn while their page was hidden are redrawn when it shows.
  window.deskRedraw = renderCharts;
  // Only the Nifty desk holds the Groww connection. It answers every index's page with it, and takes orders and tokens from
  // Nifty's own page and the Stocks side alone: elsewhere the page shows Groww and offers nothing that would send to it.
  const growwHere = () => onStocks() || !window.DESK || window.DESK.isNifty();
  const GROWW_ELSEWHERE = "Real index orders go from the Nifty page only: open it from the index list.";
  // trade.js (search, order gateway) uses these.
  window.deskApp = { ui, getJson, simlabCall, stockCall, askStocks, onStocks, loadStockLab, requestBody, setNotice, openGrowwWindow, growwHere, GROWW_ELSEWHERE, loadGroww, priceChain, expiryLabel, tabRow, setMode, refresh,
    loadBasket, clearBasket, renderBasket, expiryLabel, num, signed, quoteLegs, applyQuotes, orderLive, orderHold,
    setOrderHold, HOLD_CHOICES };

  // ------------------------------------------------------------------ broker settings, live updates & search

  function showTokenBanner(text) {
    if (GUEST) { setNotice("Live prices are not connected right now. This page shows them again by itself."); return; }
    byId("token-banner-text").textContent = text;
    byId("token-banner").hidden = false;
  }

  function hideTokenBanner() {
    byId("token-banner").hidden = true;
  }

  function selectedBrokerSpec() {
    const info = ui.brokerInfo;
    if (!info || !info.brokers) return null;
    const key = byId("broker-select").value || info.broker;
    return info.brokers.find((b) => b.key === key) || info.brokers[0] || null;
  }

  function renderBrokerFields() {
    const box = byId("broker-fields");
    const spec = selectedBrokerSpec();
    box.replaceChildren();
    if (!spec) return;
    const desc = div("note", spec.description + (spec.daily_token_expiry ? ` Daily expiry: ${spec.daily_token_expiry}.` : ""));
    box.append(desc);
    for (const f of spec.fields || []) {
      const wrap = document.createElement("label");
      wrap.className = "inp";
      const cap = document.createElement("span");
      cap.textContent = f.label;
      const input = document.createElement("input");
      input.type = f.type || "text";
      input.dataset.brokerField = f.name;
      input.placeholder = f.placeholder || "";
      input.autocomplete = "off";
      wrap.append(cap, input);
      box.append(wrap);
      if (f.help) box.append(div("note", f.help));
    }
    byId("broker-connect").disabled = !spec.implemented;
  }

  function updateLiveBadge(st) {
    const badge = byId("live-badge");
    if (!st) {
      badge.textContent = "Not connected";
      badge.className = "status-pill";
      return;
    }
    if (st.token_status === "expired") {
      badge.textContent = `${st.label || st.broker} · Token expired`;
      badge.className = "status-pill bad";
    } else if (st.token_status === "missing") {
      badge.textContent = `${st.label || st.broker} · Needs token`;
      badge.className = "status-pill";
    } else if (st.stream_active) {
      badge.textContent = `${st.label || st.broker} · Live stream`;
      badge.className = "status-pill ok";
    } else if (st.token_status === "active") {
      badge.textContent = `${st.label || st.broker} · Connected`;
      badge.className = "status-pill ok";
    } else {
      badge.textContent = `${st.label || st.broker} · Not active`;
      badge.className = "status-pill";
    }
  }

  function syncBrokerUI(info) {
    if (!info) return;
    const prevBroker = ui.brokerInfo ? ui.brokerInfo.broker : null;
    ui.brokerInfo = info;
    const sel = byId("broker-select");
    if (!sel.options.length && info.brokers) {
      for (const b of info.brokers) {
        const opt = document.createElement("option");
        opt.value = b.key;
        opt.textContent = b.implemented ? b.label : `${b.label} (SDK not wired)`;
        sel.append(opt);
      }
      sel.value = info.broker;
      renderBrokerFields();
    } else if (prevBroker !== info.broker) {
      sel.value = info.broker;
      renderBrokerFields();
    }

    const st = info.status || {};
    updateLiveBadge(st);
    const statusEl = byId("broker-status-text");
    const parts = [];
    if (st.token_status === "active") {
      parts.push(`Connected (${st.token_masked || "token set"})`);
      if (st.token_expires_at) parts.push(`expires ${stamp(st.token_expires_at)}`);
      if (st.stream_active) parts.push("WebSocket streaming");
      statusEl.className = "note ok";
    } else if (st.token_status === "expired") {
      parts.push("Token expired (valid until 07:00 IST). Enter today's new token.");
      statusEl.className = "note err";
      if (ui.mode === "live") showTokenBanner("Indstocks daily token expired (07:00 IST). Enter today's new token.");
    } else if (st.token_status === "missing") {
      parts.push("No token saved yet.");
      statusEl.className = "note err";
      if (ui.mode === "live") showTokenBanner("No broker token for today. Enter it here or on the other desk: one entry covers both desks.");
    } else {
      parts.push(st.last_error || "Adapter not yet implemented.");
      statusEl.className = "note";
    }
    if (st.last_error && st.token_status === "active") parts.push(st.last_error);
    if (st.token_shared) parts.push("All the indices share this token: enter it once and every one of them connects.");
    statusEl.textContent = parts.join(" · ");

    if (Array.isArray(info.watched)) {
      ui.watched = info.watched;
      renderWatchlist(ui.watched);
    }
  }

  async function loadBroker() {
    try {
      const info = await getJson("/data/broker");
      syncBrokerUI(info);
    } catch (err) {
      byId("broker-status-text").textContent = "Could not load broker status: " + err.message;
      if (byId("live-badge").textContent === "Checking") byId("live-badge").textContent = "No answer yet";   // the stream says it when it opens
    }
  }

  async function saveBrokerCredentials(explicitCreds) {
    const broker = byId("broker-select").value || "indstocks";
    const credentials = explicitCreds || {};
    if (!explicitCreds) {
      document.querySelectorAll("[data-broker-field]").forEach((inp) => {
        credentials[inp.dataset.brokerField] = inp.value.trim();
      });
    }
    const btn = byId("broker-connect");
    const qbtn = byId("quick-token-btn");
    btn.disabled = true;
    qbtn.disabled = true;
    try {
      const res = await getJson("/data/broker", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ action: "connect", broker, credentials }),
      });
      syncBrokerUI(res);
      if (res.error) {
        setNotice(res.error);
        if (ui.mode === "live") showTokenBanner(res.error);
      } else {
        byId("quick-token-input").value = "";
        hideTokenBanner();
        setNotice("");
        ensureStream();
        if (ui.mode === "live") refresh("refresh");
      }
    } catch (err) {
      setNotice("Broker connection failed: " + err.message);
    } finally {
      btn.disabled = false;
      qbtn.disabled = false;
    }
  }

  async function disconnectBroker() {
    try {
      const res = await getJson("/data/broker", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ action: "disconnect", broker: byId("broker-select").value }),
      });
      document.querySelectorAll("[data-broker-field]").forEach((inp) => { inp.value = ""; });
      syncBrokerUI(res);
      if (ui.mode === "live") refresh("none");
    } catch (err) {
      setNotice("Could not disconnect: " + err.message);
    }
  }

  byId("broker-select").addEventListener("change", renderBrokerFields);
  byId("broker-connect").addEventListener("click", () => saveBrokerCredentials());
  byId("broker-disconnect").addEventListener("click", disconnectBroker);
  // Enter in the token box saves it; the form (there only to keep sign-in autofill away) never submits
  byId("quick-token-form").addEventListener("submit", (e) => { e.preventDefault(); byId("quick-token-btn").click(); });
  byId("quick-token-btn").addEventListener("click", () => {
    const tok = byId("quick-token-input").value.trim();
    if (!tok) return;
    byId("broker-select").value = "indstocks";
    renderBrokerFields();
    saveBrokerCredentials({ token: tok });
  });
  byId("open-broker-settings").addEventListener("click", () => {
    byId("inputs-details").open = true;
    byId("broker-fieldset").scrollIntoView({ behavior: "smooth", block: "nearest" });
  });
  byId("live-refresh").addEventListener("click", () => refresh("refresh"));

  // ------------------------------------------------------------------ stock & option search + live watchlist

  function renderSearchResults(results, hint) {
    const box = byId("search-results");
    byId("search-hint").textContent = hint || "";
    box.replaceChildren();
    if (!results || !results.length) {
      box.hidden = false;
      box.append(div("note", "No matching stocks or options found."));
      return;
    }
    box.hidden = false;
    for (const inst of results) {
      const row = div("search-item");
      const main = div("search-item-main");
      main.append(div("search-item-sym", inst.symbol));
      const metaParts = [inst.exchange, inst.segment];
      if (inst.expiry) metaParts.push(inst.expiry);
      if (inst.name && inst.name !== inst.symbol) metaParts.push(inst.name);
      main.append(div("search-item-meta", metaParts.filter(Boolean).join(" · ")));
      const addBtn = button("Watch price", (e) => {
        e.stopPropagation();
        addWatch(inst);
      }, "quiet row-btn");
      row.append(main, addBtn);
      row.addEventListener("click", () => addWatch(inst));
      box.append(row);
    }
  }

  async function runSearch() {
    const q = byId("search-input").value.trim();
    if (!q) {
      byId("search-results").hidden = true;
      byId("search-hint").textContent = "";
      return;
    }
    const btn = byId("search-btn");
    btn.disabled = true;
    try {
      const res = await getJson(`/data/search?q=${encodeURIComponent(q)}&limit=25`);
      if (res.needs_token) {
        showTokenBanner(res.error);
      }
      renderSearchResults(res.results, res.hint || (res.error || ""));
    } catch (err) {
      byId("search-hint").textContent = err.message;
    } finally {
      btn.disabled = false;
    }
  }

  async function addWatch(inst) {
    try {
      const res = await getJson("/data/watch", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ action: "add", instrument: inst }),
      });
      byId("search-results").hidden = true;
      ui.watched = res.watched || [];
      renderWatchlist(ui.watched);
      ensureStream();
    } catch (err) {
      setNotice("Could not fetch quote: " + err.message);
    }
  }

  async function removeWatch(wsCode) {
    try {
      const res = await getJson("/data/watch", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ action: "remove", ws_code: wsCode }),
      });
      ui.watched = res.watched || [];
      renderWatchlist(ui.watched);
    } catch (err) {
      setNotice("Could not remove item: " + err.message);
    }
  }

  function renderWatchlist(items) {
    const box = byId("watchlist");
    if (!items || !items.length) {
      box.replaceChildren();
      box.hidden = true;
      return;
    }
    box.hidden = false;
    const existingKeys = Array.from(box.children).map((el) => el.dataset.watchCode);
    const nextKeys = items.map((q) => String(q.ws_code || ""));
    const sameOrder = existingKeys.length === nextKeys.length && existingKeys.every((k, i) => k === nextKeys[i]);
    if (!sameOrder) {
      box.replaceChildren();
      for (const q of items) {
        const tileEl = div("watch-tile");
        tileEl.dataset.watchCode = q.ws_code;
        const head = div("watch-head");
        head.append(div("watch-sym", q.symbol || q.ws_code), button("×", () => removeWatch(q.ws_code), "quiet row-btn", `Remove ${q.symbol}`));
        const priceRow = div("watch-price-row");
        priceRow.append(div("watch-ltp"), div("watch-chg"));
        const meta1 = div("watch-meta");
        const meta2 = div("watch-meta");
        tileEl.append(head, priceRow, meta1, meta2);
        box.append(tileEl);
      }
    }
    items.forEach((q, idx) => {
      const tileEl = box.children[idx];
      if (!tileEl) return;
      const ltpEl = tileEl.querySelector(".watch-ltp");
      const chgEl = tileEl.querySelector(".watch-chg");
      const metas = tileEl.querySelectorAll(".watch-meta");
      ltpEl.textContent = isNum(q.ltp) ? num(q.ltp, 2) : "–";
      if (isNum(q.change)) {
        chgEl.hidden = false;
        chgEl.className = "watch-chg " + (q.change >= 0 ? "pos" : "neg");
        chgEl.textContent = `${signed(q.change, 2)}${isNum(q.change_pct) ? ` (${signed(q.change_pct, 2)}%)` : ""}`;
      } else {
        chgEl.hidden = true;
        chgEl.textContent = "";
      }
      const details = [];
      if (isNum(q.bid) || isNum(q.ask)) details.push(`Bid/Ask ${num(q.bid, 2)} / ${num(q.ask, 2)}`);
      if (isNum(q.volume)) details.push(`Vol ${num(q.volume)}`);
      if (isNum(q.oi)) details.push(`OI ${num(q.oi)}`);
      const streamTag = q.stream ? `${q.stream}${isNum(q.lag_ms) ? ` ${q.lag_ms}ms` : ""}` : "";
      const timeTag = q.ts ? q.ts.slice(11, 19) : "";
      if (metas[0]) metas[0].textContent = details.join(" · ") || (q.segment || "");
      if (metas[1]) metas[1].textContent = [streamTag, timeTag].filter(Boolean).join(" · ");
    });
  }

  byId("search-btn").addEventListener("click", runSearch);
  byId("search-input").addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      runSearch();
    }
  });

  function ensureStream() {
    if (ui.eventSource || typeof EventSource === "undefined") return;
    const es = new EventSource("/data/stream");
    ui.eventSource = es;
    ui.streamSeenAt = Date.now();
    es.addEventListener("ticks", (ev) => {
      ui.streamSeenAt = Date.now();
      ui.streamRetries = 0;
      try {
        const msg = JSON.parse(ev.data);
        if (msg.status) updateLiveBadge(msg.status);
        if (Array.isArray(msg.watched)) {
          ui.watched = msg.watched;
          renderWatchlist(ui.watched);
        }
        if (msg.status && msg.status.token_status === "expired" && ui.mode === "live") {
          showTokenBanner("Indstocks daily token expired (07:00 IST). Enter today's new token.");
        }
        if (ui.mode === "live" && ui.data && ui.data.mode === "live") {
          const tileEls = byId("tiles").children;
          if (isNum(msg.spot) && tileEls[0]) {
            const valEl = tileEls[0].querySelector(".value");
            if (valEl) valEl.textContent = num(msg.spot, 2);
          }
          if (isNum(msg.vix) && tileEls[1]) {
            const vixEl = tileEls[1].querySelector(".value");
            if (vixEl) vixEl.textContent = num(msg.vix, 2);
          }
          if (byId("live-auto").checked && !ui.busy && msg.ticks_count > 0 && msg.seq !== ui.lastStreamSeq) {
            if (Date.now() - ui.liveLastRefresh > 4000) {
              ui.lastStreamSeq = msg.seq;
              ui.liveLastRefresh = Date.now();
              refresh("none", null, { silent: true });
            }
          }
        }
        if (msg.simlab) {
          ui.simlab = msg.simlab;
          updateSimlabBadge();
          if (ui.mode === "simlab" && msg.simlab.live_mode) {
            renderSimlab(msg.simlab, { tick: true });
          }
        }
      } catch (e) { /* ignore malformed tick frame */ }
    });
    es.onerror = () => {
      // Browser EventSource reconnects automatically unless closed. Closed means the server answered with an
      // error: the session ended, or (after an index switch, or while that index's engine restarts) its desk
      // answered 503. The browser never tries again by itself then, so the page stopped being live for good.
      if (es.readyState === EventSource.CLOSED && ui.eventSource === es) {
        fetch("/auth/status", { cache: "no-store" }).then((r) => r.json()).then((s) => {
          if (!s.logged_in) toLogin();
          else restartStream(false);
        }).catch(() => restartStream(false));
      }
    };
  }

  // Opens the live stream again: at once, or after a pause that grows (2 s doubling to 30 s) while it keeps failing.
  function restartStream(now) {
    if (ui.eventSource) ui.eventSource.close();
    ui.eventSource = null;
    clearTimeout(ui.streamTimer);
    const tries = ui.streamRetries || 0;
    ui.streamRetries = tries + 1;
    const wait = now ? 0 : Math.min(30000, 2000 * 2 ** Math.min(tries, 4));
    ui.streamTimer = setTimeout(() => { ui.streamTimer = null; ensureStream(); }, wait);
  }

  // The server sends the stream at least a heartbeat every 5 s. A stream silent for 20 s is dead even if the
  // browser still shows it open (a phone that slept, a dropped connection, a restarted engine): open it again.
  const STREAM_SILENT_MS = 20000;
  setInterval(() => {
    if (document.hidden || !ui.eventSource || ui.streamTimer) return;
    if (Date.now() - ui.streamSeenAt > STREAM_SILENT_MS) restartStream(false);
  }, 5000);

  // Coming back to the page (another tab, the phone unlocked): mend the stream and bring the view up to date now,
  // not at the next timer.
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) return;
    if (!ui.eventSource || Date.now() - ui.streamSeenAt > STREAM_SILENT_MS) {
      ui.streamRetries = 0;
      restartStream(true);
    }
    if (ui.mode === "live" && !ui.busy && !pendingAction && byId("live-auto").checked) {
      ui.liveLastRefresh = Date.now();
      refresh("none", null, { silent: true });
    }
  });

  // The live view refreshes on a timer too. A broker that is only polled sends no ticks, so the stream never
  // asked for a refresh and the Strategies page kept the prices it first got.
  setInterval(() => {
    if (ui.mode !== "live" || document.hidden || ui.busy || pendingAction || !byId("live-auto").checked) return;
    if (Date.now() - ui.liveLastRefresh < 15000) return;
    ui.liveLastRefresh = Date.now();
    refresh("none", null, { silent: true });
  }, 5000);

  // The basket's prices follow the market while you look at it; a price you typed stays.
  let basketQuoting = false;
  setInterval(async () => {
    if (!ui.basket.length || document.hidden || basketQuoting || !["live", "synthetic"].includes(ui.mode)) return;
    const shown = byId("app") && byId("app").dataset.current;
    // on Market the chain brings the prices of the expiry it shows; the rest of the basket is asked for here
    const chainExp = ui.data && (ui.data.chain_expiry || ui.data.expiry);
    if (shown && shown !== "strategies" && !(shown === "market" && ui.basket.some((l) => l.expiry !== chainExp))) return;
    const card = byId("basket-card");
    if (card && card.contains(document.activeElement) && ["INPUT", "SELECT"].includes(document.activeElement.tagName)) return;
    basketQuoting = true;
    try {
      const q = await quoteLegs(ui.basket);
      if (applyQuotes(ui.basket, q)) renderBasket();
    } catch (e) { /* tried again in 10 seconds */ } finally { basketQuoting = false; }
  }, 10000);

  // ------------------------------------------------------------------ order basket & what-if simulation lab

  function addLegsToBasket(legs, title, replaceAll, exitRules) {
    if (!legs || !legs.length) return;
    if (replaceAll) {
      ui.basket = [];
      ui.basketSLOverride = null;
      ui.basketTargetOverride = null;
    }
    for (const c of legs) {
      ui.basket.push({
        kind: c.kind,
        side: c.side,
        strike: Number(c.strike),
        expiry: c.expiry,
        units: Number(c.units || 1),
        entry: isNum(c.entry) ? Number(c.entry) : 0,
        entry_iv: isNum(c.entry_iv) ? Number(c.entry_iv) : null,
        entry_typed: !!c.entry_typed,
      });
    }
    ui.basketTitle = title || "Custom basket";
    ui.basketExitRules = exitRules || null;
    renderBasket();
  }

  // A strategy's legs go in only on the expiry picked at the top of the page.
  function addStrategyLegs(legs, title, rules) {
    const want = ui.data && pickedExpiry(ui.data);
    if (!onPickedExpiry(ui.data) || legs.some((l) => l.expiry !== want)) {
      setNotice(`Nothing was added: these legs are not on ${expiryLabel(want)}, the expiry you picked. Wait for its prices and add the strategy again.`);
      return false;
    }
    addLegsToBasket(legs, title, false, rules);
    return true;
  }

  // Which day the basket expires, and a warning when that is not the picked expiry or not one day.
  function basketExpiries() {
    return [...new Set(ui.basket.map((l) => l.expiry))].sort();
  }
  const dayList = (days) => days.map(expiryLabel).join(days.length === 2 ? " and " : ", ");
  function drawBasketExpiry() {
    const box = byId("basket-expiry");
    const days = basketExpiries();
    const want = ui.data && pickedExpiry(ui.data);
    const n = ui.basket.length;
    byId("basket-count").textContent = n ? `(${n} leg${n === 1 ? "" : "s"}${days.length === 1 ? `, ${expiryLabel(days[0])} expiry` : ""})` : "";
    const odd = days.length > 1 ? `These legs expire on different days: ${dayList(days)}. Check that you want ${days.length === 2 ? "both" : "all of them"}.`
      : days.length && want && days[0] !== want ? `This basket is on ${expiryLabel(days[0])}, not on ${expiryLabel(want)} that you picked above. To trade ${expiryLabel(want)}, clear it and add the strategy again.` : "";
    box.hidden = !odd;
    box.textContent = odd;
  }

  function addSingleChainLegToBasket(d, strike, kind, cell) {
    if (GUEST) return;
    const side = ui.family === "selling" ? "inverse" : "direct";
    const entry = isNum(cell.value) ? cell.value : (isNum(cell.ltp) ? cell.ltp : 0);
    addLegsToBasket([{
      kind,
      side,
      strike,
      expiry: d.chain_expiry || d.expiry,
      units: 1,
      entry,
      entry_iv: isNum(cell.iv) ? cell.iv : null,
    }], `${deskSym()} ${num(strike)} ${KINDS[kind]}`, false, null);
  }

  // ---- what an order is priced on and how long it is held: the basket and the order gateway (trade.js) share these

  function orderHold() {
    const ok = (h) => HOLD_CHOICES.some((c) => c[0] === h);
    return ok(ui.orderHold) ? ui.orderHold : (ok(ui.holding) ? ui.holding : "intraday");
  }
  function setOrderHold(h) {
    ui.orderHold = h;
    saveUi();
  }
  // Orders are priced on the live market on the Live page, and on the Simulation and Groww pages when the
  // simulator follows the live market; otherwise on the practice market.
  function orderLive() {
    return ui.mode === "live" || (["simlab", "groww"].includes(ui.mode) && ui.simlabPrevMode === "live");
  }
  // Each leg's price now (mid, or last trade), from the server's freshest chain with the stream's ticks.
  async function quoteLegs(legs) {
    return getJson("/data/simlab", {
      method: "POST", headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ action: "quote_legs", legs, source_mode: orderLive() ? "live" : "synthetic" }),
    });
  }
  // Brings legs to the price now, except a price you typed. True when a price moved.
  function applyQuotes(legs, q) {
    let moved = false;
    (q && q.legs || []).forEach((x, i) => {
      const l = legs[i];
      if (!l || l.entry_typed || !isNum(x.price) || x.price <= 0) return;
      if (Math.abs(Number(l.entry) - x.price) >= 0.005) { l.entry = x.price; moved = true; }
      if (isNum(x.iv)) l.entry_iv = x.iv;
    });
    return moved;
  }

  async function refreshBasketRisk() {
    const bar = byId("basket-risk-bar");
    ui.basketShown = null;
    if (!ui.basket.length) {
      bar.hidden = true;
      bar.replaceChildren();
      return;
    }
    const mult = (ui.data && ui.data.settings && ui.data.settings.unit_multiple) || 75;
    const rules = ui.basketExitRules || {};
    try {
      const p = await getJson("/data/simlab", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          action: "preview_basket",
          legs: ui.basket,
          unit_multiple: mult,
          sl_multiple: rules.sl_multiple,
          target_fraction: rules.target_fraction,
          source_mode: orderLive() ? "live" : "synthetic",
          // the same holding time, and so the same suggested SL and target, as the order gateway
          holding: orderHold(),
        }),
      });
      if (!ui.basket.length) return;
      bar.hidden = false;
      const slVal = ui.basketSLOverride !== null ? ui.basketSLOverride : p.sl_gd;
      const tgtVal = ui.basketTargetOverride !== null ? ui.basketTargetOverride : p.target_gd;
      ui.basketShown = { sl_gd: slVal, target_gd: tgtVal };
      const slIn = numberInput({ step: 100 }, slVal, (v) => {
        ui.basketSLOverride = v === "" ? null : -Math.abs(v);   // an SL is a loss: 1500 means -1500, as in the gateway
        ui.basketShown = Object.assign({}, ui.basketShown, { sl_gd: ui.basketSLOverride !== null ? ui.basketSLOverride : p.sl_gd });
      });
      const tgtIn = numberInput({ step: 100, min: 1 }, tgtVal, (v) => {
        ui.basketTargetOverride = v === "" ? null : v;
        ui.basketShown = Object.assign({}, ui.basketShown, { target_gd: ui.basketTargetOverride !== null ? ui.basketTargetOverride : p.target_gd });
      });
      const holdSel = document.createElement("select");
      holdSel.title = "Sets the suggested SL and target, as in the order gateway. It does not close the trade by itself.";
      for (const [v, label] of HOLD_CHOICES) {
        const o = document.createElement("option");
        o.value = v; o.textContent = label;
        holdSel.append(o);
      }
      holdSel.value = orderHold();
      holdSel.addEventListener("change", () => {
        setOrderHold(holdSel.value);
        ui.basketSLOverride = null;   // typed for the old holding time
        ui.basketTargetOverride = null;
        refreshBasketRisk();
      });
      const holdLab = document.createElement("label");
      holdLab.append("Holding for ", holdSel);
      const trailChk = document.createElement("input");
      trailChk.type = "checkbox";
      trailChk.checked = ui.basketTrailingSL;
      trailChk.addEventListener("change", () => { ui.basketTrailingSL = trailChk.checked; });
      const slLab = document.createElement("label");
      slLab.append("SL (₹) ", slIn);
      const tgtLab = document.createElement("label");
      tgtLab.append("Target (₹) ", tgtIn);
      const trailLab = document.createElement("label");
      trailLab.append(trailChk, "Auto-trail SL");
      bar.replaceChildren(
        holdLab,
        div("", `Est. margin: ₹${num(p.margin_required)}`),
        div("", `Max profit: ${isNum(p.max_profit) ? "₹" + num(p.max_profit) : "unbounded"}`),
        div("", `Max loss: ${isNum(p.max_loss) ? "₹" + num(p.max_loss) : "unbounded"}`),
        slLab,
        tgtLab,
        trailLab,
      );
    } catch (e) {
      bar.hidden = true;
    }
  }

  function renderBasket() {
    saveUi();
    if (window.deskBasket) window.deskBasket.redraw();
    const table = byId("basket-table");
    const sumEl = byId("basket-summary");
    const execSim = byId("exec-sim");
    const execReal = byId("exec-real");
    const clearBtn = byId("basket-clear");
    table.replaceChildren();
    drawBasketExpiry();
    execSim.disabled = !ui.basket.length;
    clearBtn.disabled = !ui.basket.length;
    refreshRealExecButton();
    if (!ui.basket.length) {
      sumEl.textContent = "Add a strategy above or click any option LTP in the chain below to stage orders.";
      byId("basket-risk-bar").hidden = true;
      return;
    }
    const mult = (ui.data && ui.data.settings && ui.data.settings.unit_multiple) || 75;
    let netCash = 0;
    const hr = table.createTHead().insertRow();
    [["Action", "text"], ["Contract", "text"], ["Lots"], ["Qty"], ["Entry"], ["Est. Cash"], [""]].forEach((h) => addTh(hr, h[0], 0, h[1] || ""));
    const body = table.createTBody();
    ui.basket.forEach((leg, i) => {
      const tr = body.insertRow();
      const isBuy = leg.side === "direct";
      const sideCell = tr.insertCell();
      sideCell.append(button(isBuy ? "BUY" : "SELL", () => {
        leg.side = isBuy ? "inverse" : "direct";
        renderBasket();
      }, isBuy ? "quiet row-btn act-buy" : "quiet row-btn act-sell"));
      addTd(tr, `${expiryLabel(leg.expiry)} · ${num(leg.strike)} ${KINDS[leg.kind] || leg.kind}`, "text");
      const unitsTd = tr.insertCell();
      const uIn = numberInput({ step: 1, min: 1, max: 1000, int: true, aria: "Basket leg lots" }, leg.units, (v) => {
        leg.units = v;
        renderBasket();
      });
      uIn.style.width = "4.5em";
      unitsTd.append(uIn);
      const qty = leg.units * mult;
      addTd(tr, String(qty));
      const entryTd = tr.insertCell();
      const eIn = numberInput({ step: 0.05, min: 0, max: 1e9, aria: "Basket leg entry" }, leg.entry, (v) => {
        leg.entry = v;
        leg.entry_typed = v !== "";   // a price you type stays; an emptied box follows the market again
        renderBasket();
      });
      eIn.style.width = "6em";
      entryTd.append(eIn);
      const cash = (isBuy ? -1 : 1) * leg.entry * qty;
      netCash += cash;
      addTd(tr, signed(cash), cash >= 0 ? "gd-pos" : "gd-neg");
      const rmTd = tr.insertCell();
      rmTd.append(button("×", () => {
        ui.basket.splice(i, 1);
        renderBasket();
      }, "quiet row-btn", "Remove leg"));
    });
    sumEl.textContent = `${ui.basketTitle || "Basket"} · Net ${netCash >= 0 ? "credit" : "debit"} ${num(Math.abs(netCash))} (lot size ${mult}) · SL & Target below default from combined Max Profit / Max Loss.`;
    refreshBasketRisk();
  }

  byId("add-to-basket").addEventListener("click", () => {
    const d = ui.data;
    if (!d) return;
    const s = findStrategy(d, ui.strategy);
    if (!s || s.error || !s.legs) return;
    const rules = ui.edits[ui.strategy] ? ui.edits[ui.strategy].template.exit
      : (ui.strategy === CUSTOM && ui.custom ? ui.custom.exit
      : (defaultTemplate(d, ui.strategy) ? defaultTemplate(d, ui.strategy).exit : null));
    if (!addStrategyLegs(s.legs, s.title, rules)) return;
    byId("basket-card").scrollIntoView({ behavior: "smooth", block: "nearest" });
  });
  byId("basket-clear").addEventListener("click", () => {
    ui.basket = [];
    ui.basketExitRules = null;
    ui.basketSLOverride = null;
    ui.basketTargetOverride = null;
    renderBasket();
  });

  async function simlabCall(payload) {
    try {
      const res = await getJson("/data/simlab", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(payload),
      });
      ui.simlab = res;
      renderSimlab(res);
      return res;
    } catch (err) {
      setNotice("Simulation error: " + err.message);
      throw err;
    }
  }

  // The Simulation page has two books: the index baskets on the F&O side (ui.simlab) and the stock trades on the Stocks
  // side (ui.stockLab). The buttons of the page work on the one of the side you are on; nothing crosses over.
  function onStocks() { return byId("app").dataset.area === "stocks"; }
  function bookNow() { return onStocks() ? ui.stockLab : ui.simlab; }
  function bookCall(payload) { return onStocks() ? stockCall(payload) : simlabCall(payload); }

  // One call to the stock book. The main desk holds it whichever index is picked (the server reads book=stocks).
  async function askStocks(payload) {
    return getJson("/data/simlab?book=stocks", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(Object.assign({ book: "stocks" }, payload)),
    });
  }
  // A read that was on its way while something was changed may hold the book from before it: it is dropped, so the page
  // never goes back to old figures. Of two changes the later one stands.
  let stockActs = 0, stockActsDone = 0, stockActsWaiting = 0;
  async function readStocks(ask) {
    const at = stockActs, busy = stockActsWaiting;
    const res = await ask();
    if (!busy && at === stockActs) ui.stockLab = res;
  }
  async function stockCall(payload) {
    const n = ++stockActs;
    stockActsWaiting += 1;
    try {
      const res = await askStocks(payload).finally(() => { stockActsWaiting -= 1; });
      if (n < stockActsDone) return res;
      stockActsDone = n;
      ui.stockLab = res;
      ui.stockFailed = "";
      renderSimlab(res);
      return res;
    } catch (err) {
      setNotice("Stocks simulator: " + err.message);
      throw err;
    }
  }
  // Stock trades follow their prices every 15 seconds while the page shows; the server watches their stops all the time.
  let stockTickBusy = false;
  async function stockTick() {
    const s = ui.stockLab;
    if (stockTickBusy || document.hidden || ui.mode !== "simlab" || !onStocks()) return;
    if (!s || !(s.has_open || (s.gtts || []).some((g) => g.status === "pending"))) return;
    stockTickBusy = true;
    try {
      await readStocks(() => askStocks({ action: "refresh" }));
      ui.stockFailed = "";
    } catch (err) {
      ui.stockFailed = err.message;
    } finally {
      stockTickBusy = false;
    }
    if (onStocks()) renderSimlab(ui.stockLab, { tick: true });
  }
  setInterval(stockTick, 15000);

  async function loadStockLab() {
    try {
      await readStocks(() => getJson("/data/simlab?book=stocks"));
      if (!ui.stockLab) return;   // the change on its way draws it
      updateSimlabBadge();
      if (ui.mode === "simlab" && onStocks()) {
        renderSimlab(ui.stockLab);
        stockTick();   // what the server last read first, then the prices now
      }
    } catch (err) {
      if (ui.mode === "simlab" && onStocks()) setNotice("Could not load the Stocks simulator: " + err.message);
    }
  }

  // The words of the page that name Nifty say the stock on the Stocks side (data-stk holds the other text).
  function sideTexts() {
    const stk = onStocks();
    byId("simlab-panel").querySelectorAll("[data-stk]").forEach((e) => {
      if (e.dataset.fno === undefined) e.dataset.fno = e.textContent;
      e.textContent = stk ? e.dataset.stk : window.DESK ? window.DESK.text(e.dataset.fno) : e.dataset.fno;
    });
  }
  document.addEventListener("desk-area", () => {
    sideTexts();
    ui.simlabBook = null;
    ui.simlabCurve = "all";
    ui.simlabDragSpot = null;
    byId("xgtt-note").textContent = "";
    updateSimlabBadge();
    if (ui.mode !== "simlab") { if (onStocks() && !ui.stockLab) loadStockLab(); return; }
    delete posBoxEl.dataset.shapes;
    if (bookNow()) renderSimlab(bookNow()); else posBoxEl.replaceChildren(div("note sl-empty", "Loading…"));
    loadSimlab();
  });

  async function loadSimIndices() {
    try {
      ui.simIndices = await getJson("/data/indices?for=simlab");
    } catch (err) {
      ui.simIndices = null;   // no box rather than an error: the phone copy has no server to ask
    }
    if (ui.mode === "simlab") drawIndexStrip(null);
  }
  // Every 5 seconds while the Simulation tab is open (and the page is visible), like the live market's box.
  setInterval(() => { if (ui.mode === "simlab" && !document.hidden && !onStocks()) loadSimIndices(); }, 5000);

  async function loadSimlab() {
    if (onStocks()) { await loadStockLab(); return; }
    loadSimIndices();
    try {
      const res = await getJson(`/data/simlab?source_mode=${encodeURIComponent(ui.simlabPrevMode)}`);
      ui.simlab = res;
      renderSimlab(res);
    } catch (err) {
      setNotice("Could not load simulation: " + err.message);
    }
  }

  // Every order goes through the order gateway (trade.js): the basket's two buttons open it with the basket.
  function basketToGateway() {
    if (!ui.basket.length) return false;
    if (!window.deskTrade) return false;
    // the gateway opens with the SL, target and holding time the basket shows, so the two agree
    window.deskTrade.openGateway({ title: ui.basketTitle || "Basket", legs: ui.basket, source: "basket",
      exitRules: ui.basketExitRules, holding: orderHold(), levels: ui.basketShown });
    return true;
  }

  function clearBasket() {
    ui.basket = [];
    ui.basketExitRules = null;
    ui.basketSLOverride = null;
    ui.basketTargetOverride = null;
    renderBasket();
  }

  // The gateway's legs become the basket (replacing it, or added to it), with its SL and target.
  function loadBasket(legs, title, exitRules, levels, append) {
    addLegsToBasket(legs, title, !append, exitRules);
    if (levels) {
      ui.basketSLOverride = isNum(levels.sl_gd) ? levels.sl_gd : null;
      ui.basketTargetOverride = isNum(levels.target_gd) ? levels.target_gd : null;
      ui.basketTrailingSL = levels.trailing_sl !== false;
    }
    renderBasket();
  }

  byId("basket-gateway").addEventListener("click", () => {
    if (!ui.basket.length) { setNotice("The basket is empty: add a strategy or an option from the chain first."); return; }
    basketToGateway();
  });

  byId("exec-sim").addEventListener("click", async () => {
    if (!ui.basket.length) return;
    if (basketToGateway()) return;
    const btn = byId("exec-sim");
    btn.disabled = true;
    try {
      const mult = (ui.data && ui.data.settings && ui.data.settings.unit_multiple) || 75;
      const sourceMode = ui.mode === "live" ? "live" : "synthetic";
      const rules = ui.basketExitRules || {};
      const done = await simlabCall({
        action: "execute",
        holding: ui.holding,
        title: ui.basketTitle || "Basket",
        legs: ui.basket,
        source_mode: sourceMode,
        unit_multiple: mult,
        live_mode: sourceMode === "live",
        sl_gd: ui.basketSLOverride,
        target_gd: ui.basketTargetOverride,
        sl_multiple: rules.sl_multiple,
        target_fraction: rules.target_fraction,
        trailing_sl: ui.basketTrailingSL,
      });
      ui.basket = [];
      ui.basketExitRules = null;
      ui.basketSLOverride = null;
      ui.basketTargetOverride = null;
      renderBasket();
      setMode("simlab");
    } catch (err) {
      setNotice("Could not execute in simulation: " + err.message);
    } finally {
      btn.disabled = !ui.basket.length;
    }
  });

  // The left menu's count: the baskets open now (closed and archived baskets are not counted).
  function updateSimlabBadge() {
    const badge = byId("simlab-tab-badge");
    const s = bookNow();
    const n = s && s.archive && isNum(s.archive.open_count) ? s.archive.open_count
      : s && s.positions ? s.positions.filter((p) => p.status === "open" || (p.legs || []).some((l) => l.status === "open")).length : 0;
    badge.textContent = String(n);
    badge.hidden = n === 0;
  }

  const SIMLAB_SCROLL_QUIET_MS = 1200;
  // SL and target typed into a basket but not applied yet, by trade: a redraw keeps them in the boxes.
  const simLevelDraft = {};
  let simlabScrollAt = 0;
  let simlabScrollTimer = null;
  let simlabPointerDown = false;
  let simlabDeferred = null;
  const posBoxEl = byId("simlab-positions");
  // scroll does not bubble: listen in the capture phase for any leg table scrolled sideways
  posBoxEl.addEventListener("scroll", (e) => {
    if (e.target.classList && e.target.classList.contains("table-wrap")) simlabScrollAt = Date.now();
  }, { capture: true, passive: true });
  // A live tick never rebuilds a basket under a pressed button: the press finishes first, then the tick draws.
  posBoxEl.addEventListener("pointerdown", () => { simlabPointerDown = true; });
  // (a finger that scrolls the page from a card ends with pointercancel)
  for (const type of ["pointerup", "pointercancel"]) window.addEventListener(type, () => {
    if (!simlabPointerDown) return;
    simlabPointerDown = false;
    setTimeout(() => {
      if (simlabDeferred && ui.mode === "simlab") { const s = simlabDeferred; simlabDeferred = null; renderSimlab(s, { tick: true }); }
    }, 0);
  });

  const simIsOpen = (p) => p.legs.some((l) => l.status === "open");
  const fmtInr = (val) => `${val >= 0 ? "+" : "−"}₹${num(Math.abs(val), 2)}`;

  // Which tab a basket belongs to: open now, closed today, or the archive (closed on an earlier day).
  function simBuckets(s) {
    const open = [], closed = [], archive = [];
    for (const p of s.positions || []) {
      if (p.archived) archive.push(p);
      else if (simIsOpen(p)) open.push(p);
      else closed.push(p);
    }
    return { open, closed, archive };
  }

  function renderSimlab(s, opts) {
    if (!s) return;
    const stk = s.book === "stocks";
    updateSimlabBadge();
    if (!stk && window.deskTrade && window.deskTrade.renderOutrights && !(opts && opts.tick)) window.deskTrade.renderOutrights(s.outrights);
    if (stk !== onStocks()) return;   // an answer for the other side's book
    if (opts && opts.tick && simlabPointerDown) { simlabDeferred = s; return; }
    const isLive = !!s.live_mode;
    byId("simlab-price-mode").querySelectorAll("[data-price]").forEach((b) => {
      b.setAttribute("aria-selected", String((b.dataset.price === "live") === isLive));
    });
    byId("simlab-auto-exit").checked = s.auto_exit_on_levels !== false;
    if (ui.mode === "simlab") {
      byId("stamp").textContent = stk ? `Stocks simulator · ${isLive ? "live prices" : "what-if"}` : isLive
        ? `Simulator · live market · ${IXL} ${num(s.sim_spot, 2)}`
        : `Simulator · what-if from ${IXL} ${num(s.base_spot, 2)}`;
    }
    byId("simlab-source-badge").textContent = stk
      ? (!isLive ? "What-if on the last prices" : s.last_live_ts ? `Live · ${s.last_live_ts.slice(11, 19)}` : "No live price yet")
      : isLive
      ? `Live · ${s.last_live_ts ? s.last_live_ts.slice(11, 19) : stamp(s.base_ts)}`
      : `What-if from ${s.source_mode} (${stamp(s.base_ts)})`;
    byId("simlab-seed-note").textContent = (stk
      ? (isLive ? "Practice trades on stocks and their options. Each follows its own price."
        : "What-if: move every stock, their options' IV or the days below to see the P and L. Stops, targets and GTTs still wait for real prices.")
        + (ui.stockFailed ? ` Prices could not be read again: ${ui.stockFailed}.` : "")
      : isLive
      ? `Live market: prices follow real-time ticks and SLs trail by themselves.`
      : `What-if: move ${IXL}, VIX or days forward below to see the P and L. It starts at ${IXL} ${num(s.base_spot, 2)}, VIX ${num(s.base_vix, 2)}, lot size ${s.unit_multiple}.`)
      + " No day rules: no loss limit, no profit stop, no limit on trades.";

    // the what-if controls only show in what-if mode
    byId("simlab-whatif").hidden = isLive || stk;
    byId("stk-whatif").hidden = isLive || !stk;
    if (stk && !isLive) {
      const put = (id, v) => { const e = byId(id); if (document.activeElement !== e) e.value = String(v || 0); };
      put("stk-move", s.move_pct);
      put("stk-move-range", s.move_pct);
      put("stk-iv", s.iv_points);
      byId("stk-days").max = String(Math.max(1, Math.ceil(s.max_days_forward || 10)));
      put("stk-days", s.days_forward);
      byId("stk-days-label").textContent = num(s.days_forward, 2);
      byId("stk-reset").disabled = !s.move_pct && !s.iv_points && !s.days_forward;
    }
    byId("simlab-spot-label").textContent = `Simulated ${IXL} spot`;
    if (!isLive && !stk) {
      const spotMin = Math.max(100, Math.round(s.base_spot * 0.9 / 50) * 50);
      const spotMax = Math.round(s.base_spot * 1.1 / 50) * 50;
      const spotRange = byId("simlab-spot-range");
      spotRange.min = String(Math.min(spotMin, Math.floor(s.sim_spot / 50) * 50));
      spotRange.max = String(Math.max(spotMax, Math.ceil(s.sim_spot / 50) * 50));
      if (document.activeElement !== spotRange) spotRange.value = String(Math.round(s.sim_spot));
      const spotNum = byId("simlab-spot-num");
      if (document.activeElement !== spotNum) spotNum.value = String(Number(s.sim_spot.toFixed(2)));
      const vixNum = byId("simlab-vix-num");
      if (document.activeElement !== vixNum) vixNum.value = String(Number(s.sim_vix.toFixed(2)));
      const daysRange = byId("simlab-days-range");
      daysRange.max = String(s.max_days_forward || 10);
      if (document.activeElement !== daysRange) daysRange.value = String(s.days_forward || 0);
      byId("simlab-days-label").textContent = num(s.days_forward, 2);
      byId("simlab-reset-market").disabled = s.sim_spot === s.base_spot && s.sim_vix === s.base_vix && !s.days_forward;
    }

    // Tabs: open, closed today, archive. Counts are each tab's own; nothing archived is counted with the rest.
    const arc = s.archive || null;
    const bk = simBuckets(s);
    let book = ["open", "closed", "archive"].includes(ui.simlabBook) ? ui.simlabBook : null;
    if (!book) book = bk.open.length || !bk.closed.length ? "open" : "closed";
    const tabs = byId("simlab-book-tabs");
    tabs.querySelectorAll("[data-book]").forEach((b) => b.setAttribute("aria-selected", String(b.dataset.book === book)));
    tabs.querySelectorAll("[data-count]").forEach((c) => { c.textContent = String(bk[c.dataset.count].length); });
    byId("simlab-toolbar").querySelectorAll("[data-for-book]").forEach((b) => {
      b.hidden = !b.dataset.forBook.split(" ").includes(book);
    });
    byId("simlab-exit-all").disabled = !bk.open.length;
    byId("simlab-undo").disabled = !s.can_undo;
    byId("simlab-undo-all").disabled = !bk.closed.length || !s.has_exited;
    byId("simlab-clear").disabled = !(bk.open.length + bk.closed.length) && !(s.gtts || []).some((g) => g.status === "pending");
    byId("simlab-clear-archive").disabled = !bk.archive.length;
    byId("simlab-book-note").textContent = book === "open"
      ? "Baskets open now. Exit a whole basket or one leg, change its SL and target, or add a GTT exit."
      : book === "closed" ? "Baskets closed today. Undo brings an exit back; tomorrow they move to the Archive."
      : "Baskets closed on earlier days. Clear current baskets never touches these.";
    renderArchivePanel(arc, bk.archive, book);

    // The P and L is today's book: open baskets and those closed today. The archive keeps its own total.
    const act = arc ? { total: arc.active_total_pnl, open: arc.active_open_pnl, realized: arc.active_realized_pnl }
      : { total: s.total_pnl, open: s.open_pnl, realized: s.realized_pnl };
    const current = bk.open.concat(bk.closed);
    const hero = byId("simlab-pnl-hero");
    if (!current.length) {
      hero.hidden = true;
      hero.replaceChildren();
    } else {
      hero.hidden = false;
      hero.className = "pnl-hero " + (act.total >= 0 ? "profit" : "loss");
      const entryNotional = current.reduce((acc, p) => acc + p.legs.reduce((a, l) => a + Math.abs(l.entry * l.qty), 0), 0);
      const retPct = entryNotional > 0 ? (act.total / entryNotional) * 100 : 0;
      const mainDiv = div("pnl-hero-main");
      mainDiv.append(div("pnl-hero-label", "Today's P and L"), div("pnl-hero-val", `${fmtInr(act.total)} (${signed(retPct, 2)}%)`));
      const subDiv = div("pnl-hero-sub");
      const mkItem = (lbl, val, cls) => {
        const it = div("pnl-hero-item");
        const b = document.createElement("b");
        b.textContent = val;
        if (cls) b.className = cls;
        it.append(Object.assign(document.createElement("span"), { textContent: lbl }), b);
        return it;
      };
      const roiTxt = s.margin_required > 0 ? ` (${signed((act.total / s.margin_required) * 100, 2)}%)` : "";
      subDiv.append(
        mkItem("Open", fmtInr(act.open), act.open >= 0 ? "gd-pos" : "gd-neg"),
        mkItem("Booked today", fmtInr(act.realized), act.realized >= 0 ? "gd-pos" : "gd-neg"),
        mkItem("Est. margin", `₹${num(s.margin_required)}${roiTxt}`),
        mkItem("Baskets", `${bk.open.length} open · ${bk.closed.length} closed today`),
      );
      hero.replaceChildren(mainDiv, subDiv);
    }
    const g = s.net_greeks || {};
    if (stk) {
      const names = [...new Set(bk.open.map((p) => p.underlying))];
      byId("simlab-tiles").replaceChildren(
        isLive ? tile("Stocks held", String(names.length), names.slice(0, 3).join(", ") + (names.length > 3 ? ` and ${names.length - 3} more` : ""))
          : tile("Stocks moved by", `${signed(s.move_pct, 1)}%`, `IV ${signed(s.iv_points, 0)} points, ${num(s.days_forward, 1)} days on`),
        tile("If every stock rises 1%", fmtInr(g.one_percent || 0), "Your open trades together, now"),
        tile("Theta a day", signed(g.theta), `Vega ${signed(g.vega)}`),
      );
    } else byId("simlab-tiles").replaceChildren(
      tile(isLive ? `Live ${IXL}` : `Simulated ${IXL}`, num(s.sim_spot, 2), isLive ? `VIX ${num(s.sim_vix, 2)}` : `${signed(s.spot_change, 2)} pts (${signed(s.spot_change_pct, 2)}%) from ${num(s.base_spot, 2)}`),
      tile("Net delta", signed(g.delta, 1), `Gamma ${num(g.gamma, 4)}`),
      tile("Theta a day", signed(g.theta), `Vega ${signed(g.vega)}`),
    );

    const posBox = posBoxEl;
    // Not redrawn while you type a basket's SL or target: a redraw in between lost the press of Save.
    const ae = document.activeElement;
    const editingLevel = ae && posBox.contains(ae) && ae.tagName === "INPUT";
    // A live tick while a leg table is being scrolled sideways waits until the scrolling stops.
    const scrolling = opts && opts.tick && Date.now() - simlabScrollAt < SIMLAB_SCROLL_QUIET_MS;
    if (scrolling) {
      clearTimeout(simlabScrollTimer);
      simlabScrollTimer = setTimeout(() => { if (ui.mode === "simlab" && bookNow()) renderSimlab(bookNow(), { tick: true }); },
        SIMLAB_SCROLL_QUIET_MS);
    }
    if (!scrolling) drawBaskets(s, book, bk, isLive, editingLevel);
    renderGttSection(s);
    renderExitGtts(s);
    drawCurvePick(s);
    drawSimlabChart(s);
  }

  // What makes a basket card change shape. With the same shape a tick only updates the numbers in place, so the
  // card's buttons stay the same buttons and a press always lands.
  function basketShape(p, isLive) {
    return [p.trade_id, p.archived, isLive, p.trailing_sl, p.auto_exit_armed, p.level_status, p.legs.map((l) => l.leg_id + l.status + (l.price_source || "")).join(",")].join("|");
  }

  function drawBaskets(s, book, bk, isLive, editingLevel) {
    const posBox = posBoxEl;
    const shown = bk[book];
    const shapes = shown.map((p) => basketShape(p, isLive)).join("/") + (ui.stockFresh || "");
    const sameShape = posBox.dataset.book === book && posBox.dataset.shapes === shapes && shown.length;
    if (sameShape || (editingLevel && shown.length)) {
      for (const p of shown) {
        const card = byId("simlab-pos-" + p.trade_id);
        if (card) updateBasketCard(card, p, s);
      }
      posBox.querySelectorAll("details[data-picks]").forEach((d) => pickFoldText(d, shown, s));
      return;
    }
    const scrollKept = {};   // each basket's leg table keeps its sideways scroll across the rebuild
    posBox.querySelectorAll(".table-wrap[data-trade]").forEach((w) => { scrollKept[w.dataset.trade] = w.scrollLeft; });
    posBox.replaceChildren();
    posBox.dataset.book = book;
    posBox.dataset.shapes = shapes;
    if (!shown.length) {
      const empty = book === "open"
        ? (s.positions || []).length ? "No open baskets." : s.book === "stocks" ? "No stock trades yet. Press B or S on the option chain, Trade on a pick, or search a stock at the top." : "No baskets yet. Build a strategy or click an option price, add it to the order basket and press Execute in Simulation."
        : book === "closed" ? "Nothing closed today." : "Nothing archived yet. Baskets you close move here the next day.";
      posBox.append(div("note sl-empty", empty));
      return;
    }
    // The daily picks open many trades by themselves: each list folds into one row with its count and result, so that
    // your own trades stay in sight.
    const folds = {};
    for (const p of shown) {
      const card = basketCard(p, isLive, s), k = pickListOf(p);
      if (k && !folds[k]) folds[k] = pickFold(k);
      if (k && ui.stockFresh === p.trade_id) folds[k].open = true;
      (k ? folds[k].lastChild : posBox).append(card);
      const wrap = card.querySelector(".table-wrap[data-trade]");
      if (wrap && scrollKept[p.trade_id]) wrap.scrollLeft = scrollKept[p.trade_id];
    }
    for (const [k] of PICK_LISTS) if (folds[k]) { posBox.append(folds[k]); pickFoldText(folds[k], shown, s); }
  }

  // The two lists of daily picks, by how their trades are titled.
  const PICK_LISTS = [["rule", "Picker · ", "Today's rule"], ["learned", "Learned picker · ", "Learned ranking"]];
  const pickFoldOpen = {};
  function pickListOf(p) {
    const l = p.underlying === undefined ? null : PICK_LISTS.find((x) => String(p.title || "").startsWith(x[1]));
    return l ? l[0] : "";
  }
  function pickFold(k) {
    const d = document.createElement("details");
    d.className = "fold-line sl-picks";
    d.dataset.picks = k;
    d.open = !!pickFoldOpen[k];
    d.addEventListener("toggle", () => { pickFoldOpen[k] = d.open; });
    const sum = document.createElement("summary");
    const text = div("sl-picks-text");
    text.append(Object.assign(document.createElement("b"), { textContent: PICK_LISTS.find((x) => x[0] === k)[2] }), div("note"));
    sum.append(text, div("pnl-pill"));
    d.append(sum, div("sl-picks-list"));
    return d;
  }
  // How many trades a list has here, how many lose, what they come to, and how many hold the same option as the other list's.
  function pickFoldText(d, shown, s) {
    const k = d.dataset.picks, mine = shown.filter((p) => pickListOf(p) === k);
    const what = (p) => p.legs.map((l) => [p.underlying, l.expiry, l.name, l.action].join(" ")).join("/");
    const other = new Set(shown.filter((p) => pickListOf(p) && pickListOf(p) !== k).map(what));
    const same = mine.filter((p) => other.has(what(p))).length, lose = mine.filter((p) => p.total_pnl < 0).length;
    const pnl = mine.reduce((t, p) => t + (p.total_pnl || 0), 0);
    const waits = new Set((s.exit_gtts || []).filter((g) => g.status === "pending").map((g) => g.trade_id));
    const bare = mine.filter((p) => simIsOpen(p) && !isNum(p.sl_gd) && !waits.has(p.trade_id)).length;
    d.querySelector("summary .note").textContent = [`${mine.length} daily pick${mine.length === 1 ? "" : "s"}, one lot each`, `${lose} at a loss`, same ? `${same} also in the other list` : "", bare ? `${bare} with no stop` : ""].filter(Boolean).join(" · ");
    const pill = d.querySelector("summary .pnl-pill");
    pill.textContent = fmtInr(pnl);
    pill.className = "pnl-pill " + (pnl >= 0 ? "pos" : "neg");
  }

  // How sure a stock leg's price is: read now, simulated, typed in, or too old to trust (its stop waits).
  function legFresh(l) {
    const s = ui.stockLab || {};
    const at = l.last_ts ? l.last_ts.slice(11, 19) : "";
    if (!s.live_mode) return "What-if price";
    if (l.price_source === "sim") return `Simulated price, ${at}`;
    if (l.price_source !== "live") return `Price typed at ${at}`;
    if (!s.market_open && !s.prices_open) return `Last price, ${at}`;
    return (Date.parse(s.now) - Date.parse(l.last_ts)) / 1000 > 60 ? `Old price, from ${at}` : `Live price, ${at}`;
  }
  const rsPx = (v) => `₹${num(v, 2)}`;

  function basketInfo(p) {
    const some = p.legs.some((l) => l.status === "exited") && simIsOpen(p) ? " as opened" : "";   // the payoff panel has what is left
    if (p.underlying !== undefined) {
      const l = p.legs.find((x) => x.status === "open");
      const levels = l && p.legs.length === 1 ? [isNum(l.sl_price) ? `Stop at ${rsPx(l.sl_price)}` : "", isNum(l.target_price) ? `Target at ${rsPx(l.target_price)}` : ""] : [];
      return [p.archived && p.archived_on ? `Closed ${p.archived_on}` : "", `Opened ${stamp(p.opened_at)}`, isNum(p.spot_at_entry) ? `Entry ${p.underlying} ${num(p.spot_at_entry, 2)}` : p.underlying,
        l && isNum(p.spot) ? `now ${num(p.spot, 2)}` : "", `Margin ₹${num(p.margin_required)}`, `Max profit${some} ${isNum(p.max_profit) ? "₹" + num(p.max_profit) : "unbounded"}`,
        `Max loss${some} ${isNum(p.max_loss) ? "₹" + num(p.max_loss) : "unbounded"}`, ...levels, l ? legFresh(l) : ""].filter(Boolean).join(" · ");
    }
    return (p.archived && p.archived_on ? `Closed ${p.archived_on} · ` : "")
      + `Opened ${stamp(p.opened_at)} · Entry ${IXL} ${num(p.spot_at_entry, 2)} · Margin ₹${num(p.margin_required)} · `
      + `Max profit${some} ${isNum(p.max_profit) ? "₹" + num(p.max_profit) : "unbounded"} · Max loss${some} ${isNum(p.max_loss) ? "₹" + num(p.max_loss) : "unbounded"}`;
  }

  function levelTag(p) {
    if (p.auto_exit_armed === false) return ["simlab-level-tag", `Auto-exit paused: ${p.sl_note || "save the SL and target to turn it back on"}`];
    if (p.level_status === "sl_hit") return ["simlab-level-tag hit-sl", `SL hit ${p.sl_note ? "(" + p.sl_note + ")" : ""}`];
    if (p.level_status === "target_hit") return ["simlab-level-tag hit-target", `Target hit ${p.sl_note ? "(" + p.sl_note + ")" : ""}`];
    return ["simlab-level-tag", p.sl_note ? `SL: ${p.sl_note}` : ""];
  }

  // What the basket's payoff panel (payoff.js) needs: its own curve, and the price it stands at now.
  function payoffOf(p, s) {
    const c = (s.position_curves || {})[p.trade_id], stk = p.underlying !== undefined;
    if (!c) return { note: stk ? "The payoff shows once this stock's own price has come in." : "" };
    const now = Date.parse(stk ? s.now : s.day_from || s.base_ts), ahead = (s.days_forward || 0) * 86400000;
    return { start: now + ahead, now_ms: now, label: stk ? c.underlying : IXL, spot: stk ? c.at : s.sim_spot, xs: stk ? c.prices : (s.curve || {}).prices, now: c.now, exp: c.at_expiry,
      legs: p.legs, pnl: p.total_pnl, max: p.max_profit, min: p.max_loss };
  }

  function basketCard(p, isLive, s) {
    const open = simIsOpen(p);
    const anyExited = p.legs.some((l) => l.status === "exited");
    const stk = p.underlying !== undefined;
    const card = div("simlab-pos " + (p.total_pnl >= 0 ? "pos-profit" : "pos-loss") + (p.archived ? " pos-archived" : "") + (stk && ui.stockFresh === p.trade_id ? " fresh" : ""));
    card.id = "simlab-pos-" + p.trade_id;
    const head = div("simlab-pos-head");
    const title = div("simlab-pos-title");
    const name = div("sl-name");
    name.append(Object.assign(document.createElement("span"), { className: "sl-id", textContent: p.trade_id }),
      Object.assign(document.createElement("b"), { textContent: p.title }));
    const pill = div("pnl-pill " + (p.total_pnl >= 0 ? "pos" : "neg"), fmtInr(p.total_pnl));
    pill.dataset.f = "pnl";
    const st = div("sl-status " + (open ? "is-open" : "is-closed"), open ? (anyExited ? "Part open" : "Open") : "Closed");
    title.append(name, st, pill);
    const actions = div("simlab-pos-actions");
    const act = (text, a, cls, title) => {
      const b = button(text, () => {}, cls || "quiet row-btn", title);
      b.dataset.act = a;
      b.dataset.trade = p.trade_id;
      return b;
    };
    if (open) {
      actions.append(act("Exit basket", "exit_position"), act("GTT exit", "gtt_exit"));
    }
    if (anyExited && !p.archived) actions.append(act(open ? "Reopen exited legs" : "Reopen basket", "reopen_position"));
    actions.append(act("Remove", "remove_position", "quiet row-btn danger", `Remove ${p.trade_id}`));
    head.append(title, actions);
    const info = div("muted sl-info", basketInfo(p));
    info.dataset.f = "info";
    card.append(head, info);

    if (open) {
      const levelsBar = div("simlab-levels");
      const draft = simLevelDraft[p.trade_id] || {};
      const none = stk ? "none" : "";
      const slIn = numberInput({ step: 100, placeholder: none, aria: `${p.trade_id} SL` }, draft.sl !== undefined ? draft.sl : isNum(p.sl_gd) || !stk ? p.sl_gd : "",
        (v) => { (simLevelDraft[p.trade_id] = simLevelDraft[p.trade_id] || {}).sl = v; });
      slIn.dataset.f = "sl";
      slIn.disabled = GUEST;
      const tgtIn = numberInput({ step: 100, min: 1, placeholder: none, aria: `${p.trade_id} target` }, draft.tgt !== undefined ? draft.tgt : isNum(p.target_gd) || !stk ? p.target_gd : "",
        (v) => { (simLevelDraft[p.trade_id] = simLevelDraft[p.trade_id] || {}).tgt = v; });
      tgtIn.dataset.f = "tgt";
      tgtIn.disabled = GUEST;
      const trailChk = document.createElement("input");
      trailChk.type = "checkbox";
      trailChk.checked = !!p.trailing_sl;
      trailChk.dataset.act = "trail";
      trailChk.dataset.trade = p.trade_id;
      const slLab = document.createElement("label");
      slLab.append("SL (P and L ₹) ", slIn);
      const tgtLab = document.createElement("label");
      tgtLab.append("Target ₹ ", tgtIn);
      const trailLab = document.createElement("label");
      trailLab.append(trailChk, " Trail SL");
      const [cls, text] = levelTag(p);
      const tag = div(cls, text);
      tag.dataset.f = "tag";
      levelsBar.append(slLab, tgtLab, trailLab, act("Save SL / target", "save_levels"), tag);
      card.append(levelsBar);
    }

    const wrap = div("table-wrap");
    const tbl = document.createElement("table");
    tbl.className = "num";
    const hr = tbl.createTHead().insertRow();
    [["Action", "text"], ["Contract", "text"], ["Lots (Qty)"], ["Entry"], [p.archived || !open ? "Exit" : isLive ? "Live" : "Sim price"], ["IV %"], ["P and L"], ["Status", "text"], ["", "text"]]
      .forEach((h) => addTh(hr, h[0], 0, h[1] || ""));
    const tb = tbl.createTBody();
    for (const l of p.legs) {
      const tr = tb.insertRow();
      tr.dataset.leg = l.leg_id;
      if (l.status === "exited") tr.className = "leg-exited";
      addTd(tr, l.action, l.action === "BUY" ? "text act-buy" : "text act-sell");
      addTd(tr, stk ? [l.expiry, p.legs.some((x) => x.underlying !== l.underlying) ? l.underlying : "", l.name].filter(Boolean).join(" · ") : `${l.expiry} · ${num(l.strike)} ${l.option_type}`, "text");
      addTd(tr, isNum(l.units) || !stk ? `${num(l.units, l.units % 1 ? 2 : 0)} (${num(l.qty)})` : num(l.qty));
      addTd(tr, num(l.entry, 2));
      const mark = addTd(tr, num(l.status === "open" ? l.mark : l.exit_price, 2));
      mark.dataset.f = "mark";
      if (stk && isLive && l.status === "open" && l.price_source === "manual" && !GUEST) {
        // no live price for it: type the one you see elsewhere
        const inp = document.createElement("input");
        Object.assign(inp, { type: "number", step: "0.05", min: "0.05", className: "typed-px", value: String(l.mark) });
        inp.setAttribute("aria-label", `Price of ${p.title} now`);
        Object.assign(inp.dataset, { act: "set_price", trade: p.trade_id, leg: l.leg_id });
        mark.replaceChildren(inp);
      }
      addTd(tr, ivPct(l.iv)).dataset.f = "iv";
      addTd(tr, signed(l.pnl), l.pnl >= 0 ? "gd-pos" : "gd-neg").dataset.f = "lpnl";
      addTd(tr, l.status === "open" ? "Open" : stk ? `${{ stop: "Stop", target: "Target", gtt: "GTT exit" }[l.exit_reason] || "Exited"}${isNum(l.exit_spot) ? ` (${l.underlying} ${num(l.exit_spot, 2)})` : ""}` : `Exited (${IXL} ${num(l.exit_spot, 0)})`, l.status === "open" ? "text status-open" : "text");
      const btnTd = tr.insertCell();
      if (p.archived) continue;
      if (l.status === "open") {
        if (p.legs.length > 1) {
          const b = act("Exit leg", "exit_leg");
          b.dataset.leg = l.leg_id;
          btnTd.append(b);
        }
      } else {
        const b = act("Undo exit", "reopen_leg");
        b.dataset.leg = l.leg_id;
        btnTd.append(b);
      }
    }
    wrap.append(tbl);
    wrap.dataset.trade = p.trade_id;
    card.append(wrap);
    if (open && window.deskPayoff) {
      const pay = window.deskPayoff.make(`${stk ? p.underlying : IXL}|${p.trade_id}`);
      card.append(pay);
      window.deskPayoff.update(pay, payoffOf(p, s));
    }
    return card;
  }

  // A tick on a card of the same shape: the numbers change, the buttons stay.
  function updateBasketCard(card, p, s) {
    const pay = card.querySelector(".sl-pay");
    if (pay) window.deskPayoff.update(pay, payoffOf(p, s));
    card.classList.toggle("pos-profit", p.total_pnl >= 0);
    card.classList.toggle("pos-loss", p.total_pnl < 0);
    const set = (f, text, cls) => {
      const el = card.querySelector(`[data-f="${f}"]`);
      if (!el) return;
      el.textContent = text;
      if (cls !== undefined) el.className = cls;
    };
    set("pnl", fmtInr(p.total_pnl), "pnl-pill " + (p.total_pnl >= 0 ? "pos" : "neg"));
    set("info", basketInfo(p));
    const [cls, text] = levelTag(p);
    set("tag", text, cls);
    const draft = simLevelDraft[p.trade_id] || {};
    for (const [f, val, key] of [["sl", p.sl_gd, "sl"], ["tgt", p.target_gd, "tgt"]]) {
      const inp = card.querySelector(`input[data-f="${f}"]`);
      if (inp && document.activeElement !== inp && draft[key] === undefined && (isNum(val) || p.underlying !== undefined)) inp.value = isNum(val) ? String(Math.round(val * 100) / 100) : "";
    }
    for (const l of p.legs) {
      const tr = card.querySelector(`tr[data-leg="${l.leg_id}"]`);
      if (!tr) continue;
      const cell = (f) => tr.querySelector(`[data-f="${f}"]`);
      const typed = cell("mark") && cell("mark").querySelector("input");
      if (typed) { if (document.activeElement !== typed) typed.value = String(l.mark); }
      else if (cell("mark")) cell("mark").textContent = num(l.status === "open" ? l.mark : l.exit_price, 2);
      if (cell("iv")) cell("iv").textContent = ivPct(l.iv);
      const lp = cell("lpnl");
      if (lp) { lp.textContent = signed(l.pnl); lp.className = l.pnl >= 0 ? "gd-pos" : "gd-neg"; }
    }
  }

  // Every button and box on a basket card answers here, by what it is for and whose it is, so a card redrawn by a
  // tick never leaves a press without an answer.
  async function basketAction(el) {
    const tid = el.dataset.trade;
    const p = ((bookNow() && bookNow().positions) || []).find((x) => x.trade_id === tid);
    const a = el.dataset.act;
    try {
      if (a === "exit_position") await bookCall({ action: "exit_position", trade_id: tid });
      else if (a === "exit_leg") await bookCall({ action: "exit_leg", trade_id: tid, leg_id: el.dataset.leg });
      else if (a === "reopen_leg") await bookCall({ action: "reopen_leg", trade_id: tid, leg_id: el.dataset.leg });
      else if (a === "reopen_position") await bookCall({ action: "reopen_position", trade_id: tid });
      else if (a === "gtt_exit") prefillExitGtt(tid);
      else if (a === "trail") await bookCall({ action: "set_levels", trade_id: tid, trailing_sl: el.checked });
      else if (a === "set_price") { el.blur(); await bookCall({ action: "set_price", trade_id: tid, leg_id: el.dataset.leg, price: Number(el.value) }); }
      else if (a === "remove_position") {
        if (!p) return;
        const ask = simIsOpen(p)
          ? `Remove ${p.trade_id} (${p.title})? It is still open: it is deleted without an exit, its P and L is not kept, and Undo cannot bring it back.`
          : `Remove ${p.trade_id} (${p.title}) from the list? Undo cannot bring it back.`;
        if (window.confirm(ask)) await bookCall({ action: "remove_position", trade_id: tid });
      } else if (a === "save_levels") {
        const card = el.closest(".simlab-pos");
        const slIn = card.querySelector('input[data-f="sl"]');
        const tgtIn = card.querySelector('input[data-f="tgt"]');
        const trail = card.querySelector('input[data-act="trail"]');
        if (onStocks()) {
          // an empty box takes that level off; a stop typed as 1500 is a loss of 1500 unless the trade is already above it
          const read = (inp) => (inp.value.trim() === "" ? "" : Number(inp.value));
          let [sl, tgt] = [read(slIn), read(tgtIn)];
          if (sl !== "" && sl > 0 && sl >= (p ? p.total_pnl : 0)) sl = -sl;
          if (document.activeElement) document.activeElement.blur();
          await bookCall({ action: "set_levels", trade_id: tid, sl_gd: sl, target_gd: tgt, trailing_sl: !!(trail && trail.checked) });
          delete simLevelDraft[tid];
          setNotice(`${tid}: ${sl === "" ? "no SL" : `SL ${signed(sl)}`}, ${tgt === "" ? "no target" : `target ${signed(tgt)}`}.`);
          return;
        }
        let sl = Number(slIn.value);
        const tgt = Number(tgtIn.value);
        if (slIn.value.trim() === "" || !Number.isFinite(sl)) { setNotice("Type the SL first: the basket's P and L at which it closes, e.g. -1500."); return; }
        if (tgtIn.value.trim() === "" || !Number.isFinite(tgt)) { setNotice("Type the target first: the basket's P and L at which it closes, e.g. 3000."); return; }
        // The SL is the basket's P and L: a loss is negative. A positive SL above the P and L now would close it at once.
        if (p && sl > 0 && sl > (p.total_pnl || 0)) {
          const ok = window.confirm(`An SL of +${num(sl)} is above this basket's P and L now (${signed(p.total_pnl)}), so it would close at once.\n\nOK: use −${num(sl)} (close at a loss of ${num(sl)}).\nCancel: change nothing.`);
          if (!ok) return;
          sl = -sl;
        }
        if (document.activeElement) document.activeElement.blur();
        await bookCall({ action: "set_levels", trade_id: tid, sl_gd: sl, target_gd: tgt, trailing_sl: !!(trail && trail.checked) });
        delete simLevelDraft[tid];
        setNotice(`${tid}: SL ${signed(sl)}, target ${signed(tgt)}.` + (trail && trail.checked ? " The SL trails up as the basket gains." : ""));
      }
    } catch (e) { /* the call showed the error */ }
  }
  posBoxEl.addEventListener("click", (e) => {
    const el = e.target.closest("button[data-act]");
    if (el && posBoxEl.contains(el) && !el.disabled) basketAction(el);
  });
  posBoxEl.addEventListener("change", (e) => {
    const el = e.target.closest('input[data-act="trail"], input[data-act="set_price"]');
    if (el) { el.blur(); basketAction(el); }
  });
  posBoxEl.addEventListener("keydown", (e) => {
    // Enter in an SL or target box saves both
    if (e.key !== "Enter" || !e.target.matches('input[data-f="sl"], input[data-f="tgt"]')) return;
    const save = e.target.closest(".simlab-pos").querySelector('button[data-act="save_levels"]');
    if (save) basketAction(save);
  });

  byId("simlab-book-tabs").addEventListener("click", (e) => {
    const b = e.target.closest("[data-book]");
    if (!b) return;
    ui.simlabBook = b.dataset.book;
    if (bookNow()) renderSimlab(bookNow());
  });

  function renderArchivePanel(arc, archivedPos, book) {
    const box = byId("simlab-archive-panel");
    box.hidden = book !== "archive" || !archivedPos.length;
    if (box.hidden) return;
    box.replaceChildren();
    const total = arc ? arc.realized_pnl : archivedPos.reduce((a, p) => a + (p.total_pnl || 0), 0);
    const head = div("archive-head");
    const big = div("archive-total " + (total >= 0 ? "gd-pos" : "gd-neg"), fmtInr(total));
    head.append(div("muted", `Archive P and L · ${archivedPos.length} basket${archivedPos.length === 1 ? "" : "s"} from earlier days`), big);
    box.append(head);
    const days = (arc && arc.days) || [];
    if (days.length) {
      const wrap = div("table-wrap");
      const t = document.createElement("table");
      t.className = "num";
      const hr = t.createTHead().insertRow();
      [["Day", "text"], ["Baskets"], ["P and L"]].forEach((h) => addTh(hr, h[0], 0, h[1] || ""));
      const tb = t.createTBody();
      for (const d of days) {
        const tr = tb.insertRow();
        addTd(tr, d.date, "text");
        addTd(tr, String(d.count));
        addTd(tr, signed(d.pnl), d.pnl >= 0 ? "gd-pos" : "gd-neg");
      }
      wrap.append(t);
      box.append(wrap);
    }
  }

  // ------------------------------------------------------------------ simulator: GTT exits on open trades

  const XGTT_WATCH = {
    pnl: { low: "Stop: exit when P&L ≤", high: "Target: exit when P&L ≥", lowT: "pnl_below", highT: "pnl_above" },
    spot: { low: `Exit if ${IXL} falls to`, high: `Exit if ${IXL} rises to`, lowT: "spot_below", highT: "spot_above" },
    ltp: { low: "Exit if premium falls to", high: "Exit if premium rises to", lowT: "ltp_below", highT: "ltp_above" },
  };
  const XGTT_TEXT = {
    pnl_below: "P&L ≤ ", pnl_above: "P&L ≥ ", spot_below: `${IXL} ≤ `, spot_above: `${IXL} ≥ `,
    ltp_below: "Premium ≤ ", ltp_above: "Premium ≥ ",
  };

  function xgttLabels() {
    const w = XGTT_WATCH[byId("xgtt-watch").value] || XGTT_WATCH.pnl;
    const side = (t) => (onStocks() ? t.replace(IXL, "the stock") : t);
    byId("xgtt-stop-label").textContent = side(w.low);
    byId("xgtt-target-label").textContent = side(w.high);
    const ltp = byId("xgtt-watch").value === "ltp";
    byId("xgtt-stop").placeholder = byId("xgtt-watch").value === "pnl" ? "e.g. -2000" : "optional";
    byId("xgtt-target").placeholder = "optional";
    if (ltp && !byId("xgtt-leg").value) byId("xgtt-note").textContent = "Premium triggers watch one leg: pick it under Applies to (else the first open leg).";
  }

  function fillXgttLegs(s) {
    const tid = byId("xgtt-trade").value;
    const legSel = byId("xgtt-leg");
    const keep = legSel.value;
    legSel.replaceChildren(new Option("Whole trade", ""));
    const p = (s.positions || []).find((x) => x.trade_id === tid);
    if (p) {
      for (const l of p.legs) {
        if (l.status !== "open") continue;
        legSel.append(new Option(l.name ? `${l.action} ${l.name}${l.expiry ? ` (${l.expiry})` : ""}` : `${l.action} ${num(l.strike)} ${l.option_type} (${l.expiry})`, l.leg_id));
      }
    }
    if ([...legSel.options].some((o) => o.value === keep)) legSel.value = keep;
  }

  function renderExitGtts(s) {
    const open = (s.positions || []).filter((p) => p.legs.some((l) => l.status === "open"));
    const tradeSel = byId("xgtt-trade");
    const keep = tradeSel.value;
    tradeSel.replaceChildren(...open.map((p) => new Option(`${p.trade_id} · ${p.title}`, p.trade_id)));
    if (open.some((p) => p.trade_id === keep)) tradeSel.value = keep;
    byId("xgtt-place").disabled = !open.length;
    if (!open.length) byId("xgtt-note").textContent = "Open a trade in the simulator first; then put a stop and a target on it here.";
    fillXgttLegs(s);
    xgttLabels();
    const spotName = s.book === "stocks" ? "Stock" : IXL;
    const tbl = byId("simlab-xgtt-table");
    tbl.replaceChildren();
    const list = s.exit_gtts || [];
    if (!list.length) return;
    const hr = tbl.createTHead().insertRow();
    [["GTT", "text"], ["Trade", "text"], ["Applies to", "text"], ["Trigger", "text"], ["Status", "text"], ["", "text"]].forEach((h) => addTh(hr, h[0], 0, h[1] || ""));
    const tb = tbl.createTBody();
    for (const g of list.slice().reverse()) {
      const tr = tb.insertRow();
      addTd(tr, g.gtt_id + (g.oco ? " (pair)" : ""), "text");
      addTd(tr, `${g.trade_id} · ${g.title || ""}`, "text");
      addTd(tr, g.applies_to || (g.leg_id ? g.leg_id : "whole trade"), "text");
      addTd(tr, (XGTT_TEXT[g.trigger_type] || g.trigger_type + " ").replace(IXL, spotName) + num(g.trigger_value, 2), "text");
      const st = g.status === "triggered" ? `Fired${g.triggered_spot ? ` at ${spotName} ` + num(g.triggered_spot, s.book === "stocks" ? 2 : 0) : ""}`
        : g.status === "pending" ? "Waiting" : "Cancelled";
      addTd(tr, st + (g.note ? ` · ${g.note}` : ""), g.status === "pending" ? "text status-open" : "text");
      const bt = tr.insertCell();
      if (g.status === "pending") bt.append(button("Cancel", () => bookCall({ action: "cancel_exit_gtt", gtt_id: g.gtt_id }), "quiet row-btn"));
    }
  }

  function prefillExitGtt(tradeId) {
    if (bookNow()) renderExitGtts(bookNow());
    byId("xgtt-trade").value = tradeId;
    if (bookNow()) fillXgttLegs(bookNow());
    byId("simlab-exit-gtt-card").scrollIntoView({ behavior: "smooth", block: "start" });
    byId("xgtt-stop").focus({ preventScroll: true });
  }

  byId("xgtt-trade").addEventListener("change", () => { if (bookNow()) fillXgttLegs(bookNow()); });
  byId("xgtt-watch").addEventListener("change", xgttLabels);
  byId("xgtt-place").addEventListener("click", async () => {
    const w = XGTT_WATCH[byId("xgtt-watch").value] || XGTT_WATCH.pnl;
    const tid = byId("xgtt-trade").value;
    const note = byId("xgtt-note");
    if (!tid) { note.textContent = "Pick a trade first."; return; }
    const triggers = [];
    const lowRaw = byId("xgtt-stop").value.trim();
    const highRaw = byId("xgtt-target").value.trim();
    if (lowRaw !== "") {
      let v = Number(lowRaw);
      if (byId("xgtt-watch").value === "pnl" && v > 0) v = -v;   // a stop of 2000 means a loss of 2000
      triggers.push({ trigger_type: w.lowT, trigger_value: v });
    }
    if (highRaw !== "") triggers.push({ trigger_type: w.highT, trigger_value: Number(highRaw) });
    if (!triggers.length || triggers.some((t) => !Number.isFinite(t.trigger_value))) {
      note.textContent = "Enter a stop, a target or both.";
      return;
    }
    try {
      await bookCall({ action: "place_exit_gtt", trade_id: tid, leg_id: byId("xgtt-leg").value || null, triggers });
      byId("xgtt-stop").value = "";
      byId("xgtt-target").value = "";
      note.textContent = triggers.length === 2 ? "Placed as a pair: when one fires, the other is cancelled."
        : "Placed. It fires when the trigger is met and exits the trade (or the leg) in the simulator.";
    } catch (err) {
      note.textContent = "Could not place: " + err.message;
    }
  });

  // ------------------------------------------------------------------ simulator payoff: which book, and the drag marker

  function drawCurvePick(s) {
    const box = byId("simlab-curve-pick");
    const curves = s.position_curves || {};
    const ids = Object.keys(curves);
    if (ui.simlabCurve && ui.simlabCurve !== "all" && !curves[ui.simlabCurve]) ui.simlabCurve = "all";
    const cur = ui.simlabCurve || "all";
    box.parentElement.hidden = ids.length < 2 && cur === "all";
    tabRow(box, "curve", [["all", "All open<span> positions</span>"]].concat(ids.map((id) => {
      const p = s.positions.find((x) => x.trade_id === id);
      return [id, escapeHtml(`${id}${p ? " · " + p.title : ""}`)];
    })), cur);
    const all = box.firstChild;
    if (!all.classList.contains("pin")) { all.classList.add("pin"); all.setAttribute("aria-label", "All open positions"); }
  }

  byId("simlab-curve-pick").addEventListener("click", (e) => {
    const b = e.target.closest("[data-curve]");
    if (!b) return;
    ui.simlabCurve = b.dataset.curve;
    if (bookNow()) { drawCurvePick(bookNow()); drawSimlabChart(bookNow()); }
  });

  function interp(xs, ys, x) {
    if (!xs.length) return null;
    if (x <= xs[0]) return ys[0];
    for (let i = 1; i < xs.length; i++) {
      if (x <= xs[i]) {
        const f = (x - xs[i - 1]) / ((xs[i] - xs[i - 1]) || 1);
        return ys[i - 1] + f * (ys[i] - ys[i - 1]);
      }
    }
    return ys[ys.length - 1];
  }

  const GTT_LABELS = {
    spot_above: `${IXL} >= `,
    spot_below: `${IXL} <= `,
    ltp_above: "Option LTP >= ",
    ltp_below: "Option LTP <= ",
  };

  function renderGttSection(s) {
    const stk = s.book === "stocks";
    const strikeIn = byId("gtt-strike");
    if (stk) { /* its own fields: stocks.js */ } else if (!strikeIn.value && isNum(s.sim_spot)) {
      strikeIn.value = String(Math.round(s.sim_spot / 50) * 50);
    }
    const expIn = byId("gtt-expiry");
    if (stk) { /* its own fields */ } else if (!expIn.value && ui.data && ui.data.expiry) {
      expIn.value = ui.data.expiry;
    } else if (!expIn.value && s.positions && s.positions[0] && s.positions[0].legs[0]) {
      expIn.value = s.positions[0].legs[0].expiry;
    }
    const trigIn = byId("gtt-trigger-val");
    if (!trigIn.value && isNum(s.sim_spot)) {
      trigIn.placeholder = String(Math.round(s.sim_spot + 100));
    }

    const gttTbl = byId("simlab-gtt-table");
    gttTbl.replaceChildren();
    const gtts = s.gtts || [];
    if (!gtts.length) return;
    const hr = gttTbl.createTHead().insertRow();
    [["GTT", "text"], ["Order", "text"], ["Trigger", "text"], ["Custom SL / Target", "text"], ["Status", "text"], ["", "text"]].forEach((h) => addTh(hr, h[0], 0, h[1] || ""));
    const tb = gttTbl.createTBody();
    for (const g of gtts) {
      const tr = tb.insertRow();
      addTd(tr, g.gtt_id, "text");
      const legsText = g.legs.map((l) => `${l.side === "direct" ? "BUY" : "SELL"} ${l.units || 1}×${num(l.strike)} ${KINDS[l.kind] || l.kind}`).join(", ");
      addTd(tr, stk ? g.order_text : `${g.title} (${legsText})`, "text");
      addTd(tr, `${(GTT_LABELS[g.trigger_type] || g.trigger_type).replace(IXL, stk ? "Stock" : IXL)}${num(g.trigger_value, 2)}`, "text");
      const slTxt = g.sl_gd !== null && g.sl_gd !== undefined ? `SL ${num(g.sl_gd)}` : stk ? "no SL" : "auto SL";
      const tgtTxt = g.target_gd !== null && g.target_gd !== undefined ? `Tgt ${num(g.target_gd)}` : stk ? "no Tgt" : "auto Tgt";
      addTd(tr, `${slTxt} · ${tgtTxt}`, "text");
      const stText = g.status === "triggered"
        ? `TRIGGERED → ${g.trade_id} @ spot ${num(g.triggered_spot, stk ? 2 : 0)}`
        : g.status.toUpperCase() + (stk && g.note ? ` · ${g.note}` : "");
      addTd(tr, stText, g.status === "triggered" ? "text gd-pos" : (g.status === "pending" ? "text status-open" : "text"));
      const btnTd = tr.insertCell();
      if (g.status === "pending") {
        btnTd.append(button("Cancel", () => bookCall({ action: "cancel_gtt", gtt_id: g.gtt_id }), "quiet row-btn"));
      } else if (g.status === "cancelled") {
        btnTd.append(button("Re-arm", () => bookCall({ action: "rearm_gtt", gtt_id: g.gtt_id }), "quiet row-btn"));
      }
    }
  }

  byId("gtt-load-strategy").addEventListener("click", () => {
    const d = ui.data;
    if (!d) return;
    const s = findStrategy(d, ui.strategy);
    if (!s || s.error || !s.legs || !s.legs.length) return;
    ui.gttLoadedLegs = s.legs.map((c) => ({
      kind: c.kind,
      side: c.side,
      strike: Number(c.strike),
      expiry: c.expiry,
      units: Number(c.units || 1),
      entry_iv: isNum(c.entry_iv) ? Number(c.entry_iv) : null,
    }));
    ui.gttLoadedTitle = s.title;
    const note = byId("gtt-loaded-note");
    note.hidden = false;
    note.textContent = `Loaded ${ui.gttLoadedLegs.length} legs from ${s.title}. Enter trigger condition and click Place GTT Order.`;
  });

  byId("gtt-place").addEventListener("click", async () => {
    const triggerType = byId("gtt-trigger-type").value;
    const triggerVal = Number(byId("gtt-trigger-val").value);
    if (!Number.isFinite(triggerVal) || triggerVal <= 0) {
      setNotice("Enter a valid positive GTT trigger price.");
      return;
    }
    let legs = ui.gttLoadedLegs;
    let title = ui.gttLoadedTitle;
    if (!legs || !legs.length) {
      const strike = Number(byId("gtt-strike").value);
      const expiry = byId("gtt-expiry").value;
      const kind = byId("gtt-kind").value;
      const side = byId("gtt-side").value;
      const units = Math.max(1, Number(byId("gtt-units").value || 1));
      if (!Number.isFinite(strike) || strike <= 0 || !expiry) {
        setNotice("Enter Strike and Expiry for the GTT contract (or click Load selected strategy legs).");
        return;
      }
      legs = [{ kind, side, strike, expiry, units }];
      title = `${side === "direct" ? "BUY" : "SELL"} ${num(strike)} ${KINDS[kind]}`;
    }
    const slRaw = byId("gtt-sl").value.trim();
    const tgtRaw = byId("gtt-target").value.trim();
    const mult = (ui.data && ui.data.settings && ui.data.settings.unit_multiple) || 75;
    try {
      setNotice("");
      await simlabCall({
        action: "place_gtt",
        title,
        trigger_type: triggerType,
        trigger_value: triggerVal,
        legs,
        sl_gd: slRaw === "" ? null : Number(slRaw),
        target_gd: tgtRaw === "" ? null : Number(tgtRaw),
        trailing_sl: byId("gtt-trail").checked,
        unit_multiple: mult,
      });
      ui.gttLoadedLegs = null;
      ui.gttLoadedTitle = "";
      byId("gtt-loaded-note").hidden = true;
      byId("gtt-trigger-val").value = "";
    } catch (err) {
      setNotice("Could not place GTT order: " + err.message);
    }
  });

  // The price the marker was left at on live prices. It is kept while the prices tick, for the chart it was set on.
  const dragFor = (s) => `${s.book || IXL}|${ui.simlabCurve || "all"}`;
  const dragSpot = (s) => (s.live_mode && isNum(ui.simlabDragSpot) && ui.simlabDragOn === dragFor(s) ? ui.simlabDragSpot : null);
  let simlabDragging = false;
  byId("simlab-drag-back").addEventListener("click", () => { ui.simlabDragSpot = null; if (bookNow()) drawSimlabChart(bookNow()); });

  function drawSimlabChart(s) {
    if (simlabDragging && byId("simlab-chart").firstChild) return;   // a tick never takes the chart away from under the pointer
    const stk = s.book === "stocks";
    byId("simlab-drag-back").hidden = true;
    legend(byId("simlab-legend"), [
      { label: "At expiry", series: 1, mark: "line" },
      { label: !stk ? (s.live_mode ? "Now" : `At simulated VIX / +${num(s.days_forward, 1)}d`) : s.iv_points || s.days_forward ? `IV ${signed(s.iv_points, 0)} / +${num(s.days_forward, 1)}d` : "Now", series: 2, mark: "line" },
    ]);
    const box = byId("simlab-chart");
    const c = s.curve || {};
    const missing = byId("simlab-no-spot");
    missing.hidden = !stk || !(s.no_spot || []).length;
    if (!missing.hidden) missing.textContent = `No price of ${s.no_spot.join(", ")} itself has come in yet, so ${s.no_spot.length > 1 ? "their options stay" : "its options stay"} at the P and L now on this chart.`;
    if (stk && !s.has_open) { box.replaceChildren(); byId("simlab-drag-read").textContent = "The payoff shows here once a stock trade is open."; return; }
    const pick = ui.simlabCurve && ui.simlabCurve !== "all" && s.position_curves ? s.position_curves[ui.simlabCurve] : null;
    // the axis: Nifty's level, one stock's price, or (all stock trades together) a move of every stock in percent
    const pct = stk && !(pick && pick.prices);
    const xs = (stk && pick && pick.prices) || c.prices || [];
    const at = !stk ? s.sim_spot : pct ? s.move_pct : pick.at;
    const what = !stk ? IXL : pct ? "Every stock" : pick.underlying;
    const places = !stk ? 0 : pct ? 1 : at < 1000 ? 1 : 0;
    const level = (v) => (pct ? `${signed(v, 1)}%` : num(v, places));
    const hs = pick ? pick.at_expiry || [] : c.at_expiry || [];
    const ts = pick ? pick.now || [] : c.now || [];
    if (!xs.length) { box.replaceChildren(); byId("simlab-drag-read").textContent = ""; return; }
    const narrow = box.clientWidth < 520;
    const { svg, w, h } = newChart(box, pick ? `Payoff of ${ui.simlabCurve} across ${what} ${stk ? "price" : "spot"}` : stk ? "Payoff of all stock trades across a move of every stock" : `Simulated portfolio payoff across ${IXL} spot`, 0.42, narrow ? 200 : 220, 320);
    const pad = { l: narrow ? 46 : 56, r: 10, t: 18, b: 30 };
    const vals = hs.concat(ts).filter(isNum);
    let lo = Math.min(0, ...vals);
    let hi = Math.max(0, ...vals);
    const span = hi - lo || 1;
    lo -= span * 0.08;
    hi += span * 0.1;
    const x = linear(xs[0], xs[xs.length - 1], pad.l, w - pad.r);
    const y = linear(lo, hi, h - pad.b, pad.t);
    const yt = niceTicks(lo, hi, 5);
    const fmt = axisFormat(yt);
    for (const t of yt) {
      svgEl("line", { x1: pad.l, x2: w - pad.r, y1: y(t), y2: y(t), class: t === 0 ? "axis-line" : "grid-line" }, svg);
      svgText(svg, pad.l - 6, y(t) + 4, fmt(t), { "text-anchor": "end" });
    }
    if (!yt.includes(0)) svgEl("line", { x1: pad.l, x2: w - pad.r, y1: y(0), y2: y(0), class: "axis-line" }, svg);
    for (const t of niceTicks(xs[0], xs[xs.length - 1], Math.max(2, Math.floor((w - pad.l - pad.r) / 90)))) {
      svgText(svg, x(t), h - pad.b + 16, pct ? `${num(t, t % 1 ? 1 : 0)}%` : num(t), { "text-anchor": "middle" });
    }
    const sx = x(at);
    svgEl("line", { x1: sx, x2: sx, y1: pad.t - 6, y2: h - pad.b, class: "marker-line" }, svg);
    svgText(svg, sx + 4, pad.t - 4, stk ? `${s.live_mode ? "Now" : "What-if"} ${level(at)}` : `${s.live_mode ? "Now" : "Sim"} ${num(s.sim_spot, 0)}`, { "text-anchor": "start", class: "label-strong" });
    svgEl("path", { d: linePath(xs, ts, x, y), class: "line l2" }, svg);
    svgEl("path", { d: linePath(xs, hs, x, y), class: "line l1" }, svg);

    // A marker you can drag along the chart: it reads the payoff at any Nifty level. In What-if letting go moves the
    // simulated Nifty there. On live prices it changes nothing: the marker stays where you left it and only reads.
    const live = !!s.live_mode;
    const g = svgEl("g", { class: "drag-marker" }, svg);
    const ml = svgEl("line", { y1: pad.t, y2: h - pad.b, class: "drag-line" }, g);
    const d1 = svgEl("circle", { r: 4.5, class: "drag-dot d1" }, g);
    const d2 = svgEl("circle", { r: 4.5, class: "drag-dot d2" }, g);
    const handle = svgEl("rect", { y: h - pad.b - 7, width: 16, height: 14, rx: 4, class: "drag-handle" }, g);
    const read = byId("simlab-drag-read");
    const spotAt = (px) => {
      const f = Math.min(1, Math.max(0, (px - pad.l) / ((w - pad.r) - pad.l)));
      return xs[0] + f * (xs[xs.length - 1] - xs[0]);
    };
    const place = (spot) => {
      const px = x(spot);
      const a = interp(xs, hs, spot);
      const n = interp(xs, ts, spot);
      ml.setAttribute("x1", px); ml.setAttribute("x2", px);
      d1.setAttribute("cx", px); d1.setAttribute("cy", y(a));
      d2.setAttribute("cx", px); d2.setAttribute("cy", y(n));
      handle.setAttribute("x", px - 8);
      read.textContent = (pct ? `${what} ${level(spot)}: ` : `${what} ${num(spot, places)} (${signed(((spot / at) - 1) * 100, 2)}% from now): `) +
        `now ${signed(n)} · at expiry ${signed(a)}` + (live ? (dragSpot(s) === null ? " · drag the marker to try another level" : " · only a what-if, your trades don't change") : stk ? " · drag and let go to move the stocks here" : ` · drag and let go to move the simulated ${IXL} here`);
      byId("simlab-drag-back").hidden = dragSpot(s) === null;
    };
    const kept = dragSpot(s);
    place(kept !== null ? Math.min(xs[xs.length - 1], Math.max(xs[0], kept)) : at);
    let dragging = false, before = null, from = 0, moved = false;
    const moveTo = (sp) => { ui.simlabDragSpot = sp; ui.simlabDragOn = dragFor(s); place(sp); };
    const svgX = (ev) => {
      const r = svg.getBoundingClientRect();
      return (ev.clientX - r.left) * (w / (r.width || w));
    };
    svg.addEventListener("pointerdown", (ev) => {
      dragging = simlabDragging = true;
      before = dragSpot(s);
      from = ev.clientX;
      moved = ev.pointerType === "mouse";     // a finger may be about to scroll the page: the marker moves once it goes sideways
      svg.setPointerCapture(ev.pointerId);
      if (moved) { moveTo(spotAt(svgX(ev))); ev.preventDefault(); }
    });
    svg.addEventListener("pointermove", (ev) => {
      if (!dragging || (!moved && Math.abs(ev.clientX - from) < 4)) return;
      moved = true;
      moveTo(spotAt(svgX(ev)));
    });
    // the ticks that came meanwhile are drawn now
    const letGo = () => { dragging = simlabDragging = false; };
    const redrawNow = () => { if (bookNow()) drawSimlabChart(bookNow()); };
    const finish = (ev) => {
      if (!dragging) return;
      letGo();
      const raw = spotAt(svgX(ev));
      const sp = Math.round(raw);
      moveTo(raw);     // a tap puts it there too
      if (live || GUEST) { redrawNow(); return; }
      ui.simlabDragSpot = null;
      if (stk) {
        const by = pct ? raw : (raw / pick.spot - 1) * 100;
        stockCall({ action: "set_market", move_pct: Math.round(by * 10) / 10 }).catch(() => {});
      } else simlabCall({ action: "set_market", spot: sp }).catch(() => {});
    };
    svg.addEventListener("pointerup", finish);
    for (const type of ["pointercancel", "lostpointercapture"]) svg.addEventListener(type, () => { if (dragging) { letGo(); ui.simlabDragSpot = before; redrawNow(); } });
  }

  let simlabMarketTimer = null;
  function pushSimlabMarket(patch) {
    clearTimeout(simlabMarketTimer);
    simlabMarketTimer = setTimeout(() => simlabCall(Object.assign({ action: "set_market" }, patch)), 60);
  }
  byId("simlab-spot-range").addEventListener("input", () => {
    const val = Number(byId("simlab-spot-range").value);
    byId("simlab-spot-num").value = String(val);
    pushSimlabMarket({ spot: val });
  });
  byId("simlab-spot-num").addEventListener("input", () => {
    const val = Number(byId("simlab-spot-num").value);
    if (Number.isFinite(val) && val >= 100) pushSimlabMarket({ spot: val });
  });
  byId("simlab-vix-num").addEventListener("input", () => {
    const val = Number(byId("simlab-vix-num").value);
    if (Number.isFinite(val) && val >= 1 && val <= 150) pushSimlabMarket({ vix: val });
  });
  byId("simlab-days-range").addEventListener("input", () => {
    const val = Number(byId("simlab-days-range").value);
    byId("simlab-days-label").textContent = num(val, 2);
    pushSimlabMarket({ days_forward: val });
  });
  document.querySelectorAll("[data-nudge]").forEach((btn) => btn.addEventListener("click", () => {
    const cur = ui.simlab ? ui.simlab.sim_spot : Number(byId("simlab-spot-num").value || 24000);
    const next = Math.max(100, cur + Number(btn.dataset.nudge));
    simlabCall({ action: "set_market", spot: next });
  }));
  byId("simlab-price-mode").addEventListener("click", async (e) => {
    const b = e.target.closest("[data-price]");
    if (!b) return;
    const want = b.dataset.price === "live";
    if (bookNow() && !!bookNow().live_mode === want) return;
    try {
      setNotice("");
      await bookCall({ action: "set_live_mode", live_mode: want });
    } catch (err) {
      setNotice(err.message);
    }
  });
  byId("simlab-auto-exit").addEventListener("change", () => {
    bookCall({ action: "set_auto_exit", auto_exit: byId("simlab-auto-exit").checked });
  });
  byId("simlab-reset-market").addEventListener("click", () => simlabCall({ action: "reset_market" }));
  byId("simlab-reseed").addEventListener("click", () => simlabCall({ action: "seed", source_mode: ui.simlabPrevMode }));
  const quietCall = (payload) => bookCall(payload).catch(() => { /* the call showed the error */ });
  // the Stocks side's what-if
  let stkMarketTimer = null;
  const moveStocks = (patch) => {
    clearTimeout(stkMarketTimer);
    stkMarketTimer = setTimeout(() => stockCall(Object.assign({ action: "set_market" }, patch)).catch(() => {}), 80);
  };
  const stkNumber = (id, key, lo, hi) => byId(id).addEventListener("input", () => {
    const v = byId(id).value.trim() === "" ? NaN : Number(byId(id).value);
    if (!(v >= lo && v <= hi)) return;
    if (id === "stk-move-range") byId("stk-move").value = String(v);
    if (id === "stk-days") byId("stk-days-label").textContent = num(v, 2);
    moveStocks({ [key]: v });
  });
  stkNumber("stk-move", "move_pct", -50, 50);
  stkNumber("stk-move-range", "move_pct", -50, 50);
  stkNumber("stk-iv", "iv_points", -50, 100);
  stkNumber("stk-days", "days_forward", 0, 180);
  byId("stk-nudges").addEventListener("click", (e) => {
    const b = e.target.closest("[data-by]");
    if (b) moveStocks({ move_pct: Math.min(50, Math.max(-50, ((ui.stockLab && ui.stockLab.move_pct) || 0) + Number(b.dataset.by))) });
  });
  byId("stk-reset").addEventListener("click", () => stockCall({ action: "reset_market" }).catch(() => {}));
  byId("simlab-exit-all").addEventListener("click", () => {
    const n = bookNow() ? simBuckets(bookNow()).open.length : 0;
    if (n && window.confirm(`Exit all ${n} open basket${n === 1 ? "" : "s"} at the current prices?`)) quietCall({ action: "exit_all" });
  });
  byId("simlab-undo").addEventListener("click", () => quietCall({ action: "undo_exit" }));
  byId("simlab-undo-all").addEventListener("click", () => quietCall({ action: "undo_all_exits" }));
  byId("simlab-clear").addEventListener("click", () => {
    const bk = bookNow() ? simBuckets(bookNow()) : { open: [], closed: [] };
    const picked = bk.open.concat(bk.closed).filter((p) => /^(Learned picker|Picker) · /.test(p.title)).length;
    const ask = `Clear the current baskets: ${bk.open.length} open and ${bk.closed.length} closed today, and every pending GTT?`
      + (bk.open.length ? " Open baskets are deleted without an exit." : "") + (onStocks() && picked ? ` ${picked} of them came from the daily picks, so the Option trades page loses them too.` : "") + " The archive stays as it is.";
    if (window.confirm(ask)) quietCall({ action: "clear" });
  });
  byId("simlab-clear-archive").addEventListener("click", () => {
    const n = bookNow() ? simBuckets(bookNow()).archive.length : 0;
    if (n && window.confirm(`Delete the archive: ${n} basket${n === 1 ? "" : "s"} closed on earlier days? This cannot be undone. Today's baskets stay.`)) {
      quietCall({ action: "clear_archive" });
    }
  });

  // ------------------------------------------------------------------ Groww Order Execution & Portfolio

  // Real orders are off unless the desk was started with --allow-live-orders.
  function liveOrdersOn() {
    return !!(ui.groww && ui.groww.status && ui.groww.status.live_orders);
  }

  const growwUrl = (stocks, query = "") => "/data/groww" + [stocks || onStocks() ? "book=stocks" : "", query].filter(Boolean).map((q, i) => (i ? "&" : "?") + q).join("");
  // Groww keeps index and stock options in one list. Each side of the desk shows its own.
  const INDEX_SYMBOL = /^(NIFTY|BANKNIFTY|FINNIFTY|MIDCPNIFTY|NIFTYNXT50|SENSEX|SENSEX50|BANKEX)\d/;
  const ofIndex = (o) => String(o.segment || "").toUpperCase() !== "CASH" && INDEX_SYMBOL.test(String(o.trading_symbol || "").toUpperCase());
  const growwSegment = () => (onStocks() ? byId("groww-segment").value || "FNO" : "FNO");

  function refreshRealExecButton() {
    const btn = byId("exec-real");
    if (!btn) return;
    const connected = !!(ui.groww && ui.groww.status && ui.groww.status.connected);
    btn.disabled = !ui.basket.length || !growwHere();
    if (!growwHere()) {
      btn.textContent = "Real orders: Nifty page only";
      btn.title = GROWW_ELSEWHERE;
      return;
    }
    btn.textContent = connected ? "Execute Real (Groww)" : "Execute Real (Connect Groww)";
    btn.title = connected
      ? "Preview margin & execute real F&O orders via Groww"
      : "Connect Groww in Settings to place real orders";
  }

  // The desk didn't say how Groww stands: say that, and keep no earlier "ready".
  function growwUnknown(why) {
    ui.groww = null;
    byId("groww-badge").textContent = "Groww: no answer";
    byId("groww-badge").className = "status-pill bad";
    byId("groww-conn-note").textContent = `The desk did not say how Groww is connected (${why}). It is asked again every minute.`;
    refreshRealExecButton();
  }

  function renderGroww(snap) {
    if (!snap) return;
    ui.groww = snap;
    const here = growwHere();
    for (const id of ["groww-token", "groww-api-key", "groww-api-secret", "groww-connect-btn", "groww-disconnect-btn"]) byId(id).disabled = !here;
    const st = snap.status || {};
    const badge = byId("groww-badge");
    const tabBadge = byId("groww-tab-badge");
    const noteEl = byId("groww-conn-note");
    const stocks = onStocks();
    const mine = (list) => (list || []).filter((o) => ofIndex(o) !== stocks);
    const orders = mine(snap.orders);
    const away = (snap.orders || []).length - orders.length;
    byId("groww-other-side").textContent = away ? `${away} ${stocks ? "index" : "stock"} order${away === 1 ? " is" : "s are"} on the ${stocks ? "F&O" : "Stocks"} side.` : "";
    const openOrdCount = orders.filter((o) => ["OPEN", "PENDING", "TRIGGER_PENDING", "AFTER_MARKET_ORDER_REQ_RECEIVED"].includes(String(o.order_status || "").toUpperCase())).length;
    tabBadge.textContent = String(openOrdCount);
    tabBadge.hidden = openOrdCount === 0;

    if (st.token_status === "active") {
      badge.textContent = `Groww: Ready (${st.token_masked || "connected"})`;
      badge.className = "status-pill ok";
      noteEl.textContent = `Connected (${st.token_masked || "active"}) · expires ${st.token_expires_at ? stamp(st.token_expires_at) : "06:00 IST"} · live market quotes stay on Indstocks.`;
    } else if (st.token_status === "expired") {
      badge.textContent = "Groww: Token expired";
      badge.className = "status-pill bad";
      noteEl.textContent = "Groww daily token expired (06:00 IST). Paste a fresh token or click Save & Connect using your API key + secret.";
    } else {
      badge.textContent = "Groww: Not connected";
      badge.className = "status-pill";
      noteEl.textContent = "Connect your Groww Trading API token (₹0 free order tier; expires 06:00 IST) or API Key + Secret. All live market quotes stay on Indstocks.";
    }
    if (st.last_error && st.token_status !== "active") {
      noteEl.textContent += ` (${st.last_error})`;
    }
    if (!st.live_orders) {
      noteEl.textContent += " Real orders are off: the desk only reads the account (start it with --allow-live-orders to place orders).";
    }
    if (!here) noteEl.textContent += ` It is one connection for every index, changed from the Nifty page. ${GROWW_ELSEWHERE}`;
    refreshRealExecButton();

    const m = snap.margin || {};
    const fno = m.fno_margin_details || {};
    const availOptBuy = isNum(fno.option_buy_balance_available) ? fno.option_buy_balance_available : m.clear_cash;
    const availOptSell = isNum(fno.option_sell_balance_available) ? fno.option_sell_balance_available : m.clear_cash;
    const eq = m.equity_margin_details || {};
    const money = (v) => (isNum(v) ? `₹${num(v)}` : "–");
    if (stocks) byId("groww-margin-tiles").replaceChildren(
      tile("Clear cash", money(m.clear_cash), ""),
      tile("For shares, delivery", money(isNum(eq.cnc_balance_available) ? eq.cnc_balance_available : m.clear_cash), ""),
      tile("For shares, intraday", money(isNum(eq.mis_balance_available) ? eq.mis_balance_available : m.clear_cash), ""),
      tile("To buy stock options", money(availOptBuy), ""),
      tile("To sell stock options", money(availOptSell), ""),
    );
    else byId("groww-margin-tiles").replaceChildren(
      tile("Clear cash", isNum(m.clear_cash) ? `₹${num(m.clear_cash)}` : "–", isNum(m.adhoc_margin) ? `Adhoc ₹${num(m.adhoc_margin)}` : ""),
      tile("F&O net margin used", isNum(fno.net_fno_margin_used) ? `₹${num(fno.net_fno_margin_used)}` : (isNum(m.net_margin_used) ? `₹${num(m.net_margin_used)}` : "–"), isNum(fno.span_margin_used) ? `SPAN ₹${num(fno.span_margin_used)} · ELM ₹${num(fno.exposure_margin_used || 0)}` : ""),
      tile("Option buy avail", isNum(availOptBuy) ? `₹${num(availOptBuy)}` : "–", "F&O buy balance"),
      tile("Option sell avail", isNum(availOptSell) ? `₹${num(availOptSell)}` : "–", "F&O sell balance"),
      tile("Collateral avail", isNum(m.collateral_available) ? `₹${num(m.collateral_available)}` : "–", isNum(m.collateral_used) ? `Used ₹${num(m.collateral_used)}` : ""),
    );

    const ordTbl = byId("groww-orders-table");
    ordTbl.replaceChildren();
    if (!orders.length) {
      const hr = ordTbl.createTHead().insertRow();
      addTh(hr, "No Groww orders for today.", 0, "text");
    } else {
      const hr = ordTbl.createTHead().insertRow();
      [["Symbol", "text"], ["Side", "text"], ["Qty (Fill)"], ["Type", "text"], ["Price"], ["Product", "text"], ["Status", "text"], ["Remark / ID", "text"], ["Actions", "text"]].forEach((h) => addTh(hr, h[0], 0, h[1] || ""));
      const tb = ordTbl.createTBody();
      for (const o of orders) {
        const tr = tb.insertRow();
        const txn = String(o.transaction_type || "").toUpperCase();
        const statusTxt = String(o.order_status || "");
        const canEdit = ["OPEN", "PENDING", "TRIGGER_PENDING", "AFTER_MARKET_ORDER_REQ_RECEIVED"].includes(statusTxt.toUpperCase());
        addTd(tr, o.trading_symbol || "", "text");
        addTd(tr, txn, txn === "BUY" ? "text act-buy" : "text act-sell");
        addTd(tr, `${o.quantity || 0} (${o.filled_quantity || 0})`);
        addTd(tr, o.order_type || "", "text");
        addTd(tr, isNum(o.average_fill_price) && o.average_fill_price > 0 ? num(o.average_fill_price, 2) : (isNum(o.price) ? num(o.price, 2) : "MKT"));
        addTd(tr, o.product || "", "text");
        addTd(tr, statusTxt, "text");
        addTd(tr, `${o.groww_order_id || ""}${o.remark ? " · " + o.remark : ""}`, "text");
        const tdAct = tr.insertCell();
        if (canEdit && o.groww_order_id && !here) tdAct.append("Change it on the Nifty page");
        else if (canEdit && o.groww_order_id) {
          tdAct.append(button("Modify", async () => {
            const pStr = window.prompt(`New Limit Price for ${o.trading_symbol} (blank to keep):`, o.price ? String(o.price) : "");
            if (pStr === null) return;
            const qStr = window.prompt(`New Qty for ${o.trading_symbol} (blank to keep ${o.quantity}):`, String(o.quantity || ""));
            if (qStr === null) return;
            if (!window.confirm(`Send this change for ${o.trading_symbol} to Groww?`)) return;
            await growwCall({
              action: "modify_order",
              confirm: true,
              groww_order_id: o.groww_order_id,
              segment: o.segment || growwSegment(),
              price: pStr.trim() ? Number(pStr) : undefined,
              quantity: qStr.trim() ? Number(qStr) : undefined,
              order_type: pStr.trim() ? "LIMIT" : o.order_type,
            });
          }, "quiet row-btn"));
          tdAct.append(button("Cancel", () => {
            if (!window.confirm(`Cancel order ${o.groww_order_id} (${o.trading_symbol}) on Groww?`)) return;
            growwCall({
              action: "cancel_order",
              confirm: true,
              groww_order_id: o.groww_order_id,
              segment: o.segment || growwSegment(),
            });
          }, "quiet row-btn"));
        }
      }
    }

    const posTbl = byId("groww-positions-table");
    posTbl.replaceChildren();
    const positions = mine(snap.positions);
    if (!positions.length) {
      const hr = posTbl.createTHead().insertRow();
      addTh(hr, "No open/closed Groww positions for this segment.", 0, "text");
    } else {
      const hr = posTbl.createTHead().insertRow();
      [["Symbol", "text"], ["Product", "text"], ["Net Qty"], ["Buy Avg"], ["Sell Avg"], ["Realised P and L"], ["", "text"]].forEach((h) => addTh(hr, h[0], 0, h[1] || ""));
      const tb = posTbl.createTBody();
      for (const p of positions) {
        const tr = tb.insertRow();
        const netQty = Number(p.quantity != null ? p.quantity : (p.net_quantity || 0));
        addTd(tr, p.trading_symbol || "", "text");
        addTd(tr, p.product || "", "text");
        addTd(tr, String(netQty), netQty > 0 ? "gd-pos" : (netQty < 0 ? "gd-neg" : ""));
        addTd(tr, isNum(p.credit_price) ? num(p.credit_price, 2) : (isNum(p.buy_avg_price) ? num(p.buy_avg_price, 2) : "–"));
        addTd(tr, isNum(p.debit_price) ? num(p.debit_price, 2) : (isNum(p.sell_avg_price) ? num(p.sell_avg_price, 2) : "–"));
        const rpnl = Number(p.realised_pnl || 0);
        addTd(tr, signed(rpnl), rpnl >= 0 ? "gd-pos" : "gd-neg");
        const tdAct = tr.insertCell();
        if (netQty !== 0 && !here) tdAct.append("Close it on the Nifty page");
        else if (netQty !== 0) {
          tdAct.append(button("Square off", () => {
            if (!window.confirm(`Place MARKET square-off order for ${Math.abs(netQty)} qty of ${p.trading_symbol} on Groww?`)) return;
            growwCall({
              action: "square_off",
              confirm: true,
              trading_symbol: p.trading_symbol,
              quantity: netQty,
              exchange: p.exchange || "NSE",
              segment: p.segment || growwSegment(),
              product: p.product || "NRML",
            });
          }, "quiet row-btn"));
        }
      }
    }

    const holdTbl = byId("groww-holdings-table");
    holdTbl.replaceChildren();
    const holdings = snap.holdings || [];
    if (!holdings.length) {
      const hr = holdTbl.createTHead().insertRow();
      addTh(hr, "No demat holdings returned.", 0, "text");
    } else {
      const hr = holdTbl.createTHead().insertRow();
      [["Symbol", "text"], ["Qty"], ["Avg Price"], ["Free Qty"], ["Pledged Qty"]].forEach((h) => addTh(hr, h[0], 0, h[1] || ""));
      const tb = holdTbl.createTBody();
      for (const h of holdings) {
        const tr = tb.insertRow();
        addTd(tr, h.trading_symbol || h.isin || "", "text");
        addTd(tr, String(h.quantity || 0));
        addTd(tr, isNum(h.average_price) ? num(h.average_price, 2) : "–");
        addTd(tr, String(h.demat_free_quantity || 0));
        addTd(tr, String(h.pledge_quantity || 0));
      }
    }
  }

  async function growwCall(payload) {
    try {
      setNotice("");
      const res = await getJson(growwUrl(), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(payload),
      });
      renderGroww(res);
      return res;
    } catch (err) {
      setNotice("Groww error: " + err.message);
      throw err;
    }
  }

  // sync: also ask Groww for its orders. Not while it isn't connected: the desk would answer that with a 400.
  async function loadGroww(sync = false, pressed = false) {
    let kept = null;
    try {
      const seg = encodeURIComponent(growwSegment());
      kept = await getJson(growwUrl(false, `sync=0&segment=${seg}`));
      renderGroww(kept);
      if (!sync) return;
      if ((kept.status || {}).token_status !== "active") {
        if (pressed) setNotice("Connect Groww in Settings first: its orders can't be read without it.");
        return;
      }
      renderGroww(await getJson(growwUrl(false, `sync=1&segment=${seg}`)));
    } catch (err) {
      if (!kept) growwUnknown(err.message);
      if (sync) setNotice("Groww sync: " + err.message);
    }
  }

  // How Groww stands, kept true on a page left open: a token ends at 6:00 and a new one comes after 7:00. This asks our desk
  // alone, not Groww, and draws only when the answer changed.
  async function freshGroww() {
    if (document.hidden || growwModalPlacing) return;
    try {
      const now = await getJson(growwUrl(false, "sync=0"));
      if (!ui.groww && ui.mode === "groww") { loadGroww(true); return; }
      if (JSON.stringify(now.status) !== JSON.stringify((ui.groww || {}).status)) renderGroww(Object.assign({}, ui.groww, now));
    } catch (err) {
      growwUnknown(err.message);
    }
  }
  setInterval(freshGroww, 60000);
  document.addEventListener("visibilitychange", freshGroww);

  let growwModalPlacing = false;
  let growwChecks = 0;
  // What the Groww window holds: null for the index basket, or a stock order from the order box ({legs, title, shares}).
  let growwJob = null;

  // The same question to Groww for the check and for the order, so what is sent is what was shown.
  function growwAsk(action, more) {
    const own = growwJob ? { book: "stocks", legs: growwJob.legs }
      : { legs: ui.basket, unit_multiple: (ui.data && ui.data.settings && ui.data.settings.unit_multiple) || 75 };
    return getJson(growwUrl(!!growwJob), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(Object.assign({ action, product: byId("groww-product").value, order_type: byId("groww-order-type").value,
        stop: Math.abs(Number(byId("groww-stop").value)) || null, target: Math.abs(Number(byId("groww-target").value)) || null, title: growwJob ? growwJob.title : ui.basketTitle || "" }, own, more || {})),
    });
  }

  function openGrowwWindow(job) {
    if (!job && !growwHere()) {
      setNotice(GROWW_ELSEWHERE);
      return null;
    }
    growwJob = job || null;
    const products = growwJob && growwJob.shares ? [["CNC", "Delivery (CNC)"], ["MIS", "Intraday (MIS)"]] : [["NRML", "NRML"], ["MIS", "MIS"]];
    byId("groww-product").replaceChildren(...products.map(([v, t]) => new Option(t, v)));
    // a stock option can have a wide gap, so its order goes at the price shown unless you change it
    byId("groww-order-type").value = growwJob ? "LIMIT" : "MARKET";
    byId("groww-modal-title").textContent = growwJob ? `${growwJob.title} on Groww` : "Confirm Real Order Execution (Groww)";
    byId("groww-modal-note").textContent = `Real money. ${growwJob && growwJob.legs.length === 1 ? "" : "Bought legs go first. "}The stop below waits at Groww once the order is filled.`;
    // the levels of the order box, yours to change here
    const shown = ui.basketShown || {}, own = (a, b) => (a === null || a === undefined ? b : a);
    const lv = growwJob ? growwJob.levels || {} : { sl_gd: own(ui.basketSLOverride, shown.sl_gd), target_gd: own(ui.basketTargetOverride, shown.target_gd) };
    byId("groww-stop").value = isNum(lv.sl_gd) ? String(Math.round(Math.abs(lv.sl_gd))) : "";
    byId("groww-target").value = isNum(lv.target_gd) ? String(Math.round(Math.abs(lv.target_gd))) : "";
    return previewGrowwBasket();
  }

  function setGrowwModalAlert(msg, kind = "err") {
    const el = byId("groww-modal-error");
    if (!msg) {
      el.hidden = true;
      el.textContent = "";
      el.className = "notice modal-alert";
      return;
    }
    el.hidden = false;
    el.textContent = msg;
    el.className = `notice modal-alert ${kind}`;
  }

  function closeGrowwModal() {
    if (growwModalPlacing) return;
    byId("groww-modal-backdrop").hidden = true;
    setGrowwModalAlert("");
  }

  function renderGrowwModalTable(orders, execResults = null) {
    const prevTbl = byId("groww-preview-table");
    prevTbl.replaceChildren();
    const hr = prevTbl.createTHead().insertRow();
    [["Seq"], ["Side", "text"], ["Groww Symbol", "text"], ["Qty"], ["Product", "text"], ["Order Type", "text"], ["Price"], ["Status", "text"]].forEach((h) => addTh(hr, h[0], 0, h[1] || ""));
    const tb = prevTbl.createTBody();
    const resByOrder = execResults ? execResults : [];
    (orders || []).forEach((o, idx) => {
      const tr = tb.insertRow();
      addTd(tr, String(idx + 1));
      addTd(tr, o.transaction_type, o.transaction_type === "BUY" ? "text act-buy" : "text act-sell");
      addTd(tr, o.trading_symbol, "text");
      addTd(tr, o.segment === "CASH" ? num(o.quantity) : `${o.quantity} (${o.units} lot)`);
      addTd(tr, o.product, "text");
      addTd(tr, o.order_type, "text");
      addTd(tr, isNum(o.price) ? num(o.price, 2) : "MARKET");
      const r = resByOrder[idx];
      if (!r) {
        addTd(tr, execResults ? "Skipped (aborted)" : "Ready", "text");
      } else if (r.ok) {
        addTd(tr, `✓ Placed (${r.groww_order_id || "OK"})`, "text gd-pos");
      } else {
        addTd(tr, `✗ ${r.error || "Failed"}`, "text gd-neg");
      }
    });
  }

  async function previewGrowwBasket() {
    const backdrop = byId("groww-modal-backdrop");
    const statsEl = byId("groww-modal-stats");
    const placeBtn = byId("groww-modal-place");
    const prevTbl = byId("groww-preview-table");
    const check = ++growwChecks;
    backdrop.hidden = false;
    placeBtn.hidden = true;
    placeBtn.disabled = false;
    placeBtn.textContent = "Confirm & Execute on Groww";
    setGrowwModalAlert("");
    statsEl.replaceChildren(tile("Margin check", "Checking…", "Querying Groww balance & required margin"));
    prevTbl.replaceChildren();
    if (window.deskStops) window.deskStops.clear();
    try {
      const res = await growwAsk("preview_basket");
      if (check !== growwChecks) return;   // asked again since, with another product or order type
      ui.growwPreview = res;
      renderGrowwModalTable(res.orders || []);
      if (window.deskStops) window.deskStops.show(res);
      const ms = res.margin_summary || {};
      const avail = ms.available_amount;
      const reqAmt = ms.required_amount;
      const sufficient = ms.sufficient === true;
      const availTile = tile(
        "Available in Groww",
        isNum(avail) ? `₹${num(avail, 2)}` : "Unavailable",
        isNum(ms.clear_cash) ? `Clear cash ₹${num(ms.clear_cash, 2)}` : "From Groww account",
      );
      availTile.classList.add(sufficient ? "tile-pos" : "tile-neg");

      const parts = [];
      if (isNum(ms.span_required)) parts.push(`SPAN ₹${num(ms.span_required)}`);
      if (isNum(ms.exposure_required)) parts.push(`ELM ₹${num(ms.exposure_required)}`);
      if (isNum(ms.option_buy_premium)) parts.push(`Buy ₹${num(ms.option_buy_premium)}`);
      const reqTile = tile(
        "Required Margin",
        isNum(reqAmt) ? `₹${num(reqAmt, 2)}` : "Unavailable",
        parts.join(" · ") || "Groww margin calculator",
      );

      const statusTile = tile(
        "Balance Check",
        sufficient ? "Sufficient" : "Insufficient",
        sufficient
          ? (isNum(ms.surplus) ? `Surplus ₹${num(ms.surplus, 2)}` : "Ready to execute")
          : (isNum(ms.shortfall) && ms.shortfall > 0 ? `Shortfall ₹${num(ms.shortfall, 2)}` : "Execution blocked"),
      );
      statusTile.classList.add(sufficient ? "tile-pos" : "tile-neg");
      statsEl.replaceChildren(availTile, reqTile, statusTile);

      if (!liveOrdersOn()) {
        placeBtn.hidden = true;
        setGrowwModalAlert(growwJob ? "Real orders are off on this desk, so this only checked it with Groww. Nothing was sent." : "Real orders are off, so this is a margin check only. To place orders, restart the desk with --allow-live-orders.", growwJob ? "ok" : "err");
      } else if ((res.lock || []).length) {
        placeBtn.hidden = true;
        setGrowwModalAlert(res.lock.join(" "), "err");
      } else if (sufficient) {
        placeBtn.hidden = false;
        setGrowwModalAlert("");
      } else {
        placeBtn.hidden = true;
        setGrowwModalAlert(ms.reason || res.margin_error || "Insufficient funds in Groww — order execution is disabled.", "err");
      }
      if (growwJob && growwJob.shares && res.orders[0].transaction_type === "SELL" && res.orders[0].product === "CNC" && !byId("groww-modal-error").textContent) {
        setGrowwModalAlert("Delivery sells shares you already hold on Groww. To sell without holding them, pick Intraday.", "ok");
      }
    } catch (err) {
      if (check !== growwChecks) return;
      statsEl.replaceChildren();
      placeBtn.hidden = true;
      setGrowwModalAlert("Could not verify Groww margin/symbols: " + err.message, "err");
    }
  }

  byId("groww-badge").addEventListener("click", () => setMode("groww"));
  byId("groww-badge").style.cursor = "pointer";
  byId("groww-connect-btn").addEventListener("click", async () => {
    const token = byId("groww-token").value.trim();
    const apiKey = byId("groww-api-key").value.trim();
    const apiSecret = byId("groww-api-secret").value.trim();
    const btn = byId("groww-connect-btn");
    btn.disabled = true;
    try {
      await growwCall({
        action: "connect",
        access_token: token,
        api_key: apiKey,
        api_secret: apiSecret,
        segment: byId("groww-segment").value,
        verify: true,
      });
      byId("groww-token").value = "";
      byId("groww-api-secret").value = "";
      setNotice("Connected to Groww Trade API for order execution.");
    } finally {
      btn.disabled = false;
    }
  });
  byId("groww-disconnect-btn").addEventListener("click", () => growwCall({ action: "disconnect" }));
  byId("groww-sync-btn").addEventListener("click", () => loadGroww(true, true));
  byId("groww-refresh-top").addEventListener("click", () => loadGroww(true, true));
  byId("groww-segment").addEventListener("change", () => loadGroww(true));

  byId("exec-real").addEventListener("click", () => {
    if (!ui.basket.length) return;
    if (basketToGateway()) return;
    const connected = !!(ui.groww && ui.groww.status && ui.groww.status.connected);
    if (!connected) {
      setMode("groww");
      setNotice("Connect your Groww Trading API token (or API Key + Secret) to execute real orders.");
      return;
    }
    openGrowwWindow(null);
  });
  byId("groww-product").addEventListener("change", previewGrowwBasket);
  byId("groww-order-type").addEventListener("change", previewGrowwBasket);
  byId("groww-stop").addEventListener("change", previewGrowwBasket);
  byId("groww-target").addEventListener("change", previewGrowwBasket);
  byId("groww-modal-recheck").addEventListener("click", previewGrowwBasket);
  byId("groww-modal-close").addEventListener("click", closeGrowwModal);
  byId("groww-modal-cancel").addEventListener("click", closeGrowwModal);
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && !byId("groww-modal-backdrop").hidden) closeGrowwModal();
  });
  byId("groww-modal-place").addEventListener("click", async () => {
    if (growwModalPlacing) return;
    const placeBtn = byId("groww-modal-place");
    const closeBtn = byId("groww-modal-close");
    const cancelBtn = byId("groww-modal-cancel");
    growwModalPlacing = true;
    placeBtn.disabled = true;
    closeBtn.disabled = true;
    cancelBtn.disabled = true;
    placeBtn.textContent = "Placing orders on Groww…";
    setGrowwModalAlert(growwJob && growwJob.legs.length === 1 ? "Sending the order to Groww…" : "Submitting orders to Groww (BUY hedge legs first)…", "ok");
    try {
      const snap = await growwAsk("place_basket", { confirm: true });
      renderGroww(snap);
      const ex = snap.execution || {};
      const ids = (ex.results || []).filter((r) => r.ok && r.groww_order_id).map((r) => r.groww_order_id);
      if (ui.growwPreview && ui.growwPreview.orders) {
        renderGrowwModalTable(ui.growwPreview.orders, ex.results || []);
      }
      if (ex.ok) {
        growwModalPlacing = false;
        byId("groww-modal-backdrop").hidden = true;
        setGrowwModalAlert("");
        if (growwJob) {
          byId("groww-segment").value = growwJob.shares ? "CASH" : "FNO";
          if (growwJob.placed) growwJob.placed();   // the stock's basket it came from is empty now
        }
        else {
          ui.basket = [];
          ui.basketExitRules = null;
          ui.basketSLOverride = null;
          ui.basketTargetOverride = null;
          renderBasket();
        }
        setNotice(`Placed ${ex.placed_count}/${ex.total_count} real Groww orders${ids.length ? " (" + ids.join(", ") + ")" : ""}.`);
        if (window.deskUpkeep) window.deskUpkeep.reload();
        setMode("groww");
      } else {
        setGrowwModalAlert(
          `Order error (${ex.placed_count || 0}/${ex.total_count || 0} placed): ${ex.error || "Groww rejected order"}`,
          "err",
        );
      }
    } catch (err) {
      setGrowwModalAlert("Execution failed: " + err.message, "err");
    } finally {
      growwModalPlacing = false;
      placeBtn.disabled = false;
      closeBtn.disabled = false;
      cancelBtn.disabled = false;
      placeBtn.textContent = "Confirm & Execute on Groww";
    }
  });

  // Everything that redraws a part of the page keeps your place (see keepPlace).
  renderAll = keepPlace(renderAll);
  drawStrategy = keepPlace(drawStrategy);
  drawSimulator = keepPlace(drawSimulator);
  renderSimlab = keepPlace(renderSimlab);
  renderBasket = keepPlace(renderBasket);
  renderGroww = keepPlace(renderGroww);
  renderWatchlist = keepPlace(renderWatchlist);
  drawIndexStrip = keepPlace(drawIndexStrip);
  drawSuggest = keepPlace(drawSuggest);

  buildStaticFields();
  if (window.innerWidth < 1100) byId("inputs-details").open = false;
  renderBasket();
  loadBroker();
  loadGroww(false);
  let growwSide = onStocks();
  document.addEventListener("desk-area", () => {
    if (growwSide === onStocks()) return;
    growwSide = onStocks();
    loadGroww(ui.mode === "groww");
  });
  loadSimlab();
  ensureStream();
  // Put back the controls that only change when clicked, then reopen the tab you were on.
  document.querySelectorAll("[data-view]").forEach((o) => o.setAttribute("aria-pressed", String(o.dataset.view === ui.chainView)));
  byId("pick-rank").checked = !!ui.pickRank;
  // Auto step: the server's switch when there is a server, otherwise this page's own timer.
  checkServer(true).then((st) => {
    if (st && st.available) return followServer();
    if (ui.autoStep) {
      byId("auto").checked = true;
      byId("auto").dispatchEvent(new Event("change"));
    }
  });
  setMode(UI_MODES.includes(ui.mode) ? ui.mode : "live");
})();
