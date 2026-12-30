const {test} = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const {section, recordDom} = require('./record-test-support.cjs');

function el(tag, _, children = [], attrs = {}) {
  return {
    tag, children: [children].flat().filter(c => c != null), ...attrs,
    getAttribute(name) { return this[name] ?? null; },
    setAttribute(name, value) { this[name] = value; },
    querySelector(tag) { return this.children.find(child => child.tag === tag) ?? null; },
    append(...items) { this.children.push(...items); },
    prepend(...items) { this.children.unshift(...items); },
    replaceChildren(...items) { this.children = items; },
  };
}

function dialogs(api) {
  let id = 0;
  const ui = {
    el,
    button: ({label}) => el('button', '', label),
    icon: name => el('svg', '', [], {name}),
    input: ({type = 'text', value = ''}) => el('input', '', [], {type, value}),
    textarea: ({value}) => el('textarea', '', [], {value}),
    checkbox: ({checked}) => ({el: el('label'), control: {checked}}),
    select: ({value}) => el('select', '', [], {value}),
    field: ({label, hint, control}) => {
      control.id = 'field-' + (++id);
      return {label, hint, control, el: el('div', '', [el('label', '', label), control])};
    },
  };
  const ctx = vm.createContext({api, ui, uiText: text => text, me: {actor: 'owner'}, meta: {}});
  vm.runInContext([
    section('function empLabel(', '// mcp-shared:end'),
    section('const EMP_MODE=', 'function employeeJobDialog('),
    'empForm = form => (globalThis.form = form, Promise.resolve(form));',
  ].join('\n'), ctx);
  const providerDialog = ctx.providerDialog;
  ctx.providerDialog = (...args) => {
    providerDialog(...args);
    return ctx.form;
  };
  return ctx;
}

const field = (dialog, label) => dialog.fields.flatMap(f => f?.fields || [f]).find(f => f?.label === label);
const providerForm = (ctx, ...args) => {
  ctx.providerDialog(...args);
  return ctx.form;
};
const listOf = model => model.el.children.find(el => el.tag === 'datalist');
const statusOf = model => model.hint.find(el => el?.role === 'status');
const providers = [{name: 'first', mode: 'api'}, {name: 'second', mode: 'api'}, {name: 'third', mode: 'codex'}];
const overview = {people: ['owner'], employees: [], providers, roles: [], skills: []};

test('employee suggestions follow the provider and a typed model is saved', async () => {
  let resolveFirst;
  const first = new Promise(resolve => { resolveFirst = resolve; });
  const requests = [];
  const ctx = dialogs((method, path, body) => {
    requests.push({method, path, body});
    if (path.endsWith('/first/models')) return first;
    if (path.endsWith('/second/models')) return Promise.resolve({models: [{id: 'second-model', label: 'Second Model'}]});
    return Promise.resolve({models: [], error: 'The provider has no model list endpoint.'});
  });
  ctx.employeeDialog(overview, {name: 'worker', provider: 'first', model: 'saved'});
  const dialog = ctx.form;
  const model = field(dialog, 'Model');
  const provider = field(dialog, 'Model provider').control;
  const list = listOf(model);
  const status = statusOf(model);
  assert.equal(model.control.type, 'text');
  assert.equal(model.control.list, list.id);
  assert.equal(model.control.value, 'saved');
  assert.match(status.textContent, /Loading models…/);
  model.control.value = 'custom/model-v2';

  provider.value = 'second';
  await provider.onchange();
  assert.equal(list.children[0].value, 'second-model');
  assert.equal(list.children[0].children[0], 'Second Model');
  assert.equal(status.textContent, '');
  resolveFirst({models: [{id: 'outdated', label: 'Outdated'}]});
  await new Promise(setImmediate);
  assert.equal(list.children[0].value, 'second-model');

  provider.value = 'third';
  await provider.onchange();
  assert.deepEqual(list.children.map(c => c.value), ['gpt-6.3-astra', 'gpt-6.2-sol', 'gpt-6.1-terra', 'gpt-6-luna']);
  assert.match(status.textContent, /no model list endpoint/);
  await dialog.save();
  assert.deepEqual(requests.map(({method, path}) => [method, path]), [
    ['GET', '/agents/providers/first/models'],
    ['GET', '/agents/providers/second/models'],
    ['GET', '/agents/providers/third/models'],
    ['PUT', '/agents/employees/worker'],
  ]);
  assert.equal(requests[3].body.model, 'custom/model-v2');
  assert.equal(requests[3].body.provider, 'third');
});

test('the empty employee model shows the selected provider’s default', async () => {
  const ctx = dialogs(async (_, path) => ({
    models: [],
    default: path.endsWith('/first/models') ? 'x' : path.endsWith('/second/models') ? 'y' : null,
  }));
  ctx.employeeDialog(overview);
  const dialog = ctx.form;
  const model = field(dialog, 'Model');
  const provider = field(dialog, 'Model provider').control;
  const hint = model.hint[1];
  await new Promise(setImmediate);
  assert.equal(model.control.value, '');
  assert.equal(model.hint[0], 'Pick from the list or type a model id');
  assert.equal(hint.hidden, false);
  assert.equal(hint.textContent, ' · Default: x');

  model.control.value = 'custom';
  model.control.oninput();
  assert.equal(hint.hidden, true);
  provider.value = 'second';
  await provider.onchange();
  assert.equal(hint.hidden, true);
  model.control.value = '';
  model.control.oninput();
  assert.equal(hint.hidden, false);
  assert.equal(hint.textContent, ' · Default: y');

  provider.value = 'third';
  await provider.onchange();
  assert.equal(hint.hidden, false);
  assert.equal(hint.textContent, ' · Default: the provider’s model');
});

