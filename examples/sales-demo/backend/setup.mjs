import { readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
import data from "./data.json" with { type: "json" };

const publicServer = "https://demo-app.basewright.app";

function server(address, reset) {
  const local = /^https?:\/\/(localhost|127\.0\.0\.1|\[::1\])(:\d+)?\/?$/.test(address);
  if (reset && address !== publicServer && !local) throw new Error("Reset refused for BASEWRIGHT_URL");
  if (!local && !/^https:\/\/[^/?#@\\\s]+\/?$/.test(address)) throw new Error("Use an HTTPS origin or a local server");
  try {
    return new URL(address).origin;
  } catch {
    throw new Error("Invalid BASEWRIGHT_URL");
  }
}

function segment(value) {
  if (typeof value !== "string" || !/^[A-Za-z0-9_.-]+$/.test(value) || /^\.+$/.test(value)) {
    throw new Error("Invalid path segment");
  }
  return encodeURIComponent(value);
}

async function load(call) {
  const companies = new Map();
  for (const { contact, ...company } of data.companies) {
    const { id } = await call("Create company", "/records/Company", company);
    const person = await call("Create contact", "/records/Contact", { ...contact, company: id });
    companies.set(company.name, { company: id, contact: person.id });
  }

  const deals = new Map();
  const stages = ["Lead", "Qualified", "Proposal", "Won"];
  for (const { company, stage, ...fields } of data.deals) {
    const { id } = await call("Create deal", "/records/Deal", { ...fields, ...companies.get(company) });
    deals.set(fields.title, id);
    for (const next of stages.slice(1, stages.indexOf(stage) + 1)) {
      await call("Move deal", "/records/Deal/" + segment(id), { stage: next }, { method: "PATCH" });
    }
  }

  const today = Date.now() + 8 * 3600000;
  for (const { days, deal, subject } of data.tasks) {
    const due_date = new Date(today + days * 86400000).toISOString().slice(0, 10);
    await call("Create task", "/records/Task", { subject, due_date, deal: deals.get(deal) });
  }
}

async function clear(call) {
  for (const entity of ["Task", "Deal", "Contact", "Company", "AgentSkill"]) {
    const path = "/records/" + entity;
    // Each deletion brings the next page forward.
    while (true) {
      const { items } = await call("List " + entity, path, undefined, { query: { limit: "100" } });
      if (!items.length) break;
      for (const { id } of items) await call("Delete " + entity, path + "/" + segment(id), undefined, { method: "DELETE" });
    }
  }
}

export async function run(command, env = process.env, request = fetch) {
  const reset = command === "reset";
  if (!reset && command !== "setup") throw new Error("Use node setup.mjs setup or reset");
  function required(key) {
    if (!env[key]) throw new Error("Missing " + key);
    return env[key];
  }

  const origin = server(required("BASEWRIGHT_URL"), reset);
  const admin = { name: env.DEMO_ADMIN_NAME || "admin", password: required("DEMO_ADMIN_PASSWORD") };
  const accounts = [
    { name: "sales.demo", password: required("DEMO_SALES_PASSWORD"), role: "sales" },
    { name: "manager.demo", password: required("DEMO_MANAGER_PASSWORD"), role: "manager" },
  ];
  const setup_code = env.BASEWRIGHT_SETUP_CODE;
  const secrets = [admin.password, setup_code, ...accounts.map(a => a.password)].filter(Boolean);
  function redact(text) {
    for (const secret of secrets) text = text.replaceAll(secret, "[hidden]");
    return text;
  }
  let cookie;

  async function call(step, path, body, { method = body ? "POST" : "GET", query } = {}) {
    const register = path === "/oauth/register";
    // The origin is fixed first, so a path can never pick the host.
    const url = new URL(origin + (register ? path : "/api/v1" + path));
    if (url.origin !== origin || !(url.pathname.startsWith("/api/v1/") || url.pathname === "/oauth/register")) {
      throw new Error("Invalid request address");
    }
    for (const [key, value] of Object.entries(query ?? {})) url.searchParams.set(key, value);
    const headers = { "Content-Type": "application/json" };
    if (cookie && !register) headers.Cookie = cookie;
    if (!/^(?:\/(?!\.{1,2}(?:\/|$))[A-Za-z0-9_.-]+)+$/.test(path)) {
      throw new Error("Invalid request address");
    }
    let response;
    try {
      response = await request(url.href, {
        method, headers, body: JSON.stringify(body), redirect: "error",
      });
    } catch {
      throw new Error(step + " failed before a response");
    }
    const result = await response.json().catch(() => null);
    if (!response.ok) {
      const error = result?.error;
      const detail = typeof error === "string"
        ? [error, result.error_description]
        : [error?.code, error?.message];
      throw new Error(step + " (" + response.status + ") " + redact(detail.filter(Boolean).join(" ")));
    }
    if (path === "/auth/login" || path === "/auth/setup") {
      cookie = response.headers.get("set-cookie")?.split(";")[0];
      if (!cookie) throw new Error(step + " returned no session");
      secrets.push(cookie, cookie.slice(cookie.indexOf("=") + 1));
    }
    if (method !== "DELETE" && !result) throw new Error(step + " returned no JSON (" + response.status + ")");
    return result;
  }

  if (reset) {
    await call("Sign in", "/auth/login", admin);
    const meta = await call("Check the app", "/meta");
    if (meta?.app?.name !== "sales-demo") throw new Error("Reset requires the sales-demo app");
    for (const { name, password } of accounts) {
      await call("Reset password", "/users/" + segment(name) + "/password", { password });
    }
    await clear(call);
    await load(call);
    return;
  }

  const state = await call("Check for an admin", "/auth/state");
  if (state?.claimed !== false) throw new Error("Setup stopped. The server may already have an admin.");
  required("BASEWRIGHT_SETUP_CODE");
  const contract = readFileSync(new URL("./contract.yaml", import.meta.url), "utf8");
  await call("Create admin", "/auth/setup", { ...admin, setup_code });
  await call("Create workspace", "/workspace", { template: "empty" });
  const change = await call("Propose contract", "/changes", { contract, summary: "Set up the sales demo" });
  await call("Approve contract", "/changes/" + segment(change.id) + "/approve", {});
  for (const { name, password, role } of accounts) {
    await call("Create account", "/users", { name, password, role: "use" });
    await call("Assign role", "/users/" + segment(name) + "/roles", { roles: [role] });
  }
  await load(call);
  const callback = env.DEMO_CALLBACK_URL || "https://demo.basewright.app/auth/callback";
  const client = await call("Register client", "/oauth/register", { client_name: "Sales demo", redirect_uris: [callback] });
  if (typeof client.client_id !== "string" || !/^kc_[A-Za-z0-9_-]{43}$/.test(client.client_id) || redact(client.client_id) !== client.client_id) {
    throw new Error("Registration returned no usable client id");
  }
  return client.client_id;
}

function oneLine(text) {
  return text.replace(/[\p{Cc}\u2028\u2029]/gu, " ").slice(0, 300);
}

export async function main(command, env, request) {
  try {
    const id = await run(command, env, request);
    if (id) console.log(oneLine(id));
  } catch (error) {
    console.error(oneLine(error.message));
    return 1;
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  process.exitCode = await main(process.argv[2]) ?? 0;
}
