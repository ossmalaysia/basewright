const {test} = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const {section, recordDom} = require('./record-test-support.cjs');

function setup() {
  const context = vm.createContext({
    ...recordDom(), clearTimeout, setTimeout, queueMicrotask, URLSearchParams, meta: {}, screenTiming: {cancel() {}},
  });
  vm.runInContext([
    "const catalogs={}, language='en', locale='en-US', ICONS={};",
    section('function uiText(', 'function languagePicker('),
    section('let uiId=0;', '// Optional records/searchRecords'),
    section('function etitle(', 'function colName('),
    section('function fdef(', '\n'),
    section('function day(', '\n'),
    section('function lab(', '// The choices a list'),
    section('function liveSequence(', 'const liveDelay='),
    section('const EMP_RUN=', 'function empChecks('),
    section('const empText=', 'function skillHasLinks('),
    section('const trainingPath=', '// A chat between the signed-in person'),
    'globalThis.ui = ui;',
  ].join('\n'), context);
  return context;
}

test('training renders case rows with scores, trends, and actions alongside practice history', async () => {
  const context = setup();
  const {main, ui} = context;
  const run = {id: 'practice-1', status: 'done', score: 75, checks_passed: 2, checks_total: 3,
    queued_at: '2026-12-18T00:00:00Z', model: 'Model One', reply: 'A practice reply.', steps: 3};
  const c = {id: 'case-1', name: 'Draft a reply to the customer asking about a revised quote', source: 'Mail mail_1',
    source_record: {label: 'Message ١', date: '2026-12-18'}, task: 'Write a reply\n' + 'unbroken-reference'.repeat(40),
    last_run: run, latest_result: run, trend: [{...run, score: 56}, run]};
  const written = {id: 'case-2', name: 'Written reply', trend: []};
  const queued = {id: 'case-3', name: 'Queued reply', last_run: {...run, status: 'queued'}, trend: []};
  const overview = {available: true, items: [c, written, queued], jobs: [], running: 0, queued: 0, average: 75,
    checks_passed: 2, checks_total: 3, setup: {model: 'Model One', skills: ['draft@2']},
    estimated_cost: 0.14, judge_configured: false, trend: [{score: 60, setups: ['old']}, {score: 75, setups: ['new']}]};
  const base = '/employees/helper/cases';
  const calls = [];
  Object.assign(context, {
    ago: () => 'just now',
    clearTimeout() {},
    keepView: (_host, paint) => paint(),
    async api(method, path) {
      calls.push([method, path]);
      if (path === base) return overview;
      if (path === base + '/case-1/runs') return {items: [run]};
      if (path === base + '/runs/practice-1') return run;
      assert.fail('Unexpected URL: ' + path);
    },
  });
  const host = ui.el('div', 'training-layout');
  main.replaceChildren(host);
  await context.employeeTraining({active: () => true}, 'helper', {enabled: true}, host, c.id, run.id);

  assert.deepEqual(calls, [['GET', base], ['GET', base + '/case-1/runs'], ['GET', base + '/runs/practice-1']]);
  const [history] = host.querySelectorAll('.cards');
  const historyRow = history.querySelector('tbody').firstChild;
  assert.equal(historyRow.querySelector('a').getAttribute('href'), '#/Employees/helper/training/case-1/practice-1');
  assert.match(historyRow.textContent, /75\/100/);
  const historyCard = host.querySelector('.table-phone-card');
  assert.equal(historyCard.querySelector('a').getAttribute('href'), '#/Employees/helper/training/case-1/practice-1');
  assert.equal(historyCard.querySelector('.table-phone-card-title').textContent, 'just now');
  assert.equal(historyCard.querySelector('.table-phone-card-head').querySelector('.chip').textContent, 'Done');
  assert.equal(historyCard.querySelector('.table-phone-card-sub').textContent, 'Checks: 2/3');
  assert.equal(historyCard.querySelector('.table-phone-card-meta').textContent, '75/100 · Model One');
  assert.deepEqual(host.querySelectorAll('.card-full').map(card => card.querySelector('h3').textContent), ['Training', c.name, 'Cases']);
  assert.equal(host.querySelector('.training-prose').textContent, c.task);
  const casesCard = host.children.at(-1);
  const list = casesCard.querySelector('.training-cases');
  assert.equal(list.tagName, 'UL');
  assert.equal(list.getAttribute('role'), 'list');
  assert.equal(casesCard.querySelector('table'), null);
  assert.equal(list.children.length, 3);
  for (const [i, item] of overview.items.entries()) {
    const row = list.children[i];
    const href = '#/Employees/helper/training/' + item.id;
    const link = row.querySelector('.training-case-name');
    const actions = row.querySelector('.toolbar-actions');
    const runButton = actions.querySelector('button');
    const openButton = actions.querySelector('a');
    assert.equal(row.tagName, 'LI');
    assert.equal(row.getAttribute('aria-current'), item === c ? 'true' : null);
    assert.equal(link.tagName, 'A');
    assert.equal(link.textContent, item.name);
    assert.equal(link.getAttribute('title'), item.name);
    assert.equal(link.getAttribute('href'), href);
    assert.equal(runButton.textContent, 'Run');
    assert.equal(runButton.disabled, item === queued);
    assert.ok(runButton.classList.contains('btn-secondary'));
    assert.equal(openButton.textContent, 'Open');
    assert.equal(openButton.href, href);
    assert.ok(openButton.classList.contains('btn-ghost'));
    assert.ok(openButton.classList.contains('emp-mobile-secondary'));
  }
  const [trainingCase, writtenCase] = list.children;
  assert.equal(trainingCase.querySelector('.training-case-copy').querySelector('.training-case-meta').textContent, 'From: Message ١ · Dec 18, 2026');
  assert.equal(writtenCase.querySelector('.training-case-copy').querySelector('.training-case-meta').textContent, 'Written case');
  assert.equal(trainingCase.querySelector('.training-case-number').textContent, '75/100');
  assert.equal(writtenCase.querySelector('.training-case-number').textContent, '—');
  assert.equal(trainingCase.querySelector('.training-case-score').querySelector('.chip').textContent, '2/3');
  assert.equal(trainingCase.querySelector('.training-run-time').querySelector('time').textContent, 'just now');
  assert.equal(writtenCase.querySelector('.training-run-time').textContent, 'Not run yet');

  const spark = trainingCase.querySelector('.training-case-trend').querySelector('svg');
  const dots = spark.querySelectorAll('circle');
  assert.equal(spark.getAttribute('viewBox'), '0 0 80 24');
  assert.equal(spark.getAttribute('aria-label'), 'Score trend');
  assert.deepEqual(dots.map(dot => dot.querySelector('title').textContent), ['56/100', '75/100']);
  assert.deepEqual(dots.map(dot => Number(dot.getAttribute('r'))), [2.5, 3.5]);
  assert.equal(dots.at(-1).getAttribute('stroke'), 'var(--color-surface)');
  assert.equal(dots.at(-1).getAttribute('fill'), 'currentColor');
  const headerSpark = host.querySelector('.training-trend').querySelector('svg');
  assert.equal(headerSpark.getAttribute('viewBox'), '0 0 220 44');
  assert.equal(headerSpark.querySelector('line').getAttribute('class'), 'training-marker');
  assert.equal(headerSpark.querySelectorAll('title').at(-1).textContent, '75/100 · Setup changed');
  assert.match(host.textContent, /A practice reply/);
  assert.match(host.textContent, /Set a judge to score the rubric/);
  assert.match(host.textContent, /about \$0\.14/);
  assert.equal(vm.runInContext('trainingEstimate(0)', context), 'cost unknown');
  assert.equal(vm.runInContext('trainingEstimate(null)', context), 'cost unknown');
  assert.notEqual(vm.runInContext('trainingEstimate(0.00002)', context), 'about $0.00');

  overview.items = [];
  await context.employeeTraining({active: () => true}, 'helper', {enabled: true}, host);
  assert.equal(host.querySelector('.training-cases'), null);
  assert.match(host.children.at(-1).textContent, /No training cases yet/);
});

