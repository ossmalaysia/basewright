// Run with node --test engine/ui/record-live.test.cjs.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const {section, recordSource, recordDom} = require('./record-test-support.cjs');

function fixture({
  rec = {id: 'asset-1', version: 4, name: 'Router', serial: 'ZX-10'},
  opts = {}, patch, entity = {}, label, phone = false, viewport, referenceMatches, relatedResponse, ruledOut, uploads,
} = {}) {
  const {$, document, main} = recordDom(), requests = [], refreshes = [];
  const context = vm.createContext({
    $, document: Object.assign(document, {getElementById: () => null}),
    window: {getSelection: () => '', visualViewport: viewport}, ICONS: {}, main, ttl: {}, cur: 'Asset', labs: {Asset: {[rec?.id]: label}},
    screenTiming: {cancel() {}}, listState: {}, NEG: /^retire/i, isPhone: () => phone,
    Event, queueMicrotask, setTimeout, clearTimeout,
    getComputedStyle: () => ({getPropertyValue: () => '300ms'}),
    Option: function (text, value) { return $('option', {value}, text); },
    ResizeObserver: class { observe() {} disconnect() {} },
    etitle: e => e, ftitle: (e, k) => fields[k]?.title || k,
    refs: {}, refMore: {Asset: !!referenceMatches},
    screen: {active: () => true, work: {request() {}}}, livePageReady() {}, templateSources: () => new Set(),
    recordPath: (e, id) => `/records/${e}/${id}`,
    emailFrame: () => $('iframe'),
    leaveOk: async () => true, keepView: (_, paint) => paint(),
    api: async (method, path, body) => {
      if (method === 'GET' && path.endsWith('/email')) return {to: [], cc: [], attachments: [], problems: [], html: ''};
      if (method === 'GET' && path.endsWith('/moves')) {
        if (!ruledOut) throw new Error('offline');
        return {ruled_out: ruledOut};
      }
      if (method === 'GET' && path.endsWith('/related')) return relatedResponse;
      if (method === 'GET' && path.startsWith('/records/Asset?q=')) return {items: referenceMatches};
      requests.push([method, path, {...body}]);
      return patch?.(body);
    },
    upload: uploads, File, A: '/api/v1',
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
    section('function lab(', '\n'),
    section('function fdef(', 'function cell('),
    section('function localDT(', '\n'),
    section('function bytes(n)', '\n'),
    section('function uploadLimit(', '\n'),
    section('function fileInput(', '// A `refs` field'),
    section('function money(', '// Dates in the reader'),
    section('function stageValues(', 'function pick('),
    section('const overlays=[],inertBefore=new Map();', 'const ui={'),
    recordSource,
    section('ui.refPicker=function refInput(', '// The developer route'),
    section('function splitQuoted(', 'function queuedEmailNotice('),
    section('function askInputs(', '// The lines of a header'),
  ].join('\n'), context);
  vm.runInContext('ui.toast=()=>{};ui.confirm=async()=>true;', context);
  const find = css => document.body.querySelector(css), row = key => main.querySelectorAll('.property-row').find(n => n.dataset.field === key);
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

test('Details uses the single-column layout only when no main content renders', async () => {
  const entity = {fields: {description: {type: 'text', multiline: true, title: 'Description'}}};
  const details = fixture({entity});
  const withDescription = fixture({entity, rec: {id: 'asset-1', name: 'Router', description: 'Installation notes'}});
  const isDetailsOnly = f => f.find('.record-layout').classList.contains('record-layout-details-only');
  await details.open();
  await withDescription.open();
  assert.ok(details.find('.record-details'));
  assert.equal(isDetailsOnly(details), true);
  assert.ok(withDescription.find('.record-text'));
  assert.equal(isDetailsOnly(withDescription), false);

  details.main.querySelectorAll('.property-add').find(chip => chip.dataset.field === 'description').click();
  const input = details.find('#f_description');
  assert.equal(isDetailsOnly(details), false);
  input.value = 'Installation notes';
  input.dispatch('keydown', {key: 'Enter', ctrlKey: true});
  assert.equal(isDetailsOnly(details), false);
  details.find('.save-bar-actions').querySelector('button').click();
  assert.equal(isDetailsOnly(details), true);
});

test('the related loading card keeps two columns until the response shows no related records', async () => {
  let finishLoading;
  const relatedResponse = new Promise(resolve => { finishLoading = resolve; });
  const f = fixture({relatedResponse, entity: {related: {assets: {entity: 'Asset'}}}});
  await f.open();
  const layout = f.find('.record-layout');
  assert.ok(f.find('.record-main').querySelector('.skeleton'));
  assert.equal(layout.classList.contains('record-layout-details-only'), false);
  finishLoading({sections: [{name: 'assets', total: 0, items: []}]});
  await new Promise(setImmediate);
  assert.equal(f.find('.record-main').querySelector('.card'), null);
  assert.equal(layout.classList.contains('record-layout-details-only'), true);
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

test('a phone row opens a sheet and Done marks a pending change in the save bar', async () => {
  const viewport = Object.assign(new EventTarget(), {height: 720, offsetTop: 0});
  const f = fixture({phone: true, viewport, entity: {fields: {name: {type: 'text', title: 'Name', required: true, hint: 'Use the device name'}}}});
  await f.open();
  const input = f.edit('name', 'Gateway');
  const sheet = f.find('.sheet'), backdrop = f.find('.sheet-backdrop');
  assert.ok(sheet.contains(input));
  assert.equal(f.row('name').querySelector('input'), null);
  assert.equal(sheet.querySelector('.dialog-title').textContent, 'Name *');
  assert.equal(sheet.querySelector('.field-hint').textContent, 'Use the device name');
  assert.equal(input.required, true);
  assert.equal(f.document.activeElement, input);
  assert.equal(input.selectionStart, 'Router'.length);
  assert.equal(f.find('.save-bar').hidden, true);
  assert.equal(f.dirty(), false);
  Object.assign(viewport, {height: 430, offsetTop: 12});
  viewport.dispatchEvent(new Event('resize'));
  assert.equal(backdrop.style.get('--record-viewport-height'), '430px');
  assert.equal(backdrop.style.get('--record-viewport-top'), '12px');
  const actions = sheet.querySelector('.sheet-footer').querySelectorAll('button');
  assert.deepEqual(actions.map(b => b.textContent), ['Cancel', 'Done']);
  assert.ok(actions[1].classList.contains('btn-primary'));
  actions[1].click();
  assert.equal(f.find('.sheet'), null);
  assert.equal(f.row('name').querySelector('.property-value').textContent, 'Gateway');
  assert.ok(f.row('name').querySelector('.property-changed'));
  assert.equal(f.find('.save-bar').hidden, false);
  assert.equal(f.find('.save-bar-summary').textContent, '1 unsaved change · Name');
  assert.equal(f.dirty(), true);
  assert.deepEqual(f.requests, []);
  await f.find('.save-bar').querySelector('.btn-primary').click();
  assert.deepEqual(f.requests, [['PATCH', '/records/Asset/asset-1', {name: 'Gateway', version: 4}]]);
});

test('Cancel, Escape and the backdrop revert the phone edit and preserve earlier pending changes', async () => {
  const f = fixture({phone: true});
  await f.open();
  f.edit('name', 'Gateway').dispatch('keydown', {key: 'Enter'});
  for (const dismiss of [
    () => f.find('.sheet-footer').querySelector('button').click(),
    input => input.dispatch('keydown', {key: 'Escape'}),
    () => f.find('.sheet-backdrop').click(),
  ]) {
    const input = f.edit('name', 'Switch');
    assert.equal(f.find('.save-bar').hidden, true);
    dismiss(input);
    await Promise.resolve();
    assert.equal(f.find('.sheet'), null);
    assert.equal(f.row('name').querySelector('.property-value').textContent, 'Gateway');
    assert.equal(f.find('.save-bar-summary').textContent, '1 unsaved change · Name');
    assert.equal(f.find('.save-bar').hidden, false);
    assert.equal(f.document.activeElement, f.row('name').querySelector('.property-edit'));
  }
});

test('the phone Add a field sheet lists only empty optional editable fields', async () => {
  const f = fixture({phone: true, rec: {id: 'asset-1', website: 'https://example.com', notes: '   ', remote: false, score: 42}, entity: {
    fields: {
      website: {type: 'url', title: 'Website'}, notes: {type: 'text', title: 'Notes <optional>'},
      remote: {type: 'bool', title: 'Remote'}, asset_code: {type: 'text', numbering: true},
    },
    computed: {score: {type: 'number'}},
    sections: [{title: 'Site', fields: ['location'], folded: true}],
  }});
  await f.open();
  assert.equal(f.row('score').querySelector('button'), null);
  f.row('score').click();
  assert.equal(f.find('.sheet'), null);
  const add = f.find('.record-add-field');
  assert.equal(add.textContent, '+ Add a field');
  add.click();
  const choices = () => f.find('.record-add-options').querySelectorAll('.list-item');
  assert.deepEqual(choices().map(b => b.textContent), ['Notes <optional>', 'Location']);
  assert.equal(f.find('.sheet').querySelector('input'), null);
  choices()[1].click();
  const input = f.find('#f_location');
  assert.ok(f.find('.sheet').contains(input));
  assert.equal(f.document.activeElement, input);
  input.value = 'Warehouse';
  input.dispatch('keydown', {key: 'Enter'});
  assert.equal(f.row('location').closest('details').open, true);
  add.click();
  assert.deepEqual(choices().map(b => b.textContent), ['Notes <optional>']);
});

test('the phone field chooser filters a list of more than eight empty fields', async () => {
  const fields = Object.fromEntries(Array.from({length: 8}, (_, i) => ['slot_' + i, {type: 'text', title: 'Slot ' + i}]));
  const f = fixture({phone: true, entity: {fields}});
  await f.open();
  f.find('.record-add-field').click();
  const search = f.find('.sheet').querySelector('input');
  assert.equal(search.type, 'search');
  const matches = () => f.find('.record-add-options').children.filter(row => !row.hidden).map(row => row.textContent);
  assert.equal(matches().length, 9);
  search.value = ' SLOT 2 ';
  search.dispatch('input');
  assert.deepEqual(matches(), ['Slot 2']);
  search.value = 'no match';
  search.dispatch('input');
  assert.equal(f.find('.sheet').querySelector('.field-hint').hidden, false);
});

test('a phone long-field card opens a growing textarea and Enter adds a line', async () => {
  const f = fixture({phone: true, rec: {id: 'asset-1', description: 'First line'}, entity: {
    fields: {description: {type: 'text', title: 'Description', multiline: true}},
  }});
  await f.open();
  f.find('.record-text-edit').click();
  const input = f.find('#f_description');
  assert.ok(f.find('.sheet').contains(input));
  assert.equal(input.tagName, 'TEXTAREA');
  assert.equal(input.selectionStart, input.value.length);
  input.getClientRects = () => [{}];
  Object.assign(input, {scrollHeight: 200, offsetHeight: 182, clientHeight: 180});
  input.dispatch('keydown', {key: 'Enter'});
  assert.ok(f.find('.sheet'));
  assert.equal(input.value, 'First line\n');
  assert.equal(input.style.get('--inline-editor-h'), '202px');
  f.find('.sheet-footer').querySelector('.btn-primary').click();
  assert.equal(f.find('.record-text').querySelector('.card-body').textContent, 'First line\n');
});

test('phone text and date controls keep their native keyboard types', async () => {
  const types = [
    ['email', 'email', 'email'], ['phone', 'tel', 'tel'], ['number', 'number', 'decimal'],
    ['url', 'url', 'url'], ['date', 'date', undefined],
  ];
  const fields = Object.fromEntries(types.map(([type]) => [type, {type, required: true}]));
  const f = fixture({phone: true, entity: {fields}});
  await f.open();
  for (const [key, type, mode] of types) {
    f.row(key).click();
    const input = f.find('#f_' + key);
    assert.ok(f.find('.sheet').contains(input));
    assert.equal(input.type, type);
    assert.equal(input.inputMode, mode);
    f.find('.sheet-footer').querySelector('button').click();
  }
});

test('phone enum and ref pickers stay inside the sheet and keep their raw values', async () => {
  const f = fixture({phone: true, referenceMatches: [{id: 'asset-2', label: 'Back-up router'}],
    rec: {id: 'asset-1', version: 4, status: 'READY', backup: 'asset-3'},
    entity: {fields: {status: {type: 'enum', values: ['READY', 'NEEDS_REVIEW']}, backup: {type: 'ref', entity: 'Asset'}}},
  });
  await f.open();
  f.row('status').click();
  const status = f.find('#f_status');
  assert.ok(f.find('.sheet').contains(status));
  assert.equal(status.tagName, 'SELECT');
  status.value = 'NEEDS_REVIEW';
  f.find('.sheet-footer').querySelector('.btn-primary').click();
  f.row('backup').click();
  f.find('.ref-browse').click();
  await new Promise(setImmediate);
  const option = f.find('.sheet').querySelector('.ref-option');
  assert.ok(option, f.find('.sheet').textContent);
  assert.equal(option.textContent, 'Back-up router');
  option.click();
  assert.ok(f.find('.sheet'));
  f.find('.sheet-footer').querySelector('.btn-primary').click();
  assert.equal(f.find('.save-bar-summary').textContent, '2 unsaved changes · status, backup');
  await f.find('.save-bar').querySelector('.btn-primary').click();
  assert.deepEqual(f.requests, [['PATCH', '/records/Asset/asset-1', {status: 'NEEDS_REVIEW', backup: 'asset-2', version: 4}]]);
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
  assert.match(phone, /\.property-row\.is-editable\{padding-inline-end:var\(--tap\)\}/);
  assert.match(phone, /\.property-row\{grid-template-columns:minmax\(0,1fr\)/);
  assert.match(phone, /\.property-value\{text-align:left;overflow-wrap:anywhere\}/);
  assert.match(phone, /\.property-adds\{display:none\}/);
  assert.doesNotMatch(section('.property-row.is-editable{', '}'), /padding/);
  assert.match(row, /grid-template-columns:var\(--measure-property-label\) minmax\(0,1fr\)/);
  assert.match(section('.property-value{', '}'), /text-align:left/);
  assert.match(section('.property-value a.property-compact{', '}'), /white-space:normal/);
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

test('a phone Save error reopens the rejected field in a sheet with its pending value', async () => {
  const f = fixture({phone: true, patch: ({name}) => {
    if (name === 'Gateway') throw Object.assign(new Error('Invalid'), {err: {field: 'name', message: 'Name already in use'}});
  }});
  await f.open();
  const save = () => f.find('.save-bar').querySelector('.btn-primary').click();
  f.edit('name', 'Gateway').dispatch('keydown', {key: 'Enter'});
  await save();
  const input = f.find('#f_name');
  assert.equal(f.find('.sheet').querySelector('input'), input);
  assert.equal(f.document.activeElement, input);
  assert.equal(input.value, 'Gateway');
  assert.equal(input.getAttribute('aria-invalid'), 'true');
  assert.match(f.find('.sheet').querySelector('.field-error').textContent, /Name already in use/);
  assert.equal(f.find('.save-bar').hidden, true);
  input.value = 'Switch';
  input.dispatch('keydown', {key: 'Enter'});
  await save();
  assert.deepEqual(f.requests, [
    ['PATCH', '/records/Asset/asset-1', {name: 'Gateway', version: 4}],
    ['PATCH', '/records/Asset/asset-1', {name: 'Switch', version: 4}],
  ]);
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

test('moves that share a name show only the one whose rule allows it', async () => {
  const buttons = async ruledOut => {
    const f = fixture({
      rec: {id: 'asset-1', version: 4, name: 'Router', stage: 'PENDING'}, ruledOut,
      entity: {fields: {stage: {type: 'text'}}, lifecycle: {field: 'stage', transitions: [
        {from: ['PENDING'], to: 'APPROVED', name: 'approve', title: 'Approve'},
        {from: ['PENDING'], to: 'SECOND', name: 'approve_first', title: 'Approve'},
        {from: ['PENDING'], to: 'DRAFT', name: 'send_back', title: 'Send back'},
      ]}},
    });
    await f.open();
    return f.find('.header-actions').querySelectorAll('button').map(b => b.getAttribute('title')).filter(t => t?.includes('→'));
  };
  const one = 'Approve → APPROVED', two = 'Approve → SECOND', back = 'Send back → DRAFT';
  assert.deepEqual(await buttons(['SECOND']), [one, back]);
  assert.deepEqual(await buttons(['APPROVED']), [two, back]);
  assert.deepEqual(await buttons(['APPROVED', 'SECOND', 'DRAFT']), [one, back], 'a refused move with its own name stays, to say why');
  assert.deepEqual(await buttons([]), [one, two, back]);
  assert.deepEqual(await buttons(undefined), [one, two, back], 'an unanswered question hides nothing');
});

test('a move that its rule refuses keeps its window open and says why', async () => {
  const f = fixture({
    rec: {id: 'asset-1', version: 4, name: 'Router', stage: 'READY'},
    entity: {
      fields: {stage: {type: 'text'}, reason: {type: 'text'}},
      form: ['name', 'stage'],
      lifecycle: {field: 'stage', transitions: [{from: ['READY'], to: 'RETIRED', name: 'retire', title: 'Retire', inputs: ['reason']}]},
    },
    patch: body => {
      if (!body.reason) throw Object.assign(new Error('Give a reason'), {err: {code: 'guard_failed', message: 'Give a reason', field: 'stage'}});
    },
  });
  await f.open();
  const press = async () => {
    f.find('#dl').querySelector('form').onsubmit({preventDefault() {}});
    await new Promise(resolve => setImmediate(resolve));
  };
  f.main.querySelectorAll('button').find(b => b.textContent === 'Retire').click();
  await press();
  assert.equal(f.find('#dl').querySelector('.banner-text').textContent, 'Give a reason');
  assert.equal(f.refreshes.length, 0);
  f.find('#m_reason').value = 'Broken';
  await press();
  assert.equal(f.find('#dl'), null);
  assert.equal('reason' in f.requests[0][2], false, 'a field left empty is not sent');
  assert.deepEqual(f.requests.map(([, , body]) => body.reason), [undefined, 'Broken']);
  assert.equal(f.refreshes.length, 1);
});

// A record with a move that asks for `inputs`, opened, and the ways to work its dialog.
async function moveDialog({rec, fields, uploads, patch}) {
  const inputs = Object.keys(fields);
  const f = fixture({
    rec: {id: 'asset-1', version: 4, name: 'Router', stage: 'READY', ...rec}, uploads, patch,
    entity: {
      fields: {stage: {type: 'text'}, ...fields}, form: ['name', 'stage'],
      lifecycle: {field: 'stage', transitions: [{from: ['READY'], to: 'DONE', name: 'finish', title: 'Finish', inputs}]},
    },
  });
  await f.open();
  f.main.querySelectorAll('button').find(b => b.textContent === 'Finish').click();
  assert.ok(f.find('#dl'));
  return {...f,
    choose: (key, ...files) => { const i = f.find('#m_' + key); i.files = files; i.onchange(); },
    names: () => f.find('#dl').querySelectorAll('.file-row').map(row => row.children[1].textContent ?? row.children[1]),
    press: async () => {
      f.find('#dl').querySelector('form').onsubmit({preventDefault() {}});
      await new Promise(resolve => setImmediate(resolve));
    },
    sent: () => JSON.parse(JSON.stringify(f.requests.map(([, , body]) => body))),
  };
}

test('a file chosen in a move is uploaded and its record gets it', async () => {
  const uploads = [];
  const f = await moveDialog({
    fields: {proof: {type: 'file'}}, uploads: async file => { uploads.push(file.name); return {id: 'file-9', name: file.name}; },
    patch: body => { if (uploads.length && !f.refused) { f.refused = true; throw Object.assign(new Error('Not yet'), {err: {message: 'Not yet'}}); } },
  });
  f.choose('proof', new File(['x'], 'signed.pdf'));
  await f.press();
  assert.deepEqual(f.names(), ['signed.pdf'], 'a refused move still holds the file');
  await f.press();
  assert.deepEqual(uploads, ['signed.pdf'], 'and does not send it again');
  const body = {proof: {id: 'file-9', name: 'signed.pdf'}, stage: 'DONE', version: 4};
  assert.deepEqual(f.sent(), [body, body]);
});

test('a move leaves a file alone that nobody changed, and takes it off when it was removed', async () => {
  const rec = {proof: {id: 'file-1', name: 'old.pdf'}, photos: [{id: 'a', name: 'a.png'}]};
  const fields = {proof: {type: 'file'}, photos: {type: 'file', multiple: true}};
  let f = await moveDialog({rec, fields});
  assert.deepEqual(f.names(), ['old.pdf', 'a.png']);
  await f.press();
  assert.deepEqual(f.sent(), [{stage: 'DONE', version: 4}]);

  f = await moveDialog({rec, fields, uploads: async file => ({id: 'b', name: file.name})});
  f.find('#dl').querySelector('.file-row').querySelector('button').click();
  f.choose('photos', new File(['x'], 'b.png'));
  await f.press();
  assert.deepEqual(f.sent(), [{proof: null, photos: [{id: 'a', name: 'a.png'}, {id: 'b', name: 'b.png'}], stage: 'DONE', version: 4}]);
});

test('a move is not made when its file could not be sent', async () => {
  const f = await moveDialog({fields: {proof: {type: 'file'}}, uploads: async () => { throw new Error('You are offline.'); }});
  f.choose('proof', new File(['x'], 'signed.pdf'));
  await f.press();
  assert.deepEqual(f.sent(), []);
  assert.match(f.find('#m_proof-err').textContent, /You are offline/);
});

test('a move shows what its fields hold and sends only what was changed', async () => {
  const f = await moveDialog({
    rec: {amount: 0.125, note: 'Checked', at: '2026-01-02T03:04:05.678Z'},
    fields: {amount: {type: 'money'}, note: {type: 'text'}, at: {type: 'datetime'}, ok: {type: 'bool'}},
  });
  const amount = f.find('#m_amount');
  amount.onblur();
  assert.equal(String(amount.value), '0.125');
  f.find('#m_note').value = '';
  await f.press();
  assert.deepEqual(f.sent(), [{note: null, ok: false, stage: 'DONE', version: 4}]);
});

test('leaving a money field adds zeros and never rounds', async () => {
  const f = await moveDialog({fields: {amount: {type: 'money'}}});
  const amount = f.find('#m_amount'), left = value => { amount.value = value; amount.onblur(); return amount.value; };
  assert.deepEqual(['5', '5.1', '0.125', '-1.005', '1234567.89', ''].map(left), ['5.00', '5.10', '0.125', '-1.005', '1234567.89', '']);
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

test('a refused new record brings its message into view, beside the field or at the end of the form', async () => {
  let error = {field: 'name', message: 'Name already in use'};
  const f = fixture({rec: null, patch: () => { throw Object.assign(new Error(error.message), {err: error}); }});
  await f.open();
  const seen = [], watch = el => { el.scrollIntoView = at => seen.push([el, at.block]); return el; };
  const field = watch(f.find('#f_name').closest('.field')), banner = watch(f.main.querySelector('.banner-danger'));
  const create = () => f.find('.save-bar').querySelector('.btn-primary').click();
  await create();
  assert.deepEqual(seen, [[field, 'nearest']]);
  assert.match(field.querySelector('.field-error').textContent, /Name already in use/);
  assert.equal(f.document.activeElement, f.find('#f_name'));
  // the server names a field without a label as the contract does; the form says it as its own label
  error = {field: 'name', message: '`name` is required'};
  await create();
  assert.match(field.querySelector('.field-error').textContent, /Name is required/);
  error = {message: 'Choose a different person as line manager'};
  await create();
  assert.deepEqual(seen.at(-1), [banner, 'nearest']);
  assert.equal(banner.hidden, false);
  assert.match(banner.textContent, /Choose a different person/);
});

test('phones keep the save bar short and errors above it', async () => {
  const f = fixture();
  await f.open();
  f.edit('name', 'Gateway');
  // the names stay in the text (title, screen readers); phones hide them so the bar is one line
  assert.equal(f.find('.save-bar-names').textContent, ' · Name');
  assert.equal(f.find('.save-bar-summary').title, '1 unsaved change · Name');
  assert.match(section('.save-bar-names{', '}'), /position:absolute;.*clip:rect/);
  assert.match(section('#main:has(.save-bar:not([hidden])){', '}'), /scroll-padding-bottom:calc\(var\(--save-bar-h\)/);
  assert.match(section('.page:has(.save-bar:not([hidden])){', '}'), /padding-bottom:calc\(var\(--save-bar-h\)/);
});
