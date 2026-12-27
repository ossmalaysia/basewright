// The page that leads an owner from an empty app to the first version an assistant made.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(__dirname + '/index.html', 'utf8');
const source = html.slice(html.indexOf('// first-app:start'), html.indexOf('// first-app:end'));

const empty = {empty: true, title: 'Orchard Dental', address: 'https://orchard.example.com/mcp', public: true, connections: [], version: null};
const claude = (more = {}) => ({name: 'Claude', can_build: true, started: false, ...more});
const version = (id = 'chg_1', more = {}) => ({id, summary: 'First', base_version: 0, created_by: 'mei', mine: true, removes: [], contents: {
  title: 'Orchard Dental',
  records: [{title: 'Repair job', fields: ['Bike', 'Price'], steps: ['booked', 'in_repair']}, {title: 'Payment', fields: ['Amount'], steps: []}, {title: 'Note', fields: ['Text'], steps: []}],
  people: [
    {title: 'Mechanic', sees: [{record: 'Repair job', some: true}], adds: [{record: 'Repair job', some: false}], changes: [{record: 'Repair job', some: true, except: ['Price']}], deletes: [], hidden: [{record: 'Payment'}, {record: 'Repair job', fields: ['Price']}]},
    {title: 'Counter', sees: [{record: 'Payment', some: false}], adds: [{record: 'Payment', some: false}], changes: [{record: 'Payment', some: false}], deletes: [{record: 'Payment', some: false}], hidden: []},
  ],
  open: ['Note'], public: [{record: 'Repair job', field: 'Photo'}],
  rules: [{record: 'Payment', says: 'The amount must be more than zero'}, {record: 'Customer', once: ['Phone', 'Name']}, {record: 'Visit', apart: ['Dentist']}, {record: 'Repair job', step: 'Hand over', only: ['Counter']}, {record: 'Repair job', step: 'Mark ready', says: 'Fill in the price first'}],
  other: [{part: 'automations'}, {record: 'Payment', part: 'send'}],
}, ...more});

class Node {
  constructor(tag, cls = '', children = [], attrs = {}) {
    Object.assign(this, {tag, className: cls, children: [], attrs: {...attrs}, dataset: {}, listeners: {}, classList: {add() {}}, hidden: false, isConnected: true});
    this.append(...[children].flat());
  }
  append(...more) { this.children.push(...more.flat().filter(x => x != null)) }
  replaceChildren(...more) { this.children = []; this.append(...more) }
  setAttribute(k, v) { this.attrs[k] = v }
  addEventListener(name, f) { this.listeners[name] = f }
  get childElementCount() { return this.children.length }
  get textContent() { return this.children.map(c => c instanceof Node ? c.textContent : String(c)).join('') }
  set textContent(text) { this.children = [text] }
  all(want) { return this.children.flatMap(c => c instanceof Node ? [...(want(c) ? [c] : []), ...c.all(want)] : []) }
  querySelector() { return null }
  contains(node) { return node === this || this.all(n => n === node).length > 0 }
  focus() { this.focused = true }
  scrollIntoView() {}
}

/** Opens the page with `answers`, one for each time it asks how far things are; the last one stays. */
async function open(answers, {setup = true, phone = false, refuse, saved = {}, entities = {}} = {}) {
  const asked = [], sent = [], copied = [], timers = [], store = {...saved}, seen = {started: 0, refreshed: 0, routed: 0};
  let turn = 0;
  const el = (tag, cls, children, attrs) => new Node(tag, cls, children, attrs);
  const text = (t, name) => t?.replaceAll('{name}', () => name ?? '{name}');
  const main = new Node('main'), body = new Node('body'), document = {hidden: false, activeElement: body, body, addEventListener(name, f) { this[name] = f }};
  const h = vm.createContext({
    ui: {
      el, icon: name => el('svg', name), toast() {}, pageHeader: ({title}) => el('header', '', title), link: ({href, label}) => Object.assign(el('a', '', label), {href}),
      banner: ({title, text, tone, action}) => el('div', 'banner ' + tone, [title, ' ', text, action]), card: ({title, body, footer}) => el('div', 'card', [title, body, footer]),
      button: ({label, labelName, href, onClick}) => { const b = el(href ? 'a' : 'button', '', text(label, labelName)); b.href = href; b.onclick = onClick; return b },
      busy: (_, work) => work(), formError: box => ({set(e) { box.textContent = e }, clear() { box.children = [] }}),
    },
    uiText: text, humanEnum: x => x.replaceAll('_', ' '), $: tag => el(tag), main, document, meta: {setup, app: {title: 'Orchard Dental'}, entities}, ttl: el('h1'),
    ls: {get: k => store[k], set: (k, v) => { store[k] = v }}, history: {replaceState: (a, b, to) => { seen.at = to }}, location: {origin: 'https://orchard.example.com'},
    navigator: {userAgent: phone ? 'Android' : 'X11', clipboard: {writeText: async t => { copied.push(t) }}},
    setTimeout: (f, ms) => timers.push({f, ms}), clearTimeout() {}, Date, JSON, Object, String,
    start: async () => { seen.started++ }, refresh: async () => { seen.refreshed++ }, route: async () => { seen.routed++ },
    api: async (method, path, data) => {
      if (path === '/templates') return {items: []};
      if (method === 'POST') { sent.push([path, JSON.parse(JSON.stringify(data))]); if (refuse) throw Error(refuse); return {} }
      if (path !== '/first-app') return {contract: 'basewright: 1'};
      asked.push(path);
      const now = answers[Math.min(turn++, answers.length - 1)];
      if (now instanceof Error) throw now;
      return structuredClone(now);
    },
  });
  vm.runInContext(source, h);
  await h.firstApp();
  const step = () => main.all(n => n.className.includes('first-step ')).findIndex(n => n.className.includes('is-now')) + 1;
  return {
    h, main, asked, sent, copied, timers, store, seen, step, document,
    says: () => main.textContent,
    find: label => main.all(n => ['a', 'button'].includes(n.tag) && n.textContent === label)[0],
    choose: id => main.all(n => n.attrs.value === id)[0].onchange(),
    later: async () => { await timers.at(-1).f() },
  };
}

