// The contact form and the copy buttons of the home page. Run with: node --test site/contact-form.test.cjs
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const html = fs.readFileSync(path.join(__dirname, 'public', 'index.html'), 'utf8');
const script = html.slice(html.lastIndexOf('<script>') + 8, html.lastIndexOf('</script>'));

function element(name, value = '') {
  const attributes = {};
  return {
    name, value, checked: false, className: '', textContent: '', focused: false,
    setAttribute(key, text) { attributes[key] = text; }, removeAttribute(key) { delete attributes[key]; },
    getAttribute: key => attributes[key], focus() { this.focused = true; },
    addEventListener(kind, run) { this[kind] = run; },
  };
}

// `fetch` answers for the mail service; `write` for the clipboard. `places` lists where the message of the form was put.
function open({fetch, write} = {}) {
  const places = [];
  const status = element('status');
  const button = element('button');
  const elements = Object.fromEntries(['name', 'company', 'email', 'topic', 'message', 'botcheck', 'consent'].map(name => [name, element(name)]));
  for (const field of Object.values(elements)) field.closest = () => ({after: node => places.push([field.name, node.name])});
  const form = Object.assign(element('form'), {
    elements, querySelector: () => button, append: node => places.push(['end', node.name]), reset() { elements.message.value = ''; },
  });
  const command = {textContent: 'npx @ossmalaysia/basewright dev'};
  const copy = Object.assign(element('copy'), {parentElement: {querySelector: what => what === 'pre' ? command : null}});
  const selected = [];
  const sent = [];
  const context = vm.createContext({
    document: {querySelectorAll: () => [copy], getElementById: id => id === 'contact-form' ? form : status},
    navigator: write ? {clipboard: {writeText: write}} : {}, getSelection: () => ({selectAllChildren: node => selected.push(node)}),
    setTimeout() {}, fetch: (...asked) => { sent.push(asked); return fetch(...asked); }, AbortSignal,
  });
  context.window = context;
  vm.runInContext(script, context);
  return {
    elements, status, button, places, copy, command, selected, sent,
    fill() { Object.assign(elements.name, {value: 'Mira'}); elements.email.value = 'mira@example.com'; elements.message.value = 'An app for our workshop'; elements.consent.checked = true; },
    async send() { form.submit({preventDefault() {}}); for (let turn = 0; turn < 6; turn++) await new Promise(setImmediate); },
  };
}

test('what is wrong with a field stands beside it, and moves on to the next one', async () => {
  const page = open();
  await page.send();
  assert.equal(page.status.textContent, 'Please enter your name.');
  assert.deepEqual(page.places, [['name', 'status']]);
  assert.equal(page.elements.name.getAttribute('aria-invalid'), 'true');
  assert.equal(page.elements.name.getAttribute('aria-describedby'), 'cf-status');
  page.elements.name.value = 'Mira';
  await page.send();
  assert.deepEqual(page.places.slice(1), [['end', 'status'], ['email', 'status']]);
  assert.equal(page.elements.name.getAttribute('aria-invalid'), undefined);
  assert.ok(page.elements.email.focused);
  assert.deepEqual(page.sent, []);
});

test('a sent message says so at the end of the form', async () => {
  const page = open({fetch: async () => ({json: async () => ({success: true})})});
  page.fill();
  page.elements.consent.checked = false;
  await page.send();
  page.elements.consent.checked = true;
  await page.send();
  assert.match(page.status.textContent, /^Thanks\./);
  assert.deepEqual(page.places.at(-1), ['end', 'status']);
  assert.equal(page.button.disabled, false);
});

test('a fault of the mail service is not blamed on the connection', async () => {
  const page = open({fetch: async () => ({json: async () => { throw new SyntaxError('Unexpected token <'); }})});
  page.fill();
  await page.send();
  assert.equal(page.status.textContent, 'Your message could not be sent just now. Please try again in a few minutes.');
  assert.equal(page.elements.message.value, 'An app for our workshop');
});

test('without a connection, or without an answer, the form can be sent again', async () => {
  const page = open({fetch: async () => { throw new TypeError('Failed to fetch'); }});
  page.fill();
  await page.send();
  assert.match(page.status.textContent, /Check your connection/);
  assert.equal(page.button.disabled, false);
  assert.ok(page.sent[0][1].signal instanceof AbortSignal);
  const silent = open({fetch: async () => { throw new DOMException('timed out', 'TimeoutError'); }});
  silent.fill();
  await silent.send();
  assert.match(silent.status.textContent, /^We got no answer/);
  assert.equal(silent.button.disabled, false);
});

test('a command that the browser refuses to copy is selected', async () => {
  for (const [write, word, selected] of [[async () => {}, 'Copied', 0], [async () => { throw new Error('NotAllowedError'); }, 'Selected', 1], [undefined, 'Selected', 1]]) {
    const page = open({write});
    page.copy.click();
    await new Promise(setImmediate);
    assert.equal(page.copy.textContent, word);
    assert.equal(page.selected.length, selected);
  }
});
