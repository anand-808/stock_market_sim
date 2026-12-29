// The simulator's payoff sliders: the one of all baskets together and the one on each basket, on live prices (stand_in.js
// sim_live moves the desk's own practice price and calls it live), in What-if, on a phone, and on the Stocks side.
// Needs a desk with an empty simulator and a stand-in at PAGE_URL (README.md).
"use strict";
const { open, run, sleep } = require("./page.js");
const assert = require("assert");
const URL_ = process.env.PAGE_URL || "http://127.0.0.1:8801/";
const steer = (p) => fetch(URL_ + "__test", { method: "POST", body: JSON.stringify(p) }).then((r) => r.json());
const lab = (p, q) => fetch(URL_ + "data/simlab" + (q || ""), { method: "POST", headers: { "content-type": "application/json", origin: URL_.slice(0, -1) }, body: JSON.stringify(p) }).then((r) => r.json());
const PC = { w: 1440, h: 1000, page: "simulation" }, PHONE = { w: 390, h: 844, page: "simulation" };
const LIVE = { ms: 250, base: 24004, by: 6 };
let ids = [];
const STOCK_CURVE = `const real=window.fetch; window.fetch=async (u,o)=>{ const r=await real(u,o); if(!/simlab\\?book=stocks/.test(String(u))) return r; const v=await r.json();
  const xs=[...Array(81)].map((_,i)=>2955*(0.8+i*0.005)); for (const t of v.positions||[]) { const f=(x)=>500*(Math.max(0,x-2960)-62.5), n=(x)=>500*((x-2960)/2+Math.sqrt(((x-2960)/2)**2+62.5**2)-62.5);
  t.spot=2955; v.position_curves=v.position_curves||{}; v.position_curves[t.trade_id]={ prices:xs, now:xs.map(n), at_expiry:xs.map(f), at:2955, spot:2955, underlying:"RELIANCE" }; }
  return new Response(JSON.stringify(v),{ status:r.status, headers:{ "content-type":"application/json" } }); }; await deskApp.loadStockLab();`;

// opens every payoff, unless `shut`
const sim = async (o, shut) => {
  const p = await open(URL_, o);
  await p.until("window.deskApp && deskApp.ui.data && window.deskPayoff", "the desk to load");
  await p.js(`deskSetArea("fno"); deskShowPage("simulation")`);
  await p.until(`document.querySelector(".sl-pay")`, "the baskets");
  if (!shut) await p.js(`document.querySelectorAll(".sl-pay .fold-btn").forEach((b)=>b.click()); document.querySelector(".sl-pay").scrollIntoView()`);
  if (shut) return tools(p);
  await p.until(`document.querySelector(".sl-pay svg path[d]")`, "a payoff");
  return tools(p);
};
const tools = (p) => {
  p.at = (sel, f, y) => p.js(`const e=()=>document.querySelector(${JSON.stringify(sel)}); e().scrollIntoView({block:"center"}); await new Promise((r)=>setTimeout(r,120)); const r=e().getBoundingClientRect(); return { x: Math.round(r.left+r.width*${f}), y: Math.round(r.top+r.height*${y || 0.8}) }`);
  p.mouse = (type, at) => p.w.webContents.sendInputEvent({ type, x: at.x, y: at.y, button: "left", clickCount: 1 });
  // presses at f, goes to g while `wait` ms of price updates come in, and lets go there
  p.drag = async (sel, f, g, wait) => { const a = await p.at(sel, f), b = { x: (await p.at(sel, g)).x, y: a.y }; p.mouse("mouseMove", a); p.mouse("mouseDown", a); await sleep(40); p.mouse("mouseMove", { x: Math.round((a.x + b.x) / 2), y: a.y }); await sleep(wait || 60); p.mouse("mouseMove", b); await sleep(60); const mid = await p.pay(0); p.mouse("mouseUp", b); await sleep(120); return mid; };
  p.pay = (i) => p.js(`const e=document.querySelectorAll(".sl-pay")[${i}]; return { read: e.querySelector(".sl-pay-read").textContent, back: e.querySelector(".bk-head button").getClientRects().length > 0, value: Number(e.querySelector("svg").getAttribute("aria-valuenow")), facts: Object.fromEntries([...e.querySelectorAll(".bk-facts > div")].map((x)=>[x.querySelector("span").textContent, x.querySelector("b").textContent])) }`);
  p.big = () => p.js(`return { read: document.getElementById("simlab-drag-read").textContent, back: !document.getElementById("simlab-drag-back").hidden, x: Number(document.querySelector("#simlab-chart .drag-line").getAttribute("x1")) }`);
  return p;
};
const quiet = (p) => { const e = p.errors.filter((x) => !/EventSource/.test(x)); assert.ok(!e.length, e.join()); p.close(); };
const rs = (t) => Number(t.replace("−", "-").replace(/[₹,]/g, ""));
const book = (s) => JSON.stringify(s.positions.map((p) => [p.trade_id, p.sl_gd, p.target_gd, p.status, p.legs.map((l) => [l.leg_id, l.units, l.entry, l.status])]));

