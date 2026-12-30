// Related records without a browser. Run: node --test ui/related-labels.test.cjs
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const source = ['etitle', 'ftitle', 'fdef', 'lab', 'fmt', 'relatedSections'].map(name => {
  const start = `function ${name}(`;
  return start + html.split(start)[1].split('\nfunction ')[0];
}).join('\n');

function node(tag, className, content, attrs) {
  const el = {
    tag, className, attrs, children: [], parentNode: null,
    get isConnected() { return this.tag === 'main' || !!this.parentNode?.isConnected; },
    append(...nodes) {
      for (const child of nodes.flat()) {
        if (child == null) continue;
        if (typeof child === 'object') child.parentNode = this;
        this.children.push(child);
      }
    },
    replaceChildren(...nodes) {
      for (const child of this.children) if (typeof child === 'object') child.parentNode = null;
      this.children.length = 0;
      this.append(...nodes);
    },
  };
  el.append(content);
  return el;
}

test('related sections merge labels before rendering ref cells and timeline titles', async () => {
  const secs = [
    ['unavailable', {title: 'Unavailable', kind: 'list', entity: 'Order', via: 'account'}],
    ['story', {title: 'Story', kind: 'timeline', timeline: [
      {entity: 'Order', via: 'account', at: 'placed_on', title: 'buyer'},
    ]}],
    ['orders', {title: 'Orders', kind: 'list', entity: 'Order', via: 'account'}],
  ];
  // the server's shape: each section carries its own _labels, the reply itself has none
  const reply = {
    entity: 'Account', id: 'a1', sections: [
      {
        name: 'unavailable', title: 'Unavailable', kind: 'list',
        error: {code: 'too_many_records', message: 'Too many records'},
      },
      {
        name: 'story', title: 'Story', kind: 'timeline', sources: ['Order'],
        items: [{entity: 'Order', id: 'o1', at: '2026-12-11', title: 'p1'}],
        total: 1, left_out: 0,
      },
      {
        name: 'orders', title: 'Orders', kind: 'list',
        entity: 'Order', via: 'account', sort: '-created_at',
        items: [{id: 'o1', account: 'a1', number: 'ORD-1', buyer: 'p1', placed_on: '2026-12-11'}],
        total: 1,
        _labels: {Account: {a1: 'Harbour Foods'}, Order: {o1: 'ORD-1'}, Person: {p1: 'Ava Tan'}},
      },
    ],
  };
  let buyerCell, timelineTitle, bannerText;
  const context = vm.createContext({
    meta: {entities: {Order: {
      list: ['number', 'buyer'],
      fields: {
        number: {type: 'text'},
        account: {type: 'ref', entity: 'Account'},
        buyer: {type: 'ref', entity: 'Person'},
        placed_on: {type: 'date'},
      },
    }}},
    labs: {},
    refs: {},
    day: value => value,
    async api(method, path) {
      assert.equal(method, 'GET');
      assert.equal(path, '/records/Account/a1/related');
      return reply;
    },
    ui: {
      el: node,
      skeleton: node,
      card: node,
      loadMore: node,
      banner({text}) {
        bannerText = text;
        return node();
      },
      listItem({title}) {
        timelineTitle = title;
        return node();
      },
      table({columns, rows, cell}) {
        buyerCell = cell(rows[0], columns.find(column => column.key === 'buyer'));
        return {el: node()};
      },
    },
  });
  vm.runInContext(source, context);

  const related = context.relatedSections('Account', 'a1', secs, false);
  node('main').append(related.el);
  assert.equal(await related.load(), true);
  assert.equal(buyerCell, 'Ava Tan');
  assert.equal(timelineTitle, 'Ava Tan');
  assert.equal(bannerText, 'Too many records');
});

const relatedList = title => ({title, kind: 'list', entity: 'Order', via: 'account'});
const emptyDefs = [
  ['contacts', relatedList('Contacts')],
  ['story', {title: 'Story', kind: 'timeline', timeline: []}],
];
const emptyReply = [
  {name: 'contacts', kind: 'list', items: [], total: 0},
  {name: 'story', kind: 'timeline', items: []},
];

function mountRelated(secs, reply, nested = false) {
  const context = vm.createContext({
    meta: {entities: {Order: {fields: {number: {type: 'text'}}}}},
    labs: {},
    api: () => Promise.resolve(reply),
    uiText: text => text,
    ui: {
      el: node,
      card: ({body, ...attrs}) => node('section', 'card', body, attrs),
      skeleton: attrs => node('div', 'skeleton', [], attrs),
      table: () => ({el: node('table')}),
      banner: attrs => node('div', 'banner', [], attrs),
    },
  });
  vm.runInContext(source, context);
  const probes = [], related = context.relatedSections('Account', 'a1', secs, nested, probes);
  node('main').append(related.el);
  return {...related, probes};
}

test('only filled and errored related sections get cards, in contract order', async () => {
  const reply = {sections: [
    {name: 'failed', kind: 'list', total: 0, error: {message: 'Too many records'}},
    ...emptyReply,
    {name: 'orders', kind: 'list', items: [{id: 'o1', number: 'ORD-1'}]},
  ]};
  const {el, load} = mountRelated([
    emptyDefs[0], ['orders', relatedList('Orders')], emptyDefs[1],
    ['failed', relatedList('Unavailable')], ['missing', relatedList('Missing')],
  ], reply);

  assert.equal(await load(), true);
  assert.deepEqual(el.children.map(card => card.attrs.title), ['Orders', 'Unavailable']);
  assert.equal(el.children[0].children[0].children[0].tag, 'table');
  const banner = el.children[1].children[0].children[0];
  assert.equal(banner.attrs.tone, 'danger');
  assert.equal(banner.attrs.text, 'Too many records');
});

test('related shows one untitled loading card, then an empty block with an active probe', async () => {
  let resolve;
  const promise = new Promise(done => { resolve = done; });
  const {el, load, probes} = mountRelated(emptyDefs, promise);
  const pending = load();

  assert.equal(el.children.length, 1);
  const [card] = el.children;
  assert.equal(card.className, 'card');
  assert.equal(card.attrs.title, undefined);
  assert.equal(card.attrs.full, true);
  assert.equal(card.children[0].className, 'skeleton');
  assert.equal(card.children[0].attrs.lines, 3);

  const reply = {sections: emptyReply};
  resolve(reply);
  assert.equal(await pending, true);
  assert.deepEqual(el.children, []);
  assert.equal(el.isConnected, true);
  assert.equal(probes.length, 1);
  assert.equal(probes[0].data, reply);
  assert.equal(probes[0].active(), true);
});

test('an empty nested related block shows its fallback line', async () => {
  const {el, load} = mountRelated(emptyDefs, {sections: emptyReply}, true);

  assert.equal(await load(), true);
  assert.equal(el.children.length, 1);
  assert.equal(el.children[0].tag, 'p');
  assert.deepEqual(el.children[0].children, ['Nothing related to show.']);
});
