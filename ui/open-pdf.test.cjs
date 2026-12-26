const {test} = require('node:test');
const assert = require('node:assert/strict');
const {readFileSync} = require('node:fs');
const vm = require('node:vm');
const {section, recordSource, recordDom} = require('./record-test-support.cjs');

const path = '/documents/Quote/q1', url = '/api/v1' + path + '/quote';
const record = {id: 'q1', stage: 'DRAFT'};
const doc = (versions, extra = {}) => ({title: 'Quotation', pdf: true, url, versions, ...extra});

function fixture(items, declarations = {quote: {pdf: true}}) {
  const {$, document, main} = recordDom(), requests = [], opened = [], toasts = [];
  const entity = {fields: {}, documents: declarations, lifecycle: {field: 'stage', transitions: [
    {name: 'issue', title: 'Issue', from: ['DRAFT'], to: 'ISSUED'},
  ]}};
  const context = vm.createContext({
    $, document: Object.assign(document, {getElementById: () => null}), main, ttl: {}, window: {}, ICONS: {},
    ResizeObserver: class { observe() {} disconnect() {} },
    A: '/api/v1', cur: 'Quote', meta: {entities: {Quote: entity}}, labs: {}, listState: {}, NEG: /^cancel/i,
    screen: {active: () => true}, livePageReady() {}, templateSources: () => new Set(), relatedCards: () => null,
    etitle: x => x, humanEnum: x => x, when: x => x, isPhone: () => true,
    viewDoc: (...args) => opened.push(args), showToast: (message, {tone} = {}) => toasts.push([message, tone]),
    async api(method, path) {
      requests.push([method, path]);
      if (items instanceof Error) throw items;
      return {items};
    },
  });
  vm.runInContext([
    'let dirty=false, uiId=0;',
    section('const overlays=[],inertBefore=new Map();', 'const ui={'),
    recordSource,
    section('function documentUrl(', '// The document viewer:'),
    'ui.toast=showToast;',
  ].join('\n'), context);
  const header = () => main.querySelector('.header-actions');
  const button = label => header()?.children.find(b => b.textContent === label);
  return {requests, opened, toasts, header, button, main,
    load: (rec = record) => context.form(rec, 'Quote'),
    cards: () => main.querySelectorAll('.card-title').map(c => c.textContent).filter(t => t !== 'Details')};
}

test('the embedded MCP workspace includes openRecordPdf', () => {
  const html = readFileSync(`${__dirname}/index.html`, 'utf8');
  const sharedSections = html.split('// mcp-shared:start').slice(1)
    .map(section => section.split('// mcp-shared:end')[0]);
  assert.ok(sharedSections.some(section => /^async function openRecordPdf\(/m.test(section)));
});

test('Open PDF stays beside the primary move on phones and waits for a click to fetch', async () => {
  const f = fixture([doc([{version: 1}])], {quote: {}});
  await f.load();
  const buttons = f.header().children.filter(b => b.tagName === 'BUTTON');
  assert.deepEqual(buttons.slice(0, 3).map(b => b.textContent), ['Issue', 'Open PDF', 'Documents']);
  assert.equal(f.button('Open PDF').classList.contains('header-action-secondary'), false);
  assert.equal(f.button('Documents').classList.contains('header-action-secondary'), true);
  assert.ok(f.header().querySelectorAll('.menu-item').some(b => b.textContent === 'Documents'));
  assert.ok(f.header().querySelectorAll('.menu-item').every(b => b.textContent !== 'Open PDF'));
  assert.deepEqual(f.requests, []);
});

test('Open PDF is offered on saved record pages when a PDF is possible', async () => {
  const text = fixture([], {quote: {pdf: false}});
  await text.load();
  assert.equal(text.button('Open PDF'), undefined);
  assert.ok(text.button('Documents'));
  const none = fixture([], {});
  await none.load();
  assert.equal(none.button('Open PDF'), undefined);
  const fresh = fixture([]);
  await fresh.load(null);
  assert.equal(fresh.button('Open PDF'), undefined);
});

for (const [name, item, query, suffix] of [
  ['one issued version', doc([{version: 1, may_open: true}]), 'version=1&', 'Version 1'],
  ['newest version by number', doc([{version: 2}, {version: 11}, {version: 3, latest: true}]), 'version=11&', 'Version 11'],
  ['never issued', doc([]), '', 'Draft'],
  ['being revised', doc([{version: 2, may_open: false}], {draft_current: true}), 'preview=1&', 'Draft'],
]) {
  test(`Open PDF opens ${name} directly`, async () => {
    const f = fixture([item]);
    await f.load();
    const button = f.button('Open PDF'), opening = button.click();
    assert.equal(button.getAttribute('aria-busy'), 'true');
    await opening;
    assert.equal(button.disabled, false);
    assert.deepEqual(f.requests, [['GET', path]]);
    assert.deepEqual(f.opened, [[url + '?' + query + 'format=pdf', 'Quotation · ' + suffix, true]]);
    assert.deepEqual(f.cards(), []);
  });
}

for (const [name, items, cards] of [
  ['there are several documents', [doc([]), doc([], {title: 'Terms', url: url + '-terms', pdf: false})], ['Quotation', 'Terms']],
  ['there are no documents', [], []],
  ['the newest version cannot be opened', [doc([{version: 1}, {version: 2, may_open: false}])], ['Quotation']],
  ['the document is not a PDF', [doc([], {pdf: false})], ['Quotation']],
]) {
  test(`Open PDF falls back to Documents when ${name}`, async () => {
    const f = fixture(items);
    await f.load();
    await f.button('Open PDF').click();
    assert.deepEqual(f.requests, [['GET', path]]);
    assert.deepEqual(f.opened, []);
    assert.deepEqual(f.cards(), cards);
    assert.deepEqual(f.toasts, items.length ? [] : [['No documents for this record.', undefined]]);
  });
}

test('Documents still lists the card with the same first opening URL', async () => {
  for (const item of [doc([{version: 1}, {version: 2}]), doc([{version: 1}], {draft_current: true})]) {
    const f = fixture([item]);
    await f.load();
    await f.button('Documents').click();
    assert.deepEqual(f.cards(), ['Quotation']);
    assert.deepEqual(f.opened, []);
    const first = f.main.querySelector('.card').querySelector('a');
    await f.button('Open PDF').click();
    assert.equal(f.opened[0][0], first.getAttribute('href'));
  }
});

test('Open PDF shows a request error and releases the button', async () => {
  const f = fixture(new Error('Access changed'));
  await f.load();
  await f.button('Open PDF').click();
  assert.deepEqual(f.toasts, [['Access changed', 'danger']]);
  assert.equal(f.button('Open PDF').disabled, false);
});
