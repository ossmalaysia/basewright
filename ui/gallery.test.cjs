// Choosing a ready-made app, with or without its starter records.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(__dirname + '/index.html', 'utf8');
const source = 'let firstAppVisit=null;' + html.slice(html.indexOf('async function readyMade()'), html.indexOf('// Shown once after the first version went live'));

async function gallery(items) {
  const posted = [], boxes = [], cards = [], plain = [];
  let started = 0;
  const node = (tag, cls, content) => ({tag, children: [content ?? []].flat(), classList: {add(){}}, attrs: {}, setAttribute(k, v){this.attrs[k] = v}, removeAttribute(k){delete this.attrs[k]}, append(...x){this.children.push(...x)}, replaceChildren(...x){this.children = x}});
  const ui = {
    el: (tag, cls, content) => { const e = node(tag, cls, content); if (tag === 'button') cards.push(e); return e },
    button: ({label, onClick}) => { const b = {...node('button'), textContent: label, onclick: onClick}; plain.push(b); return b },
    checkbox: ({label, checked}) => { const box = {...node('label'), textContent: label, control: {...node('input'), checked}}; boxes.push(box); return box },
    busy: (_, work) => work(), formError: () => ({set: e => { throw Error(e) }, clear() {}}),
  };
  const h = vm.createContext({
    ui, TEMPLATE_IMAGES: [], $: tag => node(tag), uiText: (text, name) => text.replace('{name}', name),
    api: async (method, path, body) => method === 'GET' ? {items} : posted.push([path, JSON.parse(JSON.stringify(body))]),
    start: async () => { started++ },
  });
  vm.runInContext(source, h);
  const [, , grid] = await h.readyMade();
  return {posted, boxes, cards, plain, grid, started: () => started};
}

const accounting = {id: 'accounting', title: 'Accounting', entities: ['Account'], starter: {title: 'Chart of accounts and tax codes', records: 58}};
const crm = {id: 'crm', title: 'CRM', entities: ['Company'], starter: null};

test('a template with starter records loads them unless the box is cleared', async () => {
  const g = await gallery([accounting, crm]);
  assert.deepEqual(g.boxes.map(b => [b.textContent, b.control.checked]), [['Start with: Chart of accounts and tax codes (58 records)', true]]);
  await g.cards[0].onclick();
  g.boxes[0].control.checked = false;
  await g.cards[0].onclick();
  await g.cards[1].onclick();
  assert.deepEqual(g.posted, [
    ['/workspace', {template: 'accounting', starter: true}],
    ['/workspace', {template: 'accounting'}],
    ['/workspace', {template: 'crm'}],
  ]);
  assert.equal(g.started(), 3);
});

test('the box is beside the card, so ticking it does not choose the template', async () => {
  const g = await gallery([accounting, crm]);
  assert.deepEqual(g.grid.children[0].children, [g.cards[0], g.boxes[0]]);
  assert.ok(!g.cards[0].children.includes(g.boxes[0]));
  assert.equal(g.grid.children[1], g.cards[1]);
});

test('a screen reader hears which template the box is for, and what choosing the card loads', async () => {
  const {cards: [card], boxes: [box]} = await gallery([accounting]);
  assert.equal(box.control.attrs['aria-label'], 'Start with: Chart of accounts and tax codes (58 records), Accounting');
  assert.equal(card.attrs['aria-describedby'], box.id);
  box.control.checked = false;
  box.control.onchange();
  assert.equal(card.attrs['aria-describedby'], undefined);
});

test('an empty app is offered below the ready-made ones, not among them', async () => {
  const g = await gallery([accounting, {id: 'empty', title: 'Empty', empty: true, entities: []}]);
  assert.equal(g.cards.length, 1);
  assert.equal(g.plain[0].textContent, 'Start with an empty app');
  await g.plain[0].onclick();
  assert.deepEqual(g.posted, [['/workspace', {template: 'empty'}]]);
});
