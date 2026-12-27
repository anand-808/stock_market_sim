"use strict";

// Settings > Backups, on a desk whose server makes them (deploy/backup): the copies in Google Drive, Back up now, and the
// import with its check first and its undo afterwards. The work is done by root's helper on the server; /data/upkeep/backup
// passes requests on and shows its status, so this page can be closed at any time.
(function () {
  const byId = (id) => document.getElementById(id);
  const card = byId("bk-card");
  if (!card) return;
  const esc = (v) => String(v === null || v === undefined ? "" : v).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
  const num = (v) => v.toLocaleString("en-IN", { maximumFractionDigits: 0 });
  const tag = (t, c = "") => `<span class="tag ${c}">${esc(t)}</span>`;
  const plural = (n, one) => `${num(n)} ${n === 1 ? one : one + "s"}`;
  const size = (b) => (b >= 1e9 ? `${(b / 1e9).toFixed(1)} GB` : `${num(Math.max(1, Math.round(b / 1e6)))} MB`);
  const IST = { timeZone: "Asia/Kolkata" };
  const time = (ts) => new Date(ts * 1000).toLocaleTimeString("en-US", { ...IST, hour: "numeric", minute: "2-digit" });
  const day = (ts, o = {}) => new Date(ts * 1000).toLocaleDateString("en-GB", { ...IST, day: "numeric", month: "short", ...o });
  const when = (ts) => `${day(ts, { weekday: "long" })}, ${time(ts)}`;
  const row = (a, b, r) => `<div class="up-row"><div><b>${a}</b><span>${b}</span></div><div class="up-r">${r}</div></div>`;
  const point = (k, t) => `<div><i class="${{ ok: "", bad: "no", now: "now", wait: "wait" }[k]}" aria-hidden="true">${{ ok: "✓", bad: "✕", now: "•", wait: "" }[k]}</i><span>${t}</span></div>`;
  const button = (act, text, c = "", more = "") => `<button type="button" class="${c}" data-bk="${act}" ${more}>${text}</button>`;

  let seen = null, all = false, setup = false, pending = null, error = "", gone = false, upload = null, picked = null, modal = null, key = "";

  async function ask(body) {
    const o = body ? { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) } : { cache: "no-store" };
    const res = await fetch("/data/upkeep/backup", o);
    const out = await res.json().catch(() => ({}));
    if (res.status === 401 && out.login) { window.location.href = "/login"; return new Promise(() => {}); }
    if (!res.ok || out.error) throw new Error(out.error || res.statusText);
    return out;
  }

  const S = () => (seen && seen.status) || {};
  const busy = () => !!(S().job || (seen && seen.waiting) || upload);

  // ---- the card --------------------------------------------------------------------------------------------------------

  const NAMES = { backup: "Making a backup", check: "Checking a backup", import: "Bringing a backup back", undo: "Undoing the import" };
  function working(j) {
    const off = j.kind === "import" || j.kind === "undo";
    const note = off ? "The desk is off for a while. You can close this page; Telegram tells you when it is done." : "You can close this page; it goes on by itself.";
    return `<div class="bk-top"><div><b>${NAMES[j.kind] || "Working"}${j.made && j.kind !== "backup" ? `: ${when(j.made)}` : ""}</b><div class="note">${note}</div></div></div>
      <div class="bk-checks">${j.steps.map((s) => point(s.state, esc(s.text))).join("")}</div>${off ? `<div class="bk-say">If a step fails, the desk goes back by itself to what it was before.</div>` : ""}`;
  }
  function top(s) {
    const l = s.last, acts = `<div class="broker-actions">${button("run", "Back up now", "primary")}${button("file", "Import a file")}</div>`;
    if (!l) return `<div class="bk-top"><div><b>No backup yet</b><div class="note">The first one is made tonight at 9 PM, or now if you like.</div></div>${acts}</div>`;
    const old = seen.now - l.made > 26 * 3600, tags = [tag(l.drive ? "in Google Drive" : "not in Google Drive", l.drive ? "good" : "warn"), s.telegram ? tag(l.telegram ? "small copy in Telegram" : "not in Telegram", l.telegram ? "good" : "warn") : "", l.checked ? tag("read back and checked", "good") : ""];
    return `<div class="bk-top"><div><b>${old ? "The last backup is old" : l.drive ? "The last backup is safe" : "The last backup is only on the server"}</b><div class="note">One zip of both servers, ${when(l.made)}. ${size(l.size)}.</div><div class="bk-tags">${tags.join("")}</div></div>${acts}</div>`;
  }
  function connecting(c) {
    return `<div class="bk-say"><b>Type this code on Google's page</b><div class="bk-code" id="bk-code">${esc(c.code)}</div><a href="${esc(c.url)}" target="_blank" rel="noopener noreferrer">Open Google's page</a>, sign in with your account and allow access. This desk can then see only the files it makes itself. The code works until ${time(c.until)}.</div>`;
  }
  function connect(s) {
    return `<details class="bk-setup" ${setup || !s.drive ? "open" : ""}><summary><b>${s.drive ? "Connect Google Drive again" : "Connect Google Drive"}</b></summary>
      <ol class="bk-steps"><li>On <a href="https://console.cloud.google.com/projectcreate" target="_blank" rel="noopener noreferrer">Google Cloud</a>, make a project called Option Desk. It is free and needs no card.</li>
      <li>Switch on the <a href="https://console.cloud.google.com/apis/library/drive.googleapis.com" target="_blank" rel="noopener noreferrer">Google Drive API</a> in it.</li>
      <li>In <a href="https://console.cloud.google.com/auth/overview" target="_blank" rel="noopener noreferrer">Google Auth Platform</a>, press Get started, choose External, then under Audience press Publish app. Without that, Google ends the access after 7 days.</li>
      <li>Under Clients, make a client of the type "TVs and Limited Input devices", and paste its ID and secret here.</li></ol>
      <div class="up-form broker-fields"><label class="inp"><span>Client ID</span><input id="bk-client" autocomplete="off" spellcheck="false"></label><label class="inp"><span>Client secret</span><input id="bk-secret" type="password" data-lpignore="true" data-1p-ignore autocomplete="off"></label></div>
      <div class="broker-actions">${button("connect", "Get a code", "primary")}</div></details>`;
  }
  function draw() {
    if (!seen || !seen.on) { card.hidden = true; return; }
    card.hidden = false;
    // a box you are typing in is left alone
    if (card.contains(document.activeElement) && document.activeElement.value) return;
    const s = S(), copies = s.copies || [], show = all ? copies : copies.slice(0, 5);
    const said = error ? { good: false, text: error } : s.said;
    const parts = [];
    if (gone) parts.push(`<div class="bk-say">${s.job && (s.job.kind === "import" || s.job.kind === "undo") ? "The desk is off while the files are swapped. This page goes on by itself when it is back." : "The desk doesn't answer right now."}</div>`);
    if (s.job) parts.push(working(s.job));
    else {
      if (s.undo && s.undo.until > seen.now) parts.push(`<div class="bk-say good bk-undo"><span><b>The backup of ${when(s.undo.made)} is in.</b> The desk from before it is kept until ${day(s.undo.until)}.</span>${button("undo", "Undo this import")}</div>`);
      if (said && said.text && !(s.undo && said.good)) parts.push(`<div class="bk-say ${said.good ? "good" : "bad"}" role="status">${esc(said.text)}</div>`);
      if (upload) parts.push(`<div class="bk-say">Sending ${esc(upload.name)} to the server: ${Math.floor(upload.done * 100)}%. Keep this page open.</div>`);
      else if (seen.waiting || pending) parts.push(`<div class="bk-say">Asked the server. It starts in a moment.</div>`);
      parts.push(top(s));
      if (!s.key_saved) parts.push(`<div class="guard-warn">${tag("your step", "warn")}<span>Save the recovery key somewhere safe outside this desk. Without it no backup can be opened on a new server.</span>${button("key", "Show the key", "quiet")}</div>`);
      if (s.connect) parts.push(connecting(s.connect));
      if (s.drive) {
        parts.push(`<div><div class="group-title">Your backups in Google Drive</div><div class="bk-list">${show.map((c, i) => row(when(c.made), `${size(c.size)}, ${plural(c.trades, "open paper trade")}`, `${i ? "" : tag("newest")}${button("check", "Import", "", `data-id="${esc(c.id)}"`)}`)).join("") || `<div class="note">None yet.</div>`}</div>${copies.length > 5 ? button("all", all ? "Show fewer" : `Show all ${copies.length}`, "quiet") : ""}</div>`);
      }
      if ((!s.drive || setup) && !s.connect) parts.push(connect(s));
      const room = s.room === null || s.room === undefined ? "" : `, ${size(s.room)} free`;
      parts.push(`<div class="bk-foot"><div><div class="group-title">Where it goes, every night at 9 PM</div>
        ${row("Google Drive", `The daily zip and the old recordings${room}`, s.drive ? tag("connected", "good") + button("setup", setup ? "Close" : "Change", "quiet") : tag("not connected", "warn"))}
        ${row("Telegram", "A small zip with trades, settings and models", s.telegram ? tag("connected", "good") : tag("not set up"))}</div>
        <div><div class="group-title">What is kept</div>
        ${row(`${s.keep || 5} copies in Google Drive`, "The oldest is deleted for good once the new one is there and checked", "")}
        ${s.recordings && s.recordings[0] ? row("Old recordings", `Stored in Google Drive once, ${size(s.recordings[1])}. They never change, so the copies share them`, "") : ""}
        ${row("Recovery key", s.key_saved ? "Opens a backup on a new server. You have saved it" : "Opens a backup on a new server", button("key", "Show", "quiet"))}</div></div>`);
      if (setup && s.drive) parts.push(`<div class="broker-actions">${button("disconnect", "Disconnect Google Drive", "quiet")}</div>`);
    }
    byId("bk-body").innerHTML = parts.join("");
    byId("bk-body").querySelectorAll("button").forEach((b) => { if (["run", "file", "check", "undo", "connect", "disconnect"].includes(b.dataset.bk)) b.disabled = busy() || !!pending; });
  }

  // ---- the two windows: the check before an import, and the recovery key ---------------------------------------------------

  function shut() {
    if (!modal) return;
    modal.box.remove();
    const back = modal.back;
    modal = null; key = "";
    if (back && back.isConnected) back.focus();
  }
  function open(kind) {
    const back = document.activeElement;
    if (modal) modal.box.remove();
    const box = document.createElement("div");
    box.className = "modal-backdrop bk-modal"; box.id = "bk-modal";
    box.setAttribute("role", "dialog"); box.setAttribute("aria-modal", "true"); box.setAttribute("aria-labelledby", "bk-m-title");
    document.body.append(box);
    modal = { kind, box, back };
    drawModal();
    (box.querySelector("input") || box.querySelector("button")).focus();
  }
  const frame = (title, note, body, foot) => `<div class="modal-card"><div class="modal-head"><div><div class="h2" id="bk-m-title">${title}</div><div class="note">${note}</div></div><button type="button" class="quiet modal-x" data-bk="shut" aria-label="Close">✕</button></div>${body}<div class="modal-foot">${foot}</div></div>`;
  function drawModal(msg = "") {
    if (!modal) return;
    if (modal.kind === "key") {
      modal.box.innerHTML = key
        ? frame("Your recovery key", "Keep it in a password manager or on paper, not on this desk.", `<div class="bk-key" id="bk-key">${esc(key)}</div><div class="bk-say">It opens every backup, also in 7-Zip on any computer. Nobody can bring a lost key back, so keep it apart from your backups too.</div>`, `${button("copy", "Copy", "quiet")}${button("saved", "I have saved it", "primary")}`)
        : frame("Show the recovery key", "Type the desk's password first.", `<div class="up-form"><label class="inp"><span>Desk password</span><input id="bk-pass" type="password" autocomplete="current-password"></label></div><div class="note ${msg ? "neg" : ""}" role="status">${esc(msg)}</div>`, `${button("shut", "Cancel", "quiet")}${button("unlock", "Show it", "primary")}`);
      return;
    }
    const c = S().check;
    if (!c) return;
    const name = c.made ? `the backup of ${when(c.made)}` : esc(c.name), what = `${c.made ? `${day(c.made, { year: "numeric" })}, ${time(c.made)}` : esc(c.name)}${c.size ? `, ${size(c.size)}` : ""}`;
    if (!c.ok) {
      modal.box.innerHTML = frame("This backup can't be imported", what, `<div class="bk-checks">${point("bad", esc(c.problem || "It could not be read."))}</div><div class="bk-say bad"><b>Nothing on your desk was changed.</b></div>`, button("shut", "Close", "primary"));
      return;
    }
    const line = (t, a, b) => `<tr><td>${t}</td><td>${a}</td><td>${b}</td></tr>`;
    modal.box.innerHTML = frame(`Import ${name}?`, what, `<div class="bk-checks">${point("ok", "<b>The zip is whole.</b> Every file matches its list, and all databases open.")}${point("ok", "<b>It is yours.</b> Made by this desk, locked with your key.")}${c.blocked ? point("bad", esc(c.blocked)) : point("ok", "<b>No real trade is open</b>, and the market is closed.")}</div>
      <table class="bk-diff"><thead><tr><th></th><th>Now</th><th>After</th></tr></thead><tbody>${line("Open paper trades", num(c.open_now), num(c.open_then))}${c.small ? line("Program and recorded prices", "stay", "stay") : line("Desk program", "today's", c.program_same ? "the same" : "that day's")}${line(`Changes since ${day(c.made)}, ${time(c.made)}`, "there", c.small ? "gone from trades and settings" : "gone")}</tbody></table>
      <div class="bk-say">The desk is off for about <b>10 to 15 minutes</b>. It is saved as it is now first, and <b>Undo</b> brings that back for 7 days. Real orders stay off.</div>`,
      `${button("shut", "Cancel", "quiet")}${button("import", "Import", "primary", c.blocked ? "disabled" : "")}`);
  }

  // ---- what the buttons do -------------------------------------------------------------------------------------------------

  async function send(b) {
    error = ""; pending = { at: seen.now, since: Date.now() };
    draw();
    try { seen = await ask(b); } catch (e) { error = e.message; pending = null; }
    draw();
    soon();
  }
  async function sendFile(f) {
    const piece = (seen && seen.piece) || 700000;
    upload = { name: f.name, done: 0 }; error = ""; picked = { id: "file", after: seen.now };
    draw();
    try {
      for (let at = 0; at < f.size || at === 0; at += piece) {
        const part = f.slice(at, at + piece), last = at + piece >= f.size;
        const data = await new Promise((ok, no) => { const r = new FileReader(); r.onload = () => ok(r.result.slice(r.result.indexOf(",") + 1)); r.onerror = () => no(new Error("The file can't be read.")); r.readAsDataURL(part); });
        for (let i = 0; ; i++) {
          try { await ask({ action: "upload", at, data, last }); break; } catch (e) { if (i === 3) throw e; await new Promise((r) => setTimeout(r, 1000 * (i + 1))); }
        }
        upload.done = Math.min(1, (at + piece) / f.size);
        draw();
      }
      pending = { at: seen.now, since: Date.now() };
    } catch (e) { error = e.message; picked = null; }
    upload = null;
    draw();
    soon();
  }
  const pick = document.createElement("input");
  pick.type = "file"; pick.accept = ".zip,application/zip"; pick.id = "bk-file"; pick.hidden = true;
  card.append(pick);
  pick.addEventListener("change", () => { const f = pick.files[0]; pick.value = ""; if (f) sendFile(f); });

  const ACT = {
    run: () => send({ action: "run" }),
    file: () => pick.click(),
    all: () => { all = !all; draw(); },
    setup: () => { setup = !setup; draw(); },
    check: (b) => { picked = { id: b.dataset.id, after: seen.now }; send({ action: "check", id: b.dataset.id }); },
    import: () => { const id = S().check.id; shut(); send({ action: "import", id }); },
    undo: () => { if (window.confirm("Undo the import? The desk goes back to what it was before it, and what happened since is lost. It is off for about 10 to 15 minutes.")) send({ action: "undo" }); },
    connect: () => {
      const b = { action: "connect", client_id: byId("bk-client").value.trim(), client_secret: byId("bk-secret").value.trim() };
      byId("bk-client").value = ""; byId("bk-secret").value = ""; document.activeElement.blur();
      setup = false; send(b);
    },
    disconnect: () => { if (window.confirm("Disconnect Google Drive? New backups then stay on the server and in Telegram only. The copies already in Drive stay there.")) { setup = false; send({ action: "disconnect" }); } },
    key: () => open("key"),
    unlock: async (b) => {
      const p = byId("bk-pass").value;
      b.disabled = true;
      try { key = (await ask({ action: "key", password: p })).key; drawModal(); } catch (e) { drawModal(e.message); byId("bk-pass").focus(); }
    },
    copy: async (b) => { try { await navigator.clipboard.writeText(key); b.textContent = "Copied"; } catch (e) { b.textContent = "Select it and copy"; } },
    saved: () => { shut(); send({ action: "key_saved" }); },
    shut: () => { if (modal && modal.kind === "check") ask({ action: "forget_check" }).catch(() => {}); shut(); },
  };
  document.addEventListener("click", (e) => {
    const b = e.target.closest && e.target.closest("[data-bk]");
    if (b && (card.contains(b) || (modal && modal.box.contains(b)))) ACT[b.dataset.bk](b);
    else if (modal && e.target === modal.box) ACT.shut();
  });
  document.addEventListener("keydown", (e) => {
    if (!modal) return;
    if (e.key === "Escape") ACT.shut();
    if (e.key === "Enter" && e.target.id === "bk-pass") ACT.unlock(modal.box.querySelector("[data-bk=unlock]"));
    if (e.key === "Tab") {
      const f = [...modal.box.querySelectorAll("button:not(:disabled), input")], i = f.indexOf(document.activeElement);
      if ((e.shiftKey && i <= 0) || (!e.shiftKey && i === f.length - 1)) { e.preventDefault(); f[e.shiftKey ? f.length - 1 : 0].focus(); }
    }
  });

  // ---- when to ask ---------------------------------------------------------------------------------------------------------

  let last = 0, asking = false;
  const soon = () => { last = 0; look(); };
  async function look() {
    if (document.hidden || asking || upload) return;
    // the first look finds out whether this desk makes backups at all
    if (seen && (!seen.on || card.offsetParent === null) && !busy()) { last = 0; return; }
    if (Date.now() - last < (busy() || pending || S().connect || gone ? 2000 : 30000)) return;
    asking = true;
    try {
      seen = await ask();
      gone = false;
      if (pending && !seen.waiting && (S().updated >= pending.at || Date.now() - pending.since > 60000)) pending = null;
      const c = S().check;
      if (picked && c && c.id === picked.id && !S().job && !seen.waiting && S().updated >= picked.after) { picked = null; open("check"); }
    } catch (e) { gone = !!seen; } finally { asking = false; last = Date.now(); }
    draw();
  }
  window.deskBackups = { look: soon };
  setInterval(look, 700);
  look();
})();
