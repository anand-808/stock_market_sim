// Settings > Backups against made-up answers of the server: what the card says in each state, the check before an import,
// the undo, the recovery key, and a file from the computer. SHOTS=folder also takes the pictures.
"use strict";
const { open, run, sleep } = require("./page.js");
const assert = require("assert");
const URL_ = process.env.PAGE_URL || "http://127.0.0.1:8801/";
const SHOTS = process.env.SHOTS;
const steer = (p) => fetch(URL_ + "__test", { method: "POST", body: JSON.stringify(Object.assign({ reset: true }, p)) });
const sent = () => fetch(URL_ + "__test").then((r) => r.json()).then((s) => s.sent);
// the n-th thing the page asked for
const asked = async (n) => { for (let i = 0; i < 60; i++) { const s = await sent(); if (s.length > n) return s[n]; await sleep(100); } throw new Error(`nothing was asked for the ${n + 1}. time`); };
const text = (p, el) => p.js(`return document.getElementById("${el}").innerText`);
const press = (p, act, n = 0) => p.js(`document.querySelectorAll('[data-bk="${act}"]')[${n}].click()`);
const SIZES = [["computer", { w: 1240, h: 900 }], ["phone", { w: 390, h: 844 }]];
const NIGHT = Date.parse("2026-12-30T21:20:00+05:30") / 1000, GB = 1e9;
const copy = (i) => ({ id: `d${i}`, name: `OptionDesk-${i}.zip`, size: 82e6 - i * 1e6, made: NIGHT - i * 86400, trades: 114 - i, sha256: "" });
const st = (more, top) => Object.assign({ on: true, now: NIGHT + 3600, waiting: false, piece: 700000, status: Object.assign({ updated: NIGHT + 3000, keep: 5, drive: true, telegram: true, key_saved: true, room: 11.4 * GB, copies: [0, 1, 2, 3, 4].map(copy), recordings: [6, 412e6],
  last: { made: NIGHT, size: 82e6, drive: true, telegram: true, checked: true, problem: null }, connect: null, job: null, check: null, undo: null, said: null }, more) }, top);
const CHECK = { id: "d2", name: "OptionDesk-2.zip", made: NIGHT - 2 * 86400, size: 80e6, ok: true, problem: null, small: false, blocked: null, open_now: 114, open_then: 112, program_same: false };
const set = (v) => steer({ routes: { "/data/upkeep/backup": v }, sent: [] });
// the server's answer once it has looked at the request
const put = (v) => { v.status.updated = NIGHT + 3700; return send(v); };
const send = (v) => fetch(URL_ + "__test", { method: "POST", body: JSON.stringify({ routes: { "/data/upkeep/backup": v } }) });
async function start(v, size, theme = "light") {
  await set(v);
  const p = await open(URL_, Object.assign({ theme }, size));
  await p.until("window.deskShowPage && window.deskBackups", "the page");
  await p.js(`deskShowPage("settings")`);
  return p;
}
const shot = async (p, name, h) => { if (SHOTS) { await p.js(`document.getElementById("bk-card").scrollIntoView({ block: "start" }); scrollBy(0, innerWidth > 700 ? -112 : -76)`); await sleep(200); await p.shot(`${SHOTS}/${name}.png`, h); } };
const fits = (p, el) => p.js(`const w=innerWidth; return [...document.getElementById("${el}").querySelectorAll("*")].filter((e)=>e.offsetParent && e.getBoundingClientRect().right > w + 1).length === 0 && document.documentElement.scrollWidth <= w + 1`);

