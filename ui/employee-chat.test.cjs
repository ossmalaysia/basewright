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
  section('const EMP_EFFORT=', 'const empUsd='),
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

const proposal = {
  id: 'proposal-id', agent: 'helper', status: 'open', actions: ['apply','edit','dismiss'],
  proposal: {title: 'Triage', kind: 'schedule', every_minutes: 15, task: 'Review open tickets.', enabled: true},
};
const buttons = card => card.querySelectorAll('button').map(button => button.textContent);

test('a create card shows the trigger, task, enabled state and actions', async () => {
  const clicks = [];
  const card = employeeJobCard(proposal, (action, card) => clicks.push([action,card.id]));
  assert.equal(card.querySelector('h3').textContent, 'Triage');
  assert.match(card.textContent, /Every 15 min · On/);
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
  assert.match(card.textContent, /Ticket · Changed · Off/);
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

  assert.match(page.querySelector('.emp-chat-header').textContent, /Default: model-a/);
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
