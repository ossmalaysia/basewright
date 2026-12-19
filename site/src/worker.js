// basewright.app: static pages from ./public. The contact form posts
// to Web3Forms, which needs its access key in the page; the key is kept as the
// Cloudflare secret WEB3FORMS_ACCESS_KEY, never in the repository, and added to
// the form here as the page is served.
export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    // One canonical host: older and alternate hostnames move to the same path on it.
    if (url.hostname !== 'basewright.app') {
      url.protocol = 'https:';
      url.host = 'basewright.app';
      url.port = '';
      return Response.redirect(url, 301);
    }
    const res = await env.ASSETS.fetch(request);
    const type = res.headers.get('content-type') || '';
    if (!type.includes('text/html') || !env.WEB3FORMS_ACCESS_KEY) return res;
    return new HTMLRewriter()
      .on('form#contact-form', { element(el) { el.setAttribute('data-key', env.WEB3FORMS_ACCESS_KEY); } })
      .transform(res);
  },
};
