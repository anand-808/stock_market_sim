"use strict";

// The pages of the Stocks area (Breakouts, Option trades), the Models tab, and the overnight cues, dates, option flow
// and trade manager on Today, Market and Algo. They only read what the recorders, the evening stock job and the weekly
// model check wrote (/data/recorder, /data/models, /data/stock_picks, /data/master_manager). A job that has not run yet
// gets a plain "not yet" with what will bring it. Loaded after shell.js and stocks.js.
(function () {
  const byId = (id) => document.getElementById(id);
  const keep = (fn) => (window.deskKeepPlace ? window.deskKeepPlace(fn) : fn)();
  const isNum = (v) => typeof v === "number" && Number.isFinite(v);
  const esc = (s) => String(s === null || s === undefined ? "" : s).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c]));
  const n = (v, d = 0) => (isNum(v) ? v.toLocaleString("en-IN", { minimumFractionDigits: d, maximumFractionDigits: d }) : "–");
  const sg = (v, d = 1, u = "%") => (isNum(v) ? `${v > 0 ? "+" : v < 0 ? "−" : ""}${n(Math.abs(v), d)}${u}` : "–");
  const rs = (v) => (isNum(v) ? `${v < 0 ? "−" : v > 0 ? "+" : ""}₹${n(Math.abs(v))}` : "–");
  const cls = (v) => (v > 0 ? "pos" : v < 0 ? "neg" : "");
  const px = (v) => n(v, Math.abs(v) < 100 ? 2 : 0);
  const pct = (v, d = 0) => (isNum(v) ? `${n(v * 100, d)}%` : "–");
  const plural = (k, one, many) => `${n(k)} ${k === 1 ? one : many || one + "s"}`;
  const phone = () => window.matchMedia("(max-width: 959px)").matches;
  const tag = (t, c = "") => `<span class="tag ${c}">${esc(t)}</span>`;
  const fold = (t, body, open) => `<details class="fold-line" ${open ? "open" : ""}><summary>${t}</summary>${body}</details>`;
  const empty = (b, s) => `<div class="empty"><b>${b}</b><span>${s}</span></div>`;
  const ico = (d) => `<svg class="ico" viewBox="0 0 24 24" aria-hidden="true">${d}</svg>`;

  // India's clock, whatever the reader's own is. A test sets `me.clock` to look at another hour.
  const me = { clock: () => Date.now() };
  const ist = () => { const s = new Date(me.clock() + 330 * 60000).toISOString(); return { day: s.slice(0, 10), min: Number(s.slice(11, 13)) * 60 + Number(s.slice(14, 16)), week: new Date(me.clock() + 330 * 60000).getUTCDay() }; };
  const dayMon = (iso) => new Date(String(iso).slice(0, 10) + "T00:00:00").toLocaleDateString("en-GB", { day: "numeric", month: "short" });
  const dayName = (iso) => new Date(String(iso).slice(0, 10) + "T00:00:00").toLocaleDateString("en-GB", { weekday: "long" });
  const longDay = (iso) => new Date(String(iso).slice(0, 10) + "T00:00:00").toLocaleDateString("en-GB", { day: "numeric", month: "short", year: "numeric" });
  const clock = (iso) => { const m = /T(\d\d):(\d\d)/.exec(String(iso || "")); return m ? `${Number(m[1]) % 12 || 12}:${m[2]} ${Number(m[1]) < 12 ? "AM" : "PM"}` : ""; };
  const inSession = () => { const t = ist(); return t.week >= 1 && t.week <= 5 && t.min >= 555 && t.min < 930; };
  const when = (iso) => { const d = String(iso).slice(0, 10), t = ist().day, a = Math.round((new Date(d) - new Date(t)) / 86400000); return a === 0 ? "today" : a === 1 ? "tomorrow" : a === -1 ? "yesterday" : dayMon(d); };

  async function get(url, body) {
    const o = { cache: "no-store" };
    if (body) Object.assign(o, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
    const res = await fetch(url, o);
    let v = {};
    try { v = await res.json(); } catch (e) { v = { error: res.statusText }; }
    if (res.status === 401 && v.login) { window.location.href = "/login"; throw new Error("login needed"); }
    if (!res.ok || v.error) throw new Error(v.error || res.statusText);
    return v;
  }
  // a part of a page that cannot be read leaves the rest of the page standing
  const soft = (url) => get(url).catch((e) => ({ ready: false, failed: e.message }));

  // ------------------------------------------------------------------ what the stock pages share
  let shared = null;
  async function stockFacts() {
    if (shared && me.clock() - shared.at < 120000) return shared;
    const [cal, costs] = await Promise.all([soft("/data/recorder/calendar"), soft("/data/recorder/costs")]);
    shared = { at: me.clock(), cal, banned: new Set(cal.banned || []), results: new Map((cal.results || []).map((r) => [r.symbol, r])), costs: new Map((costs.stocks || []).map((c) => [c.symbol, c])) };
    return shared;
  }
  function stockTags(sym, f) {
    const out = [];
    if (f.banned.has(sym)) out.push(tag("F&O ban", "warn"));
    const r = f.results.get(sym);
    if (r && r.days_away >= 0 && r.days_away <= 7) out.push(tag(`Results ${dayMon(r.day)}`, "warn"));
    return out.join("");
  }
  // what the desk knows of one stock, for its page (stocks.js): [what, value, "pos" | "neg"]
  me.aboutStock = async function (sym) {
    const [f, l] = await Promise.all([stockFacts(), loadLists()]), out = [];
    for (const [list, word, c] of [[l.up, "jump", "pos"], [l.down, "drop", "neg"]]) {
      const r = list.find((x) => x.instrument === sym);
      if (r) out.push([`Could ${word} in 5 sessions`, `${pct(r.value)}, number ${r.extra.rank} of ${list.length}`, c]);
    }
    const r = f.results.get(sym);
    if (r && r.days_away >= 0) out.push(["Results", dayMon(r.day)]);
    if (f.banned.has(sym)) out.push(["F&O ban", "No new option trade", "neg"]);
    return out;
  };
  const rowsUrl = (target, extra) => `/data/recorder/prediction_rows?model=stock_forecaster&target=${target}&${extra}`;

  // ------------------------------------------------------------------ Breakouts
  const br = { tab: null, dir: "up", open: null, all: { up: false, down: false }, show: "all", data: null };

  async function loadLists() {
    const p = await soft("/data/recorder/picker");
    const f = await stockFacts();
    const out = { p, f, up: [], down: [] };
    if (p.ready && p.day) {
      const q = `from=${p.day}&to=${p.day}&limit=400`;
      const [u, d] = await Promise.all([soft(rowsUrl("close_up_chance", q)), soft(rowsUrl("close_down_chance", q))]);
      const listed = (v) => (v.rows || []).filter((r) => r.extra && isNum(r.extra.rank)).sort((a, b) => a.extra.rank - b.extra.rank);
      out.up = listed(u);
      out.down = listed(d);
    }
    return out;
  }

  function brkMore(r, up, f) {
    const e = r.extra, c = f.costs.get(r.instrument), s = esc(r.instrument);
    return `<div class="brk-more">
      <div class="facts4"><div><span>Expected move</span><b>${isNum(e.move_pct) ? sg((up ? 1 : -1) * Math.abs(e.move_pct)) : "–"}</b></div><div><span>Volume</span><b>${isNum(e.volume_x) ? `${n(e.volume_x, 1)}x usual` : "–"}</b></div>
        <div><span>Chance of the opposite</span><b>${pct(e.against)}</b></div><div><span>Option trading cost</span><b>${c && isNum(c.atm_spread_pct) ? `${n(c.atm_spread_pct, 1)}%${isNum(c.cost_per_lot) ? `, ₹${n(c.cost_per_lot)} a lot` : ""}` : "Not recorded yet"}</b></div></div>
      <div class="btns"><button type="button" class="main" data-act="chain" data-sym="${s}">Option chain</button><button type="button" data-act="chart" data-sym="${s}">Chart</button><button type="button" data-go="optiontrades">Option trades</button></div></div>`;
  }
  function brkRows(list, up, f, few) {
    const top = br.all[up ? "up" : "down"] ? list.length : few || (phone() ? 7 : 10);
    const most = Math.max(0.3, ...list.map((r) => r.value)) * 1.08;
    return `<div class="${up ? "up" : "down"}">${list.slice(0, top).map((r) => {
      const e = r.extra, id = `${up ? "u" : "d"}:${r.instrument}`, open = br.open === id;
      const away = isNum(e.breakout) && isNum(e.close) ? Math.abs(e.breakout / e.close - 1) * 100 : null;
      return `<div class="brk"><button type="button" class="brk-row" data-row="${esc(id)}" aria-expanded="${open}"><span class="no">${e.rank}</span><span><span class="nm">${esc(r.instrument)}${stockTags(r.instrument, f)}</span><span class="se">${esc(e.sector || "")}${isNum(e.close) ? `${e.sector ? ", " : ""}${px(e.close)}` : ""}</span></span>
        <span class="conf"><span class="tr"><span class="fi" style="width:${(r.value / most) * 100}%"></span>${isNum(r.baseline) ? `<span class="us" style="left:${(r.baseline / most) * 100}%"></span>` : ""}</span><b>${pct(r.value)}</b></span>
        <span class="lv">${isNum(e.breakout) ? `<b>${px(e.breakout)}</b>${e.broken ? "broke out" : `${n(away, 1)}% away`}` : ""}</span></button>${open ? brkMore(r, up, f) : ""}</div>`;
    }).join("")}${list.length > top ? `<div class="brk brk-all"><button type="button" class="link" data-all="${up ? "up" : "down"}">Show all ${list.length}</button></div>` : ""}</div>`;
  }

  const BRK_TABS = [["now", "Moving now", "Now"], ["plan", "Today's plan", "Plan"], ["days", "Day by day", "Days"], ["calls", "How past calls did", "Past calls"]];
  const brkTabs = () => `<div class="seg page-tabs four" role="tablist">${BRK_TABS.map(([k, t, p]) => `<button type="button" role="tab" data-tab="${k}" aria-selected="${br.tab === k}">${phone() ? p : t}</button>`).join("")}</div>`;
  const two = (up, down, dir) => (phone() ? (dir === "up" ? up : down) : `<div class="cols">${up}${down}</div>`);
  const pickDir = (a, b) => (phone() ? `<div class="seg half" role="tablist"><button type="button" role="tab" data-dir="up" aria-selected="${br.dir === "up"}">${a}</button><button type="button" role="tab" data-dir="down" aria-selected="${br.dir === "down"}">${b}</button></div>` : "");

  // the morning's plan, how the earlier ones ended (plan.js), and the ranked lists it is picked from
  async function loadPlan() {
    const [plan, cues, d] = await Promise.all([soft("/data/recorder/breakout_plan"), soft("/data/recorder/cues"), loadLists()]);
    return Object.assign(d, { plan, cues });
  }
  function planFacts(d) {
    const t = ist(), c = d.cues || {}, before = t.week >= 1 && t.week <= 5 && t.min < 555;
    return { today: t.day, live: inSession(), before, tabs: brkTabs(), tags: (s) => stockTags(s, d.f), results: d.f.results, banned: d.f.banned, gift: c.ready && c.is_today && c.gift_since_close ? c.gift_since_close.pct : null };
  }
  function drawPlan(d) {
    if (!d.plan.ready) return br.tab === "plan" ? drawLists(d) : `${brkTabs()}${empty("No morning plan yet", d.plan.failed ? `The desk could not read it: ${esc(d.plan.failed)}` : "The evening job writes the first one after the next close.")}`;
    if (br.tab === "days") return window.deskPlan.days(d.plan, planFacts(d));
    const has = new Set(d.plan.plans.concat(d.plan.running).map((p) => p.symbol)), up = d.up.filter((r) => !has.has(r.instrument)), base = (l) => (l[0] && isNum(l[0].baseline) ? `<span class="key"><i></i>any stock: ${pct(l[0].baseline)}</span>` : "");
    const list = (l, isUp, title, note) => (l.length ? `<section class="card"><div class="brk-head"><div class="h2">${title} <span class="muted">${l.length}</span></div>${base(l)}</div><p class="note">${note}</p>${brkRows(l, isUp, d.f, 5)}</section>` : "");
    return window.deskPlan.today(d.plan, planFacts(d), list(up, true, "Watch only", "Could jump, but under 25% sure or below the top 10. In tests, buying such stocks made about nothing."), list(d.down, false, "Could drop", "Stocks to be careful with. There is no sell plan, because almost every one we tested lost money."));
  }

  function drawLists(d) {
    if (!d.p.ready || !(d.up.length || d.down.length)) {
      const why = d.p.failed ? `The desk could not read them: ${esc(d.p.failed)}` : "The model reads every F&amp;O stock after the market closes, ranks the ones that could move big in the next 5 sessions, and logs each call so it can be scored.";
      return `<section class="card flat"><p class="lead">The first lists come after the next close</p></section>${brkTabs()}${empty(d.p.ready ? "Nothing stood out in the latest run" : "No lists yet", why)}`;
    }
    const base = (l) => (l[0] && isNum(l[0].baseline) ? `<span class="key"><i></i>any stock: ${pct(l[0].baseline)}</span>` : "");
    const card = (list, up, title, note) => `<section class="card"><div class="brk-head"><div class="h2">${title} <span class="muted">${list.length}</span></div>${base(list)}</div>${list.length ? brkRows(list, up, d.f) : `<div class="note">No stock stood out this way.</div>`}${note}</section>`;
    const U = card(d.up, true, "Could jump", ""), D = card(d.down, false, "Could drop", `<div class="note">Trust the order here, not the percent. In tests the top of this list said 27% and 15% happened.</div>`);
    const old = Math.round((new Date(ist().day) - new Date(d.p.day)) / 86400000) > 5 ? ` ${tag("Old list", "warn")}` : "";
    return `<section class="card flat"><p class="lead">${plural(d.up.length, "stock")} could jump in the next 5 sessions, ${n(d.down.length)} could drop</p>
      <p class="sub">Ranked by the model's confidence, from ${dayName(d.p.day)}'s close (${dayMon(d.p.day)}).${old} These are forecasts, not trades.</p></section>
      ${brkTabs()}${pickDir(`Could jump ${d.up.length}`, `Could drop ${d.down.length}`)}${two(U, D, br.dir)}`;
  }

  // The yearly test, from STOCK_MODELS.md: top 10 a day against any stock, on years the model had not seen.
  const TESTED = { up: [[2024, 20.7, 13.4], [2025, 15.7, 10.2], [2026, 18.8, 12.0]], down: [[2024, 13.5, 11.0], [2025, 13.0, 8.6], [2026, 14.7, 11.9]] };
  const BIG = "Big means at least 3 normal days' move for that stock, at a close within 5 sessions.";

  async function loadCalls() {
    const p = await soft("/data/recorder/picker");
    const page = async (target) => (await soft(rowsUrl(target, "status=scored&limit=400"))).rows || [];
    const [u, d, u5, d5] = await Promise.all(["close_up_chance", "close_down_chance", "up5_pct", "dn5_pct"].map(page));
    const size = new Map([...u5.map((r) => [`u${r.ref}${r.instrument}`, r]), ...d5.map((r) => [`d${r.ref}${r.instrument}`, r])]);
    const calls = [...u.map((r) => ["u", r]), ...d.map((r) => ["d", r])].filter(([, r]) => r.status === "scored" && r.extra && r.extra.rank <= 10)
      .map(([k, r]) => ({ up: k === "u", r, s: size.get(`${k}${r.ref}${r.instrument}`) })).sort((a, b) => (a.r.day < b.r.day ? 1 : a.r.day > b.r.day ? -1 : a.r.extra.rank - b.r.extra.rank));
    return { p, calls };
  }
  function drawCalls(d) {
    const most = 21;
    const bars = (a, live) => a.map(([y, l, b]) => `<div class="pair"><span class="yr">${y}</span><div class="pbar a"><i style="width:${(l / most) * 72}%"></i><b>${n(l, 1)}%</b></div><div class="pbar b"><i style="width:${(b / most) * 72}%"></i><span>${n(b, 1)}%</span></div></div>`).join("") + live;
    const lists = (d.p.lists || {});
    const live = (k) => { const l = lists[k]; return l && l.n ? `<div class="note">Live so far: ${plural(l.n, "listed call")} scored, ${pct(l.happened)} went big. The model had said ${pct(l.said)}.</div>` : ""; };
    const lg = `<div><span class="lg"><i class="a"></i>Its top 10 each day</span><span class="lg"><i class="b"></i>Any stock</span></div>`;
    const card = (k, t) => `<section class="card"><div class="h2">${t}</div>${lg}<div>${bars(TESTED[k], live(k))}</div></section>`;
    const table = d.calls.length ? `<div class="table-wrap"><table class="plist"><thead><tr><th class="text">Stock</th><th class="text">Call</th><th class="text">It said</th><th class="text">What happened</th><th class="text hide-p">Miss on size</th></tr></thead><tbody>${d.calls.slice(0, br.more ? 60 : 12).map(({ up, r, s }) => {
      const got = s && isNum(s.actual) ? s.actual : null, said = s && isNum(s.value) ? s.value : null;
      return `<tr><td>${esc(r.instrument)}<div class="note">${dayMon(r.day)}</div></td><td>${up ? "Up" : "Down"}</td><td>${pct(r.value)}${said !== null ? `, ${sg(said)}` : ""}</td><td>${got !== null ? `<b class="${cls(got)}">${sg(got)}</b> ` : ""}${r.actual >= 0.5 ? tag("Big move", "good") : tag("No big move")}</td><td class="hide-p">${got !== null && said !== null ? `${n(Math.abs(got - said), 1)} points` : "–"}</td></tr>`;
    }).join("")}</tbody></table></div>${d.calls.length > 12 && !br.more ? `<button type="button" class="link" data-more="1">Show more</button>` : ""}`
      : empty("No live calls scored yet", "Every call is saved from the first evening the model runs. The first results come 5 sessions later.");
    return `<section class="card flat"><p class="lead">The lists beat picking any stock, but most calls still don't come true</p><p class="sub">In 2026, about 19 in 100 of its top calls up went big, against 12 in 100 for any stock.</p></section>${brkTabs()}
      ${pickDir("Went big up", "Went big down")}${two(card("up", "Went big up"), card("down", "Went big down"), br.dir)}
      <div class="note">The bars are test results on years the model had not seen. ${BIG}</div>
      <section class="card"><div class="h2">Latest calls, scored</div>${table}${fold("What the misses are used for", `<p class="note">Every miss is kept with what the model saw that day, so the next retrain learns from it. The full log is on the server.</p>`)}</section>`;
  }

  // the stocks that are up 4% or more today (movers.js)
  async function loadMovers() {
    const [v, f] = await Promise.all([soft("/data/recorder/movers"), stockFacts()]);
    return { v, f };
  }
  function drawMovers(d) {
    if (!d.v.ready) return `<section class="card flat"><p class="lead">The live list starts with the next session</p></section>${brkTabs()}${empty("No stock to show yet", d.v.failed ? `The desk could not read it: ${esc(d.v.failed)}` : "From 9:16 AM it shows every busy NSE stock that is up 4% or more, and follows it to the close.")}`;
    const t = ist();
    return window.deskMovers.page(d.v, { today: t.day, min: t.min, live: inSession(), tabs: brkTabs(), tags: (s) => stockTags(s, d.f), show: br.show, open: br.open, every: br.all });
  }

  async function showBreakouts() {
    const box = byId("brk-page");
    if (!box.innerHTML) box.innerHTML = `<div class="note">Loading…</div>`;
    try {
      // the live list first; the plan where no live list has run yet
      if (!br.tab) { const m = await loadMovers(); if (!br.tab) br.tab = m.v.ready ? "now" : "plan"; }
      const tab = br.tab, d = tab === "now" ? await loadMovers() : tab === "calls" ? await loadCalls() : await loadPlan();
      if (br.tab !== tab) return;
      br.data = d;
      drawBreakouts();
    } catch (e) {
      box.innerHTML = empty("The desk could not read the lists", esc(e.message));
    }
  }
  function drawBreakouts() {
    if (!br.data) return;
    keep(() => { byId("brk-page").innerHTML = br.tab === "now" ? drawMovers(br.data) : br.tab === "calls" ? drawCalls(br.data) : drawPlan(br.data); });
  }
  byId("brk-page").addEventListener("click", async (e) => {
    const b = e.target.closest("button");
    if (!b) return;
    if (b.dataset.tab) { if (br.tab !== b.dataset.tab) { br.tab = b.dataset.tab; br.data = null; await showBreakouts(); } return; }
    if (b.dataset.dir) br.dir = b.dataset.dir;
    else if (b.dataset.show) br.show = b.dataset.show;
    else if (b.dataset.row) br.open = br.open === b.dataset.row ? null : b.dataset.row;
    else if (b.dataset.all) br.all[b.dataset.all] = true;
    else if (b.dataset.more) br.more = true;
    else if (b.dataset.act === "chain") { window.deskStocks.open(b.dataset.sym); return; }
    else if (b.dataset.act === "chart") { window.deskStocks.open(b.dataset.sym, "graph"); return; }
    else return;
    drawBreakouts();
  });


  // ------------------------------------------------------------------ Option trades: today's rule beside the learned ranking
  const BOOKS = { rule: { name: "Today's rule", prefix: "Picker · ", about: "Stocks moving more than usual today, scored by a fixed rule." },
    learned: { name: "Learned ranking", prefix: "Learned picker · ", about: "A model that learned from past picks. Ranked after the last close." } };
  const TRADES = { long_call: "a bought call", long_put: "a bought put", call_debit_spread: "a call spread", put_debit_spread: "a put spread" };
  const tr = { which: "rule", data: null, busy: false };

  async function showTrades(refresh) {
    const box = byId("trd-page");
    if (!box.innerHTML) box.innerHTML = `<div class="note">Loading…</div>`;
    if (tr.busy) return;
    tr.busy = true;
    try {
      // the scan of every F&O stock can take several seconds: the open trades and the saved picks do not wait for it
      const scan = soft("/data/stock_picks" + (refresh ? "?refresh=1" : ""));
      const [lab, log, f] = await Promise.all([soft("/data/simlab?book=stocks"), soft("/data/recorder/picker"), stockFacts()]);
      tr.data = { picks: tr.data ? tr.data.picks : { reading: true }, lab, log, f };
      if (!refresh) drawTrades();
      tr.data.picks = await scan;
      drawTrades();
    } catch (e) {
      box.innerHTML = empty("The desk could not read the picks", esc(e.message));
    } finally {
      tr.busy = false;
    }
  }

  const bookOf = (p) => Object.keys(BOOKS).find((k) => String(p.title || "").startsWith(BOOKS[k].prefix));
  function bookTotals(lab) {
    const all = ((lab.outrights || {}).positions || []).filter(bookOf), out = {};
    for (const k of Object.keys(BOOKS)) {
      const mine = all.filter((p) => bookOf(p) === k);
      out[k] = { mine, open: mine.filter((p) => p.status === "open"), pnl: mine.reduce((s, p) => s + (p.pnl || 0), 0) };
    }
    return out;
  }

  // the legs of one pick (a spread is two positions with one title) as one card
  function openTrades(t) {
    const by = new Map();
    for (const k of Object.keys(BOOKS)) for (const p of t[k].open) {
      const id = `${p.title}|${String(p.opened_at).slice(0, 16)}`;
      if (!by.has(id)) by.set(id, { k, legs: [] });
      by.get(id).legs.push(p);
    }
    return [...by.values()];
  }
  const optName = (i) => `${n(Number(i.strike), Number(i.strike) % 1 ? 2 : 0)} ${String(i.option_type).toUpperCase() === "CE" ? "call" : "put"}`;
  function tradeCard({ k, legs }, f) {
    const [, sym] = legs[0].title.split(" · "), up = (legs[0].advice || {}).side !== "down", pnl = legs.reduce((s, p) => s + p.pnl, 0);
    const p = legs[0], one = legs.length === 1, c = f.costs.get(sym);
    const at = one && isNum(p.sl_price) && isNum(p.target_price) ? Math.min(100, Math.max(0, ((p.last - p.sl_price) / (p.target_price - p.sl_price)) * 100)) : null;
    const meter = at === null ? "" : `<div class="apos-meter"><div class="apos-track"><span class="apos-mark" style="left:${at.toFixed(1)}%"></span></div><div class="apos-ends"><span class="neg">Stop ₹${px(p.sl_price)}</span><span class="pos">Target ₹${px(p.target_price)}</span></div></div>`;
    return `<article class="apos"><div class="apos-top"><div class="apos-name" role="button" tabindex="0" data-chain="${esc(sym)}" aria-label="Option chain of ${esc(sym)}"><b>${esc(sym)}</b> <span class="chev"></span> <span class="apos-dir ${up ? "up" : "down"}">${up ? "Up" : "Down"}</span><div class="note">${legs.map((x) => `${x.side === "buy" ? "Buy" : "Sell"} ${optName(x.instrument)}, ₹${n(x.entry, 2)} now ₹${n(x.last, 2)}`).join("<br>")}</div></div>
      <div class="apos-pnl ${cls(pnl)}">${rs(pnl)}</div></div>${meter}
      <div class="costline">Cost to trade: ${c && isNum(c.cost_per_lot) ? `₹${n(c.cost_per_lot)} a lot, ${n(c.atm_spread_pct, 1)}% of the price` : "guessed, not recorded yet"}</div>
      <div class="note">${BOOKS[k].name}, ${n(p.qty)} shares, opened ${when(p.opened_at)}</div></article>`;
  }

  // The open trades, one fold for each ranking: its count, how many lose and what they come to are in its row.
  function openFolds(open, f) {
    const sum = (x) => x.legs.reduce((s, p) => s + (p.pnl || 0), 0), had = (k) => { const d = byId("trd-page").querySelector(`details[data-open-book="${k}"]`); return !!(d && d.open); };
    return Object.keys(BOOKS).map((k) => {
      const mine = open.filter((x) => x.k === k), total = mine.reduce((s, x) => s + sum(x), 0), lose = mine.filter((x) => sum(x) < 0).length;
      if (!mine.length) return "";
      return `<details class="fold-line" data-open-book="${k}" ${had(k) ? "open" : ""}><summary><span>${BOOKS[k].name} <span class="muted">${n(mine.length)} open, ${n(lose)} at a loss</span></span><span class="fold-sum ${cls(total)}">${rs(total)}</span></summary><div class="apos-grid">${mine.map((x) => tradeCard(x, f)).join("")}</div></details>`;
    }).join("");
  }

  function pickRow(p, k, f, both) {
    const c = p.choice || {}, trade = c.trade && c.trade !== "none", z = p.size || {};
    const legs = trade ? (c.legs || []).map((l) => `${l.side === "buy" ? "Buy" : "Sell"} ${optName(l)} at ₹${n(l.price, 2)}`).join(", ") : "";
    const cost = f.costs.get(p.symbol);
    const facts = [trade && z.lots ? plural(z.lots, "lot") : "", trade && isNum(z.risk) ? `risk ₹${n(z.risk)}` : "", cost && isNum(cost.atm_spread_pct) ? `costs ${n(cost.atm_spread_pct, 1)}% to trade` : ""].filter(Boolean).join(", ");
    const why = [...(p.blocked || []), !trade && c.reason ? c.reason : ""].filter(Boolean).join("; ");
    return `<div class="pk"><span class="no">${p.rank}</span><div class="pk-main" role="button" tabindex="0" data-chain="${esc(p.symbol)}" aria-label="Option chain of ${esc(p.symbol)}"><div class="nm">${esc(p.symbol)} <span class="chev"></span> <span class="apos-dir ${p.direction}">${p.direction === "up" ? "Up" : "Down"}</span>${both.has(p.symbol) ? tag("In both") : ""}${stockTags(p.symbol, f)}</div>
      ${legs ? `<div class="pk-legs">${esc(legs)}${p.expiry ? `, ${dayMon(p.expiry)}` : ""}</div>` : ""}<div class="note">${esc(why ? `No trade: ${why}` : facts)}</div></div>
      ${p.can_trade ? `<button type="button" class="chain-bs buy" data-trade="${esc(p.symbol)}" data-ranking="${k}">Trade</button>` : ""}</div>`;
  }
  function loggedRow(x, f, both) {
    const up = x.side > 0;
    return `<div class="pk"><span class="no">${x.rank}</span><div class="pk-main" role="button" tabindex="0" data-chain="${esc(x.symbol)}" aria-label="Option chain of ${esc(x.symbol)}"><div class="nm">${esc(x.symbol)} <span class="chev"></span> <span class="apos-dir ${up ? "up" : "down"}">${up ? "Up" : "Down"}</span>${both.has(x.symbol) ? tag("In both") : ""}${stockTags(x.symbol, f)}</div>
      <div class="note">${isNum(x.close) ? `closed at ${px(x.close)}` : ""}${isNum(x.atr) ? `, a normal day is ${px(x.atr)}` : ""}</div></div></div>`;
  }
  // How the picks have done, both rankings on the same yardstick (the standard trade on the stock, in R).
  function soFar(log, k) {
    const list = ((log.so_far || {})[k === "rule" ? "picker_rule" : "picker_learned"] || []).slice(0, 1)[0];
    if (!list || !list.n) return `<span class="note">No picks scored yet. The first take 5 sessions.</span>`;
    return `<span class="note">${pct(list.won)} of its ${esc(list.picks)} picks won, ${sg(list.mean_r, 2, "R")} each on average (${n(list.n)} picks since ${dayMon(list.since)})</span>`;
  }

  function drawTrades() {
    const { picks, lab, log, f } = tr.data, t = bookTotals(lab), learned = picks.learned || {};
    const any = t.rule.mine.length + t.learned.mine.length, total = t.rule.pnl + t.learned.pnl;
    const s = picks.settings || {}, every = !picks.reading && s.every_pick !== 0;
    const lead = !any ? "No stock option trades yet" : Math.abs(total) < 1 ? "Stock options are level so far" : `Stock options are ${total > 0 ? "up" : "down"} ₹${n(Math.abs(total))} so far`;
    const open = openTrades(t), count = (k) => ({ open: open.filter((x) => x.k === k).length, done: new Set(t[k].mine.filter((p) => p.status !== "open").map((p) => p.title + String(p.opened_at).slice(0, 16))).size });
    const tiles = Object.keys(BOOKS).map((k) => `<div><span class="eyebrow">${BOOKS[k].name}</span><span class="v ${cls(t[k].pnl)}">${t[k].mine.length ? rs(t[k].pnl) : "–"}</span><span class="note">${t[k].mine.length ? `${n(count(k).open)} open, ${n(count(k).done)} closed` : "Nothing opened yet"}</span>${soFar(log, k)}</div>`).join("");
    // with the broker: each ranking's picks with their option trades. Without: the picks the evening job logged.
    const live = !!picks.live;
    const rule = live ? picks.picks || [] : log.rule || [], model = live && learned.ready ? learned.picks || [] : log.learned || [];
    const names = new Set(rule.map((p) => p.symbol)), both = new Set(model.map((p) => p.symbol).filter((s) => names.has(s)));
    const list = (k, rows, isLive) => `<section class="card"><div class="card-head"><div><div class="h2">${BOOKS[k].name} <span class="muted">${rows.length || ""}</span></div><div class="note">${BOOKS[k].about}</div></div></div>${rows.length
      ? `<div>${rows.map((p) => (isLive ? pickRow(p, k, f, both) : loggedRow(p, f, both))).join("")}</div>` : `<div class="note">${k === "learned" && live && learned.why ? esc(learned.why) : "No picks right now."}</div>`}</section>`;
    const L = list("rule", rule, live), R = list("learned", model, live && !!learned.ready);
    const none = !rule.length && !model.length;
    const sw = phone() && !none ? `<div class="seg half" role="tablist">${Object.keys(BOOKS).map((k) => `<button type="button" role="tab" data-book="${k}" aria-selected="${tr.which === k}">${BOOKS[k].name}</button>`).join("")}</div>` : "";
    const hint = live ? `Read at ${clock(picks.at)} from ${n(picks.scanned)} F&amp;O stocks. ${both.size ? `${plural(both.size, "stock")} on both lists.` : ""}`
      : `${esc(picks.reading ? "Reading the option trade for each pick…" : picks.failed || picks.hint || "Connect INDstocks in Settings to see the option trade for each pick.")}${none ? "" : ` These are the picks saved on ${dayMon(log.day)}.`}`;
    const inp = (id, label, v, a) => `<label class="inp"><span>${label}</span><input id="sp-${id}" type="number" ${a} value="${esc(v)}"></label>`;
    const html = `<section class="card flat"><p class="lead">${lead}</p><p class="sub">Simulator only. Two ways of picking run side by side, each with its own book, so you can see which one earns its place.${every ? " Every trading day at 9:20 one lot of each pick opens by itself, with no limit on how many." : ""}</p></section>
      <div class="bk">${tiles}</div>
      <div class="note">The percentages follow every pick with the same simple trade on the stock: stop one normal day away, target two, out after 5 sessions. 1R is what it risks. Neither ranking has passed the strategy reviewer, so neither can place real orders.</div>
      ${open.length ? `<section class="card"><div class="card-head"><div class="h2">Open now <span class="muted">${open.length}</span></div><button type="button" class="quiet" data-go="simulation">${window.DESK_GUEST ? "Simulation" : "Manage"}</button></div>${openFolds(open, f)}</section>` : ""}
      <div class="brk-head"><div><div class="h2">Latest picks</div><div class="note">${hint}</div></div>${live ? `<button type="button" class="quiet" data-scan="1">Scan now</button>` : ""}</div>
      ${none ? picks.reading ? "" : empty("No picks yet", "The rule needs INDstocks connected. The learned ranking runs after the market closes.") : sw + (phone() ? (tr.which === "rule" ? L : R) : `<div class="cols">${L}${R}</div>`)}
      ${isNum(s.bucket) ? `<section class="card">${fold("How many to take", `<div class="seg half" id="sp-every"><button type="button" data-every="1" aria-pressed="${every}">Every pick, one lot</button><button type="button" data-every="0" aria-pressed="${!every}">Within limits</button></div>
        <div class="note">${every ? `Each trade closes at its stop or target, or after ${n(s.hold_days || 5)} sessions. A two-part trade has no stop and closes after its sessions. Stocks in the F&amp;O ban list or with results due are left out.` : "Nothing opens by itself. You open a pick with Trade, sized to these limits."}</div><div class="sc-controls" ${every ? "hidden" : ""}>${inp("bucket", "Money in each book, ₹", s.bucket, 'min="0" step="1000"')}${inp("risk", "Risk per trade, %", s.risk_pct, 'min="0" max="10" step="0.1"')}${inp("maxopen", "Open trades, most", s.max_open, 'min="1" step="1"')}${inp("persector", "Per sector, most", s.per_sector, 'min="1" step="1"')}${inp("topn", "Picks shown", s.top_n, 'min="1" max="30" step="1"')}<button type="button" data-save="1">Save</button></div><div class="note" id="sp-settings-note"></div>`, byId("sp-bucket") && byId("sp-bucket").closest("details").open)}</section>` : ""}`;
    keep(() => { byId("trd-page").innerHTML = html; });
  }

  async function saveBooks(settings) {
    try {
      await get("/data/stock_picks", Object.assign({ action: "settings" }, settings));
      await showTrades(false);
      byId("sp-settings-note").textContent = "Saved.";
    } catch (err) { byId("sp-settings-note").textContent = err.message; }
  }
  byId("trd-page").addEventListener("keydown", (e) => { if ((e.key === "Enter" || e.key === " ") && e.target.dataset.chain) { e.preventDefault(); e.target.click(); } });
  byId("trd-page").addEventListener("click", async (e) => {
    const b = e.target.closest("button"), at = e.target.closest("[data-chain]");
    if (!b && at) window.deskStocks.open(at.dataset.chain, "chain");
    if (!b) return;
    if (b.dataset.book) { tr.which = b.dataset.book; drawTrades(); return; }
    if (b.dataset.scan) { b.disabled = true; b.textContent = "Scanning…"; await showTrades(true); return; }
    if (b.dataset.every) { await saveBooks({ every_pick: Number(b.dataset.every) }); return; }
    if (b.dataset.save) {
      await saveBooks({ bucket: byId("sp-bucket").value, risk_pct: byId("sp-risk").value, max_open: byId("sp-maxopen").value, per_sector: byId("sp-persector").value, top_n: byId("sp-topn").value });
      return;
    }
    if (!b.dataset.trade) return;
    const k = b.dataset.ranking, src = k === "rule" ? tr.data.picks.picks : tr.data.picks.learned.picks, p = src.find((x) => x.symbol === b.dataset.trade);
    // the same order box as everywhere else, filled with the pick's trade; it lands in that ranking's own book
    const legs = (p.choice.legs || []).map((l) => ({ instrument: l.instrument, side: l.side, units: p.size.lots }));
    const label = p.choice.trade.replace(/_/g, " ");
    window.deskTrade.openStock({ legs, lot: p.lot_size, title: `${p.symbol}: ${TRADES[p.choice.trade] || label}`, source: "pick", holding: "swing", trailing: false,
      tradeTitle: `${BOOKS[k].prefix}${p.symbol} · ${p.sector} · ${label}`, advice: { via: k === "rule" ? "picker" : "learned picker", why: p.why, side: p.direction } });
  });

  // ------------------------------------------------------------------ Models
  const md = { open: null, data: null, card: null };
  const GROUPS = { Market: "Reading the market", Trades: "Picking and managing trades", Stocks: "Stocks", Prices: "Pricing options" };
  // The new models have no usual score yet: their live record is said in words. `l`: /data/recorder/picker, `m`: the trade manager.
  const LIVE = {
    stock_forecaster(l) { const u = (l.lists || {}).up, d = (l.lists || {}).down; return u && u.n ? `Live: ${pct(u.happened)} of its up calls and ${pct((d || {}).happened)} of its down calls went big (${n(u.n + ((d || {}).n || 0))} scored)` : "In tests 18.8% of its top 10 up went big, against 12.0% of all stocks (2026)"; },
    picker_learned(l) { const a = ((l.so_far || {}).picker_learned || [])[0], b = ((l.so_far || {}).picker_rule || [])[0]; return a && a.n ? `Live: ${sg(a.mean_r, 2, "R")} a pick, today's rule ${b ? sg(b.mean_r, 2, "R") : "–"} (${n(a.n)} picks)` : "Better than today's rule in every test year, but it could still be luck"; },
    master_manager(l, m) { return m && m.closed && m.closed.trades ? `Live: ${sg(m.closed.manager_r, 1, "R")} with its advice, ${sg(m.closed.today_r, 1, "R")} as traded (${plural(m.closed.trades, "closed trade")})` : "Cut losses in tests, but did not pass the reviewer"; },
  };
  // the last field: a stock model
  const LEFT_OUT = [["Stock forecasts added up into Nifty", "No better than the index model alone"],
    ["Chart picture model", "Weaker than the stock forecaster, and added nothing to it", true], ["Half size on bank results nights", "Only 17 such nights since 2024, too few to trust"]];

  const show = (v, u) => (!isNum(v) ? "–" : u === "%" ? pct(v).replace("-", "−") : u === "x" ? `${n(v, 1)}x` : u === "R" ? sg(v, 2, "R") : n(v, 2));
  const losing = (s) => !!s && s.unit === "R" && isNum(s.value) && s.value < 0;
  function mark(state, s) {
    if (state === "drifted") return tag("Drifted", "crit");
    if (state === "watch") return tag("Weaker than usual", "warn");
    if (state === "off") return tag("Switched off");
    if (state === "steady") return losing(s) ? tag("Usual range, losing", "warn") : tag("As good as usual", "good");
    return tag("No score yet");
  }
  // where a score stands: red below its worst past stretch, yellow below 19 in 20 of them, green above, a tick at its usual
  function strip(v, mid, line, floor) {
    const a = Math.min(floor, v), b = Math.max(mid, v), sp = b - a || 1, lo = a - sp * 0.14, hi = b + sp * 0.18, x = (t) => ((t - lo) / (hi - lo)) * 100;
    return `<div class="strip" aria-hidden="true"><span class="z c" style="left:0;width:${x(floor)}%"></span><span class="z w" style="left:${x(floor)}%;width:${x(line) - x(floor)}%"></span><span class="z g" style="left:${x(line)}%;right:0"></span><span class="us" style="left:${x(mid)}%"></span><span class="nw" style="left:${x(v)}%"></span></div>`;
  }
  const hasBand = (s) => !!s && [s.value, s.middle, s.line, s.floor].every(isNum);
  const said = (key) => (LIVE[key] ? LIVE[key](md.data.log, md.data.mm) : "");
  function mrow(m) {
    const s = m.score;
    return `<button type="button" class="mrow" data-model="${esc(m.key)}"><span><span class="nm">${esc(m.name)}</span><br><span class="q">${esc(m.question)}</span></span>
      ${hasBand(s) ? strip(s.value, s.middle, s.line, s.floor) : `<span class="nostrip">${esc(said(m.key) || m.why || "Learns its usual score from its first live weeks")}</span>`}
      <span class="rt">${m.mark && !hasBand(s) ? tag(m.mark) : mark(m.state, s)}${hasBand(s) ? `<span class="nw2">now ${show(s.value, s.unit)}, usual ${show(s.middle, s.unit)}</span>` : ""}</span><span class="chev"></span></button>`;
  }

  // What the models say now, in words a person can act on. Only the ones whose output reads on its own.
  const onStocks = () => byId("app").dataset.area === "stocks";
  function saysNow() {
    const m = onStocks() ? {} : md.data.market || {}, out = [], p = md.data.log;
    const add = (say, so, from, go, label) => out.push(`<div class="say"><p>${say}</p><span class="so">${so}</span><div class="ft"><span>${from}</span><button type="button" class="link" data-go="${go}">${label}</button></div></div>`);
    const v = m.volatility, move = (x) => `${n(x * Math.sqrt((v.sessions || 1) / 252) * 100, 1)}%`, ix = window.IXL || "Nifty";
    if (v && isNum(v.to_expiry)) {
      const by = v.expiry ? `by ${dayMon(v.expiry)}` : `in the next ${plural(v.sessions || 1, "session")}`;
      if (isNum(v.iv)) add(v.iv > v.to_expiry ? "Options look dearer than the move we expect" : "Options look cheap for the move we expect", `The model sees ${esc(ix)} moving about ${move(v.to_expiry)} ${by}. Option prices allow for ${move(v.iv)}.`, "Volatility forecast", "strategies", "Strategies");
      else add(`${esc(ix)} may move about ${move(v.to_expiry)} ${by}`, `${isNum(v.realized_20) ? (v.to_expiry > v.realized_20 ? "That is livelier than the last 20 days." : "That is quieter than the last 20 days.") : ""} It compares this with option prices when live prices are on.`, "Volatility forecast", "strategies", "Strategies");
    }
    const r = m.regime;
    if (r && r.regime) add(`The market is ${esc(r.regime)}`, r.regime === "calm" ? "Strategies that sell options suit days like this." : r.regime === "stressed" ? "Selling options is riskier on days like this." : `The model is ${pct(r.probability)} sure.`, "Market regime", "strategies", "Strategies");
    const g = m.gap && m.gap.quantiles_pct;
    if (g) add(`${esc(ix)} should open between ${sg(g.q05)} and ${sg(g.q95)}`, "9 in 10 nights like this one opened there.", "Overnight gap", "today", "Today");
    const l = onStocks() ? md.data.lists : null;
    if (l && (l.up.length || l.down.length)) add(`${plural(l.up.length, "stock")} could jump and ${n(l.down.length)} could drop`, l.up.length > 1 ? `${esc(l.up[0].instrument)} and ${esc(l.up[1].instrument)} are on top of the list.` : `From ${dayMon(p.day)}'s close.`, "Stock forecaster", "breakouts", "Breakouts");
    if (onStocks()) {
      const s6 = ((md.data.algo || {}).sims || []).find((s) => s.id === "s6"), open = s6 ? (s6.positions || []).length : 0;
      if (s6) add(open ? `The stock algo holds ${plural(open, "trade")}` : "The stock algo holds nothing now", `Its Profile 6 is ${Math.abs(s6.net || 0) < 1 ? "level" : `${s6.net > 0 ? "up" : "down"} ₹${n(Math.abs(s6.net))}`} on ${plural(s6.trades || 0, "closed trade")}.`, "Stock algo", "stockalgo", "Stock algo");
    }
    const f = m.fall;
    if (f && f.is_fall && f.text) add(esc(f.text), `Nifty moved ${sg(f.move_pct, 1)} on the day.`, "Fall response", "market", "Market");
    return out.slice(0, 3).join("");
  }

  async function showModels() {
    const box = byId("models-page");
    if (!box.innerHTML) box.innerHTML = `<div class="note">Loading…</div>`;
    try {
      const [list, desk, lists, mm, algo] = await Promise.all([get("/data/models/list"), soft("/data/models"), loadLists(), soft("/data/master_manager"), soft("/data/recorder/stock_algo")]);
      md.data = { list, market: desk.market, lists, log: lists.p, mm, algo };
      drawModels();
    } catch (e) {
      box.innerHTML = empty("The desk could not read the models", esc(e.message));
    }
  }
  function drawModels() {
    // each side lists the models that trade or read its own market
    const { list } = md.data, stocks = onStocks(), all = (list.models || []).filter((m) => (m.group === "Stocks") === stocks), run = all.filter((m) => m.used), off = all.filter((m) => !m.used);
    const c = { drifted: run.filter((m) => m.state === "drifted").length, watch: run.filter((m) => m.state === "watch").length }, bad = [c.drifted ? `${c.drifted} drifted` : "", c.watch ? `${c.watch} weaker than usual` : ""].filter(Boolean).join(", ") || "none drifted";
    const checked = list.checked_at ? `Last checked ${when(list.checked_at)}, every Saturday, against how each one usually does.` : "Checked every Saturday against how each one usually does. The first live check is still to come, so these scores are from past data.";
    const says = saysNow();
    const of = (run.find((m) => m.score) || { score: {} }).score.of || "Nifty 50";
    const grp = (g) => { const l = run.filter((m) => m.group === g).sort((a, b) => losing(b.score) - losing(a.score)); return l.length ? `<section class="card mlist"><div class="card-head"><div class="h2">${GROUPS[g] || esc(g)}</div>${g === "Trades" ? `<span class="note">Average result of a trade. 1R is what it risks at its stop.</span>` : ""}</div>${l.map(mrow).join("")}</section>` : ""; };
    const left = [...off.map((m) => [m.name, m.why, m.key]), ...LEFT_OUT.filter((x) => !!x[2] === stocks).map(([a, b]) => [a, b])];
    const groups = [...new Set([...Object.keys(GROUPS), ...run.map((m) => m.group)])];
    keep(() => {
      byId("models-page").innerHTML = `${says ? `<section class="card flat"><p class="lead">What the models say now</p></section><div class="says">${says}</div>` : ""}
      <section class="card flat"><p class="lead">${stocks ? "Stock models" : "All models"}: ${n(run.length)} running, ${bad}</p><p class="sub">${checked}${stocks ? "" : ` These figures are for ${esc(of)}.`} Tap a model to see how it works.</p></section>
      ${run.some((m) => hasBand(m.score)) ? `<div class="legend3"><div>${strip(0.9, 0.7, 0.3, 0.1)}<p><b>Green:</b> as good as usual. The line is its usual score.</p></div><div>${strip(0.2, 0.7, 0.3, 0.1)}<p><b>Yellow:</b> weaker than 19 in 20 past stretches.</p></div><div>${strip(0.02, 0.7, 0.3, 0.1)}<p><b>Red:</b> worse than ever, two weeks running. That is drift.</p></div></div>` : ""}
      ${groups.map(grp).join("")}
      <section class="card leftout">${fold(`<span>Tried and left out <span class="muted">${left.length}</span></span>`, left.map(([a, b, k]) => { const s = `<b>${esc(a)}</b><span>${esc(b)}</span>`; return k ? `<button type="button" class="ln2" data-model="${esc(k)}">${s}<span class="chev"></span></button>` : `<div class="ln2">${s}</div>`; }).join(""))}</section>`;
    });
  }

  function pathChart(b) {
    const P = (b.path || []).filter((p) => isNum(p[1])), u = b.unit;
    if (P.length < 3) return "";
    const W = phone() ? 358 : 560, H = 190, L = 4, R = 78, T = 12, B = 24, vs = P.map((p) => p[1]).concat([b.floor, b.middle, b.value]), lo = Math.min(...vs), hi = Math.max(...vs), pad = (hi - lo) * 0.1 || 1;
    const y = (v) => T + ((hi + pad - v) / (hi - lo + 2 * pad)) * (H - T - B), x = (i) => L + (i / (P.length - 1)) * (W - L - R);
    const mon = (d) => new Date(d).toLocaleDateString("en-GB", { month: "short", year: "numeric" }), e = P.length - 1, last = P[e][1], ly = y(last);
    let uy = y(b.middle);
    if (Math.abs(ly - uy) < 16) uy = ly < uy ? ly + 16 : ly - 16;
    return `<div class="path"><svg viewBox="0 0 ${W} ${H}" role="img" aria-label="Its score over time, now ${show(last, u)}, usual ${show(b.middle, u)}"><rect class="zw" x="${L}" y="${y(b.line)}" width="${W - L - R}" height="${Math.max(0, y(b.floor) - y(b.line))}"/><rect class="zc" x="${L}" y="${y(b.floor)}" width="${W - L - R}" height="${Math.max(0, H - B - y(b.floor))}"/>
      <line x1="${L}" x2="${W - R}" y1="${y(b.middle)}" y2="${y(b.middle)}"/><path d="${P.map((p, i) => `${i ? "L" : "M"}${x(i).toFixed(1)} ${y(p[1]).toFixed(1)}`).join("")}"/>
      <circle cx="${x(e)}" cy="${ly}" r="5"/><text x="${W - R + 10}" y="${ly + 4}" class="st">now ${show(last, u)}</text><text x="${W - R + 10}" y="${uy + 4}">usual ${show(b.middle, u)}</text><text x="${L}" y="${H - 6}">${mon(P[0][0])}</text><text x="${W - R}" y="${H - 6}" text-anchor="end">${mon(P[e][0])}</text></svg></div>`;
  }
  const para = (t) => `<p>${esc(t)}${/[.!?]$/.test(String(t)) ? "" : "."}</p>`;
  const line2 = (a, b, note) => `<div class="ln2"><span>${esc(a)}${note ? `<br><small>${esc(note)}</small>` : ""}</span><b>${esc(b)}</b></div>`;
  // [{part, text}]: how the model was made, for someone who builds models
  const builtRows = (l) => `<dl class="built">${l.map((x) => `<div><dt>${esc(x.part)}</dt><dd>${esc(x.text)}</dd></div>`).join("")}</dl>`;
  const pills = (l) => `<div><div class="sec-title">Where the desk uses it</div><div class="pills">${(l || []).map((t) => `<span>${esc(t)}</span>`).join("")}</div></div>`;

  function sheet(inner, name) {
    let box = byId("model-sheet");
    if (!box) {
      box = document.createElement("div");
      box.id = "model-sheet";
      document.body.append(box);
      box.addEventListener("click", (e) => { if (e.target.closest("[data-close], .veil")) closeSheet(); });
    }
    box.innerHTML = `<div class="veil"></div><aside class="sheet" role="dialog" aria-modal="true" aria-label="${esc(name)}" tabindex="-1"><button type="button" class="x" data-close aria-label="Close">×</button>${inner}</aside>`;
    document.documentElement.classList.add("sheet-open");
    box.querySelector(".sheet").focus({ preventScroll: true });
  }
  function closeSheet() {
    const box = byId("model-sheet"), k = md.open;
    if (!box || !k) return;
    md.open = null;
    box.innerHTML = "";
    document.documentElement.classList.remove("sheet-open");
    const row = byId("models-page").querySelector(`[data-model="${k}"]`);
    if (row) row.focus({ preventScroll: true });
  }
  async function openModel(key) {
    md.open = key;
    const head = (m) => `<div class="sheet-top"><div class="eyebrow">${esc(m.name)}</div><p class="lead">${esc(m.question)}</p></div><p class="sub">${esc(m.plain)}</p>`;
    const row = md.data.list.models.find((m) => m.key === key);
    sheet(`${head(row)}<div class="note">Loading…</div>`, row.name);
    let m;
    try { m = await get("/data/models/one?key=" + encodeURIComponent(key)); } catch (e) { m = null; if (md.open === key) sheet(`${head(row)}${empty("The desk could not read this model", esc(e.message))}`, row.name); }
    if (!m || md.open !== key) return;
    const ix = m.indices || [], one = ix.find((c) => c.used) || ix[0] || {}, b = (one.benchmarks || []).find((x) => x.main !== false), band = hasBand(b);
    const live = (m.checks || []).filter((c) => c.at);
    const span = b && b.from ? `${b.basis === "live" ? "Live, " : ""}${dayMon(b.from)} ${b.from.slice(0, 4)} to ${dayMon(b.to)} ${b.to.slice(0, 4)}` : "";
    sheet(`${head(m)}${band ? `<div class="nums3"><div><span>Now</span><b>${show(b.value, b.unit)}</b></div><div><span>Usual</span><b>${show(b.middle, b.unit)}</b></div><div><span>Below this is weak</span><b>${show(b.line, b.unit)}</b></div></div>` : ""}
      <div>${mark(one.state, b)} <span class="note">${esc(b ? `${b.label}. ${b.help || ""}` : m.off_why || m.no_benchmark || "")}${band && span ? ` ${esc(span)}.` : ""}</span></div>${band ? pathChart(b) : ""}
      ${said(m.key) ? `<p class="sheet-now">${esc(said(m.key))}.</p>` : ""}${(m.used_in || []).length ? pills(m.used_in) : ""}
      ${one.review && one.review.verdict === "failed" ? `<div class="advice"><div><b>Did not pass the strategy reviewer</b><div>${esc(one.review.why)}</div></div></div>` : ""}
      <div>${fold("How it's built", para(m.architecture) + ((m.built || []).length ? builtRows(m.built) : para(`It reads ${/^(India|Nifty|VIX|US)/.test(m.inputs) ? m.inputs : m.inputs.charAt(0).toLowerCase() + m.inputs.slice(1)}`)), true)}${fold("What it learned from", (one.trained_on ? para(one.trained_on) : "") + (m.how_scored ? para(m.how_scored) : ""), true)}
      ${(one.scores || []).length ? fold("Score when it was trained", one.scores.map((s) => line2(s.label, s.unit === "R" ? sg(s.value, s.digits, "R") : `${n(s.value, s.digits)}${s.unit === "%" ? "%" : ""}`, s.note || s.period)).join(""), true) : ""}
      ${ix.length > 1 ? fold(`All ${ix.length} indices`, ix.map((c) => { const k = (c.benchmarks || []).find((x) => x.main !== false); return line2(c.label, !c.used ? "Not used" : hasBand(k) ? `now ${show(k.value, k.unit)}, usual ${show(k.middle, k.unit)}` : "Too few results"); }).join("")) : ""}
      ${fold("Every weekly check", live.length ? live.slice(0, 20).map((c) => line2(longDay(c.at), c.text || c.state_text || c.state || "")).join("") : `<p>The first live check runs on the Saturday after the release. Until then the score is from past data.</p>`)}</div>`, m.name);
  }
  byId("models-page").addEventListener("click", (e) => { const b = e.target.closest("[data-model]"); if (b) openModel(b.dataset.model); });
  document.addEventListener("keydown", (e) => { if (e.key === "Escape") closeSheet(); });

  // ------------------------------------------------------------------ Today: before the open, stocks to watch, dates
  // in this order; 1: up is not good news, so its change gets no colour
  const CUES = { gift_nifty: 0, spx: 0, ndx: 0, us_vix: 1, nikkei: 0, hangseng: 0, brent: 1, usdinr: 1 };
  const td = { cues: null, at: 0, lists: null, f: null };

  me.loadToday = async function () {
    const [cues, lists, f] = await Promise.all([soft("/data/recorder/cues"), loadLists(), stockFacts()]);
    // one failed read does not take the morning's readings off the page; after 10 minutes of them it says so
    if (!cues.failed) td.at = me.clock();
    const keepOld = cues.failed && td.cues && td.cues.ready && me.clock() - td.at < 600000;
    Object.assign(td, { cues: keepOld ? td.cues : cues, lists, f });
    drawWatch();
  };
  function drawWatch() {
    const l = td.lists, mini = (a, c) => a.slice(0, 3).map((r) => `<button type="button" class="ln2 tap" data-stock="${esc(r.instrument)}"><b>${esc(r.instrument)}</b><b class="${c}">${pct(r.value)}</b></button>`).join("") || `<div class="note">None</div>`;
    const any = l && (l.up.length || l.down.length);
    byId("td-watch-card").querySelector("[data-go]").textContent = any ? `All ${l.up.length + l.down.length}` : "Breakouts";
    byId("td-watch").innerHTML = any ? `<div class="watch"><div><div class="eyebrow">Could jump</div>${mini(l.up, "pos")}</div><div><div class="eyebrow">Could drop</div>${mini(l.down, "neg")}</div></div><div class="note">The chance of a big move in 5 sessions, from ${dayMon(l.p.day)}'s close.</div>`
      : empty("The first lists come after the next close", "The model reads the day once the market shuts.");
  }

  byId("td-watch").addEventListener("click", (e) => { const b = e.target.closest("[data-stock]"); if (b) window.deskStocks.open(b.dataset.stock, "chain"); });

  me.drawOpen = function (m) {
    const box = byId("open-card"), closed = !inSession(), g = m && m.gap, close = m && m.spot;
    byId("td-hero").hidden = false;
    box.hidden = !(closed && g && g.quantiles_pct && isNum(close));
    if (box.hidden) return;
    byId("td-hero").hidden = true;
    const c = td.cues || {}, t = ist(), before = t.min < 555, lo = (close * g.quantiles_pct.q05) / 100, hi = (close * g.quantiles_pct.q95) / 100;
    // this morning's readings speak of an open that is still ahead only until 9:15
    const fresh = c.ready && c.is_today && before && t.week >= 1 && t.week <= 5, gift = fresh && c.gift_since_close && isNum(c.gift_since_close.pct) ? (close * c.gift_since_close.pct) / 100 : null;
    const ix = window.IXL || "Nifty", mine = !window.DESK || window.DESK.isNifty(), pt = mine ? gift : null;
    const most = Math.max(Math.abs(lo), Math.abs(hi), Math.abs(pt || 0)) * 1.18, x = (v) => ((v + most) / (2 * most)) * 100;
    const wide = Math.round(Math.max(Math.abs(lo), Math.abs(hi)) / 10) * 10, flat = pt !== null && Math.abs(pt) < close * 0.0005;
    const lead = pt === null ? `${esc(ix)} usually opens within ${n(wide)} points of its close` : flat ? `${esc(ix)} looks set to open about level` : `${esc(ix)} looks set to open about ${n(Math.abs(pt))} points ${pt > 0 ? "up" : "down"}`;
    const sub = pt === null ? "" : pt >= lo && pt <= hi ? "That is inside a usual night." : "That is a bigger gap than 9 in 10 nights. Stops on trades held overnight may fill at a worse price.";
    const list = (c.cues || []).filter((q) => q.name in CUES).sort((a, b) => Object.keys(CUES).indexOf(a.name) - Object.keys(CUES).indexOf(b.name));
    const cues = list.length ? `<div class="eyebrow">World markets, ${c.is_today ? "" : `${dayMon(c.day)}, `}${clock(list[0].at)}</div><div class="cues">${list.map((q) => `<div class="cue"><span>${esc(q.label)}</span><b>${n(q.value, q.value < 1000 ? 2 : 0)}<i class="${CUES[q.name] ? "muted" : cls(q.change_pct)}">${sg(q.change_pct, 2)}</i></b></div>`).join("")}</div>`
      : !td.cues ? `<div class="note">Reading the world markets…</div>`
      : c.failed ? empty("The desk could not read the world markets", "It tries again every 20 seconds.")
      : empty("No overnight readings yet", "They start with the first morning after the data recorders go live. Until then this shows only the usual range for the open.");
    const open = `<div class="range ${pt === null ? "short" : ""}"><div class="axis"></div><div class="band" style="left:${x(lo)}%;width:${x(hi) - x(lo)}%"></div><div class="pin" style="left:${x(0)}%"></div>${pt === null ? "" : `<div class="dot" style="left:${x(pt)}%"></div><span class="t up" style="left:${x(pt)}%"><b>GIFT Nifty points to ${n(close + pt)}</b></span>`}
      <span class="t dn" style="left:${x(0)}%">Close ${n(close)}</span><span class="t dn" style="left:${x(lo)}%">${n(close + lo)}</span><span class="t dn" style="left:${x(hi)}%">${n(close + hi)}</span></div>`;
    keep(() => {
      const was = box.querySelector("details[open]");
      box.innerHTML = `<div class="open-card"><div class="open-main"><div class="eyebrow">Before the open${g.next_open ? `, ${dayName(g.next_open)} ${dayMon(g.next_open)}` : ""}</div><p class="lead">${lead}</p>${sub ? `<p class="sub">${sub}</p>` : ""}${open}<div class="note">Green is where 9 in 10 nights like this one have opened.</div></div><div>${cues}</div></div>
      ${fold("How the desk uses this", `<p class="note">The green range comes from the overnight gap model. The world markets are for you to read. They are saved every morning, and join the model only if tests show they make it better.</p>`, was)}`;
    });
  };
  me.stockMood = () => (td.lists && td.f ? { up: td.lists.up.length, down: td.lists.down.length, banned: td.f.banned.size } : {});
  me.dates = function (stocks) {
    const f = td.f, out = [];
    if (!stocks) {
      const d = window.deskApp && window.deskApp.ui && window.deskApp.ui.data;
      if (d && d.mode === "live" && d.expiry) out.push({ day: d.expiry, title: window.IXL || "Nifty", category: "Expiry" });
      return out;
    }
    if (!f) return out;
    const listed = new Set([...((td.lists || {}).up || []), ...((td.lists || {}).down || [])].map((r) => r.instrument));
    for (const r of [...f.results.values()].filter((x) => x.days_away >= 0 && x.days_away <= 7).sort((a, b) => listed.has(b.symbol) - listed.has(a.symbol) || a.days_away - b.days_away).slice(0, 7)) out.push({ day: r.day, title: r.symbol, category: "Results" });
    if (f.banned.size) out.push({ day: f.cal.session, title: [...f.banned].slice(0, 3).join(", ") + (f.banned.size > 3 ? ` and ${f.banned.size - 3} more` : ""), category: "F&O ban" });
    return out;
  };

  // ------------------------------------------------------------------ News on the Stocks side: results, bans and stock headlines
  async function showStockNews() {
    if (!onStocks()) return;
    const box = byId("stock-news");
    if (!box.innerHTML) box.innerHTML = `<div class="note">Loading…</div>`;
    const [f, l] = await Promise.all([stockFacts(), loadLists().catch(() => null)]);
    const listed = new Map([...((l || {}).up || []).map((r) => [r.instrument, "up"]), ...((l || {}).down || []).map((r) => [r.instrument, "down"])]);
    const coming = [...f.results.values()].filter((r) => r.days_away >= 0).sort((a, b) => a.days_away - b.days_away || listed.has(b.symbol) - listed.has(a.symbol) || a.symbol.localeCompare(b.symbol));
    const days = [...new Set(coming.map((r) => r.day))], ban = [...f.banned].sort();
    const name = (s) => `<button type="button" class="link" data-stock="${esc(s)}">${esc(s)}</button>${listed.has(s) ? tag(listed.get(s) === "up" ? "Could jump" : "Could drop", listed.get(s) === "up" ? "good" : "crit") : ""}`;
    const ui = window.deskApp && window.deskApp.ui, items = (ui && ui.data && ui.data.news && ui.data.news.items) || [];
    const words = new Set([...f.results.keys(), ...f.costs.keys(), ...listed.keys(), ...ban]);
    const mine = items.filter((it) => it.topic === "results" || String(it.headline).toUpperCase().split(/[^A-Z0-9&-]+/).some((w) => w.length > 2 && words.has(w))).slice(0, 20);
    const off = f.cal.failed ? `The desk could not read them: ${esc(f.cal.failed)}` : "The desk saves the results calendar and the ban list each morning.";
    keep(() => {
      box.innerHTML = `<section class="card"><div class="card-head"><div class="h2">Results in the next two weeks <span class="muted">${coming.length || ""}</span></div></div>${days.length
        ? days.map((d) => `<div class="ln2 res"><span>${dayName(d)}, ${dayMon(d)}</span><div class="names">${coming.filter((r) => r.day === d).map((r) => `<span>${name(r.symbol)}</span>`).join("")}</div></div>`).join("") : empty("No results dates to show", off)}</section>
      <section class="card"><div class="card-head"><div class="h2">F&amp;O ban <span class="muted">${ban.length || ""}</span></div>${f.cal.session ? `<span class="note">For ${dayMon(f.cal.session)}</span>` : ""}</div>${ban.length ? `<div class="names">${ban.map((s) => `<span>${name(s)}</span>`).join("")}</div><div class="note">No new option trade is allowed on these until the ban ends.</div>` : `<div class="note">${f.cal.ready ? "No stock is in the ban list." : off}</div>`}</section>
      <section class="card"><div class="card-head"><div class="h2">Stock headlines</div></div>${mine.length ? mine.map((it) => `<div class="news-row${it.major ? " major" : ""}"><div>${esc(clock(it.ts))}</div><div>${esc(it.topic)}</div><div class="aff ${it.sentiment < -0.05 ? "neg" : it.sentiment > 0.05 ? "pos" : ""}">${sg(it.sentiment, 2, "")}</div><div class="head">${esc(it.headline)}</div></div>`).join("")
        : `<div class="note">No headline about a stock right now.</div>`}</section>`;
    });
  }
  byId("stock-news").addEventListener("click", (e) => { const b = e.target.closest("[data-stock]"); if (b) window.deskStocks.open(b.dataset.stock, "graph"); });

  // ------------------------------------------------------------------ Market: option flow
  async function showFlow() {
    const box = byId("flow-card"), v = await soft("/data/recorder/flow"), sym = window.IXS || "NIFTY";
    const r = (v.underlyings || []).find((x) => x.symbol === sym);
    box.hidden = false;
    const head = `<div class="card-head"><div class="h2">Where option money sits</div>${r ? `<span class="note">After the close on ${dayMon(r.day)}</span>` : ""}</div>`;
    if (!r) { box.innerHTML = head + empty("Nothing recorded yet", v.failed ? esc(v.failed) : "The desk saves the exchange's figures each evening once the data recorders are live."); return; }
    const fii = v.participants && v.participants.who && v.participants.who.fii, net = fii && fii.fut_index_net, far = (k) => (isNum(k) && isNum(r.spot) ? `${n(Math.abs(k / r.spot - 1) * 100, 1)}% ${k >= r.spot ? "above" : "below"}` : "");
    const days = v.iv_days_needed || 20;
    const rank = isNum(r.iv_rank) ? [`${n(r.iv_rank)} of 100`, r.iv_rank < 35 ? "cheap for the past year" : r.iv_rank > 65 ? "dear for the past year" : "about usual"] : [isNum(r.atm_iv) ? `${n(r.atm_iv, 1)}% a year` : "–", `${isNum(r.iv_days) ? `${n(r.iv_days)} of ${n(days)} days, ` : ""}still collecting`];
    const cell = (a, b, c) => `<div><span>${a}</span><b>${b}</b><em>${c}</em></div>`;
    box.innerHTML = `${head}<div class="flow">${cell("Puts to calls", n(r.pcr_oi, 2), r.pcr_oi > 1.05 ? "more puts open" : r.pcr_oi < 0.95 ? "more calls open" : "about even")}${cell("Option prices", ...rank)}${cell("Most calls at", n(r.call_wall), far(r.call_wall))}${cell("Most puts at", n(r.put_wall), far(r.put_wall))}
      ${cell("Foreign funds", isNum(net) ? `${n(Math.abs(net))} ${net < 0 ? "short" : "long"}` : "Not received", isNum(net) ? "index futures, net contracts" : "no file from the exchange")}</div>`;
  }

  // ------------------------------------------------------------------ Algo: the trade manager
  const BRAIN = '<path d="M12 3a4 4 0 0 0-4 4v1a4 4 0 0 0-3 6.5A4 4 0 0 0 9 20h1V3.5M12 3a4 4 0 0 1 4 4v1a4 4 0 0 1 3 6.5A4 4 0 0 1 15 20h-1V3.5"/>';
  let manager = null;
  me.advice = function (r) {   // algo.js puts it under the open trade
    const a = manager && (manager.open || []).find((x) => x.trade === r.id);
    if (r.symbol) {   // a stock algo's trade: its manager looks once a day
      return !r.plain ? "" : `<div class="advice">${ico(BRAIN)}<div><div class="eyebrow">Trade manager, in charge</div><b>${esc(r.says || "No look yet")}</b><div class="note">It looks at 3:20 PM each day and can close this trade early.</div></div></div>`;
    }
    if (r.plain || r.manager) {   // Profile 6: the manager acts
      const did = r.manager || [], last = did[did.length - 1];
      return `<div class="advice">${ico(BRAIN)}<div><div class="eyebrow">Trade manager, in charge</div><b>${esc(last ? last.text : a ? a.says : "No look yet")}</b><div class="note">${last ? `Done at ${esc(String(last.at).slice(11))}.` : a ? `Seen at ${esc(String(a.at).slice(11))}.` : "It looks each half hour from 9:45."} It can close this trade, raise its stop or let it run.</div></div></div>`;
    }
    if (!a) return "";
    return `<div class="advice">${ico(BRAIN)}<div><div class="eyebrow">Trade manager, watching only</div><b>${esc(a.says)}</b><div class="note">Seen at ${esc(String(a.at).slice(11))}. The book's own rules decide.</div></div></div>`;
  };
  async function showManager() {
    manager = await soft("/data/master_manager");
    const c = manager.closed || {}, box = byId("mm-card");
    const stat = (k, v) => `<div class="stat"><div class="k">${k}</div><div class="v ${cls(v)}">${sg(v, 1, "R")}</div></div>`;
    box.innerHTML = `<div class="h2">Would the trade manager have helped?</div>${c.trades ? `<div class="stat-row">${stat("As traded", c.today_r)}${stat("With advice", c.manager_r)}<div class="stat"><div class="k">Closed trades</div><div class="v">${n(c.trades)}</div></div></div>
      <div class="note">1R is what a trade risks at its stop. Its advice was better on ${n(c.better)} and worse on ${n(c.worse)}. ${c.trades < 30 ? "That is too few to judge. " : ""}Counted on every profile but Profile 6, where it acts.</div>`
      : empty("Nothing to compare yet", manager.failed ? esc(manager.failed) : "Each closed algo trade adds to this. On Profile 6 it acts; on the others it only watches.")}`;
    if (window.deskAlgo) window.deskAlgo.redraw();
  }

  // ------------------------------------------------------------------ pages and redraws
  const pages = window.deskOnShow, mine = {}, also = (name, fn) => { const was = pages[name]; mine[name] = fn; pages[name] = () => { if (was) was(); fn(); }; };
  also("breakouts", showBreakouts);
  also("optiontrades", () => showTrades(false));
  also("models", showModels);
  also("news", showStockNews);
  also("market", showFlow);
  also("algo", showManager);
  const now = () => byId("app").dataset.current;
  setInterval(() => {
    if (document.hidden) return;
    const p = now();
    if (p === "optiontrades" && !byId("trd-page").contains(document.activeElement)) showTrades(false);
    else if (p === "algo") showManager();
    else if (p === "breakouts" && br.tab !== "calls" && inSession()) showBreakouts();   // the live list's and the plan's prices
  }, 60000);
  // a model left open closes with its page
  new MutationObserver(closeSheet).observe(byId("app"), { attributes: true, attributeFilter: ["data-current"] });
  // the phone shows one list at a time, the computer both
  window.matchMedia("(max-width: 959px)").addEventListener("change", () => { drawBreakouts(); if (tr.data) drawTrades(); });
  window.deskAreas = me;
  // shell.js showed the first page before this file loaded
  if (now() === "today") pages.today();
  else if (mine[now()]) mine[now()]();
})();
