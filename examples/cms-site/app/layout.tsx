import Link from "next/link";
import type { Metadata } from "next";
import { draftMode } from "next/headers";
import { menu, pages, settings, pagePath, media, type MenuItem, type Page } from "@/lib/content";
import "./globals.css";

export async function generateMetadata(): Promise<Metadata> {
  const s = await settings();
  return {
    metadataBase: s?.domain ? new URL(s.domain) : undefined,
    title: { default: s?.name ?? "Website", template: `%s | ${s?.name ?? ""}` },
    description: s?.tagline,
    openGraph: { siteName: s?.name, images: s?.default_share_image ? [media(s.default_share_image)!] : undefined },
  };
}

function href(m: MenuItem, byId: Map<string, Page>) {
  const p = m.page ? byId.get(m.page) : undefined;
  return p ? pagePath(p) : m.url ?? "/";
}

export default async function RootLayout({ children }: { children: React.ReactNode }) {
  const [s, items, all, draft] = await Promise.all([settings(), menu(), pages(), draftMode()]);
  const byId = new Map(all.map((p) => [p.id, p]));
  const header = items.filter((m) => m.place === "Header" && !m.parent);
  const children_of = (id: string) => items.filter((m) => m.parent === id);
  const footer = items.filter((m) => m.place === "Footer");
  return (
    <html lang="en">
      <body>
        {draft.isEnabled && (
          <p className="preview-bar">You are previewing drafts. <a href="/api/preview/exit">Leave preview</a></p>
        )}
        <header className="top">
          <div className="wrap bar">
            <Link href="/" className="brand">{s?.logo ? <img src={media(s.logo)!} alt="" height={28} /> : null}{s?.name}</Link>
            <nav>
              {header.map((m) => (
                <span className="nav-item" key={m.id}>
                  <Link href={href(m, byId)}>{m.label}</Link>
                  {children_of(m.id).length > 0 && (
                    <span className="sub">
                      {children_of(m.id).map((c) => <Link key={c.id} href={href(c, byId)}>{c.label}</Link>)}
                    </span>
                  )}
                </span>
              ))}
            </nav>
          </div>
        </header>
        <main>{children}</main>
        <footer className="foot">
          <div className="wrap">
            <div>
              <b>{s?.name}</b>
              <p className="muted">{s?.tagline}</p>
            </div>
            <div className="muted">
              {s?.address}<br />{s?.contact_email} {s?.phone ? `· ${s.phone}` : ""}
            </div>
            <div>{footer.map((m) => <Link key={m.id} href={href(m, byId)}>{m.label}</Link>)}</div>
          </div>
          <p className="wrap small muted">Content managed in Basewright. Demo site with a fictional company.</p>
        </footer>
      </body>
    </html>
  );
}
