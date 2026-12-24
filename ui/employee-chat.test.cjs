const {test} = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const {section, recordDom} = require('./record-test-support.cjs');

const {document, main, $} = recordDom();
document.createElement = tag => $(tag);
document.createTextNode = text => text;
const context = vm.createContext({
  catalogs: {ms: require('./i18n/ms.json'), 'zh-CN': require('./i18n/zh-CN.json')}, language: 'en',
  document, $, etitle: entity => entity, Option: function(label,value){return $('option',{value},label)}, meta: {app: {labels: {employee: 'workspace assistant'}}}});
vm.runInContext([
  'const locale=undefined;',
  section('function uiText(', 'function languagePicker('),
  section('const ICONS={', '// built-in templates'),
  section('const ui={', '// Optional records/searchRecords'),
  section('function mdHref(', '\n// HTML shown as it renders'),
  section('const EMP_RUN=', 'const empFacts='),
  section('const empFacts=', 'function empChecks('),
  section('function employeeDraftHref(', 'function employeeSetup('),
  section('function employeeChatKeydown(', 'async function employeeRunPage('),
].join('\n'), context);
const {employeeChat, employeeChatMessage, employeeChatKeydown, employeeJobCard, employeeSteps} = context;
const who = () => $('span', {}, 'Employee');
const payload = '**Bold**\n<img src=x onerror=alert(1)>\n[x](javascript:alert(1))\n[notes](https://example.test/notes)';

test('chat names and initials use the personal name with the role as a subtitle', async () => {
  let start;
  Object.assign(context, {
    setTimeout: callback => { start = callback; },
    clearTimeout() {},
    getComputedStyle: () => ({paddingLeft: '12px', paddingRight: '56px', fontSize: '14px'}),
    api: async (_method, path) => path.endsWith('/chats') ? {items: []} : {
      conversation: 'current', enabled: true, status: 'done', questions: [],
      messages: [{role: 'assistant', text: 'Ready.'}],
    },
  });
  const page = employeeChat({active: () => true}, 'helper', {
    name: 'helper', display_name: 'Riley Ortiz', title: 'Support Specialist', enabled: true,
  });
  main.replaceChildren(page);
  const header = page.querySelector('.emp-chat-header');
  assert.equal(header.querySelector('.emp-chat-name').textContent, 'Riley Ortiz');
  assert.equal(header.querySelector('.emp-role').textContent, 'Support Specialist');
  assert.equal(header.querySelector('.emp-chat-avatar').textContent, 'RO');
  start();
  await new Promise(resolve => setImmediate(resolve));
  const author = page.querySelector('.emp-chat-who');
  assert.equal(author.querySelector('.emp-msg-who').textContent, 'Riley Ortiz Support Specialist');
  assert.equal(author.querySelector('.emp-chat-avatar').textContent, 'RO');
  assert.equal(vm.runInContext("empInitials({display_name:'Riley',title:'Support Specialist'})", context), 'R');
  assert.equal(employeeSteps([], {working: true, workingName: 'Riley'}).querySelector('summary').textContent, 'Riley is working…');
});

test('employee replies render safe Markdown', () => {
  const reply = employeeChatMessage({role: 'assistant', text: payload}, who);
  assert.equal(reply.querySelector('strong').textContent, 'Bold');
  assert.equal(reply.querySelectorAll('img').length, 0);
  assert.match(reply.textContent, /<img src=x onerror=alert\(1\)>/);
  const elements = root => [root, ...root.children.filter(node => typeof node !== 'string').flatMap(elements)];
  for (const node of elements(reply)) {
    assert.ok(Object.keys(node.attrs).every(name => !/^on/i.test(name)));
    assert.doesNotMatch(node.getAttribute('href') ?? '', /^javascript:/i);
  }
  assert.deepEqual(reply.querySelectorAll('a').map(a => a.getAttribute('href')), ['https://example.test/notes']);
});

test('assistant replies attribute their reported model and effort, with a provider fallback', () => {
  const reply = message => employeeChatMessage({role: 'assistant', text: 'Done.', ...message}, who).querySelector('.emp-chat-model')?.textContent;
  assert.equal(reply({model: 'claude-opus-5-5', effort: 'high'}), 'claude-opus-5-5 · high');
  assert.equal(reply({model: 'claude-opus-5-5', effort: 'off'}), 'claude-opus-5-5');
  assert.equal(reply({provider_title: 'Local models'}), 'Local models');
  assert.equal(reply({}), undefined);
});

