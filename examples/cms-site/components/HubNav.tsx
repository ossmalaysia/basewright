// The hub's page tree: each page under its parent, in the order the editor set
// in Basewright (`order:` on WikiPage, Move up / Move down on the record page).
import Link from "next/link";
import type { WikiPage } from "@/lib/content";

export function HubNav({ pages, current }: Readonly<{ pages: WikiPage[]; current?: string }>) {
  const under = (parent?: string) => pages.filter((p) => (p.parent ?? undefined) === parent);
  const tree = (parent?: string): React.ReactNode => {
    const kids = under(parent);
    if (!kids.length) return null;
    return (
      <ul>
        {kids.map((p) => (
          <li key={p.id}>
            <Link href={`/hub/${p.slug}`} aria-current={p.id === current ? "page" : undefined}>{p.title}</Link>
            {tree(p.id)}
          </li>
        ))}
      </ul>
    );
  };
  return (
    <nav className="hub-nav" aria-label="Hub pages">
      <form className="hub-search" action="/hub/search" role="search">
        <input name="q" type="search" placeholder="Search the hub" aria-label="Search the hub" />
      </form>
      {tree()}
    </nav>
  );
}
