# Company website on the Basewright CMS template

A Next.js site that shows content managed in the [CMS template](../../templates/cms).
Basewright holds the content, the review flow and the form entries; this site
holds the design. It reads Basewright on the server with a key whose role is
`site`, so it only ever sees published content.

```bash
cp .env.example .env.local      # set BASEWRIGHT_URL and the site key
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
| Pages by path, home, blog, events | `app/[...slug]`, `app/page.tsx`, `app/blog`, `app/events` |
| Contact and registration forms, posted to the site's own routes | `components/Forms.tsx`, `app/api/enquiry`, `app/api/register` |
| Images on published content, from Basewright's public `/media` route (no key), cached for a day | `app/media/[id]/route.ts` |
| Redirects for old addresses, from Redirect records | `next.config.mjs` |
| Sitemap, robots, canonical links, Article and Event structured data | `app/sitemap.ts`, `app/robots.ts`, each page's metadata |
| Refresh on publish: Basewright's signed `site` webhook (or `Authorization: Bearer $REVALIDATE_SECRET`) | `app/api/revalidate/route.ts` |

Pages are generated at build time. When an article or page is published or
taken down, Basewright posts a signed webhook to `/api/revalidate` and the site
refreshes at once; without it, pages refresh every 5 minutes. To turn it on, set
on the Basewright server `SITE_WEBHOOK_URL=https://<your site>/api/revalidate`
and `SITE_WEBHOOK_SECRET`, and the same `SITE_WEBHOOK_SECRET` on this site.
Forms show the engine's own refusals, such as "This event is full".

## Deploy

Any Next.js host works. On Cloudflare, deploy this site with the OpenNext
Cloudflare adapter and run Basewright as a Worker
([docs/deploy-cloudflare-worker.md](../../docs/deploy-cloudflare-worker.md)), so
neither side needs a server.
