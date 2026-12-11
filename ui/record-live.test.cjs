// Run with node --test engine/ui/record-live.test.cjs.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const {section, recordSource, recordDom} = require('./record-test-support.cjs');

function fixture({rec = {id: 'asset-1', version: 4, name: 'Router', serial: 'ZX-10'}, opts = {}, patch, entity = {}, label} = {}) {
  const {$, document, main} = recordDom(), requests = [], refreshes = [];
  const context = vm.createContext({
    $, document: Object.assign(document, {getElementById: () => null}),
    window: {getSelection: () => ''}, ICONS: {}, main, ttl: {}, cur: 'Asset', labs: {Asset: {[rec?.id]: label}},
    overlays: [], listState: {}, NEG: /^retire/i, isPhone: () => false,
    Option: function (text, value) { return $('option', {value}, text); },
    ResizeObserver: class { observe() {} disconnect() {} },
    etitle: e => e, ftitle: (e, k) => fields[k]?.title || k,
    refs: {},
    screen: {active: () => true}, livePageReady() {}, templateSources: () => new Set(),
    relatedCards: () => null, recordPath: (e, id) => `/records/${e}/${id}`,
    emailFrame: () => $('iframe'),
    leaveOk: async () => true, keepView: (_, paint) => paint(),
    api: async (method, path, body) => {
      if (method === 'GET' && path.endsWith('/email')) return {to: [], cc: [], attachments: [], problems: [], html: ''};
      requests.push([method, path, {...body}]);
      return patch?.(body);
    },
    openRecord: (...args) => refreshes.push(args),
  });
  const fields = {
    name: {type: 'text', title: 'Name', required: true},
    location: {type: 'text', title: 'Location'},
    serial: {type: 'text', title: 'Serial number', readonly: true},
    owner: {type: 'text', title: 'Owner', required: true},
    ...entity.fields,
  };
  context.meta = {entities: {Asset: {...entity, fields}}};
  vm.runInContext([
    'let dirty=false, uiId=0;',
    section('function fdef(', 'function cell('),
    section('function money(', '// Dates in the reader'),
    section('function stageValues(', 'function pick('),
    recordSource,
    section('function splitQuoted(', '// Related records on a record'),
  ].join('\n'), context);
  vm.runInContext('ui.toast=()=>{};ui.confirm=async()=>true;', context);
  const find = css => main.querySelector(css), row = key => main.querySelectorAll('.property-row').find(n => n.dataset.field === key);
  const edit = (key, value) => {
    row(key).click();
    const input = find('#f_' + key);
    input.value = value; input.dispatch('input');
    return input;
  };
  return {open: () => context.form(rec, 'Asset', null, null, opts), main, document, find, row, edit, requests, refreshes,
    dirty: () => vm.runInContext('dirty', context)};
}

test('add chips use the input border, muted text and full radius in both themes', () => {
  const chip = section('.property-add.btn[data-ui]{', '}');
  assert.match(chip, /border:var\(--border-w\) dashed var\(--color-border-input\);/);
  assert.match(chip, /color:var\(--color-text-muted\);/);
  assert.match(chip, /border-radius:var\(--radius-full\);/);
  assert.doesNotMatch(chip, /background/);
  assert.match(section('.btn[data-ui]:hover:not(:disabled){', '}'), /background:var\(--color-hover\)/);
  const light = section(':root{', '}'), dark = section(':root[data-theme=dark]{', '}');
  const borderColor = rule => rule.match(/--color-border-input:([^;]+);/)[1];
  assert.notEqual(borderColor(light), borderColor(dark));
});

test('an optional empty field is an add chip and opens in its folded section', async () => {
  const f = fixture({entity: {sections: [{title: 'Site', fields: ['location'], folded: true}]}});
  await f.open();
  assert.equal(f.row('location'), undefined);
  const chip = f.find('.property-add');
  assert.equal(chip.textContent, '+ Location');
  chip.click();
  assert.equal(f.row('location').closest('details').open, true);
  assert.equal(f.document.activeElement, f.find('#f_location'));
  f.find('#f_location').dispatch('keydown', {key: 'Escape'});
  assert.equal(f.row('location'), undefined);
  assert.equal(f.document.activeElement, f.find('.property-add'));
});

