// Images on published content, served from this site's own address. They come
// from Basewright's public /media/{id} route (image fields marked `public:` in the
// contract), so no key is sent; the CDN caches them for a day. `?w=480` asks for
// one of the field's `sizes:` widths, which Basewright scales once and keeps.
import { mediaBytes } from "@/lib/basewright";

export async function GET(req: Request, { params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  if (!/^[A-Za-z0-9_-]{6,64}$/.test(id)) return new Response("not found", { status: 404 });
  const w = Number(new URL(req.url).searchParams.get("w")) || undefined;
  const res = await mediaBytes(id, w && w > 0 && w <= 4096 ? Math.round(w) : undefined);
  const type = res.headers.get("content-type") ?? "";
  if (!res.ok || !type.startsWith("image/")) return new Response("not found", { status: 404 });
  // a draft's image during preview is never cached
  const cache = res.url.includes("/api/v1/files/") ? "private, no-store" : "public, max-age=86400, stale-while-revalidate=604800";
  return new Response(res.body, {
    headers: { "Content-Type": type, "Cache-Control": cache, "X-Content-Type-Options": "nosniff" },
  });
}
