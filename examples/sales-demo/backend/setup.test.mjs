import assert from "node:assert/strict";
import test from "node:test";
import { main, run } from "./setup.mjs";

const clientId = "kc_" + "aB0_-".repeat(8) + "abc";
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
    calls.push({ url, path, body, method: options.method });
    const answers = {
      "/auth/state": { claimed: false },
      "/meta": { app: { name: "sales-demo" } },
      "/oauth/register": { client_id: clientId },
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
  assert.equal(await run("setup", env, request), clientId);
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
  assert.deepEqual(calls.filter(c => c.method === "DELETE").map(c => c.url),
    ["t2", "t1"].map(id => env.BASEWRIGHT_URL + "/api/v1/records/Task/" + id));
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

test("Invalid change ids stop setup before approval", async () => {
  for (const id of ["a/b", "..", 42, undefined]) {
    const { calls, request } = server({ "/changes": { id } });
    await assert.rejects(run("setup", env, request), /Invalid path segment/);
    assert.equal(calls.at(-1).path, "/changes");
  }
});

test("The request guard rejects a malformed path after segment validation", async t => {
  const encode = t.mock.method(globalThis, "encodeURIComponent", () => "a//b");
  const { calls, request } = server({ "/changes": { id: "valid" } });
  await assert.rejects(run("setup", env, request), { message: "Invalid request address" });
  assert.equal(encode.mock.calls.at(-1).arguments[0], "valid");
  assert.equal(calls.at(-1).path, "/changes");
});

test("Invalid record ids stop reset before deletion or movement", async () => {
  const list = server({ "/records/Task": { items: [{ id: ".." }] } });
  await assert.rejects(run("reset", env, list.request), /Invalid path segment/);
  assert.equal(list.calls.at(-1).method, "GET");
  const deal = server({ "/records/Deal": { id: 42 } });
  await assert.rejects(run("setup", env, deal.request), /Invalid path segment/);
  assert.equal(deal.calls.at(-1).method, "POST");
});

test("Registration rejects malformed ids and ids containing secrets", async () => {
  for (const client_id of [clientId + "\n", "public-id", clientId.slice(1), clientId.replace("aB0_-aB0_-aB", "private-code")]) {
    const { request } = server({ "/oauth/register": { client_id } });
    await assert.rejects(run("setup", env, request), /no usable client id/);
  }
});

test("CLI prints one line and redacts secrets before cutting at 300", async t => {
  const output = t.mock.method(console, "error", () => {});
  const controls = "\r\n\x1b[31m\x00\x7f\x85\u2028\u2029";
  const prefix = "Check for an admin (400) bad ";
  const message = controls.padEnd(296 - prefix.length, "x") + env.DEMO_ADMIN_PASSWORD;
  const failure = Response.json({ error: "bad", error_description: message }, { status: 400 });
  assert.equal(await main("setup", env, server({ "/auth/state": failure }).request), 1);
  assert.deepEqual(output.mock.calls.map(c => c.arguments), [[prefix + "   [31m     ".padEnd(296 - prefix.length, "x") + "[hid"]]);
});

test("Setup and reset send complete addresses under the parsed origin", async () => {
  const origin = "http://localhost:8787";
  const api = origin + "/api/v1";
  const local = { ...env, BASEWRIGHT_URL: origin + "/" };
  const setup = server({ "/changes": { id: "a_B-2.3" } });
  const reset = server();
  await run("setup", local, setup.request);
  await run("reset", local, reset.request);
  assert.deepEqual(setup.calls.slice(0, 9).map(c => c.url), [
    "/auth/state", "/auth/setup", "/workspace", "/changes", "/changes/a_B-2.3/approve",
    "/users", "/users/sales.demo/roles", "/users", "/users/manager.demo/roles",
  ].map(path => api + path));
  assert.equal(setup.calls.at(-1).url, origin + "/oauth/register");
  assert.deepEqual(reset.calls.slice(0, 9).map(c => c.url), [
    "/auth/login", "/meta", "/users/sales.demo/password", "/users/manager.demo/password",
    ...["Task", "Deal", "Contact", "Company", "AgentSkill"].map(name => "/records/" + name + "?limit=100"),
  ].map(path => api + path));
  for (const calls of [setup.calls.slice(0, -1), reset.calls]) {
    let dealId;
    for (const [index, call] of calls.entries()) {
      if (call.method === "PATCH") {
        assert.equal(call.url, api + "/records/Deal/" + dealId);
      } else if (call.method === "POST" && call.path.startsWith("/records/")) {
        assert.equal(call.url, api + call.path);
        if (call.path === "/records/Deal") dealId = "r" + (index + 1);
      }
    }
  }
});
