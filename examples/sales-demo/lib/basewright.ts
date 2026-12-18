// Server-side client for a Basewright backend. Every call is made as the signed-in
// person, with the OAuth access token Basewright issued to them, so Basewright applies
// that person's role: what they may see, change and move. Import only from
// server code; tokens never reach the browser.
import "server-only";

export function basewrightEnv(suffix: string) {
  return process.env[`BASEWRIGHT_${suffix}`] ?? process.env[`KEELSON_${suffix}`];
}

export const BASEWRIGHT_URL = basewrightEnv("URL") ?? "http://localhost:8080";

/** An error the Basewright engine returned: a rule, lifecycle, access or validation refusal. */
export class BasewrightError extends Error {
  constructor(
    public status: number,
    public code: string,
    message: string,
    public field: string | null,
  ) {
    super(message);
  }
}

export type KRecord = { id: string; version: number; created_at: string; updated_at: string };
export type Me = { actor: string; roles: string[]; sees_all_data: boolean };

export function basewrightAs(token: string) {
  async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
    const res = await fetch(`${BASEWRIGHT_URL}/api/v1${path}`, {
      method,
      cache: "no-store",
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const json = await res.json().catch(() => null);
    if (!res.ok) {
      const e = json?.error ?? {};
      throw new BasewrightError(res.status, e.code ?? "error", e.message ?? res.statusText, e.field ?? null);
    }
    return json as T;
  }
  return {
    whoami: () => call<Me>("GET", "/whoami"),
    list: <T extends KRecord>(entity: string) => call<{ items: T[] }>("GET", `/records/${entity}`).then((r) => r.items),
    create: <T extends KRecord>(entity: string, data: object) => call<T>("POST", `/records/${entity}`, data),
    update: <T extends KRecord>(entity: string, id: string, data: object) => call<T>("PATCH", `/records/${entity}/${id}`, data),
    /** The live contract: entities, fields, enum values, lifecycle. */
    meta: () => call<any>("GET", "/meta"),
  };
}