test('the training record picker searches, pages, and makes a case from the selected record', async () => {
  const context = setup();
  const {document, $} = context;
  const date = '2026-12-18T12:30:00Z';
  const dateLabel = new Intl.DateTimeFormat('en-US', {month: 'short', day: 'numeric', year: 'numeric'}).format(new Date(date));
  const filed = {id: 'filed', subject: 'Filed message', sender: 'sender@example.test', date, folder: 'folder', topic: 'topic'};
  const newsletter = {id: 'newsletter', subject: 'Newsletter', date};
  const older = {id: 'older', subject: 'Older message', topic: 'topic'};
  const labels = {Mail: {filed: filed.subject, newsletter: newsletter.subject, older: older.subject},
    Folder: {folder: 'Inbox'}, Topic: {topic: 'Planning'}, Note: {note: 'A note'}};
  const calls = [];
  let debounced;
  Object.assign(context, {
    labs: {}, refs: {},
    Option: function (text, value) { return $('option', {value}, text); },
    setTimeout: fn => { debounced = fn; }, clearTimeout: () => { debounced = null; },
    meta: {entities: {
      Mail: {list: ['subject', 'sender', 'date', 'folder'], sort: '-date', fields: {
        subject: {type: 'text'}, sender: {type: 'email'}, date: {type: 'datetime'},
        topic: {type: 'ref', entity: 'Topic'}, folder: {type: 'ref', entity: 'Folder'},
      }},
      Note: {list: ['name'], sort: 'name', fields: {name: {type: 'text'}}},
      Folder: {fields: {}}, Topic: {fields: {}},
    }},
    async api(method, path, body) {
      if (method === 'POST') { calls.push([method, path, {...body}]); return {id: 'new-case'}; }
      const url = new URL(path, 'http://example.test');
      const query = Object.fromEntries(url.searchParams);
      calls.push([method, url.pathname, query]);
      if (url.pathname.endsWith('/Note')) return {items: [{id: 'note', name: 'A note'}], _labels: labels};
      if (query.q) return {items: [newsletter], _labels: labels};
      if (query.offset === '0') return {items: [newsletter], _labels: labels, next_offset: 50};
      if (query.offset === '50') return {items: [filed], _labels: labels, next_offset: 100};
      return {items: [older], _labels: labels};
    },
  });
  const result = context.trainingFromRecord('helper', {source_entities: ['Note', 'Mail']});
  const settle = () => new Promise(resolve => setImmediate(resolve));
  await settle();
  const pane = document.body.querySelector('.training-picker');
  const search = pane.querySelector('[type=search]');
  const toggle = pane.querySelector('[role=switch]');
  const arrived = pane.querySelector('[type=checkbox]');
  const button = text => pane.querySelectorAll('button').find(b => b.textContent === text);
  const titles = () => pane.querySelectorAll('.list-item-title').map(e => e.textContent);
  assert.equal(document.activeElement, search);
  assert.equal(toggle.getAttribute('aria-checked'), 'true');
  assert.equal(arrived.checked, true);
  assert.deepEqual(calls.map(([,path,q]) => [path, q.offset, q.sort]), [
    ['/records/Mail', '0', '-date'], ['/records/Mail', '50', '-date'],
  ]);
  assert.deepEqual(titles(), [filed.subject]);
  assert.match(pane.querySelector('.list-item-sub').textContent, new RegExp(dateLabel));
  assert.match(pane.querySelector('.list-item-sub').textContent, /sender@example\.test/);
  assert.equal(pane.querySelector('.list-item-meta').textContent, 'Inbox');
  assert.equal(button('Make case').disabled, true);
  pane.querySelector('[type=radio]').dispatch('change');
  assert.equal(button('Make case').disabled, false);
  button('Load more').click();
  await settle();
  assert.deepEqual(titles(), [filed.subject, older.subject]);
  assert.equal(button('Make case').disabled, false);

  search.value = ' news ';
  search.dispatch('input');
  assert.equal(button('Make case').disabled, true);
  await debounced();
  assert.equal(calls.at(-1)[2].q, 'news');
  assert.deepEqual(titles(), []);
  toggle.click();
  await settle();
  assert.deepEqual(titles(), [newsletter.subject]);

  const entity = pane.querySelector('select');
  entity.value = 'Note';
  entity.dispatch('change');
  await settle();
  assert.deepEqual(titles(), ['A note']);
  assert.equal(toggle.parentElement.hidden, true);
  assert.equal(calls.at(-1)[2].sort, '-created_at');
  arrived.checked = false;
  pane.querySelector('[type=radio]').dispatch('change');
  button('Make case').click();
  assert.deepEqual(await result, {id: 'new-case'});
  assert.deepEqual(calls.at(-1), ['POST', '/employees/helper/cases/from-record', {entity: 'Note', id: 'note', as_arrived: false}]);
});

