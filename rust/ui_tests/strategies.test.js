// The expiry picked on the Strategies page, from the strategy to the order: on the practice desk through stand_in.js.
// See README.md.
"use strict";
const { open, run, sleep } = require("./page.js");
const URL = process.env.PAGE_URL || "http://127.0.0.1:8801/";
const set = (p) => fetch(URL + "__test", { method: "POST", body: JSON.stringify(p) });
const ok = (x, what) => { if (!x) throw new Error(what); };
const PC = { w: 1280, h: 900 }, PHONE = { w: 390, h: 844 };

async function page(o, again) {
  if (!again) await set({ reset: true, routes: {} });
  const p = again || await open(URL, Object.assign({ page: "strategies" }, o));
  if (again) await p.w.loadURL(URL);
  await p.until("window.deskApp && deskApp.ui.data && deskTrade.desk.lot && window.deskShowPage", "the page's scripts");
  await p.js(`deskSetArea("fno"); deskShowPage("strategies")`);
  await p.until(`document.querySelector("#strategy-expiries [data-exp]") && document.getElementById("legs").getClientRects().length`, "the strategies");
  return p;
}
const settled = (p) => p.until(`!deskApp.ui.busy && !deskApp.ui.queued && !document.getElementById("main").classList.contains("loading")`, "the desk's answer");
const look = (p) => p.js(`const t=(id)=>document.getElementById(id), rows=(id)=>[...document.querySelectorAll("#"+id+" tbody tr")].map((r)=>r.cells[1].textContent);
  return { tabs: [...document.querySelectorAll("#strategy-expiries [data-exp]")].map((b)=>b.dataset.exp), on: document.querySelector("#strategy-expiries [aria-selected=true]").dataset.exp, note: t("strategy-expiry-note").textContent,
    legs: rows("legs"), add: t("add-to-basket").textContent, canAdd: !t("add-to-basket").disabled, basket: rows("basket-table"), held: deskApp.ui.basket.map((l)=>l.expiry), count: t("basket-count").textContent,
    warn: t("basket-expiry").hidden ? "" : t("basket-expiry").textContent, notice: t("notice").hidden ? "" : t("notice").textContent, checks: !t("eval-box").hidden, edge: t("edge-box").hidden ? "" : t("edge-note").textContent + rows("edge-table").length }`);
const label = (p, e) => p.js(`return deskApp.expiryLabel(${JSON.stringify(e)})`);
const choose = async (p, i) => { await p.js(`document.querySelectorAll("#strategy-expiries [data-exp]")[${i}].click()`); await settled(p); };
const strategy = async (p, family, key) => { await p.js(`document.querySelector('[data-family="${family}"]').click(); document.querySelector('#strategy-tabs [data-key="${key}"]').click()`); await sleep(400); await settled(p); };
const press = (p, id) => p.js(`document.getElementById("${id}").click()`);
const quiet = (p) => { const e = p.errors.filter((x) => !/EventSource/.test(x)); ok(!e.length, e.join()); p.close(); };

