// The Algo page's "Risk across desks" and "Day rules" cards: GET /data/portfolio_risk, POST /data/day_rules.
(function () {
  "use strict";
  const byId = (id) => document.getElementById(id);
  const app = byId("app");
  if (!app || !byId("risk-card")) return;

  const esc = (v) => String(v === null || v === undefined ? "" : v).replace(/[&<>"']/g,
    (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
  const isNum = (v) => typeof v === "number" && Number.isFinite(v);
  const inr = (v) => (isNum(v) ? (v < 0 ? "−₹" : "₹") + Math.abs(Math.round(v)).toLocaleString("en-IN") : "—");
  const num = (v, d = 0) => (isNum(v) ? v.toLocaleString("en-IN", { minimumFractionDigits: d, maximumFractionDigits: d }) : "—");
  const tone = (v) => (isNum(v) ? (v > 0 ? "gd-pos" : v < 0 ? "gd-neg" : "") : "");
  const tile = (k, v, cls) => `<div class="algo-tile"><div class="k">${esc(k)}</div><div class="v ${cls || ""}">${v}</div></div>`;
  let busy = false, timer = null, data = null, editing = false;

  async function call(method, path, body) {
    const opts = { method, cache: "no-store" };
    if (body) { opts.headers = { "Content-Type": "application/json" }; opts.body = JSON.stringify(body); }
    const res = await fetch(path, opts);
    const out = await res.json();
    if (res.status === 401 && out.login) { window.location.href = "/login"; return null; }
    if (!res.ok || out.error) throw new Error(out.error || res.statusText);
    return out;
  }

  function drawRisk(r) {
    const t = r.total || {};
    byId("risk-tiles").innerHTML = [
      tile("Open positions", num(t.positions)),
      tile("Margin", inr(t.margin)),
      tile("Delta (₹)", inr(t.delta_rupees), tone(t.delta_rupees)),
      tile("Delta in Nifty terms (₹)", inr(t.delta_nifty_rupees), tone(t.delta_nifty_rupees)),
      tile("Vega (₹ per IV point)", inr(t.vega), tone(t.vega)),
      tile("Gamma · theta (₹ a day)", `${num(t.gamma, 2)} · ${inr(t.theta)}`),
    ].join("");
    const desks = (r.desks || []).map((d) => `${esc(d.desk)}: ${d.stale ? "stale, last seen " : "updated "}${esc(Math.round(d.age_secs / 60))} min ago, ${esc(d.books)} book${d.books === 1 ? "" : "s"}`);
    byId("risk-desks").textContent = desks.length ? desks.join(" · ") : "No desk has written its books yet.";
    const groups = r.groups || [];
    byId("risk-groups").innerHTML = groups.length
      ? `<thead><tr><th>Counted as one bet</th><th>Net delta (₹, group index terms)</th><th>Sum of each book's size</th><th>Vega</th><th>Margin</th><th>Books</th></tr></thead><tbody>` +
        groups.map((g) => `<tr><td>${esc(g.name)}</td><td class="${tone(g.delta_rupees)}">${inr(g.delta_rupees)}</td><td>${inr(g.gross_delta_rupees)}</td><td>${inr(g.vega)}</td><td>${inr(g.margin)}</td><td>${esc((g.members || []).join(", "))}</td></tr>`).join("") + "</tbody>"
      : "";
    const rows = (r.rows || []).slice();
    const totals = (r.by_desk || []).concat(r.by_source || []);
    byId("risk-books").innerHTML = rows.length
      ? `<thead><tr><th>Desk</th><th>Book</th><th>Positions</th><th>Margin</th><th>Delta (units)</th><th>Delta (₹)</th><th>Nifty terms (₹)</th><th>Gamma</th><th>Theta (₹/day)</th><th>Vega</th></tr></thead><tbody>` +
        rows.map((b) => `<tr${b.stale ? ' class="muted"' : ""}><td>${esc(b.desk)}</td><td>${esc(b.book)}</td><td>${num(b.positions)}</td><td>${inr(b.margin)}</td><td>${num(b.delta, 1)}</td><td class="${tone(b.delta_rupees)}">${inr(b.delta_rupees)}</td><td class="${tone(b.delta_nifty_rupees)}">${inr(b.delta_nifty_rupees)}</td><td>${num(b.gamma, 3)}</td><td>${inr(b.theta)}</td><td>${inr(b.vega)}</td></tr>`).join("") +
        totals.map((s) => `<tr class="total"><td colspan="2"><b>${esc(s.label)}</b></td><td>${num(s.positions)}</td><td>${inr(s.margin)}</td><td>${num(s.delta, 1)}</td><td>${inr(s.delta_rupees)}</td><td>${inr(s.delta_nifty_rupees)}</td><td>${num(s.gamma, 3)}</td><td>${inr(s.theta)}</td><td>${inr(s.vega)}</td></tr>`).join("") + "</tbody>"
      : `<tbody><tr><td>No open positions on any desk.</td></tr></tbody>`;
    byId("risk-note").textContent = r.note || "";
    byId("risk-state").textContent = (r.desks || []).some((d) => d.stale) ? "A desk is stale" : "Up to date";
  }

  function drawRules(d) {
    const rules = d.day_rules || {};
    byId("dayrules-state").textContent = !rules.enabled ? "Off" : rules.placeholder ? "Placeholder limits" : "On";
    byId("dayrules-note").textContent = rules.placeholder
      ? "These limits are placeholders until you choose your own. Saving marks them as chosen."
      : "Saved limits.";
    if (!editing) {
      byId("dayrules-form").querySelectorAll("input[data-k]").forEach((inp) => {
        const v = rules[inp.dataset.k];
        if (inp.type === "checkbox") inp.checked = !!v; else inp.value = isNum(v) ? v : "";
      });
    }
    const books = d.day_rule_books || [];
    byId("dayrules-books").innerHTML = books.length
      ? `<thead><tr><th>Book on this desk</th><th>Today</th><th>This month</th><th>New trades</th></tr></thead><tbody>` +
        books.map((b) => `<tr><td>${esc(b.book)}</td><td class="${tone(b.day)}">${inr(b.day)}</td><td class="${tone(b.month)}">${inr(b.month)}</td><td title="${esc(b.why || "")}">${esc(b.state)}</td></tr>`).join("") + "</tbody>"
      : "";
  }

  function draw(d) {
    data = d;
    drawRisk(d.risk || {});
    drawRules(d);
  }

  async function load() {
    if (busy) return;
    busy = true;
    try { const d = await call("GET", "/data/portfolio_risk"); if (d) draw(d); }
    catch (e) { byId("risk-state").textContent = "Error"; byId("risk-note").textContent = String(e.message || e); }
    finally { busy = false; }
  }

  byId("dayrules-form").addEventListener("input", () => { editing = true; });
  byId("dayrules-save").addEventListener("click", async () => {
    const body = {};
    byId("dayrules-form").querySelectorAll("input[data-k]").forEach((inp) => {
      if (inp.type === "checkbox") body[inp.dataset.k] = inp.checked;
      else if (inp.value !== "") body[inp.dataset.k] = Number(inp.value);
    });
    try {
      await call("POST", "/data/day_rules", body);
      editing = false;
      byId("dayrules-msg").textContent = "Saved for both desks.";
      await load();
    } catch (e) { byId("dayrules-msg").textContent = String(e.message || e); }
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
