import type { Metadata } from "next";
import Link from "next/link";
import { notFound } from "next/navigation";
import { HubNav } from "@/components/HubNav";
import { md, tags, wikiBySlug, wikiPages } from "@/lib/content";

export const revalidate = 300;
type Props = { params: Promise<{ slug: string }> };

export async function generateStaticParams() {
  return (await wikiPages()).map((p) => ({ slug: p.slug }));
}

export async function generateMetadata({ params }: Readonly<Props>): Promise<Metadata> {
  const p = await wikiBySlug((await params).slug);
  return p ? { title: p.title, description: p.summary, alternates: { canonical: `/hub/${p.slug}` } } : {};
}

export default async function HubPage({ params }: Readonly<Props>) {
  const p = await wikiBySlug((await params).slug);
  if (!p) notFound();
  const [pages, allTags] = await Promise.all([wikiPages(), tags()]);
  const byId = new Map(pages.map((x) => [x.id, x]));
  const crumbs = [];
  for (let up = p.parent ? byId.get(p.parent) : undefined; up && crumbs.length < 10; up = up.parent ? byId.get(up.parent) : undefined) crumbs.unshift(up);
  const kids = pages.filter((x) => x.parent === p.id);
  const tagNames = (p.tags ?? []).map((id) => allTags.find((t) => t.id === id)?.name).filter(Boolean);
  return (
    <div className="wrap block hub">
      <HubNav pages={pages} current={p.id} />
      <article>
        <p className="crumbs muted"><Link href="/hub">Hub</Link>{crumbs.map((c) => <span key={c.id}> / <Link href={`/hub/${c.slug}`}>{c.title}</Link></span>)}</p>
        <div className="prose" dangerouslySetInnerHTML={{ __html: md(p.body) }} />
        {kids.length > 0 && (
          <aside className="related">
            <h2>In this section</h2>
            <ul>{kids.map((k) => <li key={k.id}><Link href={`/hub/${k.slug}`}>{k.title}</Link>{k.summary ? <span className="muted"> · {k.summary}</span> : null}</li>)}</ul>
          </aside>
        )}
        {tagNames.length > 0 && <p className="tags">{tagNames.map((t) => <span key={t} className="chip">{t}</span>)}</p>}
      </article>
    </div>
  );
}