test('clicking a row on the live page opens and focuses its existing field control', async () => {
  const f = fixture({opts: {edit: true}});
  await f.open();
  f.row('name').querySelector('dt').click();
  assert.equal(f.find('#f_name').value, 'Router');
  assert.equal(f.document.activeElement, f.find('#f_name'));
});

test('Escape reverts the open edit while preserving a previously kept change', async () => {
  const f = fixture();
  await f.open();
  f.edit('name', 'First').dispatch('keydown', {key: 'Enter'});
  f.edit('name', 'Second').dispatch('keydown', {key: 'Escape'});
  assert.match(f.row('name').textContent, /First/);
  assert.doesNotMatch(f.row('name').textContent, /Second/);
  assert.equal(f.document.activeElement, f.row('name').querySelector('.property-edit'));
});

test('Enter inserts a newline in an inline textarea and Ctrl+Enter or Cmd+Enter keeps it', async () => {
  const f = fixture({
    rec: {id: 'asset-1', version: 4, description: 'First line'},
    entity: {fields: {description: {type: 'text', multiline: true, title: 'Description'}}},
  });
  await f.open();
  for (const [modifier, text] of [['ctrlKey', 'Second line'], ['metaKey', 'Third line']]) {
    f.find('.record-text-edit').click();
    const input = f.find('#f_description'), firstLines = input.value;
    assert.equal(input.tagName, 'TEXTAREA');
    input.dispatch('keydown', {key: 'Enter'});
    assert.equal(f.find('#f_description'), input);
    assert.equal(input.value, firstLines + '\n');
    input.value += text;
    input.dispatch('input');
    input.dispatch('keydown', {key: 'Enter', [modifier]: true});
    assert.equal(f.find('#f_description'), null);
    assert.equal(f.find('.record-text').querySelector('.card-body').textContent, firstLines + '\n' + text);
    assert.equal(f.document.activeElement, f.find('.record-text-edit'));
  }
  f.find('.record-text-edit').click();
  const input = f.find('#f_description');
  input.dispatch('keydown', {key: 'Enter'});
  input.dispatch('keydown', {key: 'Escape'});
  assert.equal(f.find('#f_description'), null);
  assert.equal(f.find('.record-text').querySelector('.card-body').textContent, 'First line\nSecond line\nThird line');
});

test('the email card comes first in the main column for a sending entity', async () => {
  const f = fixture({
    rec: {id: 'asset-1', description: 'Delivery instructions'},
    entity: {sends: true, fields: {description: {type: 'text', multiline: true, title: 'Description'}}},
  });
  await f.open();
  const column = f.find('.record-main');
  assert.equal(column.firstChild.querySelector('.card-title').textContent, 'Email');
  assert.deepEqual(column.querySelectorAll('.card-title').map(title => title.textContent), ['Email', 'Description']);
});

test('one change kept on blur shows the save bar and Discard resets the guard', async () => {
  const f = fixture();
  await f.open();
  assert.equal(f.find('.save-bar').hidden, true);
  f.edit('name', 'Gateway');
  f.row('owner').querySelector('button').focus();
  assert.equal(f.find('.save-bar').hidden, false);
  assert.equal(f.find('.save-bar-summary').textContent, '1 unsaved change · Name');
  assert.ok(f.row('name').querySelector('.property-changed'));
  assert.deepEqual(f.requests, []);
  assert.equal(f.dirty(), true);
  f.find('.save-bar-actions').querySelector('button').click();
  assert.match(f.row('name').textContent, /Router/);
  assert.equal(f.find('.save-bar').hidden, true);
  assert.equal(f.dirty(), false);
});

test('readonly fields have no edit affordance', async () => {
  const f = fixture();
  await f.open();
  assert.match(f.row('serial').textContent, /ZX-10/);
  assert.equal(f.row('serial').querySelector('button'), null);
  f.row('serial').click();
  assert.equal(f.find('#f_serial'), null);
});

