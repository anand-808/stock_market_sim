"use strict";

// Settings > Desk logins, on a desk with the guarded login: who is logged in now, the history of every login and wrong try,
// and the authenticator codes. The server's side is /auth/logins (misc::login_guard); a desk without it never shows the card.
(function () {
  const byId = (id) => document.getElementById(id);
  const card = byId("guard-card");
  if (!card) return;
  const esc = (v) => String(v === null || v === undefined ? "" : v).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
  const num = (v) => v.toLocaleString("en-IN", { maximumFractionDigits: 0 });
  const tag = (t, c = "") => `<span class="tag ${c}">${esc(t)}</span>`;
  const plural = (n, one) => `${num(n)} ${n === 1 ? one : one + "s"}`;
  const IST = { timeZone: "Asia/Kolkata" };
  const when = (ts) => { const d = new Date(ts * 1000); return `${d.toLocaleDateString("en-GB", { ...IST, day: "numeric", month: "short", year: "numeric" })}, ${d.toLocaleTimeString("en-US", { ...IST, hour: "numeric", minute: "2-digit" })}`; };
  const ago = (s) => (s < 60 ? "just now" : s < 3600 ? `${plural(Math.floor(s / 60), "minute")} ago` : `${plural(Math.floor(s / 3600), "hour")} ago`);
  const far = (m) => (m < 1000 ? `${num(Math.max(1, m))} m` : `${num(m / 1000)} km`);

  async function ask(query, body) {
    const o = body ? { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) } : { cache: "no-store" };
    const res = await fetch(`/auth/logins${query}`, o);
    const out = await res.json().catch(() => ({}));
    if (res.status === 401 && out.login) { window.location.href = "/login"; return new Promise(() => {}); }
    if (!res.ok) throw new Error(out.error || res.statusText);
    return out;
  }
  const say = (id, text, bad) => { const el = byId(id); if (el) { el.textContent = text || ""; el.classList.toggle("neg", !!bad); } };

  // ---- the history -----------------------------------------------------------------------------------------------------

  const RESULT = { in: ["logged in", "good"], wrong_password: ["wrong password", "crit"], wrong_code: ["right password, wrong code", "crit"], no_location: ["right password, no location", "crit"], code_asked: ["right password, code asked", "warn"] };
  let only = "", rows = [], more = false, seen = null;

  function place(e) {
    if (e.lat === undefined) return `No location${e.no_location ? ` (${esc(e.no_location)})` : ""}`;
    const moved = e.km === undefined ? "" : e.km < 1 ? ", same place as the login before" : `, ${num(e.km)} km from the login before`;
    return `<a href="https://www.google.com/maps?q=${e.lat},${e.lon}" target="_blank" rel="noopener noreferrer">Map</a> within ${far(e.accuracy)}${moved}`;
  }
  function row(e) {
    const [text, kind] = RESULT[e.result] || [e.result, ""];
    const facts = [["Location", e.lat === undefined ? "none" : `${e.lat}, ${e.lon}`], ["Time zone", e.time_zone], ["Screen", e.screen], ["Device number", e.device_id || "not known"],
      ["Username", e.other_name ? "not yours" : ""], ["Blocked for", e.blocked_for ? (e.blocked_for < 3600 ? plural(Math.round(e.blocked_for / 60), "minute") : plural(Math.round(e.blocked_for / 3600), "hour")) : ""],
      ["Code", { code: "from the app", backup: "a backup code", remembered: "not asked, device remembered" }[e.code]], ["Let in by", e.pass ? "a one-time pass made on the server" : ""], ["Browser says", e.user_agent]];
    return `<details class="guard-ev" data-id="${e.id}"><summary><div class="up-row"><div><b>${esc(e.device)}, ${esc(e.browser)}</b><span>${when(e.at)}, <span class="guard-ip">IP ${esc(e.ip || "not known")}</span><br>${place(e)}</span></div><div class="up-r">${e.new_device ? tag("new device", "warn") : ""}${tag(text, kind)}</div></div></summary>
      <dl class="guard-more-facts">${facts.filter((f) => f[1]).map(([k, v]) => `<dt>${k}</dt><dd>${esc(v)}</dd>`).join("")}</dl></details>`;
  }
  function drawList() {
    const open = new Set([...byId("guard-list").querySelectorAll("details[open]")].map((d) => d.dataset.id));
    byId("guard-list").innerHTML = rows.map(row).join("") || `<div class="note">${only === "refused" ? "No refused login so far." : "No login is saved yet."}</div>`;
    byId("guard-list").querySelectorAll("details").forEach((d) => { d.open = open.has(d.dataset.id); });
    byId("guard-more").hidden = !more;
  }

  function draw(v) {
    seen = v;
    byId("guard-note").textContent = `Every login and wrong try is saved on the desk's own server. A login needs your location, and Telegram tells you about each one.${v.since ? ` ${plural(v.logins, "login")} and ${plural(v.refused, "refused try").replace("trys", "tries")} since ${when(v.since).split(",")[0]}.` : ""}`;
    const t = v.telegram || {};
    byId("guard-warn").innerHTML = [
      !t.on && "Telegram is not set up, so no alert goes out. Set it up under Notifications.",
      t.on && t.last_error && `The last Telegram message failed: ${esc(t.last_error)}`,
      v.short_password && "Your password has fewer than 12 characters. A longer one that you use nowhere else is harder to guess.",
      v.strangers_until && `Many wrong tries came from different places. Until ${when(v.strangers_until)} only devices that logged in before can log in.`,
    ].filter(Boolean).map((x) => `<div class="guard-warn">${x}</div>`).join("");
    byId("guard-in").innerHTML = v.sessions.map((s) => `<div class="up-row"><div><b>${esc(s.device)}, ${esc(s.browser)}</b><span>IP ${esc(s.ip || "not known")}${s.last_ip && s.last_ip !== s.ip ? `, now ${esc(s.last_ip)}` : ""}<br>Since ${when(s.started)}, last used ${ago(v.now - s.last)}</span></div><div class="up-r">${s.this ? tag("this device", "good") : `<button type="button" class="quiet" data-out="${esc(s.id)}">Log out</button>`}</div></div>`).join("");
    byId("guard-out-others").hidden = v.sessions.length < 2;
    byId("guard-blocked").innerHTML = v.blocked.length ? `<div class="group-title">Blocked now</div>${v.blocked.map((b) => `<div class="up-row"><div><b>${esc(b.from)}</b><span>Until ${when(b.until)}${b.refused ? `, ${plural(b.refused, "try").replace("trys", "tries")} refused since` : ""}</span></div><div class="up-r"><button type="button" class="quiet" data-unblock="${esc(b.id)}">Unblock</button></div></div>`).join("")}` : "";
    drawCodes(v.codes);
    drawGuest(v);
  }

  // The newest page again; pages already opened below it stay.
  async function load() {
    const v = await ask(`?limit=10${only ? `&only=${only}` : ""}`);
    const last = v.events.length ? v.events[v.events.length - 1].id : 0, older = rows.filter((r) => r.id < last);
    if (!older.length) more = v.more;
    rows = v.events.concat(older);
    draw(v);
    drawList();
  }
  byId("guard-more").addEventListener("click", async () => {
    const v = await ask(`?limit=20&before=${rows[rows.length - 1].id}${only ? `&only=${only}` : ""}`).catch((e) => say("guard-msg", e.message, true));
    if (!v) return;
    rows = rows.concat(v.events); more = v.more; drawList();
  });
  byId("guard-only").addEventListener("click", (ev) => {
    const b = ev.target.closest("[data-only]");
    if (!b) return;
    only = b.dataset.only; rows = [];
    byId("guard-only").querySelectorAll("button").forEach((x) => x.setAttribute("aria-pressed", String(x === b)));
    load().catch((e) => say("guard-msg", e.message, true));
  });

  // ---- log out, unblock ------------------------------------------------------------------------------------------------

  async function act(body, done) {
    try { await ask("", body); say("guard-msg", done); await load(); } catch (e) { say("guard-msg", e.message, true); }
  }
  byId("guard-in").addEventListener("click", (e) => { const id = e.target.dataset.out; if (id) act({ action: "logout", id }, "That device is logged out."); });
  byId("guard-blocked").addEventListener("click", (e) => { const id = e.target.dataset.unblock; if (id) act({ action: "unblock", id }, "Unblocked."); });
  byId("guard-out-others").addEventListener("click", () => act({ action: "logout_others" }, "Every other device is logged out."));
  byId("guard-out-all").addEventListener("click", () => {
    if (window.confirm("Log out every device, this one too?")) act({ action: "logout_all" }, "");
  });

  // ---- the authenticator codes -------------------------------------------------------------------------------------------

  // steps of the set-up shown here: "" (nothing), "password", "scan", "backup"
  let step = "", setup = null, backup = [], drawn = "";
  const field = (id, label, more = "") => `<label class="inp"><span>${label}</span><input id="${id}" ${more}></label>`;
  const CODE = 'type="text" inputmode="numeric" autocomplete="one-time-code" maxlength="12"';
  function drawCodes(c) {
    const now = JSON.stringify([c, step]);
    if (now === drawn) return;      // a box you are typing in is left alone
    drawn = now;
    const head = `<div class="group-title">Authenticator codes ${c.state === "on" ? tag("on", "good") : tag("off")}</div>`;
    const about = `<div class="note">${c.state === "on"
      ? `A new device needs a six-digit code after the password. A device you ticked to remember is asked again after ${c.days} days. ${plural(c.backup_left, "backup code")} left.`
      : c.state === "off" ? "Your authenticator app is set up. Codes are not asked until you switch them on." : `An extra six-digit code from an app like Google Authenticator, asked once every ${c.days} days on each device. It is off, and you can set it up now and switch it on later.`}</div>`;
    let body = "";
    if (step === "password") body = `<div class="guard-step">${field("gc-pass", "Your desk password", 'type="password" autocomplete="current-password"')}<button type="button" class="primary" data-c="setup">Next</button><button type="button" class="quiet" data-c="stop">Cancel</button></div>`;
    else if (step === "scan") body = `<div class="guard-qr">${qr(setup.uri)}<div><div>Scan this with your authenticator app. On this phone, <a href="${esc(setup.uri)}">open it in the app</a> or type the key:</div><div class="guard-key">${esc(setup.secret.match(/.{4}/g).join(" "))}</div></div></div>
      <div class="guard-step">${field("gc-code", "The code the app shows", CODE)}<button type="button" class="primary" data-c="confirm">Check</button><button type="button" class="quiet" data-c="stop">Cancel</button></div>`;
    else if (step === "backup") body = `<div>Keep these backup codes somewhere safe, not on this phone. Each works once if you lose the app. They are not shown again.</div><div class="guard-backup">${backup.map((b) => `<span>${esc(b)}</span>`).join("")}</div>
      <div class="broker-actions"><button type="button" data-c="copy">Copy them</button><button type="button" class="primary" data-c="stop">I kept them</button></div>`;
    else if (c.state === "none") body = `<div class="broker-actions"><button type="button" data-c="start">Set up</button></div>`;
    else body = `<div class="guard-step">${field("gc-code", "A code from the app", CODE)}<button type="button" class="${c.state === "on" ? "danger" : "primary"}" data-c="${c.state === "on" ? "off" : "on"}">${c.state === "on" ? "Switch off" : "Switch on"}</button>${c.state === "off" ? `<button type="button" class="quiet" data-c="start">Set up again</button>` : ""}</div>`;
    byId("guard-codes").innerHTML = `${head}${about}${body}<div class="note" id="gc-msg" role="status"></div>`;
  }
  const go = (s) => { step = s; drawCodes(seen.codes); const i = byId("guard-codes").querySelector("input"); if (i) i.focus(); };
  const typed = (id) => byId(id).value;
  const DO = {
    start: () => go("password"),
    stop: async () => { setup = null; backup = []; step = ""; drawn = ""; await load(); },
    setup: async () => { setup = await ask("", { action: "codes_setup", password: typed("gc-pass") }); go("scan"); },
    confirm: async () => { backup = (await ask("", { action: "codes_confirm", code: typed("gc-code") })).backup; setup = null; go("backup"); },
    copy: async () => { await navigator.clipboard.writeText(backup.join("\n")); say("gc-msg", "Copied."); },
    on: async () => { await ask("", { action: "codes_on", code: typed("gc-code") }); await load(); say("gc-msg", "Codes are on. This device is remembered."); },
    off: async () => { await ask("", { action: "codes_off", code: typed("gc-code") }); await load(); say("gc-msg", "Codes are off."); },
  };
  byId("guard-codes").addEventListener("click", async (e) => {
    const b = e.target.closest("[data-c]");
    if (!b) return;
    b.disabled = true;
    try { await DO[b.dataset.c](); } catch (x) { say("gc-msg", x.message, true); } finally { b.disabled = false; }
  });
  byId("guard-codes").addEventListener("keydown", (e) => { if (e.key === "Enter" && e.target.tagName === "INPUT") { e.preventDefault(); byId("guard-codes").querySelector(".guard-step button").click(); } });

  // A QR code of up to 106 bytes (version 6, error level M), drawn here so the key goes to no other site.
  function qr(text) {
    const N = 41, data = [...new TextEncoder().encode(text)];
    if (data.length > 106) return "";
    const bits = [], put = (v, n) => { for (let i = n - 1; i >= 0; i--) bits.push((v >> i) & 1); };
    put(4, 4); put(data.length, 8); data.forEach((b) => put(b, 8)); put(0, Math.min(4, 864 - bits.length));
    while (bits.length % 8) bits.push(0);
    const words = [];
    for (let i = 0; i < bits.length; i += 8) words.push(parseInt(bits.slice(i, i + 8).join(""), 2));
    for (let i = 0; words.length < 108; i++) words.push(i % 2 ? 17 : 236);
    // Reed-Solomon: 4 blocks of 27 with 16 check words each
    const exp = [], log = [];
    for (let i = 0, x = 1; i < 255; i++) { exp[i] = x; log[x] = i; x <<= 1; if (x > 255) x ^= 285; }
    const mul = (a, b) => (a && b ? exp[(log[a] + log[b]) % 255] : 0);
    let gen = [1];
    for (let i = 0; i < 16; i++) { const g = gen.concat(0); gen.forEach((c, j) => { g[j + 1] ^= mul(c, exp[i]); }); gen = g; }
    const blocks = [0, 1, 2, 3].map((b) => words.slice(b * 27, b * 27 + 27));
    const checks = blocks.map((b) => { const r = b.concat(Array(16).fill(0)); for (let i = 0; i < 27; i++) { const f = r[i]; gen.forEach((c, j) => { r[i + j] ^= mul(c, f); }); } return r.slice(27); });
    const all = [];
    for (let i = 0; i < 27; i++) blocks.forEach((b) => all.push(b[i]));
    for (let i = 0; i < 16; i++) checks.forEach((b) => all.push(b[i]));
    const m = Array.from({ length: N }, () => Array(N).fill(null)), set = (r, c, v) => { if (r >= 0 && c >= 0 && r < N && c < N) m[r][c] = v ? 1 : 0; };
    for (const [r, c] of [[0, 0], [0, N - 7], [N - 7, 0]]) for (let i = -1; i < 8; i++) for (let j = -1; j < 8; j++) { const d = Math.max(Math.abs(i - 3), Math.abs(j - 3)); set(r + i, c + j, d !== 2 && d < 4); }
    for (let i = 8; i < N - 8; i++) { set(6, i, !(i % 2)); set(i, 6, !(i % 2)); }
    for (let i = -2; i < 3; i++) for (let j = -2; j < 3; j++) set(34 + i, 34 + j, Math.max(Math.abs(i), Math.abs(j)) !== 1);
    set(N - 8, 8, 1);
    const mask = 0, rem = (() => { let v = mask << 10; for (let i = 14; i >= 10; i--) if ((v >> i) & 1) v ^= 0x537 << (i - 10); return ((mask << 10) | v) ^ 0x5412; })();   // level M is 00
    for (let i = 0; i < 15; i++) {
      const v = (rem >> i) & 1;
      set(i < 6 ? i : i < 8 ? i + 1 : N - 15 + i, 8, v);
      set(8, i < 8 ? N - 1 - i : i < 9 ? 7 : 14 - i, v);
    }
    let k = 0;
    for (let c = N - 1, up = true; c > 0; c -= 2, up = !up) {
      if (c === 6) c--;
      for (let n = 0; n < N; n++) for (const x of [c, c - 1]) {
        const r = up ? N - 1 - n : n;
        if (m[r][x] !== null) continue;
        const v = k < all.length * 8 ? (all[k >> 3] >> (7 - (k % 8))) & 1 : 0;
        k++;
        m[r][x] = v ^ ((r + x) % 2 ? 0 : 1);
      }
    }
    const path = m.map((r, y) => r.map((v, x) => (v ? `M${x} ${y}h1v1h-1z` : "")).join("")).join("");
    return `<svg viewBox="-4 -4 ${N + 8} ${N + 8}" role="img" aria-label="QR code for your authenticator app" shape-rendering="crispEdges"><path d="${path}" fill="#000"/></svg>`;
  }

  // ---- the guest account --------------------------------------------------------------------------------------------------

  // what is being typed: "" (nothing), "new" (another password), "remove" (asked once more)
  let guestStep = "", guestOn = true, guestDrawn = "";
  const NEW_PASS = 'type="password" autocomplete="new-password" maxlength="200" data-lpignore="true" data-1p-ignore data-bwignore';
  const sayGuest = (text, bad) => say("guest-msg", text, bad);
  const passField = (label) => `<label class="inp guest-pass"><span>${label}</span><span class="guest-pass-row"><input id="ga-pass" ${NEW_PASS}><button type="button" class="quiet" data-g="show" aria-pressed="false">Show</button></span></label>`;
  const onOff = (on) => `<div class="seg small guest-on" role="group" aria-label="Guest account"><button type="button" data-g="on" aria-pressed="${on}">Active</button><button type="button" data-g="off" aria-pressed="${!on}">Inactive</button></div>`;
  function drawGuest(v) {
    const g = v.guest, seen = g && g.open ? `${plural(g.open, "guest")} logged in now, last used ${ago(v.now - g.last)}` : "Nobody is logged in with it";
    const now = JSON.stringify([g && [g.username, g.active, seen], guestStep, guestOn]);
    if (now === guestDrawn || (guestDrawn && byId("guest-box").contains(document.activeElement) && document.activeElement.tagName === "INPUT")) return;   // a box you are typing in is left alone
    guestDrawn = now;
    let html;
    if (!g) {
      html = `<div class="guest-form">
        <label class="inp"><span>Username</span><input id="ga-name" type="text" autocomplete="off" autocapitalize="none" spellcheck="false" maxlength="32" placeholder="letters and numbers"></label>
        ${passField("Password, 8 characters or more")}
        <div class="inp"><span>The account is</span>${onOff(guestOn)}</div>
        <button type="button" class="primary" data-g="create">Create guest</button></div>`;
    } else {
      html = `<div class="up-row"><div><b>${esc(g.username)}</b><span>${g.active ? seen : "Switched off. Nobody can log in with it."}<br>Made ${when(g.since)}</span></div><div class="up-r">${onOff(g.active)}</div></div>`;
      if (guestStep === "new") html += `<div class="guard-step">${passField("New password, 8 characters or more")}<button type="button" class="primary" data-g="save">Save</button><button type="button" class="quiet" data-g="stop">Cancel</button></div><div class="note">Everyone logged in as the guest is logged out.</div>`;
      else if (guestStep === "remove") html += `<div class="guard-step"><span>Remove ${esc(g.username)}? You can create a guest again later.</span><button type="button" class="danger" data-g="removed">Remove</button><button type="button" class="quiet" data-g="stop">Cancel</button></div>`;
      else html += `<div class="broker-actions"><button type="button" class="quiet" data-g="new">Change password</button><button type="button" class="quiet" data-g="remove">Remove</button></div><div class="note">A guest logs in at this same address with the username and the password.</div>`;
    }
    byId("guest-box").innerHTML = html;
  }
  const guestGo = (s) => { guestStep = s; guestDrawn = ""; sayGuest(""); drawGuest(seen); const i = byId("ga-pass"); if (i) i.focus(); };
  async function guestDo(body, done) { await ask("", body); guestStep = ""; guestDrawn = ""; if (document.activeElement) document.activeElement.blur(); await load(); sayGuest(done); }
  const GUEST = {
    show: (b) => { const i = byId("ga-pass"), on = i.type === "password"; i.type = on ? "text" : "password"; b.textContent = on ? "Hide" : "Show"; b.setAttribute("aria-pressed", String(on)); },
    on: () => (seen.guest ? guestDo({ action: "guest_active", on: true }, "The guest account is active.") : turn(true)),
    off: () => (seen.guest ? guestDo({ action: "guest_active", on: false }, "The guest account is inactive, and every guest is logged out.") : turn(false)),
    create: () => guestDo({ action: "guest_create", username: typed("ga-name"), password: typed("ga-pass"), active: guestOn }, "The guest account is made."),
    new: () => guestGo("new"),
    stop: () => guestGo(""),
    save: () => guestDo({ action: "guest_password", password: typed("ga-pass") }, "The password is changed."),
    remove: () => guestGo("remove"),
    removed: () => guestDo({ action: "guest_remove" }, "The guest account is removed."),
  };
  // before it is made, the switch only says how it will be: what is typed stays
  function turn(on) { guestOn = on; byId("guest-box").querySelectorAll(".guest-on button").forEach((b) => b.setAttribute("aria-pressed", String((b.dataset.g === "on") === on))); }
  byId("guest-box").addEventListener("click", async (e) => {
    const b = e.target.closest("[data-g]");
    if (!b || !seen) return;
    b.disabled = true;
    try { await GUEST[b.dataset.g](b); } catch (x) { sayGuest(x.message, true); } finally { b.disabled = false; }
  });
  byId("guest-box").addEventListener("keydown", (e) => {
    if (e.key !== "Enter" || e.target.tagName !== "INPUT") return;
    e.preventDefault();
    const go = byId("guest-box").querySelector('[data-g="create"], [data-g="save"]');
    if (go) go.click();
  });

  // ---- when to ask -------------------------------------------------------------------------------------------------------

  let last = 0, busy = false;
  function look() {
    if (document.hidden || card.offsetParent === null) { last = 0; return; }
    if (busy || step || Date.now() - last < 15000) return;
    busy = true;
    load().catch(() => {}).finally(() => { busy = false; last = Date.now(); });
  }
  fetch("/auth/status", { cache: "no-store" }).then((r) => r.json()).then((s) => {
    if (!s.guard || s.guest) return;
    card.hidden = byId("guest-card").hidden = false;
    setInterval(look, 700);
    look();
  }).catch(() => {});
})();
