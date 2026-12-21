// The hub's search box: Basewright's ranked search (`match=words`) finds pages
// holding every word, in any order, in the title, summary or page text, and
// quotes the text around the words.
import type { Metadata } from "next";
import Link from "next/link";
import { HubNav } from "@/components/HubNav";
import { searchWiki, wikiPages } from "@/lib/content";

export const metadata: Metadata = { title: "Search the hub", robots: { index: false } };
type Props = { searchParams: Promise<{ q?: string }> };

export default async function HubSearch({ searchParams }: Props) {
  const q = ((await searchParams).q ?? "").trim().slice(0, 200);
  const [pages, hits] = await Promise.all([wikiPages(), q ? searchWiki(q) : Promise.resolve([])]);
  const bySlug = new Map(pages.map((p) => [p.id, p.slug]));
  return (
    <div className="wrap block hub">
      <HubNav pages={pages} />
      <div>
        <h1>Search the hub</h1>
        <form className="hub-search" action="/hub/search" role="search">
          <input name="q" type="search" defaultValue={q} aria-label="Search the hub" />
          <button className="button">Search</button>
        </form>
        {q && <p className="muted">{hits.length ? `${hits.length} page${hits.length === 1 ? "" : "s"} for “${q}”` : `No page has every word of “${q}”. Try fewer words.`}</p>}
        <ul className="hits">
          {hits.filter((h) => bySlug.has(h.id)).map((h) => (
            <li key={h.id}>
              <Link href={`/hub/${bySlug.get(h.id)}`}><b>{h.label}</b></Link>
              <p className="muted">{h.match.value}</p>
            </li>
          ))}
        </ul>
      </div>
    </div>
  );
}
