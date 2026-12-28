// Videos in parts, as Safari asks for them. Run with: node --test site/video.test.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const source = readFileSync(new URL('./src/worker.js', import.meta.url), 'utf8');
const { default: site } = await import('data:text/javascript,' + encodeURIComponent(source));

const file = Uint8Array.from({ length: 1000 }, (_, at) => at % 251);
// Cloudflare's static files: always the whole file, whatever part was asked for, and not a word about its size.
const ASSETS = {
  async fetch(request) {
    const headers = { 'content-type': new URL(request.url).pathname.endsWith('.mp4') ? 'video/mp4' : 'image/png', etag: '"a1"' };
    if (request.headers.get('if-none-match') === '"a1"') return new Response(null, { status: 304, headers });
    return new Response(file, { headers });
  },
};
const ask = (headers, path = '/video/launch.mp4') => site.fetch(new Request('https://basewright.app' + path, { headers }), { ASSETS });

test('a part of a video comes as that part', async () => {
  for (const [range, start, end] of [
    ['bytes=0-1', 0, 1], ['bytes=0-', 0, 999], ['bytes=0-999', 0, 999], ['bytes=299-301', 299, 301], ['bytes=300-300', 300, 300],
    ['bytes=500-5000', 500, 999], ['bytes=777-', 777, 999], ['bytes=-10', 990, 999], ['bytes=-5000', 0, 999],
  ]) {
    const answer = await ask({ range });
    assert.equal(answer.status, 206, range);
    assert.equal(answer.headers.get('content-range'), `bytes ${start}-${end}/1000`);
    assert.equal(answer.headers.get('content-type'), 'video/mp4');
    assert.deepEqual(new Uint8Array(await answer.arrayBuffer()), file.slice(start, end + 1), range);
  }
});

test('a part behind the end is refused with the size', async () => {
  for (const range of ['bytes=1000-', 'bytes=1000-2000', 'bytes=-0']) {
    const answer = await ask({ range });
    assert.equal(answer.status, 416, range);
    assert.equal(answer.headers.get('content-range'), 'bytes */1000');
  }
});

test('everything else comes whole and says that parts are possible', async () => {
  for (const headers of [{}, { range: 'bytes=0-1,5-6' }, { range: 'bytes=9-2' }, { range: 'lines=0-1' }, { range: 'bytes=-' }, { range: 'bytes=0-1', 'if-range': '"older"' }]) {
    const answer = await ask(headers);
    assert.equal(answer.status, 200);
    assert.equal(answer.headers.get('accept-ranges'), 'bytes');
    assert.equal((await answer.arrayBuffer()).byteLength, 1000);
  }
  assert.equal((await ask({ range: 'bytes=0-1', 'if-range': '"a1"' })).status, 206);
  assert.equal((await ask({ range: 'bytes=0-1', 'if-none-match': '"a1"' })).status, 304);
  assert.equal((await ask({ range: 'bytes=0-1' }, '/icon.png')).status, 200);
});
