// Tests for the relay's safety rules. No network: the upstream fetch is a recorder.
//   cd relay && node --test
import { test } from "node:test";
import assert from "node:assert/strict";
import { makeRelay } from "./worker.js";

const ORIGIN = "https://my-desk.pages.dev";
const KEY = "k7m2-p9qx-4tz8-hw3n-5rbc";
const env = { ALLOWED_ORIGIN: ORIGIN, RELAY_KEY: KEY };

function setup(respond) {
  const calls = [];
  const relay = makeRelay(undefined, async (url, init) => {
    calls.push({ url, init });
    if (respond) return respond(url, init);
    return new Response('{"ok":true}', { status: 200, headers: { "Content-Type": "application/json", "Set-Cookie": "x=1" } });
  });
  return { relay, calls };
}

const req = (path, { method = "GET", origin = ORIGIN, key = KEY, headers = {}, body } = {}) =>
  new Request("https://relay.example.workers.dev" + path, {
    method,
    body,
    headers: { ...(origin ? { Origin: origin } : {}), ...(key ? { "X-Relay-Key": key } : {}), ...headers },
  });

test("refuses other sites", async () => {
  const { relay, calls } = setup();
  const res = await relay.fetch(req("/indstocks/market/quotes/ltp", { origin: "https://evil.example" }), env);
  assert.equal(res.status, 403);
  assert.equal(res.headers.get("Access-Control-Allow-Origin"), null);
  assert.equal(calls.length, 0);
});

test("answers the browser's preflight for the allowed site", async () => {
  const { relay } = setup();
  const res = await relay.fetch(req("/groww/v1/order/list", { method: "OPTIONS", key: "" }), env);
  assert.equal(res.status, 204);
  assert.equal(res.headers.get("Access-Control-Allow-Origin"), ORIGIN);
  assert.match(res.headers.get("Access-Control-Allow-Headers"), /x-relay-key/);
});

test("refuses a wrong or missing key", async () => {
  const { relay, calls } = setup();
  const wrong = await relay.fetch(req("/indstocks/x", { key: "wrong-key-wrong-key-123" }), env);
  assert.equal(wrong.status, 401);
  assert.equal(wrong.headers.get("X-Relay-Error"), "1");  // the app must not read this as "broker token expired"
  assert.equal((await relay.fetch(req("/indstocks/x", { key: "" }), env)).status, 401);
  assert.equal(calls.length, 0);
});

test("refuses everything when the configured key is too short or missing", async () => {
  const { relay } = setup();
  assert.equal((await relay.fetch(req("/indstocks/x", { key: "short" }), { ...env, RELAY_KEY: "short" })).status, 401);
  assert.equal((await relay.fetch(req("/indstocks/x", { key: "" }), { ALLOWED_ORIGIN: ORIGIN })).status, 401);
});

test("forwards GET to the right broker with query, only safe headers, and adds CORS", async () => {
  const { relay, calls } = setup();
  const res = await relay.fetch(
    req("/indstocks/market/option-chain?symbol=NIFTY&expiry=2026-12-10", {
      headers: { Authorization: "tok", Cookie: "session=1", "X-Forwarded-For": "1.2.3.4", Accept: "application/json" },
    }),
    env,
  );
  assert.equal(res.status, 200);
  assert.equal(res.headers.get("Access-Control-Allow-Origin"), ORIGIN);
  assert.equal(res.headers.get("Set-Cookie"), null);
  assert.equal(res.headers.get("X-Relay-Error"), null);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "https://api.indstocks.com/market/option-chain?symbol=NIFTY&expiry=2026-12-10");
  const sent = calls[0].init.headers;
  assert.equal(sent.get("authorization"), "tok");
  assert.equal(sent.get("accept"), "application/json");
  assert.equal(sent.get("cookie"), null);
  assert.equal(sent.get("x-relay-key"), null);
  assert.equal(sent.get("x-forwarded-for"), null);
});

test("never forwards orders (create, modify, cancel) or any other POST", async () => {
  const { relay, calls } = setup();
  for (const path of ["/groww/v1/order/create", "/groww/v1/order/modify", "/groww/v1/order/cancel",
                      "/groww/v1/gtt/create", "/indstocks/order", "/groww-assets/instruments/instrument.csv"]) {
    const res = await relay.fetch(req(path, { method: "POST", body: "{}" }), env);
    assert.equal(res.status, 403, path);
  }
  for (const method of ["PUT", "DELETE", "PATCH"]) {
    assert.equal((await relay.fetch(req("/groww/v1/order/list", { method, body: "{}" }), env)).status, 403, method);
  }
  assert.equal(calls.length, 0);
});

test("forwards only the two read-only POSTs (token exchange, margin calculation)", async () => {
  const { relay, calls } = setup();
  for (const path of ["/groww/v1/token/api/access", "/groww/v1/margins/detail/orders?segment=FNO"]) {
    const res = await relay.fetch(req(path, { method: "POST", body: '{"a":1}', headers: { "Content-Type": "application/json" } }), env);
    assert.equal(res.status, 200, path);
  }
  assert.equal(calls.length, 2);
  assert.equal(calls[0].url, "https://api.groww.in/v1/token/api/access");
  assert.equal(calls[0].init.body, '{"a":1}');
});

test("a crafted path cannot reach another host", async () => {
  const { relay, calls } = setup();
  await relay.fetch(req("/indstocks//evil.example/steal"), env);
  await relay.fetch(req("/indstocks/..%2F..%2Fevil"), env);
  for (const c of calls) assert.equal(new URL(c.url).host, "api.indstocks.com");
  assert.equal((await relay.fetch(req("/evil.example/x"), env)).status, 404);
  assert.equal((await relay.fetch(req("/constructor/x"), env)).status, 404);
});

test("rejects oversized bodies and reports an unreachable broker", async () => {
  const { relay } = setup(() => { throw new Error("down"); });
  const big = "x".repeat(70 * 1024);
  assert.equal((await relay.fetch(req("/groww/v1/token/api/access", { method: "POST", body: big }), env)).status, 413);
  assert.equal((await relay.fetch(req("/indstocks/market/quotes/ltp"), env)).status, 502);
});
