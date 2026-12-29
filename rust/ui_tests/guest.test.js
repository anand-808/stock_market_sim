// The guest login (server::guest, ui_static/guest.js): a guest opens every page on every index, finds a stock and an option by
// search, sees graphs and chains, and has nothing to press that would change the desk. Then Settings > Guest account as the owner.
// Needs a desk with a login, OPTIONSELLING_LOGIN_GUARD=1, a new database and the other indices, opened straight (no stand_in.js: the
// server itself marks a guest's page). LIVE=1: the desk has prices from a stand-in broker, so the search and the chains are tried too.
// SHOTS=folder takes the pictures.
"use strict";
const assert = require("assert");
const { open, run, sleep } = require("./page.js");
const URL_ = process.env.PAGE_URL || "http://127.0.0.1:8810/", LIVE = !!process.env.LIVE;
const USER = process.env.DESK_USER || "desk_user", PASS = process.env.DESK_PASS || "test-pass-123";
const GUEST = "visitor", GPASS = "look-only-22", GPASS2 = "look-again-33";
const SIZES = [["computer", { w: 1280, h: 900 }], ["phone", { w: 390, h: 844 }]];
const INDICES = ["nifty", "banknifty", "sensex", "finnifty", "midcpnifty"];
const PAGES = { fno: ["today", "market", "strategies", "algo", "opening", "footprint", "simulation", "positions", "charts", "models", "news", "settings"], stocks: ["today", "breakouts", "optiontrades", "stockalgo", "stockchain", "simulation", "positions", "charts", "models", "news", "settings"] };

const shot = async (p, name, h) => { if (process.env.SHOTS) await p.shot(`${process.env.SHOTS}/${name}.png`, h); };
const api = (p, path, body) => p.js(`const r = await fetch(${JSON.stringify(path)}, ${body ? `{ method: "POST", headers: { "Content-Type": "application/json" }, body: ${JSON.stringify(JSON.stringify(body))} }` : "{}"}); let v = {}; try { v = await r.json(); } catch (e) {} return { status: r.status, body: v }`);
// everything asked of the server and what it said, as the browser saw it
function watch(p) {
  p.asked = [];
  const got = (d) => p.asked.push({ at: Date.now(), method: d.method, url: d.url.replace(/^https?:\/\/[^/]+/, ""), status: d.statusCode });
  p.w.webContents.session.webRequest.onCompleted(got);
  p.w.webContents.session.setPermissionRequestHandler((wc, what, done) => { p.permission = what; done(false); });
}
async function enter(size, user, pass, place) {
  const p = await open(URL_ + "login", Object.assign({ market: "live" }, size));
  watch(p);
  if (place) {
    const d = p.w.webContents.debugger; d.attach("1.3");
    p.w.webContents.session.setPermissionRequestHandler((wc, what, done) => done(true));
    p.w.webContents.session.setPermissionCheckHandler(() => true);
    await d.sendCommand("Emulation.setGeolocationOverride", { latitude: 12.97, longitude: 77.59, accuracy: 20 });
  }
  await p.until(`document.getElementById("login-form")`, "the login page");
  await p.js(`document.getElementById("login-user").value=${JSON.stringify(user)}; document.getElementById("login-pass").value=${JSON.stringify(pass)}; document.getElementById("login-submit").click()`);
  return p;
}
const inside = async (p) => { await p.until("window.deskShowPage && window.deskAreas && document.querySelector('.desk-switch')", "the desk", 25000); await p.js(`localStorage.setItem("desk-market-mode", ${LIVE ? '"live"' : '"synthetic"'})`); };
const go = async (p, area, page) => { await p.js(`deskSetArea("${area}"); deskShowPage("${page}")`); await sleep(LIVE ? 900 : 500); };

