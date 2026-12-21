import type { MetadataRoute } from "next";
import { settings } from "@/lib/content";

export default async function robots(): Promise<MetadataRoute.Robots> {
  const s = await settings();
  return { rules: { userAgent: "*", allow: "/", disallow: ["/api/"] }, sitemap: s?.domain ? `${s.domain.replace(/\/$/, "")}/sitemap.xml` : undefined };
}
