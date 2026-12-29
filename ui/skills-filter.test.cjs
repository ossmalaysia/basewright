const {test} = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const {section, recordDom} = require('./record-test-support.cjs');

function setup(write) {
  const dom = recordDom();
  function Option(label,value) { return dom.$('option',{value},label); }
  const api = async (method, path, body) => {
    if (method === 'GET' && path === '/agents/providers/model/models') return {models: []};
    return write(method, path, body);
  };
  const context = vm.createContext({...dom, Option, api, meta: {}});
  vm.runInContext([
    "const catalogs={}, language='en', locale=undefined, overlays=[], me={actor:'manager'}, EMP_MODE={api:'API'}, ICONS={}; let uiId=0;",
    section('function uiText(', 'function languagePicker('),
    section('const ui={', '// Optional records/searchRecords'),
    section('function humanEnum(', '\n'),
    section('function keepFocus(', 'function livePageReady('),
    section('const EMP_EFFORT=', 'const empUsd='),
    section('function empChecks(', 'function providerDialog('),
    section('const empAddressKey=', 'function employeeJobDialog('),
    section('function employeeSkillsCard(', 'async function employeesPage('),
    'ui.dialog=({form,body,actions})=>{form.append(...body,...actions);document.body.append(form);return{close(){},result:Promise.resolve(null)}};',
  ].join('\n'), context);
  return context;
}

const skill = (id, name, status = 'PUBLISHED', description = '') => ({id, name, status, description, live:status === 'PUBLISHED'});
const linked = (id, name, replaces, status) => ({...skill(id, name, status), replaces});
const chain = [linked('1','review',null), linked('2','review-v2','1'), linked('3','review-v3','2'), linked('4','review-v4','3','DRAFT')];
const names = rows => Array.from(rows, row => row.name);
const invalidAccount = 'Account id: use 1-64 letters, numbers, - _ or . (no spaces)';
const takenAccount = 'That account id is already taken';

test('defaults to the status shared by the live skills, or All', () => {
  const {skillDefaultStatus} = setup();
  assert.equal(skillDefaultStatus(chain), 'PUBLISHED');
  assert.equal(skillDefaultStatus([chain[3]]), null);
  assert.equal(skillDefaultStatus([...chain, {...chain[3], live:true}]), null);
  assert.equal(skillDefaultStatus([{...chain[0], status:null}]), null);
});

test('applies latest-only within the status filter and follows version links', () => {
  const {skillLatest, skillView} = setup();
  assert.deepEqual(names(skillLatest(chain.slice(0,3))), ['review-v3']);
  assert.deepEqual(names(skillView(chain).rows), ['review-v4']);
  assert.deepEqual(names(skillView(chain,{status:'PUBLISHED'}).rows), ['review-v3']);
  assert.deepEqual(names(skillView(chain,{status:'PUBLISHED', latest:false}).rows), ['review','review-v2','review-v3']);
  assert.deepEqual(names(skillView(chain,{status:'DRAFT', latest:false}).rows), ['review-v4']);
  assert.equal(skillView(chain,{status:'RETIRED'}).total, 0);
});

test('uses numeric suffixes as versions only when version links are unavailable', () => {
  const {skillLatest} = setup();
  const records = [skill('a','review-v10'), skill('b','review'), skill('c','review-v9'), skill('d','sort')];
  assert.deepEqual(names(skillLatest(records)), ['review-v10','sort']);
  assert.deepEqual(names(skillLatest(records.map(s=>({...s,replaces:null})))), names(records));
});

