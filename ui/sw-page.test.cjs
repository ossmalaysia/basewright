// The kept page of the service worker: when it is loaded again and when it isn't.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const source = fs.readFileSync(`${__dirname}/sw.js`, 'utf8');

// A server with one page. `strip` names the headers that something in between takes off.
function browser(strip = []) {
  const listeners = {}, cache = new Map(), asked = [], messages = [];
  const server = {page: 'one'};
  const self = {
    location: {origin: 'https://example.org'},
    addEventListener(type, fn) { listeners[type] = fn; },
    clients: {matchAll: async () => [{postMessage: data => messages.push(data.type)}]}
  };
  vm.runInNewContext(source, {self, URL, Headers, Response, location: self.location,
    Request: class { constructor(r, options) { Object.assign(this, r, options); } },
    caches: {open: async () => ({match: async key => cache.get(key)?.clone(), put: async (key, r) => { cache.set(key, r); }})},
    async fetch(r) {
      const tag = `"${server.page}"`, same = r.headers.get('If-None-Match') === tag;
      asked.push(same ? 304 : 200);
      const headers = new Headers({'ETag': tag, 'X-Page-Tag': tag});
      for (const name of strip) headers.delete(name);
      return new Response(same ? null : server.page, {status: same ? 304 : 200, headers});
    }
  });
  return {server, asked, messages, async open() {
    let answer; const work = [];
    listeners.fetch({request: {method: 'GET', mode: 'navigate', url: 'https://example.org/', headers: new Headers()},
      waitUntil: p => work.push(p), respondWith: p => { answer = p; }});
    const text = await (await answer).text();
    await Promise.all(work);
    return text;
  }};
}

for (const strip of [[], ['ETag'], ['X-Page-Tag']]) {
  test(`an unchanged page is loaded once${strip.length ? `, also without ${strip}` : ''}, and a new one is announced`, async () => {
    const b = browser(strip);
    for (let i = 0; i < 3; i++) assert.equal(await b.open(), 'one');
    assert.deepEqual(b.asked, [200, 304, 304]);
    assert.deepEqual(b.messages, []);
    b.server.page = 'two';
    assert.equal(await b.open(), 'one');
    assert.deepEqual(b.messages, ['update-available']);
    assert.equal(await b.open(), 'two');
    assert.deepEqual(b.asked.slice(3), [200, 304]);
  });
}

test('without any tag the page is compared, and only a new one is announced', async () => {
  const b = browser(['ETag', 'X-Page-Tag']);
  for (let i = 0; i < 2; i++) assert.equal(await b.open(), 'one');
  assert.deepEqual([b.asked, b.messages], [[200, 200], []]);
  b.server.page = 'two';
  await b.open();
  assert.deepEqual(b.messages, ['update-available']);
});
