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
      const errors = context.$('div');
      let scrolled = 0;
      main.append(errors);
      context.window.scrollTo = () => { scrolled++; };
      await context.pageAction(errors, 'Settings')(async () => {
        if (leaves) leave();
        if (fails) throw new Error('This name is taken.');
      });
      assert.deepEqual(shown, fails || leaves ? [] : ['Settings']);
      assert.equal(scrolled, fails && !leaves ? 1 : 0);
      if (fails && !leaves) assert.match(main.textContent, /This name is taken/);
    }
  }
});
