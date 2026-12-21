import type { Metadata } from "next";
import Link from "next/link";
import { HubNav } from "@/components/HubNav";
import { wikiPages } from "@/lib/content";

export const revalidate = 300;
export const metadata: Metadata = { title: "Knowledge hub", alternates: { canonical: "/hub" } };

export default async function Hub() {
  const pages = await wikiPages();
  const top = pages.filter((p) => !p.parent);
  return (
    <div className="wrap block hub">
      <HubNav pages={pages} />
      <div>
        <h1>Knowledge hub</h1>
        <p className="lead">Guides and rules for writing instructions that cannot be misread.</p>
        <ul className="hits">
          {top.map((p) => (
            <li key={p.id}><Link href={`/hub/${p.slug}`}><b>{p.title}</b></Link><p className="muted">{p.summary}</p></li>
          ))}
        </ul>
      </div>
    </div>
  );
}
