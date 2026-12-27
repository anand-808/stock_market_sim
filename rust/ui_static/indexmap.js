"use strict";

// What moves the index: the map on Today (F&O side). Every stock of the index is a box, its size the weight, its colour
// the move, its number the points of the index it adds or takes. /data/index_map is asked only while Today shows it.
// Information only: it explains the move so far. See INDEX_MAP.md. Loaded after shell.js.
(function () {
  const box = document.getElementById("ix-card"), app = document.getElementById("app");
  const isNum = (v) => typeof v === "number" && Number.isFinite(v);
  const esc = (s) => String(s === null || s === undefined ? "" : s).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c]));
  const n = (v, d = 0) => (isNum(v) ? v.toLocaleString("en-IN", { minimumFractionDigits: d, maximumFractionDigits: d }) : "–");
  const sg = (v, d = 1) => (isNum(v) ? `${Number(v.toFixed(d)) > 0 ? "+" : Number(v.toFixed(d)) < 0 ? "−" : ""}${n(Math.abs(v), d)}` : "–");
  const cls = (v) => (v > 0 ? "pos" : v < 0 ? "neg" : "");
  const time = (iso) => { const m = /T(\d\d):(\d\d)/.exec(iso || ""); return m ? `${Number(m[1]) % 12 || 12}:${m[2]} ${Number(m[1]) < 12 ? "AM" : "PM"}` : ""; };
  const dayMon = (iso) => new Date(String(iso).slice(0, 10) + "T00:00:00").toLocaleDateString("en-GB", { day: "numeric", month: "short" });
  const add = (a) => Math.round(a.reduce((x, s) => x + Math.round(s.points * 10), 0)) / 10;   // the sum of what is shown
  const down = (v) => v.stocks.filter((s) => s.points < 0).sort((a, b) => a.points - b.points);
  const up = (v) => v.stocks.filter((s) => s.points > 0).sort((a, b) => b.points - a.points);

  const FULL = 1.5;      // a move of this many % has the full colour
  const NARROW = 620;    // under this width the map shows the biggest ones and one box for the rest
  const RAIL = 960;      // from this width the biggest pulls each way stand beside it
  const BIGGEST = 14;

  const pen = document.createElement("canvas").getContext("2d");
  const wide = (t, z) => { pen.font = `600 ${z}px Inter, system-ui, sans-serif`; return pen.measureText(t).width; };

  // Boxes as square as they can be, biggest first ("squarified"): [{s, x, y, w, h}]
  function boxes(all, w, h) {
    const out = [];
    let a = all.slice(), total = a.reduce((t, s) => t + s.weight, 0), x = 0, y = 0;
    while (a.length && total > 0) {
      const area = w * h, short = Math.min(w, h), deep = (k) => (a.slice(0, k).reduce((t, s) => t + s.weight, 0) / total) * area / short;
      const worst = (k) => { const d = deep(k); return Math.max(...a.slice(0, k).map((s) => { const l = ((s.weight / total) * area) / d; return Math.max(l / d, d / l); })); };
      let k = 1;
      while (k < a.length && worst(k + 1) <= worst(k)) k++;
      const row = a.slice(0, k), d = deep(k), sum = row.reduce((t, s) => t + s.weight, 0);
      let at = 0;
      for (const s of row) {
        const l = (s.weight / sum) * short;
        out.push(w >= h ? { s, x, y: y + at, w: d, h: l } : { s, x: x + at, y, w: l, h: d });
        at += l;
      }
      if (w >= h) { x += d; w -= d; } else { y += d; h -= d; }
      total -= sum;
      a = a.slice(k);
    }
    return out;
  }

  // the biggest name size that fits the box, or a shortened name
  function label(t, w, h) {
    let z = Math.min(16, Math.max(9.5, Math.sqrt(w * h) / 8));
    while (z > 8 && wide(t, z) > w - 8) z -= 0.25;
    let s = t;
    while (s.length > 2 && wide(s + (s === t ? "" : "…"), z) > w - 6) s = s.slice(0, -1);
    return { z, text: s === t ? t : wide(s + "…", z) <= w - 2 ? s + "…" : "", two: h > z * 2.9 };
  }

  function map(v, c) {
    const few = c.width < NARROW, width = c.width >= RAIL ? c.width - 370 : c.width, high = few ? 260 : 384, all = v.stocks;
    const rest = few ? all.slice(BIGGEST) : [];
    const list = rest.length > 1 ? all.slice(0, BIGGEST).concat({ others: rest.length, weight: rest.reduce((t, s) => t + s.weight, 0), points: add(rest) }) : all;
    const cells = boxes(list, width, high).map(({ s, x, y, w, h }) => {
      const across = (q) => `${((q / width) * 100).toFixed(3)}%`, at = `left:${across(x)};top:${y.toFixed(1)}px;width:${across(w)};height:${h.toFixed(1)}px`;
      const l = label(s.others ? `${s.others} others` : s.symbol, w, h), pts = sg(s.points);
      const words = `<span style="font-size:${l.z.toFixed(2)}px">${esc(l.text)}${l.two && l.text ? `<br><i>${pts}</i>` : ""}</span>`;
      if (s.others) return `<button type="button" class="ix-box others" data-ixlist="1" style="${at}">${words}</button>`;
      const k = 0.16 + 0.84 * Math.min(1, Math.abs(s.pct) / FULL);
      const say = `${s.symbol}, weight ${n(s.weight, 2)}%, ${sg(s.pct, 2)}%, ${pts} points`;
      return `<button type="button" class="ix-box ${s.pct >= 0 ? "up" : "dn"}${k > 0.86 ? " strong" : ""}" data-sym="${esc(s.symbol)}" aria-pressed="${c.open === s.symbol}" aria-label="${esc(say)}" title="${esc(say)}" style="${at}"><b style="opacity:${k.toFixed(2)}"></b>${words}</button>`;
    }).join("");
    const key = [-1, -0.45, -0.1, 0.1, 0.45, 1].map((q) => `<i class="${q > 0 ? "up" : "dn"}"><b style="opacity:${(0.16 + 0.84 * Math.abs(q)).toFixed(2)}"></b></i>`).join("");
    return `<div class="ix-map" style="height:${high}px">${cells}</div>${detail(v, c)}<div class="ix-key note">${key}<span>−${FULL}% to +${FULL}%. Box size is weight.</span></div>`;
  }

  function detail(v, c) {
    const s = v.stocks.find((x) => x.symbol === c.open);
    if (!s) return "";
    return `<div class="ix-one"><div class="ix-l"><b>${esc(s.symbol)}</b><b class="${cls(s.points)}">${sg(s.points)} points</b></div>
      <div class="ix-l"><span>Weight ${n(s.weight, 2)}%${s.sector ? `, ${esc(s.sector)}` : ""}</span><span>${n(s.last, 2)}, ${sg(s.pct, 2)}%</span></div>
      <div class="btns"><button type="button" class="main" data-act="chart" data-sym="${esc(s.symbol)}">Chart</button><button type="button" data-act="chain" data-sym="${esc(s.symbol)}">Option chain</button></div></div>`;
  }

  // points taken away against points added
  function tug(v) {
    const all = v.up - v.down, d = down(v).length, u = up(v).length;
    return `<div class="ix-tug"><div class="ix-l"><span>${d} falling</span><span>${u} rising</span></div>
      <div class="ix-bar" aria-hidden="true"><i class="dn" style="flex:${all ? -v.down : 1}"></i><i class="up" style="flex:${all ? v.up : 1}"></i></div>
      <div class="ix-l"><b class="neg">${sg(v.down)} points</b><b class="pos">${sg(v.up)} points</b></div></div>`;
  }

  function row(s, most) {
    return `<button type="button" class="ix-row" data-sym="${esc(s.symbol)}" data-pick="1"><b>${esc(s.symbol)}</b><span>${n(s.weight, 2)}%</span><span class="${cls(s.pct)}">${sg(s.pct, 2)}%</span>
      <span class="ix-line" aria-hidden="true"><i class="${s.points < 0 ? "dn" : "up"}" style="width:${Math.max(1.5, (Math.abs(s.points) / most) * 100).toFixed(1)}%"></i></span><b class="${cls(s.points)}">${sg(s.points)}</b></button>`;
  }
  const most = (v) => Math.max(0.1, ...v.stocks.map((s) => Math.abs(s.points)));

  function side(title, list, total, v) {
    const top = list.slice(0, 4), rest = list.slice(4);
    if (!list.length) return "";
    return `<div class="ix-side"><div class="ix-l"><span>${title}</span><b class="${cls(total)}">${sg(total)}</b></div>${top.map((s) => row(s, most(v))).join("")}
      ${rest.length ? `<div class="ix-l ix-more"><span>${rest.length} other${rest.length > 1 ? "s" : ""}</span><b class="${cls(total)}">${sg(add(rest))}</b></div>` : ""}</div>`;
  }

  function list(v) {
    const all = v.stocks.slice().sort((a, b) => Math.abs(b.points) - Math.abs(a.points) || b.weight - a.weight);
    return `<div class="ix-list"><div class="ix-row ix-top"><span>Stock</span><span>Weight</span><span>Move</span><span></span><span>Points</span></div>${all.map((s) => row(s, most(v))).join("")}
      <div class="ix-l ix-sum"><b>All ${all.length} together</b><b class="${cls(add(all))}">${sg(add(all))} points</b></div></div>`;
  }

  function lead(v) {
    const falls = v.change < 0, l = falls ? down(v) : up(v);
    if (!l.length) return v.open ? "No stock has moved yet." : "";
    const who = l.slice(0, 2).map((s) => esc(s.symbol)).join(" and ");
    return `${who} ${l.length > 1 ? (falls ? "pull" : "push") : falls ? "pulls" : "pushes"} it ${falls ? "down" : "up"} the most.`;
  }

  // v: the server's answer. c: {width (of the card's inside), open: the stock tapped, list: true for the full list, old: seconds since `at`}
  function page(v, c) {
    const name = `<div class="h2" role="heading" aria-level="2">What moves ${esc(v.label || c.label)}</div>`;
    if (!v.ready) {
      const why = v.no_weights ? `The desk has no stock weights for ${esc(c.label)} yet.` : esc(v.why || v.failed || "The desk could not read the prices.");
      return `${name}<p class="note">${why}</p>`;
    }
    const all = v.stocks.length, few = c.width < NARROW, rail = c.width >= RAIL, old = v.open && c.old > 45;
    const tag = old ? `<span class="tag warn">Prices are old</span>` : !v.open ? `<span class="tag">Market closed</span>` : "";
    const sum = add(v.stocks), left = `${esc(v.label)} is ${sg(v.change)} points from its last close, and its ${all} stocks add up to ${sg(sum)}.`;
    const miss = v.missing && v.missing.length ? ` No price for ${v.missing.map(esc).join(", ")}.` : "";
    const nse = v.from_nse && v.from_nse.length ? ` BSE gave no price for ${v.from_nse.length > 3 ? `${v.from_nse.length} stocks` : v.from_nse.map(esc).join(", ")}, so NSE's is used and the sum can be off.` : "";
    const foot = `<p class="note ix-foot">${left}${miss}${nse} It explains the move so far, not the next one. ${v.open ? `${v.exchange === "BSE" ? "BSE prices" : "Prices"} from ${time(v.at)}, read again every ${v.every} seconds.` : "Prices of the last session."} Weights from ${dayMon(v.list_day)}, moved with prices since.</p>`;
    const map_ = c.list ? list(v) : map(v, c);
    const body = !rail || c.list ? `${tug(v)}${map_}` : `<div class="ix-cols"><div>${map_}</div><div class="ix-rail">${tug(v)}${side("Pulling down", down(v), v.down, v)}${side("Pulling up", up(v), v.up, v)}</div></div>`;
    return `<div class="card-head ix-head">${name}<div class="ix-right">${tag}<button type="button" class="link" data-ixlist="${c.list ? "" : "1"}">${c.list ? "Show the map" : `All ${all}${few ? "" : " stocks"}`}</button></div></div><p class="note ix-lead">${lead(v)}</p>${body}${foot}`;
  }

  window.deskIndexMap = { page, boxes, add };
  if (!box) return;

  // ------------------------------------------------------------------ on the page
  const ix = { v: null, open: null, list: false, busy: false, timer: null, got: 0, hold: 0 };
  const KEY = () => (window.DESK && window.DESK.key) || "nifty";
  const NAME = () => (window.DESK && window.DESK.label) || "Nifty";
  const showing = () => app.dataset.current === "today" && app.dataset.area !== "stocks" && document.visibilityState === "visible";
  const inside = () => { const s = getComputedStyle(box); return box.clientWidth - parseFloat(s.paddingLeft) - parseFloat(s.paddingRight); };

  function draw() {
    if (!ix.v || !box.clientWidth) return;
    const on = document.activeElement, was = on && box.contains(on) ? [on.dataset.sym, on.dataset.act, on.dataset.ixlist] : null;
    const html = page(ix.v, { width: inside(), open: ix.open, list: ix.list, label: NAME(), old: (Date.now() - ix.got) / 1000 });
    if (html === ix.html) return;
    ix.html = html;
    const put = () => { box.innerHTML = html; };
    (window.deskKeepPlace ? window.deskKeepPlace(put) : put)();
    if (was) { const b = [...box.querySelectorAll("button")].find((e) => e.dataset.sym === was[0] && e.dataset.act === was[1] && e.dataset.ixlist === was[2]); if (b) b.focus({ preventScroll: true }); }
  }

  async function load() {
    clearTimeout(ix.timer);
    if (!showing() || ix.busy) return;
    ix.busy = true;
    try {
      const res = await fetch(`/data/index_map?index=${KEY()}`, { cache: "no-store" }), v = await res.json();
      if (res.status === 401 && v.login) { window.location.href = "/login"; return; }
      if (!res.ok || v.error) throw new Error(v.error || res.statusText);
      if (!v.ready || !ix.v || v.at !== ix.v.at) ix.got = Date.now();
      // one failed reading leaves the last map up; it says that its prices are old
      if (v.ready || !ix.v || !ix.v.ready) ix.v = v;
    } catch (e) {
      if (!ix.v) ix.v = { ready: false, why: "The desk did not answer. It tries again by itself." };
    } finally {
      ix.busy = false;
    }
    // never swap the boxes under a finger
    const wait = ix.hold - Date.now();
    if (wait > 0) setTimeout(draw, wait); else draw();
    if (showing()) ix.timer = setTimeout(load, ix.v && ix.v.ready ? (ix.v.open ? ix.v.every * 1000 : 60000) : ix.v && ix.v.no_weights ? 600000 : 20000);
  }

  box.addEventListener("pointerdown", () => { ix.hold = Date.now() + 700; });
  box.addEventListener("click", (e) => {
    const b = e.target.closest("button");
    if (!b) return;
    ix.hold = 0;
    if (b.dataset.act) { window.deskStocks.open(b.dataset.sym, b.dataset.act === "chart" ? "graph" : "chain"); return; }
    if (b.dataset.ixlist !== undefined) { ix.list = !!b.dataset.ixlist; ix.open = null; } else if (b.dataset.pick) { ix.list = false; ix.open = b.dataset.sym; } else ix.open = ix.open === b.dataset.sym ? null : b.dataset.sym;
    draw();
  });
  const shown = window.deskOnShow.today;
  window.deskOnShow.today = (...a) => { if (shown) shown(...a); load(); };
  document.addEventListener("desk-area", load);
  document.addEventListener("visibilitychange", load);
  // another width (a turned phone, a scroll bar that comes): the boxes are laid out again
  let last = 0;
  new ResizeObserver(() => { const w = Math.round(box.clientWidth); if (w && w !== last) { last = w; requestAnimationFrame(draw); } }).observe(box);
  load();
})();
