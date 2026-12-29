// Calendar dates and colours without a browser. Run: node --test ui/calendar.test.cjs
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const source = html.split('// calendar-helpers:start\n')[1].split('\n// calendar-helpers:end')[0];
const context = vm.createContext({});
vm.runInContext(source, context);
const {calAdd, calValid, calRange, calDays, calByDay, calColourKey, calTone, calToday, calPeriod, sumRange} = context;
test('Summaries includes chart tables and labels only the folded dimension', () => {
  const layouts = [undefined,'bar','number','line','donut','pivot','calendar','dashboard'];
  assert.deepEqual(layouts.filter(layout=>context.isSummaryView({layout})), layouts.slice(0,6));
  const row = {_other:true,_other_by:{stage:3},stage:null,area:null};
  assert.equal(context.sumOther(row,'stage'),true);
  assert.equal(context.sumOther(row,'area'),false);
  assert.equal(context.sumOther({_records:0},'stage'),false);
});

const range = (...args) => ({...calRange(...args)});

test('month ranges over year end start on Monday and use at most six weeks', () => {
  assert.deepEqual(range('2026-12-31', 'month'), {from: '2026-11-30', to: '2027-01-03'});
  assert.deepEqual(range('2027-01-01', 'month'), {from: '2026-12-28', to: '2027-01-31'});
  const {from, to} = calRange('2026-08-01', 'month');
  assert.equal(from, '2026-07-27');
  assert.equal(to, '2026-09-06');
  assert.equal(calDays(from, to).length, 42);
  assert.equal(new Date(from + 'T00:00:00Z').getUTCDay(), 1);
});

test('February uses four weeks when it fits and includes leap day when present', () => {
  assert.deepEqual(range('2027-02-10', 'month'), {from: '2027-02-01', to: '2027-02-28'});
  assert.deepEqual(range('2028-02-29', 'month'), {from: '2028-01-31', to: '2028-03-05'});
  assert.deepEqual(range('2028-02-29', 'month', true), {from: '2028-02-01', to: '2028-02-29'});
  assert.equal(calValid('2028-02-29'), true);
  assert.equal(calValid('2027-02-29'), false);
  assert.equal(calAdd('2028-02-28', 2), '2028-03-01');
});

test('weeks run Monday to Sunday and have a readable period name', () => {
  const {from, to} = calRange('2026-12-13', 'week');
  assert.equal(from, '2026-12-07');
  assert.equal(to, '2026-12-13');
  assert.equal(calDays(from, to).length, 7);
  assert.equal(calPeriod(from, 'week', from, to), '7 – 13 Dec 2026');
  assert.equal(calPeriod(from, 'month', from, to), 'December 2026');
  assert.deepEqual(range('2027-01-01', 'week'), {from: '2026-12-28', to: '2027-01-03'});
  assert.equal(calPeriod('2027-01-01', 'week', '2026-12-28', '2027-01-03'), '28 Dec 2026 – 3 Jan 2027');
});

test('spanning records appear on both ends and every visible day between', () => {
  const rows = [
    {id: 'spans', day: '2026-12-30', end_day: '2027-01-02'},
    {id: 'one', day: '2027-01-01', end_day: null},
    {id: 'outside', day: '2027-01-04', end_day: '2027-01-05'},
  ];
  const days = calDays('2026-12-29', '2027-01-03');
  const byDay = calByDay(rows, days);
  const ids = day => Array.from(byDay.get(day), r => r.id);
  assert.deepEqual(ids('2026-12-29'), []);
  assert.deepEqual(ids('2026-12-30'), ['spans']);
  assert.deepEqual(ids('2026-12-31'), ['spans']);
  assert.deepEqual(ids('2027-01-01'), ['spans', 'one']);
  assert.deepEqual(ids('2027-01-02'), ['spans']);
  assert.deepEqual(ids('2027-01-03'), []);
  assert.deepEqual(Array.from(calByDay(rows, ['2027-01-02']).get('2027-01-02'), r => r.id), ['spans']);
});

test('catalogue indices select stable tones even when other values are filtered out', () => {
  const values = ['HELD', 'CONFIRMED', 'DRAFT', 'CANCELLED', 'WAITING', 'BOOKED', 'OPEN'];
  const indices = new Map(values.map((v, index) => [calColourKey('status', v), index]));
  indices.set(calColourKey('project.status', 'WAITING'), 7);
  assert.deepEqual(values.map(v => calTone(v, indices, 'status')), ['warning', 'success', 'info', 'neutral', 'violet', 'teal', 'warning']);
  const filtered = new Map([[calColourKey('status', 'WAITING'), 4]]);
  assert.equal(calTone('WAITING', filtered, 'status'), calTone('WAITING', indices, 'status'));
  assert.equal(calTone('WAITING', indices, 'project.status'), 'success');
  assert.equal(calTone(null, indices), 'neutral');
});

test('unknown values are hashed from their text', () => {
  assert.equal(calTone('ABC', new Map()), 'warning');
  assert.equal(calTone('ABC', new Map([[calColourKey('status', 'HELD'), 3]])), 'warning');
  assert.equal(calTone('ABD', new Map()), 'success');
});

