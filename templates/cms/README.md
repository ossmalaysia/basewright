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

More in [`screenshots/`](screenshots/): services page, blog, events list,
contact form, phone views, pages and sections, enquiries, redirects and the
AI writers' skills.

## What is in it

| Entity | What it holds |
| --- | --- |
| Article | Blog posts and news: Markdown body, cover image with description, category, tags, SEO title and description, publish time, which site shows it |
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
| `site` | The website's API key: reads published content, creates enquiries and registrations, reads neither back |
| `site_bot` | The scheduled-publishing automations |

## Set up

```bash
basewright init --template cms site-backend && cd site-backend
basewright import --files-dir ../templates/cms/starter-files ../templates/cms/starter.jsonl   # optional sample content
basewright user add --name pat --roles publisher
basewright key create --name website --scope use --roles site                              # the site's key
basewright serve
```

Then run the website: see [`examples/cms-site`](../../examples/cms-site).
An AI agent connects to `https://<your server>/mcp` as a user with the
`ai_writer` role and opens the skills before drafting.

## Known limits

- **Event capacity:** a new registration is refused once the event is full.
  A registration still *New* cannot be edited while its event is full; confirm
  or cancel it instead. The site does not see seats left, because seat counts
  are worked out from registrations it may not read.
- **Slugs** are typed by the writer; the engine checks the format and that
  they are unique.
- **Images** reach the public through the website's `/media/<id>` route,
  which reads them with the site key and caches them.
- **The site refreshes** every 5 minutes, or at once when something calls
  its `/api/revalidate` route.
- No edit history of article text, and no translations workflow.

## Engine findings

| Gap | Workaround in this template | Status |
| --- | --- | --- |
| A stale edit by an AI agent could overwrite the owner's newer text | Send `version` with every update: the engine refuses a stale one with `409 conflict`. Already supported | No change needed |
| No history of what changed in a record's text, so no diff or undo for AI edits | None | Proposed, approved by the owner |
| Files are served only as downloads behind sign-in, so the site proxies images | `/media/<id>` route in the site | Proposed, approved by the owner |
| No webhook to refresh the site when content is published | Site refreshes every 5 minutes | Proposed, approved by the owner |
| `code:` makes short codes, not URL slugs from a title | Writers type the slug; an invariant checks its format | Proposed, approved by the owner |
| The MCP app's `prefill_form` cannot fill Markdown fields, and shows no diff | The agent writes through `update_record` | Proposed, approved by the owner |
| Capacity limits: a stored rollup has `min` but no maximum tied to a parent field | Invariant on new registrations only | Noted |

Build cost: [cost.md](cost.md).
