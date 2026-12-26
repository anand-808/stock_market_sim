// The guarded login: the location, the history in Settings, logging a device out, the authenticator codes. Needs a desk
// started with a login and OPTIONSELLING_LOGIN_GUARD=1 on a new database (see login.test.js), and stand_in.js before it.
// PLAIN_URL names a stand-in before a desk with the same login and no guard (Bharat's). SHOTS=folder takes the pictures.
"use strict";
const assert = require("assert");
const crypto = require("crypto");
const { session } = require("electron");
const { open, run, sleep, app } = require("./page.js");
const URL_ = process.env.PAGE_URL || "http://127.0.0.1:8801/", PLAIN = process.env.PLAIN_URL;
const USER = process.env.DESK_USER || "desk_user", PASS = process.env.DESK_PASS || "test-pass-123";
const PC = { w: 1240, h: 900, ip: "203.0.113.24" }, PHONE = { w: 390, h: 844, ip: "198.51.100.7" };
const IPHONE = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.1 Mobile/15E148 Safari/604.1";
const shot = async (p, name, sel) => {
  if (!process.env.SHOTS) return;
  if (sel) await p.js(`document.querySelector(${JSON.stringify(sel)}).scrollIntoView({ block: "start" }); scrollBy(0, -80)`);
  await sleep(250); await p.shot(`${process.env.SHOTS}/${name}.png`);
};
// a page whose browser answers the location question with a place, or with a no
async function browser(where, o, url = URL_) {
  const part = "g" + Math.random();
  const asked = [];
  app.once("browser-window-created", (e, w) => {
    w.webContents.session.setPermissionRequestHandler((wc, what, done) => { asked.push(what); done(what !== "geolocation" || !!where); });
    w.webContents.session.setPermissionCheckHandler((wc, what) => what !== "geolocation" || !!where);
    if (o.ua) w.webContents.setUserAgent(o.ua);
    // the visitor's address, as Caddy would write it
    if (o.ip) w.webContents.session.webRequest.onBeforeSendHeaders((d, done) => done({ requestHeaders: Object.assign(d.requestHeaders, { "X-Forwarded-For": o.ip }) }));
  });
  const p = await open(url + "login", o);
  const d = p.w.webContents.debugger;
  d.attach("1.3");
  if (where) await d.sendCommand("Emulation.setGeolocationOverride", { latitude: where[0], longitude: where[1], accuracy: where[2] });
  await p.until(`document.getElementById("login-form")`, "the login page");
  return Object.assign(p, { asked });
}
const enter = (p, pass = PASS) => p.js(`document.getElementById("login-user").value=${JSON.stringify(USER)}; document.getElementById("login-pass").value=${JSON.stringify(pass)}; document.getElementById("login-submit").click()`);
const inside = (p) => p.until("window.deskShowPage && window.deskAreas && document.querySelector('.desk-switch')", "the desk", 20000);
const settings = async (p) => { await p.js(`deskShowPage("settings")`); await p.until(`!document.getElementById("guard-card").hidden && document.querySelector("#guard-list details")`, "the history"); };
const msg = (p) => p.js(`const m=document.getElementById("login-msg"); return m.hidden ? "" : m.innerText`);
const text = (p, id) => p.js(`return document.getElementById("${id}").innerText`);
const code = (key, ahead = 0) => {
  const bits = [...key.replace(/\s/g, "")].map((c) => "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567".indexOf(c).toString(2).padStart(5, "0")).join("");
  const secret = Buffer.from(bits.match(/.{8}/g).map((b) => parseInt(b, 2))), n = Buffer.alloc(8);
  n.writeBigUInt64BE(BigInt(Math.floor(Date.now() / 30000) + ahead));
  const m = crypto.createHmac("sha1", secret).update(n).digest(), at = m[19] & 15;
  return String((m.readUInt32BE(at) & 0x7fffffff) % 1e6).padStart(6, "0");
};
const BLR = [12.97161, 77.59463, 18], SIRSI = [14.61953, 74.84409, 65];
let laptop, key;