test('Details text, chips and links reserve the same pencil space at desktop and phone widths', async () => {
  const f = fixture({
    rec: {id: 'asset-1', serial: 'ZX-10', status: 'READY', site: 'https://example.com'},
    entity: {fields: {status: {type: 'enum', values: ['READY']}, site: {type: 'url'}}},
  });
  await f.open();
  assert.equal(f.row('serial').querySelector('.property-value').textContent, 'ZX-10');
  assert.equal(f.row('status').querySelector('.property-value').querySelector('.chip').textContent, 'Ready');
  assert.equal(f.row('site').querySelector('.property-value').querySelector('a').getAttribute('href'), 'https://example.com');
  const row = section('.property-row{position:relative;', '}');
  const phone = section('.property-row,summary.property-heading{min-height:var(--tap)}', '.inline-clear>.btn.btn-icon');
  assert.match(row, /padding-inline-end:calc\(var\(--control-h-md\) \+ var\(--space-1\)\);/);
  assert.match(phone, /\.property-row\{padding-inline-end:var\(--tap\)\}/);
  assert.doesNotMatch(section('.property-row.is-editable{', '}'), /padding/);
  assert.match(section('.property-value{', '}'), /text-align:right/);
});

test('label fields stay in Details, show the full value on hover and grow when opened', async () => {
  const subject = 'First line\nA long second line that should stay in Details with an ellipsis even on a phone';
  const label = 'ROUTER — ' + subject.replace('\n', ' ') + ' {description}';
  const f = fixture({
    label,
    rec: {id: 'asset-1', name: 'Router', subject, description: subject},
    entity: {
      label: '{name|upper} — { subject } {{description}}',
      fields: {
        subject: {type: 'text', multiline: true, title: 'Subject'},
        description: {type: 'text', multiline: true, title: 'Description'},
      },
    },
  });
  await f.open();
  assert.equal(f.find('.page-header-title').textContent, label);
  assert.equal(f.row('name').querySelector('.property-compact').title, 'Router');
  const compact = f.row('subject').querySelector('.property-compact');
  assert.equal(compact.textContent, subject);
  assert.equal(compact.title, subject);
  assert.equal(f.find('.record-text').dataset.field, 'description');
  const css = section('.property-value .property-compact{', '}');
  assert.match(css, /max-width:100%/);
  assert.match(css, /overflow:hidden/);
  assert.match(css, /text-overflow:ellipsis/);
  assert.match(css, /white-space:nowrap/);

  f.row('subject').click();
  const input = f.find('#f_subject');
  assert.equal(input.tagName, 'TEXTAREA');
  assert.equal(input.value, subject);
  assert.equal(input.closest('.property-row'), f.row('subject'));
  const style = new Map();
  input.style.setProperty = (name, value) => style.set(name, value);
  input.getClientRects = () => [{}];
  Object.assign(input, {scrollHeight: 100, offsetHeight: 42, clientHeight: 40});
  input.dispatch('input');
  assert.equal(style.get('--inline-editor-h'), '102px');
});

test('a single-field page title stays in Details even when its field allows long text', async () => {
  const title = 'A title too long for the Details value column on either desktop or phone';
  const f = fixture({
    label: title,
    rec: {id: 'asset-1', title},
    entity: {label: '{title}', fields: {title: {type: 'text', max: 500}}},
  });
  await f.open();
  assert.equal(f.find('.page-header-title').textContent, title);
  assert.equal(f.row('title').querySelector('.property-compact').title, title);
  assert.equal(f.find('.record-text'), null);
});

test('live and create enum editors share read labels and keep raw option values', async () => {
  const entity = {fields: {status: {type: 'enum', values: ['NEEDS_REVIEW', 'API', 'READY']}}};
  const live = fixture({rec: {id: 'asset-1', version: 4, status: 'NEEDS_REVIEW'}, entity});
  await live.open();
  assert.equal(live.row('status').querySelector('.chip').textContent, 'Needs review');
  live.row('status').click();
  const opened = live.find('#f_status');
  const create = fixture({rec: null, entity});
  await create.open();
  for (const select of [opened, create.find('#f_status')]) {
    assert.equal(select.tagName, 'SELECT');
    assert.deepEqual(select.options.map(o => [o.value, o.textContent]),
      [['', ''], ['NEEDS_REVIEW', 'Needs review'], ['API', 'API'], ['READY', 'Ready']]);
  }
  opened.value = 'READY';
  opened.dispatch('keydown', {key: 'Enter'});
  await live.find('.save-bar').querySelector('.btn-primary').click();
  assert.deepEqual(live.requests, [['PATCH', '/records/Asset/asset-1', {status: 'READY', version: 4}]]);
});