test('step 1 opens Claude with the name and address of the app filled in', async () => {
  const p = await open([empty]);
  assert.equal(p.step(), 1);
  const link = p.find('Connect Claude');
  assert.equal(link.href, 'https://claude.ai/customize/connectors?modal=add-custom-connector&connectorName=Orchard%20Dental&connectorUrl=https%3A%2F%2Forchard.example.com%2Fmcp');
  assert.deepEqual([link.target, link.rel], ['_blank', 'noopener']);
  assert.match(p.find('Open this for your company').href, /^https:\/\/claude\.ai\/admin-settings\/connectors\?modal=add-custom-connector&/);
});

test('choosing ChatGPT shows what to copy, and is remembered', async () => {
  const p = await open([empty]);
  p.choose('chatgpt');
  assert.equal(p.find('Open ChatGPT').href, 'https://chatgpt.com/plugins');
  assert.match(p.says(), /Orchard Dental.*https:\/\/orchard\.example\.com\/mcp.*Choose OAuth/s);
  assert.equal(p.store['basewright.assistant'], 'chatgpt');
  assert.ok((await open([empty], {saved: p.store})).find('Open ChatGPT'));
});

test('an address the internet cannot reach leads to Claude Code instead', async () => {
  const p = await open([{...empty, public: false, address: 'http://localhost:8080/mcp'}]);
  assert.match(p.says(), /claude mcp add --transport http basewright http:\/\/localhost:8080\/mcp/);
  assert.equal(p.find('Connect Claude'), undefined);
  assert.equal(p.main.all(n => n.tag === 'input').length, 0, 'there is nothing to choose between');
  const code = await open([{...empty, public: false, connections: [claude({name: 'Claude Code (basewright)'})]}], {saved: {'basewright.assistant': 'chatgpt'}});
  assert.equal(code.step(), 2, 'also after ChatGPT was chosen before');
  assert.equal(code.find('Use ChatGPT instead'), undefined);
});

test('on a phone the first step moves to a computer', async () => {
  const p = await open([empty], {phone: true});
  assert.equal(p.find('Connect Claude'), undefined);
  await p.find('Copy the link for my computer').onclick();
  assert.deepEqual(p.copied, ['https://orchard.example.com/']);
});

test('the page goes on by itself: connected, started, first version', async () => {
  const p = await open([empty, {...empty, connections: [claude()]}, {...empty, connections: [claude({started: true})]}, {...empty, connections: [claude({started: true})], version: version()}]);
  const steps = [p.step()];
  for (let i = 0; i < 3; i++) { await p.later(); steps.push(p.step()) }
  assert.deepEqual(steps, [1, 2, 3, 4]);
  assert.match(p.says(), /Step 4 of 4: Check the first version and turn it on/);
});

test('nothing is drawn again while nothing changed, so an open answer stays open', async () => {
  const p = await open([empty]);
  const before = p.main.all(n => n.tag === 'details')[0];
  await p.later();
  assert.equal(p.main.all(n => n.tag === 'details')[0], before);
});

test('a hidden page stops asking, and asks at once when it is looked at again', async () => {
  const p = await open([empty]);
  p.document.hidden = true;
  await p.later();
  assert.equal(p.timers.length, 1);
  p.document.hidden = false;
  p.document.visibilitychange();
  assert.equal(p.asked.length, 3);
});

