// Server-side client for the CMS template. Import only from server code: the
// website's API key (role `site`) must never reach the browser.
import "server-only";

const URL = process.env.BASEWRIGHT_URL ?? "http://127.0.0.1:8080";
const KEY = process.env.BASEWRIGHT_API_KEY;
/** Which site this deployment renders: Main or Hub. Content marked Both shows on either. */
export const SITE = (process.env.SITE ?? "Main") as "Main" | "Hub";
/** Seconds a page is served from cache before it is rebuilt from Basewright. */
export const REVALIDATE = 300;

export class BasewrightError extends Error {
  constructor(public status: number, public code: string, message: string, public field: string | null) {
    super(message);
  }
}

function headers(json = true): HeadersInit {
  return { ...(json ? { "Content-Type": "application/json" } : {}), ...(KEY ? { Authorization: `Bearer ${KEY}` } : {}) };
}

async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
  const res = await fetch(`${URL}/api/v1${path}`, {
    method,
    headers: headers(),
    body: body === undefined ? undefined : JSON.stringify(body),
    // reads are cached with the page and refreshed on revalidate; writes never are
    ...(method === "GET" ? { next: { revalidate: REVALIDATE, tags: ["basewright"] } } : { cache: "no-store" as const }),
  });
  const json = await res.json().catch(() => null);
  if (!res.ok) {
    const e = json?.error ?? {};
    throw new BasewrightError(res.status, e.code ?? "error", e.message ?? res.statusText, e.field ?? null);
  }
  return json as T;
}

export type FileRef = { id: string; name: string; mime: string; size: number } | null;
export type Rec = { id: string; version: number; created_at: string; updated_at: string };

/** List records with Basewright's filters, e.g. { slug: "x", "site.in": "Main,Both", sort: "-publish_at" }. */
export async function list<T extends Rec>(entity: string, filters: Record<string, string | number> = {}): Promise<T[]> {
  const q = new URLSearchParams(Object.entries(filters).map(([k, v]) => [k, String(v)]));
  const r = await call<{ items: T[] }>("GET", `/records/${entity}?${q}`);
  return r.items;
}

export async function one<T extends Rec>(entity: string, filters: Record<string, string | number>): Promise<T | null> {
  return (await list<T>(entity, { ...filters, limit: 1 }))[0] ?? null;
}

export function create(entity: string, data: object) {
  return call<Rec>("POST", `/records/${entity}`, data);
}

/** The bytes of a file the site key may read (an image on published content). */
/** A public image (a `public:` file field), from Basewright's /media route: no key needed. */
export async function mediaBytes(id: string): Promise<Response> {
  return fetch(`${URL}/media/${encodeURIComponent(id)}`, { next: { revalidate: 86400 } });
}

/** Content for this site: records marked for it or for both sites. */
export const forThisSite = { "site.in": `${SITE},Both` };
