import type { Metadata } from "next";
import { notFound } from "next/navigation";
import Link from "next/link";
import { articleBySlug, articles, md, media, responsive, settings, tags } from "@/lib/content";
import { jsonLd } from "@/lib/safe";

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
  const [s, allTags, all] = await Promise.all([settings(), tags(), articles()]);
  const tagNames = (a.tags ?? []).map((id) => allTags.find((t) => t.id === id)?.name).filter(Boolean);
  const related = (a.related_articles ?? []).map((id) => all.find((x) => x.id === id)).filter((x) => x !== undefined);
  const cover = responsive(a.cover);
  const ld = { "@context": "https://schema.org", "@type": "Article", headline: a.title, datePublished: a.published_on, description: a.excerpt, publisher: { "@type": "Organization", name: s?.name } };
  return (
    <article className="wrap block narrow">
      <script type="application/ld+json" dangerouslySetInnerHTML={{ __html: jsonLd(ld) }} />
      <p className="tag">{a.kind}{a.published_on ? ` · ${new Date(a.published_on).toLocaleDateString("en-GB", { day: "numeric", month: "long", year: "numeric" })}` : ""}</p>
      <h1>{a.title}</h1>
      <p className="lead">{a.excerpt}</p>
      {cover && <img className="wide" {...cover} alt={a.cover_alt ?? ""} />}
      <div className="prose" dangerouslySetInnerHTML={{ __html: md(a.body) }} />
      {tagNames.length > 0 && <p className="tags">{tagNames.map((t) => <span key={t} className="chip">{t}</span>)}</p>}
      {related.length > 0 && (
        <aside className="related">
          <h2>Read next</h2>
          <ul>{related.map((r) => <li key={r.id}><Link href={`/blog/${r.slug}`}>{r.title}</Link>{r.excerpt ? <span className="muted"> · {r.excerpt}</span> : null}</li>)}</ul>
        </aside>
      )}
    </article>
  );
}
