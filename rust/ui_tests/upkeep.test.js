// The screens of what keeps the desk going by itself: market days and the automatic login in Settings, the time without
// prices on the Algo page, real trades with their stops on the Orders page, and the stop in the Groww window.
// SHOTS=folder also takes the pictures.
"use strict";
const { open, run, sleep } = require("./page.js");
const assert = require("assert");
const URL_ = process.env.PAGE_URL || "http://127.0.0.1:8801/";
const SHOTS = process.env.SHOTS;
const steer = (p) => fetch(URL_ + "__test", { method: "POST", body: JSON.stringify(Object.assign({ reset: true }, p)) });
const seen = () => fetch(URL_ + "__test").then((r) => r.json());
const ready = (p) => p.until("window.deskShowPage && window.deskAreas && window.deskUpkeep", "the page");
const post = (path, b) => fetch(URL_ + path, { method: "POST", headers: { "Content-Type": "application/json", Origin: URL_.slice(0, -1) }, body: JSON.stringify(b) }).then((r) => r.json());
const SIZES = [["computer", { w: 1240, h: 900 }], ["phone", { w: 390, h: 844 }]];
const shot = async (p, el, name) => { if (!SHOTS) return; await p.js(`document.getElementById("${el}").scrollIntoView({ block: "start" }); scrollBy(0, -76)`); await sleep(250); await p.shot(`${SHOTS}/${name}.png`); };
const fits = (p, el) => p.js(`const c=document.getElementById("${el}"); const w=innerWidth; return [...c.querySelectorAll("*")].filter((e)=>e.offsetParent && !e.closest(".table-wrap") && e.getBoundingClientRect().right > w + 1).length === 0 && document.documentElement.scrollWidth <= w + 1`);
const text = (p, el) => p.js(`return document.getElementById("${el}").innerText`);

const t = (d, hm) => Date.parse(`${d}T${hm}:00+05:30`) / 1000;
const GAPS = { reports: [
  { id: 4, part: "real", index: "Nifty", source: "nifty", from: t("2026-12-28", "10:05"), to: t("2026-12-28", "12:01"), minutes: 116, cause: "prices", checked: 0, late: [], missed: [], again: [], unsure: [], real: ["NIFTY26DEC24100CE: 75 open, stop at Groww at 158.40"] },
  { id: 3, part: "simulator", index: "Nifty", source: "nifty", from: t("2026-12-28", "10:05"), to: t("2026-12-28", "12:01"), minutes: 116, cause: "prices", checked: 3, missed: [], again: [], unsure: [], real: [],
    late: [{ book: "Simulator", trade: "Short strangle", reason: "stop", at: t("2026-12-28", "10:41"), then: -5310, now: -420 }] },
  { id: 9, part: "algo", index: "Bank Nifty", source: "banknifty", from: t("2026-12-28", "10:06"), to: t("2026-12-28", "12:01"), minutes: 115, cause: "prices", checked: 4, unsure: [], real: [],
    late: [{ book: "Profile 2", trade: "Call debit spread 53200/53500", reason: "target", at: t("2026-12-28", "11:20"), then: 3150, now: 2480 }], missed: ["Profile 5: intraday call at 10:15"], again: ["Profile 1: the 11:15 multi-day signal still holds, opened at the prices of now"] },
  { id: 1, part: "algo", index: "Nifty", source: "nifty", from: t("2026-12-24", "15:20"), to: t("2026-12-28", "09:16"), minutes: 11, cause: "off", checked: 0, late: [], missed: [], again: [], unsure: [], real: [] }] };