run([
  ["the browser says no: the desk stays closed and the page says how to allow it", async () => {
    for (const [name, size, ua, words] of [["phone", PHONE, IPHONE, /Location Services[\s\S]*Safari Websites/], ["computer", PC, null, /icon left of the address/]]) {
      const p = await browser(null, Object.assign({ ua }, size));
      await enter(p);
      await p.until(`/opens only with your location/.test(document.getElementById("login-msg").innerText)`, "the message", 20000);
      assert.ok(words.test(await msg(p)), await msg(p));
      assert.equal(await p.js(`return (await fetch("/data/underlying")).status`), 401);
      assert.ok(p.asked.includes("geolocation"));
      await shot(p, `login-no-location-${name}`);
      p.close();
    }
  }],
  ["computer: allowed, the login opens the desk and is in Settings with its place", async () => {
    laptop = await browser(BLR, PC);
    await shot(laptop, "login-computer");
    await enter(laptop); await inside(laptop); await settings(laptop);
    const list = await text(laptop, "guard-list");
    assert.ok(/Linux computer, Chrome \d+/.test(list) && /Map within 18 m/.test(list) && /new device/i.test(list) && /logged in/i.test(list), list);
    assert.ok(/right password, no location/i.test(list) && /iPhone, Safari 26/.test(list) && /No location \(not allowed\)/.test(list), list);
    assert.ok(/this device/i.test(await text(laptop, "guard-in")));
    assert.ok(/IP 203\.0\.113\.24/.test(list), list);
    if (!process.env.TELEGRAM) assert.ok(/Telegram is not set up/.test(await text(laptop, "guard-warn")));
    assert.equal(await laptop.js(`return document.querySelector("#guard-list details a").href`), "https://www.google.com/maps?q=12.97161,77.59463");
  }],
  ["phone: a wrong password, then the right one; the laptop sees it and logs it out", async () => {
    const p = await browser(SIRSI, Object.assign({ ua: IPHONE }, PHONE));
    await shot(p, "login-phone");
    await enter(p, "not-it-at-all");
    await p.until(`/Wrong username or password. 4 tries left/.test(document.getElementById("login-msg").innerText)`, "the message");
    await enter(p); await inside(p); await settings(p);
    assert.ok(/km from the login before/.test(await text(p, "guard-list")));
    assert.ok(await p.js(`return document.documentElement.scrollWidth <= innerWidth`), "nothing runs off the phone's side");
    await shot(p, "settings-phone", "#guard-card");
    await p.js(`document.querySelector("#guard-list summary").click()`); await sleep(100);
    assert.ok(/Browser says/.test(await text(p, "guard-list")));
    await shot(p, "settings-phone-details", ".guard-head");
    await laptop.js(`document.querySelector('#guard-only [data-only=""]').click()`);
    await laptop.until(`/iPhone/.test(document.getElementById("guard-in").innerText)`, "the phone on the laptop");
    await shot(laptop, "settings-computer", "#guard-card");
    await laptop.js(`document.querySelector('#guard-only [data-only="refused"]').click()`);
    await laptop.until(`!/logged in/i.test(document.getElementById("guard-list").innerText) && /wrong password/i.test(document.getElementById("guard-list").innerText)`, "only the refused");
    await laptop.js(`document.querySelector('#guard-only [data-only=""]').click(); document.querySelector("#guard-in [data-out]").click()`);
    await laptop.until(`/logged out/.test(document.getElementById("guard-msg").innerText) && !/iPhone/.test(document.getElementById("guard-in").innerText)`, "the phone gone");
    await p.until(`document.getElementById("login-form")`, "the phone back at the login page", 30000);
    p.close();
  }],
  ["codes: off at first; set up, switched on, asked once on a new device and remembered", async () => {
    const p = laptop;
    assert.ok(/off/i.test(await text(p, "guard-codes")));
    await p.js(`document.querySelector('[data-c=start]').click(); document.getElementById("gc-pass").value="nope"; document.querySelector('[data-c=setup]').click()`);
    await p.until(`/password is wrong/.test(document.getElementById("gc-msg").innerText)`, "a wrong password refused");
    await p.js(`document.getElementById("gc-pass").value=${JSON.stringify(PASS)}; document.querySelector('[data-c=setup]').click()`);
    await p.until(`document.querySelector(".guard-qr svg")`, "the QR code");
    key = await text(p, "guard-codes").then((t) => t.match(/([A-Z2-7]{4} ){7}[A-Z2-7]{4}/)[0]);
    if (process.env.QR) require("fs").writeFileSync(process.env.QR, JSON.stringify({ svg: await p.js(`return document.querySelector(".guard-qr svg").outerHTML`), uri: await p.js(`return document.querySelector(".guard-qr a").getAttribute("href")`) }));
    await shot(p, "codes-setup-computer", "#guard-codes");
    await p.js(`document.getElementById("gc-code").value="${code(key)}"; document.querySelector('[data-c=confirm]').click()`);
    await p.until(`document.querySelectorAll(".guard-backup span").length === 8`, "eight backup codes");
    const backup = await p.js(`return document.querySelector(".guard-backup span").innerText`);
    await p.js(`document.querySelector('.guard-codes [data-c=stop]').click()`);
    await p.until(`document.querySelector('[data-c=on]')`, "set up and off");
    assert.ok(/not asked until you switch them on/.test(await text(p, "guard-codes")));
    const first = await browser(BLR, PC); await enter(first); await inside(first); first.close();   // still no code asked
    await p.js(`document.getElementById("gc-code").value="${code(key, 1)}"; document.querySelector('[data-c=on]').click()`);
    await p.until(`document.querySelector('[data-c=off]')`, "codes on");
    const q = await browser(SIRSI, Object.assign({ ua: IPHONE }, PHONE));
    await enter(q);
    await q.until(`!document.getElementById("login-code-step").hidden`, "the code box");
    await shot(q, "login-code-phone");
    await q.js(`document.getElementById("login-code").value="000000"; document.getElementById("login-submit").click()`);
    await q.until(`/code is wrong/.test(document.getElementById("login-msg").innerText)`, "a wrong code refused");
    await q.js(`document.getElementById("login-backup").click(); document.getElementById("login-code").value="${backup.toLowerCase()}"; document.getElementById("login-submit").click()`);
    await inside(q);
    await q.js(`await fetch("/auth/logout", { method: "POST" }); location.href="/login"`).catch(() => {});
    await sleep(500); await q.until(`document.getElementById("login-form")`, "the login page");
    await enter(q); await inside(q);                                                                 // remembered: no code
    await settings(q);
    await q.js(`document.querySelector("#guard-list summary").click()`);
    assert.ok(/device remembered/.test(await text(q, "guard-list")));
    q.close();
  }],
  ["five wrong passwords block a stranger, not the laptop", async () => {
    const p = await browser(BLR, Object.assign({}, PC, { ip: "192.0.2.99" }));
    for (let i = 0; i < 5; i++) { await enter(p, "nope" + i); await p.until(`/left before a lockout|Locked for/.test(document.getElementById("login-msg").innerText)`, "an answer"); await sleep(250); }
    assert.ok(/Locked for/.test(await msg(p)), await msg(p));
    p.close();
    await laptop.js(`document.querySelector('#guard-only [data-only=""]').click()`);
    await laptop.until(`/Blocked now/.test(document.getElementById("guard-blocked").innerText)`, "the block in Settings");
    assert.ok(/192\.0\.2\.99/.test(await text(laptop, "guard-blocked")));
    await shot(laptop, "settings-blocked-computer", "#guard-card");
    await laptop.js(`document.querySelector("[data-unblock]").click()`);
    await laptop.until(`!document.getElementById("guard-blocked").innerText`, "unblocked");
  }],
  ["dark, on the phone, nothing runs off the side", async () => {
    await laptop.js(`document.querySelector("[data-theme-pick=dark]").click()`);
    laptop.w.setContentSize(390, 844); await sleep(400);
    assert.ok(await laptop.js(`return document.documentElement.scrollWidth <= innerWidth`));
    await shot(laptop, "settings-phone-dark", "#guard-card");
    assert.deepEqual(laptop.errors.filter((e) => /logins\.js|login\.js/.test(e)), []);
    laptop.close();
  }],
  ...(PLAIN ? [["a desk without the guard: no location asked, no code box, no card", async () => {
    const p = await browser(null, PC, PLAIN);
    await enter(p, "nope");
    await p.until(`/Wrong username or password. 4 tries left/.test(document.getElementById("login-msg").innerText)`, "the message");
    await enter(p); await inside(p);
    assert.deepEqual(p.asked.filter((x) => x === "geolocation"), []);
    await p.js(`deskShowPage("settings")`); await sleep(1500);
    assert.ok(await p.js(`return document.getElementById("guard-card").hidden`));
    p.close();
  }]] : []),
]);
