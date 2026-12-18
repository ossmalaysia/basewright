// Run with node --test ui/sw-push.test.cjs.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const source = fs.readFileSync(`${__dirname}/sw.js`, 'utf8');
const notice = n => ({id: `n${n}`, title: `Notice ${n}`, body: `Body ${n}`, url: `#/Record/${n}`, created_at: new Date(n * 1000).toISOString()});
const unread = (...ns) => ({items: ns.map(notice), unread: ns.length, read: 0, more: false});
const copy = value => JSON.parse(JSON.stringify(value));

function worker({host = 'fcm.googleapis.com', storage = new Map()} = {}) {
  const listeners = {}, open = new Map(), shown = [], calls = [], messages = [], windows = [];
  let answer = unread(), timer, rejectShow = false;
  const self = {
    location: {origin: 'https://example.org'},
    addEventListener(type, fn) { listeners[type] = fn; },
    registration: {
      pushManager: {getSubscription: async () => ({endpoint: `https://${host}/endpoint`})},
      getNotifications: async () => [...open.values()],
      async showNotification(title, options) {
        if (rejectShow) { rejectShow = false; throw Error('could not show'); }
        const n = {title, ...copy(options), close: () => { if (open.get(n.tag) === n) open.delete(n.tag); }};
        shown.push(n);
        open.set(n.tag, n);
      }
    },
    clients: {
      matchAll: async ({includeUncontrolled}) => includeUncontrolled ? [] : [{postMessage: data => messages.push(copy(data))}],
      openWindow: async url => windows.push(url)
    }
  };
  vm.runInNewContext(source, {self, URL, Response, AbortController, location: self.location,
    setTimeout(fn, ms) { assert.equal(ms, 5000); timer = fn; return fn; }, clearTimeout() { timer = null; },
    caches: {
      match: async (key, opts) => storage.get(opts?.cacheName)?.get(key)?.clone(),
      async open(name) {
        if (!storage.has(name)) storage.set(name, new Map());
        const entries = storage.get(name);
        return {match: async key => entries.get(key)?.clone(), put: async (key, r) => entries.set(key, r.clone())};
      }
    },
    async fetch(url, options) {
      calls.push({url, options});
      if (typeof answer === 'function') return answer(options);
      return Response.json(answer);
    }
  });
  const dispatch = (type, event) => {
    let work;
    listeners[type]({...event, waitUntil(p) { work = p; }});
    return work;
  };
  const dispatchWithWork = (type, event) => {
    const work = dispatch(type, event);
    assert.ok(work, `${type} must call waitUntil`);
    return work;
  };
  return {open, shown, calls, messages, windows, storage, dispatch, answer: value => { answer = value; },
    timeout: () => timer(), failShow: () => { rejectShow = true; },
    push(n) {
      const {created_at, ...data} = notice(n);
      return dispatchWithWork('push', {data: {json: () => data}});
    },
    notices: () => dispatchWithWork('message', {origin: self.location.origin, data: {type: 'notices'}}),
    click: notification => dispatchWithWork('notificationclick', {notification})};
}

test('a read push closes stale pop-ups and still tells the windows', async () => {
  const w = worker();
  w.answer(unread(1));
  await w.push(1);
  w.answer(unread());
  await w.push(1);
  assert.equal(w.shown.length, 1);
  assert.equal(w.open.size, 0);
  assert.deepEqual(w.messages, [{type: 'notification'}, {type: 'notification'}]);
  const {url, options: {signal, ...options}} = w.calls[0];
  assert.equal(url, '/api/v1/notifications?unread=1&limit=200');
  assert.deepEqual(copy(options), {credentials: 'same-origin', cache: 'no-store', redirect: 'manual'});
  assert.ok(signal instanceof AbortSignal);
});

test('only Apple gets a silent pop-up for a read push', async () => {
  for (const host of ['push.apple.com', 'web.push.apple.com', 'fakepush.apple.com', 'push.apple.com.example.org']) {
    const w = worker({host});
    await w.push(1);
    if (host === 'push.apple.com' || host === 'web.push.apple.com') {
      assert.equal(w.open.get('n1').silent, true);
    } else assert.equal(w.shown.length, 0);
    assert.deepEqual(w.messages, [{type: 'notification'}]);
  }
});

