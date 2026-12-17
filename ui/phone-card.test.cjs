const {test} = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const {section, recordDom} = require('./record-test-support.cjs');

function setup() {
  const {document, main, $} = recordDom();
  Object.defineProperties(Object.getPrototypeOf(main), {
    childNodes: {get() { return this.children; }},
    innerHTML: {set() { assert.fail('Table content must use text or DOM nodes'); }},
  });
  const context = vm.createContext({document, main, $, clearTimeout, setTimeout, meta: {app: {labels: {employee: 'workspace assistant', employees: 'Workspace assistants'}}}});
  vm.runInContext([
    "const catalogs={}, language='en', locale='en-US';",
    section('function uiText(', 'function languagePicker('),
    section('const ICONS={', '// built-in templates'),
    section('const ui={', '// Optional records/searchRecords'),
    section('const canSeeEmployees=', 'function empChecks('),
    section('function skillHasLinks(', 'function skillPickerOptions('),
    section('function employeeQuestionsCard(', 'async function employeePage('),
    section('function employeeModelLine(', 'function employeeJobTrigger('),
    section('async function employeeRunPage(', 'async function approvalsPage('),
    'globalThis.ui = ui;',
  ].join('\n'), context);
  return context;
}

const columns = [{key: 'title', title: 'Name'}];

test('phone cards use plain text and omit empty or repeated detail lines', () => {
  const {ui} = setup();
  const title = '<b>Support assistant</b>';
  const chip = ui.chip({label: 'On', tone: 'success'});
  const {el} = ui.table({columns,
    rows: [{title, sub: title, chip, details: ['alex', '', 'Claude', '12K tokens']},
      {title: 'Assistant', sub: 'helper', details: []}],
    phoneCard: r => ({title: r.title, sub: r.sub, chip: r.chip, meta: r.details.filter(Boolean).join(' · ')}),
  });
  const [first, second] = el.querySelectorAll('.table-phone-card');
  assert.equal(first.querySelector('strong').textContent, title);
  assert.equal(first.querySelector('b'), null);
  assert.equal(first.querySelector('.table-phone-card-head').querySelector('.chip'), chip);
  assert.equal(first.querySelector('.table-phone-card-sub'), null);
  assert.equal(first.querySelector('.table-phone-card-meta').textContent, 'alex · Claude · 12K tokens');
  assert.equal(second.querySelector('.table-phone-card-sub').textContent, 'helper');
  assert.equal(second.querySelector('.table-phone-card-meta'), null);
});

test('phone cards support native row controls and update with the desktop rows', () => {
  const {ui} = setup();
  const row = {title: 'Assistant', name: 'helper'};
  const phoneCard = r => ({title: r.title});
  const empty = ui.el('span', '', 'No staff');
  const table = ui.table({columns, rows: [row], phoneCard, empty, onRowHref: r => `#/Employees/${r.name}`});
  assert.equal(table.el.querySelector('.table-phone-card-body').getAttribute('href'), '#/Employees/helper');
  assert.equal(table.el.querySelector('td').querySelector('a').textContent, 'Assistant');
  table.setRows([]);
  assert.equal(table.el.classList.contains('has-phone-cards'), false);
  assert.equal(table.el.querySelector('.table-phone-card'), null);
  assert.equal(table.el.querySelector('.table-empty').textContent, 'No staff');
  table.setRows([{title: 'New assistant', name: 'new-helper'}]);
  assert.equal(table.el.classList.contains('has-phone-cards'), true);
  assert.equal(table.el.querySelector('.table-phone-card-body').textContent, 'New assistant');

  let clicked;
  const {el} = ui.table({columns, rows: [row], phoneCard, onRowClick: r => { clicked = r; }});
  const button = el.querySelector('.table-phone-card-body');
  assert.equal(button.tagName, 'BUTTON');
  assert.equal(button.type, 'button');
  button.click();
  assert.equal(clicked, row);
});

