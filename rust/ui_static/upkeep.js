"use strict";

// What keeps the desk going by itself, on three pages: Settings (market days, the automatic login), Algo (the time without
// prices and what was done about it), Orders (real trades with the stop that waits for each at Groww).
// The server's side is /data/upkeep/...; every index asks the main desk.
(function () {
  const byId = (id) => document.getElementById(id);
  if (!byId("app")) return;
  const esc = (v) => String(v === null || v === undefined ? "" : v).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
  const isNum = (v) => typeof v === "number" && Number.isFinite(v);
  const num = (v, d = 0) => (isNum(v) ? v.toLocaleString("en-IN", { minimumFractionDigits: d, maximumFractionDigits: d }) : "–");
  const rs = (v) => (isNum(v) ? `${v > 0 ? "+" : v < 0 ? "−" : ""}₹${num(Math.abs(v))}` : "–");
  const cls = (v) => (v > 0 ? "pos" : v < 0 ? "neg" : "");
  const day = (iso, y) => new Date(`${iso}T00:00:00`).toLocaleDateString("en-GB", Object.assign({ weekday: "short", day: "numeric", month: "short" }, y ? { year: "numeric" } : {}));
  const clock = (hm) => { const [h, m] = hm.split(":").map(Number); return `${h % 12 || 12}:${String(m).padStart(2, "0")} ${h < 12 ? "AM" : "PM"}`; };
  const ist = (ts) => new Date((ts + 19800) * 1000).toISOString();
  const at = (ts) => clock(ist(ts).slice(11, 16));
  const tag = (t, c = "") => `<span class="tag ${c}">${esc(t)}</span>`;
  const plural = (n, one) => `${num(n)} ${n === 1 ? one : one + "s"}`;

  async function ask(what, body) {
    const o = body ? { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) } : { cache: "no-store" };
    const res = await fetch(`/data/upkeep/${what}`, o);
    const out = await res.json().catch(() => ({}));
    if (res.status === 401 && out.login) { window.location.href = "/login"; return null; }
    if (!res.ok || out.error) throw new Error(out.error || res.statusText);
    return out;
  }
  const say = (id, text, bad) => { const el = byId(id); el.textContent = text || ""; el.classList.toggle("neg", !!bad); };

  // ---- market days -----------------------------------------------------------------------------------------------------

  let daysAll = false;
  function drawDays(v) {
    if (!v) return;
    const t = v.today, hours = `${clock(t.open)} to ${clock(t.close)}`, next = v.next_open && `${day(v.next_open.slice(0, 10))}, ${clock(v.next_open.slice(11, 16))}`;
    byId("days-now").innerHTML = `<b>${t.kind === "closed" ? `Closed today${t.name ? `: ${esc(t.name)}` : ""}` : t.kind === "short" ? `${esc(t.name || "Special session")} today, ${hours}` : `Open today, ${hours}`}</b>${next ? `<span class="note">Next opening: ${next}</span>` : ""}`;
    const rows = daysAll ? v.days : v.days.slice(0, 6);
    byId("days-list").innerHTML = rows.map((d) => {
      const what = d.pending ? tag("hours to come", "warn") : d.open && d.close ? tag(`${clock(d.open)} to ${clock(d.close)}`, "good") : d.kind === "open" ? tag("open as usual", "good") : tag("closed");
      return `<div class="up-row"><div><b>${day(d.day, true)}</b><span>${esc(d.name)}${d.own ? ", entered by you" : ""}</span></div><div class="up-r">${what}${d.own ? `<button type="button" class="quiet" data-day-off="${esc(d.day)}">Remove</button>` : ""}</div></div>`;
    }).join("") || `<div class="note">No closed or special day is listed ahead.</div>`;
    byId("days-more").hidden = v.days.length <= 6;
    byId("days-more").textContent = daysAll ? "Show fewer" : `Show all ${v.days.length}`;
    byId("days-listed").textContent = v.listed_to ? `NSE's list is in to ${day(v.listed_to, true)}. What you enter here wins over it.` : "";
  }
  let daysSeen = null;
  const loadDays = async () => { daysSeen = await ask("days"); drawDays(daysSeen); };
  const kindPick = () => { byId("day-hours").hidden = byId("day-kind").value !== "special"; };
  byId("day-kind").addEventListener("change", kindPick);
  byId("days-more").addEventListener("click", () => { daysAll = !daysAll; drawDays(daysSeen); });
  byId("day-save").addEventListener("click", async () => {
    const b = { day: byId("day-date").value, kind: byId("day-kind").value, name: byId("day-name").value.trim() };
    if (b.kind === "special") Object.assign(b, { open: byId("day-open").value, close: byId("day-close").value });
    try {
      drawDays(daysSeen = await ask("days", b));
      say("days-msg", `${day(b.day, true)} is saved.`);
      byId("day-name").value = "";
    } catch (e) { say("days-msg", e.message, true); }
  });
  byId("days-list").addEventListener("click", async (e) => {
    const d = e.target.dataset && e.target.dataset.dayOff;
    if (!d) return;
    try { drawDays(daysSeen = await ask("days", { day: d, remove: true })); say("days-msg", `${day(d, true)} is removed.`); } catch (x) { say("days-msg", x.message, true); }
  });

  // ---- the automatic login ---------------------------------------------------------------------------------------------

  const HOW = {
    indstocks: "Client id, PIN and the authenticator secret, from INDstocks' API page. A new token ends the last one, so use this login on one desk only.",
    groww: "The API key made for TOTP and its secret, from Groww's API page. It is needed for real orders alone.",
  };
  function state(l) {
    if (!l.set) return tag("not set");
    if (l.state === "stopped") return tag("refused", "crit");
    if (l.token === "active") return tag("token works", "good");
    return tag(l.state === "waiting" ? "tries again" : "waits for the morning", "warn");
  }
  function drawLogins(v) {
    if (!v) return;
    // a box you are typing in is left alone
    if (byId("logins").contains(document.activeElement) && document.activeElement.value) return;
    byId("logins").innerHTML = v.logins.map((l) => {
      const when = l.renewed_at ? `Last fetched ${day(l.renewed_at.slice(0, 10))}, ${clock(l.renewed_at.slice(11, 16))}.` : "";
      const why = l.message ? `${esc(l.label)} said: ${esc(l.message)}${l.state === "stopped" ? " It isn't tried again until you save it anew, because wrong tries lock the account." : ""}` : "";
      return `<div class="settings-block" data-login="${esc(l.broker)}"><div class="group-title">${esc(l.label)} ${state(l)}</div><div class="note">${esc(HOW[l.broker] || "")}</div>
        <div class="broker-fields">${l.fields.map((f) => `<label class="inp"><span>${esc(f.label)}</span><input type="password" data-f="${esc(f.name)}" data-lpignore="true" data-1p-ignore data-bwignore data-form-type="other" autocomplete="off" placeholder="${f.set ? "saved, not shown" : ""}"></label>`).join("")}</div>
        <div class="broker-actions"><button type="button" data-do="save">Save</button>${l.set ? `<button type="button" class="quiet" data-do="renew">Fetch a token now</button><button type="button" class="quiet" data-do="remove">Remove</button>` : ""}</div>
        <div class="note ${l.state === "stopped" ? "neg" : ""}" role="status">${why || when}</div></div>`;
    }).join("");
  }
  const loadLogins = async () => drawLogins(await ask("login"));
  byId("logins").addEventListener("click", async (e) => {
    const act = e.target.dataset && e.target.dataset.do;
    if (!act) return;
    const box = e.target.closest("[data-login]"), note = box.querySelector("[role=status]"), b = { broker: box.dataset.login, action: act };
    if (act === "remove" && !window.confirm("Remove this login? You will type the token yourself again.")) return;
    if (act === "save") box.querySelectorAll("input").forEach((i) => { b[i.dataset.f] = i.value.trim(); });
    e.target.disabled = true;
    try {
      const v = await ask("login", b);
      box.querySelectorAll("input").forEach((i) => { i.value = ""; });
      e.target.blur();
      drawLogins(v);
    } catch (x) { note.textContent = x.message; note.classList.add("neg"); } finally { e.target.disabled = false; }
  });

  // ---- the time without prices -----------------------------------------------------------------------------------------

  const BOOK = { algo: "Profiles", simulator: "Simulators", stocks: "Stock simulator", stock_algo: "Stock algo", picks: "Stock picks", real: "Real trades" };
  const REASON = { stop: "stop hit", sl: "stop hit", SL: "stop hit", target: "target hit", trail: "trailing stop", "underlying SL": "index stop hit", expiry: "expired", expired: "expired", gtt: "exit price hit", breakeven: "back to cost", time: "time exit" };
  // reports whose gaps overlap are one outage
  function outages(reports) {
    const out = [];
    for (const r of reports) {
      const o = out.find((x) => r.from < x.to && r.to > x.from);
      if (o) { o.from = Math.min(o.from, r.from); o.to = Math.max(o.to, r.to); o.minutes = Math.max(o.minutes, r.minutes || 0); o.parts.push(r); } else out.push({ from: r.from, to: r.to, minutes: r.minutes || 0, parts: [r] });
    }
    return out;
  }
  function outage(o, open) {
    const all = (k) => o.parts.flatMap((r) => (r[k] || []).map((x) => [r, x])), uniq = (k) => [...new Set(all(k).map((x) => x[1]))];
    const late = all("late"), missed = uniq("missed"), again = uniq("again"), unsure = uniq("unsure"), real = uniq("real"), checked = o.parts.reduce((a, r) => a + (r.checked || 0), 0);
    const [a, b] = [ist(o.from), ist(o.to)], span = a.slice(0, 10) === b.slice(0, 10) ? `${day(a.slice(0, 10))}, ${at(o.from)} to ${at(o.to)}` : `${day(a.slice(0, 10))} ${at(o.from)} to ${day(b.slice(0, 10))} ${at(o.to)}`;
    const off = o.parts.filter((r) => r.cause === "off").length * 2 > o.parts.length;
    const list = (title, v) => (v.length ? `<div class="up-list"><b>${title}</b><ul>${v.map((x) => `<li>${esc(x)}</li>`).join("")}</ul></div>` : "");
    return `<details class="fold-line up-gap"${open ? " open" : ""}><summary>${span} ${tag(off ? "desk off" : "no prices", "warn")}<span class="note">${checked ? `${plural(checked, "open trade")} gone through, ${late.length} closed late` : "no paper trade was open"}</span></summary>
      ${list("Real trades, checked with Groww", real)}
      ${late.map(([r, l]) => `<div class="up-row"><div><b>${esc(l.trade)}</b><span>${esc(r.index && r.part !== "stock_algo" ? `${r.index}, ` : "")}${esc(l.book)}: ${esc(REASON[l.reason] || l.reason)} at ${at(l.at)}${isNum(l.then) ? `, it was at ${rs(l.then)}` : ""}</span></div><div class="up-r"><span class="note">closed at</span><b class="${cls(l.now)}">${rs(l.now)}</b></div></div>`).join("")}
      ${list("Decided again on fresh prices", again)}${list("Signals not taken, because their time had passed", missed)}${list("Could not be looked through", unsure)}</details>`;
  }
  async function loadGaps() {
    const v = await ask("gaps"), found = v ? outages(v.reports || []) : [];
    byId("gaps-card").classList.toggle("is-empty", !found.length);
    byId("gaps-list").innerHTML = found.length ? found.slice(0, 8).map((o, i) => outage(o, i === 0)).join("") : `<div class="note">None in the last 30 days.</div>`;
  }

  // ---- real trades and their stops ---------------------------------------------------------------------------------------

  function legRow(l) {
    const s = l.stop, held = l.held || 0, there = s && s.state === "at Groww";
    const what = l.closed ? tag(s && s.state === "not filled" ? "not filled" : "closed") : !l.filled ? tag("waits to fill", "warn") : !s ? tag("no stop needed") : there ? tag("stop at Groww", "good") : s.state === "reached" ? tag("stop reached", "warn") : tag("no stop at Groww", "crit");
    const px = s ? `stop ${num(s.trigger, 2)}${s.target ? `, target ${num(s.target[0], 2)}` : ""}` : "";
    return `<div class="up-row"><div><b>${esc(l.symbol)}</b><span>${l.buy ? "bought" : "sold"} ${num(l.qty)}${l.filled !== l.qty && l.filled ? `, ${num(l.filled)} filled` : ""}${held && held !== l.filled ? `, ${num(held)} still open` : ""}${px ? `; ${px}` : ""}${s && s.error ? `. Groww said: ${esc(s.error)}` : ""}</span></div><div class="up-r">${what}</div></div>`;
  }
  function drawReal(v) {
    if (!v) return;
    const locked = v.lock || [];
    byId("real-lock").innerHTML = locked.length ? `${tag("Locked", v.live_orders ? "warn" : "")}<span>${esc(locked.join(" "))}</span>` : `${tag("Ready", "good")}<span>Both tokens work, the market is open and prices move.</span>`;
    byId("real-list").innerHTML = (v.trades || []).map((t) => `<div class="up-trade"><div class="up-head"><b>${esc(t.title)}</b><span class="note">${day(ist(t.at).slice(0, 10))}, ${at(t.at)}${t.max_loss ? `; stop of the whole trade ₹${num(t.max_loss)}` : ""}</span></div>${t.legs.map(legRow).join("")}${(t.notes || []).map((n) => `<div class="note">${esc(n)}</div>`).join("")}</div>`).join("") || `<div class="note">No real trade was sent from here in the last week.</div>`;
  }
  const loadReal = async () => drawReal(await ask("real"));

  // The Groww window: the stop and target that will wait there, and what stands in the way. app.js calls these.
  window.deskStops = {
    show(res) {
      const box = byId("groww-stops");
      const rows = (res.stops || []).map((s) => `<div class="up-row"><div><b>${esc(s.trading_symbol)}</b><span>${s.transaction_type === "BUY" ? "buys back" : "sells"} ${num(s.quantity)} when it ${s.transaction_type === "BUY" ? "rises" : "falls"} to ${num(s.trigger, 2)}, at ${num(s.limit, 2)} at worst${s.target ? `; or takes the target at ${num(s.target, 2)}` : ""}</span></div><div class="up-r">${tag("waits at Groww", "good")}</div></div>`);
      const notes = (res.closes ? ["This closes what you hold, so it needs no stop. A stop waiting for it is taken back first."] : res.stop_notes || []).map((t) => `<div class="note">${esc(t)}</div>`);
      box.innerHTML = rows.concat(notes).join("");
      box.hidden = !box.innerHTML;
      byId("groww-stop-fields").hidden = !!res.closes;
    },
    clear() { byId("groww-stops").hidden = true; byId("groww-stops").innerHTML = ""; byId("groww-stop-fields").hidden = false; },
  };

  // ---- when to ask -------------------------------------------------------------------------------------------------------

  const CARDS = [["days-card", loadDays, 300], ["login-card", loadLogins, 20], ["gaps-card", loadGaps, 60], ["real-card", loadReal, 15]].map(([id, load, every]) => ({ el: byId(id), load, every: every * 1000, last: 0, busy: false }));
  async function look() {
    if (document.hidden) return;
    for (const c of CARDS) {
      const seen = !!c.el && c.el.offsetParent !== null;
      if (!seen) { c.last = 0; continue; }
      if (c.busy || Date.now() - c.last < c.every) continue;
      c.busy = true;
      c.load().catch(() => {}).finally(() => { c.busy = false; c.last = Date.now(); });
    }
  }
  window.deskUpkeep = { look, reload: () => { CARDS.forEach((c) => { c.last = 0; }); return look(); } };
  kindPick();
  setInterval(look, 700);
  look();
})();
