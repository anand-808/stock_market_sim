// A stock's own page (stocks.js) and the ways into it, the Groww option on a stock order, and the pages each side of the
// desk has for itself, on a real desk through stand_in.js, which plays the broker and Groww. See README.md.
"use strict";
const { open, run, sleep } = require("./page.js");
const URL = process.env.PAGE_URL || "http://127.0.0.1:8801/";
const set = (p) => fetch(URL + "__test", { method: "POST", body: JSON.stringify(p) });
const state = () => fetch(URL + "__test").then((r) => r.json());
const ok = (x, what) => { if (!x) throw new Error(what); };
const PHONE = { w: 390, h: 844 }, PC = { w: 1240, h: 900 };

// a live chain of a stock: the desk's simulated one with the broker's codes
async function chain(strikes) {
  const v = await fetch(`${URL}data/stock_chain?symbol=RELIANCE&mode=sim&spot=2955&iv=24&strikes=${strikes || 15}`).then((r) => r.json());
  for (const r of v.rows) for (const k of ["ce", "pe"]) if (r[k]) { r[k].oi = 1000 + r.strike; Object.assign(r[k].instrument, { ws_code: `NFO:${r.strike}${k}`, rest_code: `NFO_${r.strike}${k}`, lot_size: 500 }); }
  return Object.assign(v, { mode: "live", source: "indstocks", lot_size: 500 });
}
async function page(o, s) {
  const c = await chain();
  const quotes = { "NSE:2885": { ltp: 2955, bid: 2954.9, ask: 2955.1 } };
  for (const r of c.rows) for (const k of ["ce", "pe"]) if (r[k]) quotes[`NFO:${r.strike}${k}`] = { ltp: r[k].ltp, bid: r[k].ltp, ask: r[k].ltp };
  await set(Object.assign({ reset: true, picks: true, quotes, routes: { "/data/stock_chain": c } }, s));
  const p = await open(URL, o);
  await p.until("window.deskAreas && window.deskStocks && window.deskApp && deskApp.ui.data && deskTrade.desk.lot", "the page's scripts");
  return p;
}
const text = (p, sel) => p.js(`const e=document.querySelector(${JSON.stringify(sel)}); return e ? e.innerText : ""`);
const go = (p, name) => p.js(`deskShowPage(${JSON.stringify(name)})`);
const click = (p, sel) => p.js(`const e=[...document.querySelectorAll(${JSON.stringify(sel)})].find((x)=>x.getClientRects().length); if(!e) throw new Error("nothing on show at ${sel.replace(/"/g, "'")}"); e.click()`);
const at = (p) => p.js(`return { page: document.getElementById("app").dataset.current, y: Math.round(scrollY), chain: !!document.getElementById("sc-table").getClientRects().length, graph: !!document.getElementById("stk-graph-pane").getClientRects().length, back: document.getElementById("stk-back").innerText, menu: (document.querySelector('.nav-item[aria-current=page]')||{dataset:{}}).dataset.go }`);
const chainUp = `document.querySelector("#sc-table .gc-row") && document.getElementById("sc-table").getClientRects().length`;
const graphUp = `document.querySelector("#stk-graph canvas") && document.getElementById("stk-graph").getClientRects().length && document.getElementById("stk-move-line").innerText`;
const search = async (p, word) => { await p.js(`const i=document.getElementById("gs-input"); document.getElementById("app").classList.add("find-open"); i.value=${JSON.stringify(word)}; i.dispatchEvent(new Event("input",{bubbles:true}))`); await p.until(`document.querySelectorAll("#gs-results .gs-row").length && !document.getElementById("gs-results").hidden`, "search results"); };
const press = (p, row, word) => p.js(`const r=[...document.querySelectorAll("#gs-results .gs-row")].find((x)=>x.innerText.includes(${JSON.stringify(row)})); const b=[...r.querySelectorAll("button")].find((x)=>x.innerText===${JSON.stringify(word)}); if(!b) throw new Error("no ${word}: "+r.innerText); b.click()`);