test('offline, redirects, 401, bad JSON and missing items fall back to the push', async () => {
  for (const answer of [() => { throw Error('offline'); }, () => ({ok: false, type: 'opaqueredirect'}),
    () => new Response(null, {status: 302}), () => new Response(null, {status: 401}),
    () => new Response('<html>'), () => Response.json({items: {}})]) {
    const w = worker();
    w.answer(answer);
    await w.push(1);
    const n = w.open.get('n1');
    assert.equal(n.title, 'Notice 1');
    assert.equal(n.body, 'Body 1');
    assert.deepEqual(n.data, {url: '#/Record/1', id: 'n1'});
    assert.equal(n.icon, '/assets/icon.png?v=5');
    assert.equal(n.badge, '/assets/badge.png?v=5');
    assert.ok(!n.silent);
    assert.deepEqual(w.messages, [{type: 'notification'}]);
  }
});

test('a stalled inbox check is aborted and still shows the push', async () => {
  const w = worker();
  let start;
  const started = new Promise(resolve => { start = resolve; });
  w.answer(({signal}) => new Promise((resolve, reject) => {
    signal.addEventListener('abort', () => reject(signal.reason), {once: true});
    start();
  }));
  const work = w.push(1);
  await Promise.race([started, work]);
  assert.equal(w.calls.length, 1);
  w.timeout();
  await work;
  assert.ok(w.open.has('n1'));
});

test('first run only announces the pushed item, then two fresh items show oldest first', async () => {
  const w = worker();
  w.answer(unread(3, 2, 1));
  await w.push(3);
  assert.deepEqual(w.shown.map(n => n.tag), ['n3']);
  w.open.get('n3').close();
  const next = worker({storage: w.storage});
  assert.ok(w.storage.has('basewright-notices'));
  next.answer(unread(5, 4, 3, 2, 1));
  await next.push(5);
  assert.deepEqual(next.shown.map(n => n.tag), ['n4', 'n5']);
  for (const n of [...next.open.values()]) n.close();
  await next.push(5);
  assert.equal(next.shown.length, 2, 'dismissed notices stay dismissed across pushes');
  await next.push(2);
  assert.equal(next.shown.at(-1).tag, 'n2', 'an older unread push still counts on its own');
});

test('a push never includes an in-app download in a pop-up or summary', async () => {
  const w = worker();
  w.answer(unread(1));
  await w.push(1);
  const answer = unread(5, 4, 3, 2, 1);
  answer.items[1].entity = '_download';
  w.answer(answer);
  await w.push(5);
  const summary = w.open.get('basewright-summary');
  assert.equal(summary.title, '4 new notifications');
  assert.deepEqual(summary.data.ids, ['n5', 'n3', 'n2', 'n1']);
  assert.equal(summary.body, 'Notice 5\nNotice 3\nNotice 2');
  w.answer({items: [notice(7), {...notice(6), entity: '_download'}], more: false});
  await w.push(7);
  assert.deepEqual([...w.open.keys()], ['n7']);
});

test('five unread items form one summary with newest titles first', async () => {
  const w = worker();
  w.answer(unread(1));
  await w.push(1);
  w.answer(unread(5, 4, 3, 2, 1));
  await w.push(5);
  assert.deepEqual([...w.open.keys()], ['basewright-summary']);
  const n = w.open.get('basewright-summary');
  assert.equal(n.title, '5 new notifications');
  assert.equal(n.body, 'Notice 5\nNotice 4\nNotice 3');
  assert.deepEqual(n.data, {url: '#/Notifications', ids: ['n5', 'n4', 'n3', 'n2', 'n1']});
  assert.equal(n.renotify, true);
  await w.push(4);
  assert.equal(w.shown.length, 2, 'the summary already covers the push');
  await w.click(n);
  assert.deepEqual(w.windows, ['/#/Notifications']);
  assert.equal(w.calls.length, 3, 'clicking the summary marks nothing read');
});

test('a push click opens the window while marking it read is pending', async () => {
  const w = worker();
  w.answer(unread(1));
  await w.push(1);
  let finishRead, finished = false;
  w.answer(() => new Promise(resolve => { finishRead = resolve; }));
  const work = w.click(w.open.get('n1')).then(() => { finished = true; });
  await new Promise(setImmediate);
  assert.deepEqual(w.windows, ['/#/Record/1']);
  assert.deepEqual(copy(w.calls.at(-1)), {url: '/api/v1/notifications/n1/read', options: {method: 'POST', credentials: 'same-origin'}});
  assert.equal(finished, false);
  finishRead();
  await work;
});

