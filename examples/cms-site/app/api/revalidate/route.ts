// Called by Basewright's `site` webhook when an article or page is published or
// taken down, so the site shows the change at once instead of after the cache
// time. Basewright signs each post with SITE_WEBHOOK_SECRET:
//   X-Basewright-Signature: sha256=<hex HMAC-SHA256 of "<timestamp>.<body>">
// A scheduled job can call it too, with Authorization: Bearer $REVALIDATE_SECRET.
import { createHmac, timingSafeEqual } from "node:crypto";
import { revalidateTag } from "next/cache";

const MAX_AGE_S = 300;

function signedByBasewright(req: Request, body: string): boolean {
  const secret = process.env.SITE_WEBHOOK_SECRET;
  const ts = req.headers.get("x-basewright-timestamp") ?? "";
  const sig = req.headers.get("x-basewright-signature") ?? "";
  if (!secret || !/^\d+$/.test(ts) || Math.abs(Date.now() / 1000 - Number(ts)) > MAX_AGE_S) return false;
  const want = Buffer.from("sha256=" + createHmac("sha256", secret).update(`${ts}.${body}`).digest("hex"));
  const got = Buffer.from(sig);
  return got.length === want.length && timingSafeEqual(got, want);
}

function bearer(req: Request): boolean {
  const secret = process.env.REVALIDATE_SECRET;
  return !!secret && req.headers.get("authorization") === `Bearer ${secret}`;
}

export async function POST(req: Request) {
  const body = await req.text();
  if (!signedByBasewright(req, body) && !bearer(req)) return new Response("unauthorized", { status: 401 });
  revalidateTag("basewright", "max");
  return Response.json({ revalidated: true, at: new Date().toISOString() });
}