run([
  ["every strategy of both sides is on the picked expiry", async () => {
    const p = await page(PC);
    await choose(p, 1);
    const v = await look(p), day = await label(p, v.tabs[1]);
    ok(v.on === v.tabs[1] && v.note.includes(`built for the ${day} expiry`), JSON.stringify(v));
    const keys = await p.js(`return deskApp.ui.data.strategies.filter((s)=>s.key!=="custom").map((s)=>[s.family, s.key, !!s.legs])`);
    ok(keys.length === 61 && keys.filter((k) => k[0] === "buying").length > 30, `${keys.length} strategies`);
    let seen = 0;
    for (const [family, key, built] of keys) {
      if (!built) continue;
      const legs = await p.js(`if (deskApp.ui.family!=="${family}") document.querySelector('[data-family="${family}"]').click(); document.querySelector('#strategy-tabs [data-key="${key}"]').click(); return [...document.querySelectorAll("#legs tbody tr")].map((r)=>r.cells[1].textContent)`);
      ok(legs.length && legs.every((l) => l.startsWith(`${day} · `)), `${key}: ${legs}`);
      seen += 1;
    }
    ok(seen > 50, `${seen} were looked at`);
    quiet(p);
  }],
  ["the pick goes into the basket, the order window and the trade", async () => {
    for (const o of [PC, PHONE]) {
      const p = await page(o);
      await strategy(p, "buying", "bull_call_spread");
      await choose(p, 1);
      let v = await look(p);
      const day = await label(p, v.tabs[1]);
      ok(v.add === `Add to basket for ${day}` && v.canAdd && v.edge.startsWith(`Options of the ${day} expiry`), JSON.stringify(v));
      const near = await p.js(`return [deskApp.ui.data.volatility.edges[0].premium, deskApp.ui.data.strategy_volatility.edges[0].premium]`);
      ok(near[1] > near[0] * 1.2, `the edge check has the later expiry's prices: ${near}`);
      await press(p, "add-to-basket");
      v = await look(p);
      ok(v.held.length === 2 && v.held.every((e) => e === v.tabs[1]) && v.basket.every((l) => l.startsWith(day)) && v.count === `(2 legs, ${day} expiry)` && !v.warn, JSON.stringify(v));
      await press(p, "exec-sim");
      await p.until(`!document.getElementById("gw-backdrop").hidden && document.querySelectorAll(".gw-leg-name").length === 2`, "the order window");
      const w = await p.js(`return { sub: document.getElementById("gw-sub").textContent, legs: [...document.querySelectorAll(".gw-leg-name")].map((x)=>x.textContent) }`);
      ok(w.sub.includes(`expires ${day}`) && w.legs.every((l) => l.startsWith(day)), JSON.stringify(w));
      const before = await p.js(`return fetch("/data/simlab").then((r)=>r.json()).then((s)=>s.positions.length)`);
      await p.until(`!document.getElementById("gw-sim").disabled`, "the order can be placed");
      await press(p, "gw-sim");
      await p.until(`!deskApp.ui.basket.length`, "the order placed");
      const legs = await p.js(`return fetch("/data/simlab").then((r)=>r.json()).then((s)=>s.positions.slice(${before}).flatMap((x)=>x.legs.map((l)=>l.expiry)))`);
      ok(legs.length === 2 && legs.every((e) => e === v.tabs[1]), `the trade: ${legs}`);
      quiet(p);
    }
  }],
  ["no prices for the pick: nothing is shown as its own and nothing can be added", async () => {
    const p = await page(PC);
    await strategy(p, "buying", "long_straddle");
    const old = await p.js(`return deskApp.ui.data`);
    await set({ routes: { "/data/view": old } });   // the desk answers with the nearest expiry, as it does without prices
    await p.js(`document.querySelectorAll("#strategy-expiries [data-exp]")[1].click()`);
    let v = await look(p);
    const day = await label(p, v.tabs[1]);
    ok(!v.legs.length && !v.canAdd && v.note.includes(day), `at once: ${JSON.stringify(v)}`);
    await settled(p);
    v = await look(p);
    ok(v.on === v.tabs[1] && !v.legs.length && !v.canAdd && !v.checks && !v.edge && /has not sent prices/.test(v.note), JSON.stringify(v));
    await p.js(`const b=document.getElementById("add-to-basket"); b.disabled=false; b.click()`);
    v = await look(p);
    ok(!v.held.length && /Nothing was added/.test(v.notice), JSON.stringify(v));
    await set({ routes: {} });
    await p.js(`deskApp.refresh("none")`); await settled(p);
    v = await look(p);
    ok(v.legs.length === 2 && v.legs.every((l) => l.startsWith(day)) && v.canAdd, JSON.stringify(v));
    quiet(p);
  }],
  ["a basket on another expiry, or on two, says so", async () => {
    const p = await page(PC);
    await strategy(p, "selling", "short_straddle");
    await press(p, "add-to-basket");
    ok(!(await look(p)).warn, "one expiry, the picked one");
    await choose(p, 1);
    let v = await look(p);
    const [near, later] = [await label(p, v.tabs[0]), await label(p, v.tabs[1])];
    ok(v.warn.includes(`on ${near}, not on ${later}`), v.warn);
    await press(p, "add-to-basket");
    v = await look(p);
    ok(v.held.length === 4 && /different days/.test(v.warn) && v.warn.includes(`${near} and ${later}`), JSON.stringify(v));
    await press(p, "basket-gateway");
    await p.until(`!document.getElementById("gw-backdrop").hidden`, "the order window");
    const sub = await p.js(`return document.getElementById("gw-sub").textContent`);
    ok(sub.includes(`different expiries: ${near}, ${later}`), sub);
    quiet(p);
  }],
  ["the pick is kept across a reload, and a day that is over goes back to the nearest with a word", async () => {
    const p = await page(PC);
    await choose(p, 1);
    const want = (await look(p)).on;
    await page(PC, p); await settled(p);
    ok((await look(p)).on === want, "kept");
    await p.js(`const k=Object.keys(localStorage).find((x)=>x.startsWith("desk.basket.v1.")), s=JSON.parse(localStorage.getItem(k)); s.strategyExpiry="2020-01-02"; localStorage.setItem(k, JSON.stringify(s)); window.addEventListener("beforeunload", ()=>localStorage.setItem(k, JSON.stringify(s)))`);
    await page(PC, p); await settled(p);
    const v = await look(p);
    ok(v.on === v.tabs[0] && v.legs.length, JSON.stringify(v));
    quiet(p);
  }],
]);
