// The login page and what opens after it. Needs a desk with a login and the other indices, for example:
//   OPTIONSELLING_DESK_USER=desk_user OPTIONSELLING_DESK_PASSWORD_HASH=... optionselling-rs ui --port 8799 --db /tmp/desk.db --indices sensex,finnifty,midcpnifty,niftynxt50
// DESK_USER and DESK_PASS are that login. SHOTS=folder also takes the pictures.
"use strict";
const assert = require("assert");
const { open, run, sleep } = require("./page.js");
const URL_ = process.env.PAGE_URL || "http://127.0.0.1:8801/";
const USER = process.env.DESK_USER || "desk_user", PASS = process.env.DESK_PASS || "test-pass-123";
const SIZES = [["computer", { w: 1240, h: 900 }], ["phone", { w: 390, h: 844 }]];
const shot = async (p, name) => { if (process.env.SHOTS) await p.shot(`${process.env.SHOTS}/${name}.png`); };
const ready = (p) => p.until("window.deskShowPage && window.deskAreas && document.querySelector('.desk-switch')", "the page");
const where = (p) => p.js(`return { page: document.getElementById("app").dataset.current, area: document.getElementById("app").dataset.area, index: DESK.key,
  title: document.getElementById("page-title").textContent, shown: document.querySelector(".desk-select").value, server: (await (await fetch("/data/underlying")).json()).key }`);
const login = async (p, pass = PASS) => {
  await p.until(`document.getElementById("login-form")`, "the login page");
  await p.js(`document.getElementById("login-user").value=${JSON.stringify(USER)}; document.getElementById("login-pass").value=${JSON.stringify(pass)}; document.getElementById("login-submit").click()`);
};
const logout = async (p) => { await p.js(`await fetch("/auth/logout", { method: "POST" }); location.href="/login"`).catch(() => {}); await sleep(500); await p.until(`document.getElementById("login-form")`, "the login page"); };
const TODAY = { page: "today", area: "fno", index: "nifty", title: "Today", shown: "nifty", server: "nifty" };

run([
  ...SIZES.map(([name, size]) => [`${name}: the login page has no index drop-down, and a login opens Today with Nifty after any page, side and index`, async () => {
    const p = await open(URL_ + "login", size);
    await p.until(`document.getElementById("login-form")`, "the login page");
    assert.equal(await p.js(`return document.querySelectorAll("select, .desk-switch").length`), 0);
    await shot(p, `login-${name}`);
    await login(p); await sleep(600); await ready(p);
    assert.deepEqual(await where(p), TODAY);
    for (const [page, area, index] of [["stockchain", "stocks", "nifty"], ["market", "fno", "sensex"], ["simulation", "stocks", "banknifty"], ["orders", "fno", "midcpnifty"]]) {
      await p.js(`deskSetArea("${area}"); deskShowPage("${page}")`); await sleep(300);
      if (index !== "nifty") { await p.js(`DESK.switchTo("${index}")`).catch(() => {}); await sleep(700); await ready(p); }
      // a refresh while logged in stays where it was
      await p.js(`location.reload()`).catch(() => {}); await sleep(700); await ready(p);
      const was = await where(p);
      assert.deepEqual([was.page, was.area, was.index, was.server], [page, area, index, index], "kept after a refresh");
      await logout(p);
      assert.equal(await p.js(`return document.querySelectorAll("select, .desk-switch").length`), 0);
      await login(p); await sleep(700); await ready(p); await sleep(1200);
      assert.deepEqual(await where(p), TODAY, `after ${page} on ${index}`);
    }
    await shot(p, `after-login-${name}`);
    p.close();
  }]),
  ["a wrong password says so and changes nothing", async () => {
    const p = await open(URL_ + "login", Object.assign({ page: "market" }, SIZES[1][1]));
    await login(p, "not-it");
    await p.until(`/Wrong username or password/.test(document.getElementById("login-msg").textContent)`, "the message");
    assert.equal(await p.js(`return localStorage.getItem("desk-page")`), "market");
    p.close();
  }],
]);