test('it asks less often after ten minutes without news', async () => {
  const p = await open([empty]);
  assert.equal(p.timers.at(-1).ms, 3000);
  const now = Date.now();
  p.h.Date = {now: () => now + 11 * 60000};
  await p.later();
  assert.equal(p.timers.at(-1).ms, 15000);
});

test('a page left behind stops asking', async () => {
  const p = await open([empty]);
  p.main.all(n => n.tag === 'ol')[0].isConnected = false;
  await p.later();
  assert.equal(p.asked.length, 1);
});

test('the message is copied and opens in a new chat', async () => {
  const p = await open([{...empty, connections: [claude()]}]);
  const go = p.find('Copy and open Claude'), said = new URL(go.href);
  assert.equal(said.origin + said.pathname, 'https://claude.ai/new');
  await go.listeners.click();
  assert.deepEqual(p.copied, [said.searchParams.get('q')]);
  assert.match(p.copied[0], /^Use Orchard Dental to build my app\./);
});

test('an assistant we do not know by name still gets the message to copy', async () => {
  const p = await open([{...empty, connections: [claude({name: 'Helper'})]}]);
  assert.equal(p.step(), 2);
  assert.match(p.says(), /Helper is connected/);
  assert.ok(p.find('Copy the message'));
});

test('a connection for records only stays on step 1 and says how to put it right', async () => {
  const p = await open([{...empty, connections: [claude({can_build: false})]}]);
  assert.equal(p.step(), 1);
  assert.match(p.says(), /Claude is connected, but only to work with records\..*Build the app with me/s);
  assert.equal(p.find('Open Claude').href, 'https://claude.ai/customize/connectors');
});

test('a connection that may build wins over one that may not', () => {
  const h = vm.createContext({document: {addEventListener() {}}});
  vm.runInContext(source, h);
  const at = (connections, more = {}, pick = null, asked = null) => h.firstAppStep({connections, public: true, version: null, ...more}, pick, asked).step;
  assert.equal(at([claude({can_build: false}), claude({name: 'Claude Code'})]), 2);
  assert.equal(at([claude()], {}, 'chatgpt'), 1, 'the owner chose the other assistant');
  assert.equal(at([], {version: version()}), 4, 'a version waits although its connection is gone');
  assert.equal(at([claude()], {version: version()}, null, 'chg_1'), 3, 'a change was asked for');
  assert.equal(at([claude()], {version: version('chg_2')}, null, 'chg_1'), 4, 'the changed one came');
});

test('step 4 tells in plain words what the version holds', async () => {
  const says = (await open([{...empty, connections: [claude({started: true})], version: version()}])).says();
  for (const part of ['Repair jobBike, PriceSteps: booked, in repair', 'Admins, like youSee and change everything',
    'Sees: Repair job (only some)Adds: Repair jobChanges: Repair job (only some, not Price)Doesn’t see: Payment, Repair job (Price)',
    'CounterSees: PaymentAdds and changes: PaymentDeletes: Payment', 'Everyone who signs inSees, adds, changes and deletes: Note', 'Anyone, without signing inCan open: Photo (Repair job)',
    'The amount must be more than zero Payment', 'Never two with the same Phone + Name Customer', 'Never two at the same time for the same Dentist Visit', 'Hand over: only Counter Repair job', 'Mark ready: Fill in the price first Repair job',
    'This version also has: automations, send (Payment).'])
    assert.ok(says.includes(part), part);
});

test('approving turns the version on and shows what to do next', async () => {
  const p = await open([{...empty, connections: [claude({started: true})], version: version()}]);
  await p.find('Approve and turn it on').onclick();
  assert.deepEqual(p.sent, [['/changes/chg_1/approve', {base_version: 0}]]);
  assert.deepEqual([p.seen.at, p.seen.started], ['#/_ready', 1]);
});

test('an app that was started empty is refreshed instead', async () => {
  const p = await open([{...empty, connections: [claude({started: true})], version: version()}], {setup: false});
  await p.find('Approve and turn it on').onclick();
  assert.deepEqual([p.seen.started, p.seen.refreshed], [0, 1]);
});

test('a refused approval stays on the page and says why', async () => {
  const p = await open([{...empty, connections: [claude({started: true})], version: version()}], {refuse: 'The app changed since this was proposed'});
  await p.find('Approve and turn it on').onclick();
  assert.ok(p.says().includes('The app changed since this was proposed'));
  assert.deepEqual([p.seen.at, p.seen.started, p.step()], [undefined, 0, 4]);
});

