"use strict";

// The guest's page. The server writes `data-guest` on the page of someone logged in as a guest (server::guest) and refuses
// everything but looking, whatever the page does. This file keeps the page in step with that: what a button would change is
// not shown (the guest part of style.css), a request the server would refuse is answered here, and a few that read and move
// something at once are sent as the plain read.
(function () {
  window.DESK_GUEST = document.documentElement.hasAttribute("data-guest");
  if (!window.DESK_GUEST) return;
  const WHY = "This is a guest login: it can look at the desk and change nothing.";
  const native = window.fetch;
  const no = () => Promise.resolve(new Response(JSON.stringify({ error: WHY, guest: true }), { status: 403, headers: { "Content-Type": "application/json" } }));
  const PRIVATE = /^\/data\/(notify|export|synthetic|upkeep\/(?!days$).*)$/;

  window.fetch = function (input, init) {
    if (typeof input !== "string") return native.call(window, input, init);
    const method = String((init && init.method) || "GET").toUpperCase();
    const [path, query = ""] = input.split("?");
    if (path.startsWith("/auth/")) return path === "/auth/status" || path === "/auth/logout" ? native.call(window, input, init) : no();
    if (!path.startsWith("/data/")) return native.call(window, input, init);
    if (method === "GET") {
      if (PRIVATE.test(path)) return no();
      const kept = query.split("&").filter((q) => q && !(path === "/data/stock_picks" && q.startsWith("refresh="))).map((q) => (path === "/data/groww" && q === "sync=1" ? "sync=0" : q));
      return native.call(window, path + (kept.length ? "?" + kept.join("&") : ""), init);
    }
    let body = {};
    try { body = JSON.parse((init && init.body) || "{}"); } catch (e) { /* refused below */ }
    if (path === "/data/view" || (path === "/data/opening" && (body.action === "batch" || body.action === "errors"))) return native.call(window, input, init);
    // the simulator's prices: the desk reads them on its own beat, and a guest sees them as they stand
    if (path === "/data/simlab" && ["refresh", "outright_refresh", "state"].includes(body.action)) return native.call(window, path + (query === "book=stocks" ? "?book=stocks" : ""), { cache: "no-store" });
    return no();
  };

  // beside the search on a computer, under the page's name on a phone
  for (const [at, cls] of [[".top-actions", "status-pill guest-mark wide"], [".brand", "guest-mark under"]]) {
    const mark = document.createElement("span");
    mark.className = cls;
    mark.textContent = "Guest, view only";
    mark.title = WHY;
    const to = document.querySelector(at);
    if (to) to.append(mark);
  }
  const foot = document.getElementById("nav-foot");
  if (foot) foot.textContent = "You see this desk as a guest. Nothing here can be changed.";
})();
