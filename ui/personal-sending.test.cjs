const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');

const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const source = html.slice(html.indexOf("const personalSendingPath="), html.indexOf("async function connectorsPage()"));

function el(tag, children = []) {
  return {
    tag, children: [children].flat(),
    replaceChildren(...items) { this.children = items; },
  };
}

function buttons(node) {
  if (!node || typeof node !== 'object') return [];
  return [...(node.tag === 'button' ? [node] : []), ...node.children.flatMap(buttons)];
}

function screen(request) {
  const host = el('div');
  const codes = [];
  const errors = [];
  const ui = {
    el: (tag, _, children) => el(tag, children),
    card: ({title, body}) => el('card', [title, ...[body].flat()]),
    chip: ({label}) => label,
    button: ({label}) => Object.assign(el('button', label), {label}),
    busy: (_, work) => work(),
    formError: () => ({clear() {}, set: error => errors.push(error)}),
    confirm: async () => true,
    toast() {},
    empty: ({title}) => title,
    table: ({columns, rows, cell}) => ({el: el('table', rows.map(row => el('tr', columns.map(column => cell(row, column)))))}),
  };
  const context = vm.createContext({
    ui, api: request, when: text => text, setTimeout: done => done(),
    microsoftDeviceCode: flow => { codes.push(flow.user_code); return [flow.user_code]; },
  });
  vm.runInContext(source, context);
  return {host, codes, errors, load: () => context.personalSendingCard(host, () => true)};
}

test('staff connect by device code and disconnect their verified address', async () => {
  const base = '/connectors/personal-sending';
  const connection = {id: 'staff-account', address: 'staff@example.test', needs_sign_in: false};
  const calls = [];
  let connected = false;
  const {host, codes, errors, load} = screen(async (method, path, body) => {
    calls.push([method, path]);
    if (path === base) return {available: true, connection: connected ? connection : null};
    if (method === 'POST') {
      assert.deepEqual(Object.keys(body), []);
      return {state: 'waiting', user_code: 'TEST-CODE'};
    }
    if (method === 'DELETE') {
      connected = false;
      return {state: 'disconnected'};
    }
    connected = true;
    return {state: 'connected', address: connection.address};
  });
  await load();
  await buttons(host).find(button => button.label === 'Connect').onclick();
  assert.deepEqual(codes, ['TEST-CODE']);
  assert.match(JSON.stringify(host), /staff@example\.test.*Ready/);
  await buttons(host).find(button => button.label === 'Disconnect').onclick();
  assert.deepEqual(buttons(host).map(button => button.label), ['Connect']);
  assert.deepEqual(errors, []);
  assert.deepEqual(calls, [
    ['GET', base], ['POST', base + '/connect'], ['GET', base + '/connect'], ['GET', base],
    ['DELETE', base + '/staff-account'], ['GET', base],
  ]);
});

test('admin list shows the owner, sign-in status and last send', async () => {
  const base = '/connectors/personal-sending';
  const calls = [];
  const {host, load} = screen(async (method, path) => {
    calls.push([method, path]);
    return {available: true, connection: null, connections: method === 'GET' && calls.length === 1 ? [{
      id: 'other', connected_by: 'second', address: 'second@example.test',
      needs_sign_in: true, last_sent: '2026-12-12T01:00:00Z',
    }] : []};
  });
  await load();
  assert.match(JSON.stringify(host), /second@example\.test.*second.*Sign in again.*2026-12-12T01:00:00Z/);
  await buttons(host).find(button => button.label === 'Disconnect').onclick();
  assert.deepEqual(calls, [['GET', base], ['DELETE', base + '/other'], ['GET', base]]);
});
