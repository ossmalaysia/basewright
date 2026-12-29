# Company website on the Basewright CMS template

A Next.js site that shows content managed in the [CMS template](../../templates/cms).
Basewright holds the content, the review flow and the form entries; this site
holds the design. It reads Basewright on the server with a key whose role is
`site`, so it only ever sees published content.

```bash
cp .env.example .env.local      # set BASEWRIGHT_URL, NEXT_PUBLIC_BASEWRIGHT_URL and the site key
npm install
npm run build && npm start      # or: npm run dev
```

Open `http://localhost:3000`. Set `SITE=Hub` to render the second site from the
same backend (content marked *Hub* or *Both*).

## How it fits together

| Part | File |
| --- | --- |
| Server-side client (the key never reaches the browser) | `lib/basewright.ts` |
| Typed reads per entity | `lib/content.ts` |
| One component per page section kind | `components/Sections.tsx` |
| Pages by path, home, blog (tags, related articles), events | `app/[...slug]`, `app/page.tsx`, `app/blog`, `app/events` |
| Knowledge hub: page tree in the editor's order, breadcrumbs, search by every word | `app/hub`, `components/HubNav.tsx` |
| Contact and registration forms, posted from the browser to Basewright's public forms (`/forms/contact`, `/forms/register`), no key | `components/Forms.tsx` |
| Images from Basewright's public `/media` route (no key), at the width the browser picks (`srcset`, `?w=`), cached for a day | `app/media/[id]/route.ts`, `responsive()` in `lib/content.ts` |
| Draft preview: "Preview on site" in Basewright opens `/api/preview`, which checks the token and turns on draft mode; reads then send it | `app/api/preview`, `lib/basewright.ts` |
| Guards for record text in structured data and for the path in a preview link (use them in pages you add); test: `node --test lib/safe.test.mjs` | `lib/safe.ts` |
| Redirects for old addresses, from Redirect records | `next.config.mjs` |
| Sitemap, robots, canonical links, Article and Event structured data | `app/sitemap.ts`, `app/robots.ts`, each page's metadata |
| Refresh on publish: Basewright's signed `site` webhook (or `Authorization: Bearer $REVALIDATE_SECRET`) | `app/api/revalidate/route.ts` |

Pages are generated at build time. When an article or page is published or
taken down, Basewright posts a signed webhook to `/api/revalidate` and the site
refreshes at once; without it, pages refresh every 5 minutes. To turn it on, set
on the Basewright server `SITE_WEBHOOK_URL=https://<your site>/api/revalidate`
and `SITE_WEBHOOK_SECRET`, and the same `SITE_WEBHOOK_SECRET` on this site.
Forms show the engine's own refusals, such as "This event is full". List this
site's address under each form's `origins` and as each entity's `preview.site`
in the contract.

## Deploy

Any Next.js host works. On Cloudflare, deploy this site with the OpenNext
Cloudflare adapter and run Basewright as a Worker
([docs/deploy-cloudflare-worker.md](../../docs/deploy-cloudflare-worker.md)), so
neither side needs a server.
