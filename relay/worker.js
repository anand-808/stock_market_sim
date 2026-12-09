// Option desk relay (Cloudflare Worker).
//
// Browsers refuse to call the broker APIs from a web page (they send no CORS headers), so the
// phone app sends its broker calls here and this Worker forwards them and adds those headers.
//
// Locked down on purpose:
//   * only the three broker hosts below, nothing else (it is not an open proxy);
//   * only callers that present RELAY_KEY (a secret you set) from your own site (ALLOWED_ORIGIN);
//   * READ-ONLY: GET requests, plus two POSTs that change nothing at the broker. Orders are never
//     forwarded. (Groww accepts orders only from a whitelisted static IP, which a Worker lacks.)
//   * only a small set of request headers is passed on; nothing is logged or stored.

export const UPSTREAMS = {
  indstocks: "https://api.indstocks.com",
  groww: "https://api.groww.in",
  "groww-assets": "https://growwapi-assets.groww.in",
};

// The only POST calls forwarded. Neither places, changes or cancels anything.
export const POST_ALLOWED = {
  groww: ["/v1/token/api/access", "/v1/margins/detail/orders"],
};

const FORWARD_HEADERS = ["authorization", "content-type", "accept", "x-api-version"];
const MAX_BODY_BYTES = 64 * 1024;
const MIN_KEY_LENGTH = 16;

function corsHeaders(origin) {
  return {
    "Access-Control-Allow-Origin": origin,
    "Access-Control-Allow-Methods": "GET, POST, OPTIONS",
    "Access-Control-Allow-Headers": "authorization, content-type, accept, x-api-version, x-relay-key",
    "Access-Control-Max-Age": "600",
    "Access-Control-Expose-Headers": "x-relay-error",
    Vary: "Origin",
  };
}

function reply(status, message, cors) {
  return new Response(JSON.stringify({ error: message, relay: true }), {
    status,
    // X-Relay-Error marks the relay's own refusals, so the app never mistakes them for the
    // broker saying "token expired".
    headers: { ...(cors || {}), "Content-Type": "application/json", "Cache-Control": "no-store", "X-Relay-Error": "1" },
  });
}

// Constant-time comparison, so the key cannot be guessed from response timing.
function keyMatches(given, expected) {
  const a = new TextEncoder().encode(given || "");
  const b = new TextEncoder().encode(expected || "");
  let diff = a.length ^ b.length;
  for (let i = 0; i < b.length; i++) diff |= (a[i] ?? 0) ^ b[i];
  return diff === 0 && b.length >= MIN_KEY_LENGTH;
}

export function makeRelay(upstreams = UPSTREAMS, fetchImpl = (...args) => fetch(...args)) {
  return {
    async fetch(request, env) {
      const origin = request.headers.get("Origin") || "";
      const allowed = String(env.ALLOWED_ORIGIN || "")
        .split(",")
        .map((s) => s.trim().replace(/\/+$/, ""))
        .filter(Boolean);
      if (!allowed.includes(origin)) return reply(403, "This site is not allowed to use the relay.", null);
      const cors = corsHeaders(origin);

      if (request.method === "OPTIONS") return new Response(null, { status: 204, headers: cors });

      if (!keyMatches(request.headers.get("X-Relay-Key"), env.RELAY_KEY)) {
        return reply(401, "Wrong relay key. Check the key in the app's Relay settings.", cors);
      }

      const url = new URL(request.url);
      const match = url.pathname.match(/^\/([a-z-]+)(\/.*)?$/);
      const name = match ? match[1] : "";
      const base = Object.prototype.hasOwnProperty.call(upstreams, name) ? upstreams[name] : null;
      if (!base) return reply(404, "Unknown broker route.", cors);
      const path = (match && match[2]) || "/";

      const method = request.method.toUpperCase();
      const postOk = method === "POST" && (POST_ALLOWED[name] || []).includes(path);
      if (method !== "GET" && !postOk) {
        return reply(403, "Blocked: this relay is read-only. Orders are never forwarded.", cors);
      }

      // Build the target on the fixed upstream origin; a crafted path can never change the host.
      const target = new URL(base);
      target.pathname = path;
      target.search = url.search;
      if (target.origin !== new URL(base).origin) return reply(400, "Bad path.", cors);

      const headers = new Headers();
      for (const h of FORWARD_HEADERS) {
        const v = request.headers.get(h);
        if (v) headers.set(h, v);
      }

      let body;
      if (method === "POST") {
        body = await request.text();
        if (body.length > MAX_BODY_BYTES) return reply(413, "Request too large.", cors);
      }

      let upstream;
      try {
        upstream = await fetchImpl(target.toString(), { method, headers, body, redirect: "follow" });
      } catch (err) {
        return reply(502, "The broker could not be reached from the relay.", cors);
      }

      const out = new Headers(cors);
      const ctype = upstream.headers.get("Content-Type");
      if (ctype) out.set("Content-Type", ctype);
      out.set("Cache-Control", "no-store");
      // Stream the body straight through (no buffering: keeps CPU time tiny for big files).
      return new Response(upstream.body, { status: upstream.status, headers: out });
    },
  };
}

export default makeRelay();
