// Two guards for text that comes from outside: record fields and link parameters.

/** Structured data for a `<script type="application/ld+json">`: text in a record stays text, and reads back the same. */
export function jsonLd(data: unknown): string {
  return JSON.stringify(data).replaceAll("<", String.raw`\u003c`);
}

/** The path when it stays on this site, else null. Asks the URL parser, so it reads an address the way a browser does. */
export function sitePath(path: string): string | null {
  if (!path.startsWith("/")) return null;
  const base = "https://site.invalid";
  const url = URL.canParse(path, base) ? new URL(path, base) : null;
  return url?.origin === base && !url.pathname.startsWith("//") ? path : null;
}
