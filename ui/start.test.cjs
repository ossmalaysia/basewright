// Run with node --test ui/start.test.cjs.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const source = html.slice(html.indexOf('function cannotStart('), html.indexOf('// Installable: the service worker'));
const json = (body, status = 200) => () => Promise.resolve(Response.json(body, {status}));

async function open(answer, {gate = false, online = true, hooks} = {}) {
  const calls = [], main = {textContent: '', replaceChildren(...shown) {main.shown = shown}};
  const showing = () => (main.shown || []).join();
  const stop = name => () => {calls.push(name); return Promise.reject(new Error('stop'))};
  const context = vm.createContext({
    A: '/api/v1', fetch: answer, main, navigator: {onLine: online}, offlineBanner: {},
    $: (tag, props, text) => ({tag, ...props, text}), ui: {appBanner() {}, skeleton: () => 'loading'}, isPhone: () => true,
    screenTiming: {session: value => calls.push('session ' + value)},
    gateSignIn() {calls.push('gate'); return gate},
    location: {hash: '#/Task/1', reload: () => calls.push('reload'), replace: url => calls.push(url)},
    setupAdmin: stop('setup'), signIn: stop('sign in'), api: stop('app'),
    loadFailed: (error, again) => ({tag: 'banner', text: error.message, onclick: again}), ...hooks?.(calls, showing),
  });
  vm.runInContext(source, context);
  await context.start();
  const [title, text, retry] = main.shown || [];
  return {calls, main, title: title?.text, text: text?.text, retry: retry?.onclick};
}

test('only the app itself can ask for the first admin', async () => {
  const state = {signed_in: false, setup_code_required: true, dev: false};
  assert.deepEqual((await open(json({...state, claimed: false}))).calls, ['session false', 'setup']);
  assert.deepEqual((await open(json({...state, claimed: true}))).calls, ['session false', 'sign in']);
  assert.deepEqual((await open(json({...state, claimed: true, signed_in: true}))).calls, ['session true', 'app', 'app']);
  assert.deepEqual((await open(json({...state, claimed: false, dev: true}))).calls, ['session false', 'app', 'app']);
});

test('an answer from anything else says the app is not available', async () => {
  for (const [answer, text] of [
    [json({code: 'stopped', message: 'This app is stopped'}, 503), 'This app is stopped'],
    [json({code: 'missing', message: 'No such page'}, 404), 'No such page'],
    [json({error: {code: 'internal', message: 'The database is busy'}}, 500), 'The database is busy'],
    ...[json({}), json(null), json({claimed: 'no'}), json([]), () => Promise.resolve(new Response('<h1>Bad gateway</h1>', {status: 502})),
      () => Promise.resolve(new Response(null, {status: 204}))].map(answer => [answer, 'It didn’t answer as expected. Try again in a minute.']),
  ]) {
    const page = await open(answer);
    assert.equal(page.title, 'This app isn’t available');
    assert.equal(page.text, text);
    assert.deepEqual(page.calls, ['session false']);
    assert.equal(page.main.textContent, '');
    // Past the kept page, so the host's own page can show.
    page.retry();
    assert.match(page.calls.at(-1), /^\/\?signin=\d+#\/Task\/1$/);
  }
});

test('a redirect opens the page of the sign-in gate, and says so when it can not', async () => {
  const redirect = () => Promise.resolve({type: 'opaqueredirect', json: () => Promise.reject(new SyntaxError('empty'))});
  assert.deepEqual((await open(redirect, {gate: true})).calls, ['gate']);
  const page = await open(redirect);
  assert.equal(page.title, 'This app isn’t available');
  assert.deepEqual(page.calls, ['gate', 'session false']);
});

test('without a connection the page says so and tries the kept page again', async () => {
  const page = await open(() => Promise.reject(new TypeError('Failed to fetch')), {online: false});
  assert.equal(page.title, 'You’re offline');
  page.retry();
  assert.deepEqual(page.calls, ['reload']);
});

const signedIn = json({claimed: true, signed_in: true, dev: false});

test('the page shows that it is loading until the app answers, but not behind the sign-in', async () => {
  const seen = [];
  await open(signedIn, {hooks: (calls, showing) => ({
    fetch: () => {seen.push(showing()); return signedIn()},
    api: () => {seen.push(showing()); return Promise.reject(new Error('stop'))},
  })});
  assert.deepEqual(seen, ['loading', 'loading', 'loading']);
  seen.length = 0;
  await open(json({claimed: true, signed_in: false, dev: false}), {hooks: (calls, showing) => ({
    signIn: () => {seen.push(showing()); return Promise.resolve()},
    api: () => {seen.push(showing()); return Promise.reject(new Error('stop'))},
  })});
  assert.deepEqual(seen, ['', 'loading', 'loading']);
});

test('what does not depend on another answer is asked for at the same time', async () => {
  const rounds = [];
  let waiting = [];
  const ask = (path, answer) => new Promise(resolve => {
    waiting.push(path);
    if (waiting.length === 1) setImmediate(() => {rounds.push(waiting.sort()); waiting = []});
    setImmediate(() => setImmediate(() => resolve(answer)));
  });
  const {calls} = await open(signedIn, {hooks: calls => ({
    api: (method, path) => ask(path, {'/whoami': {scope: 'build', actor: 'ali'}, '/meta': {entities: {Task: {}}}}[path] || {items: [{layout: 'table'}]}),
    startLive: () => ask('/live'), route: () => calls.push('route'),
    can: () => true, applyDesign() {}, syncOpenAppBanner() {}, poll() {}, seedInbox() {}, inboxRefresh: {wake() {}},
    isSummaryView: () => false, language: 'en', liveSignedOut: false, calZones: new Map(), hasAutos: false,
  })});
  assert.deepEqual(rounds, [['/meta', '/whoami'], ['/automations', '/live', '/views']]);
  assert.deepEqual(calls, ['session true', 'route']);
});

test('a fault of the server at the start can be tried again', async () => {
  const page = await open(signedIn);
  const [shown] = page.main.shown;
  assert.equal(shown.text, 'stop');
  shown.onclick();
  assert.equal(page.calls.at(-1), 'reload');
});

test('search does nothing until the app is there', () => {
  const start = html.indexOf('function palette()');
  const opened = [];
  const context = vm.createContext({meta: undefined, overlays: [], ui: {input: () => opened.push('search')}});
  vm.runInContext(html.slice(start, html.indexOf('// mcp-shared:end', start)), context);
  context.palette();
  assert.deepEqual(opened, []);
});
