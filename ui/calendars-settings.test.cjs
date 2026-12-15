const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');

const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const source = html.split('// calendars-settings-helpers:start\n')[1].split('\nasync function settingsPage()')[0];

function node(tag, children = [], attributes = {}) {
  return {
    tag, children: [children].flat().filter(v => v != null), ...attributes,
    append(...items) { this.children.push(...items); },
    replaceChildren(...items) { this.children = items; },
  };
}

function elements(tree, tag) {
  if (!tree || typeof tree !== 'object') return [];
  return [...(tree.tag === tag ? [tree] : []), ...tree.children.flatMap(child => elements(child, tag))];
}

const buttons = tree => elements(tree, 'button');
const words = tree => typeof tree === 'string' ? tree : tree.children.map(words).join('');

function screen(scope, options = {}) {
  const messages = [], confirmations = [], displayedCodes = [], dialogs = [];
  const ui = {
    el: (tag, cls, children) => node(tag, children, {cls}),
    button: ({label}) => node('button', label, {label}),
    busy: (button, work) => work(),
    card: ({title, body, footer}) => node('card', [title, ...body, footer ? node('footer', footer) : null]),
    table: ({columns, rows = [], cell}) => {
      const el = node('table', [], {columns});
      const setRows = rows => el.replaceChildren(...rows.map(row => node('tr', columns.map(col => node('td', cell(row, col))))));
      setRows(rows);
      return {el, setRows};
    },
    link: ({href, label}) => node('a', label, {href}),
    chip: ({label}) => label,
    select: () => ({control: {value: ''}}),
    field: ({label}) => ({el: node('label', label)}),
    empty: ({title}) => title,
    dialog: ({body}) => {
      dialogs.push(body);
      return {el: {isConnected: true}, result: Promise.resolve(), close() { this.el.isConnected = false; }};
    },
    formError: () => ({clear() {}, set: m => messages.push(m)}),
    banner: ({text}) => text,
    toast: m => messages.push(m),
    confirm: async data => { confirmations.push(data); return options.confirm ?? true; },
  };
  const can = target => ({use: 1, build: 2, owner: 3}[scope] >= {use: 1, build: 2, owner: 3}[target]);
  const context = vm.createContext({
    uiText: key => key,
    ui, can, meta: {has_calendar_push: options.hasCalendar ?? true, entities: options.entities ?? {}}, api: options.api,
    URLSearchParams, setTimeout: fn => fn(),
    microsoftDeviceCode: response => { displayedCodes.push(response.user_code); return [response.user_code]; },
  });
  vm.runInContext(source, context);
  return {context, confirmations, messages, displayedCodes, dialogs};
}

const ownerAccount = {id: 'owner-id', address: 'owner@example.com', signed_in: true};
const calendar = {name: 'training', account: ownerAccount.id, calendar_name: 'Training room', enabled: false, counts: {}};
const status = {available: true, production: true, accounts: [ownerAccount], calendars: [calendar], unset: ['workshops']};

test('calendar settings appear for owners and builders with calendar push', () => {
  assert.equal(screen('owner', {hasCalendar: false}).context.canSeeCalendars(), true);
  assert.equal(screen('build').context.canSeeCalendars(), true);
  assert.equal(screen('build', {hasCalendar: false}).context.canSeeCalendars(), false);
  assert.equal(screen('use').context.canSeeCalendars(), false);
});

test('preview orders changed events by their start and omits unchanged records', () => {
  const {calendarPreviewRows, calendarSettingDate} = screen('owner').context;
  const start = Date.parse('2027-01-01T18:00:00Z');
  const rows = [
    {action: 'error'},
    {action: 'update', event: {start: start + 60000}},
    {action: 'none', event: {start: 0}},
    {action: 'create', event: {start}},
  ];
  assert.deepEqual(Array.from(calendarPreviewRows(rows), row => row.action), ['create', 'update', 'error']);
  assert.equal(calendarSettingDate({start}, '+08:00'), '2 Jan 2027, 02:00');
});

test('event dates show the time range, with both dates when the range crosses midnight locally', () => {
  const {calendarSettingDate} = screen('owner').context;
  const start = Date.parse('2027-01-14T01:00:00Z');
  const end = Date.parse('2027-01-14T09:00:00Z');
  assert.equal(calendarSettingDate({start, end}, 'Asia/Kuala_Lumpur'), '14 Jan 2027, 09:00 to 17:00');
  assert.equal(calendarSettingDate({start, end}, '-08:00'), '13 Jan 2027, 17:00 to 14 Jan 2027, 01:00');
  assert.equal(calendarSettingDate({start: Date.parse('2027-01-14'), end: Date.parse('2027-01-15'), all_day: true}, '-08:00'), '14 Jan 2027');
});

