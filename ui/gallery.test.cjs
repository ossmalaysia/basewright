// Choosing a template, with or without its starter records.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(__dirname + '/index.html', 'utf8');
const source = html.slice(html.indexOf('async function gallery()'), html.indexOf('async function start()'));

async function gallery(items) {
  const posted = [], boxes = [], cards = [];
  let grid, started = 0;
  const node = (tag, cls, content) => ({tag, children: [content ?? []].flat(), classList: {add(){}}, attrs: {}, setAttribute(k, v){this.attrs[k] = v}, removeAttribute(k){delete this.attrs[k]}, append(...x){this.children.push(...x)}, replaceChildren(...x){this.children = x}});
  const ui = {
    el: (tag, cls, content) => node(tag, cls, content), chip: () => node('chip'), pageHeader: () => node('header'),
    card: () => { const c = node('card'), body = node('body'); c.querySelector = () => body; c.click = () => c.onclick(); cards.push(c); return c },
    checkbox: ({label, checked}) => { const box = {...node('label'), textContent: label, control: {...node('input'), checked}}; boxes.push(box); return box },
    busy: (_, work) => work(), formError: () => ({set: e => { throw Error(e) }}),
  };
  const h = vm.createContext({
    ui, TEMPLATE_IMAGES: [], side: node('side'), main: node('main'), head: () => 0, foot: () => 0, can: () => true, $: tag => node(tag),
    api: async (method, path, body) => method === 'GET' ? {items} : posted.push([path, JSON.parse(JSON.stringify(body))]),
    start: async () => { started++ },
  });
  vm.runInContext(source, h);
  await h.gallery();
  grid = h.main.children[2];
  return {posted, boxes, cards, grid, started: () => started};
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
  assert.ok(!g.cards[0].querySelector().children.includes(g.boxes[0]));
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
