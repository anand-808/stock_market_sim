"use strict";

// The Main algo page: one paper book over every index on one shared margin (rust/crates/app/src/main_algo.rs). First the
// day, the margin and the indices; then what is open, the closed trades and, folded, what became of today's signals. Data: GET
// /data/main_algo every few seconds while the page is looked at. The desk that does not run it has no such page.
(function () {
  const page = document.getElementById("ma-page"), nav = document.getElementById("nav-main"), A = window.deskAlgoCards;
  if (!page || !nav || !A) return;
  const { esc, num, signed, cls } = A;
  const keep = (fn) => (window.deskKeepPlace ? window.deskKeepPlace(fn) : fn)();
  const rs = (v) => (v === null || v === undefined ? "—" : (v < 0 ? "−₹" : "₹") + Math.abs(Math.round(v)).toLocaleString("en-IN"));
  const px = (v) => (v === null || v === undefined ? "—" : Number(v).toLocaleString("en-IN", { minimumFractionDigits: 2, maximumFractionDigits: 2 }));
  const ist = (t, o) => new Date(t * 1000).toLocaleString("en-GB", { timeZone: "Asia/Kolkata", ...o });
  const hm = (t) => ist(t, { hour: "2-digit", minute: "2-digit" });
  const day = (t) => ist(t, { day: "numeric", month: "short" });
  const dated = (iso) => new Date(iso + "T12:00:00+05:30").toLocaleDateString("en-GB", { timeZone: "Asia/Kolkata", day: "numeric", month: "short" });
  const when = (t, now) => (day(t) === day(now) ? hm(t) : `${day(t)} ${hm(t)}`);
  const head = (title, right) => `<div class="card-head"><div class="h2" role="heading" aria-level="2">${title}</div>${right || ""}</div>`;
  const empty = (t) => `<div class="empty-line">${t}</div>`;
  const LOOKS = [["09:20", "Multi-day"], ["11:00", "Multi-day"], ["13:00", "Multi-day"], ["15:00", "BTST v2"], ["15:15", "BTST v2"], ["15:20", "BTST, and day-three trades close"], ["15:25", "BTST v2"], ["15:27", "Multi-day"]];
  let data = null, timer = null, all = false, sending = false, month = null, picked = null;   // month "2027-01", day "2027-01-05"

  const wday = (t) => ist(t, { weekday: "short", day: "numeric", month: "short" });
  const held = (s) => { const m = Math.max(1, Math.round(s / 60)), h = Math.floor(m / 60); return m < 60 ? `${m} min` : h < 24 ? `${h} h ${m % 60} min` : `${Math.floor(h / 24)} d ${h % 24} h`; };
  const left = (iso, now) => Math.round((Date.parse(iso + "T00:00:00Z") - Date.parse(key(now) + "T00:00:00Z")) / 864e5);

  const full = (t) => `${wday(t)}, ${hm(t)}`;
  // "Short strangle 24950 PE + 25500 CE"; one option is named by its words already
  const titled = (t) => `${esc(t.index)} · ${esc(t.words)}${t.legs.length > 1 ? ` ${[...t.legs].sort((a, b) => a.x - b.x).map((l) => `${esc(l.x)} ${esc(l.k)}`).join(" + ")}` : ""}`;
  const sized = (t) => `${esc(t.model_words)} · ${t.lots} lot${t.lots === 1 ? "" : "s"} · ${dated(t.expiry)} expiry`;

  // the orders that wait for one option of several: its own stop and target
  const legGuard = (t, i) => { const g = t.legs.length > 1 && (t.guards || []).find((x) => x.leg === i); return g ? `<div class="note">SL ${px(g.sl)} · Target ${px(g.target)}</div>` : ""; };
  // the legs of a trade: what was paid or got, the price now (or at the end), and what each leg made
  function legTable(t) {
    const rows = t.legs.map((l, i) => {
      const to = t.open ? l.now : l.out, pl = to === null || l.in === null ? null : l.q * (to - l.in);
      return `<tr><td><span class="apos-side ${l.q > 0 ? "buy" : "sell"}">${l.q > 0 ? "BUY" : "SELL"}</span> <span class="ma-opt">${num(Math.abs(l.q))} × <b>${num(l.x)} ${esc(l.k)}</b> ${dated(l.e)}</span>${legGuard(t, i)}</td><td>${px(l.in)}</td><td><b>${px(to)}</b></td><td class="${cls(pl)}">${pl === null ? "—" : signed(pl)}</td></tr>`;
    }).join("");
    return `<table class="ma-legs"><thead><tr><th>Option</th><th>Entry</th><th>${t.open ? "Live" : "Exit"}</th><th>P&amp;L</th></tr></thead><tbody>${rows}</tbody></table>`;
  }
  const facts = (l) => `<div class="apos-facts ma-facts">${l.filter(Boolean).map(([k, v, c]) => `<div><span class="k">${k}</span><span class="v ${c || ""}">${v}</span></div>`).join("")}</div>`;
  // The stop, the target and the trail of a trade: [name, short words for the list, full words]. One option has them at its own
  // price, as they would wait at the broker; several together on the P and L of them all. A trade from before the orders were
  // kept has its model's: on the index and on the option's price.
  function guards(t) {
    const v = t.levels || {}, name = esc(t.index), r0 = (x) => Math.round(x).toLocaleString("en-IN");
    const g = t.legs.length === 1 && (t.guards || [])[0];
    if (t.model === "multiday") {
      const from = signed(t.trail_from), behind = `${rs(t.trail_behind)} behind the best`, sl = signed(t.trailing ? t.floor : -t.risk);
      return [
        ["SL", g ? px(g.sl) : sl, `${g ? `${px(g.sl)} · ` : ""}${t.trailing ? `${sl} (was ${signed(-t.risk)})` : sl}`],
        ["Target", g ? px(g.target) : signed(t.target), `${g ? `${px(g.target)} · ` : ""}${signed(t.target)}`],
        ["Trail", t.trailing ? "on" : t.open ? "not yet" : "did not start", t.trailing ? `${t.open ? "On" : "Was on"}, ${behind}` : t.open ? `Not yet, starts at ${from}` : `Did not start, needed ${from}`]];
    }
    const sl = v.stop ? `${name} ${r0(v.stop)}` : "", opt = v.prem_stop ? `option ${px(v.prem_stop)}` : "", tg = v.target ? `${name} ${r0(v.target)}` : "—";
    const trail = v.moved ? "on, stop moved" : v.trail ? "not yet" : "none";
    if (g) return [["SL", px(g.sl), px(g.sl) + (sl ? ` · ${sl}` : "")], ["Target", px(g.target), px(g.target) + (tg === "—" ? "" : ` · ${tg}`)], ["Trail", trail, trail[0].toUpperCase() + trail.slice(1)]];
    return [["SL", sl || opt || "—", [sl, opt].filter(Boolean).join(" or ") || "—"], ["Target", tg, tg], ["Trail", trail, trail[0].toUpperCase() + trail.slice(1)]];
  }
  const guardLine = (t) => `<div class="note ma-guard">${guards(t).map(([k, s]) => `<span>${k} <b>${s}</b></span>`).join("")}</div>`;
  const guardBox = (t) => `<div class="ma-guards">${guards(t).map(([k, , f]) => [k, 0, f.replace(/([−+])₹/g, "$1\u2060₹")]).map(([k, , f]) => `<span class="k">${k === "SL" ? "Stop loss" : k === "Trail" ? "Trailing" : k}</span><span>${f}</span>`).join("")}${t.open ? "" : `<span class="k">Ended by</span><span>${esc(t.reason_words)}</span>`}</div>`;

  // between the worst and the best the trade has been at: where it is now, or where it was closed (all before charges). The
  // line is nil. A trade from before the worst was written down has no bar.
  function rangeBar(t) {
    const now = t.open ? t.pnl : t.gross;
    if ([t.low, t.peak, now].some((x) => x === null || x === undefined)) return "";
    const lo = Math.min(t.low, now, 0), hi = Math.max(t.peak, now, 0), at = (v) => (hi > lo ? (100 * (v - lo)) / (hi - lo) : 50).toFixed(1);
    const word = t.open ? "Now" : "At exit";
    return `<div class="ma-range" role="img" aria-label="Worst ${signed(lo)}, ${word.toLowerCase()} ${signed(now)}, best ${signed(hi)}"><div class="ma-track" style="--nil:${at(0)}%"><i class="ma-nil"></i><i class="ma-at ${cls(now)}" style="left:${at(now)}%"></i></div>
      <div class="ma-rends"><span>Worst ${signed(lo)}</span><span>${word} ${signed(now)}</span><span>Best ${signed(hi)}</span></div></div>`;
  }

  // ---- the payoff of an open trade: the simulator's own panel (payoff.js), fed from the trade
  const P = window.deskPayoff, pays = new Map();   // trade -> its panel, kept through every redraw
  let touched = 0, down = false;
  // the volatility at which the desk's formula gives the option its price of now
  function ivOf(l, spot, ms) {
    const at = (iv) => P.valueOn({ legs: [{ ...l, side: "direct", qty: 1, entry: 0, iv }] }, { off: 0 }, spot, ms);
    let lo = 0.005, hi = 4;
    if (!(l.now > at(lo))) return lo;
    if (!(l.now < at(hi))) return hi;
    for (let i = 0; i < 50; i++) { const mid = (lo + hi) / 2; if (at(mid) < l.now) lo = mid; else hi = mid; }
    return (lo + hi) / 2;
  }
  function payoffOf(t, d) {
    const spot = (d.indices.find((x) => x.key === t.ix) || {}).spot, ms = d.now * 1000;
    if (!(spot > 0) || t.legs.some((l) => !(l.now > 0))) return { note: `The payoff shows once ${t.index} and its options have a price.` };
    const legs = t.legs.map((l) => {
      const g = { side: l.q > 0 ? "direct" : "short", qty: Math.abs(l.q), option_type: l.k, strike: l.x, entry: l.in, expiry: l.e, status: "open", now: l.now };
      return { ...g, iv: ivOf(g, spot, ms) };
    });
    const xs = Array.from({ length: 201 }, (_, i) => spot * (0.9 + i * 0.001));
    const exp = xs.map((x) => legs.reduce((a, l) => a + (l.side === "direct" ? 1 : -1) * l.qty * (Math.max(0, l.option_type === "CE" ? x - l.strike : l.strike - x) - l.entry), 0));
    return { start: ms, now_ms: ms, label: t.index, spot, xs, now: xs.map((x) => P.valueOn({ legs }, { off: 0 }, x, ms)), exp, legs, pnl: t.pnl };
  }
  function putPayoffs(d) {
    if (!P) return;
    for (const id of pays.keys()) if (!d.open.some((t) => t.id === id)) pays.delete(id);
    for (const t of d.open) {
      const place = page.querySelector(`[data-pay="${t.id}"]`);
      if (!place) continue;
      let box = pays.get(t.id);
      if (!box) { box = P.make(`main|${t.id}`); pays.set(t.id, box); box.querySelector(".bk-head").click(); }   // open at first
      place.append(box);
      P.update(box, payoffOf(t, d));
      box.payoff.toDay(false);      // taken out and put back, its strip of days is at its start again
    }
  }
  // the page is not drawn again under a finger on the slider or the days
  const busy = () => down || Date.now() - touched < 1500;
  const inPay = (e) => !!(e.target.closest && e.target.closest(".sl-pay"));
  page.addEventListener("pointerdown", (e) => { if (inPay(e)) down = true; });
  for (const k of ["pointerup", "pointercancel"]) window.addEventListener(k, () => { if (down) { down = false; touched = Date.now(); } });
  for (const k of ["touchmove", "keydown"]) page.addEventListener(k, (e) => { if (inPay(e)) touched = Date.now(); }, { passive: true });

  function openCard(t, d) {
    const multi = t.model === "multiday", v = t.levels || {};
    const span = t.target - t.floor, at = span > 0 ? Math.max(0, Math.min(100, (100 * (t.pnl - t.floor)) / span)) : 50;
    const old = d.market_open && d.now - t.priced_ts > 120, days = left(t.expiry, d.now);
    const spot = (d.indices.find((x) => x.key === t.ix) || {}).spot, moved = spot && v.spot_in ? spot - v.spot_in : null;
    return `<article class="apos"><div class="apos-top"><div class="apos-name"><b>${titled(t)}</b><div class="note">${esc(t.model_words)} · ${t.lots} lot${t.lots === 1 ? "" : "s"}${multi ? ` · day ${t.day} of 3` : ""}</div></div><div class="apos-pnl ${cls(t.pnl)}">${signed(t.pnl)}<div class="note">${!d.market_open ? "last price" : old ? "old price" : "live"}</div></div></div>
      ${legTable(t)}
      ${rangeBar(t)}
      ${multi ? `<div class="apos-meter"><div class="apos-track"><span class="apos-mark" style="left:${at.toFixed(1)}%"></span></div><div class="apos-ends"><span class="${cls(t.floor)}">${t.trailing ? "Trailing stop" : "Stop"} ${signed(t.floor)}</span><span class="pos">Target ${signed(t.target)}</span></div></div>
      <div class="ma-days" aria-hidden="true">${[1, 2, 3].map((n) => `<i class="${n <= t.day ? "on" : ""}"></i>`).join("")}</div>` : ""}
      ${guardBox(t)}
      ${facts([
        ["Entered", full(t.entry_ts)],
        ["Planned close", multi ? "15:20 on day 3" : t.last_ts ? full(t.last_ts) : "—"],
        [`${esc(t.index)} at entry`, px(v.spot_in)],
        [`${esc(t.index)} now`, `${px(spot)}${moved === null ? "" : ` (${moved < 0 ? "−" : "+"}${Math.abs(moved).toFixed(0)})`}`],
        ["If closed now", t.costs_now === null || t.costs_now === undefined ? "—" : signed(t.pnl - t.costs_now), cls(t.pnl - (t.costs_now || 0))],
        ["Charges", rs(t.costs_now)],
        rangeBar(t) ? null : ["Best so far", t.peak > 0 ? signed(t.peak) : "—"],
        ["Margin", rs(t.margin)],
        ["Planned risk", rs(t.risk)],
        ["Expires", days === 0 ? "Today" : `In ${days} day${days === 1 ? "" : "s"}`],
        ["Model score", t.score === null ? "—" : t.score.toFixed(2)],
        ["Price read", when(t.priced_ts, d.now), old ? "ma-old" : ""],
      ])}
      <div data-pay="${t.id}"></div>
      ${old ? `<div class="note warn">No new price since ${hm(t.priced_ts)}</div>` : ""}
      <details data-ticket="${t.id}"><summary>Orders for Groww, on paper</summary><div class="note">${t.ticket.map((o) => `${o.side} ${num(o.qty)} × ${esc(o.contract.split("|").slice(1).join(" "))}, limit ${px(o.limit)}`).concat((t.guards || []).map((g) => { const l = t.legs[g.leg]; return `Then ${l.q > 0 ? "SELL" : "BUY"} ${num(Math.abs(l.q))} × ${num(l.x)} ${esc(l.k)}: SL ${px(g.sl)}, limit ${px(g.limit)} · target ${px(g.target)}${g.moves ? ` · changed ${g.moves}×, last ${when(g.at, d.now)}` : ""}`; })).join("<br>")}<br>Nothing is sent to Groww.</div></details></article>`;
  }
  // a closed trade: one line, and everything about it after a tap. `from`: the list it stands in
  function doneRow(t, d, from) {
    const v = t.levels || {}, moved = v.spot_in && v.spot_out ? v.spot_out - v.spot_in : null;
    const one = t.legs.length === 1 ? ` · ${px(t.legs[0].in)} → ${px(t.legs[0].out)}` : "";
    return `<details class="ma-done" data-ticket="${from}-${t.id}"><summary class="ma-row"><div><b>${titled(t)}</b><div class="note">${sized(t)}${one}</div><div class="note">${when(t.entry_ts, d.now)} → ${when(t.exit_ts, d.now)} · ${esc(t.reason_words)}</div>${guardLine(t)}</div><span class="ma-big ${cls(t.net)}">${signed(t.net)}</span></summary>
      <div class="ma-inside">${legTable(t)}${rangeBar(t)}${guardBox(t)}${facts([
        ["Entered", full(t.entry_ts)],
        ["Closed", full(t.exit_ts)],
        ["Held", held(t.exit_ts - t.entry_ts)],
        [`${esc(t.index)} at entry`, px(v.spot_in)],
        [`${esc(t.index)} at exit`, `${px(v.spot_out)}${moved === null ? "" : ` (${moved < 0 ? "−" : "+"}${Math.abs(moved).toFixed(0)})`}`],
        ["Before charges", signed(t.gross), cls(t.gross)],
        ["Charges", rs(t.costs)],
        ["After charges", signed(t.net), cls(t.net)],
        rangeBar(t) ? null : ["Best it reached", t.peak > 0 ? signed(t.peak) : "—"],
        ["Margin", rs(t.margin)],
        ["Planned risk", rs(t.risk)],
        ["Result against risk", t.risk ? `${t.net < 0 ? "−" : "+"}${Math.abs(t.net / t.risk).toFixed(2)}×` : "—", cls(t.net)],
        ["Model score", t.score === null ? "—" : t.score.toFixed(2)],
      ])}${t.jumped ? '<div class="note">The price jumped past the SL.</div>' : ""}${t.recorded ? '<div class="note">At recorded prices, not live ones.</div>' : ""}</div></details>`;
  }
  const lookRow = (l) => `<div class="ma-row"><div><b>${esc(l.index)} · ${esc(l.name)}</b><div class="note">${hm(l.ts)} · ${esc(l.model_words)} · score ${l.score === null ? "—" : l.score.toFixed(2)}</div></div><span class="ma-tag ${l.taken ? "ok" : /^(Margin|Risk|Hard|Missed|Its)/.test(l.why) ? "warn" : ""}">${esc(l.why)}</span></div>`;

  // ---- the calendar: what each day's closed trades made, one month at a time
  const key = (t) => new Date((t + 19800) * 1000).toISOString().slice(0, 10);
  const step = (m, by) => { const x = new Date(m + "-15T00:00:00Z"); x.setUTCMonth(x.getUTCMonth() + by); return x.toISOString().slice(0, 7); };
  const named = (m, o) => new Date(m + "-15T00:00:00Z").toLocaleDateString("en-GB", { timeZone: "UTC", ...o });
  const short = (v) => { const a = Math.abs(v); return (v > 0 ? "+" : v < 0 ? "−" : "") + (a >= 1e5 ? (a / 1e5).toFixed(1) + "L" : a >= 1000 ? (a / 1000).toFixed(1) + "k" : Math.round(a)); };
  function calendar(d) {
    const now = key(d.now), first = d.since.slice(0, 7), last = now.slice(0, 7), m = month || last;
    const days = {};
    for (const t of d.done) { const k = key(t.exit_ts); (days[k] = days[k] || []).push(t); }
    const sum = (l) => l.reduce((a, t) => a + t.net, 0);
    const mine = d.done.filter((t) => key(t.exit_ts).startsWith(m));
    const n = new Date(Date.UTC(+m.slice(0, 4), +m.slice(5), 0)).getUTCDate();
    const dates = Array.from({ length: n }, (_, i) => `${m}-${String(i + 1).padStart(2, "0")}`);
    const dow = (k) => (new Date(k + "T00:00:00Z").getUTCDay() + 6) % 7;   // Monday 0
    // a weekend shows only in a month with a trade on one (a special session)
    const wide = dates.some((k) => dow(k) > 4 && days[k]) ? 7 : 5;
    const shown = dates.filter((k) => dow(k) < wide);
    const cell = (k) => {
      const l = days[k], on = picked === k;
      if (!l) return `<div class="ma-day${k === now ? " now" : ""}${k > now || k < d.since ? " off" : ""}"><span>${+k.slice(8)}</span></div>`;
      const v = sum(l);
      return `<button type="button" class="ma-day ${v >= 0 ? "up" : "down"}${k === now ? " now" : ""}${on ? " on" : ""}" id="ma-d-${k}" data-day="${k}" aria-pressed="${on}" aria-label="${dated(k)}, ${signed(v)}, ${l.length} trade${l.length === 1 ? "" : "s"}"><span>${+k.slice(8)}</span><b>${short(v)}</b></button>`;
    };
    const list = picked && picked.startsWith(m) && days[picked] ? days[picked] : null;
    return `<details class="card wide ma-cal" data-ticket="calendar"><summary><span class="h2">Calendar</span><span class="ma-big ${cls(sum(mine))}">${named(m, { month: "short" })} ${signed(sum(mine))}</span></summary>
      <div class="ma-month"><button type="button" class="btn" id="ma-prev" aria-label="Month before"${m <= first ? " disabled" : ""}>‹</button><b>${named(m, { month: "long", year: "numeric" })}</b><button type="button" class="btn" id="ma-next" aria-label="Month after"${m >= last ? " disabled" : ""}>›</button></div>
      <div class="ma-grid" style="grid-template-columns:repeat(${wide},minmax(0,1fr))">${["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"].slice(0, wide).map((x) => `<div class="ma-dow">${x}</div>`).join("")}${"<div></div>".repeat(shown.length ? dow(shown[0]) : 0)}${shown.map(cell).join("")}</div>
      <div class="ma-split"><span>${mine.length ? `${mine.filter((t) => t.net > 0).length} of ${mine.length} trades won` : "No trade closed this month."}</span>${mine.length && !list ? "<span>Tap a day for its trades</span>" : ""}</div>
      ${list ? `<div class="ma-of"><div class="ma-split"><b>${dated(picked)}</b><b class="${cls(sum(list))}">${signed(sum(list))}</b></div>${list.map((t) => doneRow(t, d, "cal")).join("")}</div>` : ""}</details>`;
  }

  function draw() {
    const d = data;
    if (!d) return;
    if (d.failed) { if (!page.childElementCount) page.innerHTML = `<section class="card wide">${empty(esc(d.failed))}</section>`; return; }
    const active = document.activeElement, focus = page.contains(active) ? active.id : "", slider = active && active.closest && active.closest(".sl-pay") ? active : null;
    const opened = new Set([...page.querySelectorAll("details[open]")].map((e) => e.dataset.ticket));
    const today = d.booked_today + d.open_pnl, used = (100 * d.used) / d.capital, late = d.now - d.beat > 90;
    const state = d.paused ? ["warn", "Paused"] : late ? ["bad", "Not running"] : ["ok", d.market_open ? "Running" : "Market closed"];
    const split = `<div class="ma-bar" role="img" aria-label="${Math.round(used)}% of the shared margin is used"><span style="width:${used.toFixed(1)}%"></span></div>`;
    const taken = d.looks.filter((l) => l.taken).length;
    const clock = hm(d.now), next = d.market_open ? LOOKS.filter((x) => x[0] >= clock) : LOOKS;
    const last = d.told[0];
    page.innerHTML = `
    <section class="card ah-card wide">
      <div class="ah-top"><div><div class="ah-label">Today <span class="ah-paper">Paper</span></div>
        <div class="ah-big ${cls(today)}">${signed(today)}</div><div class="ah-sub">Closed <span class="ma-nb">${signed(d.booked_today)}</span> · open <span class="ma-nb">${signed(d.open_pnl)}</span></div></div>
        <div class="ma-actions"><span class="status-pill ${state[0]}">${state[1]}</span>${window.DESK_GUEST ? "" : `<button type="button" class="btn" id="ma-pause">${d.paused ? "Resume" : "Pause"}<span class="ma-more">&nbsp;new trades</span></button>`}</div></div>
      <div class="ma-top"><div class="ma-split"><b>Shared margin</b><span>${rs(d.used)} of ${rs(d.capital)}</span></div>${split}
        <div class="ma-split"><span>Free ${rs(d.free)}</span><span>BTST place: ${d.btst_open ? "taken" : "free"}</span></div></div>
      <div class="stat-row">
        <div class="stat"><div class="k">Total, closed</div><div class="v ${cls(d.booked)}">${signed(d.booked)}</div></div>
        <div class="stat"><div class="k">Won</div><div class="v">${d.closed ? `${d.won} of ${d.closed}` : "—"}</div></div>
        <div class="stat"><div class="k">Worst fall</div><div class="v ${cls(d.worst_fall)}">${signed(d.worst_fall)}</div></div>
        <div class="stat free"><div class="k">Free margin</div><div class="v">${rs(d.free)}</div></div></div>
      <div class="ma-ix">${d.indices.map((x) => `<div class="${x.open ? "in" : ""}${x.silent && d.market_open ? " silent" : ""}"><div class="n">${esc(x.label)}</div><div class="p">${px(x.spot)}</div><div class="s">${x.silent && d.market_open ? "No answer" : x.open ? `${x.open} trade${x.open === 1 ? "" : "s"} open` : "Watching"}</div></div>`).join("")}
        <div><div class="n">Fin Nifty</div><div class="p">Off</div><div class="s">Prices unreliable</div></div></div>
    </section>
    ${calendar(d)}
    <div class="ma-col">
      <section class="card">${head("Open now", d.open.length ? `<span class="ma-tag">${d.open.length} trade${d.open.length === 1 ? "" : "s"}</span>` : "")}${d.open.length ? d.open.map((t) => openCard(t, d)).join("") : empty("Nothing open.")}</section>
      <section class="card">${head("Closed trades", d.done.length > 8 ? `<button type="button" class="btn-link" id="ma-all">${all ? "Show fewer" : "Show all"}</button>` : "")}<div>${d.done.length ? d.done.slice(0, all ? 200 : 8).map((t) => doneRow(t, d, "done")).join("") : empty("No trade closed yet.")}</div><div class="note">Tap a trade for its details. Counted from ${dated(d.since)}, after all charges.</div></section>
      <details class="card ma-cal" data-ticket="looks"><summary><span class="h2">Signals today</span><span class="ma-tag">${d.looks.length ? `${taken} taken · ${d.looks.length - taken} skipped` : "None yet"}</span></summary><div class="ma-of">${d.looks.length ? d.looks.map(lookRow).join("") : empty("No signal yet today.")}</div></details>
    </div>
    <div class="ma-col">
      <section class="card ma-side">${head("Shared margin", `<span class="ma-big">${rs(d.capital)}</span>`)}${split}
        ${d.indices.filter((x) => x.margin > 0).map((x) => `<div class="ma-split"><span>${esc(x.label)}</span><span>${rs(x.margin)}</span></div>`).join("")}
        <div class="ma-split"><span>Free</span><span>${rs(d.free)}</span></div>
        <div class="ma-row"><div>BTST place</div><span class="ma-tag ${d.btst_open ? "" : "ok"}">${d.btst_open ? "Taken" : "Free"}</span></div></section>
      <section class="card">${head("Next looks")}<div>${!d.market_open || clock < "15:00" ? "<div class=\"ma-row\"><div><b>Any time</b><div class=\"note\">Bank Nifty intraday</div></div></div>" : ""}${next.length ? next.map((x) => `<div class="ma-row"><div><b>${x[0]}</b><div class="note">${x[1]}</div></div></div>`).join("") : empty("No more looks today.")}</div></section>
      <section class="card">${head("Telegram")}<div class="note">${last ? `Each trade is sent at once. The last message reached Telegram in ${last.seconds.toFixed(1)} s (${when(last.at, d.now)}).` : "Each trade is sent at once. No message yet."}</div></section>
    </div>`;
    for (const e of page.querySelectorAll("details")) if (opened.has(e.dataset.ticket)) e.open = true;
    putPayoffs(d);
    if (slider && page.contains(slider)) slider.focus({ preventScroll: true });
    const more = document.getElementById("ma-all"), pause = document.getElementById("ma-pause");
    for (const [id, by] of [["ma-prev", -1], ["ma-next", 1]]) document.getElementById(id).addEventListener("click", () => { month = step(month || key(d.now).slice(0, 7), by); picked = null; keep(draw); });
    for (const b of page.querySelectorAll("[data-day]")) b.addEventListener("click", () => { picked = picked === b.dataset.day ? null : b.dataset.day; keep(draw); });
    if (focus && document.getElementById(focus)) document.getElementById(focus).focus({ preventScroll: true });
    if (more) more.addEventListener("click", () => { all = !all; keep(draw); });
    if (pause) { pause.disabled = sending; pause.addEventListener("click", () => send(d.paused ? "resume" : "pause")); }
  }

  async function ask(body) {
    try {
      const res = await fetch("/data/main_algo", body ? { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) } : { cache: "no-store" });
      const v = await res.json();
      if (res.status === 401 && v.login) { window.location.href = "/login"; return; }
      data = !res.ok || v.error ? { failed: v.error || res.statusText } : v;
    } catch (e) { data = { failed: "The desk did not answer. This page looks again by itself." }; }
  }
  async function send(action) { sending = true; keep(draw); await ask({ action }); sending = false; keep(draw); }
  async function load() { await ask(); if (data && (data.on || data.failed) && !busy()) keep(draw); }
  const on = () => document.getElementById("app").dataset.current === "main";
  const show = () => { load(); clearInterval(timer); timer = setInterval(() => (on() ? !document.hidden && !sending && load() : clearInterval(timer)), 5000); };
  if (window.deskOnShow) window.deskOnShow.main = show;

  // the page is there on the desk that runs the book, and the first time it is, it opens by itself
  (async () => {
    await ask();
    if (!data || !data.on) { if (on() && data && !data.failed) window.deskShowPage("today"); return; }
    nav.hidden = false;
    window.deskPages.algo = "Test profiles";
    const label = document.querySelector('[data-go="algo"] span');
    if (label) label.textContent = "Test profiles";
    if (on()) { show(); return; }
    if (document.getElementById("app").dataset.current === "algo") document.getElementById("page-title").textContent = "Test profiles";
    try {
      if (!localStorage.getItem("desk-main-seen")) { localStorage.setItem("desk-main-seen", "1"); window.deskShowPage("main"); }
    } catch (e) { /* private mode: it is in the menu */ }
  })();
})();
