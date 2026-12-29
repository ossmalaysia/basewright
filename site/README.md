# basewright.app

The Basewright landing page: static files in `public/`, served by the Cloudflare
Worker `keelson-site` on the `basewright.app` zone. `www.basewright.app`,
`basewright.ossmalaysia.com` and `keelson.ossmalaysia.com` redirect (301) to the same
path on `basewright.app`. `src/worker.js` adds the
contact form's Web3Forms access key to the page as it is served; the key is the
Worker secret `WEB3FORMS_ACCESS_KEY` and is not in this repository.

## Deploying

Connect `keelson-site` to this repository in Cloudflare Workers Builds and
set its `WEB3FORMS_ACCESS_KEY` before connecting it.
Once connected, pushes to `main` that change `site/` deploy it. The Worker
redirects requests for the previous hostname to the same path and query on the
new hostname.

To deploy from a machine instead, from this folder:

```bash
npx wrangler deploy
```

(`npx wrangler login` first, with an account that can manage the `basewright.app` and `ossmalaysia.com` zones.)

To change the form's key: `npx wrangler secret put WEB3FORMS_ACCESS_KEY`, and
type the key at the prompt.

## Testing

`node --test site/contact-form.test.cjs site/video.test.mjs` covers the contact form, the copy buttons and the
videos, which the Worker sends in parts because Safari plays them no other way. Nothing is sent to the mail service.
