const {test} = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const {section, recordDom} = require('./record-test-support.cjs');

const base = '/agents/employees/sales-assistant';
const mailbox = 'sam@example.test';
const otherMailbox = 'sales@example.test';
const email = {
  connector: 'microsoft365.mail', mailbox, display_name: 'Sam', approval: 'manager', daily_cap: 20,
  sent_today: 3, always_cc: ['sales-ops@example.test'], on_receive_job: 'daily', signature: 'Sam · Sales',
};
const button = (el, label) => el.querySelectorAll('button').find(b => b.textContent === label);

async function setup({admin = true, settings = email, mailboxes = [mailbox, otherMailbox], saveError} = {}) {
  const {document, main, $} = recordDom();
  const element = Object.getPrototypeOf(main);
  const setAttribute = element.setAttribute;
  element.setAttribute = function (name, value) {
    setAttribute.call(this, name, value);
    if (name === 'value') this.value = value;
  };
  const detail = {name: 'sales-assistant', display_name: 'Sam', title: 'Sales assistant', manager: 'Riley',
    enabled: true, mailbox, email: settings, jobs: [{id: 'daily', title: 'Daily pipeline review', kind: 'schedule', every_minutes: 1440}]};
  const calls = [];
  const context = vm.createContext({document, main, $, URLSearchParams, queueMicrotask,
    location: {hash: ''}, screenTiming: {cancel() {}},
    meta: {app: {labels: {employee: 'workspace assistant'}}, entities: {OutgoingMail: {send: {connector: 'microsoft365.mail'}}}},
    Option: function (label, value) { return $('option', {value}, label); },
    api: async (method, path, payload) => {
      if (method === 'GET') return path === base ? structuredClone(detail) : {admin, mailboxes};
      calls.push([method, path, JSON.parse(JSON.stringify(payload))]);
      if (saveError) throw saveError;
      if (payload.mailbox) detail.mailbox = payload.mailbox;
      detail.email = payload.email && {...payload.email, mailbox: detail.mailbox, sent_today: 0};
      return structuredClone(detail);
    },
  });
  vm.runInContext([
    "const catalogs={}, language='en', locale='en-US';",
    section('function uiText(', 'function languagePicker('),
    section('const ICONS={', '// built-in templates'),
    section('let uiId=0;', '// Optional records/searchRecords'),
    section('const canSeeEmployees=', 'function empChecks('),
    section('function empForm(', 'function skillHasLinks('),
    section('function employeeMailboxField(', 'function employeeDialog('),
    section('const employeeAvatar=', 'async function employeesPage('),
    section('function employeeDraftHref(', 'function employeeWork('),
    section('async function employeePage(', 'const trainingPath='),
    section('function employeeScheduleWords(', 'function employeeJobCard('),
    'function employeeChat(){return ui.el("div","emp-chat-layout")}',
  ].join('\n'), context);
  await context.employeePage({active: () => true}, detail.name);
  const card = name => main.querySelector('.emp-setup').children.find(el => el.dataset.employeeSetup === name);
  return {calls, document, card, open() {
    const closed = button(card('email'), settings ? 'Edit' : 'Set up email').click();
    return {closed, pane: document.body.querySelector('#employee-email-account').firstChild};
  }};
}

function field(pane, name) {
  const label = pane.querySelectorAll('label').find(el => el.textContent === name);
  return pane.querySelector('#'+label.getAttribute('for'));
}

test('setup shows the email mode, CC and receive trigger to non-admins without edit actions', async () => {
  const cases = [
    ['manager', 'Riley approves every email'],
    ['known_threads', 'Replies in existing threads by itself, up to 20 a day · Riley approves the rest · 3 sent today'],
    ['auto', 'Sends by itself, up to 20 a day · 3 sent today'],
    [null, 'No email yet'],
  ];
  for (const [mode, wording] of cases) {
    const {card} = await setup({admin: false, settings: mode && {...email, approval: mode}});
    const cardEmail = card('email');
    const row = cardEmail.querySelector('.emp-setup-row');
    assert.equal(button(cardEmail, 'Edit'), undefined);
    assert.equal(button(cardEmail, 'Set up email'), undefined);
    if (mode) {
      assert.equal(row.querySelector('.emp-chips').firstChild, mailbox);
      assert.equal(row.querySelector('.chip').textContent, 'On');
      assert.equal(row.querySelector('.field-hint').textContent, `${wording} · CC sales-ops@example.test`);
    } else {
      assert.equal(row.textContent, wording);
    }
    assert.equal(card('schedule').textContent.includes(`When email arrives at ${mailbox} · Daily pipeline review`), !!mode);
  }
});