test('the Skills phone card shows the name, status and description and links to the record', () => {
  const {employeeSkillsCard} = setup();
  const record = skill('quote review', 'review-v2', 'PUBLISHED',
    'Review <draft> quotes against https://example.test/' + 'long-reference'.repeat(20));
  const view = employeeSkillsCard({skills:[record], skill_entity:'Agent Skill', skill_states:[{value:'PUBLISHED',label:'Ready to use'}]});
  const card = view.querySelector('.table-phone-card-body');
  const href = '#/Agent%20Skill/quote%20review';
  assert.equal(card.tagName, 'A');
  assert.equal(card.getAttribute('href'), href);
  assert.equal(card.querySelector('.table-phone-card-title').textContent, record.name);
  assert.equal(card.querySelector('.table-phone-card-meta').textContent, record.description);
  assert.equal(card.querySelector('draft'), null);
  assert.equal(card.querySelector('.table-phone-card-sub'), null);
  const chip = card.querySelector('.chip');
  assert.equal(chip.textContent, 'Ready to use');
  assert.equal(chip.className, view.querySelector('table').querySelector('.chip').className);
  assert.ok(chip.querySelector('.chip-dot'));

  const row = view.querySelector('tbody').querySelector('tr');
  assert.equal(row.dataset.focusItem, href);
  const nameLink = row.querySelectorAll('a').find(link => link.textContent === record.name);
  assert.equal(nameLink.getAttribute('href'), href);
});

test('the card pages by ten and resets both controls to page one', async () => {
  const {employeeSkillsCard} = setup();
  const skills = [...chain, ...Array.from({length:20}, (_,i) => linked(`item-${i}`,`item-${i}`,null))];
  const view = employeeSkillsCard({skills, skill_entity:'Skill', skill_states:['DRAFT','PUBLISHED','RETIRED'].map(value=>({value,label:value}))});
  const table = view.querySelector('table');
  const phoneNames = () => view.querySelectorAll('.table-phone-card-title').map(title => title.textContent);
  const range = () => view.querySelector('.pager-range').textContent;
  const pagerButtons = () => view.querySelector('.pager').querySelectorAll('button');
  const buttons = view.querySelector('.segmented').querySelectorAll('button');
  const toggle = view.querySelector('.check');
  assert.match(range(), /1–10 of 21/);
  assert.equal(phoneNames()[0], 'review-v3');
  await pagerButtons()[1].click();
  assert.match(range(), /11–20 of 21/);
  assert.equal(phoneNames()[0], 'item-9');
  await pagerButtons()[1].click();
  assert.match(range(), /21–21 of 21/);
  assert.deepEqual(phoneNames(), ['item-19']);
  toggle.checked=false;
  toggle.dispatch('change');
  assert.match(range(), /1–10 of 23/);
  assert.deepEqual(phoneNames().slice(0,3), ['review','review-v2','review-v3']);
  await pagerButtons()[1].click();
  buttons[0].click();
  assert.match(range(), /1–10 of 24/);
  assert.equal(phoneNames()[3], 'review-v4');
  buttons[3].click();
  assert.match(table.textContent, /No skills match this filter\./);
  assert.deepEqual(phoneNames(), []);
  assert.equal(view.querySelector('table'), table);
  assert.equal(employeeSkillsCard({skills:[],skill_entity:'Skill',skill_states:[]}).querySelector('.segmented'), null);
});

test('picker offers only the latest live versions and keeps existing assignments', () => {
  const {empSkillPicker, skillPickerOptions} = setup();
  const records = [...chain, {...skill('5','classify','PUBLISHED','Sort by urgency'),replaces:null}];
  const options = skillPickerOptions(records);
  assert.deepEqual(names(options.offered), ['review-v3','classify']);
  assert.equal(options.assignment('review').suggestion, 'review-v3');
  assert.equal(options.assignment('review-v4').hint, 'not published');
  assert.equal(options.assignment('missing').hint, 'not found');

  const picker = empSkillPicker(records,['review','review-v4','missing']);
  const value = () => Array.from(picker.value());
  assert.deepEqual(value(), ['review','review-v4','missing']);
  const chips = picker.el.querySelector('.skill-chips');
  assert.match(chips.textContent, /review \(older version\)/);
  chips.querySelectorAll('button').find(button=>button.textContent==='Use review-v3').click();
  assert.deepEqual(value(), ['review-v3','review-v4','missing']);
  const search = picker.el.querySelector('input');
  search.value = 'URGENCY';
  search.dispatch('input');
  assert.match(picker.el.querySelector('.skill-matches').textContent, /classify/);
  search.dispatch('keydown',{key:'Enter'});
  assert.deepEqual(value(), ['review-v3','review-v4','missing','classify']);
  chips.querySelector('[aria-label=Remove missing]').click();
  assert.deepEqual(value(), ['review-v3','review-v4','classify']);
});

