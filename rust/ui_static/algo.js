"use strict";

// Algo page. First: the book you pick (today's result, what is open and how far each trade is from its stop and
// target, what closed today). Folded below: decisions, fills, all books side by side, the older rule book, risk
// and limits. Data: GET/POST /data/algo. Paper only: nothing reaches a broker.
(function () {
  const byId = (id) => document.getElementById(id);
  if (!byId("algo-live-tabs")) return;
  const app = byId("app");
  let data = null, timer = null, busy = false;
  const SEL_KEY = "desk-algo-book";

  const esc = (v) => String(v === null || v === undefined ? "" : v).replace(/[&<>"']/g,
    (ch) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[ch]));
  const has = (v) => v !== null && v !== undefined && Number.isFinite(Number(v));
  const num = (v, d = 0) => (!has(v) ? "—"
    : Number(v).toLocaleString("en-IN", { minimumFractionDigits: d, maximumFractionDigits: d }));
  const rs = (v) => (!has(v) ? "—" : (v < 0 ? "−₹" : "₹") + num(Math.abs(v)));
  const signed = (v) => (!has(v) ? "—" : (v > 0 ? "+" : v < 0 ? "−" : "") + "₹" + num(Math.abs(v)));
  const cls = (v) => (v > 0 ? "pos" : v < 0 ? "neg" : "");
  const pct = (v) => (!has(v) ? "—" : num(v, 0) + "%");
  const store = (k, v) => { try { if (v === undefined) return localStorage.getItem(k); localStorage.setItem(k, v); } catch (e) { /* private mode */ } return null; };

  const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
  const istDay = (epoch) => new Date((Number(epoch) + 19800) * 1000).toISOString().slice(0, 10);
  const today = () => istDay(Date.now() / 1000);
  // "10:15" today, "18 Dec 10:15" on another day (India time)
  const when = (epoch) => {
    if (!epoch) return "—";
    const iso = new Date((Number(epoch) + 19800) * 1000).toISOString();
    const t = iso.slice(11, 16);
    return istDay(epoch) === today() ? t : `${Number(iso.slice(8, 10))} ${MONTHS[Number(iso.slice(5, 7)) - 1]} ${t}`;
  };
  const dayMon = (iso) => {
    const m = /^(\d{4})-(\d{2})-(\d{2})/.exec(String(iso || ""));
    return m ? `${Number(m[3])} ${MONTHS[Number(m[2]) - 1]}` : esc(iso || "");
  };
  const PIECE = { intraday: "Intraday", btst: "BTST", btst_am: "BTST v2", multiday: "Multi-day", neutral: "Neutral" };
  // the intraday model also holds trades past the day: those are named by their hold
  const HOLD = { btst: "Next-day hold", swing: "Multi-day hold", neutral: "Condor / butterfly" };
  const kindOf = (r) => (r.piece === "intraday" && HOLD[r.style]) || PIECE[r.piece] || r.piece || "";
  const decided = (d, x) => (d.piece === "intraday" && x.id === "p5d" ? "Daily signal" : PIECE[d.piece] || d.piece);
  const EXIT = { stop: "Stop hit", target: "Target hit", trail: "Trailing stop", time: "Time exit", breakeven: "Stop at cost",
    expiry: "Expiry day", premium_stop: "Premium stop", one_rupee: "Out at ₹1", manager: "Closed by the trade manager", manager_night: "Closed by the trade manager before the night", morning: "Sold next morning" };
  // a managed trade (Profile 6) has a copy run by today's exits
  const plain = (r) => (!r.plain ? "" : `<div class="note">Without the trade manager: <b class="${cls(r.plain.net)}">${signed(r.plain.net)}</b>${r.plain.status === "closed" ? "" : ", still open"}</div>`);
  const ix = () => window.IXL || "Nifty";

  async function call(method, body) {
    const opts = { method, cache: "no-store" };
    if (body) { opts.headers = { "Content-Type": "application/json" }; opts.body = JSON.stringify(body); }
    const res = await fetch("/data/algo", opts);
    const out = await res.json();
    if (res.status === 401 && out.login) { window.location.href = "/login"; return null; }
    if (!res.ok || out.error) throw new Error(out.error || res.statusText);
    return out;
  }

  const stat = (k, v, c) => `<div class="stat"><div class="k">${esc(k)}</div><div class="v ${c || ""}">${v}</div></div>`;
  const fact = (k, v) => `<div><span class="k">${esc(k)}</span><span class="v">${v}</span></div>`;
  const dir = (side) => (!side ? "" : side > 0 ? "<span class=\"apos-dir up\">▲ Up</span>" : "<span class=\"apos-dir down\">▼ Down</span>");

  // the desk's own index price, when the desk shows live data for this index
  function liveSpot() {
    const d = window.deskApp && window.deskApp.ui && window.deskApp.ui.data;
    return d && d.mode === "live" && has(d.spot) ? Number(d.spot) : null;
  }

  // ---- one leg as a row: BUY/SELL, the contract, entry → now
  function legParts(g) {
    const sp = g.leg_spec || {};
    const m = /^[+-](\d+)\s+(\d+)(CE|PE)\s*(\S*)/.exec(String(g.leg || ""));
    return {
      buy: sp.side ? sp.side === "direct" : String(g.leg || "").startsWith("+"),
      strike: sp.strike !== undefined ? sp.strike : m && m[2],
      kind: sp.kind ? (sp.kind === "U" ? "CE" : "PE") : (m && m[3]) || "",
      exp: sp.expiry ? dayMon(sp.expiry) : m && m[4] ? dayMon("2000-" + m[4]) : "",
      qty: sp.qty !== undefined ? sp.qty : m && m[1],
    };
  }
  function legRow(g, buy, px, showIn) {
    const p = legParts(g);
    const b = buy === undefined ? p.buy : buy;
    return `<div class="apos-leg"><span class="apos-side ${b ? "buy" : "sell"}">${b ? "BUY" : "SELL"}</span>
      <span class="apos-contract">${num(p.strike)} ${esc(p.kind)}<span class="note"> · ${esc(p.exp)} · qty ${num(p.qty)}</span></span>
      <span class="apos-px">${showIn ? num(g.in, 2) + (has(px) ? ` → <b>${num(px, 2)}</b>` : "") : (has(px) ? num(px, 2) : "—")}</span></div>`;
  }

  // ---- where a trade stands between its stop and its target, in plain words
  function levels(r) {
    if (has(r.stop)) {
      // a stock's trade brings its own price; an index trade is read against the desk's
      const own = !!r.symbol, s = own ? (has(r.spot_now) ? Number(r.spot_now) : null) : liveSpot(), side = r.side || 0;
      const at = own ? r.symbol : ix(), gap = (v) => (own ? "₹" + num(Math.max(0, v), 2) : `${num(Math.max(0, v))}`), unit = own ? "" : " pts";
      const bar = meter(r.stop, r.target, s);
      if (s === null || !side) {
        return { bar, line: `Stop ${at} ${num(r.stop)}${r.moved ? " (trailed)" : ""} · target ${has(r.target) ? num(r.target) : "—"}` };
      }
      const toStop = side > 0 ? s - r.stop : r.stop - s;
      const toTgt = has(r.target) ? (side > 0 ? r.target - s : s - r.target) : null;
      return { bar, line: `<b>${gap(toStop)}</b>${unit} to stop${r.moved ? " (trailed)" : ""} · ${toTgt === null ? "no target"
        : `<b>${gap(toTgt)}</b>${unit} to target`}` };
    }
    if (has(r.pnl_stop)) {
      const m = has(r.mark) ? Number(r.mark) : 0;
      return { bar: meter(r.pnl_stop, r.pnl_target, r.mark),
        line: `<b>${rs(Math.max(0, m - r.pnl_stop))}</b> to stop · ${has(r.pnl_target) ? `<b>${rs(Math.max(0, r.pnl_target - m))}</b> to target` : "no target"}` };
    }
    return { bar: "", line: "" };
  }
  function meter(lo, hi, now) {
    if (!has(lo) || !has(hi) || Number(hi) === Number(lo)) return "";
    const f = has(now) ? Math.min(1, Math.max(0, (Number(now) - Number(lo)) / (Number(hi) - Number(lo)))) : null;
    return `<div class="apos-meter"><div class="apos-track">${f === null ? "" : `<span class="apos-mark" style="left:${(f * 100).toFixed(1)}%"></span>`}</div>
      <div class="apos-ends"><span class="neg">Stop</span><span class="pos">Target</span></div></div>`;
  }

  // ---- the profile books (algo_live)
  let liveSel = store(SEL_KEY);

  function lotSize() {
    const d = window.deskApp && window.deskApp.ui && window.deskApp.ui.data;
    return (d && d.settings && d.settings.unit_multiple) || 75;
  }
  function gatewayLegs(r) {
    const lot = lotSize();
    return (r.legs || []).filter((g) => g.leg_spec && g.leg_spec.expiry).map((g) => ({
      kind: g.leg_spec.kind, side: g.leg_spec.side, strike: Number(g.leg_spec.strike), expiry: g.leg_spec.expiry,
      units: Number(g.leg_spec.lots) || Math.max(1, Math.round(Number(g.leg_spec.qty || 0) / lot)),
      entry: has(g.now) ? Number(g.now) : Number(g.in),
    }));
  }

  function openCard(r, bookName) {
    const box = document.createElement("article");
    box.className = "apos";
    const lv = levels(r);
    box.innerHTML = `<div class="apos-top"><div class="apos-name"><b>${esc(r.name)}</b> ${dir(r.side)}
        <div class="note">${esc(kindOf(r))} · ${num(r.lots)} lot${r.lots === 1 ? "" : "s"}${nthOf(r) ? ` · ${nthOf(r).toLowerCase()}` : ""}</div></div>
      <div class="apos-pnl ${cls(r.mark)}">${signed(r.mark)}</div></div>
      ${lv.bar}${lv.line ? `<div class="apos-dist">${lv.line}</div>` : ""}
      ${window.deskAreas ? window.deskAreas.advice(r) : ""}${plain(r)}
      ${has(r.stale) ? `<div class="apos-when">No price since ${esc(when(r.stale))}: this P&amp;L is from then</div>` : ""}
      <div class="apos-when">Exits by itself · closes by ${esc(when(r.last_ts))}</div>
      <details class="apos-more"><summary>Details</summary>
        <div class="apos-legs">${(r.legs || []).map((g) => legRow(g, undefined, g.now, true)).join("")}</div>
        <div class="apos-facts">${fact("Opened", when(r.entry_ts))}${fact("Risk", rs(r.risk))}${fact("Margin", rs(r.margin))}${fact("Expected", has(r.pred) ? num(r.pred, 2) + "R" : "—")}${has(r.spot_in) ? fact(`${r.symbol || ix()} at entry`, num(r.spot_in, r.symbol ? 2 : 0)) : ""}</div>
        ${r.signal ? `<div class="note">Signal: ${esc(r.signal)}</div>` : ""}
      </details>`;
    if (r.symbol || window.DESK_GUEST) return box;       // the order gateway takes the desk's index options only
    const legs = gatewayLegs(r);
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "quiet apos-btn";
    btn.textContent = "Copy to order gateway";
    btn.disabled = !legs.length || !(window.deskTrade && window.deskTrade.openGateway);
    btn.title = "Opens the order gateway with these legs at today's prices. Nothing is sent until you choose Groww or the simulator there.";
    btn.addEventListener("click", () => window.deskTrade.openGateway({ legs, title: `${bookName}: ${r.name || "algo trade"}`, source: "algo" }));
    box.append(btn);
    return box;
  }

  // ---- the same trade taken again while the first one was open: one row, and a tap shows every entry
  const opened = new Set();      // the rows opened by hand stay open when new prices come in
  const nthOf = (r) => (r.nth > 1 ? `Repeat, entry ${num(r.nth)}` : r.again ? "First entry" : "");
  function groups(list) {
    const by = new Map();
    for (const r of list) {
      const k = r.same || `one ${r.id}`;
      if (by.has(k)) by.get(k).push(r); else by.set(k, [r]);
    }
    for (const g of by.values()) if (g.length > 1) for (const r of g) r.again = true;
    return [...by.values()];
  }
  const kindsOf = (g) => [...new Set(g.map(kindOf))].map(esc).join(", ");
  const sumOf = (g, k) => g.reduce((a, r) => a + (Number(r[k]) || 0), 0);
  const range = (g, k) => { const v = g.map((r) => Number(r[k]) || 0); return `Entries from <b>${signed(Math.min(...v))}</b> to <b>${signed(Math.max(...v))}</b>`; };
  function remember(el, key) {
    el.open = opened.has(key);
    el.addEventListener("toggle", (ev) => { if (ev.target === el) opened[el.open ? "add" : "delete"](key); });
  }
  function openGroup(g, bookName) {
    if (g.length === 1) return openCard(g[0], bookName);
    const r = g[0], total = sumOf(g, "mark"), lots = sumOf(g, "lots"), ts = g.map((x) => Number(x.entry_ts));
    const box = document.createElement("article");
    box.className = "apos apos-group";
    box.innerHTML = `<div class="apos-top"><div class="apos-name"><b>${esc(r.name)}</b> ${dir(r.side)} <span class="apos-n">${num(g.length)} entries</span>
        <div class="note">${kindsOf(g)} · expiry ${dayMon(r.expiry)} · ${num(lots)} lots in all</div></div>
      <div class="apos-pnl ${cls(total)}">${signed(total)}</div></div>
      <div class="apos-dist">${range(g, "mark")}</div>
      <div class="apos-when">First ${esc(when(Math.min(...ts)))} · last ${esc(when(Math.max(...ts)))} · each one exits by itself</div>
      <details class="apos-more"><summary>Show every entry</summary><div class="apos-grid"></div></details>`;
    const more = box.querySelector("details");
    more.lastElementChild.append(...g.map((x) => openCard(x, bookName)));
    remember(more, `open ${bookName} ${r.same}`);
    return box;
  }
  function closedGroups(el, list, where) {
    el.replaceChildren(...groups(list).map((g) => {
      const box = document.createElement(g.length > 1 ? "details" : "div");
      if (g.length === 1) { box.innerHTML = closedRow(g[0]); return box.firstElementChild; }
      const r = g[0], net = sumOf(g, "net"), won = g.filter((x) => x.net > 0).length;
      box.className = "aclosed-group";
      box.innerHTML = `<summary class="aclosed-row"><div class="aclosed-main"><b>${esc(r.name)}</b> ${dir(r.side)} <span class="apos-n">${num(g.length)} entries</span>
          <div class="note">${kindsOf(g)} · expiry ${dayMon(r.expiry)} · ${range(g, "net")}</div></div>
        <div class="aclosed-net"><b class="${cls(net)}">${signed(net)}</b><div class="note">${num(won)} of ${num(g.length)} won</div></div></summary>${g.map(closedRow).join("")}`;
      remember(box, `${where} ${r.same}`);
      return box;
    }));
  }
  // the book's result with and without the repeats. Reading only: the algo takes every one of them.
  function drawRepeats(x) {
    const el = byId("ab-repeats"), v = x.repeats;
    el.hidden = !v;
    if (!v) return;
    const all = {}, a = v.first, b = v.again;
    for (const k of ["trades", "closed", "won", "lots", "net", "open", "open_pnl"]) all[k] = a[k] + b[k];
    const row = (name, t) => `<tr><td class="left"><b>${name}</b><div class="note">${num(t.trades)} trade${t.trades === 1 ? "" : "s"}${t.open ? `, ${num(t.open)} open at <b class="${cls(t.open_pnl)}">${signed(t.open_pnl)}</b>` : ""}</div></td>
      <td class="${cls(t.net)}">${t.closed ? signed(t.net) : "—"}</td><td class="${cls(t.net)}">${t.lots ? signed(t.net / t.lots) : "—"}</td><td>${t.closed ? pct(100 * t.won / t.closed) : "—"}</td></tr>`;
    el.innerHTML = `<div class="sec-title">With and without repeats</div>
      <div class="table-wrap"><table class="num"><thead><tr><th class="left">Trades</th><th>Closed</th><th>A lot</th><th>Won</th></tr></thead>
        <tbody>${row("All", all)}${row("First entries", a)}${row("Repeats", b)}</tbody></table></div>
      <div class="note">A repeat is the same strategy on the same expiry, opened again while the first is still open. The algo takes them all.</div>`;
  }

  function closedRow(r) {
    const sub = [nthOf(r), kindOf(r), `${when(r.entry_ts)} → ${when(r.exit_ts)}`, EXIT[r.reason] || r.reason].filter(Boolean).map(esc).join(" · ");
    return `<div class="aclosed-row"><div class="aclosed-main"><b>${esc(r.name)}</b> ${dir(r.side)}<div class="note">${sub}</div>${plain(r)}</div>
      <div class="aclosed-net"><b class="${cls(r.net)}">${signed(r.net)}</b><div class="note">${has(r.r) ? num(r.r, 2) + "R" : ""}</div></div></div>`;
  }

  function drawLive(lv) {
    const st = byId("algo-live-state");
    if (!lv || lv.error) {
      st.textContent = "Error";
      byId("algo-live-msg").textContent = lv && lv.error ? lv.error : "Not available.";
      return;
    }
    const s = lv.status || {};
    st.textContent = ({ running: "Running", waiting: "Waiting", error: "Error", "no data": "No data" }[s.state] || s.state || "—");
    st.className = "status-pill " + (s.state === "running" ? "ok" : s.state === "error" ? "bad" : "");
    const missing = lv.models ? Object.keys(lv.models).filter((k) => !lv.models[k] && !(lv.missing || []).includes(k)) : [];
    // only what needs your attention: an error or a model file that did not load
    byId("algo-live-msg").textContent = [s.state === "error" || s.state === "no data" ? s.message : "",
      missing.length ? `Model not loaded: ${missing.join(", ")}` : ""].filter(Boolean).join(" · ");
    const nm = lv.no_model;
    byId("algo-no-model").hidden = !nm;
    byId("algo-no-model").innerHTML = nm ? `<div><b>${esc(nm.title)}</b><div>${esc(nm.text)}</div></div>` : "";
    const sims = lv.sims || [];
    if (!sims.length) { byId("ah-total").textContent = "—"; byId("ah-sub").textContent = "No book yet."; return; }
    if (!liveSel || !sims.some((x) => x.id === liveSel)) liveSel = sims[0].id;
    const dayOf = (x) => (Number(x.today) || 0) + (Number(x.open_pnl) || 0);

    byId("algo-live-tabs").innerHTML = sims.map((x) => `<button type="button" role="tab" data-sim="${esc(x.id)}"
      aria-selected="${x.id === liveSel}"><span>${esc(x.name)}</span><b class="${cls(dayOf(x))}">${signed(dayOf(x))}</b>${x.open ? `<i>${num(x.open)} open</i>` : ""}</button>`).join("");

    const x = sims.find((y) => y.id === liveSel);
    const openNow = x.positions || [];
    const closedToday = (x.closed || []).filter((r) => r.exit_ts && istDay(r.exit_ts) === today());
    const older = (x.closed || []).filter((r) => !(r.exit_ts && istDay(r.exit_ts) === today()));
    const won = closedToday.filter((r) => (r.net || 0) > 0).length;

    byId("ah-total").textContent = signed(dayOf(x));
    byId("ah-total").className = "ah-big " + cls(dayOf(x));
    byId("ah-sub").textContent = `${x.name} · closed ${signed(x.today)} · open ${openNow.length ? signed(x.open_pnl) : "nothing"}`;

    byId("ab-name").textContent = x.name;
    byId("ab-rules").textContent = x.rules || "";
    byId("ab-gap").hidden = !x.gap || !!nm;       // with no model at all the card above says it once
    byId("ab-gap").textContent = x.gap ? x.gap.text : "";
    byId("ab-report").href = "/algo-report?sim=" + encodeURIComponent(x.id);
    byId("algo-live-tiles").innerHTML = [
      stat("Total, closed", signed(x.net), cls(x.net)),
      stat("Won", pct(x.won)),
      stat("Worst fall", signed(x.dd), cls(x.dd)),
      ...(x.manager && x.manager.trades ? [stat("Managed trades", signed(x.manager.with), cls(x.manager.with)), stat("Same trades, no manager", signed(x.manager.without), cls(x.manager.without))] : []),
    ].join("");

    drawRepeats(x);
    byId("ab-open-n").textContent = openNow.length ? `· ${openNow.length}` : "";
    const basket = byId("algo-basket");
    basket.replaceChildren();
    if (!openNow.length) basket.innerHTML = "<div class=\"empty-line\">Nothing open.</div>";
    for (const g of groups(openNow)) basket.append(openGroup(g, x.name));

    const shut = byId("algo-live-closed"), old = byId("algo-live-older");
    if (closedToday.length) {
      closedGroups(shut, closedToday, `today ${x.id}`);
      shut.insertAdjacentHTML("beforeend", `<div class="note">${num(closedToday.length)} closed, ${num(won)} won</div>`);
    } else shut.innerHTML = "<div class=\"empty-line\">No trade closed today.</div>";
    byId("ab-older-fold").hidden = !older.length;
    closedGroups(old, older, `older ${x.id}`);
    if (x.trades > (x.closed || []).length) old.insertAdjacentHTML("beforeend", `<div class="note">The last ${num(x.closed.length)} closed trades. The full report has them all.</div>`);

    byId("algo-live-decisions").innerHTML = (x.decisions || []).length
      ? x.decisions.map((d) => `<li><b>${when(d.ts)}</b> ${esc(decided(d, x))}: ${esc(d.text)}</li>`).join("")
      : `<li class="note">${x.gap && x.gap.stuck ? esc(x.gap.text) : `No decision yet. No trade is a normal outcome.${x.gap ? " " + esc(x.gap.text) : ""}`}</li>`;
    drawOrders(x, openNow);

    byId("algo-live-summary").innerHTML = "<thead><tr><th class=\"left\">Book</th><th>Today</th><th>Total</th><th>Won</th><th>Worst fall</th></tr></thead><tbody>" +
      sims.map((y) => `<tr data-sim="${esc(y.id)}" class="${y.id === liveSel ? "sel" : ""}"><td class="left"><b>${esc(y.name)}</b>
        <div class="note">${num(y.trades)} trades${y.open ? ` · ${num(y.open)} open` : ""}${y.repeats ? ` · first entries ${signed(y.repeats.first.net)}` : ""}</div></td>
        <td class="${cls(dayOf(y))}">${signed(dayOf(y))}</td><td class="${cls(y.net)}">${signed(y.net)}</td><td>${pct(y.won)}</td>
        <td class="${cls(y.dd)}">${signed(y.dd)}</td></tr>`).join("") + "</tbody>";
  }

  function drawOrders(x, openNow) {
    const orders = [];
    const legLines = (r, out) => (r.legs || []).map((g) => ({ g, px: out ? g.now : g.in }));
    for (const r of openNow) orders.push({ ts: r.entry_ts, kind: "Entry", r, legs: legLines(r, false) });
    for (const r of x.closed || []) {
      orders.push({ ts: r.exit_ts, kind: "Exit", r, legs: legLines(r, true) });
      orders.push({ ts: r.entry_ts, kind: "Entry", r, legs: legLines(r, false) });
    }
    orders.sort((a, b) => Number(b.ts || 0) - Number(a.ts || 0));
    const rows = orders.slice(0, 40).map((o) => {
      // on exit the side flips: a bought leg is sold back
      const lines = o.legs.map(({ g, px }) => {
        const bought = legParts(g).buy;
        return legRow(g, o.kind === "Entry" ? bought : !bought, px, false);
      }).join("");
      return `<div class="aorder"><div class="aorder-head"><b>${when(o.ts)} · ${o.kind}</b> <span class="note">${esc(o.r.name || "")}${o.kind === "Exit" && o.r.reason ? " · " + esc(EXIT[o.r.reason] || o.r.reason) : ""}</span></div>${lines}</div>`;
    });
    byId("algo-orders").innerHTML = rows.length ? rows.join("") : "<div class=\"note\">No orders yet.</div>";
  }

  function pickLive(ev) {
    const el = ev.target.closest("[data-sim]");
    if (!el) return;
    liveSel = el.dataset.sim;
    store(SEL_KEY, liveSel);
    if (data) drawLive(data.live);
  }
  byId("algo-live-tabs").addEventListener("click", pickLive);
  byId("algo-live-summary").addEventListener("click", (ev) => { pickLive(ev); byId("ab-card").scrollIntoView({ behavior: "smooth", block: "start" }); });

  // ---- the older rule book (algo_auto)
  function drawStatus(d) {
    const s = d.status || {};
    byId("algo-state").textContent = !s.server ? "Server only" : !s.switched_on ? "Off" : ({ running: "Running", waiting: "Waiting",
      "no data": "No data", error: "Error", off: "Off" }[s.state] || s.state || "—");
    byId("algo-toggle").textContent = s.switched_on ? "Switch off" : "Switch on";
    const pre = d.preopen;
    byId("algo-msg").textContent = !s.server ? "Runs only on the desk server; this copy shows the stored trades."
      : [s.state === "error" ? s.message : "", pre && !pre.ok ? `Pre-open check: ${(pre.problems || []).join("; ")}` : ""].filter(Boolean).join(" · ");
    const b = d.book || {}, pb = d.playbook || {};
    byId("algo-tiles").innerHTML = [
      stat("Today", signed(b.today_net), cls(b.today_net)),
      stat("Equity", rs(b.equity)),
      stat("Trades used", `${num((b.intraday_used || 0) + (b.btst_used || 0))} / ${num((b.intraday_max || 0) + (b.btst_max || 0))}`),
      stat("Rules passed", `${num(pb.passed)} of ${num(pb.sources)}`),
    ].join("");
  }

  function drawOpen(rows) {
    const el = byId("algo-open");
    if (!rows.length) { el.innerHTML = "<div class=\"empty-line\">Nothing open.</div>"; return; }
    el.innerHTML = rows.map((r) => {
      const buy = r.trade === "buy";
      const up = (r.kind === "CE") === buy;
      return `<article class="apos"><div class="apos-top"><div class="apos-name"><b>${esc(r.source)}</b> ${dir(up ? 1 : -1)}
          <div class="note">${r.shadow ? "Shadow, 1 lot" : "Book"} · ${buy ? "Buy" : "Sell"} ${num(r.strike)} ${esc(r.kind)} ${dayMon(r.expiry)}</div></div>
        <div class="apos-pnl ${cls(r.open_pnl)}">${signed(r.open_pnl)}</div></div>
        <div class="apos-dist">Stop ${ix()} ${num(r.stop)}${r.moved ? " (trailed)" : ""} · target ${r.target ? num(r.target) : "—"}</div>
        <div class="apos-when">Exits by itself · closes by ${esc(when(r.last_ts))}</div></article>`;
    }).join("");
  }

  function drawClosed(rows) {
    byId("algo-closed").innerHTML = rows.length ? rows.map((r) => `<div class="aclosed-row"><div class="aclosed-main"><b>${esc(r.source)}</b>
        <div class="note">${r.shadow ? "Shadow" : "Book"} · ${r.trade === "buy" ? "Buy" : "Sell"} ${num(r.strike)} ${esc(r.kind)} · ${esc(when(r.exit_ts))} · ${esc(r.reason || "")}</div></div>
      <div class="aclosed-net"><b class="${cls(r.net)}">${signed(r.net)}</b><div class="note">${has(r.r) ? num(r.r, 2) + "R" : ""}</div></div></div>`).join("")
      : "<div class=\"empty-line\">None yet.</div>";
  }

  function drawDecisions(list, rules) {
    byId("algo-decisions").innerHTML = !list.length && rules === 0 ? "<li class=\"note\">This index has no rules in the older rule book, so it raises no signals.</li>" : list.length ? list.map((x) => `<li><b>${esc(x.time)}</b> ${esc(x.source)}${x.side ? " " + esc(x.side) : ""}:
      ${esc(x.outcome)}</li>`).join("") : "<li class=\"note\">No signal yet today. No trade is a normal outcome.</li>";
  }

  const st2 = (s, key, d) => (s && has(s[key]) ? num(s[key], d) : "—");
  function drawBoard(rows) {
    const el = byId("algo-board");
    if (!rows.length) { el.innerHTML = "<tr><td class=\"left note\">No playbook on this desk yet.</td></tr>"; return; }
    el.innerHTML = "<thead><tr><th class=\"left\">Rule</th><th>Backtest net</th><th>Win %</th><th>Shadow net</th></tr></thead><tbody>" +
      rows.map((r) => {
        const b = r.backtest || {}, sh = r.shadow || {};
        const gate = r.passed ? "<span class=\"algo-pass\">passed</span>"
          : `<span class="algo-fail" title="${esc((r.reasons || []).join("; "))}">not passed</span>`;
        return `<tr><td class="left" title="${esc(r.description)}"><b>${esc(r.source)}</b> ${gate}
            <div class="note">${esc(r.variant || "")} · ${st2(b, "trades")} trades · PF ${st2(b, "profit_factor", 2)}</div></td>
          <td class="${cls(b.net)}">${signed(b.net)}</td><td>${has(b.win_rate) ? num(100 * b.win_rate, 0) : "—"}</td>
          <td class="${cls(sh.net)}">${sh.trades ? signed(sh.net) + `<div class="note">${num(sh.trades)} trades</div>` : "—"}</td></tr>`;
      }).join("") + "</tbody>";
  }

  const KEY_NAMES = { short_straddle: "Short straddle", short_strangle: "Short strangle", iron_condor: "Iron condor",
    iron_butterfly: "Iron butterfly", bull_put_spread: "Bull put spread", bear_call_spread: "Bear call spread" };
  const keyName = (k) => KEY_NAMES[k] || k;

  function drawCredit(c) {
    const board = byId("algo-credit-board"), recent = byId("algo-credit-recent"), days = byId("algo-credit-days");
    if (!c || c.error) {
      board.innerHTML = `<tr><td class="left note">${esc(c && c.error ? "Not available: " + c.error : "Not available.")}</td></tr>`;
      recent.innerHTML = ""; days.innerHTML = ""; return;
    }
    board.innerHTML = "<thead><tr><th class=\"left\">Choice</th><th>Closed</th><th>Won</th><th>Net</th><th>Open P&amp;L</th></tr></thead><tbody>" +
      (c.table || []).map((r) => `<tr><td class="left">${esc(keyName(r.name))}</td><td>${num(r.closed)}</td><td>${num(r.wins)}</td>
        <td class="${cls(r.net)}">${signed(r.net)}</td><td class="${cls(r.open_gd)}">${r.open ? signed(r.open_gd) : "—"}</td></tr>`).join("") + "</tbody>";
    const rec = (c.recent || []).slice().reverse();
    recent.innerHTML = rec.length ? "<thead><tr><th class=\"left\">Opened</th><th class=\"left\">Trade</th><th class=\"left\">Status</th><th>P&amp;L</th></tr></thead><tbody>" + rec.map((r) => {
      const pnl = r.status === "closed" ? r.pnl : r.last_gd;
      return `<tr><td class="left">${dayMon(r.day)}</td><td class="left">${esc(keyName(r.key))}${r.pick ? " <b>(pick)</b>" : ""}</td>
        <td class="left">${r.status === "closed" ? esc(r.reason) : "open"}</td><td class="${cls(pnl)}">${has(pnl) ? signed(pnl) : "—"}</td></tr>`;
    }).join("") + "</tbody>" : "<tr><td class=\"left note\">No credit shadows yet.</td></tr>";
    days.innerHTML = (c.days || []).slice().reverse().slice(0, 10).map((d) => `<li><b>${dayMon(d.day)}</b> ${esc(d.note)}</li>`).join("");
  }

  const LIMIT_LABELS = {
    capital: ["Capital (₹)", 1], risk_per_trade: ["Risk per trade (% of capital)", 100],
    max_daily_loss: ["Daily loss limit (%)", 100], max_weekly_loss: ["Weekly loss limit (%)", 100],
    pause_drawdown: ["Pause after a fall from the peak (%)", 100],
    max_intraday_trades: ["Trades a day, intraday and multi-day together", 1],
    max_btst_trades: ["BTST trades a day (on top)", 1], max_multiday_open: ["Multi-day positions open at once", 1],
    max_intraday_open: ["Intraday positions open at once", 1], max_btst_open: ["BTST positions open at once", 1],
    min_reward_risk: ["Minimum reward : risk", 1],
    risk_per_trade_overnight: ["Risk per BTST or multi-day trade (%)", 100],
    max_premium_share: ["Premium of one trade, at most (%)", 100],
    max_margin_share: ["Margin of one trade, at most (%)", 100],
    max_total_margin_share: ["Margin of all open trades, at most (%)", 100], max_lots: ["Lots, at most", 1],
    event_before_minutes: ["No new trade before an event (min)", 1],
    event_after_minutes: ["... and after it (min)", 1],
    event_min_importance: ["Events counted: 3 = high only, 2 = medium too", 1],
  };

  function drawLimits(d) {
    const lim = (d.settings || {}).limits || {};
    byId("algo-limits-note").textContent = (d.settings || {}).limits_approved ? "You approved these limits."
      : "Not approved yet: the rule book runs on paper with them meanwhile.";
    byId("algo-limits").innerHTML = Object.keys(LIMIT_LABELS).map((k) => {
      const [label, scale] = LIMIT_LABELS[k];
      const v = lim[k] === undefined ? "" : Math.round(lim[k] * scale * 1000) / 1000;
      return `<label class="inp"><span>${esc(label)}</span><input type="number" step="any" min="0" data-k="${k}"
        data-scale="${scale}" value="${esc(v)}"></label>`;
    }).join("");
    byId("algo-limits-approve").textContent = (d.settings || {}).limits_approved ? "Withdraw approval" : "Approve these limits";
  }

  function draw(d) {
    data = d;
    drawLive(d.live);
    drawStatus(d); drawOpen(d.open || []); drawClosed(d.closed || []); drawDecisions(d.decisions || [], (d.playbook || {}).sources);
    drawBoard(d.scoreboard || []); drawCredit(d.credit); drawLimits(d);
  }

  async function load() {
    if (busy) return;
    busy = true;
    try { const d = await call("GET"); if (d) draw(d); }
    catch (e) { byId("algo-live-state").textContent = "Error"; byId("algo-live-msg").textContent = String(e.message || e); }
    finally { busy = false; }
  }

  async function act(body, msgId) {
    try { const d = await call("POST", body); if (d) draw(d); if (msgId) byId(msgId).textContent = "Saved."; }
    catch (e) { byId(msgId || "algo-msg").textContent = String(e.message || e); }
  }

  byId("algo-toggle").addEventListener("click", () => act({ action: "enable", on: !(data && data.status && data.status.switched_on) }));
  byId("algo-limits-save").addEventListener("click", () => {
    const limits = {};
    byId("algo-limits").querySelectorAll("input[data-k]").forEach((inp) => {
      if (inp.value === "") return;
      limits[inp.dataset.k] = Number(inp.value) / Number(inp.dataset.scale);
    });
    act({ action: "limits", limits }, "algo-limits-msg");
  });
  byId("algo-limits-approve").addEventListener("click", () =>
    act({ action: "approve", on: !(data && data.settings && data.settings.limits_approved) }, "algo-limits-msg"));

  function onPage() { return app.dataset.current === "algo" && !document.hidden; }
  function schedule() {
    clearTimeout(timer);
    timer = setTimeout(async () => { if (onPage()) await load(); schedule(); }, 30000);
  }
  new MutationObserver(() => { if (onPage()) { load(); schedule(); } })
    .observe(app, { attributes: true, attributeFilter: ["data-current"] });
  document.addEventListener("visibilitychange", () => { if (onPage()) load(); });
  if (onPage()) { load(); schedule(); }
  window.deskAlgo = { redraw() { if (data) drawLive(data.live); } };   // areas.js: the trade manager's advice came in
  window.deskAlgoDraw = draw;   // for page checks with saved data

  // the Stock algo page draws its trades the same way
  window.deskAlgoCards = { openCard, closedRow, stat, when, istDay, today, PIECE, EXIT, esc, has, num, rs, signed, cls, pct };
})();