test('the Workspace assistants list shows compact details and keeps provider actions available', async () => {
  const context = setup();
  const overview = {available: true, admin: true, questions: [], skills: [],
    employees: [{name: 'ticket-helper', title: 'Support assistant', manager: 'alex', provider: 'claude-code-main', enabled: true,
      waiting: 2, month: {tokens: 12000, cost: 0.25}}],
    providers: [{name: 'claude-code-main', title: 'Claude', mode: 'claude_code', model: 'Sonnet'},
      {name: 'main-api', title: 'main-api', mode: 'api', kind: 'anthropic', has_key: false},
      {name: 'untitled', title: '', mode: 'codex'}]};
  const calls = [];
  Object.assign(context, {screen: {active: () => true}, can: () => true,
    api: async (method, path) => { calls.push([method, path]); return method === 'GET' ? overview : {ok: true}; }});
  context.ui.toast = () => {};
  await context.employeesPage();
  const {main} = context;
  assert.equal(main.querySelector('.page-header-title').textContent, 'Workspace assistants');
  const [employee, claude, api, untitled] = main.querySelectorAll('.table-phone-card');
  assert.equal(employee.querySelector('.table-phone-card-meta').textContent, 'alex · Claude · 12K tokens ($0.25)');
  assert.equal(employee.querySelector('.table-phone-card-sub').textContent, 'ticket-helper');
  assert.equal(employee.querySelector('.chip').textContent, '2 waiting for an answer');
  assert.equal(claude.querySelector('.table-phone-card-meta').textContent, 'Claude Code · Sonnet');
  assert.equal(claude.querySelector('.chip'), null);
  assert.equal(api.querySelector('.chip').textContent, 'Missing');
  assert.equal(api.querySelector('.table-phone-card-sub'), null);
  assert.equal(untitled.querySelector('.table-phone-card-title').textContent, 'untitled');
  assert.equal(untitled.querySelector('.table-phone-card-sub'), null);

  const [employeeTable, providerTable] = main.querySelectorAll('table');
  assert.equal(employeeTable.querySelector('td').querySelector('a').textContent, 'Support assistant ticket-helper');
  assert.deepEqual(providerTable.querySelector('tbody').children.map(row => row.firstChild.textContent),
    ['Claude claude-code-main', 'main-api', 'untitled']);
  const buttons = claude.querySelector('.table-phone-card-actions').querySelectorAll('button');
  assert.deepEqual(buttons.map(button => button.textContent), ['Check', 'Edit', 'Remove']);
  assert.ok(buttons.every(button => button.classList.contains('btn-sm')));
  await buttons[0].click();
  assert.deepEqual(calls.at(-1), ['POST', '/agents/providers/claude-code-main/check']);
});

test('a failed task shows compact details and retries as a new task when permitted', async () => {
  const context = setup();
  const {main, ui} = context;
  const run = {status: 'failed', origin: 'watch', can_hand_over_task: true, problem: '/work/' + 'long-path'.repeat(30),
    task: 'Check the record', mode: 'claude_code', model: '', steps: 0, tokens_in: 0, tokens_out: 0,
    cost: 0, questions: [], log: [], messages: []};
  const calls = [], toasts = [], destinations = [];
  Object.assign(context, {
    when: () => 'Yesterday',
    go: href => destinations.push(href),
    api: async (method, path) => {
      calls.push([method, path]);
      return method === 'GET' ? run : {id: 'new run'};
    },
  });
  ui.toast = message => toasts.push(message);
  const render = () => context.employeeRunPage({active: () => true}, 'helper', 'failed run');
  await render();
  const retry = main.querySelector('.page-header').querySelector('.btn-primary');
  assert.equal(retry.textContent, 'Retry');
  assert.equal(main.querySelector('.banner-text').textContent, run.problem);
  const model = main.querySelector('.emp-facts').querySelectorAll('.read-item')
    .find(row => row.querySelector('dt').textContent === 'Model');
  assert.equal(model.querySelector('dd').textContent, 'Claude Code');
  await retry.click();
  assert.deepEqual(calls.at(-1), ['POST', '/agents/runs/failed%20run/retry']);
  assert.deepEqual(destinations, ['#/Employees/helper/new%20run']);
  assert.deepEqual(toasts, ['Started again as a new task.']);

  for (const state of [
    {can_hand_over_task: false},
    {can_hand_over_task: true, origin: 'chat'},
    {origin: 'task', status: 'done'},
  ]) {
    Object.assign(run, state);
    await render();
    assert.equal(main.querySelector('.page-header').querySelector('.btn-primary'), null);
  }
});