test('switching on loads a fresh preview and counts the people emailed once', async () => {
  const calls = [];
  const {context, confirmations} = screen('owner', {api: async (method, path, body) => {
    calls.push({method, path, body});
    return {account: 'preview-account', calendar_id: 'preview-calendar', items: [
      {action: 'create', would_email: ['trainer@example.com']},
      {action: 'create', would_email: []},
      {action: 'update', would_email: ['TRAINER@example.com', 'guest@example.com']},
    ]};
  }});
  const card = context.calendarAliasesCard({active: () => true, owner: true, admin: true, status, refresh: async () => {}});
  await buttons(card).find(b => b.label === 'Switch on').onclick();
  assert.deepEqual(calls.map(c => [c.method, c.path]), [['GET', '/calendars/training/preview'], ['PUT', '/calendars/training']]);
  assert.equal(calls[1].body.enabled, true);
  assert.equal(calls[1].body.account, 'preview-account');
  assert.equal(calls[1].body.calendar_id, 'preview-calendar');
  assert.equal(confirmations[0].message, 'This will create 2 events and email 2 people.');

  for (const [owner, admin, production, expected] of [
    [false, false, true, []],
    [false, true, true, ['Preview']],
    [true, true, false, ['Preview', 'Change calendar', 'Remove', 'Choose a calendar']],
  ]) {
    const readCard = context.calendarAliasesCard({active: () => true, owner, admin, status: {...status, production}});
    assert.deepEqual(buttons(readCard).map(b => b.label), expected);
  }
});

test('switch on and send use the preview destination and reload settings when it changes', async () => {
  const message = 'The calendar changed. Open the preview again.';
  const changed = Object.assign(new Error(message), {err: {code: 'event_changed'}});
  const event = {title: 'Training', start: 0};
  const preview = {account: 'preview-account', calendar_id: 'preview-calendar', items: [{action: 'create', entity: 'Session', record: 's', event}]};
  const writes = [];
  let reloads = 0;
  const {context, dialogs, messages} = screen('owner', {api: async (method, path, body) => {
    if (method === 'GET') return preview;
    writes.push(body);
    throw changed;
  }});
  const ctx = {active: () => true, owner: true, admin: true, status, refresh: async () => { reloads++; }};
  const card = context.calendarAliasesCard(ctx);
  await buttons(card).find(b => b.label === 'Switch on').onclick();
  await context.showCalendarPreview(ctx, calendar, preview);
  await buttons(dialogs[0]).find(b => b.label === 'Send this one').onclick();
  assert.deepEqual(writes.map(body => [body.account, body.calendar_id]), Array(2).fill(['preview-account', 'preview-calendar']));
  assert.equal(writes[1].expected_event, event);
  assert.equal(reloads, 2);
  assert.deepEqual(messages, [message, message]);
});

test('configured calendar blocks come first and show only an additional pause reason', () => {
  const {context} = screen('owner');
  const card = context.calendarAliasesCard({active: () => true, owner: true, admin: true, status: {
    ...status, unset: ['archive'], calendars: [
      {...calendar, reason: 'The calendar is switched off'},
      {...calendar, name: 'visits', enabled: true, reason: 'The account needs to sign in'},
    ],
  }});
  assert.equal(elements(card, 'table').length, 0);
  assert.deepEqual(elements(card, 'strong').map(words), ['training', 'visits']);
  const lists = elements(card, 'dl');
  assert.deepEqual(elements(lists[0], 'dt').map(words), ['Calendar', 'Account', 'Events']);
  assert.deepEqual(elements(lists[1], 'dt').map(words), ['Calendar', 'Account', 'Events', 'Why it is paused']);
  assert.match(words(card.children.at(-1)), /^archive · Not set upChoose a calendar$/);
});

test('Microsoft device sign-in keeps polling until refused or expired', async () => {
  for (const state of ['refused', 'expired']) {
    const calls = [];
    const {context, displayedCodes} = screen('owner', {api: async (method, path) => {
      calls.push([method, path]);
      return {state: calls.length < 3 ? 'pending' : state, id: 'new-account', user_code: 'LOGIN-CODE', expires_at: 0};
    }});
    const view = context.calendarAccountsCard({active: () => true, owner: true, admin: true, status, refresh: async () => {}});
    view.paint();
    await buttons(view.card).find(b => b.label === 'Add a Microsoft account').onclick();
    assert.deepEqual(displayedCodes, ['LOGIN-CODE']);
    assert.deepEqual(calls, [
      ['POST', '/calendars/accounts'],
      ['GET', '/calendars/accounts/new-account/connect'],
      ['GET', '/calendars/accounts/new-account/connect'],
    ]);
    assert.match(view.card.children.at(-1).children[0], state === 'refused' ? /refused the sign-in/ : /code expired/);
  }
});

