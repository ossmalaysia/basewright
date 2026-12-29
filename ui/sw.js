// Basewright's service worker (served at /sw.js, see crates/basewright-core/src/pwa.rs).
// It keeps the app shell so the installed app can open offline. It also
// remembers which notifications this device announced. Business data, sign-in,
// documents and files go straight to the server.
const SHELL = 'basewright-shell-__VERSION__-swr1';
const FILES = ['/', '/manifest.webmanifest', '/assets/icon.png?v=5', '/assets/icon-512.png?v=5', '/assets/icon-maskable-512.png?v=5', '/assets/badge.png?v=5'];
const NETWORK_ONLY = ['/api/', '/mcp', '/oauth/', '/auth/', '/sw.js', '/app-icon.png', '/documents', '/files'];

self.addEventListener('install', e => {
  e.waitUntil(caches.open(SHELL).then(c => c.addAll(FILES)).then(() => self.skipWaiting()));
});

self.addEventListener('activate', e => {
  e.waitUntil(caches.keys().then(ks => Promise.all(ks.filter(k => k.startsWith('keelson-shell-') || (k.startsWith('basewright-shell-') && k !== SHELL)).map(k => caches.delete(k)))).then(() => self.clients.claim()));
});

// A server in between, such as Cloudflare, can take the ETag off the page. The app sends the same value a second time.
const tagOf = r => r.headers.get('X-Page-Tag') || r.headers.get('ETag');

self.addEventListener('fetch', e => {
  const r = e.request, u = new URL(r.url);
  if (r.method !== 'GET' || u.origin !== location.origin || NETWORK_ONLY.some(p => u.pathname.startsWith(p))) return;
  // the page asked to load past the kept copy (`/?signin=`): a sign-in gate in front of the site
  // must get the chance to show its own page, so this load goes to the network as it is
  if (r.mode === 'navigate' && u.searchParams.has('signin')) return;
  if (r.mode === 'navigate' && u.pathname === '/') {
    const cached = caches.open(SHELL).then(c => c.match('/'));
    const fresh = cached.then(async old => {
      // Cache Storage does not perform HTTP revalidation itself. Send its
      // validator explicitly; the browser may also merge an HTTP-cache 304.
      const headers = new Headers(r.headers);
      if (old && tagOf(old)) headers.set('If-None-Match', tagOf(old));
      const res = await fetch(new Request(r, { headers, cache: 'no-cache' }));
      if (res.status === 304 && old) return old;
      if (res.ok) {
        // `old` itself is being read by the browser already, so its text comes from a second copy.
        const changed = old && (tagOf(old) && tagOf(res)
          ? tagOf(old) !== tagOf(res)
          : await (await (await caches.open(SHELL)).match('/')).text() !== await res.clone().text());
        await (await caches.open(SHELL)).put('/', res.clone());
        if (changed) {
          const clients = await self.clients.matchAll({ type: 'window' });
          clients.forEach(c => c.postMessage({ type: 'update-available' }));
        }
      }
      return res;
    });
    e.waitUntil(fresh.then(() => {}, () => {}));
    e.respondWith(cached.then(old => old || fresh));
    return;
  }
  if (u.pathname === '/manifest.webmanifest') {
    e.respondWith(fetch(r).then(async res => {
      if (res.ok) await (await caches.open(SHELL)).put(u.pathname, res.clone());
      return res;
    }).catch(() => caches.match(u.pathname)));
    return;
  }
  if (FILES.includes(u.pathname + u.search)) e.respondWith(caches.match(r).then(m => m || fetch(r)));
});

// The notification's picture: the installed app's own icon, the first `any` icon of the
// manifest (the app's square logo when it has one), else Basewright's. Never fails.
const appIcon = () => caches.match('/manifest.webmanifest').then(r => r ? r.json() : null).then(m => {
  const i = ((m && m.icons) || []).find(i => i && typeof i.src === 'string' && (i.purpose || 'any').split(' ').includes('any'));
  return i && i.src.startsWith('/') && !i.src.startsWith('//') ? i.src : '/assets/icon.png?v=5';
}).catch(() => '/assets/icon.png?v=5');

// Pushes share a topic. The payload is { id, title, body, url }. The unread
// list tells us what to announce and which open pop-ups to close.
const NOTICES = 'basewright-notices', SUMMARY = 'basewright-summary';
const LEGACY_NOTICES = 'keelson-notices', LEGACY_SUMMARY = 'keelson-summary';
let noticeWork = Promise.resolve();
function queueNotice(e, work) {
  e.waitUntil(noticeWork = noticeWork.then(work).catch(() => {}));
}

async function unreadNotices() {
  const controller = new AbortController(), timer = setTimeout(() => controller.abort(), 5000);
  try {
    const r = await fetch('/api/v1/notifications?unread=1&limit=200', {
      credentials: 'same-origin', cache: 'no-store', redirect: 'manual', signal: controller.signal
    });
    if (!r.ok || r.type === 'opaqueredirect') return null;
    const { items, more } = await r.json();
    // A push for a different record must not announce private in-app download notices.
    if (Array.isArray(items)) return { items: new Map(items.filter(n => n.entity !== '_download').map(n => [n.id, n])), more: more === true };
  } catch (e) {} finally { clearTimeout(timer); }
  return null;
}

async function rememberedNotices() {
  try {
    const cache = await caches.open(NOTICES), saved = await cache.match('/' + NOTICES);
    const old = saved ? null : await caches.match('/' + LEGACY_NOTICES, {cacheName: LEGACY_NOTICES});
    const state = await (saved || old)?.json();
    if (Array.isArray(state?.ids)) {
      if (old) {
        try { await cache.put('/' + NOTICES, Response.json(state)); } catch (e) {}
      }
      return state;
    }
  } catch (e) {}
  return { at: '', ids: [] };
}

