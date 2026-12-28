// Run with node --test ui/load-failed.test.cjs.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const {section, recordSource, recordDom} = require('./record-test-support.cjs');

const flush = () => new Promise(resolve => setImmediate(resolve));

function harness(api) {
  const {$, document, main} = recordDom(), events = {}, shown = [];
  document.querySelectorAll = () => ['button', 'li'].flatMap(tag => document.body.querySelectorAll(tag)).filter(n => 'retry' in n.dataset || n.getAttribute('data-retry') === '');
  const context = vm.createContext({
    $, document, main, api, ICONS: {}, ttl: {}, labs: {}, listState: {}, cur: 'Deal', sort: null, filt: '', off: 0, lim: 0, filters: {},
    Option: function (text, value) { return $('option', {value}, text); }, screen: {}, meta: {entities: {Deal: {}}}, etitle: e => e, nav() {}, addEventListener: (name, fn) => { events[name] = fn; },
    liveScreen: () => ({active: () => true}),
  });
  vm.runInContext([
    recordSource,
    section("// What didn't load without", "\naddEventListener('offline'"),
    'let uiId=0; const refs={}, refMore={}, refLoads={};',
    section('async function refList(', '\n'),
    section('ui.refPicker=function refInput(', '// The developer route'),
    section('function loadFailed(', '// One record on its own page'),
    section('function recordPath(', '\n'),
    section('async function openRecord(', 'function menuEntities('),
  ].join('\n'), context);
  vm.runInContext('ui.appBanner=()=>{}', context);
  context.form = rec => { shown.push(rec); main.replaceChildren(rec.name); };
  return {
    picker() {
      const p = vm.runInContext("ui.refPicker({entity: 'Company'})", context);
      main.append(p.el);
      return p;
    },
    open: () => context.openRecord('Deal', 'd1'), online: () => events.online(), main, shown,
    again: () => main.querySelectorAll('button').find(b => b.textContent === 'Try again'),
  };
}

test('a record opened without a connection loads when the connection is back', async () => {
  let offline = true;
  const h = harness(async () => {
    if (offline) throw new Error('You’re offline: this was not loaded.');
    return {id: 'd1', name: 'Router'};
  });
  await h.open();
  assert.match(h.main.textContent, /You’re offline: this was not loaded\.Try again/);
  h.online();
  await flush();
  assert.match(h.main.textContent, /You’re offline/, 'still no connection');
  offline = false;
  h.online();
  await flush();
  assert.equal(h.main.textContent, 'Router');
  h.online();
  await flush();
  assert.equal(h.shown.length, 1, 'a page that is there stays');
});

test('a fault of the server can be tried again by hand', async () => {
  let status = 503;
  const h = harness(async () => {
    if (status) throw Object.assign(new Error('Something went wrong'), {status});
    return {id: 'd1', name: 'Router'};
  });
  await h.open();
  status = 0;
  await h.again().click();
  assert.equal(h.main.textContent, 'Router');
});

test('an answer that would stay the same has no button', async () => {
  const h = harness(async () => { throw Object.assign(new Error('That filter is not known'), {status: 422}); });
  await h.open();
  assert.match(h.main.textContent, /That filter is not known/);
  assert.equal(h.again(), undefined);
});

test('a choice opened without a connection fills when the connection is back', async () => {
  let offline = true;
  const h = harness(async () => {
    if (offline) throw new Error('You’re offline: this was not loaded.');
    return {items: [{id: 'c1'}, {id: 'c2'}], next_offset: null, _labels: {Company: {c1: 'Orchard', c2: 'Fern'}}};
  });
  const picker = h.picker(), options = () => picker.control.children.map(o => o.textContent);
  await picker.control.dispatch('focus');
  await flush();
  assert.match(picker.el.textContent, /You’re offline/);
  assert.deepEqual(options(), ['']);
  offline = false;
  h.online();
  await flush();
  assert.deepEqual(options(), ['', 'Orchard', 'Fern']);
  assert.equal(picker.el.querySelector('.ref-list').hidden, true);
});
