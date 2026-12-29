const {test} = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const {section, recordSource, recordDom} = require('./record-test-support.cjs');

// The Connectors page of an app that reads mail, with its mailboxes and what Microsoft lists for the account.
async function connectors(mailboxes, choices) {
  const {$, document, main} = recordDom(), saved = [];
  const connector = {entity: 'Email', connector: 'microsoft365.mail', auth: 'app', connected: true, known_available: true, settings: {},
    mailboxes: mailboxes.map(address => ({address, kind: 'user'}))};
  const context = vm.createContext({
    $, document, main, window: {}, ICONS: {}, cur: 'Connectors', me: {}, location: {hash: ''},
    meta: {entities: {Email: {source: {}}}}, can: () => true, etitle: e => e, when: t => t, queueMicrotask, Event,
    screenTiming: {cancel() {}},
    Option: function (text, value) { return $('option', {value}, text); },
    async api(method, path, body) {
      if (method === 'PUT') { saved.push(body.mailboxes); return {}; }
      if (path === '/connectors') return {available: true, connectors: [connector]};
      if (path.includes('?verify=')) return {address: decodeURIComponent(path.split('=')[1]).toLowerCase(), kind: 'user'};
      if (path.endsWith('/mailboxes')) return {choices};
      return {};
    },
  });
  vm.runInContext(['let uiId=0;', section('const overlays=[],inertBefore=new Map();', 'const ui={'), recordSource,
    section('function mailboxesToShow(', 'async function connectorsPage('), section('async function connectorsPage(', '\n}\n') + '\n}'].join('\n'), context);
  vm.runInContext('ui.toast=()=>{}', context);
  await context.connectorsPage();
  const press = label => main.querySelectorAll('button').find(b => b.textContent === label).onclick();
  const boxes = () => main.querySelectorAll('.check-label').filter(b => b.textContent.includes('@'));
  await press('Choose mailboxes');
  return {press, saved, main, ticks: () => boxes().map(b => [b.textContent, b.querySelector('input').checked]),
    box: address => boxes().find(b => b.textContent.startsWith(address)).querySelector('input'),
    check: async address => { main.querySelectorAll('input').find(i => i.type === 'email').value = address; await press('Check'); }};
}
const plain = value => JSON.parse(JSON.stringify(value));

test('adding a mailbox keeps the shared ones that Microsoft does not list', async () => {
  const page = await connectors(['ana@example.test', 'sales@example.test'], [{address: 'Ana@example.test', own: true, kind: 'user'}]);
  assert.deepEqual(page.ticks(), [['Ana@example.test (your own mailbox)', true], ['sales@example.test', true]]);
  await page.check('support@example.test');
  await page.press('Save mailboxes');
  assert.deepEqual(plain(page.saved), [['Ana@example.test', 'sales@example.test', 'support@example.test']]);
});

test('with an app registration, which lists none, the chosen mailboxes stay and can be unticked', async () => {
  const page = await connectors(['ana@example.test', 'sales@example.test'], []);
  page.box('ana@').checked = false;
  page.box('sales@').checked = false;
  await page.check('sales@example.test');
  assert.deepEqual(page.ticks(), [['ana@example.test', false], ['sales@example.test', true]], 'a mailbox checked again is ticked, not listed twice');
  await page.press('Save mailboxes');
  assert.deepEqual(plain(page.saved), [['sales@example.test']]);
});
