// A page asks the server for more after it has opened. Who leaves in between sees nothing of it on
// the next page. Run with node --test ui/leave-page.test.cjs.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const {section, recordSource, recordDom} = require('./record-test-support.cjs');

const people = {items: [{name: 'admin', role: 'owner', roles: []}]};
const answers = {
  '/users': people, '/keys': {items: []}, '/users/removed': {items: []},
  '/access': {roles: {}, restricted_moves: {}, note: 'Admins see everything.'},
  '/contract': {version: 7, contract: 'app: {}'}, '/assets': {items: [], max_bytes: 1048576},
};

// `leaveAt`: the request during which the person opens another page.
function app(leaveAt) {
  const {$, document, main} = recordDom(), shown = [];
  let open = true;
  const leave = () => {
    open = false;
    main.replaceChildren('The next page');
  };
  const context = vm.createContext({
    $, document, main, shown, ICONS: {}, uiId: 0, location: {hash: ''}, window: {scrollTo() {}},
    screen: {active: () => open}, show: name => shown.push(name), leave,
    meta: {entities: {}, roles: {clerk: {title: 'Clerk'}}}, me: {actor: 'admin', is_user: true}, ROLE: {owner: 'Admin'},
    signInLink: {home: ''}, employeeModelsHref: '', can: () => true, pageWorks: () => false,
    canSeeConnectors: () => false, canSeeCalendars: () => false, languagePicker: () => $('select'), appearanceCard: () => $('div'),
    empIdentity: () => [], empLabel: () => '', empHref: () => '', contractRead: text => $('pre', {}, text),
    contractHistory: () => ({host: $('div')}),
    Option: function (text, value) { return $('option', {value}, text); },
    api: async (method, path) => {
      if (path === leaveAt) leave();
      return answers[path];
    },
  });
  vm.runInContext([
    recordSource,
    section('async function contractPage()', '// Each render owns its polls'),
    section('async function removedPeople(', 'function connectPage()'),
    section('async function assetsPage()', '// mcp-shared:start\nlet people=null;'),
  ].join('\n'), context);
  return {context, main, shown, leave};
}

const pages = {
  settingsPage: {asks: ['/users', '/keys', '/users/removed', '/access'], shows: /People.*Who can do what.*API keys/s},
  contractPage: {asks: ['/contract'], shows: /The contract is the app/},
  assetsPage: {asks: ['/assets'], shows: /This app declares no assets/},
};
for (const [name, {asks, shows}] of Object.entries(pages)) {
  test(`${name} draws nothing on the page that was opened meanwhile`, async () => {
    const stays = app();
    await stays.context[name]();
    assert.match(stays.main.textContent, shows);
    for (const path of asks) {
      const left = app(path);
      await left.context[name]();
      assert.equal(left.main.textContent, 'The next page', path);
    }
  });
}

test('a change that is done after the person left does not bring its page back', async () => {
  for (const fails of [false, true]) {
    for (const leaves of [false, true]) {
      const {context, main, shown, leave} = app();
      const errors = context.$('div'), notes = [];
      main.append(errors);
      vm.runInContext('ui', context).toast = note => notes.push(note);
      await context.pageAction(errors, 'Settings')(async () => {
        if (leaves) leave();
        if (fails) throw new Error('This name is taken.');
      });
      assert.deepEqual(shown, fails || leaves ? [] : ['Settings']);
      assert.deepEqual(notes, fails || leaves ? [] : ['Saved']);
      if (fails) assert.equal(/This name is taken/.test(main.textContent), !leaves);
    }
  }
});

test('Settings says in the card of the change that it was refused', async () => {
  const {context, main, shown} = app();
  await context.settingsPage();
  const cards = Object.fromEntries(main.querySelectorAll('.card').map(card => [card.querySelector('.card-title')?.textContent, card]));
  const press = async (card, label) => { await cards[card].querySelectorAll('button').find(b => b.textContent === label).onclick(); };
  for (const [card, label] of [['People', 'Add person'], ['API keys', 'Create key'], ['My password', 'Change']]) {
    context.api = async () => { throw new Error('No: ' + card); };
    await press(card, label);
    for (const [name, other] of Object.entries(cards)) assert.equal(other.textContent.includes('No: ' + card), name === card, `${card} in ${name}`);
  }
  assert.deepEqual(shown, []);
});

test('the page keeps its length while it is drawn again', async () => {
  const {context, main} = app();
  const errors = context.$('div'), kept = [];
  main.append(errors);
  main.scrollHeight = 2036;
  vm.runInContext('ui', context).toast = () => {};
  context.show = async () => { kept.push(main.classList.contains('is-redrawn'), main.style.get('--page-length')); };
  await context.pageAction(errors, 'Settings')(async () => {});
  assert.deepEqual(kept, [true, '2036px']);
  assert.equal(main.classList.contains('is-redrawn'), false);
});

test('an error takes away the note about the last save, and goes when the person changes the field', () => {
  const {context, main} = app();
  const ui = vm.runInContext('ui', context), $ = context.$;
  const notes = $('div', {id: 'toasts'}), saved = () => $('div', {className: 'toast toast-info'}, 'Created');
  const failed = $('div', {className: 'toast toast-danger'}, 'Could not send');
  context.document.body.append(notes);
  const field = ui.field({label: 'Name', control: ui.input({})});
  main.append(field.el);
  notes.append(saved(), failed);
  field.setError('Name is required');
  assert.equal(notes.textContent, 'Could not send');
  assert.match(field.el.textContent, /Name is required/);
  field.control.dispatch('input');
  assert.doesNotMatch(field.el.textContent, /is required/);
  assert.equal(field.control.getAttribute('aria-invalid'), 'false');
  notes.append(saved());
  ui.formError(main).set('Probability must be between 0 and 100');
  assert.equal(notes.textContent, 'Could not send');
});
