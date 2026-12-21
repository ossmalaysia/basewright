import type { MetadataRoute } from "next";
import { articles, events, pages, settings, pagePath, wikiPages } from "@/lib/content";

export const revalidate = 300;

export default async function sitemap(): Promise<MetadataRoute.Sitemap> {
  const [s, p, a, e, w] = await Promise.all([settings(), pages(), articles(), events(), wikiPages()]);
  const base = s?.domain?.replace(/\/$/, "") ?? "";
  return [
    ...p.map((x) => ({ url: base + pagePath(x), lastModified: x.updated_at })),
    { url: `${base}/blog` },
    ...a.map((x) => ({ url: `${base}/blog/${x.slug}`, lastModified: x.updated_at })),
    { url: `${base}/events` },
    ...e.map((x) => ({ url: `${base}/events/${x.slug}`, lastModified: x.updated_at })),
    { url: `${base}/hub` },
    ...w.map((x) => ({ url: `${base}/hub/${x.slug}`, lastModified: x.updated_at })),
  ];
}
