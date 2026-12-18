# basewright.ossmalaysia.com

The Basewright landing page: static files in `public/`, served by the Cloudflare
Worker `basewright-site` on the `ossmalaysia.com` zone. `src/worker.js` adds the
contact form's Web3Forms access key to the page as it is served; the key is the
Worker secret `WEB3FORMS_ACCESS_KEY` and is not in this repository.

## Deploying

Connect `basewright-site` to this repository in Cloudflare Workers Builds and
set its `WEB3FORMS_ACCESS_KEY` before switching the site to the renamed Worker.
Once connected, pushes to `main` that change `site/` deploy it. The Worker
redirects requests for the previous hostname to the same path and query on the
new hostname.

To deploy from a machine instead, from this folder:

```bash
npx wrangler deploy
```

(`npx wrangler login` first, with an account that can manage `ossmalaysia.com`.)

To change the form's key: `npx wrangler secret put WEB3FORMS_ACCESS_KEY`, and
type the key at the prompt.
