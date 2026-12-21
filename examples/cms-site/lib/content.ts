import "server-only";
import { marked } from "marked";
import { list, one, forThisSite, search, SITE, type FileRef, type Rec } from "./basewright";

export type Setting = Rec & { site: string; name: string; tagline?: string; domain?: string; contact_email?: string; phone?: string; address?: string; logo: FileRef; default_share_image: FileRef };
export type MenuItem = Rec & { label: string; page?: string; url?: string; parent?: string; place: "Header" | "Footer"; order: number };
export type Page = Rec & { title: string; slug: string; kind: string; summary?: string; meta_title?: string; meta_description?: string; og_image: FileRef; site: string };
export type Section = Rec & { page: string; order: number; kind: string; heading?: string; body?: string; image: FileRef; image_alt?: string; button_label?: string; button_url?: string };
export type Article = Rec & { title: string; slug: string; kind: string; category?: string; excerpt?: string; body?: string; cover: FileRef; cover_alt?: string; tags?: string[]; related_articles?: string[]; meta_title?: string; meta_description?: string; published_on?: string; author?: string };
export type Tag = Rec & { name: string; slug: string };
export type WikiPage = Rec & { title: string; slug: string; parent?: string; position?: number; summary?: string; body?: string; tags?: string[] };
export type Category = Rec & { name: string; slug: string; description?: string };
export type Event = Rec & { title: string; slug: string; kind: string; region: string; starts_at: string; ends_at?: string; venue?: string; capacity: number; fee?: number; summary?: string; body?: string; image: FileRef; image_alt?: string; status: "Open" | "Closed" | "Cancelled" };
export type Testimonial = Rec & { quote: string; person: string; role?: string; company?: string };
export type Client = Rec & { name: string; logo: FileRef; url?: string };
export type Redirect = Rec & { from_path: string; to_path: string; permanent: boolean };

export const settings = () => one<Setting>("SiteSetting", { site: SITE });
export const menu = () => list<MenuItem>("MenuItem", { ...forThisSite, sort: "order" });
export const pages = () => list<Page>("Page", forThisSite);
export const pageBySlug = (slug: string) => one<Page>("Page", { ...forThisSite, slug });
export const homePage = () => one<Page>("Page", { ...forThisSite, kind: "Home" });
export const sections = (page: string) => list<Section>("Section", { page, sort: "order" });
export const articles = (limit = 50) => list<Article>("Article", { ...forThisSite, sort: "-published_on", limit });
export const articleBySlug = (slug: string) => one<Article>("Article", { ...forThisSite, slug });
export const categories = () => list<Category>("Category", { sort: "name" });
export const events = () => list<Event>("Event", { sort: "starts_at", "status.in": "Open,Closed" });
export const eventBySlug = (slug: string) => one<Event>("Event", { slug });
export const testimonials = () => list<Testimonial>("Testimonial", { sort: "order" });
export const clients = () => list<Client>("Client", { sort: "order" });
export const redirects = () => list<Redirect>("Redirect", {});
export const tags = () => list<Tag>("Tag", { sort: "name", limit: 500 });
/** Hub (wiki) pages in the editor's order; children of a page come in its order too. */
export const wikiPages = () => list<WikiPage>("WikiPage", { sort: "position", limit: 500 });
export const wikiBySlug = (slug: string) => one<WikiPage>("WikiPage", { slug });
export const searchWiki = (q: string) => search("WikiPage", q);

const escapeHtml = (s: string) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
const safeUrl = (href: string) => /^(https?:|mailto:|\/|#)/i.test(href.trim()) ? href : "#";

// Raw HTML in a body is shown as text, and links and images may only use web, mail or site addresses,
// so a writer cannot put a script on the site (the same rule as the Basewright editor's preview).
marked.use({
  renderer: {
    html: ({ text }) => escapeHtml(text),
    link({ href, title, tokens }) {
      const t = title ? ` title="${escapeHtml(title)}"` : "";
      return `<a href="${escapeHtml(safeUrl(href))}"${t}>${this.parser.parseInline(tokens)}</a>`;
    },
    image({ href, title, text }) {
      const t = title ? ` title="${escapeHtml(title)}"` : "";
      // an image uploaded into the body (`images:` in the contract): let the browser pick a scaled width
      const own = /^\/media\/[A-Za-z0-9_-]{6,64}$/.test(href) ? ` srcset="${WIDTHS.map((w) => `${href}?w=${w} ${w}w`).join(", ")}" sizes="(max-width: 800px) 100vw, 800px" loading="lazy"` : "";
      return `<img src="${escapeHtml(safeUrl(href))}" alt="${escapeHtml(text)}"${t}${own}>`;
    },
  },
});

/** Markdown from the CMS as HTML, with raw HTML escaped and unsafe links dropped. */
export function md(text?: string | null): string {
  return text ? (marked.parse(text, { async: false }) as string) : "";
}

/** A path on this site for a page, article or event. */
export const pagePath = (p: Pick<Page, "slug" | "kind">) => (p.kind === "Home" ? "/" : `/${p.slug}`);
export const media = (f: FileRef) => (f ? `/media/${f.id}` : null);
/** The widths image fields list under `sizes:` in the contract. */
export const WIDTHS = [480, 960, 1600];
/** `src`, `srcSet` and `sizes` for a responsive <img>: the browser picks a width Basewright has scaled. */
export function responsive(f: FileRef, sizes = "(max-width: 800px) 100vw, 800px") {
  if (!f) return null;
  const base = `/media/${f.id}`;
  return { src: `${base}?w=960`, srcSet: WIDTHS.map((w) => `${base}?w=${w} ${w}w`).join(", "), sizes };
}

export function when(iso: string, end?: string) {
  const d = new Date(iso);
  const day = d.toLocaleDateString("en-GB", { weekday: "short", day: "numeric", month: "long", year: "numeric", timeZone: "Asia/Kuala_Lumpur" });
  const t = (x: Date) => x.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit", timeZone: "Asia/Kuala_Lumpur" });
  return end ? `${day}, ${t(d)} to ${t(new Date(end))} (GMT+8)` : `${day}, ${t(d)} (GMT+8)`;
}