test('asking for a change waits for the next version, with a way back', async () => {
  const waiting = {...empty, connections: [claude({started: true})], version: version()};
  const p = await open([waiting, waiting, {...waiting, version: version('chg_2')}]);
  p.find('Ask Claude to change it').onclick();
  await p.later();
  assert.equal(p.step(), 3);
  p.find('Back to the version I have').onclick();
  assert.equal(p.step(), 4);
  p.find('Ask Claude to change it').onclick();
  await p.later();
  assert.equal(p.step(), 4);
});

test('without roles everyone may do everything, and that is said', async () => {
  const bare = version();
  Object.assign(bare.contents, {people: [], public: [], open: ['Repair job', 'Payment', 'Note']});
  assert.ok((await open([{...empty, connections: [claude({started: true})], version: bare}])).says().includes('Everyone elseSee and change everything'));
});

test('a version from someone else says who sent it, and ticks only what happened', async () => {
  const p = await open([{...empty, connections: [], version: version('chg_1', {created_by: 'bala', mine: false, removes: ['Remove role partner']})}]);
  assert.ok(p.says().includes('bala sent this version. It isn’t live yet.'));
  assert.ok(p.says().includes('This version takes away something the app has now. Remove role partner'));
  assert.doesNotMatch(p.says(), /is connected|Message sent|Questions answered/);
  assert.equal(p.find('Ask Claude to change it'), undefined);
  assert.ok(p.find('Approve and turn it on'));
});

test('a newer version never replaces the one being read by itself', async () => {
  const one = {...empty, connections: [claude({started: true})], version: version()}, two = {...one, version: version('chg_2')};
  const p = await open([one, two]);
  await p.later();
  assert.match(p.says(), /A newer version has arrived\./);
  assert.equal(p.find('Approve and turn it on'), undefined, 'the old one can’t be turned on by mistake');
  p.find('Show it').onclick();
  await p.later();
  await p.find('Approve and turn it on').onclick();
  assert.equal(p.sent[0][0], '/changes/chg_2/approve');
});

test('it also waits when the one being read is itself a changed version', async () => {
  const one = {...empty, connections: [claude({started: true})], version: version()};
  const p = await open([one, {...one, version: version('chg_2')}, {...one, version: version('chg_3')}]);
  p.find('Ask Claude to change it').onclick();
  await p.later();
  assert.equal(p.step(), 4);
  await p.later();
  assert.ok(p.find('Show it'));
  assert.equal(p.find('Approve and turn it on'), undefined);
});

test('a version brought up to date in the meantime is shown again before it is approved', async () => {
  const one = {...empty, connections: [claude({started: true})], version: version('chg_1', {base_version: 1})};
  const p = await open([one, {...one, version: version('chg_1', {base_version: 2})}]);
  await p.later();
  p.find('Show it').onclick();
  await p.find('Approve and turn it on').onclick();
  assert.deepEqual(p.sent[0][1], {base_version: 2});
});

test('showing the message again keeps the keyboard where it was', async () => {
  const p = await open([{...empty, connections: [claude({started: true})]}]);
  let asked;
  p.main.all(n => n.tag === 'ol')[0].querySelector = what => { asked = what; return {focus() {}} };
  p.find('Show the message again').onclick();
  assert.equal(asked, '[aria-expanded]');
  assert.ok(p.find('Copy and open Claude'));
});

test('when someone else started the app, the page gives way to it', async () => {
  const p = await open([empty, {empty: false}]);
  await p.later();
  assert.deepEqual([p.seen.at, p.seen.started, p.timers.length], ['#/', 1, 1]);
});

test('an app that is live already never comes back here, so it can’t reload for ever', async () => {
  const old = await open([{empty: false}], {setup: false, entities: {Job: {}}});
  assert.deepEqual([old.seen.at, old.seen.routed, old.seen.refreshed], ['#/', 1, 0], 'an old bookmark');
  const meanwhile = await open([empty, {empty: false}], {setup: false});
  await meanwhile.later();
  assert.deepEqual([meanwhile.seen.at, meanwhile.seen.refreshed], ['#/', 1], 'approved in another tab');
});

test('a lost connection to the server keeps the page as it is', async () => {
  const p = await open([{...empty, connections: [claude()]}, Error('offline'), {...empty, connections: [claude({started: true})]}]);
  await p.later();
  assert.equal(p.step(), 2);
  await p.later();
  assert.equal(p.step(), 3);
});

test('the page after the start leads to people, a list and a change', async () => {
  const p = await open([empty], {saved: {'basewright.assistant': 'chatgpt'}, entities: {Job: {}}});
  p.h.firstAppReady();
  assert.match(p.says(), /Orchard Dental is live/);
  assert.equal(p.find('Invite people').href, '#/Settings/people');
  assert.match(new URL(p.find('Bring in a list').href).searchParams.get('q'), /add it only when I agree/);
  assert.equal(new URL(p.find('Open the chat').href).origin, 'https://chatgpt.com');
});
