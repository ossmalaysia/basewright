// Images on published content, served from this site's own address. The site
// key reads the file from Basewright; the CDN caches it for a day.
import { fileBytes } from "@/lib/basewright";

export async function GET(_req: Request, { params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  if (!/^[A-Za-z0-9_-]{6,64}$/.test(id)) return new Response("not found", { status: 404 });
  const res = await fileBytes(id);
  const type = res.headers.get("content-type") ?? "";
  if (!res.ok || !type.startsWith("image/")) return new Response("not found", { status: 404 });
  return new Response(res.body, {
    headers: { "Content-Type": type, "Cache-Control": "public, max-age=86400, stale-while-revalidate=604800", "X-Content-Type-Options": "nosniff" },
  });
}
