const {test} = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const {section} = require('./record-test-support.cjs');

function setup({statuses, approve = false, mode = 'codex', old}){
  const events = [];
  const field = (label, value = '') => ({label, control: {value}, el: {}});
  const ctx = vm.createContext({
    EMP_MODE: {api: 'API', claude_code: 'Claude Code', codex: 'Codex'},
    EMP_KIND: {openai: 'OpenAI'},
    empText: field,
    empPick: (label, _, value) => field(label, value),
    empModel: value => ({...field('Model', value), known() {}, load() {}}),
    empKnownModels: () => [],
    empNoAutofill() {},
    meta: {},
    uiText: value => value,
    setTimeout: queueMicrotask,
    ui: {
      el: (tag, _, body, attrs = {}) => ({
        tag, body, hidden: 'hidden' in attrs, attrs,
        setAttribute(name, value) { attrs[name] = value; },
      }),
      button: options => options,
      checkbox: ({checked}) => ({control: {checked}}),
      confirm: async options => { events.push(['confirm', options]); return approve; },
      dialog: ({body, actions}) => {
        if(actions[0].label === 'Close'){
          events.push(['failure', body]);
          return {result: Promise.resolve()};
        }
        events.push(['progress', body.body]);
        let close;
        const result = new Promise(resolve => { close = resolve; });
        return {close, result};
      },
    },
    empForm: async ({fields, save}) => {
      const control = label => fields.find(f => f?.label === label)?.control;
      assert.equal(Boolean(control('Where it runs')), Boolean(old));
      control('Name').value = 'cli';
      control('Runs with').value = mode;
      if(old)control('Where it runs').value = 'sandbox';
      return save();
    },
    providerSignInDialog: async provider => events.push(['sign in', provider.name]),
    api: async (method, path, body) => {
      events.push([method, path, body]);
      if(method === 'PUT')return {name: 'cli', ...body};
      if(method === 'POST')return {building: true};
      assert.equal(path, '/agents/docker');
      assert.ok(statuses.length, 'unexpected Docker status request');
      return statuses.shift();
    },
  });
  vm.runInContext(section('const empDockerPath=', 'function employeeDialog('), ctx);
  return {open: () => ctx.providerDialog({}, old), move: () => ctx.empSaveProvider('cli', {isolation: 'container'}, old), events};
}

test('new CLI provider checks Docker, saves a container, and opens sign-in', async () => {
  const {open, events} = setup({statuses: [{available: true, image: true}]});
  assert.equal((await open()).isolation, 'container');
  assert.deepEqual(events.map(event => event[0]), ['GET', 'PUT', 'sign in']);
  assert.deepEqual(events[2], ['sign in', 'cli']);
});

test('Docker without an image triggers build and polls before saving', async () => {
  const {open, events} = setup({statuses: [{available: true, image: false}, {building: true}, {image: true}]});
  assert.equal((await open()).isolation, 'container');
  assert.deepEqual(events.map(event => event[0]), ['GET', 'progress', 'POST', 'GET', 'GET', 'PUT', 'sign in']);
  assert.deepEqual(events[1], ['progress', 'Preparing the container image (1–2 minutes)…']);
  assert.equal(events[2][1], '/agents/docker/image');
});

test('Docker unavailable requires consent before a sandbox provider is saved', async () => {
  for(const approve of [false, true]){
    const {open, events} = setup({statuses: [{available: false}], approve, mode: 'claude_code'});
    const provider = await open();
    assert.deepEqual(events.map(event => event[0]), approve ? ['GET', 'confirm', 'PUT'] : ['GET', 'confirm']);
    assert.equal(events[1][1].confirmLabel, "Use this server's login");
    assert.equal(events[1][1].message, "Docker isn't available on this server. Use this server's own command-line login instead? It runs in a sandbox but shares the login of the account this server runs as.");
    assert.equal(provider?.isolation, approve ? 'sandbox' : undefined);
    assert.equal(provider?.native_login_approved, approve ? true : undefined);
  }
});

test('a failed build shows a summary and keeps the log collapsed until requested', async () => {
  const error = "Could not build the container image.";
  const log = 'Build step failed\n<details>Docker output</details>';
  const {open, events} = setup({statuses: [{available: true, image: false}, {image: false, error, details: log}], approve: true});
  const provider = await open();
  assert.equal(provider.isolation, 'sandbox');
  assert.equal(provider.native_login_approved, true);
  assert.deepEqual(events.map(event => event[0]), ['GET', 'progress', 'POST', 'GET', 'confirm', 'PUT']);
  const [output, question] = events[4][1].message.body;
  const [summary, toggle, details] = output.body;
  assert.equal(summary.body, error);
  assert.equal(details.tag, 'pre');
  assert.equal(details.body, log);
  assert.equal(details.hidden, true);
  assert.equal(toggle.attrs['aria-expanded'], 'false');
  toggle.onclick();
  assert.equal(details.hidden, false);
  assert.equal(toggle.attrs['aria-expanded'], 'true');
  toggle.onclick();
  assert.equal(details.hidden, true);
  assert.match(question.body, /shares the login/);
});

test('editing a container provider into a sandbox uses the same consent', async () => {
  const old = {name: 'cli', mode: 'codex', isolation: 'container'};
  const {open, events} = setup({statuses: [], approve: true, old});
  const provider = await open();
  assert.deepEqual(events.map(event => event[0]), ['confirm', 'PUT']);
  assert.equal(provider.isolation, 'sandbox');
  assert.equal(provider.native_login_approved, true);
});

test('moving to a container shows the failed build without saving', async () => {
  const old = {name: 'cli', mode: 'codex', isolation: 'sandbox'};
  const error = 'Could not build the container image.';
  const {move, events} = setup({old, statuses: [{available: true, image: false}, {error, details: 'log'}]});
  assert.equal(await move(), false);
  assert.deepEqual(events.map(event => event[0]), ['GET', 'progress', 'POST', 'GET', 'failure']);
  const [summary, toggle, log] = events.at(-1)[1].body;
  assert.equal(summary.body, error);
  assert.equal(toggle.body, 'Show details');
  assert.equal(log.hidden, true);
  toggle.onclick();
  assert.equal(log.hidden, false);
  assert.equal(log.body, 'log');
});