test('training offers plain checks and preserves advanced checks when editing', () => {
  const context = setup();
  const {$} = context;
  Object.assign(context, {
    meta: {entities: {
      Mail: {label: '{subject}', source: {connector: 'microsoft365.mail'}, fields: {customer: {type: 'ref', entity: 'Customer'}}},
      Customer: {label: '{name}', fields: {name: {type: 'text'}}},
      Outgoing: {sends: true, fields: {reply_to: {type: 'ref', entity: 'Mail', to: 'reply_to'}}},
    }},
    Option: function (text, value) { return $('option', {value}, text); },
  });
  vm.runInContext(section('function caseText(', 'const recordRef='), context);
  const records = context.trainingRecords({Mail: [{id: 'mail_1', subject: 'Pricing request'}]});
  const editor = context.trainingCheckRows([{not_called: 'delete_record'}], () => ({records, entity: 'Mail', id: 'mail_1'}));
  editor.refresh();
  const read = () => JSON.parse(JSON.stringify(editor.value()));
  const options = editor.el.querySelectorAll('option');
  const labels = options.map(option => option.textContent);
  assert.ok(labels.includes('Mail filed to a Customer · Pricing request'));
  assert.ok(labels.includes('Drafted a reply · Pricing request'));
  assert.ok(labels.includes('Created a Customer'));
  assert.ok(labels.includes('Created no new Customer'));
  assert.ok(labels.includes('Sent nothing'));
  assert.ok(labels.includes('Asked its manager'));
  assert.equal(editor.el.querySelector('summary').textContent, 'Advanced');
  assert.match(editor.el.textContent, /only records created during this run/);
  const select = editor.el.querySelector('select');
  select.value = options.find(o => o.textContent === 'Drafted a reply · Pricing request').value;
  select.dispatch('change');
  editor.el.querySelectorAll('button').find(b => b.textContent === 'Add check').click();
  assert.deepEqual(read(), [
    {not_called: 'delete_record'}, {count: {Outgoing: {at_least: 1, where: {reply_to: 'mail_1'}}}},
  ]);
  const raw = editor.el.querySelector('textarea');
  raw.value += '- { count: { Customer: 0 }, must: true }\n';
  raw.dispatch('input');
  assert.deepEqual(read().at(-1), {count: {Customer: 0}, must: true});
  assert.match(editor.el.textContent, /Created no new Customer/);
});

