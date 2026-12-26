// The basket beside an option chain (basket.js), of an index and of a stock, on a computer and on a phone, on a real desk
// through stand_in.js. See README.md.
"use strict";
const { open, run, sleep } = require("./page.js");
const URL = process.env.PAGE_URL || "http://127.0.0.1:8801/";
const set = (p) => fetch(URL + "__test", { method: "POST", body: JSON.stringify(p) });
const sent = () => fetch(URL + "__test").then((r) => r.json()).then((s) => s.sent);
const ok = (x, what) => { if (!x) throw new Error(what); };
const PHONE = { w: 390, h: 844 }, PC = { w: 1280, h: 900 };

async function stockChain(name, lot, step) {
  await set({ routes: {} });   // the desk's own answer, not the one a test left
  const v = await fetch(`${URL}data/stock_chain?symbol=RELIANCE&mode=sim&spot=2955&iv=24&strikes=15`).then((r) => r.json());
  const quotes = {};
  v.rows.forEach((r, i) => {
    if (step) r.strike = 290 + (i - 7) * step;
    for (const k of ["ce", "pe"]) if (r[k]) {
      Object.assign(r[k].instrument, { ws_code: `NFO:${name}${r.strike}${k}`, rest_code: `NFO_${name}${r.strike}${k}`, lot_size: lot, strike: r.strike, expiry: v.expiry, option_type: k.toUpperCase(), name: `${name} ${r.strike} ${k === "ce" ? "CALL" : "PUT"}` });
      quotes[`NFO:${name}${r.strike}${k}`] = { ltp: r[k].ltp, bid: r[k].ltp, ask: r[k].ltp };
    }
  });
  return { chain: Object.assign(v, { symbol: name, name, mode: "live", source: "indstocks", lot_size: lot }), quotes };
}
async function index(o) {
  await set({ reset: true });
  const p = await open(URL, Object.assign({ page: "market" }, o));
  await ready(p);
  return p;
}
async function ready(p) {
  await p.until("window.deskApp && deskApp.ui.data && deskTrade.desk.lot && window.deskShowPage", "the page's scripts");
  await p.js(`deskSetArea("fno"); deskShowPage("market")`);
  await p.until(`document.querySelector("#chain td.gc-ltp[data-kind]") && document.getElementById("chain").getClientRects().length`, "the chain");
  await sleep(150);
}
async function stock(o, name, lot, step, more) {
  const { chain, quotes } = await stockChain(name || "RELIANCE", lot || 500, step);
  await set(Object.assign({ reset: true, quotes, routes: { "/data/stock_chain": chain } }, more));
  const p = await open(URL, o);
  await p.until("window.deskAreas && window.deskStocks && deskApp.ui.data && deskTrade.desk.lot", "the page's scripts");
  await openStock(p, name || "RELIANCE");
  return p;
}
async function openStock(p, name) {
  await p.js(`deskSetArea("stocks"); deskShowPage("stockchain"); deskStocks.open(${JSON.stringify(name)}, "chain")`);
  await p.until(`document.querySelector("#sc-table td.gc-ltp[data-kind]") && document.getElementById("sc-wrap").getClientRects().length`, "the stock's chain");
  await sleep(150);
}
const again = async (p, url) => { await p.w.loadURL(url || URL); };
// a real press at the middle of the price, as a finger or a mouse would
async function where(p, table, strike, kind) {
  return p.js(`const v=document.querySelector('#${table} tr.gc-row[data-strike="${strike}"] td[data-kind="${kind}"] .gc-val'), w=v.closest(".chain-wrap"), r=v.closest("tr");
    w.scrollTop=r.offsetTop-Math.min(140, w.clientHeight/3); await new Promise((x)=>setTimeout(x,60)); w.scrollIntoView({block:"start"}); scrollBy(0,-120); await new Promise((x)=>setTimeout(x,120));
    const b=v.getBoundingClientRect(); return { x: Math.round(b.x+b.width/2), y: Math.round(b.y+b.height/2) }`);
}
const mouse = (p, type, at) => p.w.webContents.sendInputEvent({ type, x: at.x, y: at.y, button: "left", clickCount: 1 });
async function tap(p, table, strike, kind) { const at = await where(p, table, strike, kind); mouse(p, "mouseDown", at); await sleep(30); mouse(p, "mouseUp", at); await sleep(60); }
const panel = (p, table) => p.js(`const g=document.getElementById(${JSON.stringify(table)}).closest(".bk-grid"), e=g.querySelector(".bk-panel"), r=e.getBoundingClientRect(); const f={}; e.querySelectorAll(".bk-facts > div").forEach((d)=>{ f[d.children[0].textContent]=d.children[1].textContent; });
  return { shown: !!e.getClientRects().length, beside: g.classList.contains("beside"), top: r.top, bottom: r.bottom, left: r.left, size: e.dataset.size, title: (e.querySelector(".h2")||{}).textContent, text: e.innerText, facts: f, graph: !!e.querySelector("svg"),
    rows: [...e.querySelectorAll(".bk-row")].map((x)=>[x.querySelector("[aria-selected=true]").textContent, x.querySelector(".bk-name b").textContent, x.querySelector(".bk-step b").textContent].join(" ")) }`);