// Whatever can be pressed or typed in on the page now, by its words
const controls = (p) => p.js(`const seen = (e) => e.offsetParent !== null && getComputedStyle(e).visibility !== "hidden" && !e.disabled && !e.closest("[inert]");
  return [...document.querySelectorAll("button, input, select, textarea, [role=button], summary")].filter(seen).map((e) => [e.tagName.toLowerCase(), e.type || "", e.id, (e.getAttribute("aria-label") || e.innerText || e.title || (e.labels && e.labels[0] && e.labels[0].innerText) || "").trim().replace(/\\s+/g, " ").slice(0, 60), e.className && String(e.className).slice(0, 40)])`);
const ACTS = /^(buy|sell|b|s|trade|watch|watch price|exit|exit .*|save.*|place.*|remove.*|cancel|re-arm|modify|square off|execute.*|add .*|\+ .*|clear.*|undo.*|reopen.*|apply.*|switch o.*|kill switch|resume|approve.*|scan now|fetch.*|score again|reseed.*|step.*|restart.*|fill .*|delete.*|keep.*|import.*|export.*|connect|disconnect|save & connect|sync.*|send .*|manage|gtt.*|basket|copy to order.*|review.*|open broker.*|broker settings|telegram|set up|refresh chain|refresh orders.*|auto-exit.*|auto step.*|exit manager|show proposals|what-if|load selected.*|change .*|unblock|log out the others|log out all.*|log out everyone)$/i;
const NAMES = new Set(["cap-time", "gs-input"]);
function acting(list) { return list.filter(([tag, type, id, words]) => !NAMES.has(id) && ACTS.test(words)); }

const refusedByServer = (p) => p.asked.filter((a) => a.status === 403 || a.status >= 500 && a.status !== 503);
const wrote = (p) => p.asked.filter((a) => a.method === "POST" && !/^\/data\/view$|^\/auth\/log|^\/data\/opening$/.test(a.url));

