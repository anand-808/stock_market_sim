"use strict";

// Algo page: the paper trader's status, open and closed trades, today's decisions, the scoreboard and the
// risk limits. Data: GET/POST /data/algo (optionselling/algo_auto.py). Paper only: nothing reaches a broker.
(function () {
  const byId = (id) => document.getElementById(id);
  const root = byId("algo-tiles");
  if (!root) return;
  const app = byId("app");
  let data = null, timer = null, busy = false;

  const esc = (v) => String(v === null || v === undefined ? "" : v).replace(/[&<>"']/g,
    (ch) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[ch]));
  const num = (v, d = 0) => (v === null || v === undefined || Number.isNaN(Number(v)) ? "—"
    : Number(v).toLocaleString("en-IN", { minimumFractionDigits: d, maximumFractionDigits: d }));
  const rs = (v) => (v === null || v === undefined ? "—" : (v < 0 ? "−₹" : "₹") + num(Math.abs(v)));
  const signed = (v) => (v === null || v === undefined ? "—" : (v > 0 ? "+" : v < 0 ? "−" : "") + "₹" + num(Math.abs(v)));
  const cls = (v) => (v > 0 ? "pos" : v < 0 ? "neg" : "");
  const hhmm = (epoch) => {
    if (!epoch) return "—";
    const d = new Date((Number(epoch) + 19800) * 1000);
    return d.toISOString().slice(5, 16).replace("T", " ");
  };
  const contract = (r) => `${num(r.strike)} ${esc(r.kind)} ${esc(String(r.expiry || "").slice(5))}`;

  async function call(method, body) {
    const opts = { method, cache: "no-store" };
    if (body) { opts.headers = { "Content-Type": "application/json" }; opts.body = JSON.stringify(body); }
    const res = await fetch("/data/algo", opts);
    const out = await res.json();
    if (res.status === 401 && out.login) { window.location.href = "/login"; return null; }
    if (!res.ok || out.error) throw new Error(out.error || res.statusText);
    return out;
  }

  function tile(k, v, extra) {
    return `<div class="algo-tile"><div class="k">${esc(k)}</div><div class="v ${extra || ""}">${v}</div></div>`;
  }

  function drawStatus(d) {
    const s = d.status || {};
    const pill = byId("algo-state");
    const label = !s.server ? "Server only" : !s.switched_on ? "Off" : ({ running: "Running", waiting: "Waiting",
      "no data": "No data", error: "Error", off: "Off" }[s.state] || s.state || "—");
    pill.textContent = label;
    byId("algo-toggle").textContent = s.switched_on ? "Switch off" : "Switch on";
    byId("algo-msg").textContent = !s.server
      ? "Runs only on the desk server (its background beat). This copy shows the stored trades."
      : [s.message, s.last_bar ? `last bar ${String(s.last_bar).slice(11, 16)}` : "", s.bars ? `bars: ${s.bars}` : "",
        s.at ? `checked ${String(s.at).slice(11, 19)}` : ""].filter(Boolean).join(" · ");
    const pre = d.preopen;
    if (pre && s.server) {
      byId("algo-msg").textContent += (byId("algo-msg").textContent ? " · " : "") + (pre.ok
        ? `pre-open check ${String(pre.at).slice(11, 16)}: all well`
        : `pre-open check ${String(pre.at).slice(11, 16)}: ${(pre.problems || []).join("; ")}`);
    }
    const b = d.book || {}, t = d.today || {}, pb = d.playbook || {};
    root.innerHTML = [
      tile("Book equity", rs(b.equity)),
      tile("Book today", signed(b.today_net), cls(b.today_net)),
      tile("Daily loss limit", rs(b.daily_limit)),
      tile("Intraday trades", `${num(b.intraday_used)} / ${num(b.intraday_max)}`),
      tile("BTST / swing", `${num(b.btst_used)} / ${num(b.btst_max)}`),
      tile("Shadow today", signed((t.shadow || {}).net), cls((t.shadow || {}).net)),
      tile("Rules passed", `${num(pb.passed)} of ${num(pb.sources)}`),
    ].join("");
  }

  function drawOpen(rows) {
    const el = byId("algo-open");
    if (!rows.length) { el.innerHTML = "<div class=\"note\">No open trades.</div>"; return; }
    el.innerHTML = rows.map((r) => {
      const buy = r.trade === "buy";
      const up = (r.kind === "CE") === buy;
      return `<article class="apos"><div class="apos-top"><div class="apos-name"><b>${esc(r.source)}</b> ${sideChip(up ? 1 : -1)}
          <div class="note">${r.shadow ? "shadow (1 lot, not counted)" : "book (counts against your limits)"}</div></div>
        <div class="apos-pnl ${cls(r.open_pnl)}">${signed(r.open_pnl)}<div class="note">open P&amp;L</div></div></div>
        <div class="apos-legs"><div class="apos-leg"><span class="apos-side ${buy ? "buy" : "sell"}">${buy ? "BUY" : "SELL"}</span>
          <span class="apos-contract">${num(r.strike)} ${esc(r.kind)}<span class="note"> · ${dayMon(r.expiry)} · qty ${num(r.qty)}</span></span>
          <span class="apos-px">${num(r.prem_in, 2)} → <b>${num(r.mark, 2)}</b></span></div></div>
        <div class="apos-facts">${fact(`Stop (${IXL})`, num(r.stop) + (r.moved ? " (trailed)" : ""))}${fact("Target", r.target ? num(r.target) : "—")}${fact("Closes by", when(r.last_ts))}</div>
      </article>`;
    }).join("");
  }

  function drawClosed(rows) {
    const el = byId("algo-closed");
    if (!rows.length) { el.innerHTML = "<tr><td class=\"left note\">None yet.</td></tr>"; return; }
    el.innerHTML = "<tr><th class=\"left\">Closed</th><th class=\"left\">Rule</th><th class=\"left\">In</th>" +
      "<th class=\"left\">Option</th><th>Qty</th><th>Entry</th><th>Exit</th><th class=\"left\">Why</th><th>Costs</th>" +
      "<th>Net</th><th>R</th></tr>" +
      rows.map((r) => `<tr><td class="left">${hhmm(r.exit_ts)}</td><td class="left">${esc(r.source)}</td>
        <td class="left">${r.shadow ? "shadow" : "<b>book</b>"}</td><td class="left">${r.trade === "buy" ? "Buy" : "Sell"} ${contract(r)}</td>
        <td>${num(r.qty)}</td><td>${num(r.prem_in, 2)}</td><td>${num(r.prem_out, 2)}</td><td class="left">${esc(r.reason)}</td>
        <td>${rs(r.costs)}</td><td class="${cls(r.net)}">${signed(r.net)}</td><td>${num(r.r, 2)}</td></tr>`).join("");
  }

  function drawDecisions(list) {
    const el = byId("algo-decisions");
    el.innerHTML = list.length ? list.map((x) => `<li><b>${esc(x.time)}</b> ${esc(x.source)}${x.side ? " " + esc(x.side) : ""}:
      ${esc(x.outcome)}</li>`).join("") : "<li class=\"note\">No signal yet today. No trade is a normal outcome.</li>";
  }

  function stat(s, key, d) { return s && s[key] !== undefined && s[key] !== null ? num(s[key], d) : "—"; }

  function drawBoard(rows) {
    const el = byId("algo-board");
    if (!rows.length) { el.innerHTML = "<tr><td class=\"left note\">No playbook on this desk yet.</td></tr>"; return; }
    el.innerHTML = "<tr><th class=\"left\">Rule</th><th class=\"left\">Gate</th><th class=\"left\">Tested exits</th>" +
      "<th>Trades</th><th>Win %</th><th>PF</th><th>Avg R</th><th>Net</th><th>Real-price net</th>" +
      "<th>Shadow trades</th><th>Shadow net</th><th>Shadow avg R</th></tr>" +
      rows.map((r) => {
        const b = r.backtest || {}, rec = r.recorded || {}, sh = r.shadow || {};
        const gate = r.passed ? "<span class=\"algo-pass\">passed</span>"
          : `<span class="algo-fail" title="${esc((r.reasons || []).join("; "))}">not passed</span>`;
        return `<tr><td class="left" title="${esc(r.description)}">${esc(r.source)}</td><td class="left">${gate}</td>
          <td class="left">${esc(r.variant)}</td><td>${stat(b, "trades")}</td>
          <td>${b.win_rate !== undefined && b.win_rate !== null ? num(100 * b.win_rate, 0) : "—"}</td>
          <td>${stat(b, "profit_factor", 2)}</td><td>${stat(b, "avg_r", 2)}</td><td class="${cls(b.net)}">${signed(b.net)}</td>
          <td class="${cls(rec.net)}">${rec.trades ? signed(rec.net) + " (" + num(rec.trades) + ")" : "—"}</td>
          <td>${num(sh.trades)}</td><td class="${cls(sh.net)}">${sh.trades ? signed(sh.net) : "—"}</td>
          <td>${sh.trades ? stat(sh, "avg_r", 2) : "—"}</td></tr>`;
      }).join("");
  }

  const KEY_NAMES = { short_straddle: "Short straddle", short_strangle: "Short strangle", iron_condor: "Iron condor",
    iron_butterfly: "Iron butterfly", bull_put_spread: "Bull put spread", bear_call_spread: "Bear call spread" };
  const keyName = (k) => KEY_NAMES[k] || k;

  function drawCredit(c) {
    const board = byId("algo-credit-board"), recent = byId("algo-credit-recent"), days = byId("algo-credit-days");
    if (!board) return;
    if (!c || c.error) {
      board.innerHTML = `<tr><td class="left note">${esc(c && c.error ? "Not available: " + c.error : "Not available.")}</td></tr>`;
      recent.innerHTML = ""; days.innerHTML = ""; return;
    }
    const rows = c.table || [];
    board.innerHTML = "<tr><th class=\"left\">Choice</th><th>Closed</th><th>Won</th><th>Net</th><th>Avg % of capital</th>" +
      "<th>Open</th><th>Open P&amp;L</th></tr>" + rows.map((r) => `<tr><td class="left">${esc(keyName(r.name))}</td>
        <td>${num(r.closed)}</td><td>${num(r.wins)}</td><td class="${cls(r.net)}">${signed(r.net)}</td>
        <td>${r.avg_return_pct === null || r.avg_return_pct === undefined ? "—" : num(r.avg_return_pct, 2)}</td>
        <td>${num(r.open)}</td><td class="${cls(r.open_gd)}">${r.open ? signed(r.open_gd) : "—"}</td></tr>`).join("");
    const rec = (c.recent || []).slice().reverse();
    recent.innerHTML = rec.length ? "<tr><th class=\"left\">Opened</th><th class=\"left\">Trade</th><th>Expected</th>" +
      "<th class=\"left\">Expiry</th><th class=\"left\">Status</th><th>P&amp;L</th></tr>" + rec.map((r) => {
        const pnl = r.status === "closed" ? r.pnl : r.last_gd;
        return `<tr><td class="left">${esc(String(r.day).slice(5))}</td>
          <td class="left">${esc(keyName(r.key))}${r.pick ? " <b>(pick)</b>" : ""}</td>
          <td>${r.expected === null || r.expected === undefined ? "—" : num(100 * r.expected, 2) + "%"}</td>
          <td class="left">${esc(String(r.expiry).slice(5))}</td>
          <td class="left">${r.status === "closed" ? esc(r.reason) : "open"}</td>
          <td class="${cls(pnl)}">${pnl === null || pnl === undefined ? "—" : signed(pnl)}</td></tr>`;
      }).join("") : "<tr><td class=\"left note\">No credit shadows yet: the first comes after a close with NSE's chain stored.</td></tr>";
    days.innerHTML = (c.days || []).slice().reverse().map((d) => `<li><b>${esc(String(d.day).slice(5))}</b> ${esc(d.note)}</li>`).join("");
  }

  const LIMIT_LABELS = {
    capital: ["Capital (₹)", 1], risk_per_trade: ["Risk per trade (% of capital)", 100],
    max_daily_loss: ["Daily loss limit (%)", 100], max_weekly_loss: ["Weekly loss limit (%)", 100],
    pause_drawdown: ["Pause after a fall from the peak (%)", 100],
    max_intraday_trades: ["Trades a day, intraday and multi-day together", 1],
    max_btst_trades: ["BTST trades a day (on top)", 1], max_multiday_open: ["Multi-day positions open at once", 1],
    max_intraday_open: ["Intraday positions open at once", 1], max_btst_open: ["BTST positions open at once", 1],
    min_reward_risk: ["Minimum reward : risk (every trade)", 1],
    risk_per_trade_overnight: ["Risk per BTST or multi-day trade (% of capital)", 100],
    max_premium_share: ["Premium of one trade, at most (% of capital)", 100],
    max_margin_share: ["Margin of one trade, at most (% of capital)", 100],
    max_total_margin_share: ["Margin of all open trades, at most (% of capital)", 100], max_lots: ["Lots, at most", 1],
    event_before_minutes: ["No new trade before an event (minutes)", 1],
    event_after_minutes: ["... and after it (minutes)", 1],
    event_min_importance: ["Events counted: 3 = high only, 2 = medium too", 1],
  };

  function drawLimits(d) {
    const lim = (d.settings || {}).limits || {};
    byId("algo-limits-note").textContent = (d.limits_note || "") + ((d.settings || {}).limits_approved
      ? " You approved these limits." : " Not approved yet: the book runs on paper with them meanwhile.");
    byId("algo-limits").innerHTML = Object.keys(LIMIT_LABELS).map((k) => {
      const [label, scale] = LIMIT_LABELS[k];
      const v = lim[k] === undefined ? "" : Math.round(lim[k] * scale * 1000) / 1000;
      return `<label class="inp"><span>${esc(label)}</span><input type="number" step="any" min="0" data-k="${k}"
        data-scale="${scale}" value="${esc(v)}"></label>`;
    }).join("");
    byId("algo-limits-approve").textContent = (d.settings || {}).limits_approved ? "Withdraw approval" : "Approve these limits";
  }

  // ---- profile simulators (algo_live): one paper book per profile, Profile 5 split in five
  let liveSel = null;
  const PIECE = { intraday: "Intraday model", btst: "BTST model", multiday: "Multi-day model" };
  const pct = (v) => (v === null || v === undefined ? "—" : num(v, 1) + "%");

  // ---- open trades as cards: one column on a phone, a grid on a wide screen
  const istDay = (epoch) => new Date((Number(epoch) + 19800) * 1000).toISOString().slice(0, 10);
  const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
  // "10:15" today, "18 Dec 10:15" another day (India time)
  const when = (epoch) => {
    if (!epoch) return "—";
    const iso = new Date((Number(epoch) + 19800) * 1000).toISOString();
    const t = iso.slice(11, 16);
    if (istDay(epoch) === istDay(Date.now() / 1000)) return t;
    return `${Number(iso.slice(8, 10))} ${MONTHS[Number(iso.slice(5, 7)) - 1]} ${t}`;
  };
  const dayMon = (iso) => {
    const m = /^(\d{4})-(\d{2})-(\d{2})/.exec(String(iso || ""));
    return m ? `${Number(m[3])} ${MONTHS[Number(m[2]) - 1]}` : esc(iso || "");
  };
  // the desk's own index price, when the desk shows live Nifty data
  function liveSpot() {
    const d = window.deskApp && window.deskApp.ui && window.deskApp.ui.data;
    const nifty = !window.DESK || !window.DESK.isNifty || window.DESK.isNifty();
    return d && d.mode === "live" && nifty && Number.isFinite(Number(d.spot)) ? Number(d.spot) : null;
  }
  function sideChip(side) {
    if (!side) return "";
    return side > 0 ? "<span class=\"apos-dir up\">▲ Up</span>" : "<span class=\"apos-dir down\">▼ Down</span>";
  }
  // one row per leg: BUY/SELL, the contract, entry → now
  function legRows(legs, nowKey) {
    return (legs || []).map((g) => {
      const sp = g.leg_spec || {};
      const buy = sp.side ? sp.side === "direct" : String(g.leg || "").startsWith("+");
      const m = /^[+-](\d+)\s+(\d+)(CE|PE)\s*(\S*)/.exec(String(g.leg || ""));
      const strike = sp.strike !== undefined ? sp.strike : m && m[2];
      const kind = sp.kind ? (sp.kind === "U" ? "CE" : "PE") : m && m[3];
      const exp = sp.expiry ? dayMon(sp.expiry) : m && m[4] ? dayMon("2000-" + m[4]) : "";
      const qty = sp.qty !== undefined ? sp.qty : m && m[1];
      const px = g[nowKey];
      const moved = px !== null && px !== undefined;
      return `<div class="apos-leg"><span class="apos-side ${buy ? "buy" : "sell"}">${buy ? "BUY" : "SELL"}</span>
        <span class="apos-contract">${num(strike)} ${esc(kind || "")}<span class="note"> · ${esc(exp)} · qty ${num(qty)}</span></span>
        <span class="apos-px">${num(g.in, 2)}${moved ? ` → <b>${num(px, 2)}</b>` : ""}</span></div>`;
    }).join("");
  }
  // "+75 24700PE 12-26" -> "24,700 PE · 26 Dec · qty 75"
  function legLabel(text) {
    const m = /^[+-](\d+)\s+(\d+)(CE|PE)\s*(\S*)/.exec(String(text || ""));
    if (!m) return esc(String(text || "").replace(/^[+-]/, ""));
    return `${num(m[2])} ${m[3]}<span class="note"> · ${m[4] ? dayMon("2000-" + m[4]) : ""} · qty ${num(m[1])}</span>`;
  }
  // a bar from the stop to the target with a marker where the trade stands now
  function meter(lo, hi, now, loLabel, hiLabel, nowLabel) {
    const ok = [lo, hi].every((v) => v !== null && v !== undefined && Number.isFinite(Number(v))) && Number(hi) !== Number(lo);
    if (!ok) return "";
    const has = now !== null && now !== undefined && Number.isFinite(Number(now));
    const f = has ? Math.min(1, Math.max(0, (Number(now) - Number(lo)) / (Number(hi) - Number(lo)))) : null;
    return `<div class="apos-meter"><div class="apos-track">${has ? `<span class="apos-mark" style="left:${(f * 100).toFixed(1)}%"></span>` : ""}</div>
      <div class="apos-ends"><span class="neg">Stop ${loLabel}</span>${has ? `<span>Now ${nowLabel}</span>` : ""}<span class="pos">Target ${hiLabel}</span></div></div>`;
  }
  function posMeter(r) {
    if (r.stop !== null && r.stop !== undefined) {
      const s = liveSpot();
      return meter(r.stop, r.target, s, `${IXL} ${num(r.stop)}`, r.target ? num(r.target) : "—", s === null ? "" : num(s))
        + `<div class="note">${s === null ? `${IXL} was ${num(r.spot_in)} at entry. ` : ""}Exits when ${IXL} reaches the stop or the target${r.trail ? "; the stop trails as it moves your way" : ""}.</div>`;
    }
    return meter(r.pnl_stop, r.pnl_target, r.mark, signed(r.pnl_stop), signed(r.pnl_target), signed(r.mark))
      + `<div class="note">Exits when the trade's P&amp;L reaches the stop or the target${r.trail ? "; the stop trails as profit grows" : ""}.</div>`;
  }
  const fact = (k, v) => `<div><span class="k">${esc(k)}</span><span class="v">${v}</span></div>`;

  function drawLive(lv) {
    const st = byId("algo-live-state");
    if (!st) return;
    if (!lv || lv.error) {
      st.textContent = "Error";
      byId("algo-live-msg").textContent = lv && lv.error ? lv.error : "Not available.";
      return;
    }
    const s = lv.status || {};
    st.textContent = ({ running: "Running", waiting: "Waiting", error: "Error", "no data": "No data" }[s.state] || s.state || "—");
    const models = lv.models ? Object.keys(lv.models).filter((k) => !lv.models[k]) : [];
    byId("algo-live-msg").textContent = [s.message, s.at ? `checked ${String(s.at).slice(11, 19)}` : "",
      models.length ? `model not loaded: ${models.join(", ")}` : ""].filter(Boolean).join(" · ");
    const sims = lv.sims || [];
    if (!sims.length) return;
    if (!liveSel || !sims.some((x) => x.id === liveSel)) liveSel = sims[0].id;
    byId("algo-live-summary").innerHTML = "<tr><th class=\"left\">Book</th><th>Trades</th><th>Won</th><th>Net</th>" +
      "<th>Today</th><th>Open</th><th>Open P&amp;L</th><th>Worst fall</th><th class=\"left\">Report</th></tr>" + sims.map((x) => `<tr data-sim="${esc(x.id)}"
        class="${x.id === liveSel ? "sel" : ""}"><td class="left"><a href="/algo-report?sim=${encodeURIComponent(x.id)}"><b>${esc(x.name)}</b></a></td><td>${num(x.trades)}</td>
        <td>${pct(x.won)}</td><td class="${cls(x.net)}">${signed(x.net)}</td><td class="${cls(x.today)}">${signed(x.today)}</td>
        <td>${num(x.open)}</td><td class="${cls(x.open_pnl)}">${x.open ? signed(x.open_pnl) : "—"}</td>
        <td class="${cls(x.dd)}">${signed(x.dd)}</td><td class="left"><a href="/algo-report?sim=${encodeURIComponent(x.id)}">Full report →</a></td></tr>`).join("");
    byId("algo-live-tabs").innerHTML = sims.map((x) => `<button type="button" role="tab" data-sim="${esc(x.id)}"
      aria-selected="${x.id === liveSel}">${esc(x.name)}</button>`).join("");
    const x = sims.find((y) => y.id === liveSel);
    byId("algo-live-rules").innerHTML = `Rules: ${esc(x.rules)} · <a href="/algo-report?sim=${encodeURIComponent(x.id)}"><b>Open ${esc(x.name)}'s full report</b></a> (calendar, every trade's details, decisions by day)`;
    byId("algo-live-tiles").innerHTML = [
      tile("Capital", rs(x.capital)), tile("Net (closed)", signed(x.net), cls(x.net)),
      tile("Today", signed(x.today), cls(x.today)), tile("Open P&L", signed(x.open_pnl), cls(x.open_pnl)),
      tile("Trades closed", num(x.trades)), tile("Won", pct(x.won)), tile("Worst fall", signed(x.dd), cls(x.dd)),
    ].join("");
    const dec = byId("algo-live-decisions");
    dec.innerHTML = x.decisions.length ? x.decisions.map((d) => `<li><b>${when(d.ts)}</b> ${esc(PIECE[d.piece] || d.piece)}:
      ${esc(d.text)}</li>`).join("") : "<li class=\"note\">No decision yet. No trade is a normal outcome.</li>";
    const cl = byId("algo-live-closed");
    cl.innerHTML = x.closed.length ? x.closed.map((r) => `<div class="aclosed-row">
        <div class="aclosed-main"><b>${esc(r.name)}</b> ${sideChip(r.side)}<div class="note">${esc(PIECE[r.piece] || r.piece)} · ${esc(r.signal)}
          · ${when(r.entry_ts)} → ${when(r.exit_ts)}</div><div class="note">${esc(r.reason || "")}</div></div>
        <div class="aclosed-net"><b class="${cls(r.net)}">${signed(r.net)}</b><div class="note">${r.r === null || r.r === undefined ? "" : num(r.r, 2) + "R"}</div></div>
      </div>`).join("") : "<div class=\"note\">None yet.</div>";
    drawPanel(x);
  }

  // ---- the selected book's live panel, like the simulator's: today at a glance, its basket and its orders
  function lotSize() {
    const d = window.deskApp && window.deskApp.ui && window.deskApp.ui.data;
    return (d && d.settings && d.settings.unit_multiple) || 75;
  }

  function gatewayLegs(r) {
    const lot = lotSize();
    return (r.legs || []).filter((g) => g.leg_spec && g.leg_spec.expiry).map((g) => ({
      kind: g.leg_spec.kind, side: g.leg_spec.side, strike: Number(g.leg_spec.strike), expiry: g.leg_spec.expiry,
      units: Math.max(1, Math.round(Number(g.leg_spec.qty || 0) / lot)),
      entry: g.now !== null && g.now !== undefined ? Number(g.now) : Number(g.in),
    }));
  }

  function drawPanel(x) {
    const hero = byId("algo-panel-hero");
    if (!hero) return;
    const openNow = x.positions || [];
    const closedToday = (x.closed || []).filter((r) => r.exit_ts && istDay(r.exit_ts) === istDay(Date.now() / 1000));
    const wonToday = closedToday.filter((r) => (r.net || 0) > 0).length;
    hero.innerHTML = `<div class="algo-hero-main"><div class="k">${esc(x.name)} today</div>
      <div class="v ${cls((x.today || 0) + (x.open_pnl || 0))}">${signed((x.today || 0) + (x.open_pnl || 0))}</div>
      <div class="note">closed ${signed(x.today)} · open ${openNow.length ? signed(x.open_pnl) : "nothing open"}</div></div>
      <div class="algo-hero-side"><div><b>${num(openNow.length)}</b> open</div><div><b>${num(closedToday.length)}</b> closed today${closedToday.length
        ? ` (${num(wonToday)} won)` : ""}</div><div>capital ${rs(x.capital)}</div></div>`;

    const basket = byId("algo-basket");
    basket.replaceChildren();
    if (!openNow.length) basket.innerHTML = "<div class=\"note\">Nothing open in this book right now.</div>";
    for (const r of openNow) {
      const box = document.createElement("article");
      box.className = "apos";
      box.innerHTML = `<div class="apos-top"><div class="apos-name"><b>${esc(r.name)}</b> ${sideChip(r.side)}
          <div class="note">${esc(PIECE[r.piece] || r.piece)} · ${esc(r.signal)} · ${num(r.lots)} lot${r.lots === 1 ? "" : "s"}</div></div>
        <div class="apos-pnl ${cls(r.mark)}">${signed(r.mark)}<div class="note">open P&amp;L</div></div></div>
        <div class="apos-legs">${legRows(r.legs, "now")}</div>
        ${posMeter(r)}
        <div class="apos-facts">${fact("Opened", when(r.entry_ts))}${fact("Closes by", when(r.last_ts))}${fact("Risk", rs(r.risk))}${fact("Margin", rs(r.margin))}${fact("Expected", r.pred === null || r.pred === undefined ? "—" : num(r.pred, 2) + "R")}</div>`;
      const legs = gatewayLegs(r);
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "quiet apos-btn";
      btn.textContent = "Copy to order gateway";
      btn.disabled = !legs.length || !(window.deskTrade && window.deskTrade.openGateway);
      btn.title = "Opens the order gateway with these legs at today's prices. Nothing is sent until you choose Groww or the simulator there.";
      btn.addEventListener("click", () => window.deskTrade.openGateway({
        legs, title: `${x.name}: ${r.name || "algo trade"}`, source: "algo",
      }));
      box.append(btn);
      basket.append(box);
    }

    const orders = [];
    const legLines = (r, out) => (r.legs || []).map((g) => ({ leg: g.leg, px: out ? g.now : g.in }));
    for (const r of openNow) orders.push({ ts: r.entry_ts, kind: "Entry", r, legs: legLines(r, false) });
    for (const r of x.closed || []) {
      orders.push({ ts: r.exit_ts, kind: "Exit", r, legs: legLines(r, true) });
      orders.push({ ts: r.entry_ts, kind: "Entry", r, legs: legLines(r, false) });
    }
    orders.sort((a, b) => Number(b.ts || 0) - Number(a.ts || 0));
    const rows = orders.slice(0, 40).map((o) => {
      const lines = o.legs.map((g) => {
        // On exit the side flips: a bought leg is sold back.
        const bought = String(g.leg || "").startsWith("+");
        const buy = o.kind === "Entry" ? bought : !bought;
        return `<div class="aorder-leg"><span class="apos-side ${buy ? "buy" : "sell"}">${buy ? "BUY" : "SELL"}</span>
          <span class="apos-contract">${legLabel(g.leg)}</span><span class="apos-px">${g.px === null || g.px === undefined ? "—" : num(g.px, 2)}</span></div>`;
      }).join("");
      return `<div class="aorder"><div class="aorder-head"><b>${when(o.ts)} · ${o.kind}</b> <span class="note">${esc(o.r.name || "")} ·
        ${o.kind === "Exit" ? esc(o.r.reason || "") : esc(o.r.signal || "")}</span></div>${lines}</div>`;
    });
    byId("algo-orders").innerHTML = rows.length ? rows.join("") : "<div class=\"note\">No orders yet.</div>";
  }

  function pickLive(ev) {
    if (ev.target.closest("a")) return;                 // the report link opens the report
    const el = ev.target.closest("[data-sim]");
    if (!el) return;
    liveSel = el.dataset.sim;
    if (data) drawLive(data.live);
  }
  if (byId("algo-live-tabs")) {
    byId("algo-live-tabs").addEventListener("click", pickLive);
    byId("algo-live-summary").addEventListener("click", pickLive);
  }

  function draw(d) {
    data = d;
    drawLive(d.live);
    drawStatus(d); drawOpen(d.open || []); drawClosed(d.closed || []); drawDecisions(d.decisions || []);
    drawBoard(d.scoreboard || []); drawCredit(d.credit); drawLimits(d);
  }

  async function load() {
    if (busy) return;
    busy = true;
    try { const d = await call("GET"); if (d) draw(d); }
    catch (e) { byId("algo-state").textContent = "Error"; byId("algo-msg").textContent = String(e.message || e); }
    finally { busy = false; }
  }

  async function act(body, msgId) {
    try { const d = await call("POST", body); if (d) draw(d); if (msgId) byId(msgId).textContent = "Saved."; }
    catch (e) { if (msgId) byId(msgId).textContent = String(e.message || e); else byId("algo-msg").textContent = String(e.message || e); }
  }

  byId("algo-toggle").addEventListener("click", () => {
    const on = !(data && data.status && data.status.switched_on);
    act({ action: "enable", on });
  });
  byId("algo-limits-save").addEventListener("click", () => {
    const limits = {};
    byId("algo-limits").querySelectorAll("input[data-k]").forEach((inp) => {
      if (inp.value === "") return;
      limits[inp.dataset.k] = Number(inp.value) / Number(inp.dataset.scale);
    });
    act({ action: "limits", limits }, "algo-limits-msg");
  });
  byId("algo-limits-approve").addEventListener("click", () => {
    const on = !(data && data.settings && data.settings.limits_approved);
    act({ action: "approve", on }, "algo-limits-msg");
  });

  function onPage() { return app.dataset.current === "algo" && !document.hidden; }
  function schedule() {
    clearTimeout(timer);
    timer = setTimeout(async () => { if (onPage()) await load(); schedule(); }, 30000);
  }
  new MutationObserver(() => { if (onPage()) { load(); schedule(); } })
    .observe(app, { attributes: true, attributeFilter: ["data-current"] });
  document.addEventListener("visibilitychange", () => { if (onPage()) load(); });
  if (onPage()) { load(); schedule(); }
})();
