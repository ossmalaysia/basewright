// Server-side client for the CMS template. Import only from server code: the
// website's API key (role `site`) must never reach the browser.
import "server-only";
import { cookies, draftMode } from "next/headers";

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

/** The cookie the preview route keeps a draft preview token in (see app/api/preview). */
export const PREVIEW_COOKIE = "bw_preview";

function headers(json = true, preview?: string): HeadersInit {
  return {
    ...(json ? { "Content-Type": "application/json" } : {}),
    ...(KEY ? { Authorization: `Bearer ${KEY}` } : {}),
    // a draft preview: reads are answered as the person who made the link, so their draft shows
    ...(preview ? { "X-Basewright-Preview": preview } : {}),
  };
}

/** The preview token, while this visitor is in draft mode (from a "Preview on site" link). */
async function previewToken(): Promise<string | undefined> {
  try {
    if (!(await draftMode()).isEnabled) return undefined;
    return (await cookies()).get(PREVIEW_COOKIE)?.value;
  } catch {
    return undefined; // outside a request (build time): no preview
  }
}

async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
  const preview = method === "GET" ? await previewToken() : undefined;
  const res = await fetch(`${URL}/api/v1${path}`, {
    method,
    headers: headers(true, preview),
    body: body === undefined ? undefined : JSON.stringify(body),
    // reads are cached with the page and refreshed on revalidate; previews and writes never are
    ...(method === "GET" && !preview ? { next: { revalidate: REVALIDATE, tags: ["basewright"] } } : { cache: "no-store" as const }),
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

export type SearchHit = { entity: string; id: string; label: string | null; score?: number; match: { field: string; value: string } };

/** Ranked search for the site's search box: every word, in any order, in the entity's searched and Markdown fields. */
export async function search(entity: string, q: string, limit = 20): Promise<SearchHit[]> {
  const p = new URLSearchParams({ q, match: "words", entity, limit: String(limit), per_entity: String(Math.min(limit, 20)) });
  return (await call<{ items: SearchHit[] }>("GET", `/search?${p}`)).items;
}

/** Checks a draft preview token (from a "Preview on site" link): which record it opens. */
export async function checkPreview(token: string): Promise<{ entity: string; id: string } | null> {
  const res = await fetch(`${URL}/api/v1/preview`, { headers: headers(false, token), cache: "no-store" });
  return res.ok ? res.json() : null;
}

/** A public image (a `public:` file field), from Basewright's /media route: no key needed.
 *  `w` asks for one of the field's `sizes:` widths. While previewing a draft, an image
 *  that is not public yet comes through the site key and the preview token instead. */
export async function mediaBytes(id: string, w?: number): Promise<Response> {
  const res = await fetch(`${URL}/media/${encodeURIComponent(id)}${w ? `?w=${w}` : ""}`, { next: { revalidate: 86400 } });
  if (res.ok) return res;
  const preview = await previewToken();
  if (!preview) return res;
  return fetch(`${URL}/api/v1/files/${encodeURIComponent(id)}`, { headers: headers(false, preview), cache: "no-store" });
}

/** Content for this site: records marked for it or for both sites. */
export const forThisSite = { "site.in": `${SITE},Both` };
