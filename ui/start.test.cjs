// Run with node --test ui/start.test.cjs.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const source = html.slice(html.indexOf('function cannotStart('), html.indexOf('// Installable: the service worker'));
const json = (body, status = 200) => () => Promise.resolve(Response.json(body, {status}));

async function open(answer, {gate = false, online = true} = {}) {
  const calls = [], main = {textContent: '', replaceChildren(...shown) {main.shown = shown}};
  const stop = name => () => {calls.push(name); return Promise.reject(new Error('stop'))};
  const context = vm.createContext({
    A: '/api/v1', fetch: answer, main, navigator: {onLine: online}, offlineBanner: {},
    $: (tag, props, text) => ({tag, ...props, text}), ui: {appBanner() {}},
    screenTiming: {session: value => calls.push('session ' + value)},
    gateSignIn() {calls.push('gate'); return gate},
    location: {hash: '#/Task/1', reload: () => calls.push('reload'), replace: url => calls.push(url)},
    setupAdmin: stop('setup'), signIn: stop('sign in'), api: stop('app'),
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
  assert.deepEqual((await open(json({...state, claimed: true, signed_in: true}))).calls, ['session true', 'app']);
  assert.deepEqual((await open(json({...state, claimed: false, dev: true}))).calls, ['session false', 'app']);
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