const leg = (symbol, buy, qty, held, stop, more) => Object.assign({ symbol, exchange: "NSE", buy, qty, entry: 120, filled: qty, held, closed: false, stop }, more);
const REAL = { live_orders: true, lock: ["The market is closed. It opens Mon 28 Dec at 09:15."], trades: [
  { id: 2, at: t("2026-12-24", "10:12"), open: true, title: "Iron condor", segment: "FNO", product: "NRML", max_loss: 2500, notes: ["When a stop is reached Groww buys back that sold option alone. The others stay open, and the desk tells you."],
    legs: [leg("NIFTY26DEC24100CE", false, 75, 75, { trigger: 158.4, limit: 174.25, target: null, state: "at Groww" }), leg("NIFTY26DEC23900PE", false, 75, 75, { trigger: 151.2, limit: 166.3, target: null, state: "refused", error: "limit reached" }), leg("NIFTY26DEC24300CE", true, 75, 75, null), leg("NIFTY26DEC23700PE", true, 75, 75, null)] },
  { id: 1, at: t("2026-12-23", "11:02"), open: false, title: "Buy RELIANCE 29 DEC 2960 CALL", segment: "FNO", product: "NRML", max_loss: 3000, notes: [], legs: [leg("RELIANCE26DEC2960CE", true, 500, 0, { trigger: 25.5, limit: 22.95, target: [43.5, 43.5], state: "reached" }, { closed: true })] }] };

