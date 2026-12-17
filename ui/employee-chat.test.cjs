const {test} = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const {section, recordDom} = require('./record-test-support.cjs');

const {document, main, $} = recordDom();
document.createElement = tag => $(tag);
document.createTextNode = text => text;
const context = vm.createContext({document, $, meta: {app: {labels: {employee: 'workspace assistant'}}}});
vm.runInContext([
  "const catalogs={}, language='en',locale=undefined;",
  section('function uiText(', 'function languagePicker('),
  section('const ICONS={', '// built-in templates'),
  section('const ui={', '// Optional records/searchRecords'),
  section('function mdHref(', '\n// HTML shown as it renders'),
  section('function employeeChatKeydown(', 'async function employeeRunPage('),
].join('\n'), context);
const {employeeChat, employeeChatMessage, employeeChatKeydown} = context;
const who = () => $('span', {}, 'Employee');
const payload = '**Bold**\n<img src=x onerror=alert(1)>\n[x](javascript:alert(1))\n[notes](https://example.test/notes)';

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

test('the person’s message stays plain text', () => {
  const message = employeeChatMessage({role: 'user', text: payload}, who);
  assert.equal(message.textContent, payload);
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

  const page = employeeChat({active: () => true}, 'helper', {title: 'Helper', enabled: true});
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

  const box = page.querySelector('textarea');
  box.value = 'Continue here';
  box.clientWidth = 500;
  box.dispatch('input');
  box.dispatch('keydown', {key: 'Enter'});
  await flush();
  assert.deepEqual(JSON.parse(JSON.stringify(calls.find(([m]) => m === 'POST')[2])), {message: 'Continue here', conversation: 'old'});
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
  assert.deepEqual(JSON.parse(JSON.stringify(calls.filter(([m]) => m === 'POST').at(-1)[2])), {message: 'A fresh start', new: true});
});