test('working steps show the newest label and completed steps start collapsed', () => {
  const steps = [{label: 'Searching records…'}, {label: 'Reading {name}…', name: 'Ticket T-0012'}];
  const working = employeeSteps(steps, {working: true});
  assert.match(working.querySelector('summary').textContent, /Working… \(2 steps\)/);
  assert.equal(working.querySelector('.emp-steps-latest').textContent, 'Reading Ticket T-0012…');
  const finished = employeeSteps(steps);
  assert.equal(finished.querySelector('summary').textContent, 'Show 2 steps');
  assert.equal(finished.open, false);
  assert.equal(finished.querySelectorAll('li').length, 2);
});

test('completed step counts use singular and plural labels in each language', t => {
  t.after(() => { context.language = 'en'; });
  const step = {label: 'Searching records…'};
  for (const [language, singular, plural] of [
    ['en', 'Show 1 step', 'Show 2 steps'],
    ['ms', 'Tunjukkan 1 langkah', 'Tunjukkan 2 langkah'],
    ['zh-CN', '显示 1 个步骤', '显示 2 个步骤'],
  ]) {
    context.language = language;
    assert.equal(employeeSteps([step]).querySelector('summary').textContent, singular);
    assert.equal(employeeSteps([step, step]).querySelector('summary').textContent, plural);
  }
});

const proposal = {
  id: 'proposal-id', agent: 'helper', status: 'open', actions: ['apply','edit','dismiss'],
  proposal: {title: 'Triage', kind: 'schedule', every_minutes: 15, task: 'Review open tickets.', enabled: true},
};
const buttons = card => card.querySelectorAll('button').map(button => button.textContent);

test('a create card shows the trigger, task, enabled state and actions', async () => {
  const clicks = [];
  const card = employeeJobCard(proposal, (action, card) => clicks.push([action,card.id]));
  assert.equal(card.querySelector('h3').textContent, 'Triage');
  assert.match(card.textContent, /Every 15 minutes · On/);
  assert.match(card.textContent, /Review open tickets[.]/);
  assert.deepEqual(buttons(card), ['Create', 'Edit', 'Dismiss']);
  await card.querySelector('button').click();
  assert.deepEqual(clicks, [['apply','proposal-id']]);
  assert.deepEqual(buttons(employeeJobCard({...proposal, actions: undefined})), []);
});

test('an update card lists only its changed fields and links to the decided job', () => {
  const update = {...proposal, job: 'job-id', proposal: {...proposal.proposal, kind: 'watch', entity: 'Ticket', event: 'changed', enabled: false},
    changes: [{field: 'event', before: 'created', after: 'changed'}, {field: 'enabled', before: true, after: false}]};
  const card = employeeJobCard(update);
  assert.match(card.textContent, /When a Ticket changes · Off/);
  assert.deepEqual(buttons(card), ['Update', 'Edit', 'Dismiss']);
  assert.deepEqual(card.querySelectorAll('.emp-job-change').map(n => n.textContent), ['When it is: Added → Changed', 'Status: On → Off']);
  assert.deepEqual(card.querySelectorAll('del').map(n => n.textContent), ['Added', 'On']);
  const applied = employeeJobCard({...update, status: 'applied', decided_by: 'owner', applied_job: 'job-id', actions: []});
  assert.match(applied.textContent, /Updated by owner/);
  assert.equal(applied.querySelector('a').getAttribute('href'), '#/Employees/helper?job=job-id');
  assert.deepEqual(buttons(employeeJobCard({...update, status: 'stale', actions: ['refresh','dismiss']})), ['Refresh','Dismiss']);
});

test('update rows show minute units and clip long task values', () => {
  const oldExcerpt = `${'a'.repeat(78)}📋`;
  const newExcerpt = 'b'.repeat(79);
  const before = `${oldExcerpt} old task`;
  const after = `${newExcerpt} new task`;
  const card = employeeJobCard({...proposal, job: 'job-id', proposal: {...proposal.proposal, every_minutes: 720, task: after},
    changes: [{field: 'every_minutes', before: 1440, after: 720}, {field: 'task', before, after}]});
  assert.deepEqual(card.querySelectorAll('.emp-job-change').map(n => n.textContent), [
    'Every: 1440 min → 720 min',
    `What it does: ${oldExcerpt}… → ${newExcerpt}…`,
  ]);
  assert.deepEqual(card.querySelectorAll('del').map(n => n.textContent), ['1440 min', `${oldExcerpt}…`]);
  assert.equal(card.querySelector('.emp-job-task').textContent, after);
});

