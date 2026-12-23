"use strict";

// The breakout plan on the Breakouts page: the stocks to buy today with their prices, and how each morning's plan ended.
// Pure functions, the server's answer in and HTML out (/data/recorder/breakout_plan, written by the evening stock job);
// areas.js reads the data and handles the buttons. Loaded before areas.js. The rules and tests: BREAKOUT_PLAN.md.
(function () {
  const isNum = (v) => typeof v === "number" && Number.isFinite(v);
  const esc = (s) => String(s === null || s === undefined ? "" : s).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c]));
  const n = (v, d = 0) => (isNum(v) ? v.toLocaleString("en-IN", { minimumFractionDigits: d, maximumFractionDigits: d }) : "–");
  const px = (v) => n(v, Math.abs(v) < 1000 && !Number.isInteger(v) ? 2 : 0);
  const sg = (v, d = 1) => (isNum(v) ? `${v > 0 ? "+" : v < 0 ? "−" : ""}${n(Math.abs(v), d)}%` : "–");
  const pct = (v) => (isNum(v) ? `${n(v * 100)}%` : "–");
  const cls = (v) => (v > 0 ? "pos" : v < 0 ? "neg" : "");
  const plural = (k, one) => `${n(k)} ${k === 1 ? one : one + "s"}`;
  const tag = (t, c = "") => `<span class="tag ${c}">${esc(t)}</span>`;
  const date = (iso, o) => new Date(String(iso).slice(0, 10) + "T00:00:00").toLocaleDateString("en-GB", o);
  const dayMon = (iso) => date(iso, { day: "numeric", month: "short" });
  const dd = (iso) => `${date(iso, { weekday: "short" })} ${dayMon(iso)}`;
  const time = (hm) => { const m = /^(\d\d):(\d\d)/.exec(hm || ""); return m ? `${Number(m[1]) % 12 || 12}:${m[2]} ${Number(m[1]) < 12 ? "AM" : "PM"}` : ""; };
  const moment = (day, hm, today) => `${hm ? `${time(hm)} ` : ""}${day === today ? "today" : `${hm ? "on " : ""}${dd(day)}`}`;

  // what each state is called and its colour
  const STATE = { waiting: ["Waiting"], bought: ["Bought", "good"], target: ["Target hit", "good"], stop: ["Stopped out", "crit"], time: ["Time up"], late: ["Too late", "warn"], missed: ["Never reached"], renewed: ["Newer plan"], void: ["Dropped"] };
  const KIND = { breakout: "breakout", near: "near its high", bounce: "bounce after a fall" };

  // The test of the plan (python/reports/breakout_plan): the average result a trade on the share's price, after costs.
  const TESTED = [[2024, 1.8, 82, 156], [2025, 1.5, 62, 120], [2026, 0.6, 70, 169]];

  function line(p, c) {
    const got = p.entry_day ? `Bought at ${px(p.entry)}, ${moment(p.entry_day, p.entry_at, c.today)}` : "", out = p.exit_day ? moment(p.exit_day, p.exit_at, c.today) : "";
    switch (p.state) {
      case "bought": return `${got}. Sell by ${dd(p.sell_by)}.`;
      case "late": return `It opened at ${px(p.opened)}, past the ${px(p.late)} limit. No trade.`;
      case "target": return `${got}. Sold at the target, ${px(p.exit)}, ${out}.`;
      case "stop": return `${got}. Sold at the stop, ${px(p.exit)}, ${out}.`;
      case "time": return `${got}. Sold after 10 sessions at ${px(p.exit)}.`;
      case "missed": return `It did not cross ${px(p.buy)} in 3 sessions. No trade.`;
      case "renewed": return "The next morning's plan took its place.";
      case "void": return "The share price was adjusted, as after a bonus or split. No trade.";
      default: { const away = isNum(p.now) ? (p.buy / p.now - 1) * 100 : 0; return `${c.live && away > 0 ? `${n(away, 1)}% to go. ` : ""}The price stands until ${dd(p.buy_by)}.`; }
    }
  }
  // stop, buy, "too late" and target always sit at the same places; only the price moves
  function track(p, c) {
    const w = p.target - p.stop, x = (v) => Math.min(100, Math.max(0, ((v - p.stop) / w) * 100)), at = (v) => x(v).toFixed(1);
    const v = isNum(p.now) ? p.now : p.close, live = c.live && isNum(p.now);
    const now = `<span class="pl-now" style="left:${at(v)}%"></span><span class="pl-nowt" style="left:${Math.min(86, Math.max(14, x(v))).toFixed(1)}%">${live ? "Now" : "Close"} ${px(v)}</span>`;
    return `<div class="pl-track" aria-hidden="true"><span class="pl-line"></span><span class="pl-late" style="left:${at(p.buy)}%;width:${(x(p.late) - x(p.buy)).toFixed(1)}%"></span><span class="pl-buy" style="left:${at(p.buy)}%"></span>${now}
      <span class="pl-t" style="left:0">Stop</span><span class="pl-t mid" style="left:${((x(p.buy) + x(p.late)) / 2).toFixed(1)}%">Buy here</span><span class="pl-t end" style="right:0">Target</span></div>`;
  }
  const fact = (a, b, note, k = "") => `<div class="pl-f"><span>${a}</span><b class="${k}">${b}</b><i>${note}</i></div>`;

  function card(p, i, c) {
    const [word, tone] = STATE[p.state] || [p.state], over = !["waiting", "bought"].includes(p.state), base = isNum(p.entry) ? p.entry : p.buy, s = esc(p.symbol);
    const right = isNum(p.result_pct) ? `<b class="${cls(p.result_pct)}">${sg(p.result_pct)}</b><span>${p.state === "bought" ? "since buying" : "result"}</span>`
      : c.live && isNum(p.now) ? `<b>${px(p.now)}</b><span class="${cls(p.day_pct)}">${sg(p.day_pct)} today</span>` : `<b>${px(isNum(p.now) ? p.now : p.close)}</b><span>last close</span>`;
    const top = `<div class="pl-top"><span class="pl-no">${i + 1}</span><div class="pl-id"><div class="pl-nm">${s}${tag(word, tone)}${c.tags(p.symbol)}</div><div class="pl-se">${p.sector ? `${esc(p.sector)}, ` : ""}${KIND[p.kind] || ""}</div></div><div class="pl-px">${right}</div></div>`;
    if (over) return `<article class="pl off">${top}<p class="pl-say">${esc(line(p, c))}</p></article>`;
    return `<article class="pl">${top}<div class="pl-facts">${fact("Buy above", px(p.buy), `not above ${px(p.late)}`)}${fact("Stop loss", px(p.stop), sg((p.stop / base - 1) * 100), "neg")}${fact("Target", px(p.target), sg((p.target / base - 1) * 100), "pos")}${fact("Hold up to", "10 sessions", p.sell_by ? `sell by ${dd(p.sell_by)}` : `buy by ${dd(p.buy_by)}`)}</div>
      ${track(p, c)}<p class="pl-say">${esc(line(p, c))}</p>
      <p class="pl-why"><b>Why:</b> ${esc(p.why)} Expected best close in 5 sessions: ${sg(p.move_pct)}. Chance of a big move: ${pct(p.chance)}, any stock ${pct(p.usual)}.</p>
      <div class="btns"><button type="button" class="main" data-act="chain" data-sym="${s}">Option chain</button><button type="button" data-act="chart" data-sym="${s}">Chart</button></div></article>`;
  }

  function row(p, c) {
    const [word, tone] = STATE[p.state] || [p.state], r = p.result_pct;
    return `<div class="dr"><div><b>${esc(p.symbol)}</b><span>${esc(line(p, c))}</span></div><div class="dr-f">${px(p.buy)}</div><div class="dr-f">${px(p.stop)}</div><div class="dr-f">${px(p.target)}</div><div class="dr-r">${isNum(r) ? `<b class="${cls(r)}">${sg(r)}</b>` : ""}${tag(word, tone)}</div></div>`;
  }
  const HEAD = `<div class="dr dr-h"><div>Stock</div><div class="dr-f">Buy above</div><div class="dr-f">Stop</div><div class="dr-f">Target</div><div class="dr-r">Result</div></div>`;

  function lead(v, c) {
    const k = v.plans.length, count = (s) => v.plans.filter((p) => p.state === s).length;
    if (v.day > c.today) return k ? `${plural(k, "stock")} to buy on ${dd(v.day)} if ${k === 1 ? "it crosses its" : "they cross their"} price` : `No stock to buy on ${dd(v.day)}`;
    if (!k) return v.day === c.today ? "No stock to buy today" : `No stock to buy in the latest plan, for ${dd(v.day)}`;
    if (count("waiting") === k) return `${plural(k, "stock")} to buy ${v.day === c.today ? "today " : ""}if ${k === 1 ? "it crosses its" : "they cross their"} price`;
    const say = [["bought", "bought"], ["target", "at the target"], ["stop", "stopped out"], ["waiting", "waiting"], ["late", "too late"], ["missed", "never reached"], ["void", "dropped"]].map(([s, w]) => [count(s), w]).filter((x) => x[0]);
    return say.map(([q, w]) => `${n(q)} ${w}`).join(", ");
  }
  function read(v) {
    const m = /^(\d{4}-\d\d-\d\d)T(\d\d:\d\d)/.exec(v.read_at || "");
    return m ? { day: m[1], hm: m[2] } : null;
  }

  // c: {today, live (the market is open), before (an open is still ahead today), tags(symbol), results: Map, banned: Set, gift}
  function today(v, c, watch, drop) {
    const r = read(v), all = v.plans, held = (v.running || []).filter((p) => p.state === "bought"), wait = (v.running || []).filter((p) => p.state === "waiting");
    const sub = `Worked out from ${dd(v.list_day)}'s close.${r && r.day === c.today ? ` Prices read at ${time(r.hm)}${c.live ? ", again every 5 minutes" : ""}.` : ""} The plan itself does not change during the day.`;
    const some = (test, word) => { const a = all.filter(test).map((p) => p.symbol); return !all.length ? "–" : a.length ? a.map(esc).join(", ") : word; };
    const due = (p) => { const x = c.results.get(p.symbol); return x && x.days_away >= 0 && x.days_away <= 14; };
    const cells = [["In the F&amp;O ban", some((p) => c.banned.has(p.symbol), "None of these")], ["Results in 2 weeks", some(due, "None of these")]];
    if (c.before && isNum(c.gift)) cells.push(["GIFT Nifty", `<span class="${cls(c.gift)}">${sg(c.gift)}</span>`]);
    cells.push(["Bought and held", n(held.length + all.filter((p) => p.state === "bought").length)]);
    const checks = `<div class="pl-check">${cells.map(([a, b]) => `<div><span>${a}</span><b>${b}</b></div>`).join("")}</div>`;
    const plans = all.length ? all.map((p, i) => card(p, i, c)).join("")
      : `<div class="empty"><b>No stock is strong enough</b><span>About 2 mornings in 3 are like this. A stock gets a plan only when the model gives it 25% or more. The watch list has the closest ones.</span></div>`;
    const older = held.length + wait.length ? `<section class="card dday"><div class="h2">From earlier mornings <span class="muted">${n(held.length + wait.length)}</span></div>${HEAD}${held.concat(wait).map((p) => row(p, c)).join("")}</section>` : "";
    const paper = `<p class="note">${tag("Paper only", "warn")} In tests 46 of 100 such buys won. The plan has not passed the reviewer.</p>`;
    return `<section class="card flat"><p class="lead">${esc(lead(v, c))}</p><p class="sub">${esc(sub)}</p></section>${c.tabs}${checks}<div class="pl-cols"><div class="pl-col">${all.length ? paper : ""}${plans}${older}</div><div class="pl-col">${watch}${drop}${record()}</div></div>`;
  }

  function record() {
    const most = 2.2;
    return `<section class="card"><div class="brk-head"><div class="h2">How this plan did in tests</div>${tag("Not passed", "warn")}</div>
      <div>${TESTED.map(([y, avg, won, of]) => `<div class="pr-r"><span>${y}</span><div class="pr-b"><i style="width:${(avg / most) * 45}%"></i><b>${sg(avg)} a trade</b></div><span class="pr-n">${won} of ${of} won</span></div>`).join("")}</div>
      <p class="note">The average result on the share's price after costs, on years the model had not seen. The plan was picked on prices up to 2024. At ₹2,500 lost on each stop its deepest fall was about ₹51,000, above your ₹25,000 limit, so it failed the reviewer. Sell plans on falling stocks lost money in tests, so there are none.</p></section>`;
  }

  function days(v, c) {
    const t = v.totals, out = [];
    let quiet = [];
    const flush = () => {
      if (!quiet.length) return;
      const a = quiet[quiet.length - 1], b = quiet[0];
      out.push(`<section class="card dday"><div class="brk-head"><div class="h2">${a === b ? dd(b) : `${dayMon(a)} to ${dayMon(b)}`}</div><span class="muted">No plan</span></div><p class="note">${quiet.length === 1 ? "No stock was strong enough." : `No stock was strong enough on these ${quiet.length} mornings.`}</p></section>`);
      quiet = [];
    };
    for (const x of v.days) {
      if (!x.plans.length) { quiet.push(x.day); continue; }
      flush();
      out.push(`<section class="card dday"><div class="brk-head"><div class="h2">${dd(x.day)} ${x.day === c.today ? tag("Today", "good") : x.day > c.today ? tag("Next") : ""}</div><span class="muted">${plural(x.plans.length, "plan")}</span></div>${HEAD}${x.plans.map((p) => row(p, c)).join("")}</section>`);
    }
    flush();
    const cells = [["Mornings", n(t.mornings)], ["With a plan", n(t.with_a_plan)], ["Bought", `${n(t.bought)} of ${n(t.plans)}`], ["Average result", `<span class="${cls(t.mean_pct)}">${sg(t.mean_pct)}</span>`]];
    return `<section class="card flat"><p class="lead">${t.plans ? `${n(t.bought)} of ${plural(t.plans, "plan")} bought, ${n(t.won)} ahead or won` : "No plan yet"}</p><p class="sub">Each morning's plan as it stood before the open, and how it ended. Results are on paper, on the share's price, after costs.</p></section>${c.tabs}
      <div class="pl-check">${cells.map(([a, b]) => `<div><span>${a}</span><b>${b}</b></div>`).join("")}</div>${out.join("")}
      <p class="note">The record starts on the first morning the desk wrote a plan. Earlier mornings are not filled in, because a plan made afterwards proves nothing.</p>`;
  }
  window.deskPlan = { today, days };
})();