run([
  ["set up: three baskets, one of them with two expiries", async () => {
    await steer({ reset: true });
    const day = await fetch(URL_ + "data/view", { method: "POST", headers: { "content-type": "application/json", origin: URL_.slice(0, -1) }, body: "{}" }).then((r) => r.json());
    const [e, f] = day.expiries;
    assert.ok(!(await lab({ action: "state" })).positions.length, "start with an empty simulator");
    const put = (title, legs) => lab({ action: "execute", holding: "multiday", title, source_mode: "synthetic", live_mode: false, unit_multiple: 65, sl_gd: -90000, target_gd: 90000, trailing_sl: false,
      legs: legs.map(([kind, side, strike, expiry, units]) => ({ kind, side, strike, expiry, units })) });
    await put("Bull call spread", [["U", "direct", 24100, e, 2], ["U", "inverse", 24250, e, 2]]);
    await put("Short strangle", [["U", "inverse", 24250, e, 1], ["L", "inverse", 23750, e, 1]]);
    const s = await put("Calendar", [["U", "inverse", 24100, e, 1], ["U", "direct", 24100, f, 1]]);
    ids = s.positions.map((p) => p.trade_id);
    assert.equal(ids.length, 3);
  }],
  ["all baskets on live prices: the marker moves, stays through the updates, changes nothing, and comes back", async () => {
    await steer({ reset: true, sim_live: LIVE });
    const p = await sim(PC), was = await lab({ action: "state" });
    const a = await p.big(); assert.ok(!a.back && /24,0\d\d/.test(a.read), a.read);
    await p.drag("#simlab-chart svg", 0.5, 0.8, 1200);
    const b = await p.big(); assert.ok(b.back && b.x > a.x + 100 && /24,[3-9]\d\d|25,\d\d\d/.test(b.read), JSON.stringify([a, b]));
    await sleep(1500);
    const c = await p.big(); assert.ok(c.back && Math.abs(c.x - b.x) < 4, `it stays: ${JSON.stringify([b, c])}`);
    assert.equal(c.read.split(" (")[0], b.read.split(" (")[0]);
    assert.equal(book(await lab({ action: "state" })), book(was), "no trade changed");
    assert.ok(!(await steer({})).sent.some((x) => x.action !== "state"), "the page asked the desk for nothing");
    await p.js(`document.getElementById("simlab-drag-back").click()`);
    const d = await p.big(); assert.ok(!d.back && Math.abs(d.x - a.x) < 6, JSON.stringify(d));
    quiet(p);
  }],
  ["each basket on live prices: its own slider, right to the rupee, and the others stay", async () => {
    await steer({ reset: true, sim_live: LIVE });
    const p = await sim(PC);
    assert.equal(await p.js(`return document.querySelectorAll(".sl-pay").length`), 3);
    assert.ok(await p.js(`return [...document.querySelectorAll(".simlab-pos .table-wrap")].every((e)=>e.scrollWidth<=e.clientWidth)`), "every button of a leg is in view");
    const before = await p.pay(1), mid = await p.drag(".sl-pay svg", 0.4, 0.8, 1000);
    assert.ok(mid.back && mid.value > 24300, `under the pointer: ${JSON.stringify(mid)}`);
    await sleep(900);
    const a = await p.pay(0); assert.equal(a.value, mid.value); assert.ok(/^If Nifty is at 24,\d{3} \(\+/.test(a.read), a.read);
    const s = await p.js(`return deskApp.ui.simlab`), q = s.positions[0];
    const at = (x) => q.legs.reduce((t, l) => t + (l.side === "direct" ? 1 : -1) * l.qty * (Math.max(0, x - l.strike) - l.entry), 0);
    assert.ok(Math.abs(rs(a.facts["P and L at expiry"]) - at(a.value)) <= 1, `${JSON.stringify(a.facts)} for ${at(a.value)}`);
    assert.ok(Math.abs(rs(a.facts["Most you can make"]) - q.max_profit) <= 1 && Math.abs(rs(a.facts["Most you can lose"]) + q.max_loss) <= 1, JSON.stringify([a.facts, q.max_profit, q.max_loss]));
    const other = await p.pay(1); assert.ok(!other.back && other.facts["Most you can lose"] === "No limit", JSON.stringify([before, other]));
    await p.js(`document.querySelectorAll(".sl-pay")[2].scrollIntoView()`); await sleep(400);
    const two = await p.pay(2); assert.ok(two.facts["P and L at expiry"] === "–" && two.facts["Most you can lose"] === "–" && /₹/.test(two.facts["P and L now"]), `two expiries have no one result: ${JSON.stringify(two)}`);
    assert.ok(/different days/.test(await p.js(`return document.querySelectorAll(".sl-pay")[2].querySelector(".note").textContent`)));
    // at rest the P and L is the one on the basket's own label
    const label = await p.js(`return document.querySelectorAll(".pnl-pill")[1].textContent`); assert.ok(Math.abs(rs((await p.pay(1)).facts["P and L now"]) - rs(label.replace("+", ""))) <= 1, label);
    assert.ok(!(await steer({})).sent.some((x) => x.action !== "state"), "nothing asked of the desk");
    await p.js(`document.querySelector(".sl-pay .bk-head button").click()`);
    assert.ok(!(await p.pay(0)).back, "back to now");
    quiet(p);
  }],
  ["each payoff starts as one line, and its button opens and closes that one alone", async () => {
    await steer({ reset: true, sim_live: LIVE });
    for (const o of [PC, PHONE]) {
      const p = await sim(o, true);
      const look = () => p.js(`return [...document.querySelectorAll(".sl-pay")].map((e)=>({ h: Math.round(e.getBoundingClientRect().height), open: e.querySelector(".fold-btn").getAttribute("aria-expanded"), graph: e.querySelector("svg").getClientRects().length, facts: e.querySelector(".bk-facts").getClientRects().length }))`);
      let v = await look(); assert.ok(v.length === 3 && v.every((x) => x.h <= 48 && x.open === "false" && !x.graph && !x.facts), JSON.stringify(v));
      const at = await p.at(".sl-pay .fold-btn", 0.5, 0.5); p.mouse("mouseMove", at); p.mouse("mouseDown", at); await sleep(300); p.mouse("mouseUp", at); await sleep(900);
      v = await look(); assert.ok(v[0].graph && v[0].facts && v[0].open === "true" && v[0].h > 150 && v[1].h <= 48 && v[2].h <= 48, `the first alone, through the updates: ${JSON.stringify(v)}`);
      await p.drag(".sl-pay svg", 0.4, 0.8); const was = await p.pay(0); assert.ok(was.back);
      await p.js(`document.querySelector(".sl-pay .bk-head .h2").click()`); await sleep(400);
      v = await look(); assert.ok(v[0].h <= 48 && v[0].open === "false", `closed again: ${JSON.stringify(v)}`);
      await p.js(`document.querySelector(".sl-pay .bk-head .h2").click()`); await sleep(200);
      assert.equal((await p.pay(0)).value, was.value, "opened again, the slider is where it was");
      assert.ok(await p.js(`return document.documentElement.scrollWidth <= innerWidth`));
      quiet(p);
    }
  }],
  ["the keyboard moves it", async () => {
    await steer({ reset: true, sim_live: LIVE });
    const p = await sim(PC);
    await p.js(`document.querySelector(".sl-pay svg").focus()`);
    for (let i = 0; i < 5; i++) p.w.webContents.sendInputEvent({ type: "keyDown", keyCode: "Right" });
    await sleep(100); let v = await p.pay(0); assert.ok(v.back && v.value > 24080 && v.value < 24160, JSON.stringify(v));
    p.w.webContents.sendInputEvent({ type: "keyDown", keyCode: "Escape" }); await sleep(100); assert.ok(!(await p.pay(0)).back);
    quiet(p);
  }],
  ["the strip of days: any day to the expiry, the same figures as the desk's own days forward, kept through the updates", async () => {
    await steer({ reset: true });
    await lab({ action: "reset_market" });
    let p = await sim(PC);
    // the desk moves its practice market 0.75 and 1.5 days on; the page works the same two moments out by itself
    for (const days of [0, 0.75, 1.5]) {
      const s = await lab({ action: "set_market", days_forward: days }), back = await lab({ action: "reset_market" });
      const worst = await p.js(`const s=${JSON.stringify({ c: s.curve.prices, k: s.position_curves })}, b=${JSON.stringify({ p: back.positions, c: back.curve.prices, k: back.position_curves, t: back.base_ts })}; let w=0;
        for (const q of b.p) { const d={ legs:q.legs, xs:b.c, now:b.k[q.trade_id].now, exp:b.k[q.trade_id].at_expiry }, line=deskPayoff.expiryLine(d);
          s.c.forEach((x,i)=>{ w=Math.max(w, Math.abs(deskPayoff.valueOn(d,line,x,Date.parse(b.t)+${days}*86400000)-s.k[q.trade_id].now[i])); }); } return w;`);
      // unmoved, the desk shows its own last prices, rounded to the tick: up to 0.05 on a lot of 65 at the price of now
      assert.ok(worst < (days ? 0.5 : 3.25), `${days} days on: ${worst} rupees apart`);
    }
    p.close();
    await steer({ sim_live: LIVE });
    p = await sim(PC);
    const strip = () => p.js(`const e=document.querySelector(".sl-pay"), s=e.querySelector(".sl-days-strip"), on=s.querySelector(".on"), r=on.getBoundingClientRect(), w=s.getBoundingClientRect(); return { days:[...s.children].map((b)=>b.textContent), on:on.textContent, w:w.width, off:Math.abs(r.left+r.width/2-w.left-w.width/2), line:!!e.querySelector("svg").innerHTML.includes('stroke-width="1.5" d="M') }`);
    let t = await strip(); assert.ok(/\(Today\)$/.test(t.days[0]) && /E$/.test(t.days[t.days.length - 1]) && t.on === t.days[0] && t.off < 3 && t.w > 200, JSON.stringify(t));
    const now = await p.pay(0);
    await p.js(`document.querySelector(".sl-days-strip").scrollIntoView({block:"center"})`); await sleep(500);
    const a = await p.at(".sl-days-strip", 0.5, 0.5);
    assert.ok(await p.js(`return !!document.elementFromPoint(${a.x},${a.y}).closest(".sl-days-strip")`), "the strip is under the pointer");
    p.mouse("mouseMove", a); p.mouse("mouseDown", a); await sleep(30);
    for (let i = 1; i <= 8; i++) { p.mouse("mouseMove", { x: a.x - i * 12, y: a.y }); await sleep(25); } p.mouse("mouseUp", { x: a.x - 96, y: a.y }); await sleep(700);
    t = await strip(); assert.ok(t.on === t.days[1] && t.off < 3, `slid by a day: ${JSON.stringify(t)}`);
    const b = await p.pay(0), name = t.on.replace("E", "");
    assert.ok(b.back && b.read.includes(` on ${name}`) && `P and L on ${name}` in b.facts, JSON.stringify(b));
    await sleep(1200); assert.equal((await strip()).on, t.on, "kept through the price updates");
    // the last day is the expiry line
    await p.js(`document.querySelector(".sl-days-strip").focus()`); p.w.webContents.sendInputEvent({ type: "keyDown", keyCode: "End" }); await sleep(300);
    const c = await p.pay(0), k = Object.keys(c.facts)[0]; t = await strip();
    assert.ok(/E$/.test(t.on) && t.off < 3 && Math.abs(rs(c.facts[k]) - rs(c.facts["P and L at expiry"])) <= 1, JSON.stringify([t, c]));
    await p.js(`document.querySelector(".sl-pay .bk-head button").click()`); await sleep(900);
    t = await strip(); assert.ok(t.on === t.days[0] && t.off < 3 && !(await p.pay(0)).back && now.read, JSON.stringify(t));
    // two expiries: the days go to the first one, and that day has a result
    await p.js(`document.querySelectorAll(".sl-pay")[2].scrollIntoView({block:"center"})`); await sleep(400);
    const m = await p.js(`const s=document.querySelectorAll(".sl-days-strip")[2]; s.focus(); return s.children.length`); assert.equal(m, t.days.length);
    p.w.webContents.sendInputEvent({ type: "keyDown", keyCode: "End" }); await sleep(300);
    const far = await p.pay(2); assert.ok(far.facts["P and L at expiry"] === "–" && /₹/.test(Object.values(far.facts)[0]) && far.back, JSON.stringify(far));
    assert.ok(!(await steer({})).sent.some((x) => x.action !== "state" && x.action !== "set_market" && x.action !== "reset_market"), "nothing asked of the desk");
    quiet(p);
  }],
  ["the days start at the real day: past days go, weekends stay, expiry day is one day, and an expired basket says so", async () => {
    const day = (iso, n) => new Date(Date.parse(iso + "T12:00:00Z") + n * 86400000).toISOString().slice(0, 10);
    const name = (iso) => `${Number(iso.slice(8))} ${["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][Number(iso.slice(5, 7)) - 1]}`;
    const [e, f] = (await lab({ action: "state" })).positions[2].legs.map((l) => l.expiry).sort();
    assert.ok(f > e, `${e} ${f}`);
    const on = (d, t) => steer({ reset: true, sim_live: LIVE, day_from: `${d}T${t}:00+05:30` });
    await on(day(e, -4), "09:49");
    const p = await sim(PC);
    const days = (i) => p.js(`const s=document.querySelectorAll(".sl-pay")[${i}]; const d=s.querySelector(".sl-days"); return d.hidden ? null : [...d.querySelectorAll(".day")].map((b)=>b.textContent)`);
    const want = (from, to) => { const out = []; for (let d = from; d <= to; d = day(d, 1)) out.push(name(d) + (d === from ? " (Today)" : "") + (d === to ? "E" : "")); return out; };
    // the simulator was loaded on 21 Dec and today is four days before the expiry: every calendar day from today, as before
    assert.deepEqual(await days(0), want(day(e, -4), e));
    // pick a day, then let two days pass with the page left open: they go, and a day that has passed gives way to now
    await p.js(`document.querySelector(".sl-days-strip").focus()`); p.w.webContents.sendInputEvent({ type: "keyDown", keyCode: "Right" }); await sleep(400);
    assert.ok((await p.pay(0)).read.includes(` on ${name(day(e, -3))}`), (await p.pay(0)).read);
    await steer({ day_from: `${day(e, -2)}T09:20:00+05:30` }); await sleep(900);
    assert.deepEqual(await days(0), want(day(e, -2), e));
    let v = await p.pay(0); assert.ok(!v.back && "P and L now" in v.facts, JSON.stringify(v));
    // expiry day: one entry, in the morning and after the close, and the figures are now and at expiry
    for (const t of ["09:20", "15:29", "15:31", "23:50"]) {
      await steer({ day_from: `${e}T${t}:00+05:30` }); await sleep(700);
      assert.deepEqual(await days(0), [`${name(e)} (Today)E`], t);
      v = await p.pay(0); assert.ok(!v.back && "P and L now" in v.facts && /₹/.test(v.facts["P and L at expiry"]), JSON.stringify(v));
    }
    for (const k of ["Right", "Left"]) p.w.webContents.sendInputEvent({ type: "keyDown", keyCode: k });
    assert.ok(await p.js(`const s=document.querySelector(".sl-days-strip"), b=s.querySelector(".on").getBoundingClientRect(), r=s.getBoundingClientRect(); return Math.abs(b.left+b.width/2-r.left-r.width/2)<3`), "in the middle");
    // the day after: no days for what has expired, and the basket of two expiries goes on to its next one
    await steer({ day_from: `${day(e, 1)}T09:20:00+05:30` }); await sleep(700);
    assert.equal(await days(0), null);
    assert.ok(new RegExp(`expired on ${name(e)}`).test(await p.js(`return document.querySelector(".sl-pay .note").textContent`)));
    await p.js(`document.querySelectorAll(".sl-pay")[2].scrollIntoView({block:"center"})`); await sleep(500);
    assert.deepEqual(await days(2), want(day(e, 1), f));
    quiet(p);
    // What-if some days ahead starts at that day and does not call it today
    await steer({ reset: true });
    const s = await lab({ action: "set_market", days_forward: 1 }), q = await sim(PC);
    const first = await q.js(`return document.querySelector(".sl-days .day").textContent`);
    assert.ok(first.startsWith(name(day(s.day_from.slice(0, 10), 1))) && !/Today/.test(first), first);
    await lab({ action: "reset_market" });
    quiet(q);
  }],
  ["What-if: the chart of all baskets still moves the simulated price, a basket's own slider never does", async () => {
    await steer({ reset: true });
    await lab({ action: "reset_market" });
    const p = await sim(PC), spot = () => p.js(`return deskApp.ui.simlab.sim_spot`), was = await spot();
    await p.drag(".sl-pay svg", 0.4, 0.8); await sleep(300);
    assert.ok((await p.pay(0)).back && (await spot()) === was, "only read");
    await p.drag("#simlab-chart svg", 0.5, 0.65); await sleep(600);
    assert.ok((await spot()) > was + 100 && (await steer({})).sent.some((x) => x.action === "set_market"), "moved");
    await lab({ action: "reset_market" });
    quiet(p);
  }],
  ["a phone: under the options, nothing wider than the screen, a finger down the page scrolls and one sideways slides", async () => {
    await steer({ reset: true, sim_live: LIVE });
    const p = await sim(PHONE);
    assert.ok(await p.js(`return document.documentElement.scrollWidth`) <= 390);
    assert.ok(await p.js(`return [...document.querySelectorAll(".sl-pay b, .sl-pay-read, .sl-pay button")].every((e)=>!e.getClientRects().length || (e.scrollWidth<=e.clientWidth+1 && e.getBoundingClientRect().right<=390))`), "nothing is cut");
    const at = await p.at(".sl-pay svg", 0.5), d = p.w.webContents.debugger;
    d.attach("1.3");
    const touch = (type, x, y) => d.sendCommand("Input.dispatchTouchEvent", { type, touchPoints: type === "touchEnd" ? [] : [{ x, y }] });
    await touch("touchStart", at.x, at.y); for (let i = 1; i < 8; i++) { await touch("touchMove", at.x + i * 12, at.y); await sleep(20); } await touch("touchEnd"); await sleep(150);
    const v = await p.pay(0); assert.ok(v.back, `slid: ${JSON.stringify(v)}`);
    // a finger slides the days too
    const s = await p.at(".sl-days-strip", 0.6, 0.5); await touch("touchStart", s.x, s.y); for (let i = 1; i < 9; i++) { await touch("touchMove", s.x - i * 12, s.y); await sleep(20); } await touch("touchEnd"); await sleep(900);
    assert.ok(/ on \d+ [A-Z]/.test((await p.pay(0)).read), "the day changed under the finger");
    Object.assign(at, await p.at(".sl-pay svg", 0.5));
    const top = await p.js(`return scrollY`);
    await touch("touchStart", at.x, at.y); for (let i = 1; i < 10; i++) { await touch("touchMove", at.x, at.y - i * 20); await sleep(20); } await touch("touchEnd"); await sleep(300);
    assert.ok(await p.js(`return scrollY`) > top + 60, "the page scrolled");
    assert.equal((await p.pay(0)).value, v.value, "and the slider stayed");
    // price updates go on after that scroll
    const t = await p.js(`return document.getElementById("simlab-source-badge").textContent`); await sleep(2300);
    assert.notEqual(await p.js(`return document.getElementById("simlab-source-badge").textContent`), t, "the numbers still update");
    d.detach(); quiet(p);
  }],
  ["forty baskets: a price update is drawn quickly", async () => {
    await steer({ reset: true, sim_live: LIVE });
    const p = await sim(PC);
    const ms = await p.js(`const s=JSON.parse(JSON.stringify(deskApp.ui.simlab)), one=s.positions[0], c=s.position_curves[one.trade_id]; const b=document.getElementById("simlab-positions");
      const box=[...Array(40)].map((_,i)=>{ const e=deskPayoff.make("t"+i); b.append(e); return e; }); await new Promise((r)=>setTimeout(r,400)); box.forEach((e)=>{ e.querySelector(".fold-btn").click(); e.payoff.seen=true; }); const t=performance.now();
      for (let k=0;k<10;k++) for (const e of box) deskPayoff.update(e, { label:"Nifty", spot:s.sim_spot+k, xs:s.curve.prices, now:c.now, exp:c.at_expiry, legs:one.legs, pnl:one.total_pnl }); const out=(performance.now()-t)/10; box.forEach((e)=>e.remove()); return out;`);
    assert.ok(ms < 30, `${ms} ms`); console.log(`      ${ms.toFixed(1)} ms for 40`);
    quiet(p);
  }],
  ["the Stocks side: each trade has its own, on its own price", async () => {
    await steer({ reset: true });
    const inst = { id: "80006", symbol: "RELIANCE-Jan2027-2960-CE", name: "RELIANCE 27 JAN 2960 CALL", segment: "FNO", exchange: "NSE", instrument_type: "OPT", expiry: "2027-01-27", strike: 2960, option_type: "CE", ws_code: "NFO:80006", rest_code: "NFO_80006", lot_size: 500 };
    const made = await lab({ book: "stocks", action: "outright_execute", title: "RELIANCE 27 JAN 2960 CALL", instrument: inst, side: "buy", qty: 500, price: 62.5, price_source: "manual" }, "?book=stocks");
    const p = tools(await open(URL_, PC)); await p.until("window.deskPayoff && deskApp.ui.data", "x");
    await p.js(`deskSetArea("stocks"); deskShowPage("simulation")`);
    await p.until(`document.querySelector(".simlab-pos .sl-pay") && /RELIANCE/.test(document.querySelector(".simlab-pos").innerText)`, "the trade");
    await p.js(`document.querySelector(".sl-pay .fold-btn").click()`);
    let t = await p.js(`return document.querySelector(".sl-pay").innerText`);
    assert.ok(/own price/.test(t) && !/Most you/.test(t), `without the stock's price it says so: ${t}`);
    // with no broker the desk has no price of the stock, so its curve is put into the desk's answer here
    await p.js(STOCK_CURVE);
    await p.until(`document.querySelector(".sl-pay svg path[d]")`, "the stock's payoff", 6000);
    const a = await p.pay(0); assert.ok(/RELIANCE is at 2,955/.test(a.read) && a.facts["Most you can lose"] === "₹31,250" && a.facts["Most you can make"] === "No limit", JSON.stringify(a));
    await p.drag(".sl-pay svg", 0.4, 0.9); const b = await p.pay(0);
    assert.ok(b.back && Math.abs(rs(b.facts["P and L at expiry"]) - 500 * (Math.max(0, b.value - 2960) - 62.5)) <= 1, JSON.stringify(b));
    if (process.env.SHOTS) await p.shot(`${process.env.SHOTS}/stocks.png`);
    quiet(p);
    await lab({ book: "stocks", action: "remove_position", trade_id: made.trade_id }, "?book=stocks");
  }],
  ["clean up", async () => { await steer({ reset: true }); for (const id of ids) await lab({ action: "remove_position", trade_id: id }); }],
]);
