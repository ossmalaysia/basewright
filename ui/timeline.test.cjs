// Run with node --test ui/timeline.test.cjs.
process.env.TZ = 'Asia/Kuala_Lumpur';
const {test} = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const {section} = require('./record-test-support.cjs');

function headings(type, values) {
  const el = (tag, cls, kids) => ({tag, cls, kids: [].concat(kids || []), append(...more) { this.kids.push(...more); }});
  const context = vm.createContext({
    ui: {el, chip: o => o.label, toneFor: () => ''}, uiText: s => s, humanEnum: s => s,
    cardSpec: () => ({}), cardOf: () => ({t: 'Title'}), fdef: () => ({type}),
  });
  vm.runInContext(section('function localDT(', '\n'), context);
  vm.runInContext(section('function layoutBody(', '// One field editor serves'), context);
  const panel = context.layoutBody('Move', values.map((at, id) => ({id, at})), {mode: 'timeline', date: 'at'}, () => null);
  return Array.from(panel.kids, lane => lane.kids[0].kids[0]);
}

test('a time shortly after midnight belongs to that local day', () => {
  // 29 Dec 09:00, 07:30 and 00:15, then 28 Dec 23:59, all in Malaysia
  assert.deepEqual(headings('datetime', ['2026-12-29T01:00:00Z', '2026-12-28T23:30:00Z', '2026-12-28T16:15:00Z']), ['2026-12-29']);
  assert.deepEqual(headings('datetime', ['2026-12-28T15:59:00Z']), ['2026-12-28']);
});

test('a plain date stays as it is, and a missing one comes last', () => {
  assert.deepEqual(headings('date', [null, '2026-12-29', '2026-12-28']), ['2026-12-28', '2026-12-29', 'Unspecified']);
});