const press = (p, sel) => p.js(`const e=[...document.querySelectorAll(${JSON.stringify(sel)})].find((x)=>x.getClientRects().length); if(!e) throw new Error("nothing on show at ${sel.replace(/"/g, "'")}"); e.click()`);
const strikes = (p, table) => p.js(`return [...document.querySelectorAll("#${table} tr.gc-row")].map((x)=>Number(x.dataset.strike))`);
const near = async (p, table, spot) => { const k = await strikes(p, table), i = k.findIndex((x) => x > spot); return k.slice(i - 3, i + 3); };
const box = (p) => p.js(`const b=document.getElementById("gw-backdrop"); return { open: !b.hidden, sub: document.getElementById("gw-sub").textContent, title: document.getElementById("gw-title").textContent, basket: document.getElementById("gw-basket").hidden ? "" : document.getElementById("gw-basket").textContent,
  legs: [...document.querySelectorAll("#gw-legs .gw-leg")].map((x)=>[x.querySelector(".gw-side [aria-selected=true]").textContent, x.querySelector(".gw-leg-name").textContent, x.querySelector(".gw-step input").value].join(" ")) }`);
const quiet = (p) => { const e = p.errors.filter((x) => !/EventSource/.test(x)); ok(!e.length, e.join()); p.close(); };
const spotOf = (p) => p.js(`return deskApp.ui.data.spot`);

