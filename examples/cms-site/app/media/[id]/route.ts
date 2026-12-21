// Images on published content, served from this site's own address. They come
// from Basewright's public /media/{id} route (image fields marked `public:` in the
// contract), so no key is sent; the CDN caches them for a day.
import { mediaBytes } from "@/lib/basewright";

export async function GET(_req: Request, { params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  if (!/^[A-Za-z0-9_-]{6,64}$/.test(id)) return new Response("not found", { status: 404 });
  const res = await mediaBytes(id);
  const type = res.headers.get("content-type") ?? "";
  if (!res.ok || !type.startsWith("image/")) return new Response("not found", { status: 404 });
  return new Response(res.body, {
    headers: { "Content-Type": type, "Cache-Control": "public, max-age=86400, stale-while-revalidate=604800", "X-Content-Type-Options": "nosniff" },
  });
}
