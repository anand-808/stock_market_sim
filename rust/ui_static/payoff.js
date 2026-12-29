"use strict";

// The payoff on each open basket of the simulator, index and stock alike, with a slider: move it to see that basket's
// P and L at another price, now and at expiry. The strip of dates under it shows the same for any day till the expiry. The look is the chain basket's (basket.js). It only reads: nothing here
// moves the market, a trade, a stop or a target, and nothing asks the server; the curves come with the book.
// app.js basketCard makes one with make() and hands it every tick with update().
window.deskPayoff = (function () {
  const NS = "http://www.w3.org/2000/svg";
  const W = 340, H = 172, TOP = 8, BASE = 124, RAIL = 141, KNOB = 9;     // the drawing, the slider under it, the price now
  const isNum = (v) => typeof v === "number" && Number.isFinite(v);
  const at = new Map();                    // basket -> the price its slider was left at; gone with the page
  const on = new Map();                    // basket -> the day its strip was left at ("2027-01-01"); none is today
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
    const out = { off, strikes, exact, f: exact ? (x) => raw(x) + off : (x) => between(d.xs, d.exp, x), mixed: new Set(legs.map((l) => l.expiry).filter(Boolean)).size > 1 };
    if (exact && !out.mixed) {
      const up = legs.reduce((a, l) => a + (isNum(l.strike) && l.option_type !== "CE" ? 0 : (l.side === "direct" ? 1 : -1) * Math.abs(l.qty)), 0);
      const ends = [0, ...strikes].map(out.f);
      out.max = up > 0 ? null : Math.max(...ends);
      out.min = up < 0 ? null : Math.min(...ends);
    } else { out.max = isNum(d.max) ? d.max : null; out.min = isNum(d.min) ? d.min : null; }
    return out;
  }

  // ---- a day between today and the expiry: each option's worth at that day's close, with the IV it has now. The same
  // formula and rates as the desk's own curve for now (quant pricing.rs black_76_value; config.rs carry_rate, year_days).

  const RATE = 0.065, YEAR = 365 * 86400000, DAY = 86400000;
  // the normal distribution to 15 digits (Hart's fit, as West gives it)
  function cdf(x) {
    const a = Math.abs(x);
    if (a > 37) return x > 0 ? 1 : 0;
    const e = Math.exp((-a * a) / 2);
    let p;
    if (a < 7.07106781186547) {
      const top = [0.0352624965998911, 0.700383064443688, 6.37396220353165, 33.912866078383, 112.079291497871, 221.213596169931, 220.206867912376];
      const low = [0.0883883476483184, 1.75566716318264, 16.064177579207, 86.7807322029461, 296.564248779674, 637.333633378831, 793.826512519948, 440.413735824752];
      p = (e * top.reduce((s, c) => s * a + c, 0)) / low.reduce((s, c) => s * a + c, 0);
    } else p = e / (a + 1 / (a + 2 / (a + 3 / (a + 4 / (a + 0.65))))) / 2.506628274631;
    return x > 0 ? 1 - p : p;
  }
  const closeOf = (day) => Date.parse(`${day}T15:30:00+05:30`);
  function worth(l, x, ms) {
    if (!isNum(l.strike)) return x;
    const call = l.option_type === "CE", t = (closeOf(l.expiry) - ms) / YEAR;
    if (t <= 0) return Math.max(0, call ? x - l.strike : l.strike - x);
    const f = x * Math.exp(RATE * t), s = l.iv * Math.sqrt(t), d1 = Math.log(f / l.strike) / s + s / 2, d2 = d1 - s;
    return Math.exp(-RATE * t) * (call ? f * cdf(d1) - l.strike * cdf(d2) : l.strike * cdf(-d2) - f * cdf(-d1));
  }
  // the basket's P and L at price x at that moment; `line` holds what is already booked
  const valueOn = (d, line, x, ms) => line.off + d.legs.reduce((a, l) => (l.status === "open" ? a + (l.side === "direct" ? 1 : -1) * Math.abs(l.qty) * (worth(l, x, ms) - l.entry) : a), 0);

  // The days the strip offers: today (which is now), then each day at its close, to the first expiry in the basket that has
  // not passed. On that expiry day only today is left. None when every option has expired, or when the days can't be worked
  // out: a leg without an IV, or one the server prices another way.
  const isoDay = (ms) => new Date(ms + 330 * 60000).toISOString().slice(0, 10);
  const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
  const dayText = (day) => `${Number(day.slice(8))} ${MONTHS[Number(day.slice(5, 7)) - 1]}`;
  function daysOf(d, line) {
    const options = d.legs.filter((l) => l.status === "open" && isNum(l.strike));
    if (!line.exact || !options.length || !isNum(d.start) || options.some((l) => !l.expiry)) return [];
    const today = isoDay(d.start), last = nextExpiry(options, today);
    if (!last) return [];
    // a What-if some days ahead starts at that day, which is not today
    const real = !isNum(d.now_ms) || isoDay(d.now_ms) === today, out = [{ day: today, text: `${dayText(today)}${real ? " (Today)" : ""}`, now: true, end: last === today }];
    if (last === today || options.some((l) => !(l.iv > 0))) return last === today ? out : [];
    for (let t = closeOf(today) + DAY; t < closeOf(last); t += DAY) out.push({ day: isoDay(t), text: dayText(isoDay(t)) });
    out.push({ day: last, text: dayText(last), end: true });
    return out;
  }
  const nextExpiry = (options, today) => options.map((l) => l.expiry).filter((x) => x >= today).sort()[0];

  // The prices the picture and the slider cover: round the strikes, the breakevens and the price now, no wider than the server's curve.
  // The ends are round numbers, so they stay still while the price ticks.
  function range(d, line, held) {
    const least = d.xs[0], most = d.xs[d.xs.length - 1];
    const es = d.xs.map(line.f), even = line.mixed ? [] : d.xs.filter((x, i) => i && es[i] < 0 !== es[i - 1] < 0);
    const near = line.strikes.concat(even).filter((k) => k > least && k < most).concat(d.spot, isNum(held) ? held : d.spot);
    const lo = Math.min(...near), hi = Math.max(...near), pad = Math.max((hi - lo) * (even.length ? 0.3 : 0.45), d.spot * 0.015);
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
    v.back.addEventListener("click", () => { at.delete(key); on.delete(key); draw(v); centre(v, true); });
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

    v.days = el("div", "sl-days");
    v.strip = el("div", "sl-days-strip");
    v.strip.tabIndex = 0;
    v.strip.setAttribute("role", "slider");
    v.strip.setAttribute("aria-label", "Day to test");
    v.days.append(v.strip);
    strip(v);

    v.facts = el("div", "bk-facts");
    v.fact = {};
    for (const [k, t, cls] of [["now", "P and L now", "today"], ["exp", "P and L at expiry", "expiry"], ["max", "Most you can make"], ["min", "Most you can lose"]]) {
      const x = el("div"), name = el("span", "", t);
      if (cls) name.prepend(el("i", cls));
      if (k === "now") v.nowName = name.lastChild;
      v.fact[k] = el("b", "");
      x.append(name, v.fact[k]);
      v.facts.append(x);
    }
    v.note = el("div", "note");
    box.append(head, v.read, v.graph, v.days, v.facts, v.note);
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
      if (e.key === "Escape") { at.delete(v.key); on.delete(v.key); draw(v); centre(v); return; }
      const by = { ArrowLeft: -1, ArrowDown: -1, ArrowRight: 1, ArrowUp: 1, PageDown: -10, PageUp: 10 }[e.key];
      const p = e.key === "Home" ? v.x0 : e.key === "End" ? v.x1 : by && (at.has(v.key) ? at.get(v.key) : v.d.spot) + (by * v.d.spot) / 1000;
      if (p === undefined) return;
      e.preventDefault();
      const r = 10 ** digits(v.d.spot);
      go(clamp(Math.round(p * r) / r, v.x0, v.x1));
    });
  }

  // The strip of days: it slides under a fixed mark in the middle, by finger, mouse, a press on a day or the arrow keys.
  function strip(v) {
    const s = v.strip;
    const middle = (b) => b.offsetLeft + b.offsetWidth / 2 - s.clientWidth / 2;
    v.toDay = (smooth) => { const b = s.children[v.dayAt()]; if (b && s.clientWidth) s.scrollTo({ left: middle(b), behavior: smooth ? "smooth" : "instant" }); };
    v.dayAt = () => Math.max(0, (v.list || []).findIndex((x) => x.day === on.get(v.key)));
    const pick = (i) => {
      const x = v.list && v.list[i];
      if (!x || i === v.dayAt()) return;
      if (x.now) on.delete(v.key); else on.set(v.key, x.day);
      if (v.d) draw(v);
    };
    s.addEventListener("scroll", () => {
      if (!s.clientWidth || !v.list) return;
      let best = 0, off = Infinity;
      [...s.children].forEach((b, i) => { const o = Math.abs(middle(b) - s.scrollLeft); if (o < off) { off = o; best = i; } });
      pick(best);
    }, { passive: true });
    let from = null;
    s.addEventListener("pointerdown", (e) => {
      if (e.pointerType !== "mouse" || e.button) return;     // a finger scrolls it by itself
      from = { x: e.clientX, left: s.scrollLeft, moved: false };
      s.setPointerCapture(e.pointerId);
    });
    s.addEventListener("pointermove", (e) => {
      if (!from) return;
      if (Math.abs(e.clientX - from.x) > 4) { from.moved = true; s.classList.add("drag"); }
      if (from.moved) s.scrollLeft = from.left - (e.clientX - from.x);
    });
    const end = (e) => {
      if (!from) return;
      const { moved } = from;
      from = null;
      s.classList.remove("drag");
      if (moved) { v.toDay(true); return; }
      const hit = [...s.children].findIndex((b) => { const r = b.getBoundingClientRect(); return e.clientX >= r.left && e.clientX <= r.right; });
      if (hit >= 0) { pick(hit); v.toDay(true); }
    };
    s.addEventListener("pointerup", end);
    s.addEventListener("pointercancel", end);
    s.addEventListener("click", (e) => {     // a finger's tap; a mouse press was dealt with above
      const i = e.pointerType === "mouse" ? -1 : [...s.children].indexOf(e.target.closest("span.day"));
      if (i >= 0) { pick(i); v.toDay(true); }
    });
    s.addEventListener("keydown", (e) => {
      const n = v.list ? v.list.length : 0, i = { ArrowLeft: v.dayAt() - 1, ArrowDown: v.dayAt() - 1, ArrowRight: v.dayAt() + 1, ArrowUp: v.dayAt() + 1, Home: 0, End: n - 1 }[e.key];
      if (i === undefined || !n) return;
      e.preventDefault();
      pick(clamp(i, 0, n - 1));
      v.toDay(false);
    });
    // shown again or another width: the day goes back under the mark
    if (window.ResizeObserver) new ResizeObserver(() => v.toDay(false)).observe(s);
  }
  const centre = (v, smooth) => v.toDay(smooth);

  function drawDays(v) {
    const list = v.list, key = list.map((x) => x.text).join();
    v.days.hidden = !list.length;
    if (v.strip.dataset.days !== key) {
      v.strip.dataset.days = key;
      v.strip.replaceChildren(...list.map((x) => { const b = el("span", "day", x.text); if (x.end) b.append(el("i", "", "E")); return b; }));
      v.strip.setAttribute("aria-valuemin", 0);
      v.strip.setAttribute("aria-valuemax", Math.max(0, list.length - 1));
      centre(v);
    }
    const i = v.dayAt();
    [...v.strip.children].forEach((b, k) => b.classList.toggle("on", k === i));
    v.strip.setAttribute("aria-valuenow", i);
    if (list[i]) v.strip.setAttribute("aria-valuetext", `${list[i].text}${list[i].end ? ", expiry" : ""}`);
  }

  // d: { label, spot, start, xs, now, exp, legs, pnl, max, min }, start being the moment `now` is for (ms) and now_ms the real one, or { note } when there is no curve to show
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
    v.read.hidden = v.graph.hidden = v.days.hidden = !show;
    v.facts.hidden = !show;
    v.note.textContent = v.why;
    if (!d) { v.back.hidden = true; v.note.hidden = !v.why || !open; return; }
    v.back.hidden = !(at.has(v.key) || on.has(v.key)) || !open;
    v.note.hidden = !open || !v.why;
    if (!open) { v.late = false; return; }   // closed: nothing is drawn
    v.late = !v.seen;                     // the rest waits until it is on the screen
    if (v.late) return;
    const line = v.line = expiryLine(d);
    if (line.mixed) v.note.textContent = "These expire on different days, so there is no one result at expiry. The line is the P and L on the day you pick.";
    v.list = daysOf(d, line);
    const gone = d.legs.filter((l) => l.status === "open" && l.expiry).map((l) => l.expiry).sort();
    if (gone.length && isNum(d.start) && !nextExpiry(d.legs.filter((l) => l.status === "open" && l.expiry), isoDay(d.start))) v.note.textContent = `These options expired on ${dayText(gone[gone.length - 1])}. They show their last prices until you exit the basket.`;
    v.note.hidden = !v.note.textContent;
    if (on.has(v.key) && !v.list.some((x) => x.day === on.get(v.key))) on.delete(v.key);   // that day has passed
    drawDays(v);
    const pickd = v.list[v.dayAt()];
    v.day = pickd && !pickd.now ? pickd : null;
    v.moment = v.day && closeOf(v.day.day);
    [v.x0, v.x1] = range(d, line, at.get(v.key));
    const pts = d.xs.filter((x) => x > v.x0 && x < v.x1);
    const xs = [...new Set([v.x0, v.x1, ...pts, ...line.strikes.filter((k) => k > v.x0 && k < v.x1)])].sort((a, b) => a - b);
    const es = line.mixed ? [] : xs.map(line.f), nx = [v.x0, ...pts, v.x1], ns = nx.map((x) => between(d.xs, d.now, x));
    const dx = v.day ? xs : nx, ds = v.day ? xs.map((x) => valueOn(d, line, x, v.moment)) : ns;
    const top = Math.max(...es, ...ns, ...ds, 1), low = Math.min(...es, ...ns, ...ds, -1);
    v.y = (p) => TOP + ((top - p) / (top - low)) * (BASE - TOP);
    const zero = v.y(0).toFixed(1), l = KNOB, r = W - KNOB;
    const trace = (a, b) => a.map((x, i) => `${i ? "L" : "M"}${X(v, x).toFixed(1)} ${v.y(b[i]).toFixed(1)}`).join("");
    const p = line.mixed ? "" : trace(xs, es);
    for (const a of v.areas) a.setAttribute("d", p && `${p}L${r} ${zero}L${l} ${zero}Z`);
    for (const a of v.lines) a.setAttribute("d", p);
    const same = v.day && v.day.end && !line.mixed;      // on the expiry day it is the expiry line itself
    v.today.setAttribute("d", same ? "" : trace(dx, ds));
    v.dotN.style.display = same ? "none" : "";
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
    const e = v.line.f(p), n = v.day ? valueOn(d, v.line, p, v.moment) : moved || !isNum(v.pnl) ? between(d.xs, d.now, p) : v.pnl;
    for (const [m, a, b] of [[v.mark, "x1", "x2"], [v.knob, "cx"], [v.dotE, "cx"], [v.dotN, "cx"]]) { m.setAttribute(a, x); if (b) m.setAttribute(b, x); }
    v.dotE.setAttribute("cy", v.y(e).toFixed(1));
    v.dotE.style.fill = e >= 0 ? "var(--good)" : "var(--critical)";
    v.dotN.setAttribute("cy", v.y(v.day ? n : between(d.xs, d.now, p)).toFixed(1));
    const by = (p / d.spot - 1) * 100, move = `${by < 0 ? "−" : "+"}${Math.abs(by).toFixed(2)}%`;
    const when = v.day ? [" on ", el("b", "", dayText(v.day.day))] : [];
    v.nowName.textContent = v.day ? `P and L on ${dayText(v.day.day)}` : "P and L now";
    v.read.replaceChildren(...(moved ? ["If ", el("b", "", `${d.label} is at ${price(p, d.spot)}`), ` (${move})`, ...when] : v.day ? ["If ", el("b", "", `${d.label} is at ${price(p, d.spot)}`), ...when] : [`${d.label} is at ${price(p, d.spot)}. Drag to try a price.`]));
    v.svg.setAttribute("aria-valuenow", p);
    v.svg.setAttribute("aria-valuetext", `${d.label} at ${price(p, d.spot)}: P and L ${money(n)} ${v.day ? `on ${dayText(v.day.day)}` : "now"}${v.line.mixed ? "" : `, ${money(e)} at expiry`}`);
    v.back.hidden = !moved && !v.day;
    for (const [k, y] of v.line.mixed ? [["now", n]] : [["now", n], ["exp", e]]) { v.fact[k].textContent = money(y); v.fact[k].className = Math.round(y) < 0 ? "neg" : "pos"; }
  }

  return { make, update, valueOn, expiryLine };
})();