test('picker can suggest a live successor through retired records', () => {
  const {skillPickerOptions} = setup();
  const records = [linked('1','review',null,'RETIRED'), linked('2','review-v2','1','RETIRED'), chain[2]];
  assert.equal(skillPickerOptions(records).assignment('review').suggestion, 'review-v3');
  const fallback = [skill('1','review','RETIRED'),skill('3','review-v3')];
  assert.equal(skillPickerOptions(fallback).assignment('review').suggestion, 'review-v3');
});

test('account ids derive from a name and overrides mirror the server rule', () => {
  const {empAccountId, empAccountError} = setup();
  const taken = new Set(['review-lead']);
  assert.equal(empAccountId('  Review Lead! '), 'review-lead');
  assert.equal(empAccountId('--A._B / c--'), 'a._b-c');
  assert.equal(empAccountId('-- / ! --'), '');
  assert.equal(empAccountId('A'.repeat(70)), 'a'.repeat(64));
  assert.equal(empAccountId('A'.repeat(63)+'-b--'), 'a'.repeat(63)+'-');
  assert.equal(empAccountError('',taken), invalidAccount);
  assert.equal(empAccountError('review-lead',taken), takenAccount);
  assert.equal(empAccountError('Review Lead',taken), invalidAccount);
  assert.equal(empAccountError('A'.repeat(65),taken), invalidAccount);
  assert.equal(empAccountError('Review_Lead.2',taken), null);
});

test('Add employee saves the display name and shows account errors inline', async () => {
  const writes = [];
  const {employeeDialog, document} = setup((...args)=>{
    writes.push(args);
    const [code, message] = writes.length === 1 ? ['name_taken', takenAccount] : ['invalid_name', invalidAccount];
    return Promise.reject(Object.assign(new Error(message),{err:{code,field:'name'}}));
  });
  employeeDialog({people:['manager'], employees:[{name:'review-lead'}], roles:[], providers:[{name:'model',mode:'api'}], skills:[]});
  const form = document.body.querySelector('form');
  const [name, title, account] = form.querySelectorAll('input');
  const accountLine = form.querySelector('.emp-account-preview');
  const accountError = account.parentElement.querySelector('.field-error');
  const banner = form.querySelector('.banner');
  const submit = () => form.dispatch('submit');
  await submit();
  assert.match(title.parentElement.querySelector('.field-error').textContent, /Enter a job title/);
  title.value = 'Support Specialist';
  title.dispatch('input');
  assert.match(accountLine.textContent, /Account id: support-specialist/);
  name.value = 'Review Lead';
  name.dispatch('input');
  assert.match(accountLine.textContent, /Account id: review-lead/);
  await submit();
  assert.equal(accountError.textContent.trim(), takenAccount);
  assert.equal(writes.length, 0);
  name.value = 'Review Lead Two';
  name.dispatch('input');
  assert.equal(accountError.hidden, true);
  await submit();
  assert.ok(!accountLine.hidden);
  assert.equal(accountError.textContent.trim(), takenAccount);
  assert.equal(accountError.parentElement, accountLine.parentElement);
  assert.equal(banner.hidden, true);
  accountLine.querySelector('button').click();
  account.value = 'Review Lead';
  await submit();
  assert.equal(accountError.textContent.trim(), invalidAccount);
  assert.equal(writes.length, 1);
  account.value = 'review-lead-2';
  await submit();
  assert.deepEqual(writes[1].slice(0, 2), ['PUT', '/agents/employees/review-lead-2']);
  assert.equal(writes[1][2].display_name, 'Review Lead Two');
  assert.equal(writes[1][2].title, 'Support Specialist');
  assert.equal(accountError.textContent.trim(), invalidAccount);
  assert.equal(banner.hidden, true);
});