run([
  ...SIZES.flatMap(([name, size]) => ["light", "dark"].map((theme) => [`${name}, ${theme}: five copies, the check and the undo fit and say what they are`, async () => {
    const p = await start(st(), size, theme);
    await p.until(`document.querySelectorAll("#bk-body .bk-list .up-row").length === 5`, "five copies");
    const t = await text(p, "bk-body");
    assert.ok(/The last backup is safe/.test(t) && /Wednesday 30 Dec, 9:20 PM. 82 MB/.test(t) && /5 copies in Google Drive/.test(t) && /11.4 GB free/.test(t) && /Stored in Google Drive once, 412 MB/.test(t) && !/your step/i.test(t), t);
    assert.ok(await fits(p, "bk-card"), "the card fits");
    await shot(p, `backups-${name}-${theme}`);
    await press(p, "check", 2);
    await p.until(`/Asked the server/.test(document.getElementById("bk-body").innerText)`, "the ask");
    assert.deepEqual(await asked(0), { action: "check", id: "d2" });
    await put(st({ check: CHECK }));
    await p.until(`document.getElementById("bk-modal")`, "the check's window");
    const m = await text(p, "bk-modal");
    assert.ok(/Import the backup of Monday 28 Dec, 9:20 PM\?/.test(m) && /The zip is whole/.test(m) && /114\s+112/.test(m) && /that day's/.test(m) && /Undo/.test(m), m);
    assert.ok(await fits(p, "bk-modal") && await p.js(`const c=document.querySelector("#bk-modal .modal-card"); return c.scrollWidth <= c.clientWidth`), "the window fits");
    await shot(p, `check-${name}-${theme}`);
    await put(st({ check: null, undo: { imported: NIGHT, made: CHECK.made, until: NIGHT + 7 * 86400 } }));
    await press(p, "import");
    await p.until(`/The desk from before it is kept until 6 Jan/.test(document.getElementById("bk-body").innerText) && !document.getElementById("bk-modal")`, "the undo");
    assert.deepEqual(await asked(1), { action: "import", id: "d2" });
    assert.ok(await fits(p, "bk-card"), "the undo fits");
    await p.js(`window.confirm = () => true`);
    await p.until(`!document.querySelector('[data-bk="undo"]').disabled`, "undo is ready");
    await press(p, "undo");
    await sleep(300);
    assert.deepEqual(await asked(2), { action: "undo" });
    assert.deepEqual(p.errors.filter((e) => /backups/.test(e)), []);
    p.close();
  }])),
  ["a desk without backups shows no card", async () => {
    const p = await start({ on: false }, SIZES[0][1]);
    await sleep(1500);
    assert.ok(await p.js(`return document.getElementById("bk-card").offsetParent === null`));
    p.close();
  }],
  ["the first evening: Google's steps, the code, and the key that is still to be saved", async () => {
    const none = { drive: false, copies: [], room: null, key_saved: false };
    const p = await start(st({ ...none, last: null }), SIZES[1][1]);
    await p.until(`document.getElementById("bk-client")`, "the form");
    const t = await text(p, "bk-body");
    assert.ok(/No backup yet/.test(t) && /Publish app/.test(t) && /TVs and Limited Input devices/.test(t) && /Save the recovery key/.test(t), t);
    assert.ok(await fits(p, "bk-card"), "fits");
    await shot(p, "setup-phone", 1500);
    // typing is not disturbed by the next look
    await p.js(`const i=document.getElementById("bk-client"); i.focus(); i.value="1.apps.googleusercontent.com"; document.getElementById("bk-secret").value="s3cret"; deskBackups.look();`);
    await sleep(900);
    await p.js(`document.querySelector('[data-bk="connect"]').click()`);
    await sleep(300);
    assert.deepEqual(await asked(0), { action: "connect", client_id: "1.apps.googleusercontent.com", client_secret: "s3cret" });
    await put(st({ ...none, connect: { code: "ABCD-EFGH", url: "https://www.google.com/device", until: NIGHT + 5400 } }));
    await p.until(`document.getElementById("bk-code")`, "the code");
    assert.equal(await text(p, "bk-code"), "ABCD-EFGH");
    await shot(p, "code-phone");
    // the key: only with the password
    await press(p, "key");
    await p.js(`document.getElementById("bk-pass").value="wrong"; document.querySelector('[data-bk="unlock"]').click()`);
    await p.until(`/not the desk's password/.test(document.getElementById("bk-modal").innerText)`, "a wrong password");
    await p.js(`document.getElementById("bk-pass").value="right"; document.querySelector('[data-bk="unlock"]').click()`);
    await p.until(`document.getElementById("bk-key")`, "the key");
    await shot(p, "key-phone");
    await press(p, "saved");
    await sleep(300);
    assert.deepEqual((await sent()).pop(), { action: "key_saved" });
    assert.ok(!(await p.js(`return document.documentElement.innerHTML.includes("ABCD-EFGH-JKLM")`)), "the key is gone from the page");
    p.close();
  }],
  ["while it works: the steps, no second start, and a desk that is off for a while", async () => {
    const steps = ["Check that the zip is whole", "Copy its files beside the desk", "Stop the desk and save it as it is now", "Swap the files and compare the trades", "Start server 2", "Start server 1"].map((t, i) => ({ text: t, state: i < 2 ? "ok" : i === 2 ? "now" : "wait" }));
    const p = await start(st({ job: { kind: "import", started: NIGHT, made: CHECK.made, steps } }), SIZES[0][1]);
    await p.until(`document.querySelectorAll(".bk-checks i").length === 6`, "the steps");
    assert.ok(/Bringing a backup back: Monday 28 Dec/.test(await text(p, "bk-body")) && !(await p.js(`return !!document.querySelector('[data-bk="run"]')`)));
    await shot(p, "importing-computer");
    await fetch(URL_ + "__test", { method: "POST", body: JSON.stringify({ fail: ["/data/upkeep/backup"] }) });
    await p.until(`/off while the files are swapped/.test(document.getElementById("bk-body").innerText)`, "the desk is off");
    await fetch(URL_ + "__test", { method: "POST", body: JSON.stringify({ fail: null }) });
    await put(st({ said: { at: NIGHT, good: false, text: "Import stopped. The desk is back as it was before." } }));
    await p.until(`/back as it was before/.test(document.getElementById("bk-body").innerText) && !/off while/.test(document.getElementById("bk-body").innerText)`, "the end");
    p.close();
  }],
  ["a damaged zip says so, and one that must wait can't be pressed", async () => {
    const p = await start(st(), SIZES[1][1]);
    await p.until(`document.querySelectorAll('[data-bk="check"]').length === 5`, "the copies");
    await press(p, "check", 1);
    await put(st({ check: { id: "d1", name: "x", made: NIGHT - 86400, size: 1e6, ok: false, problem: "Two files in the zip don't match their list." } }));
    await p.until(`document.getElementById("bk-modal")`, "the window");
    assert.ok(/can't be imported[\s\S]*Two files[\s\S]*Nothing on your desk was changed/.test(await text(p, "bk-modal")));
    await shot(p, "damaged-phone");
    await p.js(`document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }))`);
    assert.ok(await p.js(`return !document.getElementById("bk-modal")`));
    await p.until(`!document.querySelectorAll('[data-bk="check"]')[2].disabled`, "ready again");
    await press(p, "check", 2);
    await put(st({ check: { ...CHECK, blocked: "2 real trades are open. Close them first: an import would make the desk forget them." } }));
    await p.until(`document.getElementById("bk-modal")`, "the window");
    assert.ok(await p.js(`return document.querySelector('#bk-modal [data-bk="import"]').disabled`));
    p.close();
  }],
  ["a file from the computer goes up in order and is checked", async () => {
    const p = await start(st({}, { piece: 300000 }), SIZES[0][1]);
    await p.until(`document.querySelector('[data-bk="file"]')`, "the button");
    await p.js(`const b=new Uint8Array(700000).map((_, i)=>i % 251); const d=new DataTransfer(); d.items.add(new File([b], "OptionDesk.zip")); const f=document.getElementById("bk-file"); f.files=d.files; f.dispatchEvent(new Event("change"));`);
    await sleep(1200);
    const up = (await sent()).filter((b) => b.action === "upload");
    assert.deepEqual(up.map((b) => [b.at, b.last]), [[0, false], [300000, false], [600000, true]]);
    const all = Buffer.concat(up.map((b) => Buffer.from(b.data, "base64")));
    assert.ok(all.length === 700000 && all.every((x, i) => x === i % 251), "the same bytes");
    await put(st({ check: { ...CHECK, id: "file", small: true } }));
    await p.until(`document.getElementById("bk-modal")`, "the check");
    assert.ok(/recorded prices\s+stay/.test(await text(p, "bk-modal")));
    p.close();
  }],
]);