test('provider suggestions load only when editing a saved provider', async () => {
  const requests = [];
  const ctx = dialogs(async (method, path) => {
    requests.push([method, path]);
    return {models: [{id: 'saved', label: 'Saved Model'}]};
  });
  const added = field(providerForm(ctx, {}), 'Model');
  assert.equal(added.hint[0], 'Pick from the list or type a model id');
  assert.deepEqual(listOf(added).children.map(c => c.value), ['claude-opus-5-5', 'claude-sonnet-5-5', 'claude-haiku-5-5', 'claude-fable-5-2']);
  assert.deepEqual(requests, []);

  const edited = field(providerForm(ctx, {}, {...providers[0], model: 'saved'}), 'Model');
  await new Promise(setImmediate);
  assert.deepEqual(requests, [['GET', '/agents/providers/first/models']]);
  assert.equal(listOf(edited).children[0].value, 'saved');
  assert.equal(edited.control.value, 'saved');
});

test('provider dialog identifies the provider on edit and keeps the name editable on add', () => {
  const ctx = dialogs(async () => ({models: [], default: 'claude-opus-5-5'}));
  const edit = providerForm(ctx, overview, {name: 'claude-code-main', mode: 'claude_code', title: '', model: ''});
  assert.equal(edit.title, 'Edit model provider · claude-code-main');
  assert.equal(field(edit, 'Name').control.value, 'claude-code-main');
  assert.equal(field(edit, 'Name').control.readOnly, true);
  assert.equal(field(edit, 'Title').control.placeholder, 'claude-code-main');
  const add = providerForm(ctx, overview);
  assert.equal(add.title, 'Add model provider');
  assert.equal(!!field(add, 'Name').control.readOnly, false);
});

test('add provider suggests Claude models and discourages autofill', () => {
  const ctx = dialogs(async () => ({models: []}));
  const dialog = providerForm(ctx, overview);
  const mode = field(dialog, 'Runs with').control;
  mode.value = 'claude_code';
  mode.onchange();
  const model = field(dialog, 'Model');
  assert.deepEqual(listOf(model).children.map(c => c.value), ['claude-opus-5-5', 'claude-sonnet-5-5', 'claude-haiku-5-5', 'claude-fable-5-2']);
  assert.equal(model.control.getAttribute('data-1p-ignore'), 'true');
  assert.equal(field(dialog, 'API key').control.autocomplete, 'new-password');
});

test('the provider list and check show CLI sign-in details', async () => {
  const {document, main, $} = recordDom();
  const path = '/data/agents/cli/cx/codex';
  const login = `CODEX_HOME=${path} codex login`;
  const codexSignIn = {kind: 'own', path, login};
  const overview = {available: true, skills: [], providers: [
    {name: 'cc', mode: 'claude_code', cli_sign_in: {kind: 'server_claude_code'}},
    {name: 'cx', mode: 'codex', cli_sign_in: codexSignIn},
    {name: 'main', mode: 'api', kind: 'openai', has_key: false},
  ]};
  const messages = [];
  const requests = [];
  const context = vm.createContext({
    document, main, $, meta: {}, screen: {active: () => true}, can: () => true,
    async api(method, path) {
      requests.push([method, path]);
      return method === 'GET' ? overview : {ok: true, detail: {cli_sign_in: codexSignIn}};
    },
    report: message => messages.push(message),
  });
  vm.runInContext([
    "const catalogs={}, language='en', locale='en-US';",
    section('function uiText(', 'function languagePicker('),
    section('const ICONS={', '// built-in templates'),
    section('const ui={', '// Optional records/searchRecords'),
    section('const canSeeEmployees=', 'function empChecks('),
    section('function skillHasLinks(', 'function skillPickerOptions('),
    section('function employeeSkillsCard(', 'const employeeModelsHref='),
    section('async function employeeModelsPage(', 'function employeeDraftHref('),
    'ui.toast=report;',
  ].join('\n'), context);
  await context.employeeModelsPage();
  const providers = main.querySelector('#model-providers').querySelector('table');
  assert.ok(providers.classList.contains('cards'));
  const [claude, codex, apiProvider] = providers.querySelector('tbody').children;
  assert.equal(claude.querySelector('.emp-cli-sign-in').textContent, "Uses this server's Claude Code sign-in");
  assert.deepEqual(codex.querySelectorAll('.emp-cli-sign-in').map(node => node.textContent), [
    `Own sign-in folder: ${path}`, `To sign in on the server, run ${login}`,
  ]);
  assert.equal(apiProvider.querySelector('.chip').textContent, 'Missing');
  await codex.querySelector('button').click();
  assert.deepEqual(requests.at(-1), ['POST', '/agents/providers/cx/check']);
  assert.ok(messages[0].includes(login));
});
