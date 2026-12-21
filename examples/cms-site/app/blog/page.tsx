import Link from "next/link";
import type { Metadata } from "next";
import { articles, categories, responsive } from "@/lib/content";

export const revalidate = 300;
export const metadata: Metadata = { title: "Guides and news", alternates: { canonical: "/blog" } };

export default async function Blog() {
  const [list, cats] = await Promise.all([articles(), categories()]);
  const cat = new Map(cats.map((c) => [c.id, c.name]));
  return (
    <section className="wrap block">
      <h1>Guides and news</h1>
      <div className="cards">
        {list.map((a) => (
          <Link className="card link post" href={`/blog/${a.slug}`} key={a.id}>
            {a.cover && <img {...responsive(a.cover, "(max-width: 800px) 100vw, 360px")!} alt={a.cover_alt ?? ""} loading="lazy" />}
            <span className="tag">{a.category ? cat.get(a.category) : a.kind}</span>
            <h3>{a.title}</h3>
            <p className="muted">{a.excerpt}</p>
          </Link>
        ))}
      </div>
    </section>
  );
}
