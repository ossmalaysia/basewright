// Called after content is published (a Basewright webhook, or a scheduled check)
// so the site shows it at once instead of after the cache time.
import { revalidateTag } from "next/cache";

export async function POST(req: Request) {
  const secret = process.env.REVALIDATE_SECRET;
  if (!secret || req.headers.get("authorization") !== `Bearer ${secret}`) return new Response("unauthorized", { status: 401 });
  revalidateTag("basewright", "max");
  return Response.json({ revalidated: true, at: new Date().toISOString() });
}
