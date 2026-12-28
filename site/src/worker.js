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
    if (type.startsWith('video/')) return part(request, res);
    if (!type.includes('text/html') || !env.WEB3FORMS_ACCESS_KEY) return res;
    return new HTMLRewriter()
      .on('form#contact-form', { element(el) { el.setAttribute('data-key', env.WEB3FORMS_ACCESS_KEY); } })
      .transform(res);
  },
};

// Safari, and so every browser on an iPhone, asks for a video in parts and plays none that comes
// whole. Cloudflare's static files always come whole, so the part is cut out here.
// https://developers.cloudflare.com/workers/static-assets/billing-and-limitations/#range-requests
async function part(request, res) {
  const headers = new Headers(res.headers);
  headers.set('accept-ranges', 'bytes');
  const [, first, last] = /^bytes=(\d*)-(\d*)$/.exec(request.headers.get('range') || '') || [];
  const kept = request.headers.get('if-range');
  const backwards = first && last && Number(last) < Number(first);
  if (request.method !== 'GET' || res.status !== 200 || !(first || last) || backwards || (kept && kept !== headers.get('etag'))) {
    return new Response(res.body, { status: res.status, headers });
  }
  // The answer of the static files doesn't tell its size, so it is read first. The videos have less than 10 MB.
  const file = await res.arrayBuffer();
  const size = file.byteLength;
  const start = first ? Number(first) : Math.max(size - Number(last), 0);
  const end = first && last ? Math.min(Number(last), size - 1) : size - 1;
  headers.delete('content-length');
  if (start >= size) {
    headers.set('content-range', `bytes */${size}`);
    return new Response(null, { status: 416, headers });
  }
  headers.set('content-range', `bytes ${start}-${end}/${size}`);
  return new Response(new Uint8Array(file, start, end - start + 1), { status: 206, headers });
}
