"use strict";

// The basket beside an option chain, the same for every index (Market) and every stock (its page): tap a price to buy it,
// again to sell it, once more to take it out. Several options are staged here and go into the order gateway (trade.js)
// together; nothing is placed from here. With room it is a panel beside the chain. On a phone or a narrow window it is a
// sheet at the bottom, switched on by the Basket button over the chain, and it has three sizes: one line, the options, and
// the options with the profit picture.
// app.js priceChain calls layout() before it measures the table and drawn() after each draw. What the basket holds and
// what Review does come from the chain's own `basket` (app.js for the index, stocks.js for a stock).
window.deskBasket = (function () {
  const isNum = (v) => typeof v === "number" && Number.isFinite(v);
  const KINDS = { U: "CE", L: "PE" };
  const PANEL = 300, PANEL_MOST = 340, GAP = 14, CHAIN = 548;   // the wide chain needs 548 px, see priceChain (and style.css)
  const TAP = 10;                             // px a finger may move and still tap
  const views = {};                           // by place: "index" or "stock"
  const keep = (k, v) => { try { if (v === undefined) return localStorage.getItem(k); localStorage.setItem(k, v); } catch (e) { /* private mode */ } return null; };
  const st = { on: keep("desk.chain.basket") === "1" && !window.DESK_GUEST, size: 1 };

  function el(tag, cls, text) {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined && text !== null) e.textContent = text;
    return e;
  }
  // key: finds the same button again after a redraw, so the keyboard keeps its place
  function btn(cls, text, key, fn, label) {
    const b = el("button", cls, text);
    b.type = "button";
    b.dataset.k = key;
    if (label) b.setAttribute("aria-label", label);
    b.addEventListener("click", (e) => { e.stopPropagation(); fn(); });
    return b;
  }
  const strikeText = (k) => Number(k).toLocaleString("en-US", { maximumFractionDigits: 2 });
  const rupees = (v) => `₹${Math.round(Math.abs(v)).toLocaleString("en-IN")}`;
  const legKey = (l) => `${l.expiry}|${l.strike}|${l.kind}`;
  const sign = (l) => (l.side === "direct" ? 1 : -1);
  const priced = (l) => isNum(l.entry) && l.entry > 0;

  // ---- the basket's figures, at expiry

  const profitAt = (legs, lot, x) => legs.reduce((a, l) => a + sign(l) * ((l.kind === "U" ? Math.max(0, x - l.strike) : Math.max(0, l.strike - x)) - l.entry) * l.units * lot, 0);

  // {pay, max, min, mixed}: pay is what it costs now (below zero: what you receive); max and min are null with no limit.
  // Options that expire on different days have no one picture at expiry, so those are left out.
  function figures(legs, lot) {
    const ready = legs.length > 0 && legs.every(priced);
    const out = { ready, pay: ready ? legs.reduce((a, l) => a + sign(l) * l.entry * l.units * lot, 0) : null, max: null, min: null, mixed: legs.some((l) => l.expiry !== legs[0].expiry) };
    if (!ready || out.mixed) return out;
    const ks = legs.map((l) => l.strike), slope = legs.reduce((a, l) => a + (l.kind === "U" ? sign(l) * l.units : 0), 0);
    const ends = [0, ...ks].map((x) => profitAt(legs, lot, x));
    out.max = slope > 0 ? null : Math.max(...ends);
    out.min = slope < 0 ? null : Math.min(...ends);
    return out;
  }

  let clips = 0;
  function picture(v, legs, lot) {
    const ks = legs.map((l) => l.strike).concat(isNum(v.spot) ? [v.spot] : []);
    const lo = Math.min(...ks), hi = Math.max(...ks), pad = Math.max((hi - lo) * 0.45, v.step * 3);
    const x0 = Math.max(0, lo - pad), x1 = hi + pad, W = 340, H = 150, N = 120;
    const xs = [...new Set(Array.from({ length: N + 1 }, (_, i) => x0 + ((x1 - x0) * i) / N).concat(legs.map((l) => l.strike)))].sort((a, b) => a - b);
    const ys = xs.map((x) => profitAt(legs, lot, x));
    const top = Math.max(...ys, 1), low = Math.min(...ys, -1);
    const X = (x) => ((x - x0) / (x1 - x0)) * W, Y = (y) => 8 + ((top - y) / (top - low)) * (H - 28), zero = Y(0).toFixed(1);
    const line = xs.map((x, i) => `${i ? "L" : "M"}${X(x).toFixed(1)} ${Y(ys[i]).toFixed(1)}`).join(""), area = `${line}L${W} ${zero}L0 ${zero}Z`;
    const id = `bk-clip-${++clips}`, at = isNum(v.spot) ? X(v.spot).toFixed(1) : null;
    const box = el("div", "bk-graph");
    box.innerHTML = `<svg viewBox="0 0 ${W} ${H}" role="img" aria-label="Profit and loss at expiry"><defs><clipPath id="${id}-up"><rect width="${W}" height="${zero}"/></clipPath><clipPath id="${id}-dn"><rect y="${zero}" width="${W}" height="${H}"/></clipPath></defs>
      <path d="${area}" fill="var(--pi-gain)" clip-path="url(#${id}-up)"/><path d="${area}" fill="var(--pi-loss)" clip-path="url(#${id}-dn)"/>
      <line x1="0" x2="${W}" y1="${zero}" y2="${zero}" stroke="var(--axis)"/>${at === null ? "" : `<line x1="${at}" x2="${at}" y1="4" y2="${H - 17}" stroke="var(--text-muted)" stroke-dasharray="3 3"/>`}
      <path d="${line}" fill="none" stroke="var(--good)" stroke-width="2" clip-path="url(#${id}-up)"/><path d="${line}" fill="none" stroke="var(--critical)" stroke-width="2" clip-path="url(#${id}-dn)"/></svg>`;
    if (at !== null) {
      const t = document.createElementNS("http://www.w3.org/2000/svg", "text");
      const w = Math.min(W - 50, Math.max(50, Number(at)));
      for (const [k, x] of [["x", w], ["y", H - 3], ["text-anchor", "middle"]]) t.setAttribute(k, x);
      t.textContent = `${v.o.label()} ${Math.round(v.spot).toLocaleString("en-US")}`;
      box.firstElementChild.append(t);
    }
    return box;
  }

  // ---- what you tap

  // Buy, then sell, then out.
  function cycle(v, strike, kind) {
    const r = v.rows.get(strike), c = r && (kind === "U" ? r.upper : r.lower);
    if (!c) return;
    v.b.change((legs) => {
      const i = legs.findIndex((l) => legKey(l) === `${v.exp}|${strike}|${kind}`);
      if (i < 0) legs.push(v.b.leg({ strike, kind, side: "direct", units: 1, expiry: v.exp, entry: priceOf(c), entry_iv: isNum(c.iv) ? c.iv : null, entry_typed: false }, c));
      else if (legs[i].side === "direct") legs[i].side = "inverse";
      else legs.splice(i, 1);
    });
  }
  const priceOf = (c) => (isNum(c.value) ? c.value : isNum(c.ltp) ? c.ltp : 0);

  // A live chain is drawn again every few seconds, and a press whose cell went away meanwhile gives no click. So a tap is
  // a press and a release in the same place, and the click that may follow it is dropped.
  function listen(v) {
    const { table } = v.o;
    let down = null, tapped = 0;
    const cell = (t) => {
      const td = v.picking && t.closest && t.closest("td.gc-ltp[data-kind]");
      return td ? { strike: Number(td.parentElement.dataset.strike), kind: td.dataset.kind } : null;
    };
    table.addEventListener("pointerdown", (e) => { const at = e.button ? null : cell(e.target); down = at && { ...at, x: e.clientX, y: e.clientY }; });
    document.addEventListener("pointercancel", () => { down = null; });
    document.addEventListener("pointerup", (e) => {
      const d = down;
      down = null;
      if (!d || Math.hypot(e.clientX - d.x, e.clientY - d.y) > TAP) return;
      tapped = Date.now();
      cycle(v, d.strike, d.kind);
    });
    table.addEventListener("click", (e) => {
      const at = cell(e.target);
      if (Date.now() - tapped < 500) { if (at) e.stopPropagation(); tapped = 0; return; }
      if (!at) return;
      e.stopPropagation();
      cycle(v, at.strike, at.kind);
    }, true);
    table.addEventListener("keydown", (e) => {
      const at = (e.key === "Enter" || e.key === " ") && cell(e.target);
      if (!at) return;
      e.preventDefault();
      cycle(v, at.strike, at.kind);
      const again = table.querySelector(`tr.gc-row[data-strike="${at.strike}"] td[data-kind="${at.kind}"] .gc-val`);
      if (again) again.focus();
    });
  }

  // ---- drawing

  // Beside the chain when there is room for both. Returns the width the chain has.
  function layout(o) {
    const grid = o.wrap.parentElement, room = grid.clientWidth;
    if (room) grid.classList.toggle("beside", !!o.basket && !window.DESK_GUEST && o.basket.open() && room >= CHAIN + GAP + PANEL);
    return grid.classList.contains("beside") ? room - GAP - Math.min(PANEL_MOST, room - GAP - CHAIN) : room;
  }

  function drawn(o, d) {
    if (!o.basket || window.DESK_GUEST) return;
    let v = views[o.basket.id];
    if (!v) {
      v = views[o.basket.id] = { o, b: o.basket, panel: o.wrap.parentElement.querySelector(".bk-panel"), button: document.getElementById(o.basket.button) };
      listen(v);
      setUp(v);
    }
    const rows = d.chain.concat(d.chain_far || []);
    Object.assign(v, { exp: d.chain_expiry || d.expiry, spot: d.spot, lot: o.lot(d) || 1, rows: new Map(rows.map((r) => [r.strike, r])), away: !o.basket.open() });
    const ks = [...v.rows.keys()].sort((a, b) => a - b);
    v.step = ks.length > 1 ? Math.min(...ks.slice(1).map((k, i) => k - ks[i])) : 50;
    // the prices on show are the basket's prices too, except one you typed
    for (const l of v.b.legs()) {
      const r = l.expiry === v.exp && !l.entry_typed && v.rows.get(l.strike), c = r && (l.kind === "U" ? r.upper : r.lower);
      if (c && priceOf(c) > 0) { l.entry = priceOf(c); if (isNum(c.iv)) l.entry_iv = c.iv; }
    }
    draw(v);
  }

  function setUp(v) {
    v.button.addEventListener("click", () => { st.on = !st.on; if (st.on) st.size = 1; keep("desk.chain.basket", st.on ? "1" : "0"); redraw(); });
    const { panel } = v;
    // not drawn over while a button in it is pressed
    panel.addEventListener("pointerdown", (e) => { v.pressed = true; v.pull = e.target.closest(".bk-grip, .bk-head") ? { y: e.clientY } : null; });
    for (const type of ["pointerup", "pointercancel"]) {
      document.addEventListener(type, (e) => {
        if (!v.pressed) return;
        const by = v.pull && type === "pointerup" ? e.clientY - v.pull.y : 0;
        v.pull = null;
        setTimeout(() => {
          v.pressed = false;
          if (Math.abs(by) > 30 && !beside(v)) resize(v, by < 0 ? 1 : -1);
          else if (v.late) drawPanel(v);
        }, 60);   // after the click that follows a release
      });
    }
    // the sheet goes when the chain is scrolled off the screen
    if (window.IntersectionObserver) new IntersectionObserver((seen) => { panel.classList.toggle("off", !seen[seen.length - 1].isIntersecting); }).observe(v.o.wrap);
  }
  const beside = (v) => v.o.wrap.parentElement.classList.contains("beside");
  function resize(v, by) { st.size = Math.max(0, Math.min(2, st.size + by)); drawPanel(v); }

  function draw(v) {
    const side = beside(v);
    v.picking = !v.away && (side || st.on);
    v.o.table.classList.toggle("bk-picking", v.picking);
    const n = v.b.legs().length;
    v.button.hidden = v.away || side;
    v.button.setAttribute("aria-pressed", String(st.on));
    v.button.querySelector("i").textContent = !st.on && n ? n : "";
    const held = new Map(v.b.legs().filter((l) => l.expiry === v.exp).map((l) => [`${l.strike}|${l.kind}`, l]));
    for (const td of v.o.table.querySelectorAll("tr.gc-row > td.gc-ltp[data-kind]")) {
      const strike = Number(td.parentElement.dataset.strike), l = v.away ? null : held.get(`${strike}|${td.dataset.kind}`), val = td.querySelector(".gc-val");
      td.classList.toggle("bk-buy", !!l && l.side === "direct");
      td.classList.toggle("bk-sell", !!l && l.side === "inverse");
      if (!v.picking) { for (const a of ["role", "tabindex", "aria-label"]) val.removeAttribute(a); continue; }
      val.setAttribute("role", "button");
      val.tabIndex = 0;
      val.setAttribute("aria-label", `${strikeText(strike)} ${KINDS[td.dataset.kind]} at ${val.textContent}, ${!l ? "not in the basket. Press to buy" : l.side === "direct" ? "bought in the basket. Press to sell instead" : "sold in the basket. Press to take it out"}`);
    }
    drawPanel(v);
  }

  function row(v, l, i) {
    const r = el("div", "bk-row"), seg = el("div", "seg small gw-side"), name = `${strikeText(l.strike)} ${KINDS[l.kind]}`, k = legKey(l);
    seg.setAttribute("role", "group");
    seg.setAttribute("aria-label", `Buy or sell ${name}`);
    const set = (fn) => v.b.change((legs) => { if (legs[i]) fn(legs[i], legs); });
    for (const [side, t, cls, word] of [["direct", "B", "is-buy", "Buy"], ["inverse", "S", "is-sell", "Sell"]]) {
      const b = btn(cls, t, `${k}|${side}`, () => set((x) => { x.side = side; }), word);
      b.setAttribute("aria-selected", String(l.side === side));
      seg.append(b);
    }
    const what = el("div", "bk-name");
    what.append(el("b", "", name), el("span", "", `${priced(l) ? `₹${l.entry.toLocaleString("en-IN", { minimumFractionDigits: 2, maximumFractionDigits: 2 })}` : "No price"} · ${v.o.expiry(l.expiry)}`));
    const step = el("div", "bk-step"), units = el("b", "", l.units);
    units.setAttribute("aria-label", `${l.units} lot${l.units === 1 ? "" : "s"}`);
    const less = btn("quiet", "−", `${k}|less`, () => set((x) => { x.units = Math.max(1, x.units - 1); }), `One lot less of ${name}`);
    less.disabled = l.units <= 1;
    step.append(less, units, btn("quiet", "+", `${k}|more`, () => set((x) => { x.units = Math.min(1000, x.units + 1); }), `One lot more of ${name}`));
    r.append(seg, what, step, btn("bk-x", "×", `${k}|out`, () => set((x, legs) => legs.splice(i, 1)), `Take ${name} out`));
    return r;
  }

  function drawPanel(v) {
    const { panel } = v, side = beside(v), legs = v.b.legs(), n = legs.length;
    if (v.pressed) { v.late = true; return; }
    v.late = false;
    const show = !v.away && (side || st.on);
    panel.hidden = !show;
    if (!show) return;
    const size = side ? 2 : n ? st.size : 1, focus = panel.contains(document.activeElement) ? document.activeElement.dataset.k : null;
    const old = panel.querySelector(".bk-rows"), scrolled = old ? old.scrollTop : 0;
    const f = figures(legs, v.lot), parts = [];
    if (!side) {
      const grip = btn("bk-grip", "", "grip", () => { st.size = st.size === 2 ? 0 : st.size + 1; drawPanel(v); }, size === 2 ? "Make the basket small" : "Show more of the basket");
      grip.setAttribute("aria-expanded", String(size > 0));
      if (n) parts.push(grip);
    }
    const head = el("div", "bk-head"), title = el("div", "h2", `${v.b.title()} `);
    title.setAttribute("role", "heading");
    title.setAttribute("aria-level", "3");
    if (n) title.append(el("span", "muted", `${n} option${n === 1 ? "" : "s"}`));
    head.append(title);
    if (n) head.append(btn("quiet", "Clear", "clear", () => v.b.change((x) => { x.length = 0; }), "Clear the basket"));
    parts.push(head);
    if (!n) parts.push(el("div", "note", "Tap a price to buy it. Tap it again to sell it, and once more to take it out."));
    else {
      if (size > 0) { const rows = el("div", "bk-rows"); rows.append(...legs.map((l, i) => row(v, l, i))); parts.push(rows); }
      if (size > 1 && f.ready && !f.mixed) parts.push(picture(v, legs, v.lot));
      const facts = el("div", "bk-facts");
      const fact = (k, t, cls) => { const x = el("div"); x.append(el("span", "", k), el("b", cls || "", t)); facts.append(x); };
      fact(!f.ready || f.pay >= 0 ? "You pay" : "You receive", f.ready ? rupees(f.pay) : "–");
      const at = (x) => (!f.ready || f.mixed ? "–" : x === null ? "No limit" : `${x < 0 ? "−" : ""}${rupees(x)}`);
      fact("Most you can make", at(f.max), "pos");
      fact("Most you can lose", f.min !== null && f.min >= 0 ? "Nothing" : at(f.min === null ? null : -f.min), "neg");
      parts.push(facts);
      if (f.mixed && size > 0) parts.push(el("div", "note", "These expire on different days, so there is no one profit picture. The order window works out the risk."));
      const go = btn("exec-sim bk-go", `Review ${n} in the order window`, "go", () => v.b.review());
      parts.push(go);
    }
    panel.dataset.size = String(size);
    panel.replaceChildren(...parts);
    const rows = panel.querySelector(".bk-rows");
    if (rows) rows.scrollTop = n > (v.had || 0) ? rows.scrollHeight : scrolled;   // the option just added is in view
    v.had = n;
    if (focus) { const b = [...panel.querySelectorAll("[data-k]")].find((x) => x.dataset.k === focus); if (b) b.focus({ preventScroll: true }); }
    // room under the page for the sheet, so the last strikes can be scrolled above it
    v.o.wrap.parentElement.style.setProperty("--bk-sheet", side ? "0px" : `${panel.offsetHeight}px`);
  }

  // the basket was changed somewhere else (the Strategies page, the order gateway), or the switch was pressed
  function redraw() { for (const v of Object.values(views)) if (v.rows && v.b.open()) draw(v); }
  // the chain is not on show: loading, or another view of it
  function hide(id) {
    const v = views[id];
    if (!v) return;
    v.away = true;
    v.o.wrap.parentElement.classList.remove("beside");
    draw(v);
  }

  return { layout, drawn, redraw, hide, figures, strikeText };
})();
