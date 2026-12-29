// Run with node --test ui/focus.test.cjs. The keyboard's place, after a button has worked for a moment.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const {section, recordSource, recordDom} = require('./record-test-support.cjs');

function page() {
  const dom = recordDom(), {document, main} = dom;
  const context = vm.createContext({...dom, ICONS: {}, queueMicrotask, window: {scrollX: 0, scrollY: 0}, uiText: key => key});
  vm.runInContext(['let uiId=0; const overlays=[], syncOverlays=()=>{};', recordSource, section('function keepView(', 'function livePageReady(')].join('\n'), context);
  const ui = vm.runInContext('ui', context), button = (label, onClick) => ui.button({label, onClick});
  const press = b => { b.focus(); return b.onclick({preventDefault() {}}); };
  // What browsers do with the focus of a button that is disabled or taken away.
  const drop = () => { document.activeElement = document.body; };
  return {ui, document, main, button, press, drop, words: () => document.activeElement.textContent, context};
}

test('a button that has worked has the focus again', async () => {
  const {ui, main, button, press, drop, words} = page();
  const save = button('Save', () => ui.busy(save, async () => { assert.equal(save.disabled, true); drop(); }));
  main.append(save);
  await press(save);
  assert.equal(words(), 'Save');
  assert.equal(ui.pressed, null);
});

test('so has the one drawn in its place', async () => {
  const {ui, main, button, press, drop, words} = page();
  const pager = () => { const next = button('Next', () => ui.busy(next, async () => { drop(); main.replaceChildren(button('Previous'), pager()); })); return next; };
  const next = pager();
  main.append(button('Previous'), next);
  await press(next);
  assert.equal(next.isConnected, false);
  assert.equal(words(), 'Next');
});

test('the focus stays where the work or the person has put it', async () => {
  const {ui, main, button, press, words} = page();
  const search = button('Search'), save = button('Save', () => ui.busy(save, async () => search.focus()));
  main.append(save, search);
  await press(save);
  assert.equal(words(), 'Search');
});

test('closing a dialog leads back to the button that opened it while it was at work', async () => {
  const {ui, main, button, press, drop, words} = page();
  let open;
  const waits = button('Qualify', () => ui.busy(waits, async () => { drop(); open = ui.dialog({title: 'Qualify', actions: [button('Yes')]}); await open.result; }));
  const goesOn = button('Open PDF', () => ui.busy(goesOn, async () => { drop(); open = ui.dialog({title: 'PDF', actions: [button('Print')]}); }));
  main.append(waits, goesOn);
  const work = press(waits);
  await new Promise(setImmediate);
  assert.notEqual(words(), 'Qualify');
  drop(); open.close(null); await work;
  assert.equal(words(), 'Qualify');
  await press(goesOn);
  await new Promise(setImmediate);
  assert.notEqual(words(), 'Open PDF');
  drop(); open.close(null);
  assert.equal(words(), 'Open PDF');
});