const tests = [
  ["the owner makes the guest in Settings", async () => {
    const p = await enter({ w: 1280, h: 1000 }, USER, PASS, true);
    await inside(p);
    await p.js(`deskShowPage("settings")`);
    await p.until(`!document.getElementById("guest-card").hidden && document.querySelector("#guest-box [data-g], #guest-box input")`, "the guest card");
    if (await p.js(`return !document.getElementById("ga-name")`)) { await p.js(`document.querySelector('[data-g="remove"]').click(); document.querySelector('[data-g="removed"]').click()`); await p.until(`document.getElementById("ga-name")`, "the empty form"); }
    const top = (name) => p.js(`document.getElementById("guest-card").scrollIntoView({ block: "center" })`).then(() => sleep(200)).then(() => shot(p, name));
    await top("settings-guest-new");
    const fill = (name, pass) => p.js(`document.getElementById("ga-name").value=${JSON.stringify(name)}; document.getElementById("ga-pass").value=${JSON.stringify(pass)}; document.querySelector('[data-g="create"]').click()`);
    const says = (re) => p.until(`${re}.test(document.getElementById("guest-msg").textContent)`, String(re));
    await fill(USER, GPASS); await says(/taken/);
    await fill("a b", GPASS); await says(/3 to 32/);
    await fill(GUEST, "short"); await says(/at least 8/);
    await fill(GUEST, PASS); await says(/your own password/);
    assert.equal(await p.js(`return document.getElementById("ga-name").value`), GUEST, "what was typed stays");
    // the switch before it is made
    await p.js(`document.querySelector('[data-g="off"]').click()`);
    assert.equal(await p.js(`return document.querySelector('[data-g="off"]').getAttribute("aria-pressed") + document.getElementById("ga-name").value`), "true" + GUEST);
    await p.js(`document.querySelector('[data-g="on"]').click()`);
    await fill(GUEST, GPASS);
    await p.until(`/visitor/.test(document.getElementById("guest-box").innerText) && !document.getElementById("ga-name")`, "the guest's row");
    assert.ok(!(await p.js(`return document.documentElement.outerHTML`)).includes(GPASS));
    await top("settings-guest-made");
    p.close();
  }],

  ...SIZES.map(([name, size]) => [`${name}: a guest is in with the password alone, sees every page and has nothing to press that acts`, async () => {
    const p = await enter(size, GUEST, GPASS);
    await inside(p);
    assert.equal(p.permission, undefined, "no location was asked for");
    assert.equal(await p.js(`return [...document.querySelectorAll(".guest-mark")].filter((m) => m.offsetParent !== null).map((m) => m.innerText).join("|")`), "Guest, view only");
    assert.ok(await p.js(`const m = [...document.querySelectorAll(".guest-mark")].find((x) => x.offsetParent !== null).getBoundingClientRect(); return m.width > 40 && m.right <= innerWidth && m.left >= 0`), "the mark shows whole");
    const bad = [];
    for (const area of Object.keys(PAGES)) for (const page of PAGES[area]) {
      await go(p, area, page);
      await p.js(`document.querySelectorAll("#main details, .viz-root details").forEach((d) => { d.open = true; }); document.querySelectorAll(".card.folded .card-head, [data-fold] .fold-btn").forEach((h) => h.click())`);
      await sleep(250);
      bad.push(...acting(await controls(p)).map((c) => `${area}/${page}: ${c.join(" | ")}`));
      const wide = await p.js(`return document.documentElement.scrollWidth - innerWidth`);
      if (wide > 1) bad.push(`${area}/${page}: ${wide}px too wide`);
      if (page !== "settings") await shot(p, `guest-${name}-${area}-${page}`);
    }
    assert.deepEqual(bad, []);
    await go(p, "fno", "settings");
    assert.deepEqual(await p.js(`return [...document.querySelectorAll(".settings-stack > .card")].filter((c) => c.offsetParent !== null).map((c) => c.querySelector(".h2").innerText)`), ["Light or dark", "Account"]);
    await shot(p, `guest-${name}-settings`);
    assert.equal(await p.js(`return [...document.querySelectorAll('[data-go="orders"]')].filter((b) => b.offsetParent !== null).length`), 0);
    await p.js(`deskShowPage("orders")`);
    assert.equal(await p.js(`return document.getElementById("app").dataset.current`), "today");
    assert.deepEqual(refusedByServer(p), [], "the page asks for nothing a guest may not have");
    assert.deepEqual(wrote(p), []);
    assert.deepEqual(p.errors.filter((e) => !/net::ERR|EventSource|tradingview/i.test(e)), []);
    p.close();
  }]),

  ["every index: the chain, the strategies and the simulator show; switching changes nothing for anyone", async () => {
    const p = await enter(SIZES[0][1], GUEST, GPASS);
    await inside(p);
    for (const k of INDICES) {
      await p.js(`document.cookie = "desk_index=${k}; path=/"; location.reload()`).catch(() => {});
      await sleep(700); await inside(p);
      if (!LIVE) await p.js(`document.querySelector('button[data-mode="synthetic"]').click()`);
      await go(p, "fno", "market");
      await p.until(`document.querySelectorAll("#chain tr.gc-row").length > 10`, `${k}: the chain`, 30000);
      assert.equal(await p.js(`return DESK.key`), k);
      await p.js(`const r = document.querySelectorAll("#chain tr.gc-row")[8]; r.dispatchEvent(new MouseEvent("mouseover", { bubbles: true })); r.click()`);
      assert.deepEqual(acting(await controls(p)), [], k);
      await shot(p, `guest-chain-${k}`);
      await go(p, "fno", "strategies");
      await p.until(`document.querySelectorAll(".strat-tile").length > 5`, `${k}: the strategies`, 20000);
      assert.deepEqual(acting(await controls(p)), [], k);
      await go(p, "fno", "simulation");
      await p.until(`document.getElementById("simlab-tiles").children.length`, `${k}: the simulator`, 20000);
      assert.deepEqual(acting(await controls(p)), [], k);
    }
    assert.deepEqual(refusedByServer(p), []);
    assert.deepEqual(wrote(p), []);
    p.close();
  }],

  ...(LIVE ? SIZES.map(([name, size]) => [`${name}: search finds a stock and an option; graph, chain and quote open, and nobody's list changes`, async () => {
    const p = await enter(size, GUEST, GPASS);
    await inside(p);
    const find = async (q) => {
      await p.js(`if (${size.w < 700}) document.getElementById("find-toggle").click(); const i = document.getElementById("gs-input"); i.focus(); i.value = ${JSON.stringify(q)}; i.dispatchEvent(new Event("input", { bubbles: true }))`);
      await p.until(`!document.getElementById("gs-results").hidden && document.querySelector("#gs-results .gs-row b") && document.querySelector("#gs-results .gs-row b").innerText.includes(${JSON.stringify(q.split(" ").pop() === "CE" ? q.split(" ")[1] : q)})`, `results for ${q}`, 15000);
      return p.js(`return [...document.querySelectorAll("#gs-results .gs-row")].map((r) => [r.querySelector("b").innerText, [...r.querySelectorAll("button")].filter((b) => b.offsetParent !== null).map((b) => b.innerText).join(",")])`);
    };
    // the row that has these buttons, and the first of them
    const press = (words) => p.js(`const all = (r) => [...r.querySelectorAll("button")]; all([...document.querySelectorAll("#gs-results .gs-row")].find((r) => all(r).map((b) => b.innerText).join(",") === ${JSON.stringify(words)}))[0].click()`);
    let rows = await find("RELIANCE");
    await shot(p, `guest-search-${name}`);
    assert.ok(rows.every((r) => !/Buy|Sell|Watch/.test(r[1])), JSON.stringify(rows));
    assert.ok(rows.some((r) => r[1] === "Chart,Chain"), JSON.stringify(rows));
    await press("Chart,Chain");
    await p.until(`document.getElementById("app").dataset.current === "stock" && /₹[\\d,]+/.test(document.getElementById("stk-price").innerText)`, "the stock's page and price", 20000);
    await p.until(`document.querySelector("#stk-page canvas, #stk-page svg path")`, "its graph", 20000);
    await sleep(700);
    await shot(p, `guest-stock-${name}`);
    assert.deepEqual(acting(await controls(p)), []);
    for (const r of ["1W", "1Y"]) { await p.js(`const b = document.querySelector('#stk-ranges [data-range="${r}"]'); if (b) b.click()`); await sleep(1500); }
    await p.js(`document.getElementById("stk-pill").click()`);
    await p.until(`document.querySelectorAll("#sc-wrap tr.gc-row").length > 8`, "its option chain", 30000);
    await shot(p, `guest-stock-chain-${name}`);
    await p.js(`document.querySelectorAll("#sc-wrap tr.gc-row")[5].click()`);
    assert.deepEqual(acting(await controls(p)), []);
    rows = await find("NIFTY 25300 CE");
    assert.ok(rows.length && rows.every((r) => !/Buy|Sell|Watch/.test(r[1])), JSON.stringify(rows));
    await press(rows[0][1]);
    await p.until(`document.getElementById("app").dataset.current === "charts"`, "the option's chart", 15000);
    await p.until(`!/Loading/.test(document.querySelector('.card[data-page="charts"]').innerText)`, "its candles", 25000);
    await sleep(400);
    await shot(p, `guest-option-chart-${name}`);
    assert.deepEqual(acting(await controls(p)), []);
    assert.deepEqual(refusedByServer(p), []);
    assert.deepEqual(wrote(p), []);
    p.close();
  }]) : []),

  ["a guest who asks by hand is refused, and the owner's page is as before", async () => {
    const p = await enter(SIZES[0][1], GUEST, GPASS);
    await inside(p);
    // past guest.js: the browser's own fetch
    const raw = (path, body) => p.js(`const f = document.createElement("iframe"); document.body.append(f); const r = await f.contentWindow.fetch(location.origin + ${JSON.stringify(path)}, ${body ? `{ method: "POST", headers: { "Content-Type": "application/json" }, body: ${JSON.stringify(JSON.stringify(body))} }` : "{}"}); f.remove(); return r.status`);
    for (const [path, body] of [["/data/simlab", { action: "clear" }], ["/data/simlab", { action: "execute", legs: [] }], ["/data/watch", { instrument: { symbol: "X" } }], ["/data/broker", { action: "disconnect", broker: "indstocks" }], ["/data/groww", { action: "sync" }], ["/data/algo", { action: "enable", on: false }],
      ["/data/history", { action: "fetch" }], ["/data/import", {}], ["/data/day_rules", {}], ["/data/stock_picks", { action: "settings" }], ["/data/autorun", { on: true }], ["/data/upkeep/login", {}], ["/auth/logins", { action: "guest_active", on: true }], ["/auth/logins"], ["/data/notify"], ["/data/export"], ["/data/upkeep/login"], ["/data/groww?sync=1"]]) {
      assert.equal(await raw(path, body), 403, path);
    }
    p.close();
  }],

  ["the owner's page keeps its buttons and shows who is in; switched off, the guest's open page goes to the login at once", async () => {
    const g = await enter(SIZES[0][1], GUEST, GPASS);
    await inside(g);
    await go(g, "fno", "market");
    const p = await enter({ w: 1280, h: 1000 }, USER, PASS, true);
    await inside(p);
    assert.equal(await p.js(`return document.querySelectorAll(".guest-mark").length + Number(window.DESK_GUEST)`), 0);
    await go(p, "fno", "market");
    const market = acting(await controls(p)).length;
    await go(p, "fno", "simulation");
    assert.ok(await p.js(`return document.getElementById("simlab-price-mode").offsetParent !== null`));
    // the same look finds the owner's buttons, so finding none on a guest's page means something
    const lab = acting(await controls(p)).length;
    assert.ok(market + lab > 5, `the owner's buttons are there: ${market} and ${lab}`);
    await p.js(`deskShowPage("settings")`);
    await p.until(`/guests? logged in now/.test(document.getElementById("guest-box").innerText)`, "who is in", 20000);
    assert.ok(!/visitor/.test(await p.js(`return document.getElementById("guard-in").innerText + document.getElementById("guard-list").innerText`)), "no guest in the history");
    await p.js(`document.querySelector('#guest-box [data-g="off"]').click()`);
    await p.until(`/inactive/.test(document.getElementById("guest-msg").textContent)`, "it says so");
    await p.js(`document.getElementById("guest-card").scrollIntoView({ block: "center" })`); await sleep(200); await shot(p, "settings-guest-inactive");
    const t = Date.now();
    await g.until(`location.pathname === "/login"`, "the guest's page to end", 30000);
    console.log(`      the guest's page was at the login after ${Date.now() - t} ms`);
    await g.js(`document.getElementById("login-user").value=${JSON.stringify(GUEST)}; document.getElementById("login-pass").value=${JSON.stringify(GPASS)}; document.getElementById("login-submit").click()`);
    await g.until(`/switched off/.test(document.getElementById("login-msg").innerText)`, "why it is refused");
    // on again, with another password
    await p.js(`document.querySelector('#guest-box [data-g="on"]').click()`);
    await p.until(`/is active/.test(document.getElementById("guest-msg").textContent)`, "on again");
    await p.js(`document.querySelector('#guest-box [data-g="new"]').click(); document.getElementById("ga-pass").value=${JSON.stringify(GPASS2)}; document.querySelector('[data-g="save"]').click()`);
    await p.until(`/password is changed/.test(document.getElementById("guest-msg").textContent)`, "the new password");
    g.close();
    const h = await enter(SIZES[0][1], GUEST, GPASS2);
    await inside(h);
    h.close();
    await p.js(`document.querySelector('#guest-box [data-g="new"]').click(); document.getElementById("ga-pass").value=${JSON.stringify(GPASS)}; document.querySelector('[data-g="save"]').click()`);
    await p.until(`/password is changed/.test(document.getElementById("guest-msg").textContent)`, "the first password again");
    p.close();
  }],
];
run(tests);
