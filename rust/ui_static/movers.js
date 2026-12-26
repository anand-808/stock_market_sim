"use strict";

// The live movers on the Breakouts page: every liquid NSE stock that is up 4% or more today, whether it keeps going, and
// how the earlier ones ended. Pure functions, the server's answer in and HTML out (/data/recorder/movers, written by the
// recorder job "movers"); areas.js reads the data and handles the buttons. Loaded before areas.js. See LIVE_MOVERS.md.
(function () {
  const isNum = (v) => typeof v === "number" && Number.isFinite(v);
  const esc = (s) => String(s === null || s === undefined ? "" : s).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c]));
  const n = (v, d = 0) => (isNum(v) ? v.toLocaleString("en-IN", { minimumFractionDigits: d, maximumFractionDigits: d }) : "–");
  const px = (v) => n(v, Math.abs(v) < 1000 && !Number.isInteger(v) ? 2 : 0);
  const sg = (v, d = 1) => (isNum(v) ? `${v > 0 ? "+" : v < 0 ? "−" : ""}${n(Math.abs(v), d)}%` : "–");
  const cls = (v) => (v > 0 ? "pos" : v < 0 ? "neg" : "");
  const plural = (k, one) => `${n(k)} ${k === 1 ? one : one + "s"}`;
  const tag = (t, c = "") => `<span class="tag ${c}">${esc(t)}</span>`;
  const date = (iso, o) => new Date(String(iso).slice(0, 10) + "T00:00:00").toLocaleDateString("en-GB", o);
  const dd = (iso) => `${date(iso, { weekday: "short" })} ${date(iso, { day: "numeric", month: "short" })}`;
  const time = (hm) => { const m = /(?:^|T)(\d\d):(\d\d)/.exec(hm || ""); return m ? `${Number(m[1]) % 12 || 12}:${m[2]} ${Number(m[1]) < 12 ? "AM" : "PM"}` : ""; };
  const crore = (v) => (isNum(v) ? `₹${n(v / 1e7, v < 1e8 ? 1 : 0)} crore` : "–");

  const usual = (m) => `${n(m.times, m.times < 10 ? 1 : 0)}x a usual day`;

  const STATE = { locked: ["At its limit", "warn"], high: ["At its high", "good"], holding: ["Holding", ""], faded: ["Fading", "crit"] };
  const SHOW = [["all", "All"], ["fno", "F&O"], ["big", "10%+"]];
  const fits = { all: () => true, fno: (m) => m.fno, big: (m) => m.pct >= 10 };

  // The test on the 218 F&O stocks (LIVE_MOVERS.md): of those up 4% at 10:15, how many in 100 closed up 5% or more.
  const TESTED = [[2024, 55], [2025, 58], [2026, 55]];

  // from yesterday's close to the day's high: the price now, and where it stood when it was first seen
  function bar(m, most) {
    const x = (v) => Math.min(100, Math.max(0, (v / most) * 100)).toFixed(1), seen = (m.price / m.prev - 1) * 100;
    return `<span class="mv-bar" aria-hidden="true"><span class="hi" style="width:${x(m.high_pct)}%"></span><span class="on" style="width:${x(m.pct)}%"></span><span class="at" style="left:${x(seen)}%"></span></span>`;
  }

  function more(m, c) {
    const s = esc(m.symbol), room = isNum(m.top_pct) ? m.top_pct - m.pct : null;
    const f = (a, b) => `<div><span>${a}</span><b>${b}</b></div>`;
    return `<div class="brk-more"><div class="facts4">
      ${f("First seen", `${time(m.at)} at ${px(m.price)}`)}${f("Since then", `<span class="${cls(m.since_pct)}">${sg(m.since_pct)}</span>`)}
      ${f("Opened", isNum(m.gap_pct) ? `${px(m.open)}, ${sg(m.gap_pct)}` : "–")}${f("Day's high", `${px(m.high)}, ${sg(m.high_pct)}`)}
      ${f("Traded today", `${crore(m.value)}${isNum(m.times) ? `, ${usual(m)}` : ""}`)}${f("Day's limit", isNum(m.top_pct) ? (m.locked ? `${sg(m.top_pct, 0)}, nobody is selling` : `${sg(m.top_pct, 0)}, ${n(Math.max(0, room), 1)}% left`) : "None")}</div>
      <div class="btns"><button type="button" class="main" data-act="chart" data-sym="${s}">Chart</button>${m.fno ? `<button type="button" data-act="chain" data-sym="${s}">Option chain</button>` : ""}</div>${m.fno ? "" : `<p class="note">It has no options, so it can only be bought as a share.</p>`}</div>`;
  }

  function row(m, most, c) {
    const [word, tone] = STATE[m.state] || [m.state, ""], open = c.open === `m:${m.symbol}`, busy = isNum(m.times) && m.times >= 1;
    return `<div class="brk"><button type="button" class="mv" data-row="m:${esc(m.symbol)}" aria-expanded="${open}">
      <span class="mv-id"><span class="nm">${esc(m.symbol)}${m.fno ? tag("F&O") : ""}${tag(word, tone)}${c.tags(m.symbol)}</span><span class="se">${esc(m.sector || m.name)}</span></span>
      <span class="mv-pct"><b class="${cls(m.pct)}">${sg(m.pct)}</b><span>${px(m.last)}</span></span>
      ${bar(m, most)}
      <span class="mv-say">Seen ${time(m.at)}, <span class="${cls(m.since_pct)}">${sg(m.since_pct)}</span> since${busy ? `. ${usual(m)}` : ""}</span></button>${open ? more(m, c) : ""}</div>`;
  }

  const TOP = 15;
  function list(title, note, all, key, most, c) {
    if (!all.length) return "";
    const few = c.every[key] ? all.length : TOP;
    return `<section class="card" data-list="${key}"><div class="brk-head"><div class="h2">${title} <span class="muted">${n(all.length)}</span></div></div><p class="note">${note}</p>
      <div>${all.slice(0, few).map((m) => row(m, most, c)).join("")}${all.length > few ? `<div class="brk brk-all"><button type="button" class="link" data-all="${key}">Show all ${n(all.length)}</button></div>` : ""}</div></section>`;
  }

  function record(v) {
    const t = v.totals, live = (a, what) => (a.early ? `<div class="up-row"><div><b>${what}</b><span class="note">${n(a.kept)} of ${n(a.early)} closed up 5% or more</span></div><div class="dr-r"><b class="${cls(a.after_pct)}">${sg(a.after_pct)}</b><span class="note">after 10:15</span></div></div>` : "");
    const days = v.days.slice(0, 5).map((d) => `<div class="up-row"><div><b>${dd(d.day)}</b><span class="note">${n(d.up5)} stocks closed up 5% or more, ${n(d.up10)} up 10%.${d.early ? ` Of ${n(d.early)} up 4% at 10:15, ${n(d.kept)} did.` : ""}</span></div></div>`).join("");
    return `<section class="card" data-list="record"><div class="brk-head"><div class="h2">Do they keep going?</div>${tag("Not a buy signal", "warn")}</div>
      <p class="note">Of the F&amp;O stocks that were up 4% at 10:15 AM, this many in 100 closed up 5% or more:</p>
      <div>${TESTED.map(([y, k]) => `<div class="pr-r"><span>${y}</span><div class="pr-b"><i style="width:${k * 0.8}%"></i><b>${k} in 100</b></div><span class="pr-n"></span></div>`).join("")}</div>
      <p class="note">But buying them at that moment made only about 0.1% to 0.2% by the close, after costs. Most of the rise is over when a stock shows up here. Stocks outside F&amp;O were not tested this way.</p>
      ${t.days ? `<div class="h2 mv-h">This list so far</div><p class="note">${plural(t.days, "finished day")}, stocks up 4% at 10:15 AM.</p>${live(t.all, "All stocks")}${live(t.fno, "F&O stocks")}<div class="h2 mv-h">Latest days</div>${days}` : `<p class="note">The list keeps its own record from its first full day.</p>`}</section>`;
  }

  // c: {today, live (the market is open), tabs, tags(symbol), show: "all" | "fno" | "big", open: the open row, every: {list: true}}
  function page(v, c) {
    const now = v.day === c.today, live = now && c.live && !v.closed, all = v.moves, big = all.filter(fits.big).length;
    const read = Number(/T(\d\d):(\d\d)/.exec(v.read_at || "") ? RegExp.$1 * 60 + Number(RegExp.$2) : NaN), old = live && isNum(c.min) && c.min - read > 10;
    const lead = !all.length ? (live ? "No stock is up 4% yet" : `No stock was up 4% on ${dd(v.day)}`)
      : live ? `${plural(all.filter((m) => m.pct >= 4).length, "stock")} up 4% or more right now, ${n(big)} of them 10% or more` : `${plural(all.filter((m) => m.pct >= 5).length, "stock")} closed up 5% or more${now ? " today" : ` on ${dd(v.day)}`}, ${n(big)} of them 10% or more`;
    const sub = `${n(v.stocks)} NSE stocks looked at, each with ₹5 crore or more traded on a usual day. ${live ? `Prices from ${time(v.read_at)}, read again every 2 to 3 minutes.` : v.closed ? "Closing prices." : `Last read at ${time(v.read_at)}.`}`;
    const pick = `<div class="seg mv-show" role="group" aria-label="Which stocks">${SHOW.map(([k, t]) => `<button type="button" data-show="${k}" aria-pressed="${c.show === k}">${esc(t)} ${n(all.filter(fits[k]).length)}</button>`).join("")}</div>`;
    const mine = all.filter(fits[c.show] || fits.all), most = Math.max(10, ...mine.map((m) => m.high_pct)) * 1.02;
    const go = mine.filter((m) => m.state !== "faded"), off = mine.filter((m) => m.state === "faded");
    const lists = mine.length ? list(live ? "Moving now" : "Kept their rise", `<span class="mv-key"><i class="on"></i>now</span><span class="mv-key"><i class="hi"></i>day's high</span><span class="mv-key"><i class="at"></i>when first seen</span>`, go, "go", most, c)
      + list(live ? "Fading" : "Gave it back", "They were up 4% or more, then lost half of their best rise or fell under 4%.", off, "off", most, c)
      : `<div class="empty"><b>${all.length ? "None of these right now" : "Nothing to show yet"}</b><span>${all.length ? "Pick All to see the others." : "A stock comes here within about 3 minutes of being up 4%."}</span></div>`;
    return `<section class="card flat"><p class="lead">${lead}</p><p class="sub">${sub}${old ? ` ${tag("Prices are old", "warn")}` : ""}</p></section>${c.tabs}${all.length ? pick : ""}<div class="pl-cols"><div class="pl-col">${lists}</div><div class="pl-col">${record(v)}</div></div>`;
  }
  window.deskMovers = { page };
})();
