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
  const context = vm.createContext({document, main, $, clearTimeout, setTimeout, meta: {app: {labels: {employee: 'AI staff', employees: 'AI Staff'}}}});
  vm.runInContext([
    "const catalogs={}, language='en', locale='en-US';",
    section('function uiText(', 'function languagePicker('),
    section('const ICONS={', '// built-in templates'),
    section('const ui={', '// Optional records/searchRecords'),
    section('const canSeeEmployees=', 'function empChecks('),
    section('function skillHasLinks(', 'function skillPickerOptions('),
    section('function employeeQuestionsCard(', 'async function employeePage('),
    section('async function employeePage(', 'const trainingPath='),
    section('function employeeModelLine(', 'function employeeScheduleWords('),
    section('function employeeScheduleWords(', 'function employeeJobCard('),
    section('function employeeTaskStatus(', 'function employeeChat(p,'),
    'function employeeChat(){return ui.el("div","emp-chat-layout")}',
    section('async function employeeRunPage(', 'async function approvalsPage('),
    'globalThis.ui = ui;',
  ].join('\n'), context);
  return context;
}

const columns = [{key: 'title', title: 'Name'}];

test('phone cards use plain text and omit empty or repeated detail lines', () => {
  const {ui} = setup();
  const title = '<b>Sales Executive</b>';
  const chip = ui.chip({label: 'On', tone: 'success'});
  const {el} = ui.table({columns,
    rows: [{title, sub: title, chip, details: ['Morgan', '', 'Claude', '12K tokens']},
      {title: 'Assistant', sub: 'helper', details: []}],
    phoneCard: r => ({title: r.title, sub: r.sub, chip: r.chip, meta: r.details.filter(Boolean).join(' · ')}),
  });
  const [first, second] = el.querySelectorAll('.table-phone-card');
  assert.equal(first.querySelector('strong').textContent, title);
  assert.equal(first.querySelector('b'), null);
  assert.equal(first.querySelector('.table-phone-card-head').querySelector('.chip'), chip);
  assert.equal(first.querySelector('.table-phone-card-sub'), null);
  assert.equal(first.querySelector('.table-phone-card-meta').textContent, 'Morgan · Claude · 12K tokens');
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

test('the employee grid shows the personal name, mailbox and stats, and providers live in AI models', async () => {
  const context = setup();
  context.meta.app.currency = 'MYR';
  const overview = {available: true, admin: true, questions: [], skills: [],
    employees: [{name: 'ticket-helper', display_name: 'Riley', title: 'Support assistant', manager: 'Morgan',
      mailbox: 'support@example.test', provider: 'claude-code-main', enabled: true, waiting: 2, drafts_waiting: 1,
      month: {tokens: 12000, cost: 0.25}, monthly_budget: 10, tasks_this_week: 6, last_training: {score: 92}}],
    providers: [{name: 'claude-code-main', title: 'Claude', mode: 'claude_code', model: 'Sonnet', isolation: 'sandbox', cli_sign_in: {kind: 'server_claude_code'}},
      {name: 'main-api', title: 'main-api', mode: 'api', kind: 'anthropic', has_key: false},
      {name: 'untitled', title: '', mode: 'codex', isolation: 'sandbox', cli_sign_in: {kind: 'own', path: '/data/agents/cli/untitled/codex', login: 'CODEX_HOME=/data/agents/cli/untitled/codex codex login'}}]};
  const calls = [];
  Object.assign(context, {screen: {active: () => true}, can: () => true,
    api: async (method, path) => { calls.push([method, path]); return method === 'GET' ? overview : {ok: true}; }});
  context.ui.toast = () => {};
  await context.employeesPage();
  const {main} = context;
  assert.equal(main.querySelector('.page-header-title').textContent, 'AI Staff');
  const employee = main.querySelector('.emp-list-card');
  assert.equal(employee.querySelector('h3').textContent, 'Riley');
  assert.equal(employee.querySelector('.emp-chat-avatar').textContent, 'R');
  assert.match(employee.textContent, /Reports to Morgan · support@example[.]test/);
  assert.match(employee.textContent, /3 need you/);
  assert.match(employee.textContent, /6 tasks this week · MYR\s*0[.]25 of MYR\s*10[.]00 · Training 92/);
  assert.equal(main.querySelector('table'), null);
  assert.equal(main.querySelector('.link').getAttribute('href'), '#/Settings/ai-models');
  assert.equal(context.employeeModelsAnchor('#/Employees#model-providers'), 'model-providers');
  assert.equal(context.employeeModelsAnchor('#/Employees/training-judge'), 'training-judge');
  assert.equal(context.employeeModelsAnchor('#/Employees?tab=skills'), 'skills');
  await context.employeeModelsPage();
  assert.equal(main.querySelector('.page-header-title').textContent, 'AI models');
  const [claude, api, untitled] = main.querySelectorAll('.table-phone-card');
  assert.equal(claude.querySelector('.table-phone-card-meta').textContent, "Claude Code · Sonnet · Uses this server's own login (sandbox)Uses this server's Claude Code sign-in");
  assert.match(untitled.querySelector('.table-phone-card-meta').textContent, /CODEX_HOME=\/data\/agents\/cli\/untitled\/codex codex login/);
  const providerTable = main.querySelector('table');
  assert.deepEqual(providerTable.querySelector('tbody').children.map(row => row.firstChild.textContent),
    ['Claude claude-code-main', 'main-api', 'untitled']);
  for (const row of [claude, api, untitled]) {
    assert.ok(row.querySelectorAll('button').every(button => button.classList.contains('btn-sm') && button.classList.contains('btn-secondary')));
  }
  assert.equal(api.querySelector('.chip').textContent, 'Missing');
  assert.equal(untitled.querySelector('.table-phone-card-title').textContent, 'untitled');
  const buttons = claude.querySelector('.table-phone-card-actions').querySelectorAll('button');
  assert.deepEqual(buttons.map(button => button.textContent), ['Check', 'Edit', 'Remove']);
  await buttons[0].click();
  assert.deepEqual(calls.at(-1), ['POST', '/agents/providers/claude-code-main/check']);
});

test('provider rows offer execution changes based on Docker availability', async () => {
  const context = setup();
  const providers = [
    {name: 'sandbox', mode: 'claude_code', isolation: 'sandbox'},
    {name: 'container', mode: 'codex', isolation: 'container', cli_sign_in: {kind: 'container', signed_in: true}},
  ];
  const overview = {available: true, admin: true, questions: [], employees: [], skills: [], providers,
    commands: {docker: {available: true, image: true}}};
  Object.assign(context, {screen: {active: () => true}, can: () => true, api: async () => overview});
  const details = row => row.querySelector('.table-phone-card-meta').textContent;
  const buttons = row => row.querySelectorAll('button').map(button => button.textContent);
  await context.employeeModelsPage();
  let [sandbox, container] = context.main.querySelectorAll('.table-phone-card');
  assert.match(details(sandbox), /Uses this server's own login \(sandbox\)/);
  assert.ok(buttons(sandbox).includes('Move to a container'));
  assert.match(details(container), /Runs in its own container.*Signed in/s);
  assert.ok(!buttons(container).includes("Use this server's login"));

  overview.commands.docker = {available: false, image: false};
  await context.employeeModelsPage();
  [sandbox, container] = context.main.querySelectorAll('.table-phone-card');
  assert.ok(!buttons(sandbox).includes('Move to a container'));
  assert.match(details(container), /Docker is not running/);
  assert.ok(buttons(container).includes("Use this server's login"));
});

test('staff tabs share the phone stats row and keep Pause and Resume in sync', async () => {
  const context = setup();
  const base = '/agents/employees/helper';
  const displayName = 'Riley ' + 'Ortiz'.repeat(20);
  const agent = {name: 'helper', display_name: displayName, title: 'Support Specialist', manager: 'Morgan', enabled: true,
    month: {done: 1, failed: 2, cost: 3}};
  const calls = [];
  let phone = true;
  Object.assign(context, {URLSearchParams, location: {hash: ''}, isPhone: () => phone,
    employeeTraining: async () => {}, api: async (method, path, body) => {
      if (method === 'PUT') {
        calls.push([method, path, {enabled: body.enabled}]);
        agent.enabled = body.enabled;
      }
      return path === base ? {...agent} : {admin: true};
    }});
  const {main, document} = context;
  for (const tab of ['chat', 'work', 'training']) {
    await context.employeePage({active: () => true}, 'helper', tab);
    const [, name, chips] = main.querySelector('.page-header-title').children;
    assert.equal(name.textContent, displayName + ' Support Specialist');
    assert.equal(chips.textContent, 'On');
    const reports = main.querySelector('.emp-reports');
    assert.equal(reports.textContent, 'Reports to Morgan · No email yet');
    assert.deepEqual(reports.querySelectorAll('span').map(part => part.textContent), ['Reports to Morgan ·', 'No email yet']);
    const row = main.querySelector('.emp-phone-setup');
    assert.equal(main.children[2], row);
    assert.deepEqual(row.children.map(node => node.textContent), ['1 task done · 2 failed · $3.00 · Training —', 'Setup ▴']);
    assert.equal(row.querySelector('button').getAttribute('aria-haspopup'), 'dialog');
  }

  const header = main.querySelector('.emp-page-header');
  const pause = header.querySelector('.header-action-secondary');
  const menu = header.querySelector('.menu');
  const item = menu.querySelector('.header-item-phone');
  assert.equal(pause.parentElement, header.querySelector('.page-header-row'));
  assert.equal(pause.tagName, 'BUTTON');
  assert.equal(pause.getAttribute('role'), null);
  assert.equal(item.getAttribute('role'), 'menuitem');
  assert.equal(item.textContent, pause.textContent);
  assert.equal(item.textContent, 'Pause');

  const trigger = header.querySelector('[aria-haspopup=menu]');
  trigger.click();
  assert.equal(document.activeElement.textContent, 'Edit');
  document.activeElement.dispatch('keydown', {key: 'ArrowDown'});
  assert.equal(document.activeElement, item);
  item.click();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(item.textContent, 'Resume');
  assert.equal(pause.textContent, 'Resume');

  phone = false;
  trigger.click();
  document.activeElement.dispatch('keydown', {key: 'ArrowDown'});
  assert.equal(document.activeElement.textContent, 'Remove');
  await pause.click();
  assert.equal(item.textContent, 'Pause');
  assert.equal(pause.textContent, 'Pause');
  assert.deepEqual(calls, [['PUT', base, {enabled: false}], ['PUT', base, {enabled: true}]]);
});

test('Work filters tasks and the setup cards show plain-text instructions, jobs and memory', async () => {
  const context = setup();
  const task = '<img src=x> Review the open tickets';
  const base = '/agents/employees/helper';
  const agent = {name: 'helper', manager: 'Morgan', title: 'Assistant', enabled: true, instructions: '<b>No markup</b>', roles: [], skills: [],
    jobs: [{id: 'job-1', title: 'Daily review', kind: 'schedule', every_minutes: 1440, enabled: false, task}],
    runs: [{id: 'run-1', origin: 'task', from_chat: true, requested_by: 'Morgan', status: 'done', task, cost: 0.25, result: 'Draft prepared'},
      {id: 'run-2', origin: 'schedule', job: 'job-1', status: 'failed', task: 'Check tickets', problem: 'The model could not be reached'}],
    memory: [{id: 'memory-1', subject: 'Training material', fact: '<b>Keep it short</b>', from_chat: true, created_at: '2026-12-12'}],
    can_hand_over_task: true};
  const calls = [];
  Object.assign(context, {URLSearchParams, location: {hash: ''}, ago: () => 'yesterday',
    api: async (method, path) => { calls.push([method, path]); return path === base ? agent : {admin: true}; }});
  const {main} = context, page = {active: () => true};
  await context.employeePage(page, 'helper', 'work');

  let rows = main.querySelector('.emp-work').querySelector('tbody').children;
  assert.equal(rows[0].querySelector('strong').textContent, task);
  assert.match(rows[0].textContent, /Draft prepared.*Done.*Morgan, in chat.*yesterday.*\$0.25/);
  assert.match(rows[1].textContent, /Daily review/);
  assert.equal(rows[1].querySelector('button').textContent, 'Retry');
  const fromChat = main.querySelector('.emp-work-filters').querySelectorAll('button').find(b => b.textContent === 'From chat');
  await fromChat.click();
  assert.equal(main.querySelector('.emp-work').querySelector('tbody').children.length, 1);
  assert.equal(main.querySelector('.emp-work').querySelector('a').href, '#/Employees/helper/run-1');

  const setupPanel = main.querySelector('.emp-setup');
  assert.match(setupPanel.textContent, /<b>No markup<\/b>/);
  assert.match(setupPanel.textContent, /Every day · Daily review/);
  assert.match(setupPanel.textContent, /Training material<b>Keep it short<\/b>From chat · /);
  assert.equal(setupPanel.querySelector('b,img'), null);
  await setupPanel.querySelectorAll('button').find(b => b.textContent === 'Forget').click();
  assert.ok(calls.some(([method, path]) => method === 'DELETE' && path === base + '/memory/memory-1'));

  const schedule = setupPanel.querySelectorAll('.card').find(card => card.dataset.employeeSetup === 'schedule');
  assert.deepEqual(schedule.querySelectorAll('button').map(b => b.textContent), ['Add', 'Edit', 'Remove']);
  agent.runs = [];
  await context.employeePage({active: () => true}, 'helper', 'work');
  assert.match(main.querySelector('.emp-work').querySelector('.table-empty').textContent, /No work matches this filter/);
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
