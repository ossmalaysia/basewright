import type { Metadata } from "next";
import Link from "next/link";
import { basewrightAs, type Me } from "@/lib/basewright";
import { currentToken } from "@/lib/session";
import "./globals.css";

export const metadata: Metadata = {
  title: "Basewright sales demo",
  description: "A Next.js sales app generated with Claude Code on a Basewright backend.",
  icons: { icon: "/icon.png" },
};

const ROLE_NAMES: Record<string, string> = { sales: "Sales", manager: "Sales manager" };

async function whoIsSignedIn(): Promise<Me | null> {
  const token = await currentToken();
  if (!token) return null;
  try {
    return await basewrightAs(token).whoami();
  } catch {
    return null;
  }
}

export default async function RootLayout({ children }: Readonly<{ children: React.ReactNode }>) {
  const me = await whoIsSignedIn();
  return (
    <html lang="en">
      <body>
        <div className="banner">
          Live demo: a Next.js front-end written by Claude Code, on a shared Basewright backend. Anyone can change this data.{" "}
          <Link href="/how">How it was built</Link>
        </div>
        <header className="top">
          <Link href="/" className="brand">
            <img src="/icon.png" alt="" width={30} height={30} />
            <span>Acme Sales</span>
          </Link>
          <nav>
            <Link href="/">Pipeline</Link>
            <Link href="/companies">Companies</Link>
            <Link href="/contacts">Contacts</Link>
            <Link href="/how">How it was built</Link>
          </nav>
          {me && (
            <form action="/auth/logout" method="post" className="who">
              <span>
                {me.actor}
                {me.roles.length > 0 && <span className="pill">{me.roles.map((r) => ROLE_NAMES[r] ?? r).join(", ")}</span>}
              </span>
              <button type="submit">Sign out</button>
            </form>
          )}
        </header>
        <main>{children}</main>
        <footer>
          Backend: <a href="https://basewright.ossmalaysia.com">Basewright</a>, open source.{" "}
          <a href="https://github.com/ossmalaysia/basewright/tree/main/examples/sales-demo">Source of this demo</a>
        </footer>
      </body>
    </html>
  );
}
