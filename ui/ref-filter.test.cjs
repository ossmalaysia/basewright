const {test} = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const {section, recordSource, recordDom} = require('./record-test-support.cjs');

const people = [
  {id: 'ava', name: 'Ava', company: 'North & East', active: false, priority: 0, stage: 'OPEN'},
  {id: 'ben', name: 'Ben', company: 'South', active: false, priority: 0, stage: 'CLOSED'},
  {id: 'cal', name: 'Cal', company: 'North & East', active: true, priority: 1, stage: 'OPEN'},
];

function fixture({rec = null, phone = false, filterBy = {company: 'company'}} = {}) {
  const {$, document, main} = recordDom(), requests = [];
  const refs = {Person: [{id: 'cached'}], Company: [{id: 'North & East'}, {id: 'South'}]};
  const fields = {
    person: {type: 'ref', entity: 'Person', default: 'ava', filter_by: filterBy},
    company: {type: 'ref', entity: 'Company', default: 'North & East'},
    active: {type: 'bool', default: false}, priority: {type: 'number', default: 0},
  };
  const context = vm.createContext({
    $, document: Object.assign(document, {getElementById: () => null}), main,
    window: {getSelection: () => ''}, ICONS: {}, ttl: {}, cur: 'Order', labs: {},
    ResizeObserver: class { observe() {} disconnect() {} },
    meta: {entities: {Order: {fields}, Person: {title: 'Sales contact', fields: {}}, Company: {fields: {}}}},
    screenTiming: {cancel() {}}, listState: {}, NEG: /^cancel/i, isPhone: () => phone,
    refs, refMore: {}, Event, URLSearchParams, queueMicrotask, setTimeout, clearTimeout,
    Option: function (text, value) { return $('option', {value}, text); },
    getComputedStyle: () => ({getPropertyValue: () => '0ms'}),
    screen: {active: () => true}, livePageReady() {}, templateSources: () => new Set(), relatedCards: () => null,
    etitle: entity => entity, ftitle: (_, key) => key,
    recordPath: (entity, id) => `/records/${entity}/${id}`,
    async api(method, path) {
      assert.equal(method, 'GET');
      const [endpoint, query] = path.split('?');
      const params = new URLSearchParams(query);
      requests.push({endpoint, params});
      const matches = endpoint === '/records/Person'
        ? people.filter(person => ['company', 'active', 'priority', 'stage'].every(k => !params.has(k) || params.get(k) === String(person[k]))
            && person.name.toLowerCase().includes(params.get('q').toLowerCase()))
        : people.filter(person => endpoint === `/records/Person/${person.id}`);
      return {items: matches.map(({id}) => ({id})), _labels: {Person: Object.fromEntries(matches.map(({id, name}) => [id, name]))}};
    },
  });
  vm.runInContext([
    'let dirty=false, uiId=0;',
    section('function lab(', '\n'),
    section('function fdef(', 'function cell('),
    section('function money(', '// Dates in the reader'),
    section('const overlays=[],inertBefore=new Map();', 'const ui={'),
    recordSource,
    section('ui.refPicker=function refInput(', '// The developer route'),
  ].join('\n'), context);
  const find = css => document.body.querySelector(css);
  const row = key => main.querySelectorAll('.property-row').find(n => n.dataset.field === key);
  return {
    refs, requests, open: () => context.form(rec, 'Order'),
    field: key => find('#f_' + key), sheet: () => find('.sheet'),
    row, edit: key => row(key).click(), blur: () => main.focus(),
    async browse() { find('.ref-browse').click(); await new Promise(setImmediate); },
    queries: () => requests.filter(r => r.endpoint === '/records/Person').map(r => r.params),
    choices: () => document.body.querySelectorAll('.ref-option').map(n => n.textContent),
    async changeCompany(value) {
      const input = this.field('company');
      input.value = value;
      input.dispatch('change');
      await new Promise(setImmediate);
    },
  };
}

test('the create picker browses and searches with exact filters without using the shared list cache', async () => {
  const form = fixture({filterBy: {company: 'company', active: 'active', priority: 'priority'}});
  await form.open();
  await form.browse();
  assert.deepEqual(Object.fromEntries(form.queries()[0]), {
    q: '', limit: '50', labels: '1', fields: 'id', quick_total: '1', company: 'North & East', active: 'false', priority: '0',
  });
  assert.deepEqual(form.choices(), ['Ava']);
  const input = form.field('person');
  input.value = 'ben';
  input.dispatch('input');
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.equal(form.queries()[1].get('company'), 'North & East');
  assert.equal(form.queries()[1].get('q'), 'ben');
  assert.deepEqual(form.choices(), []);
  assert.deepEqual(form.refs.Person, [{id: 'cached'}]);
});

