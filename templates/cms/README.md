# Company website (headless CMS)

Basewright as the content backend of a company website. Writers and AI agents
draft, the publisher approves, and a separate Next.js site
([`examples/cms-site`](../../examples/cms-site)) shows only what was approved.
The sample content is a fictional company, Harbourlight Technical
Documentation, with a second site (a plain-English hub) that shares articles.

| The website (Next.js) | Basewright (the editors' side) |
| --- | --- |
| ![Home page](screenshots/01-site-home.png) | ![Approvals inbox](screenshots/12-approvals-inbox.png) |
| ![Article](screenshots/04-site-article.png) | ![Article in Basewright](screenshots/11-article.png) |
| ![Event with registration form](screenshots/06-site-event.png) | ![Event with its registrations](screenshots/15-event-registrations.png) |
| ![Hub search](screenshots/31-hub-search.png) | ![Hub page with Move up and Move down](screenshots/34-hub-page-move.png) |
| ![Draft preview on the site](screenshots/35-draft-preview.png) | ![Article editor with toolbar and inline image](screenshots/26-editor-toolbar-image.png) |

More in [`screenshots/`](screenshots/): services page, blog, events list,
contact form, phone views, pages and sections, enquiries, redirects and the
AI writers' skills.

## What is in it

| Entity | What it holds |
| --- | --- |
| Article | Blog posts and news: Markdown body with inline images, cover image with description, category, tags and related articles (lists of links), SEO title and description, publish time, which site shows it |
| Tag | Topics on articles and hub pages |
| Hub page | The knowledge hub (a wiki): pages under parent pages in a hand-set order, searched by every word |
| Category | Article categories with their URL slug |
| Page | Fixed pages (home, services, about, landing). Each page is a stack of Sections |
| Section | One block of a page: Hero, Text, Cards, Call to action, Clients, Testimonials, Events, Articles, FAQ. The site has a component per kind |
| Event | Workshops, webinars and talks, with capacity and fee |
| Registration | Sign-ups from the site's event form |
| Enquiry | Messages from the site's contact form |
| Testimonial, Client logo | Social proof shown on the site |
| Menu item | Header and footer navigation, linked to pages or paths |
| Redirect | Old addresses that must keep working after a migration |
| Site settings | One record per site: name, address, contact details, logo |
| Skill | Instructions for AI writers: house style, plain-language check, SEO fields, moving an old post |

## How publishing works

1. A writer, or an AI agent signed in through MCP with the `ai_writer` role,
   creates an article as **Draft**.
2. **Send for review** needs the body, a summary and an SEO description.
   From then on the writer cannot change it.
3. The article waits in the publisher's **Approvals** inbox. The publisher
   approves it or sends it back with a note.
4. An approved article with no publish time, or one already passed, is
   published at once by an automation. One with a future publish time is
   published by a date trigger at that time.
5. The website's key reads only **Published** articles and pages, and only
   events that are open or closed. Draft and in-review content never leaves
   Basewright.

Pages follow the same review, with **Approve and publish** as one step.
Writers can change a page's sections only while the page is a draft.

## Roles

| Role | Can |
| --- | --- |
| `publisher` | Everything: approve, publish, take down, manage events, menu, redirects and settings |
| `writer` | Create and edit drafts, send them for review, answer enquiries |
| `ai_writer` | Create and edit drafts and send them for review. Cannot approve or publish, and cannot read registrations or enquiries (personal data) |
| `site` | The website's API key: reads published content only |
| `site_forms` | Entries from the site's public forms (`forms:` contact and register): creates enquiries and registrations, reads neither back |
| `site_bot` | The scheduled-publishing and website-refresh automations |

## Set up

```bash
basewright init --template cms site-backend && cd site-backend
basewright import --files-dir ../templates/cms/starter-files ../templates/cms/starter.jsonl   # optional sample content
basewright user add --name pat --roles publisher
basewright key create --name website --scope use --roles site                              # the site's key
SITE_WEBHOOK_URL=https://www.example.com/api/revalidate SITE_WEBHOOK_SECRET=<a long random value> basewright serve
```

The two settings turn on the website refresh: after an article or page is
published or taken down, the `site` webhook posts a signed message to the
website, which shows the change at once. Without them the posts are listed as
failed under `GET /api/v1/webhooks/deliveries` and the site refreshes every
5 minutes.

Then run the website: see [`examples/cms-site`](../../examples/cms-site).
An AI agent connects to `https://<your server>/mcp` as a user with the
`ai_writer` role and opens the skills before drafting.

## Known limits

- **Event capacity:** a new registration is refused once the event is full.
  A registration still *New* cannot be edited while its event is full; confirm
  or cancel it instead. The site does not see seats left, because seat counts
  are worked out from registrations it may not read.
- **Slugs** are made from the title when left empty (`code: {style: slug}`),
  and can be typed instead; the engine checks the format and that they are
  unique.
- **History:** articles, pages and sections keep what each save changed
  (`history: true`), so an AI edit can be compared and an earlier version
  restored, through `GET /api/v1/records/<entity>/<id>/history` or the MCP
  tool `record_history`.
- **Images** are public at Basewright's `/media/<id>` only while their record
  is live: an article's cover once it is published, an event's image once
  registration opens, a client logo while it is shown. Section images and the
  site logo are always public, because a condition cannot yet look at the
  section's page; their ids are not listed anywhere public.
- **Forms** post from the visitor's browser to Basewright's `/forms/contact`
  and `/forms/register`, with no key: only the listed fields are taken, five
  entries an hour per address, a honeypot field, and only from the site's own
  address (`origins:`; change `http://localhost:3000` to the live site). Add
  `turnstile_secret_env` for a Cloudflare Turnstile check.
- **Preview:** "Preview on site" on an article, page or hub page opens the
  draft on the real site for an hour (`preview:`; change the `site` address
  to the live site). It needs a person signed in to Basewright, not a key.
- **Images** list widths (`sizes: [480, 960, 1600]`); the site asks for
  `/media/<id>?w=960` with a `srcset`, and Basewright scales each width once.
- **Order:** sub-pages, sections and hub pages keep the order the editor sets
  with Move up and Move down (`order:`).
- No translations workflow.

## Engine findings

| Gap | Workaround in this template | Status |
| --- | --- | --- |
| A stale edit by an AI agent could overwrite the owner's newer text | Send `version` with every update: the engine refuses a stale one with `409 conflict`. Already supported | No change needed |
| No history of what changed in a record's text, so no diff or undo for AI edits | `history: true` on Article, Page and Section | Built (0.0.23) |
| Files are served only as downloads behind sign-in, so the site proxies images | `public:` on the image fields; the site's `/media` route reads Basewright's public `/media` without a key | Built (0.0.23) |
| No webhook to refresh the site when content is published | `webhooks: site` and four refresh automations | Built (0.0.23) |
| `code:` makes short codes, not URL slugs from a title | `code: {from: title, style: slug}` on every slug | Built (0.0.23) |
| The MCP app's `prefill_form` cannot fill Markdown fields, and shows no diff | Markdown prefill with a diff to keep or undo | Built (0.0.23) |
| A `public:` condition cannot follow a ref (`page.status`) | Section images are always public | Noted |
| No public form endpoint, so the site posts forms through its own server with its key | `forms: contact, register` as `site_forms`; the site key only reads | Built |
| Images served at full size only | `sizes:` on every image field; the site uses `srcset` | Built |
| No inline images in a Markdown body | `images: body_images` on Article and Hub page bodies; editor toolbar inserts them | Built |
| No draft preview on the real site | `preview:` on Article, Page and Hub page; the site's `/api/preview` turns on draft mode | Built |
| Tags as comma-separated text | `type: refs` for tags and related articles | Built |
| No hand-set order or full-text search for a wiki | `order:` on Hub page, Page and Section; search with `match=words` | Built |
| No anonymous read, so the site must hold a key | The site reads with a `site` key on its server | Noted |
| Capacity limits: a stored rollup has `min` but no maximum tied to a parent field | Invariant on new registrations only | Noted |

Build cost: [cost.md](cost.md).
