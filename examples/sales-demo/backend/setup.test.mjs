import assert from "node:assert/strict";
import test from "node:test";
import { run } from "./setup.mjs";

const env = {
  BASEWRIGHT_URL: "https://demo-app.basewright.app",
  BASEWRIGHT_SETUP_CODE: "private-code",
  DEMO_ADMIN_PASSWORD: "private-admin",
  DEMO_SALES_PASSWORD: "private-sales",
  DEMO_MANAGER_PASSWORD: "private-manager",
};

function server(overrides = {}) {
  const calls = [];
  async function request(url, options) {
    assert.equal(options.redirect, "error");
    const path = new URL(url).pathname.replace("/api/v1", "");
    const body = options.body && JSON.parse(options.body);
    calls.push({ path, body, method: options.method });
    const answers = {
      "/auth/state": { claimed: false },
      "/meta": { app: { name: "sales-demo" } },
      "/oauth/register": { client_id: "public-id" },
      ...overrides,
    };
    const result = answers[path] ?? { id: "r" + calls.length, items: [] };
    if (result instanceof Response) return result;
    return Response.json(result, { headers: { "Set-Cookie": "session=private-cookie; HttpOnly" } });
  }
  return { calls, request };
}

test("Setup stops at the first check on a claimed server", async () => {
  const { calls, request } = server({ "/auth/state": { claimed: true } });
  await assert.rejects(run("setup", env, request), /already/);
  assert.deepEqual(calls.map(c => c.path), ["/auth/state"]);
});

test("Reset checks the address before signing in", async () => {
  const { calls, request } = server();
  for (const address of [
    "https://other.example", "https://demo-app.basewright.app.evil.example",
    "http://demo-app.basewright.app", "https://user@demo-app.basewright.app",
    "https://demo-app.basewright.app:443", "http://localhost.example", "http://localhost/path",
  ]) {
    await assert.rejects(run("reset", { ...env, BASEWRIGHT_URL: address }, request), /refused/);
  }
  assert.equal(calls.length, 0);
});

test("Reset checks the live app before writing", async () => {
  const { calls, request } = server({ "/meta": { app: { name: "crm" } } });
  await assert.rejects(run("reset", env, request), /sales-demo/);
  assert.deepEqual(calls.map(c => c.path), ["/auth/login", "/meta"]);
});

test("Setup returns just the id and moves every deal from Lead", async () => {
  const { calls, request } = server();
  assert.equal(await run("setup", env, request), "public-id");
  assert.equal(calls.at(-1).path, "/oauth/register");
  assert.equal(calls.filter(c => c.path === "/records/Deal" && !c.body.stage).length, 7);
  assert.deepEqual(calls.filter(c => c.method === "PATCH").map(c => c.body.stage),
    ["Qualified", "Proposal", "Qualified", "Qualified", "Proposal", "Won", "Qualified", "Proposal", "Qualified"]);
});

test("Reset drains every page before reloading and skips registration", async () => {
  const { calls, request } = server();
  let pages = 2;
  function paged(url, options) {
    if (url.endsWith("/records/Task?limit=100") && pages) {
      return Response.json({ items: [{ id: "t" + pages-- }] });
    }
    return request(url, options);
  }
  assert.equal(await run("reset", env, paged), undefined);
  assert.deepEqual(calls.filter(c => c.method === "DELETE").map(c => c.path), ["/records/Task/t2", "/records/Task/t1"]);
  assert.equal(calls.filter(c => c.path.endsWith("/password")).length, 2);
  assert.equal(calls.some(c => c.path === "/oauth/register"), false);
});

test("Failures report the step and engine error without secrets", async (t) => {
  const log = t.mock.method(console, "log", () => {});
  const error = t.mock.method(console, "error", () => {});
  const message = Object.values(env).join(" ") + " session=private-cookie";
  const failure = Response.json({ error: { code: "invalid_contract", message }, token: "private-answer" }, { status: 422 });
  const { request } = server({ "/changes": failure });
  await assert.rejects(run("setup", env, request), e => {
    assert.match(e.message, /Propose contract.*422.*invalid_contract/);
    assert.doesNotMatch(e.message, /private-/);
    return true;
  });
  assert.equal(log.mock.callCount() + error.mock.callCount(), 0);
});

test("A missing variable is named before any write", async () => {
  const { calls, request } = server();
  for (const key of Object.keys(env)) {
    await assert.rejects(run("setup", { ...env, [key]: "" }, request), { message: "Missing " + key });
  }
  assert.ok(calls.every(c => c.method === "GET"));
});

test("A request failure cannot echo credentials", async () => {
  const { request } = server();
  function broken(url, options) {
    if (url.endsWith("/workspace")) throw new Error(options.headers.Cookie);
    return request(url, options);
  }
  await assert.rejects(run("setup", env, broken), { message: "Create workspace failed before a response" });
});

test("Reset accepts the three local hosts without a setup code", async () => {
  for (const host of ["localhost", "127.0.0.1", "[::1]"]) {
    const { request } = server();
    const local = { ...env, BASEWRIGHT_URL: "http://" + host + ":8787", BASEWRIGHT_SETUP_CODE: undefined };
    await run("reset", local, request);
  }
});