run([
  ["an index: a price tapped is bought, then sold, then out, and the figures follow", async () => {
    const p = await index(PC), k = await near(p, "chain", await spotOf(p));
    let v = await panel(p, "chain");
    ok(v.shown && v.beside && /Tap a price/.test(v.text) && /Nifty basket/.test(v.title), JSON.stringify(v));
    ok(await p.js(`return document.getElementById("chain-basket-on").hidden && !document.getElementById("chain").classList.contains("narrow")`), "no switch with the panel beside the chain, and the chain stays wide");
    await tap(p, "chain", k[3], "U"); v = await panel(p, "chain"); ok(v.rows.length === 1 && v.rows[0].startsWith("B "), `bought: ${v.rows}`);
    ok(!(await box(p)).open && await p.js(`return !document.querySelector("#chain tr.sel")`), "a tap on a price opens nothing");
    await tap(p, "chain", k[3], "U"); v = await panel(p, "chain"); ok(v.rows.length === 1 && v.rows[0].startsWith("S ") && v.facts["Most you can lose"] === "No limit", `sold: ${JSON.stringify(v)}`);
    await tap(p, "chain", k[5], "U");
    const lot = await p.js(`return DESK.lot`), e = await p.js(`return deskApp.ui.basket.map((l)=>l.entry)`), pay = (e[1] - e[0]) * lot;
    v = await panel(p, "chain");
    const near1 = (t, x) => /^₹/.test(t || "") && Math.abs(Number(t.replace(/[₹,]/g, "")) - Math.abs(x)) <= 1;
    ok(v.graph && near1(v.facts["You receive"], pay) && near1(v.facts["Most you can make"], pay) && near1(v.facts["Most you can lose"], (k[5] - k[3]) * lot + pay), `${JSON.stringify(v.facts)} for ${pay}`);
    await tap(p, "chain", k[3], "U"); v = await panel(p, "chain"); ok(v.rows.length === 1 && v.rows[0].startsWith("B "), `out: ${v.rows}`);
    await press(p, ".bk-panel [data-k='clear']"); v = await panel(p, "chain"); ok(!v.rows.length && !(await p.js(`return deskApp.ui.basket.length`)), "cleared");
    quiet(p);
  }],
  ["an index: Review opens the order window with every option, and placing empties the basket", async () => {
    const p = await index(PC), k = await near(p, "chain", await spotOf(p));
    await tap(p, "chain", k[4], "U"); await tap(p, "chain", k[4], "U"); await tap(p, "chain", k[1], "L");
    await press(p, ".bk-panel [data-k$='|U|more']");
    ok(!(await sent()).some((x) => x.action === "execute"), "nothing is placed from the panel");
    await press(p, ".bk-panel [data-k='go']"); await sleep(700);
    let b = await box(p); ok(b.open && b.legs.length === 2 && /^Sell .* 2$/.test(b.legs[0]) && /^Buy .* 1$/.test(b.legs[1]) && b.basket === "Update basket", JSON.stringify(b));
    // the order window's change goes back into the basket, once
    await p.js(`document.querySelectorAll("#gw-legs .gw-leg")[1].querySelectorAll(".gw-step button")[1].click(); document.getElementById("gw-basket").click()`); await sleep(100);
    let v = await panel(p, "chain"); ok(!(await box(p)).open && v.rows.length === 2 && / 2$/.test(v.rows[1]), `updated: ${v.rows}`);
    await press(p, ".bk-panel [data-k='go']"); await p.until(`!document.getElementById("gw-sim").disabled`, "ready to place");
    await press(p, "#gw-sim"); await p.until(`document.getElementById("gw-backdrop").hidden`, "placed");
    const x = (await sent()).find((y) => y.action === "execute"); ok(x && x.legs.length === 2 && x.legs[0].side === "inverse" && x.legs[0].units === 2 && x.legs[1].units === 2, JSON.stringify(x));
    ok(!(await p.js(`return deskApp.ui.basket.length`)), "the basket is empty after it is placed");
    quiet(p);
  }],
  ["a phone: the switch, the sheet's three sizes, and scrolling is not a tap", async () => {
    const p = await index(PHONE), k = await near(p, "chain", await spotOf(p));
    let v = await panel(p, "chain"); ok(!v.shown && !v.beside, "no sheet before the switch");
    await tap(p, "chain", k[2], "L"); ok(!(await p.js(`return deskApp.ui.basket.length`)) && await p.js(`return !!document.querySelector("#chain tr.gc-actrow")`), "with the switch off a tap opens Buy, Sell and Chart as before");
    await press(p, "#chain-basket-on"); v = await panel(p, "chain"); ok(v.shown && /Tap a price/.test(v.text), "the sheet says what to do");
    await tap(p, "chain", k[2], "L"); await tap(p, "chain", k[3], "U"); v = await panel(p, "chain");
    const dock = await p.js(`return document.querySelector(".dock").getBoundingClientRect().top`);
    ok(v.rows.length === 2 && v.size === "1" && !v.graph && Math.abs(v.bottom - dock) <= 1 && v.left === 0, JSON.stringify([v, dock]));
    ok(await p.js(`return document.documentElement.scrollWidth`) <= 390, "no wider than the screen");
    ok(await p.js(`return [...document.querySelectorAll(".bk-facts b, .bk-name b")].every((e)=>e.scrollWidth<=e.clientWidth+1 && e.getBoundingClientRect().right<=390)`), "nothing is cut");
    await press(p, ".bk-grip"); v = await panel(p, "chain"); ok(v.size === "2" && v.graph, "bigger, with the picture");
    await press(p, ".bk-grip"); v = await panel(p, "chain"); ok(v.size === "0" && !v.rows.length && v.facts["You pay"], "one line");
    const at = await where(p, "chain", k[2], "U"); mouse(p, "mouseDown", at); mouse(p, "mouseMove", { x: at.x, y: at.y + 60 }); await sleep(30); mouse(p, "mouseUp", { x: at.x, y: at.y + 60 }); await sleep(80);
    ok((await p.js(`return deskApp.ui.basket.length`)) === 2, "a drag puts nothing in");
    await press(p, "#chain-basket-on"); v = await panel(p, "chain"); ok(!v.shown && await p.js(`return document.querySelector("#chain-basket-on i").textContent`) === "2", "off, the switch still says 2");
    quiet(p);
  }],
  ["a chain drawn again under the finger does not lose the tap", async () => {
    const p = await index(PC), k = await near(p, "chain", await spotOf(p)), at = await where(p, "chain", k[3], "L");
    mouse(p, "mouseDown", at); await p.js(`await deskApp.refresh("none", null, { silent: true })`); await sleep(50); mouse(p, "mouseUp", at); await sleep(80);
    const v = await panel(p, "chain"); ok(v.rows.length === 1, `one option: ${v.rows}`);
    quiet(p);
  }],
  ["each index has its own basket, and a reload keeps it", async () => {
    const p = await index(PC), k = await near(p, "chain", await spotOf(p));
    await tap(p, "chain", k[3], "U"); await again(p); await ready(p);
    ok((await panel(p, "chain")).rows.length === 1, "kept over a reload");
    // the page of another index (this desk answers for Nifty, so only what the page kept is looked at)
    ok(await p.js(`return Object.keys(localStorage).filter((x)=>x.startsWith("desk.basket.v1.")).join() === "desk.basket.v1.nifty" && !("basket" in JSON.parse(localStorage.getItem("desk.ui.v1")))`), "kept under its index");
    quiet(p);
  }],
  ["Greeks and History have no basket, and it is back with the prices", async () => {
    const p = await index(PC), k = await near(p, "chain", await spotOf(p));
    await tap(p, "chain", k[3], "U"); await press(p, '#chain-view [data-view="sens"]'); await sleep(150);
    let v = await panel(p, "chain"); ok(!v.shown && !v.beside, "none beside the Greeks");
    await press(p, '#chain-view [data-view="prices"]'); await sleep(150); v = await panel(p, "chain"); ok(v.shown && v.beside && v.rows.length === 1, "back");
    quiet(p);
  }],
  ["a stock: its own basket, apart from the index's and from other stocks'", async () => {
    const p = await stock(PC), k = await near(p, "sc-table", 2955);
    await tap(p, "sc-table", k[2], "U"); await tap(p, "sc-table", k[4], "U"); await tap(p, "sc-table", k[4], "U");
    let v = await panel(p, "sc-table"); ok(v.beside && /RELIANCE basket/.test(v.title) && v.rows.length === 2 && v.rows[1].startsWith("S "), JSON.stringify(v));
    ok(!(await p.js(`return deskApp.ui.basket.length`)), "the index's basket is untouched");
    const other = await stockChain("TCS", 175); await set({ quotes: other.quotes, routes: { "/data/stock_chain": other.chain } });
    await openStock(p, "TCS"); v = await panel(p, "sc-table"); ok(/TCS basket/.test(v.title) && !v.rows.length, `another stock's is empty: ${JSON.stringify(v)}`);
    const back = await stockChain("RELIANCE", 500); await set({ quotes: back.quotes, routes: { "/data/stock_chain": back.chain } });
    await again(p); await p.until("window.deskAreas && window.deskStocks && deskApp.ui.data && deskTrade.desk.lot", "the page again"); await openStock(p, "RELIANCE");
    v = await panel(p, "sc-table"); ok(v.rows.length === 2, `kept over a reload: ${v.rows}`);
    quiet(p);
  }],
  ["a stock: Review opens the order window, and placing empties that basket only", async () => {
    const p = await stock(PHONE), k = await near(p, "sc-table", 2955);
    await p.js(`deskApp.loadBasket([{ kind: "U", side: "direct", strike: 24000, expiry: "2027-01-05", units: 1, entry: 10 }], "Index one", null, null)`);
    await press(p, "#sc-basket-on"); await tap(p, "sc-table", k[2], "U"); await tap(p, "sc-table", k[4], "U"); await tap(p, "sc-table", k[4], "U");
    await press(p, ".bk-panel [data-k='go']"); await sleep(700);
    let b = await box(p); ok(b.open && /RELIANCE basket/.test(b.title) && b.legs.length === 2 && b.legs[1].startsWith("Sell") && b.basket === "Update basket", JSON.stringify(b));
    await p.js(`document.querySelectorAll("#gw-legs .gw-leg")[0].querySelectorAll(".gw-step button")[1].click(); document.getElementById("gw-basket").click()`); await sleep(80);
    ok((await panel(p, "sc-table")).rows[0].endsWith(" 2"), "the order window's change is in the basket");
    await press(p, ".bk-panel [data-k='go']"); await p.until(`!document.getElementById("gw-sim").disabled`, "ready to place");
    await press(p, "#gw-sim"); await p.until(`document.getElementById("gw-backdrop").hidden`, "placed");
    const x = (await sent()).find((y) => y.action === "execute"); ok(x && x.legs.length === 2 && x.legs[0].qty === 1000 && x.legs[0].side === "buy" && x.legs[1].side === "sell" && x.legs[1].qty === 500, JSON.stringify(x));
    ok(await p.js(`return deskApp.ui.basket.length === 1 && localStorage.getItem("desk.stock.baskets.v1") === "{}"`), "only the stock's basket is emptied");
    quiet(p);
  }],
  ["a stock's basket sent to Groww: kept until the orders are placed, then empty", async () => {
    const p = await stock(PC, "RELIANCE", 500, 0, { groww: { live_orders: true } }), k = await near(p, "sc-table", 2955);
    await tap(p, "sc-table", k[2], "U"); await tap(p, "sc-table", k[4], "U");
    await press(p, ".bk-panel [data-k='go']"); await p.until(`!document.getElementById("gw-sim").disabled`, "ready");
    await press(p, "#gw-groww"); await p.until(`!document.getElementById("groww-modal-backdrop").hidden`, "Groww's window");
    ok(await p.js(`return JSON.parse(localStorage.getItem("desk.stock.baskets.v1")).RELIANCE.length`) === 2, "kept while Groww is asked");
    ok(!(await sent()).some((x) => x.action === "place_basket"), "nothing sent without a yes");
    await p.until(`document.querySelectorAll("#groww-preview-table tbody tr").length === 2`, "both options in Groww's check");
    await p.js(`const i=document.getElementById("groww-stop"); i.value="5000"; i.dispatchEvent(new Event("change"))`);
    await p.until(`!document.getElementById("groww-modal-place").hidden`, "it can go"); await press(p, "#groww-modal-place");
    await p.until(`document.getElementById("groww-modal-backdrop").hidden`, "sent to the stand-in");
    ok(await p.js(`return localStorage.getItem("desk.stock.baskets.v1") === "{}"`), "empty after");
    quiet(p);
  }],
  ["nothing breaks on the index's side once a stock's page was open, and the panel's words fit", async () => {
    for (const w of [1240, 1280, 1366, 1600]) {
      const p = await stock({ w, h: 900 }), k = await near(p, "sc-table", 2955);
      await tap(p, "sc-table", k[2], "U"); await tap(p, "sc-table", k[0], "L");
      const cut = await p.js(`return [...document.querySelectorAll(".bk-panel .bk-name b, .bk-panel .bk-facts > div, .bk-panel .bk-name span")].filter((e)=>e.getClientRects().length && (e.scrollWidth>e.clientWidth+1 || e.getBoundingClientRect().right>e.closest(".bk-panel").getBoundingClientRect().right-8)).map((e)=>e.innerText)`);
      ok(!cut.length && (await panel(p, "sc-table")).beside, `at ${w}: ${cut}`);
      await p.js(`deskSetArea("fno"); deskShowPage("market")`); await sleep(120);
      await p.js(`deskApp.clearBasket()`);
      quiet(p);
    }
  }],
  ["options of two expiries: no profit picture, and half strikes show in full", async () => {
    const p = await stock(PC, "ITC", 1600, 2.5), k = (await strikes(p, "sc-table")).filter((x) => x % 5);
    ok(await p.js(`return [...document.querySelectorAll("#sc-table .strike-cell")].some((e)=>e.firstChild.textContent === "292.50")`), "the chain says 292.50");
    await tap(p, "sc-table", k[2], "U"); ok(/\d\.5 CE/.test((await panel(p, "sc-table")).rows[0]), "so does the basket");
    await p.js(`const b=JSON.parse(localStorage.getItem("desk.stock.baskets.v1")); b.ITC.push(Object.assign({}, b.ITC[0], { side: "inverse", expiry: "2027-02-25", instrument: Object.assign({}, b.ITC[0].instrument, { expiry: "2027-02-25" }) })); localStorage.setItem("desk.stock.baskets.v1", JSON.stringify(b))`);
    await again(p); await p.until("window.deskAreas && window.deskStocks && deskApp.ui.data && deskTrade.desk.lot", "the page again"); await openStock(p, "ITC");
    const v = await panel(p, "sc-table"); ok(v.rows.length === 2 && !v.graph && v.facts["Most you can lose"] === "–" && /different days/.test(v.text), JSON.stringify(v));
    quiet(p);
  }],
]);
