const {test} = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const {section, recordDom} = require('./record-test-support.cjs');

const base = '/agents/employees/sales-assistant';
const mailbox = 'sam@example.test';
const otherMailbox = 'sales@example.test';
const sender = 'support@example.test';
const otherSender = 'help@example.test';
const email = {
  connector: 'microsoft365.mail', mailbox, display_name: 'Sam', approval: 'manager', daily_cap: 20,
  sent_today: 3, always_cc: ['sales-ops@example.test'], on_receive_job: 'daily', signature: 'Sam · Sales',
};
const button = (el, label) => el.querySelectorAll('button').find(b => b.textContent === label);

async function setup({admin = true, settings = email, read = mailbox, assigned, send = sender,
  mailboxes = [mailbox, otherMailbox], sendAddresses = {'microsoft365.mail': [otherSender, sender]}, saveError} = {}) {
  const {document, main, $} = recordDom();
  const element = Object.getPrototypeOf(main);
  const setAttribute = element.setAttribute;
  element.setAttribute = function (name, value) {
    setAttribute.call(this, name, value);
    if (name === 'value') this.value = value;
  };
  const detail = {name: 'sales-assistant', display_name: 'Sam', title: 'Sales assistant', manager: 'Riley',
    enabled: true, mailbox: read, mailboxes: assigned, send_from: send, email: settings, jobs: [{id: 'daily', title: 'Daily pipeline review', kind: 'schedule', every_minutes: 1440}]};
  const calls = [];
  const context = vm.createContext({document, main, $, URLSearchParams, queueMicrotask,
    location: {hash: ''}, screenTiming: {cancel() {}},
    meta: {app: {labels: {employee: 'workspace assistant'}}, entities: {OutgoingMail: {send: {connector: 'microsoft365.mail'}},
      ...Object.fromEntries(Object.keys(sendAddresses).map(connector => [connector, {send: {connector}}]))}},
    Option: function (label, value) { return $('option', {value}, label); },
    api: async (method, path, payload) => {
      if (method === 'GET' && path.endsWith('/models')) return {models:[]};
      if (method === 'GET') return path === base ? structuredClone(detail) : {admin, mailboxes, send_addresses: sendAddresses};
      calls.push([method, path, JSON.parse(JSON.stringify(payload))]);
      if (saveError) throw saveError;
      assert.ok(!Object.hasOwn(payload, 'mailbox'));
      if (payload.mailboxes) {
        detail.mailboxes = payload.mailboxes;
        detail.mailbox = payload.mailboxes[0] ?? null;
      }
      if (Object.hasOwn(payload, 'send_from')) detail.send_from = payload.send_from;
      if (Object.hasOwn(payload, 'email')) detail.email = payload.email && {...payload.email, mailbox: detail.mailbox, sent_today: 0};
      return structuredClone(detail);
    },
  });
  vm.runInContext([
    "const catalogs={}, language='en', locale='en-US';",
    section('function uiText(', 'function languagePicker('),
    section('const ICONS={', '// built-in templates'),
    section('let uiId=0;', '// Optional records/searchRecords'),
    section('const canSeeEmployees=', 'function empChecks('),
    section('function empChecks(', 'function providerDialog('),
    section('const empAddressKey=', 'function employeeJobDialog('),
    section('const employeeAvatar=', 'async function employeesPage('),
    section('function employeeDraftHref(', 'function employeeWork('),
    section('async function employeePage(', 'const trainingPath='),
    section('function employeeScheduleWords(', 'function employeeJobCard('),
    'globalThis.employeeReportParts = employeeReportParts;',
    'function employeeChat(){return ui.el("div","emp-chat-layout")}',
  ].join('\n'), context);
  context.me = {actor:detail.manager};
  await context.employeePage({active: () => true}, detail.name);
  const card = name => main.querySelector('.emp-setup').children.find(el => el.dataset.employeeSetup === name);
  return {calls, document, card, context, edit() {
    const closed = context.employeeDialog({people:[detail.manager], employees:[], roles:[], providers:[], skills:[],
      mailboxes, send_addresses:sendAddresses}, structuredClone(detail));
    return {closed, pane: document.body.querySelector('form')};
  }, open() {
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
      assert.ok(row.textContent.includes(`Reads from ${mailbox}`));
      assert.ok(row.textContent.includes(`Sends as ${sender}`));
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
  assert.equal(Object.hasOwn(calls[0][2], 'send_from'), false);
});

test('Save uses the sending address field and writes only the email settings accepted by PUT', async () => {
  const {open, calls, card} = await setup({settings: null, send: null});
  const {pane, closed} = open();
  pane.querySelector('[role=switch]').click();
  const readsFrom = pane.querySelector('fieldset');
  assert.deepEqual(readsFrom.querySelectorAll('input').map(o => o.value), [mailbox, otherMailbox]);
  assert.equal(readsFrom.querySelectorAll('input').find(i => i.checked).value, mailbox);
  const sendFrom = field(pane, 'Sends as · Microsoft 365');
  assert.deepEqual(sendFrom.options.map(o => o.value), ['', otherSender, sender]);
  assert.equal(sendFrom.value, '');
  sendFrom.value = otherSender;
  sendFrom.dispatch('change');
  assert.equal(sendFrom.closest('.field').querySelector('.field-hint').textContent,
    `Replies to ${otherSender} are not read by this workspace assistant.`);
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
  assert.deepEqual(calls, [['PUT', base, {send_from: otherSender, email: {
    connector: 'microsoft365.mail', display_name: 'Sam Sales', approval: 'known_threads', daily_cap: 12,
    always_cc: ['sales-ops@example.test', 'manager@example.test'], on_receive_job: 'daily', signature: 'Sam · Sales',
  }}]]);
  assert.ok(card('email').textContent.includes(`Sends as ${otherSender}`));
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

test('changing Sends as alone saves only the new sender', async () => {
  const {open, calls, card} = await setup();
  const {pane, closed} = open();
  const sendFrom = field(pane, 'Sends as · Microsoft 365');
  sendFrom.value = otherSender;
  sendFrom.dispatch('change');
  await button(pane, 'Save').click();
  await closed;
  assert.deepEqual(calls, [['PUT', base, {send_from: otherSender}]]);
  assert.ok(card('email').textContent.includes(`Sends as ${otherSender}`));
  assert.ok(card('email').textContent.includes(`Reads from ${mailbox}`));
});

test('invalid CC and rejected Send As appear next to their fields', async () => {
  const saveError = Object.assign(new Error('The outgoing connection cannot send from this mailbox'),
    {err: {code: 'cannot_send_as', field: 'send_from'}});
  const {open, calls} = await setup({saveError, mailboxes: [otherMailbox], sendAddresses: {'microsoft365.mail': [otherSender]}});
  const {pane, closed} = open();
  const readsFrom = pane.querySelector('fieldset');
  assert.equal(readsFrom.querySelectorAll('input').find(i => i.checked).value, mailbox);
  assert.ok(!readsFrom.querySelectorAll('input').at(-1).disabled);
  const sendFrom = field(pane, 'Sends as · Microsoft 365');
  assert.equal(sendFrom.value, sender);
  assert.equal(sendFrom.options.at(-1).disabled, true);
  const cc = field(pane, 'Always CC');
  cc.value = 'missing-domain, sales-ops@example.test';
  await button(pane, 'Save').click();
  assert.deepEqual(calls, []);
  assert.match(cc.closest('.field').querySelector('.field-error').textContent, /valid email address/);
  cc.value = 'sales-ops@example.test';
  cc.dispatch('input');
  sendFrom.value = otherSender;
  await button(pane, 'Save').click();
  const error = sendFrom.closest('.field').querySelector('.field-error');
  assert.equal(error.hidden, false);
  assert.equal(error.textContent.trim(), saveError.message);
  button(pane, 'Cancel').click();
  await closed;
});

test('clearing Reads from saves only that address and leaves an editable send-only card', async () => {
  const {open, calls, card} = await setup();
  const {pane, closed} = open();
  const readsFrom = pane.querySelector('fieldset');
  readsFrom.querySelector('input').checked = false;
  readsFrom.dispatch('change');
  const error = readsFrom.closest('.field').querySelector('.field-error');
  assert.equal(error.hidden, false);
  await button(pane, 'Save').click();
  assert.deepEqual(calls, []);
  const receive = field(pane, 'When email arrives');
  receive.value = '';
  receive.dispatch('change');
  assert.equal(error.hidden, true);
  await button(pane, 'Save').click();
  await closed;
  assert.deepEqual(calls[0][2].mailboxes, []);
  assert.equal(Object.hasOwn(calls[0][2], 'send_from'), false);
  assert.ok(card('email').textContent.includes('Reads from: None'));
  assert.ok(card('email').textContent.includes(`Sends as ${sender}`));
  assert.ok(button(card('email'), 'Edit'));
  assert.doesNotMatch(card('schedule').textContent, /When email arrives/);
});

test('connector changes refresh send choices and address changes refresh the reply hint', async () => {
  const {open} = await setup({mailboxes: [mailbox, sender], sendAddresses: {
    'microsoft365.mail': [sender], 'other.mail': [otherSender], 'empty.mail': [],
  }});
  const {pane, closed} = open();
  const read = pane.querySelector('fieldset');
  const send = field(pane, 'Sends as · Microsoft 365');
  const hint = send.closest('.field').querySelector('.field-hint');
  read.querySelectorAll('input')[1].checked = true;
  read.dispatch('change');
  assert.equal(hint.textContent, '');
  const connector = field(pane, 'Sending connector');
  connector.value = 'other.mail';
  connector.dispatch('change');
  assert.equal(field(pane, 'Sends as · other.mail'), send);
  assert.deepEqual(send.options.map(o => o.value), ['', otherSender, sender]);
  assert.equal(send.options.at(-1).disabled, true);
  send.value = otherSender;
  send.dispatch('change');
  assert.equal(hint.textContent, `Replies to ${otherSender} are not read by this workspace assistant.`);
  connector.value = 'empty.mail';
  connector.dispatch('change');
  assert.match(hint.textContent, /Choose sender addresses in the connector's settings/);
  button(pane, 'Cancel').click();
  await closed;
});

const ticks = pane => pane.querySelector('fieldset').querySelectorAll('input');
const tick = (box, checked) => { box.checked = checked; box.dispatch('change'); };

test('saved order survives reticking and new addresses follow tick order', async () => {
  const third = 'third@example.test';
  const {open, calls, card, context} = await setup({assigned:[otherMailbox, mailbox], mailboxes:[third, mailbox.toUpperCase(), otherMailbox, sender]});
  const names = [otherMailbox, mailbox].join(', ');
  assert.ok(card('email').textContent.includes('Reads from '+names));
  assert.ok(card('schedule').textContent.includes('When email arrives at '+names));
  assert.equal(context.employeeScheduleWords({kind:'email', mailboxes:[otherMailbox,mailbox], mailbox}), 'When email arrives at '+names);
  assert.equal(context.employeeReportParts({manager:'Riley',mailboxes:[mailbox,otherMailbox,third]})[1], mailbox+' +2');
  const {pane,closed} = open();
  const boxes = ticks(pane);
  assert.deepEqual(boxes.map(b=>b.checked),[false,true,true,false]);
  tick(boxes[2],false);
  tick(boxes[3],true);
  tick(boxes[2],true);
  tick(boxes[0],true);
  await button(pane,'Save').click();
  await closed;
  assert.deepEqual(calls[0][2],{mailboxes:[otherMailbox,mailbox,sender,third]});
});

test('the first mailbox ticked stays first in Edit and through Email settings', async () => {
  const expected = [otherMailbox, mailbox];
  for (const nested of [false,true]) {
    const {edit,calls,document,context} = await setup({read:null,assigned:[]});
    const {pane,closed} = edit();
    const group = context.empReads([mailbox,otherMailbox],[]);
    for (const boxes of [group.el.querySelectorAll('input'),ticks(pane)]) {
      tick(boxes[1],true);
      tick(boxes[0],true);
    }
    assert.deepEqual(Array.from(group.value()),expected);
    if (nested) {
      const saved = button(pane,'Email settings').click();
      await button(document.body.querySelector('#employee-email-account'),'Save').click();
      await saved;
    }
    await button(pane,'Save').click();
    await closed;
    assert.deepEqual(calls[0][2].mailboxes,expected);
    if (nested) assert.ok(!Object.hasOwn(calls[1][2],'mailboxes'));
  }
});

test('switching email off keeps unsaved Edit choices for its own Save', async () => {
  const {edit,calls,document} = await setup();
  const {pane,closed} = edit();
  tick(ticks(pane)[0],false);
  tick(ticks(pane)[1],true);
  field(pane,'Sends as').value = otherSender;
  const saved = button(pane,'Email settings').click();
  const dialog = document.body.querySelector('#employee-email-account');
  dialog.querySelector('[role=switch]').click();
  await button(dialog,'Save').click();
  await saved;
  assert.deepEqual(calls[0][2],{email:null});
  assert.deepEqual(ticks(pane).map(box=>box.checked),[false,true]);
  assert.equal(field(pane,'Sends as').value,otherSender);
  await button(pane,'Save').click();
  await closed;
  assert.deepEqual(calls[1][2].mailboxes,[otherMailbox]);
  assert.equal(calls[1][2].send_from,otherSender);
});

test('mailbox errors focus the first tick and clear when its state changes', async () => {
  for (const name of ['mailbox','mailboxes']) {
    const {open,document} = await setup({saveError:Object.assign(new Error('Read failed'),{err:{field:name}})});
    const {pane,closed} = open();
    await button(pane,'Save').click();
    const group = pane.querySelector('fieldset');
    assert.equal(document.activeElement,ticks(pane)[0]);
    assert.equal(group.getAttribute('aria-invalid'),'true');
    assert.equal(group.querySelector('.field-error').textContent,'Read failed');
    tick(ticks(pane)[1],true);
    assert.equal(group.querySelector('.field-error').hidden,true);
    await button(pane,'Cancel').click();
    await closed;
  }
});

test('nested email settings use drafts, preserve them on cancel and update both saved baselines', async () => {
  for (const cancel of [true,false]) {
    const {edit,calls,document,context} = await setup();
    if (cancel) vm.runInContext("function isPhone(){return true} ui.sheet({id:'employee-setup',title:'Setup'})",context);
    const {pane,closed} = edit();
    assert.equal(pane.querySelector('h3').textContent,'Edit Sam');
    const settings = button(pane,'Email settings');
    const send = field(pane,'Sends as');
    send.value = otherSender;
    send.dispatch('change');
    assert.ok(send.closest('.field').querySelector('.field-hint').textContent.includes(otherSender));
    tick(ticks(pane)[1],true);
    const top = () => document.body.querySelector('#employee-email-account').firstChild;
    const dismissed = settings.click();
    assert.equal(top().parentElement.getAttribute('data-layer'),'nested');
    assert.equal(field(top(),'Sends as · Microsoft 365').value,otherSender);
    assert.deepEqual(ticks(top()).map(b=>b.checked),[true,true]);
    tick(ticks(top())[0],false);
    top().querySelector('input').dispatch('keydown',{key:'Escape'});
    await dismissed;
    assert.equal(document.activeElement,settings);
    assert.equal(document.body.querySelectorAll('form').length,1);
    assert.deepEqual(ticks(pane).map(b=>b.checked),[true,true]);
    assert.equal(send.value,otherSender);
    assert.deepEqual(calls,[]);
    const saved = settings.click();
    tick(ticks(top())[0],false);
    await button(top(),'Save').click();
    await saved;
    assert.deepEqual(calls[0][2],{mailboxes:[otherMailbox],send_from:otherSender});
    assert.deepEqual(ticks(pane).map(b=>b.checked),[false,true]);
    assert.equal(field(pane,'Sends as').value,otherSender);
    assert.equal(document.activeElement,settings);
    await button(pane,cancel?'Cancel':'Save').click();
    assert.ok(await closed);
    assert.equal(calls.length,cancel?1:2);
    if (!cancel) for (const key of ['mailbox','mailboxes','send_from']) assert.ok(!Object.hasOwn(calls[1][2],key));
  }
});

test('Edit sends only changed addresses, clears the sender and updates its hint as mailboxes change', async () => {
  const {edit,calls} = await setup({mailboxes:[mailbox,sender.toUpperCase()]});
  const {pane,closed} = edit();
  const from = field(pane,'Sends as');
  const hint = from.closest('.field').querySelector('.field-hint');
  assert.ok(hint.textContent.includes(sender));
  tick(ticks(pane)[1],true);
  assert.ok(!hint.textContent.includes(sender));
  tick(ticks(pane)[1],false);
  assert.ok(hint.textContent.includes(sender));
  from.value = '';
  from.dispatch('change');
  assert.ok(!hint.textContent.includes(sender));
  await button(pane,'Save').click();
  await closed;
  assert.equal(calls[0][2].send_from,null);
  assert.ok(!Object.hasOwn(calls[0][2],'mailboxes'));
  assert.ok(!Object.hasOwn(calls[0][2],'mailbox'));
});

test('Edit routes read and send errors to the corresponding controls', async () => {
  for (const name of ['mailbox','mailboxes','send_from']) {
    const {edit,document} = await setup({saveError:Object.assign(new Error('Address error'),{err:{field:name}})});
    const {pane,closed} = edit();
    await button(pane,'Save').click();
    const control = name === 'send_from' ? field(pane,'Sends as') : ticks(pane)[0];
    assert.equal(document.activeElement,control);
    assert.match(control.closest('.field').querySelector('.field-error').textContent,/Address error/);
    await button(pane,'Cancel').click();
    assert.ok(!await closed);
  }
});