test('today uses the workspace offset or time zone at the given instant', () => {
  const late = Date.parse('2026-12-31T18:00:00Z');
  assert.equal(calToday('+08:00', late), '2027-01-01');
  assert.equal(calToday('Asia/Kuala_Lumpur', late), '2027-01-01');
  assert.equal(calToday('-05:00', Date.parse('2027-01-01T02:00:00Z')), '2026-12-31');
  assert.equal(calToday('UTC', late), '2026-12-31');
});

test('summary presets give inclusive dates on an ordinary day', () => {
  for (const [period, from, to] of [
    ['last-7-days', '2026-05-05', '2026-05-11'],
    ['last-30-days', '2026-04-12', '2026-05-11'],
    ['this-month', '2026-05-01', '2026-05-31'],
    ['last-month', '2026-04-01', '2026-04-30'],
    ['this-quarter', '2026-04-01', '2026-06-30'],
    ['this-year', '2026-01-01', '2026-12-31'],
  ]) assert.deepEqual({...sumRange(period, '2026-05-11')}, {from, to}, period);
});

test('summary presets cross year ends and include leap day', () => {
  for (const [period, today, from, to] of [
    ['last-month', '2027-01-11', '2026-12-01', '2026-12-31'],
    ['last-30-days', '2027-01-11', '2026-12-13', '2027-01-11'],
    ['this-month', '2028-02-15', '2028-02-01', '2028-02-29'],
    ['this-month', '2026-12-31', '2026-12-01', '2026-12-31'],
    ['this-year', '2026-12-31', '2026-01-01', '2026-12-31'],
  ]) assert.deepEqual({...sumRange(period, today)}, {from, to}, period);
});

test('summary quarters include their first and last days', () => {
  for (const [from, to] of [
    ['2026-01-01', '2026-03-31'],
    ['2026-04-01', '2026-06-30'],
    ['2026-07-01', '2026-09-30'],
    ['2026-10-01', '2026-12-31'],
  ]) for (const today of [from, to]) assert.deepEqual({...sumRange('this-quarter', today)}, {from, to}, today);
});

test('summary dates are unresolved for non-presets', () => {
  for (const period of ['', 'custom', 'unknown', 'constructor']) assert.equal(sumRange(period, '2026-05-11'), null, period);
});

test('a date field defaults to the same workspace day as the calendar', () => {
  const now = Date.parse('2026-12-31T18:00:00Z');
  class FixedDate extends Date {
    static now() { return now; }
  }
  const forms = vm.createContext({
    Date: FixedDate,
    meta: {app: {timezone: '+08:00'}},
    ui: {input: props => props},
    localDT: () => '2026-12-31T18:00',
  });
  const fieldInput = 'function fieldInput(' + html.split('function fieldInput(')[1].split('\nfunction ')[0];
  vm.runInContext(source + '\n' + fieldInput, forms);
  const date = {type: 'date', default: 'today'};
  assert.equal(forms.fieldInput('starts_on', date, 'today', null).i.value, '2027-01-01');
  assert.equal(forms.fieldInput('starts_on', date, '2026-12-30', {id: 'entry'}).i.value, '2026-12-30');
});

test('compact weeks join consecutive days of one event but preserve overlaps and distinct events', () => {
  const {section, recordSource, recordDom} = require('./record-test-support.cjs');
  const ctx = vm.createContext({...recordDom(), fdef: () => ({type:'text'})});
  vm.runInContext([recordSource, source, section('function calendarBody(', '// Summaries use')].join('\n'), ctx);
  const from='2026-12-14', to='2026-12-20';
  const rows=[
    {id:'a',label:'A',day:from,end_day:'2026-12-18'},
    {id:'b',label:'B',day:'2026-12-16'},
    {id:'c',label:'C',day:'2026-12-19'},
  ];
  const cells = compact => {
    const parts=ctx.calendarBody({on:'Event'},{rows},{from,to,show:'week',compact});
    return parts.at(-1).querySelectorAll('td').map(cell => [cell.textContent,cell.colSpan || 1]);
  };
  assert.deepEqual(cells(true),[['A',2],['AB',1],['A',2],['C',1],['',1]]);
  assert.deepEqual(cells(false),[['A',1],['A',1],['AB',1],['A',1],['A',1],['C',1],['',1]]);
});


test('a chat card can show a failed tile followed by a readable result', () => {
  const page = fs.readFileSync(`${__dirname}/../crates/basewright-core/src/mcp/workspace.html`, 'utf8');
  const source = 'function report() {' + page.split('function report() {')[1].split('\nfunction ')[0];
  const lines = [];
  const screen = {name:'run_view',data:{layout:'dashboard',label:'Board',tiles:[
    {label:'History',error:{code:'too_many_records',message:'Too many records'}},
    {label:'Totals',result:{measures:[{name:'n'},{name:'secret',hidden:true}],group_by:['stage'],rows:[
      {stage:null,_other:true,_other_by:{stage:4},n:5,secret:12}
    ]}}
  ]}};
  const context = vm.createContext({screen,heading(){},pager(area,rows,draw){draw(rows); return {foot:{}};},el:()=>({append(){}}),view:{append(){}},
    row:(_,title,subtitle)=>lines.push([title,subtitle]),human:String,format:String});
  vm.runInContext(source+'\nreport();',context);
  assert.deepEqual(lines,[['Other','n 5']]);
});