async function rememberNotices({ at, ids }, announced) {
  const seen = new Set(ids);
  for (const n of announced) {
    if (!n.id) continue;
    seen.delete(n.id);
    seen.add(n.id);
    if (n.created_at > at) at = n.created_at;
  }
  try {
    const cache = await caches.open(NOTICES);
    await cache.put('/' + NOTICES, new Response(JSON.stringify({ at, ids: [...seen].slice(-200) })));
  } catch (e) {}
}

async function showingNotices() {
  const open = await self.registration.getNotifications();
  const summary = tag => open.find(n => n.tag === tag && Array.isArray(n.data?.ids));
  return {
    singles: open.filter(n => n.data?.id),
    summary: summary(SUMMARY) || summary(LEGACY_SUMMARY)
  };
}

// Android draws the small status-bar badge from transparency only.
async function showNotice(title, options) {
  await self.registration.showNotification(title, { icon: await appIcon(), badge: '/assets/badge.png?v=5', ...options });
}

function showSingle(n, silent = false) {
  return showNotice(n.title || 'New notification', {
    body: n.body || '', tag: n.id || undefined, data: { url: n.url || '', id: n.id || '' }, silent
  });
}

async function reconcileNotices({ singles, summary }, { items, more }, fresh, announced) {
  const covered = (summary?.data.ids || []).filter(id => items.has(id) || more);
  const visible = new Map();
  for (const n of singles) {
    if (items.has(n.data.id)) visible.set(n.data.id, n);
    else if (!more) n.close();
  }
  const freshIds = new Set(fresh?.map(n => n.id));
  const pending = new Set([...covered, ...freshIds]);
  if (fresh) for (const id of visible.keys()) pending.add(id);
  // A truncated list may omit a summary member. Keep it grouped until we know its details.
  if (pending.size > 3 || covered.some(id => !items.has(id))) {
    if (!summary || freshIds.size || covered.length !== summary.data.ids.length || pending.size !== covered.length) {
      const ids = [...items.keys()].filter(id => pending.has(id)).concat([...pending].filter(id => !items.has(id)));
      await showNotice(`${ids.length} new notifications`, {
        body: ids.slice(0, 3).map(id => items.get(id)?.title).filter(Boolean).join('\n'),
        tag: SUMMARY, data: { url: '#/Notifications', ids }, renotify: freshIds.size > 0, silent: freshIds.size === 0
      });
      if (summary?.tag === LEGACY_SUMMARY) summary.close();
      if (freshIds.size) announced.push(...fresh.slice().reverse());
    }
    for (const [id, n] of visible) if (pending.has(id)) n.close();
    return;
  }
  for (const n of [...items.values()].reverse()) {
    if (freshIds.has(n.id)) {
      await showSingle(n);
      announced.push(n);
    } else if (covered.includes(n.id) && !visible.has(n.id)) await showSingle(n, true);
  }
  summary?.close();
}

async function applePush() {
  try {
    const sub = await self.registration.pushManager.getSubscription();
    return sub && /(^|\.)push\.apple\.com$/.test(new URL(sub.endpoint).hostname);
  } catch (e) { return false; }
}

async function receivePush(d) {
  const inbox = await unreadNotices(), state = await rememberedNotices(), announced = [];
  try {
    if (!inbox || !d.id) {
      await showSingle(d);
      announced.push(d);
      return;
    }
    const open = await showingNotices();
    const seen = new Set([...state.ids, ...open.singles.map(n => n.data.id), ...(open.summary?.data.ids || [])]);
    const fresh = [...inbox.items.values()].filter(n => !seen.has(n.id) && (n.id === d.id || (state.at && n.created_at >= state.at)));
    await reconcileNotices(open, inbox, fresh, announced);
    if (inbox.more && !inbox.items.has(d.id)) {
      await showSingle(d);
      announced.push(d);
    // Apple cancels subscriptions whose pushes show nothing. The topic leaves just one push waiting offline.
    } else if (!fresh.length && await applePush()) await showSingle(d, true);
  } finally {
    if (announced.length) await rememberNotices(state, announced);
  }
}

self.addEventListener('push', e => queueNotice(e, async () => {
  try {
    let d;
    try { d = e.data?.json() || {}; } catch (x) { d = { title: e.data?.text() }; }
    await receivePush(d);
  } finally {
    const clients = await self.clients.matchAll({ type: 'window' });
    clients.forEach(c => c.postMessage({ type: 'notification' }));
  }
}));

self.addEventListener('message', e => {
  if (e.origin !== self.location.origin || e.data?.type !== 'notices') return;
  queueNotice(e, async () => {
    const open = await showingNotices();
    if (!open.singles.length && !open.summary?.data.ids.length) return;
    const inbox = await unreadNotices();
    if (inbox) await reconcileNotices(open, inbox);
  });
});

// A click opens the record the notification is about (in an open window if there is one) and marks it read.
self.addEventListener('notificationclick', e => {
  e.notification.close();
  const d = e.notification.data || {}, u = d.url || '';
  const target = u.startsWith('#') ? '/' + u : u.startsWith('/') && !u.startsWith('//') ? u : '/';
  const read = d.id ? fetch('/api/v1/notifications/' + encodeURIComponent(d.id) + '/read', { method: 'POST', credentials: 'same-origin' }).catch(() => {}) : Promise.resolve();
  const open = self.clients.matchAll({ type: 'window', includeUncontrolled: true }).then(cs => {
    const c = cs.find(x => new URL(x.url).origin === location.origin);
    if (c) return c.focus().then(w => (w || c).postMessage({ type: 'open', url: target }));
    return self.clients.openWindow(target);
  });
  e.waitUntil(Promise.all([read, open]));
});
