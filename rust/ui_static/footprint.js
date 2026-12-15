"use strict";

// Footprint page: volume traded at each price inside each candle, sellers (hit the bid) on the
// left and buyers (lifted the ask) on the right, with imbalances, POC, value area and a plain
// reading of the selected candle. Data: GET /data/footprint (see optionselling/footprint.py).
(function () {
  const byId = (id) => document.getElementById(id);
  const card = byId("fp-chart");
  if (!card) return;
  const SVG_NS = "http://www.w3.org/2000/svg";
  const STORE = "desk.footprint.v1";
  const app = byId("app");
  const st = { code: "", tf: 5, row: "auto", ratio: 3, mode: "bidask", selected: null, data: null,
    timer: null, busy: false, fitKey: "" };
  try { Object.assign(st, JSON.parse(localStorage.getItem(STORE) || "{}"), { selected: null, data: null, timer: null, busy: false, fitKey: "" }); } catch (e) { /* ignore */ }
  const keep = () => {
    try { localStorage.setItem(STORE, JSON.stringify({ code: st.code, tf: st.tf, row: st.row, ratio: st.ratio, mode: st.mode })); } catch (e) { /* ignore */ }
  };

  const compact = (v) => {
    const a = Math.abs(v);
    if (a < 1000) return String(Math.round(v));
    if (a < 100000) return (v / 1000).toFixed(a < 10000 ? 1 : 0).replace(/\.0$/, "") + "k";
    if (a < 10000000) return (v / 100000).toFixed(a < 1000000 ? 2 : 1).replace(/\.?0+$/, "") + "L";
    return (v / 10000000).toFixed(2).replace(/\.?0+$/, "") + "Cr";
  };
  const pct = (v) => { const r = Math.round(v); return (r > 0 ? "+" : r < 0 ? "−" : "") + Math.abs(r) + "%"; };
  const signedCompact = (v) => (v > 0 ? "+" : v < 0 ? "−" : "") + compact(Math.abs(v));
  const decimals = (row) => (row >= 1 && Number.isInteger(row) ? 0 : row >= 0.1 && Math.round(row * 10) === row * 10 ? 1 : 2);
  const price = (v, d) => Number(v).toLocaleString("en-IN", { minimumFractionDigits: d, maximumFractionDigits: d });
  const hhmm = (iso) => String(iso).slice(11, 16);

  function el(name, attrs, parent, text) {
    const n = document.createElementNS(SVG_NS, name);
    for (const k in attrs) n.setAttribute(k, attrs[k]);
    if (text !== undefined) n.textContent = text;
    if (parent) parent.appendChild(n);
    return n;
  }

  // ---------------------------------------------------------------- controls

  function segSelect(id, value, onPick) {
    const box = byId(id);
    box.querySelectorAll("button").forEach((b) => {
      b.setAttribute("aria-pressed", String(b.dataset.v === String(value)));
      b.addEventListener("click", () => {
        box.querySelectorAll("button").forEach((x) => x.setAttribute("aria-pressed", String(x === b)));
        onPick(b.dataset.v);
      });
    });
  }
  segSelect("fp-tf", st.tf, (v) => { st.tf = Number(v); st.selected = null; st.fitKey = ""; keep(); load(); });
  segSelect("fp-mode", st.mode, (v) => { st.mode = v; keep(); draw(); });
  byId("fp-row").value = String(st.row);
  if (!byId("fp-row").value) byId("fp-row").value = "auto";
  byId("fp-row").addEventListener("change", (e) => { st.row = e.target.value; st.fitKey = ""; keep(); load(); });
  byId("fp-ratio").value = String(st.ratio);
  byId("fp-ratio").addEventListener("change", (e) => { st.ratio = Number(e.target.value); keep(); load(); });
  byId("fp-code").addEventListener("change", (e) => { st.code = e.target.value; st.selected = null; st.fitKey = ""; keep(); load(); });

  function fillInstruments(d) {
    const sel = byId("fp-code");
    const opts = d.instruments.map((i) => [i.code, `${i.symbol} · ${i.bars} min`]);
    opts.push(["DEMO", `Demo: ${IXL} futures (practice)`]);
    const html = opts.map(([v, t]) => `<option value="${v.replace(/"/g, "&quot;")}">${t.replace(/</g, "&lt;")}</option>`).join("");
    if (sel.dataset.html !== html) { sel.innerHTML = html; sel.dataset.html = html; }
    sel.value = d.code;
  }

  // ---------------------------------------------------------------- data

  function visibleCount() {
    const w = byId("fp-scroll").clientWidth || 800;
    return Math.max(3, Math.min(30, Math.floor((w - 58 - 66 - 2) / (colWidth() + 6))));   // gutter, axis, gap
  }
  function colWidth() { return st.mode === "bidask" ? 116 : 84; }

  async function load() {
    if (st.busy) return;
    st.busy = true;
    const q = new URLSearchParams({ tf: st.tf, row: st.row, ratio: st.ratio, count: visibleCount() });
    if (st.code) q.set("code", st.code);
    try {
      const res = await fetch("/data/footprint?" + q, { cache: "no-store" });
      const d = await res.json();
      if (!res.ok || d.error) throw new Error(d.error || res.statusText);
      st.data = d;
      st.code = d.code;
      fillInstruments(d);
      draw();
      status(d);
    } catch (err) {
      byId("fp-status").textContent = "Could not load: " + err.message;
      byId("fp-status").className = "status-pill bad";
    } finally {
      st.busy = false;
    }
  }

  function status(d) {
    const pill = byId("fp-status");
    const last = d.candles.length ? d.candles[d.candles.length - 1] : null;
    if (!d.live) { pill.textContent = "Practice data"; pill.className = "status-pill"; }
    else if (last) { pill.textContent = `Live · last ${price(last.c, 2)}`; pill.className = "status-pill ok"; }
    else { pill.textContent = "Waiting for ticks"; pill.className = "status-pill"; }
    byId("fp-sub").textContent = `${d.symbol} · ${d.tf}-minute candles · rows of ${d.row}` + (d.row_auto ? " (auto)" : "")
      + ` · imbalance ${d.ratio}×`;
    byId("fp-live-hint").hidden = d.instruments.length > 0;
  }

  // ---------------------------------------------------------------- chart

  // Each live refresh (every 2 s) redraws the chart: the chart box keeps its scroll, and the page its place.
  function draw() {
    const scroller = byId("fp-scroll");
    const view = st.fitKey, left = scroller.scrollLeft, top = scroller.scrollTop;
    (window.deskKeepPlace || ((fn) => fn))(drawChart)();
    // the same view redrawn: the chart box goes back to where you had scrolled it (a new view is fitted in drawChart)
    if (st.fitKey === view) { scroller.scrollLeft = left; scroller.scrollTop = top; }
  }

  function drawChart() {
    const d = st.data;
    // measured before the old chart goes: an empty chart box would shrink and lose its scroll
    const scrollW = byId("fp-scroll").clientWidth;
    card.replaceChildren();
    if (!d) return;
    const cs = d.candles;
    if (!cs.length) {
      card.innerHTML = '<div class="note fp-empty">No candles yet for this instrument. Footprints fill in as ticks with volume arrive.</div>';
      reading(null, d);
      return;
    }
    const row = d.row, dp = decimals(row);
    const narrow = (scrollW || 800) < 560;
    const rowH = narrow ? 15 : 16;
    const colW = colWidth(), gap = 6, gutter = 58, axisW = 66, top = 22, foot = 4 * 17 + 10;
    let hi = -Infinity, lo = Infinity;
    for (const c of cs) for (const l of c.levels) { hi = Math.max(hi, l.p); lo = Math.min(lo, l.p); }
    const nRows = Math.round((hi - lo) / row) + 1;
    const plotH = nRows * rowH;
    const W = gutter + cs.length * (colW + gap) + axisW, H = top + plotH + foot;
    const svg = el("svg", { viewBox: `0 0 ${W} ${H}`, width: W, height: H, class: "fp-svg", role: "img",
      "aria-label": `Footprint of ${d.symbol}, ${cs.length} candles of ${d.tf} minutes` }, card);
    const yOf = (p) => top + Math.round((hi - p) / row) * rowH;          // top edge of a row
    const xOf = (i) => gutter + i * (colW + gap);
    const yP = (p) => yOf(Math.floor(p / row + 1e-9) * row);              // row holding a raw price
    let maxSide = 1, maxTot = 1, maxDelta = 1;
    for (const c of cs) for (const l of c.levels) {
      maxSide = Math.max(maxSide, l.sell, l.buy);
      maxTot = Math.max(maxTot, l.sell + l.buy);
      maxDelta = Math.max(maxDelta, Math.abs(l.buy - l.sell));
    }
    const sel = st.selected !== null && st.selected < cs.length ? st.selected : cs.length - 1;

    // price grid and axis
    const every = rowH >= 15 ? 1 : 2;
    for (let i = 0; i < nRows; i++) {
      const p = hi - i * row;
      const y = top + i * rowH;
      if (i % every === 0) el("text", { x: W - axisW + 6, y: y + rowH / 2 + 4, class: "fp-axis" }, svg, price(p, dp));
      el("line", { x1: gutter - 4, x2: W - axisW, y1: y, y2: y, class: "fp-grid" }, svg);
    }
    el("line", { x1: gutter - 4, x2: W - axisW, y1: top + plotH, y2: top + plotH, class: "fp-grid" }, svg);

    cs.forEach((c, i) => {
      const x = xOf(i);
      const g = el("g", { class: "fp-col" + (i === sel ? " sel" : ""), tabindex: "0" }, svg);
      el("rect", { x: x - 3, y: 4, width: colW + 6, height: H - 6, rx: 6, class: "fp-colbg" }, g);
      el("text", { x: x + colW / 2, y: 15, class: "fp-time" }, g, hhmm(c.t));
      // candle strip on the left of the column
      const upC = c.c >= c.o;
      const cx = x + 3;
      el("line", { x1: cx, x2: cx, y1: yP(c.h) + 1, y2: yP(c.l) + rowH - 1, class: upC ? "fp-wick up" : "fp-wick dn" }, g);
      const bTop = yP(Math.max(c.o, c.c)), bBot = yP(Math.min(c.o, c.c)) + rowH;
      el("rect", { x: cx - 2.5, y: bTop + 1, width: 5, height: Math.max(2, bBot - bTop - 2), rx: 1, class: upC ? "fp-body up" : "fp-body dn" }, g);
      // value area bar on the right edge
      if (c.va_high !== null) {
        el("rect", { x: x + colW - 3, y: yOf(c.va_high), width: 3, height: yOf(c.va_low) - yOf(c.va_high) + rowH, class: "fp-va" }, g);
      }
      const cellX = x + 9, cellW = colW - 14;
      for (const l of c.levels) {
        const y = yOf(l.p);
        const tot = l.sell + l.buy, delta = l.buy - l.sell;
        const cell = el("g", {}, g);
        el("title", {}, cell, `${price(l.p, dp)} · sellers ${tot ? Math.round(l.sell).toLocaleString("en-IN") : 0}`
          + ` · buyers ${Math.round(l.buy).toLocaleString("en-IN")} · delta ${delta >= 0 ? "+" : "−"}${Math.abs(Math.round(delta)).toLocaleString("en-IN")}`
          + (l.bi ? " · buy imbalance" : "") + (l.si ? " · sell imbalance" : ""));
        if (st.mode === "bidask") {
          const half = cellW / 2;
          el("rect", { x: cellX, y: y + 1, width: half - 1, height: rowH - 2, class: "fp-sell", "fill-opacity": shade(l.sell / maxSide) }, cell);
          el("rect", { x: cellX + half, y: y + 1, width: half - 1, height: rowH - 2, class: "fp-buy", "fill-opacity": shade(l.buy / maxSide) }, cell);
          if (tot > 0) {
            el("text", { x: cellX + half - 5, y: y + rowH / 2 + 4, class: "fp-num end" + (l.si ? " imb-s" : "") }, cell, compact(l.sell));
            el("text", { x: cellX + half, y: y + rowH / 2 + 4, class: "fp-x" }, cell, "×");
            el("text", { x: cellX + half + 5, y: y + rowH / 2 + 4, class: "fp-num" + (l.bi ? " imb-b" : "") }, cell, compact(l.buy));
          }
        } else if (st.mode === "delta") {
          el("rect", { x: cellX, y: y + 1, width: cellW, height: rowH - 2, class: delta >= 0 ? "fp-buy" : "fp-sell",
            "fill-opacity": tot ? shade(Math.abs(delta) / maxDelta) : 0 }, cell);
          if (tot > 0) el("text", { x: cellX + cellW / 2, y: y + rowH / 2 + 4, class: "fp-num mid" + (l.bi ? " imb-b" : l.si ? " imb-s" : "") }, cell, signedCompact(delta));
        } else {
          el("rect", { x: cellX, y: y + 2, width: Math.max(tot ? 1 : 0, cellW * tot / maxTot), height: rowH - 4, class: "fp-vol" }, cell);
          if (tot > 0) el("text", { x: cellX + 3, y: y + rowH / 2 + 4, class: "fp-num" }, cell, compact(tot));
        }
        if (l.p === c.poc) el("rect", { x: cellX - 1, y: y + 0.5, width: cellW + 1, height: rowH - 1, rx: 2, class: "fp-poc" }, cell);
      }
      if (c.unfinished_high) el("text", { x: x + colW / 2, y: yOf(c.levels[0].p) - 3, class: "fp-ua" }, g, "▲ unfinished");
      if (c.unfinished_low) el("text", { x: x + colW / 2, y: yOf(c.levels[c.levels.length - 1].p) + rowH + 10, class: "fp-ua" }, g, "▼ unfinished");
      for (const s of c.stacks) {
        const y1 = yOf(s.high), y2 = yOf(s.low) + rowH;
        el("rect", { x: x + colW, y: y1, width: W - axisW - x - colW, height: y2 - y1, class: "fp-zone " + s.side }, svg);
      }
      // footer
      const fy = top + plotH + 16;
      el("text", { x: x + colW / 2, y: fy, class: "fp-foot" }, g, compact(c.volume));
      el("text", { x: x + colW / 2, y: fy + 17, class: "fp-foot " + (c.delta > 0 ? "pos" : c.delta < 0 ? "neg" : "") }, g, signedCompact(c.delta));
      el("text", { x: x + colW / 2, y: fy + 34, class: "fp-foot " + (c.delta_pct > 0 ? "pos" : c.delta_pct < 0 ? "neg" : "") }, g, pct(c.delta_pct));
      el("text", { x: x + colW / 2, y: fy + 51, class: "fp-foot " + (c.cum_delta > 0 ? "pos" : c.cum_delta < 0 ? "neg" : "") }, g, signedCompact(c.cum_delta));
      const pick = () => { st.selected = i; draw(); };
      g.addEventListener("click", pick);
      g.addEventListener("keydown", (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); pick(); } });
    });
    // footer labels
    const fy = top + plotH + 16;
    [["Volume", 0], ["Delta", 17], ["Delta %", 34], ["Cum Δ", 51]].forEach(([t, dy]) =>
      el("text", { x: 4, y: fy + dy, class: "fp-flabel" }, svg, t));
    // last price
    const last = cs[cs.length - 1].c;
    const ly = yP(last) + rowH / 2;
    el("line", { x1: gutter - 4, x2: W - axisW, y1: ly, y2: ly, class: "fp-last" }, svg);
    el("rect", { x: W - axisW + 1, y: ly - 9, width: axisW - 2, height: 18, rx: 4, class: "fp-lastbox" }, svg);
    el("text", { x: W - axisW + 6, y: ly + 4, class: "fp-lasttext" }, svg, price(last, 2));

    // First draw of a view: show the newest candles and centre the last price.
    const scroller = byId("fp-scroll");
    const key = `${d.code}|${d.tf}|${d.row}`;
    if (st.fitKey !== key) {
      st.fitKey = key;
      scroller.scrollLeft = scroller.scrollWidth;
      scroller.scrollTop = Math.max(0, ly - scroller.clientHeight / 2);
    }
    reading(cs[sel], d, sel === cs.length - 1);
  }

  const shade = (f) => (f <= 0 ? 0 : (0.08 + 0.62 * Math.sqrt(Math.min(1, f))).toFixed(3));

  function reading(c, d, isLast) {
    const title = byId("fp-read-title");
    const list = byId("fp-read");
    list.replaceChildren();
    if (!c) { title.textContent = ""; return; }
    title.textContent = `${hhmm(c.t)}–${hhmm(endClock(c.t, d.tf))} candle` + (isLast && d.live ? " (forming)" : "");
    const dp = decimals(d.row);
    const ohlc = document.createElement("li");
    ohlc.className = "info";
    ohlc.textContent = `Open ${price(c.o, 2)} · High ${price(c.h, 2)} · Low ${price(c.l, 2)} · Close ${price(c.c, 2)} · `
      + `Volume ${Math.round(c.volume).toLocaleString("en-IN")} · POC ${c.poc === null ? "—" : price(c.poc, dp)}`
      + (c.va_high === null ? "" : ` · Value area ${price(c.va_low, dp)}–${price(c.va_high + d.row, dp)}`);
    list.appendChild(ohlc);
    for (const n of c.notes) {
      const li = document.createElement("li");
      li.className = n.tone;
      li.textContent = n.text;
      list.appendChild(li);
    }
  }

  // "HH:MM" of the candle's end, computed on the clock text so time zones never shift it.
  function endClock(t, tf) {
    const h = Number(t.slice(11, 13)), m = Number(t.slice(14, 16)) + tf;
    const hh = (h + Math.floor(m / 60)) % 24, mm = m % 60;
    return `0000-00-00T${String(hh).padStart(2, "0")}:${String(mm).padStart(2, "0")}`;
  }

  // ---------------------------------------------------------------- refresh

  function onPage() { return app.dataset.current === "footprint" && !document.hidden; }
  function schedule() {
    clearTimeout(st.timer);
    st.timer = setTimeout(async () => {
      if (onPage() && st.data && st.data.live) await load();
      schedule();
    }, 2000);
  }
  // shell.js marks the page on #app: load when it is shown.
  new MutationObserver(() => { if (onPage()) load(); }).observe(app, { attributes: true, attributeFilter: ["data-current"] });
  document.addEventListener("visibilitychange", () => { if (onPage()) load(); });
  let resizeT = null;
  window.addEventListener("resize", () => { clearTimeout(resizeT); resizeT = setTimeout(() => { if (onPage()) load(); }, 250); });
  if (onPage()) load();
  schedule();
})();