test('update rows localize the field labels and minute units', t => {
  t.after(() => { context.language = 'en'; });
  const update = {...proposal, job: 'job-id', changes: [
    {field: 'every_minutes', before: 1440, after: 720},
    {field: 'task', before: 'Review tickets.', after: 'Review open tickets.'},
  ]};
  for (const [language, every, task] of [
    ['ms', 'Setiap: 1440 min → 720 min', 'Perkara yang dilakukan:'],
    ['zh-CN', '间隔: 1440 分钟 → 720 分钟', '工作内容:'],
  ]) {
    context.language = language;
    const card = employeeJobCard(update);
    assert.deepEqual(card.querySelectorAll('.emp-job-change').map(n => n.textContent), [
      every, `${task} Review tickets. → Review open tickets.`,
    ]);
  }
});

test('the person’s message stays plain text', () => {
  const text = payload + '\nhttps://example.test/' + 'long-reference'.repeat(20);
  const message = employeeChatMessage({role: 'user', text}, who);
  assert.equal(message.querySelector('.emp-msg-mine').textContent, text);
  assert.equal(message.querySelector('strong,a,img'), null);
});

test('Enter sends, Shift+Enter inserts a new line, and IME Enter keeps composing', () => {
  const box = $('textarea');
  box.value = 'Hello';
  let sends = 0;
  box.onkeydown = event => employeeChatKeydown(event, () => { sends++; });
  box.dispatch('keydown', {key: 'Enter'});
  assert.equal(sends, 1);
  assert.equal(box.value, 'Hello');
  box.dispatch('keydown', {key: 'Enter', shiftKey: true});
  assert.equal(box.value, 'Hello\n');
  box.dispatch('keydown', {key: 'Enter', isComposing: true});
  box.dispatch('keydown', {key: 'Enter', keyCode: 229});
  assert.equal(sends, 1);
});

test('history reopens by ID, sending continues it, and an unchanged poll keeps the message nodes', async () => {
  const base = '/agents/employees/helper/chat';
  const stamp = '2026-12-15T12:00:00.000Z';
  const chat = (conversation, text) => ({conversation, status: 'done', enabled: true,
    messages: [{role: 'user', text, at: stamp}], questions: [], memory: []});
  const old = chat('old', 'Older topic');
  const recent = chat('recent', 'Recent topic');
  const items = [recent, old].map(c => ({id: c.conversation, title: c.messages[0].text, updated_at: stamp}));
  const calls = [], timers = new Map();
  let nextTimer = 0;
  const queued = {...old, status: 'queued', messages: [...old.messages, {role: 'user', text: 'Continue here'}]};
  Object.assign(context, {
    setTimeout(callback, delay) { const id = ++nextTimer; timers.set(id, {callback, delay}); return id; },
    clearTimeout(id) { timers.delete(id); },
    getComputedStyle: () => ({paddingLeft: '12px', paddingRight: '56px', fontSize: '14px'}),
    ago: () => 'yesterday',
    async api(method, path, body) {
      calls.push([method, path, body]);
      if (path === `${base}s`) return {items};
      if (method === 'POST') return body.new ? {...chat('new', body.message), status: 'queued'} : queued;
      if (path === `${base}?conversation=old`) return calls.some(([m]) => m === 'POST') ? queued : old;
      assert.equal(path, base);
      return recent;
    },
  });
  const flush = () => new Promise(resolve => setImmediate(resolve));
  const fireTimer = async delay => {
    const [id, {callback}] = [...timers].find(([, job]) => job.delay === delay);
    timers.delete(id);
    callback();
    await flush();
  };

  const page = employeeChat({active: () => true}, 'helper', {
    title: 'Helper', enabled: true, supports_effort: true, effort: 'medium', default_model: 'model-a',
  });
  main.replaceChildren(page);
  const log = page.querySelector('[role=log]');
  log.clientHeight = 400;
  log.scrollHeight = 400;
  log.scrollTop = 0;
  await fireTimer(0);
  assert.match(log.textContent, /Recent topic/);
  assert.equal(timers.size, 0);
  const [recentButton, oldButton] = page.querySelectorAll('.emp-chat-select');
  assert.equal(recentButton.getAttribute('aria-current'), 'true');
  await oldButton.click();
  assert.match(log.textContent, /Older topic/);
  assert.equal(oldButton.getAttribute('aria-current'), 'true');

  const model = page.querySelector('.emp-chat-model-phone');
  assert.equal(model.textContent, 'Default: model-a');
  assert.equal(model.title, model.textContent);
  assert.equal(page.querySelector('.emp-chat-model-desktop').textContent, model.textContent);
  assert.equal(page.querySelector('.emp-chat-name').textContent, 'Helper');
  assert.equal(page.querySelector('.emp-chat-avatar').textContent, 'H');
  assert.equal(page.querySelector('.emp-role'), null);
  const effort = page.querySelector('select');
  assert.equal(effort.value, 'medium');
  effort.value = 'high';
  const box = page.querySelector('textarea');
  box.value = 'Continue here';
  box.clientWidth = 500;
  box.dispatch('input');
  box.dispatch('keydown', {key: 'Enter'});
  await flush();
  assert.deepEqual(JSON.parse(JSON.stringify(calls.find(([m]) => m === 'POST')[2])), {message: 'Continue here', conversation: 'old', effort: 'high'});
  const message = log.firstChild;
  await fireTimer(2000);
  assert.equal(log.firstChild, message);

  const newChat = page.querySelector('.emp-chat-header').querySelectorAll('button').find(b => b.textContent === 'New chat');
  newChat.click();
  assert.match(log.textContent, /Chat with Helper/);
  assert.match(log.textContent, /tell your workspace assistant how you like to work/);
  assert.equal(timers.size, 0);
  box.value = 'A fresh start';
  box.dispatch('input');
  box.dispatch('keydown', {key: 'Enter'});
  await flush();
  assert.deepEqual(JSON.parse(JSON.stringify(calls.filter(([m]) => m === 'POST').at(-1)[2])), {message: 'A fresh start', new: true, effort: 'medium'});
});