run([
  ...SIZES.flatMap(([name, size]) => ["light", "dark"].map((theme) => [`${name}, ${theme}: the four cards fit and say what they hold`, async () => {
    await steer({ routes: { "/data/upkeep/gaps": GAPS, "/data/upkeep/real": REAL } });
    const p = await open(URL_, Object.assign({ theme }, size)); await ready(p);
    await p.js(`deskShowPage("settings")`);
    await p.until(`document.querySelectorAll("#days-list .up-row").length === 6 && document.querySelectorAll("#logins [data-login]").length === 2`, "the settings cards");
    assert.ok(/Republic Day/.test(await text(p, "days-list")) && /Next opening: /.test(await text(p, "days-now")), await text(p, "days-card"));
    assert.ok(await fits(p, "days-card"), "market days fit"); assert.ok(await fits(p, "login-card"), "the login fits");
    await shot(p, "days-card", `days-${name}-${theme}`); await shot(p, "login-card", `login-${name}-${theme}`);
    await p.js(`deskShowPage("algo")`);
    await p.until(`document.querySelectorAll("#gaps-list .up-gap").length === 2`, "two outages");
    const g = await text(p, "gaps-list");
    assert.ok(/7 open trades gone through, 2 closed late/.test(g) && /it was at −₹5,310/.test(g) && /stop hit at 10:41 AM/.test(g) && /Signals not taken/.test(g) && /Mon,? 28 Dec, 10:05 AM to 12:01 PM/.test(g), g);
    assert.ok(await fits(p, "gaps-card"), "the time without prices fits");
    await shot(p, "gaps-card", `gaps-${name}-${theme}`);
    await p.js(`deskShowPage("orders")`);
    await p.until(`document.querySelectorAll("#real-list .up-trade").length === 2`, "the real trades");
    const r = await text(p, "real-card");
    assert.ok(/The market is closed/.test(r) && /no stop at Groww/i.test(r) && /Groww said: limit reached/.test(r) && /stop 158.40/.test(r), r);
    assert.ok(await fits(p, "real-card"), "the real trades fit");
    await shot(p, "real-card", `real-${name}-${theme}`);
    assert.deepEqual(p.errors.filter((e) => /upkeep/.test(e)), []);
    p.close();
  }])),
  ["a Muhurat evening is entered with its hours, shown as yours, and removed again", async () => {
    await steer();
    const p = await open(URL_, SIZES[1][1]); await ready(p);
    await p.js(`deskShowPage("settings")`); await p.until(`document.querySelectorAll("#days-list .up-row").length`, "the days");
    const hidden = () => p.js(`return document.getElementById("day-hours").offsetParent === null`);
    assert.equal(await hidden(), true);
    await p.js(`const k=document.getElementById("day-kind"); k.value="special"; k.dispatchEvent(new Event("change")); document.getElementById("day-date").value="2027-01-03"; document.getElementById("day-name").value="Test evening"`);
    assert.equal(await hidden(), false);
    await p.js(`document.getElementById("day-save").click()`);
    await p.until(`/Test evening, entered by you/.test(document.getElementById("days-list").innerText)`, "the day");
    assert.ok(/6:15 PM to 7:15 PM/.test(await text(p, "days-list")));
    await p.js(`document.querySelector('[data-day-off="2027-01-03"]').click()`);
    await p.until(`!/Test evening/.test(document.getElementById("days-list").innerText)`, "it is gone");
    // refused in words: no day picked
    await p.js(`document.getElementById("day-date").value=""; document.getElementById("day-save").click()`);
    await p.until(`/Pick the day/.test(document.getElementById("days-msg").innerText)`, "the reason");
    p.close();
  }],
  ["the login is saved, never shown again, and removed", async () => {
    await steer();
    await post("data/upkeep/login", { broker: "indstocks", action: "remove" });
    const p = await open(URL_, SIZES[0][1]); await ready(p);
    await p.js(`deskShowPage("settings")`); await p.until(`document.querySelectorAll("#logins [data-login]").length === 2`, "the logins");
    const fill = (f, v) => p.js(`document.querySelector('[data-login=indstocks] [data-f=${f}]').value=${JSON.stringify(v)}`), press = (a) => p.js(`document.querySelector('[data-login=indstocks] [data-do=${a}]').click()`);
    const box = () => p.js(`return document.querySelector("[data-login=indstocks]").innerText`);
    await fill("client_id", "CLIENT77"); await fill("mpin", "4821"); await fill("totp_secret", "not-a-secret-1"); await press("save");
    await p.until(`/not an authenticator secret/.test(document.querySelector("[data-login=indstocks]").innerText)`, "the refusal");
    await fill("totp_secret", "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"); await press("save");
    await p.until(`document.querySelector("[data-login=indstocks] [data-do=renew]")`, "it is set");
    assert.ok(/waits for the morning/i.test(await box()), await box());
    const all = await p.js(`return document.documentElement.outerHTML + [...document.querySelectorAll("input")].map((i)=>i.value).join()`);
    for (const s of ["CLIENT77", "4821", "GEZDGNBV"]) assert.ok(!all.includes(s), s);
    await p.js(`window.confirm=()=>true`); await press("remove");
    await p.until(`/not set/i.test(document.querySelector("[data-login=indstocks]").innerText)`, "it is removed");
    p.close();
  }],
  ["the Groww window asks for a stop, shows what waits at Groww, and stays shut while locked", async () => {
    await steer({ groww: { live_orders: true } });
    const p = await open(URL_, SIZES[1][1]); await ready(p);
    const inst = (await seen()).results[0];
    const job = { legs: [{ instrument: inst, side: "buy", qty: 500, entry: 31.5 }], shares: false, title: "Buy RELIANCE 29 DEC 2960 CALL", levels: { sl_gd: -3000, target_gd: 6000 } };
    const go = (lv) => p.js(`deskApp.openGrowwWindow(${JSON.stringify(Object.assign({}, job, { levels: lv }))})`);
    const place = () => p.js(`return !document.getElementById("groww-modal-place").hidden`);
    await go(job.levels);
    await p.until(`!document.getElementById("groww-stops").hidden`, "the stop");
    const s = await text(p, "groww-stops");
    assert.ok(/sells 500 when it falls to 25.50/.test(s) && /target at 43.50/.test(s), s);
    assert.equal(await place(), true);
    assert.ok(await fits(p, "groww-modal-backdrop"), "it fits a phone");
    if (SHOTS) { await sleep(200); await p.shot(`${SHOTS}/groww-window-phone.png`); }
    // no stop: no way to send it, and why
    await p.js(`const i=document.getElementById("groww-stop"); i.value=""; i.dispatchEvent(new Event("change"))`);
    await p.until(`/Set a stop loss first/.test(document.getElementById("groww-modal-error").innerText)`, "the reason");
    assert.equal(await place(), false);
    await steer({ groww: { live_orders: true, lock: ["The INDstocks token is expired: there are no live prices to go by."] } });
    await go(job.levels);
    await p.until(`/INDstocks token is expired/.test(document.getElementById("groww-modal-error").innerText)`, "the lock");
    assert.equal(await place(), false);
    await steer({ groww: { live_orders: true } });
    await go(job.levels); await p.until(`!document.getElementById("groww-modal-place").hidden`, "ready");
    await p.js(`document.getElementById("groww-modal-place").click()`);
    await p.until(`document.getElementById("groww-modal-backdrop").hidden`, "sent");
    const sent = (await seen()).sent.filter((x) => x.action === "place_basket");
    assert.ok(sent.length === 1 && sent[0].stop === 3000 && sent[0].target === 6000 && sent[0].confirm === true, JSON.stringify(sent));
    p.close();
  }],
]);