run([
  ["a stock tapped on Option trades opens its option chain, and back returns to the same place", async () => {
    for (const size of [PC, PHONE]) {
      const p = await page(size); await p.js(`deskSetArea("stocks")`); await go(p, "optiontrades"); await p.until(`document.querySelector("#trd-page .pk-main[data-chain]")`, "the picks");
      ok(!(await state()).asked.length, "no chain is read before a stock is tapped");
      await p.js(`scrollTo(0, 260)`); await sleep(120); const y = (await at(p)).y; ok(y > 100, `scrolled: ${y}`);
      await click(p, "#trd-page .pk-main[data-chain]"); await p.until(chainUp, "the chain");
      let a = await at(p); ok(a.page === "stock" && a.chain && !a.graph && a.menu === "optiontrades" && /Option trades/.test(a.back) && a.y === 0, JSON.stringify(a));
      const asked = (await state()).asked.filter((u) => u.includes("stock_chain")); ok(asked.length === 1 && /symbol=BSE&/.test(asked[0]), `only the one tapped: ${asked}`);
      ok(await p.js(`return document.documentElement.scrollWidth`) <= size.w, "no wider than the screen");
      await click(p, "#stk-back"); await p.until(`document.getElementById("app").dataset.current === "optiontrades"`, "back"); await sleep(250);
      a = await at(p); ok(Math.abs(a.y - y) < 30, `the same place: ${a.y}, was ${y}`);
      ok(!p.errors.length, p.errors.join()); p.close();
    }
  }],
  ["the graph and the chain lead to each other, and back goes one step at a time", async () => {
    const p = await page(PHONE); await p.js(`deskSetArea("stocks")`); await go(p, "breakouts");
    await p.js(`deskStocks.open("RELIANCE", "graph")`); await p.until(graphUp, "the graph");
    ok(/₹2,95\d\.\d\d/.test(await text(p, "#stk-price")) && /^\+.*today$/.test((await text(p, "#stk-move-line")).trim()), await text(p, "#stk-move-line"));
    ok(await p.js(`return [...document.querySelectorAll("#stk-ranges [data-range]")].map((b)=>b.innerText).join()`) === "1D,1W,1M,3M,6M,1Y,All", "the ranges");
    for (const [r, word] of [["1W", /past week/], ["6M", /past 6 months/], ["ALL", /since/]]) { await click(p, `[data-range="${r}"]`); await p.until(`${word}.test(document.getElementById("stk-move-line").innerText)`, r); }
    ok(/INDstocks has prices from/.test(await text(p, "#stk-graph-note")), "All says how far back it goes");
    await click(p, "[data-candles]"); ok(await p.js(`return document.querySelector("[data-candles]").getAttribute("aria-pressed")`) === "true", "candles");
    ok(await p.js(`const f=document.getElementById("stk-foot").getBoundingClientRect(), d=document.querySelector(".dock").getBoundingClientRect(); return f.bottom <= d.top + 1 && f.height > 40`), "Buy and Sell stay above the switch");
    await click(p, "#stk-pill"); await p.until(chainUp, "Chain opens the chain");
    // one contract's own graph, in the same place
    await p.js(`document.querySelector("#sc-table .gc-row").click()`); await p.js(`[...document.querySelectorAll(".gc-actrow .chart")][0].click()`);
    await p.until(`/CE$/.test(document.getElementById("stk-name").innerText) && ${graphUp}`, "the option's graph");
    ok(await p.js(`return document.querySelectorAll("#stk-ranges [data-range]").length`) === 4 && (await at(p)).page === "stock", "an option has 4 ranges");
    await p.js(`history.back()`); await p.until(chainUp, "the browser's back goes to the chain");
    await click(p, "#stk-back"); await p.until(graphUp, "then the graph");
    await click(p, "#stk-back"); await p.until(`document.getElementById("app").dataset.current === "breakouts"`, "then the page it was opened from");
    // left by the menu, the steps are over
    await p.js(`deskStocks.open("RELIANCE")`); await p.until(chainUp, "again"); await go(p, "today"); await p.js(`history.back()`); await sleep(200);
    ok((await at(p)).page === "today", "a stale step moves nothing"); ok(!p.errors.length, p.errors.join()); p.close();
  }],
  ["search opens a stock's graph or its chain, and an option's own expiry", async () => {
    const p = await page(PHONE); await go(p, "market");
    await search(p, "RELIANCE"); ok(await p.js(`return document.documentElement.scrollWidth`) <= 390, "the results fit the phone");
    await press(p, "INDUSTRIES", "Chain"); await p.until(chainUp, "the chain from search");
    let a = await at(p); ok(/Market/.test(a.back), a.back);
    await click(p, "#stk-back"); await p.until(`document.getElementById("app").dataset.current === "market" && document.getElementById("app").dataset.area === "fno"`, "back on the F&O side it came from");
    await search(p, "RELIANCE"); await press(p, "INDUSTRIES", "Chart"); await p.until(graphUp, "the graph from search");
    await search(p, "RELIANCE"); await press(p, "2960", "Chain"); await p.until(chainUp, "an option's chain");
    ok((await state()).asked.filter((u) => u.includes("stock_chain")).pop().includes("expiry=2026-12-29"), "on its expiry");
    ok(!p.errors.length, p.errors.join()); p.close();
  }],
  ["any option in the chain can be bought or sold, and shares from the graph", async () => {
    const p = await page(PC); await p.js(`deskSetArea("stocks"); deskStocks.open("RELIANCE")`); await p.until(chainUp, "the chain");
    const strike = await p.js(`const r=[...document.querySelectorAll("#sc-table .gc-row")].find((x)=>Number(x.dataset.strike)>2955); r.querySelector(".gc-edge.put .chain-bs.sell").click(); return r.dataset.strike`);
    await p.until(`!document.getElementById("gw-backdrop").hidden && /sell/i.test(document.getElementById("gw-sim").innerText)`, "the order box");
    ok(new RegExp(`${Number(strike).toLocaleString("en-IN").replace(",", ",?")}`).test(await text(p, "#gw-title")) && /PUT|PE/i.test(await text(p, "#gw-title")), await text(p, "#gw-title"));
    await click(p, "#gw-close"); await click(p, "#stk-pill"); await p.until(graphUp, "the graph");
    await p.js(`[...document.querySelectorAll("#stk-foot button")].find((b)=>b.innerText==="Buy").click()`);
    await p.until(`!document.getElementById("gw-backdrop").hidden && /RELIANCE/.test(document.getElementById("gw-title").innerText)`, "shares in the order box");
    ok(!p.errors.length, p.errors.join()); p.close();
  }],
  ["what is missing is said: no broker, a failed read, a stock with no options", async () => {
    let p = await page(PHONE, { graph: "off", routes: {}, quotes: {} }); await p.js(`deskSetArea("stocks"); deskStocks.open("RELIANCE", "graph")`);
    await p.until(`/INDstocks/.test(document.getElementById("stk-none").innerText)`, "why there is no graph");
    await click(p, "#stk-pill"); await p.until(`/need INDstocks/.test(document.getElementById("sc-status").innerText)`, "why there is no chain");
    await p.js(`document.getElementById("sc-spot").value="2955"; document.getElementById("sc-go").click()`); await p.until(chainUp, "a simulated chain");
    ok(/Simulated/.test(await text(p, "#sc-status")), await text(p, "#sc-status")); p.close();
    p = await page(PHONE, { graph: "fail" }); await p.js(`deskSetArea("stocks"); deskStocks.open("RELIANCE", "graph")`);
    await p.until(`/did not send/.test(document.getElementById("stk-none").innerText)`, "the broker's error"); p.close();
    p = await page(PHONE, { graph: "yesterday" }); await p.js(`deskSetArea("stocks"); deskStocks.open("ZYDUS", "graph")`); await p.until(graphUp, "a stock outside F&O");
    ok(/ on \d/.test(await text(p, "#stk-move-line")), `yesterday's move names its day: ${await text(p, "#stk-move-line")}`);
    ok(await p.js(`return document.getElementById("stk-pill").hidden`) && /No options trade/.test(await text(p, "#stk-graph-note")), "no Chain button"); ok(!p.errors.length, p.errors.join()); p.close();
  }],
  ["the Option chain page lists the stocks and remembers the last ones", async () => {
    const p = await page(PHONE); await p.js(`deskSetArea("stocks")`); await go(p, "stockchain"); await p.until(`document.querySelector("#sc-list .sc-row")`, "the list");
    ok(!(await state()).asked.length, "nothing is read for the list");
    await p.js(`const i=document.getElementById("sc-symbol"); i.value="reli"; i.dispatchEvent(new Event("input",{bubbles:true}))`); await click(p, "#sc-list .sc-row"); await p.until(chainUp, "its chain");
    await click(p, "#stk-back"); await p.js(`const i=document.getElementById("sc-symbol"); i.value=""; i.dispatchEvent(new Event("input",{bubbles:true}))`);
    ok(/You looked at\s+RELIANCE/i.test(await text(p, "#sc-list")), await text(p, "#sc-list")); p.close();
  }],
  ["a stock order can go to Groww: checked first, and sent only with real orders on and a yes", async () => {
    for (const live of [false, true]) {
      const p = await page(live ? PC : PHONE, { groww: { live_orders: live } }); await p.js(`deskSetArea("stocks"); deskStocks.open("RELIANCE")`); await p.until(chainUp, "the chain");
      await p.js(`const v=${JSON.stringify((await chain()).rows[15].ce.instrument)}; deskTrade.openOutright(v, "buy")`);
      await p.until(`!document.getElementById("gw-groww").hidden && !document.getElementById("gw-sim").disabled`, "both ways to place it");
      await click(p, "#gw-groww"); await p.until(`!document.getElementById("groww-modal-backdrop").hidden && document.querySelector("#groww-preview-table tbody tr")`, "Groww's check");
      const sent = async () => (await state()).sent.filter((x) => x.to === "groww"), check = (await sent())[0];
      ok(check.action === "preview_basket" && check.book === "stocks" && check.order_type === "LIMIT" && check.product === "NRML" && check.legs[0].qty === 500, JSON.stringify(check));
      const all = await text(p, "#groww-modal-backdrop"); ok(/Real money/.test(all) && /The stop below waits at Groww/.test(all) && !/nifty/i.test(all), all);
      if (!live) {
        ok(/Real orders are off/.test(all) && await p.js(`return document.getElementById("groww-modal-place").hidden`), "no way to confirm with real orders off");
      } else {
        ok((await sent()).every((x) => x.action !== "place_basket"), "nothing goes before the yes");
        // no stop yet: it can't go
        ok(/Set a stop loss first/.test(all) && await p.js(`return document.getElementById("groww-modal-place").hidden`), all);
        await p.js(`const i=document.getElementById("groww-stop"); i.value="4000"; i.dispatchEvent(new Event("change"))`); await p.until(`!document.getElementById("groww-modal-place").hidden`, "it can go");
        await click(p, "#groww-modal-place"); await p.until(`document.getElementById("app").dataset.current === "orders" && /RELIANCE26DEC/.test(document.getElementById("groww-orders-table").innerText)`, "it shows in Groww orders");
        const o = (await sent()).filter((x) => x.action === "place_basket"); ok(o.length === 1 && o[0].confirm === true && o[0].stop === 4000 && o[0].book === "stocks" && o[0].legs[0].entry === check.legs[0].entry, JSON.stringify(o));
        // each side lists its own
        await p.js(`deskSetArea("fno")`); await p.until(`/1 stock order is on the Stocks side/.test(document.getElementById("groww-other-side").innerText)`, "F&O says where it is");
        ok(!/RELIANCE/.test(await text(p, "#groww-orders-table")), "not in the F&O list");
      }
      ok(!p.errors.length, p.errors.join()); p.close();
    }
  }],
  ["a stock order says why it can't go to Groww", async () => {
    const p = await page(PHONE); await p.js(`deskSetArea("stocks"); deskTrade.openOutright(${JSON.stringify((await chain()).rows[15].ce.instrument)}, "buy")`);
    await p.until(`!document.getElementById("gw-sim").disabled`, "a price"); await click(p, "#gw-groww"); await p.until(`/Groww is not connected/.test(document.getElementById("gw-alert").innerText)`, "not connected");
    await p.js(`document.getElementById("gw-use-gtt").checked=true`); await click(p, "#gw-groww"); await p.until(`/Untick/.test(document.getElementById("gw-alert").innerText)`, "a waiting order");
    const sent = async () => (await state()).sent.filter((x) => x.to === "groww" || /place|execute/.test(x.action)).length;
    ok(!(await sent()), "nothing was sent"); await click(p, "#gw-close");
    await set({ routes: {}, groww: { live_orders: true } });
    const sim = await fetch(`${URL}data/stock_chain?symbol=RELIANCE&mode=sim&spot=2955&iv=24&strikes=3`).then((r) => r.json());
    await p.js(`deskTrade.openOutright(${JSON.stringify(sim.rows[3].ce.instrument)}, "buy")`); await p.until(`!document.getElementById("gw-sim").disabled`, "its price"); await click(p, "#gw-groww");
    await p.until(`/made-up price/.test(document.getElementById("gw-alert").innerText)`, "a simulated price"); ok(!(await sent()), "nothing was sent, even with Groww connected"); p.close();
  }],
  ["each side has its own Today, Journal, Charts, Models, News and Groww orders", async () => {
    for (const size of [PC, PHONE]) {
      const p = await page(size, { groww: { live_orders: false, orders: [{ trading_symbol: "NIFTY08DEC25750CE", transaction_type: "BUY", quantity: 75, order_status: "OPEN", segment: "FNO", groww_order_id: "A" }] } });
      const body = () => p.js(`return document.querySelector(".viz-root").innerText`);
      const menu = await p.js(`deskSetArea("stocks"); return document.getElementById("side-nav").textContent`); ok(/More on stocks/.test(menu), "the menu's second group is the side's own");
      for (const name of ["today", "positions", "charts", "models", "news", "orders"]) {
        await go(p, name); await sleep(700);
        const t = await body(), hit = t.match(/.{0,50}(nifty|sensex|\bvix\b).{0,50}/i);
        ok(!hit, `${name} on Stocks, ${size.w} wide: ${hit && hit[0]}`); ok(!/undefined|NaN|null/.test(t), `${name} shows a hole`);
        ok(await p.js(`return document.documentElement.scrollWidth`) <= size.w, `${name} is wider than the screen`);
        // the switch stays on the page and shows the other side's
        await p.js(`[...document.querySelectorAll("button[data-area=fno]")].find((b)=>b.getClientRects().length).click()`); await sleep(700);
        ok((await at(p)).page === name && (await body()) !== t, `${name}: the switch stays and changes it`);
        const left = await p.js(`return [...document.querySelectorAll('[data-side="stocks"]')].filter((e)=>e.getClientRects().length).map((e)=>e.id||e.innerText.slice(0,40))`); ok(!left.length, `${name} on F&O still shows the Stocks side's ${left}`);
        await p.js(`[...document.querySelectorAll("button[data-area=stocks]")].find((b)=>b.getClientRects().length).click()`); await sleep(100);
      }
      ok(!p.errors.length, p.errors.join()); p.close();
    }
  }],
]);