test('decision text explains the change and the addresses that may be emailed', () => {
  const {calendarDecisionInfo, calendarEmailWords} = screen('owner').context;
  const deleted = calendarDecisionInfo({attention_kind: 'deleted', attention: {desired: {Event: {attendee: 'trainer@example.com'}}}});
  assert.equal(deleted.label, 'Create it again');
  assert.equal(calendarEmailWords(deleted.emails), 'trainer@example.com may receive an email.');
  const guests = calendarDecisionInfo({attention_kind: 'guests', attention: {desired: 'Remove', guests: ['guest@example.com']}});
  assert.equal(guests.label, 'Approve the change');
  assert.equal(guests.waiting, 'Remove the event.');
  assert.equal(calendarEmailWords(guests.emails), 'guest@example.com may receive an email.');
});

test('decision blocks show only extra guests and changed fields below the linked event', async () => {
  const start = Date.parse('2027-01-14T09:00:00Z');
  const event = {title: 'Training', start, end: start + 3600000, attendee: 'trainer@example.com', location: 'A room'};
  const row = {id: 'one', entity: 'Training', record: 'record', event, account: ownerAccount.id, calendar: calendar.name};
  const items = [
    {...row, attention_kind: 'guests', attention: {
      guests: ['TRAINER@example.com', 'OWNER@example.com', 'guest@example.com'],
      desired: {Event: {...event, end: start + 7200000, location: null}},
    }},
    {...row, id: 'two', attention_kind: 'deleted', attention: {desired: {Event: event}}},
  ];
  const {context, confirmations} = screen('owner', {entities: {Training: {}}, confirm: false, api: async () => ({items, total: items.length})});
  const host = node('div');
  await context.calendarDecisionsCard({active: () => true, zone: 'UTC', status: {...status, calendars: [{...calendar, enabled: true}]}}, host);
  const [, guests, deleted] = elements(host, 'card');
  assert.equal(elements(host, 'table').length, 0);
  assert.equal(elements(guests, 'a')[0].href, '#/Training/record');
  assert.equal(words(elements(guests, 'p')[0]), '14 Jan 2027, 09:00 to 10:00');
  assert.deepEqual(elements(guests, 'dt').map(words), ['What happened', 'Extra guests', 'Change waiting']);
  const [, extra, waiting] = elements(guests, 'dd');
  assert.equal(words(extra), 'guest@example.com');
  assert.deepEqual(elements(waiting, 'strong').map(label => words(label).trim()), ['Proposed date and time', 'Proposed location']);
  assert.match(words(waiting), /14 Jan 2027, 09:00 to 11:00.*Proposed location None/);
  assert.deepEqual(elements(deleted, 'dt').map(words), ['What happened', 'Change waiting']);
  assert.doesNotMatch(words(deleted), /Proposed (title|date and time)/);
  const actions = buttons(elements(guests, 'footer')[0]);
  assert.deepEqual(actions.map(b => b.label), ['Keep by hand', 'Approve the change']);
  await actions[1].onclick();
  assert.match(confirmations[0].message, /TRAINER@example.com, guest@example.com may receive an email/i);
});

test('Preview and Events place hints in the action or state cell and leave unavailable actions empty', async () => {
  const {context, dialogs} = screen('owner', {api: async () => ({items: [
    {state: 'error', error: 'provider unavailable'}, {state: 'synced'},
  ], total: 2})});
  const ctx = {active: () => true, owner: true, status};
  await context.showCalendarPreview(ctx, calendar, {items: [
    {action: 'create', event: {title: 'Training', start: 0}},
    {action: 'error', error: 'provider unavailable'},
    {action: 'update', note: 'time changed'},
  ]});
  const [preview] = elements(dialogs[0], 'table');
  assert.deepEqual(Array.from(preview.columns, col => col.key), ['date', 'title', 'action', 'email', 'send']);
  assert.equal(buttons(preview.children[0])[0].label, 'Send this one');
  assert.deepEqual(preview.children[1].children[0].children, []);
  assert.deepEqual(preview.children[1].children.at(-1).children, []);
  assert.match(words(elements(preview.children[1].children[2], 'p')[0]), /^Provider unavailable\./);
  assert.equal(words(elements(preview.children[2].children[2], 'p')[0]), 'Time changed.');

  const events = context.calendarEventsCard(ctx);
  await events.load();
  const [table] = elements(events.card, 'table');
  assert.deepEqual(Array.from(table.columns, col => col.key), ['title', 'date', 'calendar', 'state']);
  assert.equal(words(elements(table.children[0].children[3], 'p')[0]), 'Provider unavailable.');
  assert.deepEqual(elements(table.children[1].children[3], 'p'), []);
});