test('year keys and whole-word year titles omit grouping while other numbers keep locale formatting', async () => {
  const n = 123456.12567;
  const f = fixture({
    rec: {id: 'asset-1', install_year: 2026, fiscal_period: n, tenure: n, yearly_total: n, year_budget: n, year_cost: n},
    entity: {fields: {
      install_year: {type: 'number', title: 'Installed'},
      fiscal_period: {type: 'number', title: 'Fiscal YEAR (estimated)'},
      tenure: {type: 'number', title: 'Tenure in years'},
      yearly_total: {type: 'number', title: 'Yearly total'},
      year_budget: {type: 'number', title: 'Annual budget'},
      year_cost: {type: 'money', title: 'Year cost'},
    }},
  });
  await f.open();
  const value = k => f.row(k).querySelector('.property-value').textContent;
  assert.equal(value('install_year'), (2026).toLocaleString(undefined, {useGrouping: false}));
  assert.equal(value('fiscal_period'), n.toLocaleString(undefined, {maximumFractionDigits: 4, useGrouping: false}));
  for (const key of ['tenure', 'yearly_total', 'year_budget']) {
    assert.equal(value(key), n.toLocaleString(undefined, {maximumFractionDigits: 4}));
  }
  assert.equal(value('year_cost'), n.toLocaleString(undefined, {minimumFractionDigits: 2, maximumFractionDigits: 2}));
});

test('required empty fields show an editable row', async () => {
  const f = fixture();
  await f.open();
  assert.match(f.row('owner').textContent, /Owner/);
  f.row('owner').querySelector('button').click();
  assert.equal(f.find('#f_owner').required, true);
});

test('the batch sends only changed fields with a version and reopens a rejected field', async () => {
  let fail = true;
  const f = fixture({patch: () => {
    if (fail) throw Object.assign(new Error('Invalid'), {err: {field: 'owner', message: 'Choose an owner'}});
  }});
  await f.open();
  f.edit('name', 'Gateway').dispatch('keydown', {key: 'Enter'});
  const save = () => f.find('.save-bar').querySelector('.btn-primary').click();
  await save();
  assert.deepEqual(f.requests, [['PATCH', '/records/Asset/asset-1', {name: 'Gateway', version: 4}]]);
  assert.equal(f.document.activeElement, f.find('#f_owner'));
  assert.match(f.find('.field-error').textContent, /Choose an owner/);
  const owner = f.find('#f_owner');
  owner.value = 'Operations'; owner.dispatch('input');
  fail = false;
  await save();
  assert.deepEqual(f.requests[1], ['PATCH', '/records/Asset/asset-1', {name: 'Gateway', owner: 'Operations', version: 4}]);
  assert.deepEqual(f.refreshes, [['Asset', 'asset-1', true]]);
});

test('a lifecycle move collects the open edit and keeps move-only inputs out of Details', async () => {
  const f = fixture({
    rec: {id: 'asset-1', version: 4, name: 'Router', stage: 'READY'},
    entity: {
      fields: {stage: {type: 'text'}, reason: {type: 'text'}},
      form: ['name', 'stage'],
      lifecycle: {field: 'stage', transitions: [
        {from: ['READY'], to: 'ACTIVE', name: 'activate', title: 'Activate'},
        {from: ['READY'], to: 'RETIRED', name: 'retire', title: 'Retire', inputs: ['reason']},
      ]},
    },
  });
  await f.open();
  assert.equal(f.row('stage').querySelector('button'), null);
  assert.equal(f.main.querySelectorAll('.property-add').some(b => b.textContent === '+ reason'), false);
  assert.equal(f.row('reason'), undefined);
  f.edit('name', 'Gateway');
  const activate = f.find('.header-actions').querySelector('.btn-primary');
  assert.equal(activate.textContent, 'Activate');
  await activate.click();
  assert.deepEqual(f.requests, [['PATCH', '/records/Asset/asset-1', {name: 'Gateway', stage: 'ACTIVE', version: 4}]]);
});

test('the new record keeps its full form and can create with unchanged defaults', async () => {
  const f = fixture({rec: null, entity: {fields: {name: {type: 'text', default: 'Router'}}}});
  await f.open();
  assert.equal(f.find('.property-row'), null);
  assert.equal(f.find('#f_location').tagName, 'INPUT');
  assert.equal(f.find('#f_name').value, 'Router');
  assert.equal(f.find('.save-bar').hidden, false);
  assert.equal(f.find('.save-bar-summary').hidden, true);
  assert.equal(f.find('.save-bar').querySelector('.btn-primary').textContent, 'Create');
});
