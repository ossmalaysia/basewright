import type { Metadata } from "next";
import { notFound } from "next/navigation";
import { articleBySlug, articles, md, media, settings } from "@/lib/content";

export const revalidate = 300;
type Props = { params: Promise<{ slug: string }> };

export async function generateStaticParams() {
  return (await articles()).map((a) => ({ slug: a.slug }));
}

export async function generateMetadata({ params }: Props): Promise<Metadata> {
  const a = await articleBySlug((await params).slug);
  if (!a) return {};
  return {
    title: a.meta_title ? { absolute: a.meta_title } : a.title,
    description: a.meta_description ?? a.excerpt,
    alternates: { canonical: `/blog/${a.slug}` },
    openGraph: { type: "article", publishedTime: a.published_on, images: a.cover ? [media(a.cover)!] : undefined },
  };
}

export default async function ArticlePage({ params }: Props) {
  const a = await articleBySlug((await params).slug);
  if (!a) notFound();
  const s = await settings();
  const ld = { "@context": "https://schema.org", "@type": "Article", headline: a.title, datePublished: a.published_on, description: a.excerpt, publisher: { "@type": "Organization", name: s?.name } };
  return (
    <article className="wrap block narrow">
      <script type="application/ld+json" dangerouslySetInnerHTML={{ __html: JSON.stringify(ld) }} />
      <p className="tag">{a.kind}{a.published_on ? ` · ${new Date(a.published_on).toLocaleDateString("en-GB", { day: "numeric", month: "long", year: "numeric" })}` : ""}</p>
      <h1>{a.title}</h1>
      <p className="lead">{a.excerpt}</p>
      {a.cover && <img className="wide" src={media(a.cover)!} alt={a.cover_alt ?? ""} />}
      <div className="prose" dangerouslySetInnerHTML={{ __html: md(a.body) }} />
      {a.tags && <p className="muted small">Tags: {a.tags}</p>}
    </article>
  );
}
