import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import test from "node:test";

const standIn = `
  export class Workspace {}
  export default class Engine {
    constructor(ctx, env) {
      this.ctx = ctx;
      this.env = env;
    }
    fetch(request) {
      this.ctx.calls.push(request);
      return new Response(this.env.BASEWRIGHT_PUBLIC_URL);
    }
  }
`;

const hooks = registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "./basewright-worker/build/index.js") {
      return { shortCircuit: true, url: "data:text/javascript," + encodeURIComponent(standIn) };
    }
    return nextResolve(specifier, context);
  },
});

const engine = await import("./basewright-worker/build/index.js");
const { default: Demo, Workspace } = await import("./worker.mjs");
hooks.deregister();

test("The demo exports the engine's Workspace", () => {
  assert.equal(Workspace, engine.Workspace);
});

test("The engine gets the request, environment and context", async () => {
  const ctx = { calls: [] };
  const env = { BASEWRIGHT_PUBLIC_URL: "https://demo-app.basewright.app" };
  const request = new Request("https://example.test/api/v1/meta");
  const response = await new Demo(ctx, env).fetch(request);
  assert.equal(await response.text(), env.BASEWRIGHT_PUBLIC_URL);
  assert.equal(ctx.calls.length, 1);
  assert.equal(ctx.calls[0], request);
});

test("The demo refuses password changes before calling the engine", async () => {
  const ctx = { calls: [] };
  const request = new Request("https://example.test/api/v1/account/password", { method: "POST" });
  const response = await new Demo(ctx, {}).fetch(request);
  assert.equal(ctx.calls.length, 0);
  assert.equal(response.status, 403);
  assert.equal(response.headers.get("Cache-Control"), "no-store");
  assert.deepEqual(await response.json(), {
    error: { code: "demo_password", message: "The demo's passwords can't be changed.", field: null },
  });
});