test('schedule wording uses hours and days and describes record triggers', () => {
  for (const [every_minutes, expected] of [
    [60, 'Every hour'], [1440, 'Every day'], [180, 'Every 3 hours'], [75, 'Every 75 minutes'],
  ]) {
    assert.equal(context.employeeScheduleWords({kind: 'schedule', every_minutes}), expected);
  }
  assert.equal(context.employeeScheduleWords({kind: 'watch', entity: 'Ticket', event: 'created'}), 'When a Ticket is added');
  assert.equal(context.employeeScheduleWords({kind: 'watch', entity: 'Ticket', event: 'changed'}), 'When a Ticket changes');
});

test('Needs you shows email drafts and questions, with actions, and disappears when empty', async () => {
  const calls = [];
  const drafts = [{entity: 'OutgoingMail', id: 'draft-1', subject: 'Order update',
    to: ['support@example.test'], job_title: 'Daily review',
    decisions: [{kind: 'send_back', move: 'return'}, {kind: 'send', move: 'send'}]}];
  const questions = [{id: 'q1', question: 'Which queue?', suggestions: ['General', 'Billing']}];
  const needs = context.employeeNeedsYou({drafts, questions}, {
    draft: (draft, move) => calls.push([draft.id, move.move]),
    answer: (question, answer) => calls.push([question.id, answer]),
  });
  assert.equal(needs.querySelector('h3').textContent, 'Needs you (2)');
  assert.match(needs.textContent, /EmailOrder update · to support@example[.]test · from the “Daily review” job/);
  assert.match(needs.textContent, /QuestionWhich queue[?]/);
  assert.equal(needs.querySelector('a').href, '#/OutgoingMail/draft-1');
  const actions = needs.querySelectorAll('button');
  assert.deepEqual(actions.map(b => b.textContent), ['Send back', 'Approve and send', 'Answer…', 'General', 'Billing']);
  await actions[0].click();
  await actions[3].click();
  assert.deepEqual(calls, [['draft-1', 'return'], ['q1', 'General']]);
  assert.equal(context.employeeNeedsYou({drafts: [], questions: []}, {}), null);
});

