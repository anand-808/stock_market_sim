// Groww's connection is the Nifty desk's. Every index shows how it stands, and no other index's page sends an order or a
// token to it. Needs the desk started with --indices banknifty,sensex,finnifty,midcpnifty.
"use strict";
const { open, run, sleep } = require("./page.js");
const assert = require("assert");
const URL_ = process.env.PAGE_URL || "http://127.0.0.1:8801/";
const SHOTS = process.env.SHOTS;
const steer = (p) => fetch(URL_ + "__test", { method: "POST", body: JSON.stringify(Object.assign({ reset: true }, p)) });
const sent = () => fetch(URL_ + "__test").then((r) => r.json()).then((s) => s.sent.filter((x) => x.to === "groww" || x.to === "elsewhere"));
const text = (p, id) => p.js(`return document.getElementById("${id}").innerText`);
const LEG = `{side:"direct",kind:"upper",strike:25000,expiry:"2026-12-29",units:1,entry:10}`;
const ORDERS = [{ trading_symbol: "NIFTY26DEC25000CE", transaction_type: "BUY", quantity: 75, order_status: "OPEN", groww_order_id: "GMK1" }];

async function on(index, size) {
  const p = await open(URL_, Object.assign({ w: 1280, h: 900 }, size));
  await p.js(`document.cookie="desk_index=${index}; path=/"; location.reload()`).catch(() => {});
  await sleep(500);
  await p.until(`window.deskShowPage && window.deskTrade && window.deskApp && window.DESK.key==="${index}"`, index, 30000);
  return p;
}

run([
  ...["nifty", "banknifty", "sensex", "finnifty", "midcpnifty"].map((index) => [`${index}: Groww shows as it is, and only Nifty offers to send to it`, async () => {
    const here = index === "nifty";
    await steer({ groww: { live_orders: true, orders: ORDERS } });   // the case that matters most: real orders on
    const p = await on(index);
    await p.until(`/Ready/.test(document.getElementById("groww-badge").innerText)`, "the badge");
    if (SHOTS) await p.shot(`${SHOTS}/groww-${index}.png`);
    await p.js(`deskShowPage("settings")`);
    await p.until(`/Groww\\s*connected/.test(document.getElementById("health").innerText)`, "Settings");
    assert.ok(/ON, from the Nifty page only/.test(await text(p, "health")) !== here, await text(p, "health"));
    assert.equal(await p.js(`return document.getElementById("groww-connect-btn").disabled`), !here);
    // written before desk.js puts the index's own name into the page's texts, which must leave "the Nifty page" alone
    if (!here) assert.deepEqual([await p.js(`return document.getElementById("exec-real").textContent`), /from the Nifty page only/.test(await text(p, "groww-conn-note"))], ["Real orders: Nifty page only", true]);
    await p.js(`deskShowPage("orders")`);
    await p.until(`document.querySelector("#groww-orders-table tbody tr")`, "the orders");
    assert.ok((here ? /Modify/ : /Change it on the Nifty page/).test(await text(p, "groww-orders-table")), await text(p, "groww-orders-table"));
    await p.js(`deskApp.loadBasket([${LEG}], "Test", null, null)`);
    assert.equal(await p.js(`return document.getElementById("exec-real").disabled`), !here);
    await p.js(`deskTrade.openGateway({ title: "Test", legs: [${LEG}], source: "basket", levels: null })`);
    assert.deepEqual(await p.js(`const b=document.getElementById("gw-groww"); return [b.disabled, b.innerText]`), here ? [false, "Send to Groww"] : [true, "Real orders: Nifty page only"]);
    if (SHOTS && !here) { await sleep(300); await p.shot(`${SHOTS}/order-box-${index}.png`); }
    if (!here) {
      await p.js(`deskApp.openGrowwWindow(null)`);
      assert.ok(await p.js(`return document.getElementById("groww-modal-backdrop").hidden`), "no order window");
      assert.deepEqual(await sent(), [], "the page sent nothing to Groww");
      // and past the page: the desk itself turns every one down
      for (const action of ["preview_basket", "place_basket", "place_order", "modify_order", "cancel_order", "square_off", "connect", "disconnect"]) {
        const r = await p.js(`const r=await fetch("/data/groww",{method:"POST",body:JSON.stringify({action:"${action}",confirm:true,access_token:"x"})}); return [r.status,(await r.json()).error]`);
        assert.ok(r[0] === 400 && /worked from the Nifty page/.test(r[1]), `${action}: ${r}`);
      }
    }
    p.close();
  }]),
  ["the desk gives no answer: the badge says so, and comes back by itself", async () => {
    await steer({ groww: { live_orders: false } });
    const p = await on("sensex");
    const look = `document.dispatchEvent(new Event("visibilitychange"))`, badge = (re) => p.until(`${re}.test(document.getElementById("groww-badge").innerText)`, String(re));
    await badge(/Ready/);
    await steer({ groww: { down: true } }); await p.js(look); await badge(/no answer/);
    await steer({ groww: { live_orders: false } }); await p.js(look); await badge(/Ready/);
    p.close();
  }],
  ["another index on a phone: the order box says where real orders go from", async () => {
    await steer({ groww: { live_orders: false } });
    const p = await on("banknifty", { w: 390, h: 844 });
    await p.until(`/Ready/.test(document.getElementById("groww-badge").innerText)`, "the badge");
    await p.js(`deskTrade.openGateway({ title: "Test", legs: [${LEG}], source: "basket", levels: null })`); await sleep(300);
    const r = await p.js(`const e=document.getElementById("gw-groww").getBoundingClientRect(); return [e.left, e.right, innerWidth, document.documentElement.scrollWidth]`);
    assert.ok(r[0] >= 0 && r[1] <= r[2] && r[3] <= r[2], `it fits: ${r}`);
    if (SHOTS) await p.shot(`${SHOTS}/order-box-phone.png`);
    p.close();
  }],
]);