test('a press on the empty field shows the choices, and words say when there are none', async () => {
  const form = fixture();
  await form.open();
  const input = form.field('person');
  const press = async () => { input.dispatch('click'); await new Promise(setImmediate); };
  const says = () => input.parentElement.querySelector('.ref-list').textContent;
  assert.equal(input.value, 'Ava');
  await press();
  assert.deepEqual(form.choices(), []);
  input.value = '';
  await press();
  assert.deepEqual(form.choices(), ['Ava', 'Cal']);
  input.value = 'zoe';
  input.dispatch('input');
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.equal(says(), 'Nothing matches “zoe”.');
  input.dispatch('keydown', {key: 'Escape'});
  input.value = '';
  await form.changeCompany('Nowhere');
  await press();
  assert.equal(says(), 'No sales contact');
  assert.equal(input.parentElement.querySelector('.ref-browse').getAttribute('aria-label'), 'Choose sales contact');
});

test('the picker sends a constant with no source field and keeps the current selection', async () => {
  const form = fixture({filterBy: {active: true}});
  await form.open();
  await form.browse();
  assert.deepEqual(Object.fromEntries(form.queries()[0]), {
    q: '', limit: '50', labels: '1', fields: 'id', quick_total: '1', active: 'true',
  });
  assert.deepEqual(form.choices(), ['Cal']);
  assert.equal(form.field('person').value, 'Ava');
});

test('the picker sends field and constant pairs together', async () => {
  const form = fixture({filterBy: {company: 'company', active: {value: false}, priority: 0, stage: {value: 'OPEN'}}});
  await form.open();
  await form.browse();
  assert.deepEqual(Object.fromEntries(form.queries()[0]), {
    q: '', limit: '50', labels: '1', fields: 'id', quick_total: '1', company: 'North & East', active: 'false', priority: '0', stage: 'OPEN',
  });
  assert.deepEqual(form.choices(), ['Ava']);
});

test('the picker keeps the constant when the field source is empty', async () => {
  const form = fixture({filterBy: {company: 'company', active: false}});
  await form.open();
  await form.browse();
  assert.deepEqual(form.choices(), ['Ava']);
  await form.changeCompany('');
  assert.equal(form.queries()[1].has('company'), false);
  assert.equal(form.queries()[1].get('active'), 'false');
  assert.deepEqual(form.choices(), ['Ava', 'Ben']);
});

test('changing the source refreshes the list and clearing it lists all', async () => {
  const form = fixture();
  await form.open();
  await form.browse();
  assert.equal(form.requests[0].endpoint, '/records/Person/ava');
  assert.equal(form.field('person').value, 'Ava');
  assert.deepEqual(form.choices(), ['Ava', 'Cal']);
  await form.changeCompany('South');
  assert.equal(form.queries()[1].get('company'), 'South');
  assert.deepEqual(form.choices(), ['Ben']);
  assert.equal(form.field('person').value, 'Ava');
  await form.changeCompany('');
  assert.equal(form.queries()[2].has('company'), false);
  assert.deepEqual(form.choices(), ['Ava', 'Ben', 'Cal']);
});

for (const phone of [false, true]) {
  test(`the ${phone ? 'phone sheet' : 'desktop editor'} uses pending source edits and keeps the current selection`, async () => {
    const form = fixture({rec: {id: 'order1', person: 'ava', company: 'North & East'}, phone});
    await form.open();
    form.edit('company');
    await form.changeCompany('South');
    if (phone) form.sheet().querySelector('.btn-primary').click();
    else form.field('company').dispatch('keydown', {key: 'Enter'});
    form.edit('person');
    const input = form.field('person');
    if (phone) assert.ok(form.sheet().contains(input));
    await form.browse();
    assert.equal(form.queries()[0].get('company'), 'South');
    assert.deepEqual(form.choices(), ['Ben']);
    assert.equal(input.value, 'Ava');
    if (phone) form.sheet().querySelector('.btn-primary').click();
    else form.blur();
    const selected = form.row('person').querySelector('a');
    assert.equal(selected.getAttribute('href'), '#/Person/ava');
    assert.equal(selected.textContent, 'Ava');
  });
}