test('Edit employee shows the fixed account id and submits existing skill chips', async () => {
  const writes = [];
  const {employeeDialog, document} = setup((...args)=>writes.push(args));
  employeeDialog({people:['manager'], employees:[], roles:[], providers:[{name:'model',mode:'api'}], skills:chain},
    {name:'review-lead',title:'Review Lead',manager:'manager',provider:'model',skills:['review','missing']});
  const form = document.body.querySelector('form');
  const [name, title, account] = form.querySelectorAll('input');
  assert.equal(name.value, '');
  assert.equal(title.value, 'Review Lead');
  assert.equal(account.parentElement.querySelector('label').textContent, 'Account id');
  assert.equal(account.readOnly, true);
  assert.equal(account.value, 'review-lead');
  await form.dispatch('submit');
  assert.deepEqual(writes[0].slice(0, 2), ['PUT', '/agents/employees/review-lead']);
  assert.equal(writes[0][2].display_name, '');
  assert.deepEqual(Array.from(writes[0][2].skills), ['review','missing']);
});

test('the employee form offers connected mailboxes and can clear the assignment', async () => {
  const writes = [];
  const {employeeDialog, document} = setup((...args)=>writes.push(args));
  const overview = {people:['manager'], employees:[], roles:[], providers:[{name:'model',mode:'api'}], skills:[]};
  const old = {name:'review-lead',title:'Review Lead',manager:'manager',provider:'model',mailbox:'support@example.test'};

  employeeDialog(overview, old);
  const unconfiguredForm = document.body.querySelector('form');
  const missing = unconfiguredForm.querySelector('fieldset');
  assert.match(missing.textContent,/support@example.test · not set up for reading/);
  assert.equal(missing.querySelector('input').checked,true);
  await unconfiguredForm.dispatch('submit');
  assert.ok(!Object.hasOwn(writes[0][2],'mailbox'));
  assert.ok(!Object.hasOwn(writes[0][2],'mailboxes'));

  employeeDialog({...overview,mailboxes:['billing@example.test','support@example.test']}, old);
  const form = document.body.querySelectorAll('form')[1];
  const field = form.querySelector('fieldset');
  const boxes = field.querySelectorAll('input');
  assert.deepEqual(boxes.map(box=>box.value), ['billing@example.test','support@example.test']);
  assert.deepEqual(boxes.map(box=>box.checked), [false,true]);
  assert.equal(field.querySelector('.field-hint').textContent, 'It reads only mail that reached the ticked mailboxes. With none ticked, its roles decide which mail it sees.');
  boxes[1].checked = false;
  await form.dispatch('submit');
  assert.deepEqual(Array.from(writes[1][2].mailboxes), []);
  assert.ok(!Object.hasOwn(writes[1][2],'mailbox'));

  employeeDialog(overview);
  const add = document.body.querySelectorAll('form')[2];
  assert.ok(!add.querySelectorAll('legend').some(el=>el.textContent==='Reads from'));
  assert.ok(!add.querySelectorAll('button').some(el=>el.textContent==='Email settings'));
});

test('limits open on browser invalid events and server errors', async () => {
  const {employeeDialog,document} = setup(()=>{throw Object.assign(new Error('Too many steps'),{err:{field:'max_steps'}})});
  employeeDialog({people:['manager'],employees:[],roles:[],providers:[],skills:[]},{name:'sam',manager:'manager'});
  const form = document.body.querySelector('form');
  const fold = form.querySelector('details');
  assert.ok(!fold.open);
  const steps = fold.querySelector('input');
  steps.dispatch('invalid');
  assert.equal(fold.open,true);
  fold.open = false;
  await form.dispatch('submit');
  assert.equal(fold.open,true);
  assert.match(fold.textContent,/Too many steps/);
});
