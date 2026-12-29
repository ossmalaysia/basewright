// Run with node --test ui/leave-list.test.cjs.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const {section, recordSource, recordDom} = require('./record-test-support.cjs');

const companies = [{id: 'c1', label: 'Orchard'}, {id: 'c2', label: 'Fern'}];
const composing = [{isComposing: true, keyCode: 229}, {isComposing: false, keyCode: 229}];
const flush = () => new Promise(resolve => setImmediate(resolve));

function harness() {
  const {$, document, main} = recordDom(), timers = [], opened = [];
  document.querySelectorAll = css => document.body.querySelectorAll(css);
  const context = vm.createContext({
    $, document, main, ICONS: {}, labs: {}, refs: {}, refMore: {}, meta: {entities: {}}, screenTiming: {cancel() {}},
    MutationObserver: class { observe() {} }, URLSearchParams, queueMicrotask, isPhone: () => false,
    getComputedStyle: () => ({getPropertyValue: () => '200ms'}),
    setTimeout: fn => timers.push(fn), clearTimeout: id => { if (id) timers[id - 1] = null; },
    // For the search.
    menuEntities: () => [['Deal']], etitle: name => name, inbox: {}, embedded: true, PAGES: {}, summaryViews: [], dashboardViews: [], calendarViews: [],
    leaveOk: async () => true, go: address => opened.push(address), dirty: false,
  });
  vm.runInContext([
    'let uiId=0;',
    section('// A menu or a list of choices closes', '// primitives:start'),
    section('const overlays=[],inertBefore=new Map();', 'const ui={'),
    recordSource,
    section('ui.refPicker=function refInput(', '// The developer route'),
    section('function palette(', '// mcp-shared:end'),
  ].join('\n'), context);
  const ui = vm.runInContext('ui', context);
  const add = el => { main.append(el); return el; };
  return {
    ui, main, opened, palette: () => context.palette(), find: css => document.body.querySelector(css),
    elsewhere: add($('p')),
    menu() {
      const trigger = ui.button({label: 'More'}), el = add(ui.menu({trigger, items: [{label: 'Delete'}]}));
      trigger.click();
      return {el, trigger, list: el.querySelector('.menu')};
    },
    picker(options) {
      const picker = ui.refPicker({entity: 'Company', searchRecords: async () => companies, ...options});
      add(picker.el);
      return {picker, input: picker.control, list: picker.el.querySelector('.ref-list')};
    },
    async type(input, text) { input.value = text; input.dispatch('input'); await this.wait(); },
    async wait() { for (const fn of timers.splice(0)) fn?.(); await flush(); },
  };
}

test('a menu closes with a press elsewhere, and not with one on itself', () => {
  const h = harness(), {trigger, list} = h.menu();
  trigger.dispatch('pointerdown', {pointerType: 'mouse'});
  assert.equal(list.hidden, false);
  h.elsewhere.dispatch('pointerdown', {pointerType: 'mouse'});
  assert.equal(list.hidden, true);
  assert.equal(trigger.getAttribute('aria-expanded'), 'false');
});

test('a finger that scrolls the page closes nothing, a tap does', () => {
  const h = harness(), {list} = h.menu(), touch = {pointerType: 'touch'};
  h.elsewhere.dispatch('pointerdown', touch);
  h.elsewhere.dispatch('pointercancel', touch);
  assert.equal(list.hidden, false);
  h.elsewhere.dispatch('pointerdown', touch);
  h.elsewhere.dispatch('pointerup', touch);
  assert.equal(list.hidden, true);
});

test('a menu closes when the focus goes elsewhere, but not when a parent gets it, as in Safari', () => {
  const h = harness(), {list} = h.menu();
  h.main.dispatch('focusin');
  assert.equal(list.hidden, false);
  h.elsewhere.dispatch('focusin');
  assert.equal(list.hidden, true);
});

test('who leaves a list of choices sees again what will be saved', async () => {
  const h = harness(), {picker, input, list} = h.picker({value: 'c1', records: companies});
  await h.type(input, 'Fe');
  assert.equal(list.hidden, false);
  h.elsewhere.dispatch('pointerdown', {pointerType: 'mouse'});
  assert.equal(list.hidden, true);
  assert.equal(input.value, 'Orchard');
  assert.equal(picker.value, 'c1');
});

test('a list asked for just before leaving does not open afterwards', async () => {
  const h = harness(), {input, list} = h.picker();
  input.value = 'Fe';
  input.dispatch('input');
  h.elsewhere.dispatch('focusin');
  await h.wait();
  assert.equal(list.hidden, true);
  assert.equal(input.value, '');
});

test('a chosen record keeps its name after leaving', async () => {
  const h = harness(), {picker, input, list} = h.picker();
  await h.type(input, 'Fe');
  list.querySelectorAll('.ref-option')[1].click();
  h.elsewhere.dispatch('focusin');
  assert.equal(picker.value, 'c2');
  assert.equal(input.value, 'Fern');
});

test('keys that belong to Chinese or Japanese writing move and choose nothing in a list', async () => {
  const h = harness(), {picker, input, list} = h.picker();
  await h.type(input, 'zhang');
  input.dispatch('keydown', {key: 'ArrowDown'});
  for (const writing of composing) {
    input.dispatch('keydown', {key: 'ArrowDown', ...writing});
    input.dispatch('keydown', {key: 'Enter', ...writing});
    input.dispatch('keydown', {key: 'Escape', ...writing});
    assert.equal(list.hidden, false);
    assert.equal(input.value, 'zhang');
    assert.equal(picker.value, '');
  }
  input.dispatch('keydown', {key: 'Enter'});
  assert.equal(picker.value, 'c1');
});

test('the search opens nothing while someone writes Chinese or Japanese', async () => {
  const h = harness();
  h.palette();
  await flush();
  const input = h.find('input');
  for (const writing of composing) {
    input.dispatch('keydown', {key: 'Enter', ...writing});
    input.dispatch('keydown', {key: 'Escape', ...writing});
    await flush();
    assert.deepEqual(h.opened, []);
    assert.ok(h.find('input'), 'the search stays open');
  }
  input.dispatch('keydown', {key: 'Enter'});
  await flush();
  assert.deepEqual(h.opened, ['#/Deal']);
});