test('auto mode requires confirmation and cancelling keeps the previous selection', async () => {
  const {document, open, calls} = await setup({settings: {...email, approval: 'known_threads'}});
  const {pane, closed} = open();
  const radios = pane.querySelectorAll('[type=radio]');
  const auto = radios.find(r => r.value === 'auto');
  const active = () => radios.find(r => r.checked).value;
  assert.equal(active(), 'known_threads');

  const selectAuto = auto.dispatch('change');
  const confirmation = document.body.children.at(-1);
  assert.equal(confirmation.querySelector('.dialog-title').textContent, 'Let Sam send email without approval?');
  assert.match(confirmation.querySelector('.dialog-body').textContent, /20 emails a day.*written by an AI assistant/);
  assert.equal(active(), 'known_threads');
  assert.deepEqual(calls, []);
  button(confirmation, 'Cancel').click();
  await selectAuto;
  assert.equal(active(), 'known_threads');
  assert.ok(pane.isConnected);

  const confirmAuto = auto.dispatch('change');
  button(document.body.children.at(-1), 'Allow sending').click();
  await confirmAuto;
  assert.equal(active(), 'auto');
  const cap = field(pane, 'Daily email cap');
  assert.equal(cap.closest('.field').hidden, false);
  assert.equal(Number(cap.value), 20);
  cap.value = '12';
  cap.dispatch('input');
  await button(pane, 'Save').click();
  await closed;
  assert.equal(calls[0][2].email.approval, 'auto');
  assert.equal(calls[0][2].email.daily_cap, 12);
  assert.equal(Object.hasOwn(calls[0][2], 'mailbox'), false);
});

test('Save uses the assigned mailbox field and writes only the email settings accepted by PUT', async () => {
  const {open, calls, card} = await setup({settings: null});
  const {pane, closed} = open();
  pane.querySelector('[role=switch]').click();
  const sendFrom = field(pane, 'Send from · Microsoft 365');
  assert.deepEqual(sendFrom.options.map(o => o.value), ['', mailbox, otherMailbox]);
  assert.equal(sendFrom.value, mailbox);
  assert.ok(pane.textContent.includes('Mailboxes your Microsoft 365 sign-in can send as.'));
  sendFrom.value = otherMailbox;
  field(pane, 'Name shown to customers').value = ' Sam Sales ';
  const cap = field(pane, 'Daily email cap');
  const capField = cap.closest('.field');
  assert.equal(capField.hidden, true);
  const knownThreads = pane.querySelector('[value=known_threads]');
  knownThreads.dispatch('change');
  assert.equal(capField.hidden, false);
  assert.match(knownThreads.closest('label').textContent, /up to 20 a day\. Dates and times are fine\. Anything with a price, discount, other numbers or an attachment still waits for Riley/);
  cap.value = '-1';
  cap.dispatch('input');
  await button(pane, 'Save').click();
  assert.deepEqual(calls, []);
  assert.match(capField.querySelector('.field-error').textContent, /nonnegative whole number/);
  cap.value = '12';
  cap.dispatch('input');
  assert.match(knownThreads.closest('label').textContent, /up to 12 a day.*waits for Riley/);
  field(pane, 'Always CC').value = 'sales-ops@example.test, manager@example.test';
  field(pane, 'When email arrives').value = 'daily';
  field(pane, 'Signature').value = 'Sam · Sales';
  await button(pane, 'Save').click();
  await closed;
  assert.deepEqual(calls, [['PUT', base, {mailbox: otherMailbox, email: {
    connector: 'microsoft365.mail', display_name: 'Sam Sales', approval: 'known_threads', daily_cap: 12,
    always_cc: ['sales-ops@example.test', 'manager@example.test'], on_receive_job: 'daily', signature: 'Sam · Sales',
  }}]]);
  assert.ok(card('email').textContent.includes(otherMailbox));
  assert.ok(button(card('email'), 'Edit'));
});

test('turning off email preserves the mailbox assignment', async () => {
  const {open, calls, card} = await setup();
  const {pane, closed} = open();
  pane.querySelector('[role=switch]').click();
  await button(pane, 'Save').click();
  await closed;
  assert.deepEqual(calls, [['PUT', base, {email: null}]]);
  assert.ok(button(card('email'), 'Set up email'));
  assert.doesNotMatch(card('schedule').textContent, /When email arrives/);
});

test('invalid CC and rejected Send As appear next to their fields', async () => {
  const saveError = Object.assign(new Error('The outgoing connection cannot send from this mailbox'),
    {err: {code: 'cannot_send_as', field: 'mailbox'}});
  const {open, calls} = await setup({saveError, mailboxes: [otherMailbox]});
  const {pane, closed} = open();
  const sendFrom = field(pane, 'Send from · Microsoft 365');
  assert.equal(sendFrom.value, mailbox);
  assert.equal(sendFrom.options.at(-1).disabled, true);
  const cc = field(pane, 'Always CC');
  cc.value = 'missing-domain, sales-ops@example.test';
  await button(pane, 'Save').click();
  assert.deepEqual(calls, []);
  assert.match(cc.closest('.field').querySelector('.field-error').textContent, /valid email address/);
  cc.value = 'sales-ops@example.test';
  cc.dispatch('input');
  sendFrom.value = otherMailbox;
  await button(pane, 'Save').click();
  const error = sendFrom.closest('.field').querySelector('.field-error');
  assert.equal(error.hidden, false);
  assert.equal(error.textContent.trim(), saveError.message);
  button(pane, 'Cancel').click();
  await closed;
});
