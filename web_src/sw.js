// Offline cache: what the app needs is stored on the phone, so it opens without signal.
// __VERSION__ changes whenever the build changes, which makes phones fetch the new files.
//
// The site is behind a login. Opening the app always asks the site first (so the login is
// checked); files are taken from the cache only when the site cannot be reached. A logged-out
// phone can still install this helper: it then has nothing cached until the next login.
const CACHE = "desk-__VERSION__";
const FILES = __FILES__;
const KEEP = new Set(FILES.map((f) => new URL(f, self.registration.scope).pathname));

self.addEventListener("install", (e) => {
  e.waitUntil(
    caches.open(CACHE)
      .then((c) => c.addAll(FILES))
      .catch(() => {})  // logged out: install anyway, so the old saved copy is dropped below
      .then(() => self.skipWaiting())
  );
});

self.addEventListener("activate", (e) => {
  e.waitUntil(
    caches.keys()
      .then((keys) => Promise.all(keys.filter((k) => k !== CACHE).map((k) => caches.delete(k))))
      .then(() => self.clients.claim())
  );
});

// Keep a copy of a file the app needed, when the site sent it (only after a login).
function remember(request, response) {
  if (response.ok && KEEP.has(new URL(request.url).pathname)) {
    const copy = response.clone();
    caches.open(CACHE).then((c) => c.put(request, copy)).catch(() => {});
  }
  return response;
}

self.addEventListener("fetch", (e) => {
  if (e.request.method !== "GET") return;
  const url = new URL(e.request.url);
  if (url.origin !== self.location.origin) return;
  if (url.pathname.startsWith("/auth/") || url.pathname === "/login") return;  // always the site
  if (e.request.mode === "navigate") {
    e.respondWith(
      fetch(e.request)
        .then((res) => {
          if (res.ok) {
            const copy = res.clone();
            caches.open(CACHE).then((c) => c.put("./", copy)).catch(() => {});
          }
          return res;
        })
        .catch(() => caches.match("./").then((hit) => hit || Response.error()))
    );
    return;
  }
  e.respondWith(
    caches.match(e.request, { ignoreSearch: true })
      .then((hit) => hit || fetch(e.request).then((res) => remember(e.request, res)))
  );
});
