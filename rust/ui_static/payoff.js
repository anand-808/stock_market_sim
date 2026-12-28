"use strict";

// The payoff on each open basket of the simulator, index and stock alike, with a slider: move it to see that basket's
// P and L at another price, now and at expiry. The look is the chain basket's (basket.js). It only reads: nothing here
// moves the market, a trade, a stop or a target, and nothing asks the server; the curves come with the book.
// app.js basketCard makes one with make() and hands it every tick with update().
window.deskPayoff = (function () {
  const NS = "http://www.w3.org/2000/svg";
  const W = 340, H = 172, TOP = 8, BASE = 124, RAIL = 141, KNOB = 9;     // the drawing, the slider under it, the price now
  const isNum = (v) => typeof v === "number" && Number.isFinite(v);
  const at = new Map();                    // basket -> the price its slider was left at; gone with the page
  const opened = new Set();                // baskets whose payoff you opened; each starts closed, one line under its options

  function el(tag, cls, text) {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined) e.textContent = text;
    return e;
  }
  const svg = (tag, attrs, parent) => {
    const e = document.createElementNS(NS, tag);
    for (const k of Object.keys(attrs)) e.setAttribute(k, attrs[k]);
    if (parent) parent.append(e);
    return e;
  };
  const money = (v) => { const r = Math.sign(v) * Math.round(Math.abs(Number(v.toFixed(3)))); return `${r < 0 ? "−" : ""}₹${Math.abs(r).toLocaleString("en-IN")}`; };
  const digits = (spot) => (spot >= 1000 ? 0 : spot >= 100 ? 1 : 2);
  const price = (v, spot) => v.toLocaleString("en-US", { minimumFractionDigits: digits(spot), maximumFractionDigits: digits(spot) });
  const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v));

  function between(xs, ys, x) {
    if (x <= xs[0]) return ys[0];
    for (let i = 1; i < xs.length; i++) if (x <= xs[i]) return ys[i - 1] + ((ys[i] - ys[i - 1]) * (x - xs[i - 1])) / ((xs[i] - xs[i - 1]) || 1);
    return ys[ys.length - 1];
  }

  // The P and L at expiry, exact at every price. The server's curve has 81 points and cuts the corners at the strikes, so
  // it is worked out from the open legs; what is already booked is the difference to the server's first point. If the two
  // don't agree along the whole curve (a leg the server prices another way), the server's curve is used as it is.
  function expiryLine(d) {
    const legs = d.legs.filter((l) => l.status === "open");
    const raw = (x) => legs.reduce((a, l) => a + (l.side === "direct" ? 1 : -1) * Math.abs(l.qty)
      * ((isNum(l.strike) ? (l.option_type === "CE" ? Math.max(0, x - l.strike) : Math.max(0, l.strike - x)) : x) - l.entry), 0);
    const off = d.exp[0] - raw(d.xs[0]), size = legs.reduce((a, l) => a + Math.abs(l.qty), 0);
    const exact = legs.length && d.xs.every((x, i) => Math.abs(raw(x) + off - d.exp[i]) < 1 + size * 0.01);
    const strikes = legs.filter((l) => isNum(l.strike)).map((l) => l.strike);
    const out = { strikes, exact, f: exact ? (x) => raw(x) + off : (x) => between(d.xs, d.exp, x), mixed: new Set(legs.map((l) => l.expiry).filter(Boolean)).size > 1 };
    if (exact && !out.mixed) {
      const up = legs.reduce((a, l) => a + (isNum(l.strike) && l.option_type !== "CE" ? 0 : (l.side === "direct" ? 1 : -1) * Math.abs(l.qty)), 0);
      const ends = [0, ...strikes].map(out.f);
      out.max = up > 0 ? null : Math.max(...ends);
      out.min = up < 0 ? null : Math.min(...ends);
    } else { out.max = isNum(d.max) ? d.max : null; out.min = isNum(d.min) ? d.min : null; }
    return out;
  }

  // The prices the picture and the slider cover: round the strikes and the price now, no wider than the server's curve.
  // The ends are round numbers, so they stay still while the price ticks.
  function range(d, strikes, held) {
    const least = d.xs[0], most = d.xs[d.xs.length - 1];
    const near = strikes.filter((k) => k > least && k < most).concat(d.spot, isNum(held) ? held : d.spot);
    const lo = Math.min(...near), hi = Math.max(...near), pad = Math.max((hi - lo) * 0.45, d.spot * 0.015);
    const raw = d.spot * 0.0025, mag = 10 ** Math.floor(Math.log10(raw)), step = (raw / mag < 2 ? 2 : raw / mag < 5 ? 5 : 10) * mag;
    return [Math.max(least, Math.floor((lo - pad) / step) * step), Math.min(most, Math.ceil((hi + pad) / step) * step)];
  }

  let clips = 0;
  function make(key) {
    const box = el("section", "sl-pay");
    box.setAttribute("aria-label", "Payoff");
    const v = { key, box, d: null, seen: false, late: false };
    const head = el("div", "bk-head"), title = el("div", "h2", "Payoff");
    title.setAttribute("role", "heading");
    title.setAttribute("aria-level", "3");
    v.back = el("button", "quiet row-btn", "Back to now");
    v.back.type = "button";
    v.back.addEventListener("click", () => { at.delete(key); draw(v); });
    v.fold = el("button", "fold-btn");
    v.fold.type = "button";
    // the whole line opens and closes it, like the page's other folded cards
    head.classList.add("fold-head");
    head.addEventListener("click", (e) => { if (v.back.contains(e.target)) return; if (!opened.delete(key)) opened.add(key); draw(v); });
    head.append(title, v.back, v.fold);

    v.read = el("div", "sl-pay-read");
    v.graph = el("div", "bk-graph");
    const id = `pf-${++clips}`;
    const s = v.svg = svg("svg", { viewBox: `0 0 ${W} ${H}`, role: "slider", tabindex: "0", "aria-label": "Price to test" }, v.graph);
    const defs = svg("defs", {}, s);
    v.up = svg("rect", { x: 0, y: 0, width: W, height: 0 }, svg("clipPath", { id: `${id}-up` }, defs));
    v.dn = svg("rect", { x: 0, y: 0, width: W, height: H }, svg("clipPath", { id: `${id}-dn` }, defs));
    const path = (attrs, clip) => svg("path", Object.assign(clip ? { "clip-path": `url(#${id}-${clip})` } : {}, attrs), s);
    v.areas = [path({ fill: "var(--pi-gain)" }, "up"), path({ fill: "var(--pi-loss)" }, "dn")];
    v.zero = svg("line", { x1: 0, x2: W, stroke: "var(--axis)" }, s);
    v.nowLine = svg("line", { y1: 4, y2: H - 16, stroke: "var(--text-muted)", "stroke-dasharray": "3 3" }, s);
    v.lines = [path({ fill: "none", stroke: "var(--good)", "stroke-width": 2 }, "up"), path({ fill: "none", stroke: "var(--critical)", "stroke-width": 2 }, "dn")];
    v.today = path({ fill: "none", stroke: "var(--text-primary)", "stroke-width": 1.5 });
    svg("line", { x1: KNOB, x2: W - KNOB, y1: RAIL, y2: RAIL, class: "sl-pay-rail" }, s);
    v.mark = svg("line", { y1: TOP - 4, y2: RAIL, class: "sl-pay-mark" }, s);
    v.dotE = svg("circle", { r: 4.5, class: "sl-pay-dot" }, s);
    v.dotN = svg("circle", { r: 4.5, class: "sl-pay-dot today" }, s);
    v.knob = svg("circle", { r: KNOB, cy: RAIL, class: "sl-pay-knob" }, s);
    v.label = svg("text", { y: H - 3, "text-anchor": "middle" }, s);

    v.facts = el("div", "bk-facts");
    v.fact = {};
    for (const [k, t, cls] of [["now", "P and L now", "today"], ["exp", "P and L at expiry", "expiry"], ["max", "Most you can make"], ["min", "Most you can lose"]]) {
      const x = el("div"), name = el("span", "", t);
      if (cls) name.prepend(el("i", cls));
      v.fact[k] = el("b", "");
      x.append(name, v.fact[k]);
      v.facts.append(x);
    }
    v.note = el("div", "note");
    box.append(head, v.read, v.graph, v.facts, v.note);
    slide(v);
    box.payoff = v;
    if (window.IntersectionObserver) {
      new IntersectionObserver((e) => { v.seen = e[e.length - 1].isIntersecting; if (v.seen && v.late) draw(v); }, { rootMargin: "300px" }).observe(box);
    } else v.seen = true;
    return box;
  }

  function slide(v) {
    const s = v.svg;
    const priceAt = (e) => {
      const r = s.getBoundingClientRect(), x = ((e.clientX - r.left) * W) / (r.width || W);
      const p = v.x0 + (clamp(x - KNOB, 0, W - 2 * KNOB) / (W - 2 * KNOB)) * (v.x1 - v.x0), by = 10 ** digits(v.d.spot);
      return clamp(Math.round(p * by) / by, v.x0, v.x1);
    };
    const go = (p) => { at.set(v.key, p); place(v); };
    let from = null;
    s.addEventListener("pointerdown", (e) => {
      if (e.button || !v.d) return;
      from = { had: at.get(v.key), x: e.clientX, moved: e.pointerType === "mouse" };
      v.held = true;
      s.setPointerCapture(e.pointerId);
      if (from.moved) go(priceAt(e));     // a finger may be about to scroll the page: it moves the slider once it goes sideways
    });
    s.addEventListener("pointermove", (e) => {
      if (!from) return;
      if (!from.moved && Math.abs(e.clientX - from.x) < 4) return;
      from.moved = true;
      go(priceAt(e));
    });
    const end = (e) => {
      if (!from) return;
      if (e.type === "pointercancel") { if (from.had === undefined) at.delete(v.key); else at.set(v.key, from.had); } else go(priceAt(e));
      from = null;
      v.held = false;
      draw(v);
    };
    s.addEventListener("pointerup", end);
    s.addEventListener("pointercancel", end);
    s.addEventListener("keydown", (e) => {
      if (!v.d) return;
      if (e.key === "Escape") { at.delete(v.key); draw(v); return; }
      const by = { ArrowLeft: -1, ArrowDown: -1, ArrowRight: 1, ArrowUp: 1, PageDown: -10, PageUp: 10 }[e.key];
      const p = e.key === "Home" ? v.x0 : e.key === "End" ? v.x1 : by && (at.has(v.key) ? at.get(v.key) : v.d.spot) + (by * v.d.spot) / 1000;
      if (p === undefined) return;
      e.preventDefault();
      const r = 10 ** digits(v.d.spot);
      go(clamp(Math.round(p * r) / r, v.x0, v.x1));
    });
  }

  // d: { label, spot, xs, now, exp, legs, pnl, max, min } or { note } when there is no curve to show
  function update(box, d) {
    const v = box.payoff;
    v.d = d.xs && d.xs.length ? d : null;
    v.why = d.note || "";
    v.pnl = d.pnl;
    if (!v.held) draw(v);
  }

  const X = (v, p) => KNOB + ((p - v.x0) / (v.x1 - v.x0)) * (W - 2 * KNOB);

  function draw(v) {
    const { d } = v, open = opened.has(v.key), show = !!d && open;
    v.box.classList.toggle("open", open);
    v.fold.setAttribute("aria-label", `${open ? "Close" : "Open"} the payoff`);
    v.fold.setAttribute("aria-expanded", String(open));
    v.read.hidden = v.graph.hidden = !show;
    v.facts.hidden = !show;
    v.note.textContent = v.why;
    if (!d) { v.back.hidden = true; v.note.hidden = !v.why || !open; return; }
    v.back.hidden = !at.has(v.key) || !open;
    v.note.hidden = !open || !v.why;
    if (!open) { v.late = false; return; }   // closed: nothing is drawn
    v.late = !v.seen;                     // the rest waits until it is on the screen
    if (v.late) return;
    const line = v.line = expiryLine(d);
    if (line.mixed) v.note.textContent = "These expire on different days, so there is no one result at expiry. The line is the P and L now.";
    v.note.hidden = !v.note.textContent;
    [v.x0, v.x1] = range(d, line.strikes, at.get(v.key));
    const pts = d.xs.filter((x) => x > v.x0 && x < v.x1);
    const xs = [...new Set([v.x0, v.x1, ...pts, ...line.strikes.filter((k) => k > v.x0 && k < v.x1)])].sort((a, b) => a - b);
    const es = line.mixed ? [] : xs.map(line.f), nx = [v.x0, ...pts, v.x1], ns = nx.map((x) => between(d.xs, d.now, x));
    const top = Math.max(...es, ...ns, 1), low = Math.min(...es, ...ns, -1);
    v.y = (p) => TOP + ((top - p) / (top - low)) * (BASE - TOP);
    const zero = v.y(0).toFixed(1), l = KNOB, r = W - KNOB;
    const trace = (a, b) => a.map((x, i) => `${i ? "L" : "M"}${X(v, x).toFixed(1)} ${v.y(b[i]).toFixed(1)}`).join("");
    const p = line.mixed ? "" : trace(xs, es);
    for (const a of v.areas) a.setAttribute("d", p && `${p}L${r} ${zero}L${l} ${zero}Z`);
    for (const a of v.lines) a.setAttribute("d", p);
    v.today.setAttribute("d", trace(nx, ns));
    v.up.setAttribute("height", zero);
    v.dn.setAttribute("y", zero);
    v.zero.setAttribute("y1", zero); v.zero.setAttribute("y2", zero);
    const n = X(v, d.spot).toFixed(1);
    v.nowLine.setAttribute("x1", n); v.nowLine.setAttribute("x2", n);
    v.label.textContent = `${d.label} ${price(d.spot, d.spot)}`;
    v.label.setAttribute("x", clamp(Number(n), 52, W - 52));
    v.svg.setAttribute("aria-valuemin", v.x0); v.svg.setAttribute("aria-valuemax", v.x1);
    const limit = (x) => (x === null ? "No limit" : money(x));
    v.dotE.style.display = line.mixed ? "none" : "";
    v.fact.max.textContent = limit(line.max);
    v.fact.max.className = line.max === null || line.max > 0 ? "pos" : "neg";
    v.fact.min.textContent = line.min !== null && line.min >= 0 ? "Nothing" : limit(line.min === null ? null : -line.min);
    v.fact.min.className = "neg";
    if (line.mixed) for (const k of ["exp", "max", "min"]) { v.fact[k].textContent = "–"; v.fact[k].className = ""; }
    place(v);
  }

  // the slider's own place, and the two results there
  function place(v) {
    const { d } = v, moved = at.has(v.key), p = moved ? clamp(at.get(v.key), v.x0, v.x1) : d.spot, x = X(v, p).toFixed(1);
    const e = v.line.f(p), n = moved || !isNum(v.pnl) ? between(d.xs, d.now, p) : v.pnl;
    for (const [m, a, b] of [[v.mark, "x1", "x2"], [v.knob, "cx"], [v.dotE, "cx"], [v.dotN, "cx"]]) { m.setAttribute(a, x); if (b) m.setAttribute(b, x); }
    v.dotE.setAttribute("cy", v.y(e).toFixed(1));
    v.dotE.style.fill = e >= 0 ? "var(--good)" : "var(--critical)";
    v.dotN.setAttribute("cy", v.y(between(d.xs, d.now, p)).toFixed(1));
    const by = (p / d.spot - 1) * 100, move = `${by < 0 ? "−" : "+"}${Math.abs(by).toFixed(2)}%`;
    v.read.replaceChildren(...(moved ? ["If ", el("b", "", `${d.label} is at ${price(p, d.spot)}`), ` (${move})`] : [`${d.label} is at ${price(p, d.spot)}. Drag to try a price.`]));
    v.svg.setAttribute("aria-valuenow", p);
    v.svg.setAttribute("aria-valuetext", `${d.label} at ${price(p, d.spot)}: P and L ${money(n)} now${v.line.mixed ? "" : `, ${money(e)} at expiry`}`);
    v.back.hidden = !moved;
    for (const [k, y] of v.line.mixed ? [["now", n]] : [["now", n], ["exp", e]]) { v.fact[k].textContent = money(y); v.fact[k].className = Math.round(y) < 0 ? "neg" : "pos"; }
  }

  return { make, update };
})();