test('a task choice only appears for an offer and starts a normal run in that chat', async () => {
  const message = {role: 'assistant', text: 'I can check the records.', turn: 2};
  let current = message, queued = false, timer;
  const calls = [], run = {id: 'run-1', agent: 'helper', task: 'Review open tickets', status: 'queued', chat_turn: 2, cost: 0};
  Object.assign(context, {
    setTimeout(fn) { timer = fn; },
    clearTimeout() {},
    getComputedStyle: () => ({paddingLeft: '12px', paddingRight: '56px', fontSize: '14px'}),
    async api(method, path, body) {
      calls.push([method, path, body]);
      if (path.endsWith('/chats')) return {items: []};
      if (method === 'POST' && path.endsWith('/runs')) {
        queued = true;
        return run;
      }
      return {conversation: 'chat-1', status: 'done', enabled: true, turn: 2, messages: [current],
        questions: [], tasks: queued ? [run] : []};
    },
  });
  let refresh;
  const page = employeeChat({active: () => true}, 'helper', {name: 'helper', enabled: true, can_hand_over_task: true}, {},
    {setRefresh: callback => { refresh = callback; }});
  main.replaceChildren(page);
  timer();
  const flush = () => new Promise(resolve => setImmediate(resolve));
  await flush();
  assert.equal(page.querySelector('.emp-task-choice'), null);
  current = {...message, offer_task: 'Review open tickets'};
  refresh();
  await flush();
  const choice = page.querySelector('.emp-task-choice');
  assert.match(choice.textContent, /Shall I run it as a task[?]/);
  const [runButton, answerButton] = choice.querySelectorAll('button');
  assert.equal(answerButton.textContent, 'Just answer here');
  await runButton.click();
  assert.deepEqual(JSON.parse(JSON.stringify(calls.find(([method]) => method === 'POST'))),
    ['POST', '/agents/employees/helper/runs', {task: 'Review open tickets', conversation: 'chat-1', turn: 2}]);
  assert.match(page.querySelector('.emp-task-card').textContent, /Review open tickets.*Queued/);
  assert.equal(page.querySelector('.emp-task-choice'), null);
});

test('Undo on a saved-memory reply deletes that memory and refreshes the reply', async () => {
  const calls = [];
  let timer, saved = true;
  Object.assign(context, {
    setTimeout(fn) { timer = fn; },
    clearTimeout() {},
    getComputedStyle: () => ({paddingLeft: '12px', paddingRight: '56px', fontSize: '14px'}),
    async api(method, path) {
      calls.push([method, path]);
      if (path.endsWith('/chats')) return {items: []};
      if (method === 'DELETE') { saved = false; return {}; }
      return {conversation: 'chat-1', status: 'done', enabled: true, questions: [],
        messages: [{role: 'assistant', text: 'I’ll use short subjects.',
          saved_memory: saved ? [{id: 'fact 1', subject: 'Subject length'}] : []}]};
    },
  });
  const page = employeeChat({active: () => true}, 'helper', {name: 'helper', enabled: true});
  main.replaceChildren(page);
  timer();
  await new Promise(resolve => setImmediate(resolve));
  const chip = page.querySelector('.emp-memory-saved');
  assert.match(chip.textContent, /✓ Saved to memory: Subject length/);
  await chip.querySelectorAll('button').find(b => b.textContent === 'Undo').click();
  assert.ok(calls.some(([method, path]) => method === 'DELETE' && path === '/agents/employees/helper/memory/fact%201'));
  assert.equal(page.querySelector('.emp-memory-saved'), null);
});

test('draft decisions use the record move, with confirmation and the displayed version', async () => {
  vm.runInContext(section('// Record pages and employee mail decisions', '// The fields a move asks for'), context);
  const {ui} = vm.runInContext('({ui})', context);
  const calls = [];
  let confirm = false, version = 7;
  context.meta.entities = {OutgoingMail: {sends: true, lifecycle: {field: 'stage',
    transitions: [{name: 'send', from: ['Submitted'], to: 'Sending'}, {name: 'return', from: ['Submitted'], to: 'Draft'}]}}};
  Object.assign(context, {
    recordPath: (entity, id) => `/records/${entity}/${id}`,
    askInputs: async () => ({reason: 'Please review the address.'}),
    async api(method, path, body) {
      calls.push([method, path, body]);
      return method === 'GET' ? {id:'one', version, stage: 'Submitted'} : {};
    },
  });
  ui.toast = () => {};
  ui.confirm = async () => confirm;
  const draft = {entity: 'OutgoingMail', id: 'one', subject: 'Order update', state: 'Submitted', version};
  const send = {kind: 'send', move: 'send', inputs: [], to: 'Sending'};
  assert.equal(await context.employeeDraftMove(draft, send, 'Approve and send'), false);
  assert.equal(calls.length, 1);
  confirm = true;
  await context.employeeDraftMove(draft, send, 'Approve and send');
  assert.deepEqual(JSON.parse(JSON.stringify(calls.at(-1))), ['PATCH', '/records/OutgoingMail/one', {stage:'Sending', version:7}]);
  await context.employeeDraftMove(draft, {kind: 'send_back', move: 'return', to: 'Draft', inputs: [{field: 'reason'}]}, 'Send back');
  assert.deepEqual(JSON.parse(JSON.stringify(calls.at(-1))), ['PATCH', '/records/OutgoingMail/one', {reason:'Please review the address.', stage:'Draft', version:7}]);
  version++;
  await assert.rejects(context.employeeDraftMove(draft, send, 'Approve and send'), /This draft changed/);
  assert.equal(calls.at(-1)[0], 'GET');
});