test('a burst is processed in order and ends as one summary', async () => {
  const w = worker();
  const work = [];
  for (let n = 1; n <= 5; n++) work.push(w.push(n));
  w.answer(unread(5, 4, 3, 2, 1));
  await Promise.all(work);
  assert.deepEqual([...w.open.keys()], ['basewright-summary']);
  assert.deepEqual(w.open.get('basewright-summary').data.ids, ['n5', 'n4', 'n3', 'n2', 'n1']);
  assert.equal(w.messages.length, 5);
});

test('a truncated list keeps an unknown open notice and shows an unknown push', async () => {
  const w = worker();
  w.answer(unread(1));
  await w.push(1);
  w.answer({...unread(3), more: true});
  await w.notices();
  assert.ok(w.open.has('n1'));
  w.answer({...unread(1), more: true});
  await w.push(2);
  assert.deepEqual([...w.open.keys()], ['n1', 'n2']);
  assert.equal(w.open.get('n2').title, 'Notice 2');
});

test('grouping freshly unread notices leaves unknown singles in place', async () => {
  const w = worker();
  w.answer(unread(1));
  await w.push(1);
  w.answer({...unread(5, 4, 3, 2), more: true});
  await w.push(5);
  assert.ok(w.open.has('n1'));
  assert.deepEqual(w.open.get('basewright-summary').data.ids, ['n5', 'n4', 'n3', 'n2']);
});

test('page messages skip an empty tray, close read singles and keep them on failure', async () => {
  const w = worker();
  await w.notices();
  assert.equal(w.calls.length, 0);
  w.answer(unread(1));
  await w.push(1);
  w.answer(() => new Response(null, {status: 401}));
  await w.notices();
  assert.ok(w.open.has('n1'));
  w.answer(unread(2));
  await w.notices();
  assert.equal(w.open.size, 0);
  assert.equal(w.shown.length, 1);
});

test('page messages from another origin are ignored', async () => {
  const w = worker();
  w.answer(unread(1));
  await w.push(1);
  w.answer(unread());

  const work = w.dispatch('message', {origin: 'https://other.example.org', data: {type: 'notices'}});
  assert.equal(work, undefined);
  assert.equal(w.calls.length, 1);
  assert.ok(w.open.has('n1'));
});

test('page messages shrink a summary quietly and split it into quiet singles', async () => {
  const w = worker();
  w.answer(unread(1));
  await w.push(1);
  w.answer(unread(5, 4, 3, 2, 1));
  await w.push(5);
  w.answer(unread(6, 4, 3, 2, 1));
  await w.notices();
  const n = w.open.get('basewright-summary');
  assert.equal(n.title, '4 new notifications');
  assert.deepEqual(n.data.ids, ['n4', 'n3', 'n2', 'n1']);
  assert.equal(n.silent, true);
  assert.ok(!n.renotify);
  w.answer(unread(6, 4, 2));
  await w.notices();
  assert.deepEqual([...w.open.keys()], ['n2', 'n4']);
  assert.ok([...w.open.values()].every(n => n.silent));
  w.answer(unread());
  await w.notices();
  assert.equal(w.open.size, 0);
});

test('a failed show still tells the windows and does not break the queue', async () => {
  const w = worker();
  w.answer(unread(2, 1));
  w.failShow();
  await Promise.all([w.push(1), w.push(2), w.notices()]);
  assert.ok(w.open.has('n2'));
  assert.equal(w.messages.length, 2);
});


test('a push remembers notifications announced before the rename', async () => {
  const old = Response.json({at: notice(1).created_at, ids: ['n1']});
  const storage = new Map([['keelson-notices', new Map([['/keelson-notices', old]])]]);
  const w = worker({storage});
  w.answer(unread(2, 1));
  await w.push(2);
  assert.deepEqual(w.shown.map(n => n.tag), ['n2']);
  const state = await storage.get('basewright-notices').get('/basewright-notices').json();
  assert.deepEqual(state.ids, ['n1', 'n2']);
});