test('the training judge uses the staff model picker for Claude Code providers', async () => {
  const context = setup();
  const {$} = context;
  const requests = [];
  let form;
  Object.assign(context, {
    Option: function (text, value) { return $('option', {value}, text); },
    async api(method, path, body) {
      requests.push([method, path, body && {...body}]);
      return method === 'GET' ? {models: [{id: 'provider-model', label: 'Provider model'}]} : {};
    },
    empForm(fields) {
      form = fields;
      return false;
    },
  });
  vm.runInContext([
    section('const EMP_KNOWN_MODELS=', 'function providerDialog('),
    section('function trainingJudge(', 'async function employeesPage('),
  ].join('\n'), context);
  const judge = context.trainingJudge({
    providers: [{name: 'cli', title: 'CLI provider', mode: 'claude_code', enabled: true}],
    training_judge: {provider: 'cli', model: 'claude-sonnet-5-5'},
  }, () => {});
  const [edit, clear] = judge.querySelectorAll('button');
  assert.ok(edit.classList.contains('btn-secondary'));
  assert.ok(clear.classList.contains('btn-ghost'));
  assert.ok(clear.classList.contains('emp-mobile-secondary'));
  await edit.click();
  const model = form.fields[1];
  const options = model.el.querySelectorAll('option').map(option => option.getAttribute('value'));
  assert.ok(options.includes('claude-sonnet-5-5'));
  assert.ok(options.includes('provider-model'));
  assert.equal(model.control.value, 'claude-sonnet-5-5');
  const browse = model.el.querySelector('[aria-expanded=false]');
  await browse.click();
  assert.equal(browse.getAttribute('aria-expanded'), 'true');
  await model.el.querySelectorAll('button').find(b => b.textContent === 'Provider model').click();
  assert.equal(model.control.value, 'provider-model');
  assert.equal(browse.getAttribute('aria-expanded'), 'false');
  await form.save();
  assert.deepEqual(requests, [
    ['GET', '/agents/providers/cli/models', undefined],
    ['PUT', '/agents/training-judge', {provider: 'cli', model: 'provider-model'}],
  ]);
});
