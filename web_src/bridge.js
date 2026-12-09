// Replaces the page's calls to the Python server (/data/...) with calls into the Python
// worker running in this browser, and adds the small "Relay" settings panel.
// Loaded before app.js; app.js itself is unchanged.
(function () {
  const KEY_STORE = "desk.relay.key";
  const URL_STORE = "desk.relay.url";

  // One-time setup link: https://<site>/#key=<relay key>  (the key never reaches any server:
  // the part after # stays in the browser). Saved, then removed from the address bar.
  const hash = new URLSearchParams(location.hash.replace(/^#/, ""));
  if (hash.get("key")) {
    localStorage.setItem(KEY_STORE, hash.get("key").trim());
    history.replaceState(null, "", location.pathname + location.search);
  }

  const relay = {
    url: (localStorage.getItem(URL_STORE) || window.DESK_RELAY_URL || "").trim(),
    key: (localStorage.getItem(KEY_STORE) || "").trim(),
  };

  const realFetch = window.fetch.bind(window);
  const worker = new Worker("worker.js");
  worker.postMessage({ config: relay });
  const pending = new Map();
  let nextId = 1;

  const overlay = document.createElement("div");
  overlay.style.cssText =
    "position:fixed;inset:0;z-index:99999;display:flex;flex-direction:column;align-items:center;" +
    "justify-content:center;background:#1a1a19;color:#eee;font:16px -apple-system,system-ui,sans-serif;" +
    "text-align:center;padding:24px";
  overlay.innerHTML = '<div style="font-size:20px;margin-bottom:10px">Option selling Desk</div>' +
    '<div id="boot-msg" style="opacity:.8">Starting…</div>' +
    '<div style="opacity:.5;margin-top:14px;font-size:13px">First launch downloads about 15 MB, ' +
    "then it works offline.</div>";
  // Startup failed: say what, and offer a clean start. The reset clears what this app saved on the
  // phone (stored history, paper trades, broker tokens, offline copy); the relay key and the
  // site login are kept, so after it you only enter today's broker token again.
  function showFatal(el, m) {
    el.textContent = "";
    const what = document.createElement("div");
    what.textContent = `Could not start (${m.stage || "starting"}): ${m.fatal}`;
    what.style.cssText = "max-width:560px;word-break:break-word";
    const more = document.createElement("details");
    more.style.cssText = "margin-top:12px;max-width:90vw;text-align:left;font-size:11px;opacity:.8";
    more.innerHTML = "<summary>Details</summary>";
    const pre = document.createElement("pre");
    pre.style.cssText = "white-space:pre-wrap;max-height:40vh;overflow:auto";
    pre.textContent = m.detail || m.fatal;
    more.append(pre);
    const again = document.createElement("button");
    again.textContent = "Clear app data on this phone and retry";
    again.style.cssText = "margin-top:16px;font:inherit;padding:10px 14px;border-radius:8px;border:0;background:#3a6df0;color:#fff";
    again.addEventListener("click", async () => {
      if (!confirm("Clear this app's saved data on this phone (paper trades, stored history, broker tokens) and start again? The relay key and your login stay.")) return;
      again.disabled = true;
      again.textContent = "Clearing…";
      try { worker.terminate(); } catch (e) {}
      const dbs = indexedDB.databases ? await indexedDB.databases() : [{ name: "/persist" }];
      await Promise.all(dbs.map((d) => new Promise((res) => {
        const r = indexedDB.deleteDatabase(d.name); r.onsuccess = r.onerror = r.onblocked = () => res();
      })));
      if (window.caches) await Promise.all((await caches.keys()).map((k) => caches.delete(k)));
      if (navigator.serviceWorker) await Promise.all((await navigator.serviceWorker.getRegistrations()).map((r) => r.unregister()));
      try { localStorage.removeItem("desk.ui.v1"); localStorage.removeItem("desk.away.v1"); } catch (e) {}
      location.reload();
    });
    el.append(what, more, again);
  }

  const whenBody = (fn) => (document.body ? fn() : document.addEventListener("DOMContentLoaded", fn));
  whenBody(() => document.body.appendChild(overlay));

  worker.onmessage = (e) => {
    const m = e.data;
    if (m.progress) {
      const el = document.getElementById("boot-msg");
      if (el) el.textContent = m.progress;
    } else if (m.fatal) {
      const el = document.getElementById("boot-msg");
      if (el) showFatal(el, m);
      console.error(m.detail || m.fatal);
    } else if (m.ready) {
      overlay.remove();
    } else if (pending.has(m.id)) {
      pending.get(m.id)(m);
      pending.delete(m.id);
    }
  };

  // The live WebSocket price stream needs a server; prices refresh when you refresh the chain.
  window.EventSource = class {
    addEventListener() {}
    close() {}
  };

  window.fetch = function (input, opts) {
    const url = typeof input === "string" ? input : input.url;
    if (url.startsWith("/auth/status")) {  // the site's own login (Cloudflare); offline, say none
      const none = () => new Response(JSON.stringify({ login_required: false, logged_in: true, locked: false,
        retry_after: 0 }), { status: 200, headers: { "Content-Type": "application/json" } });
      return realFetch(input, opts)
        .then((r) => ((r.headers.get("Content-Type") || "").includes("json") ? r : none()))
        .catch(none);
    }
    if (!url.startsWith("/data/")) return realFetch(input, opts);
    const method = ((opts && opts.method) || "GET").toUpperCase();
    const body = opts && opts.body ? String(opts.body) : "";
    return new Promise((resolve) => {
      const id = nextId++;
      pending.set(id, (m) =>
        resolve(new Response(m.text, { status: m.status, headers: { "Content-Type": "application/json" } })));
      worker.postMessage({ id, method, path: url, body });
    });
  };

  // ---- Relay settings panel --------------------------------------------------------------------
  function relayPanel() {
    const live = Boolean(relay.url && relay.key);
    const btn = document.createElement("button");
    btn.id = "relay-btn";
    btn.type = "button";
    btn.textContent = live ? "Relay: on" : "Relay: off";
    btn.style.cssText =
      "position:fixed;right:10px;bottom:calc(10px + env(safe-area-inset-bottom));z-index:9999;" +
      "font:12px -apple-system,system-ui,sans-serif;padding:6px 10px;border-radius:14px;border:1px solid #888;" +
      "background:" + (live ? "#1f5f3f" : "#444") + ";color:#fff;opacity:.85";

    const panel = document.createElement("div");
    panel.id = "relay-panel";
    panel.hidden = true;
    panel.style.cssText =
      "position:fixed;inset:0;z-index:10000;background:rgba(0,0,0,.55);display:flex;align-items:center;" +
      "justify-content:center;padding:16px;font:15px -apple-system,system-ui,sans-serif";
    panel.innerHTML =
      '<div style="background:#222;color:#eee;border-radius:12px;padding:18px;max-width:420px;width:100%">' +
      '<div style="font-size:18px;margin-bottom:6px">Relay settings</div>' +
      '<div style="opacity:.75;font-size:13px;margin-bottom:12px">The relay lets this app fetch live ' +
      "INDstocks/Groww data (read-only). Without it the app still works offline with synthetic data.</div>" +
      '<label style="font-size:13px;opacity:.8">Relay address</label>' +
      '<input id="relay-url" autocomplete="off" autocapitalize="off" spellcheck="false" ' +
      'style="width:100%;box-sizing:border-box;margin:4px 0 10px;padding:8px;font-size:15px">' +
      '<label style="font-size:13px;opacity:.8">Relay key</label>' +
      '<input id="relay-key" type="password" autocomplete="off" autocapitalize="off" spellcheck="false" ' +
      'style="width:100%;box-sizing:border-box;margin:4px 0 12px;padding:8px;font-size:15px">' +
      '<div style="display:flex;gap:8px;flex-wrap:wrap">' +
      '<button id="relay-save" type="button" style="padding:8px 12px">Save &amp; restart</button>' +
      '<button id="relay-clear" type="button" style="padding:8px 12px">Remove key</button>' +
      '<button id="relay-close" type="button" style="padding:8px 12px">Close</button></div>' +
      '<div id="relay-msg" style="font-size:13px;margin-top:10px;opacity:.85"></div></div>';

    document.body.appendChild(btn);
    document.body.appendChild(panel);
    const $ = (id) => document.getElementById(id);
    btn.onclick = () => {
      $("relay-url").value = relay.url;
      $("relay-key").value = relay.key;
      $("relay-msg").textContent = live ? "Live data: on." : "Live data: off (offline mode).";
      panel.hidden = false;
    };
    $("relay-close").onclick = () => (panel.hidden = true);
    $("relay-clear").onclick = () => {
      localStorage.removeItem(KEY_STORE);
      location.reload();
    };
    $("relay-save").onclick = () => {
      const url = $("relay-url").value.trim().replace(/\/+$/, "");
      const key = $("relay-key").value.trim();
      if (url && !/^https:\/\/|^http:\/\/(localhost|127\.0\.0\.1)(:|\/|$)/.test(url)) {
        $("relay-msg").textContent = "The relay address must start with https://";
        return;
      }
      if (url === (window.DESK_RELAY_URL || "")) localStorage.removeItem(URL_STORE);
      else localStorage.setItem(URL_STORE, url);
      if (key) localStorage.setItem(KEY_STORE, key);
      else localStorage.removeItem(KEY_STORE);
      location.reload();
    };
  }
  whenBody(relayPanel);
  // Telegram messages need the desk running on a server; the phone copy only runs while open.
  whenBody(() => { const b = document.getElementById("notify-open"); if (b) b.hidden = true; });

  if ("serviceWorker" in navigator) {
    window.addEventListener("load", () => navigator.serviceWorker.register("sw.js").catch(() => {}));
  }
})();
