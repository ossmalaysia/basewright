// Run with node --test ui/files.test.cjs. Choosing a file for a record, and sending it.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const {section, recordSource, recordDom} = require('./record-test-support.cjs');

function field(options) {
  const {$, document, main} = recordDom(), changes = [];
  const context = vm.createContext({$, document, main, ICONS: {}, File, uiText: (key, name) => name === undefined ? key : key.replace('{name}', () => name)});
  vm.runInContext([recordSource, section('function bytes(n)', '\n')].join('\n'), context);
  context.options = {...options, onChange: files => changes.push(Array.from(files, f => f.name))};
  const control = vm.runInContext('ui.fileInput(options)', context);
  main.append(control.el);
  const shown = name => control.el.querySelectorAll('.' + name).map(n => n.textContent);
  return {
    changes,
    hint: () => shown('field-hint')[0],
    refused: () => shown('field-error')[0],
    pick(...files) { control.input.files = files; control.input.onchange(); },
  };
}
const file = (name, type, size = 3) => new File([new Uint8Array(size)], name, {type});

test('a file field says what it takes in words people know', () => {
  assert.equal(field({accept: 'application/pdf,image/jpeg,image/png', maxMb: 5}).hint(), 'PDF, JPEG, PNG, up to 5 MB');
  assert.equal(field({accept: '.pdf,image/*'}).hint(), 'PDF, images');
  assert.equal(field({accept: '.ttf,.otf,font/ttf,font/otf'}).hint(), 'TTF, OTF');
  assert.equal(field({accept: '.basewright'}).hint(), '.basewright');
  assert.equal(field({accept: '.docx,.jpeg'}).hint(), 'DOCX, JPEG');
  assert.equal(field({maxMb: 25}).hint(), 'up to 25 MB');
});

test('a file of another kind, an empty one and one too large are refused when they are chosen', () => {
  const f = field({accept: '.pdf,image/*', maxMb: 1});
  f.pick(file('notes.docx', 'application/msword'));
  assert.equal(f.refused(), 'notes.docx is of another kind. Choose one of these: PDF, images.');
  f.pick(file('scan.pdf', 'application/pdf', 0));
  assert.equal(f.refused(), 'scan.pdf is empty.');
  f.pick(file('scan.pdf', 'application/pdf', 1048577));
  assert.equal(f.refused(), 'scan.pdf is too large. Choose a file of up to 1 MB.');
  assert.deepEqual(f.changes, []);
  f.pick(file('SCAN.PDF', '', 1048576));
  assert.equal(f.refused(), '');
  assert.deepEqual(f.changes, [['SCAN.PDF']]);
});

test('files chosen one after the other are all kept; a field for one file keeps the last', () => {
  const many = field({multiple: true, accept: 'image/*'}), one = field({accept: 'image/*'});
  for (const f of [many, one]) {
    f.pick(file('front.jpg', 'image/jpeg'));
    f.pick(file('back.jpg', 'image/jpeg'), file('notes.txt', 'text/plain'));
  }
  assert.deepEqual(many.changes.at(-1), ['front.jpg', 'back.jpg']);
  assert.match(many.refused(), /^notes\.txt is of another kind/);
  assert.deepEqual(one.changes.at(-1), ['back.jpg']);
});

test('a file goes the way of every request: offline words, and signing in again', async () => {
  const sent = [], answers = [];
  const context = vm.createContext({
    File, A: '/api/v1', language: 'en', me: {actor: 'mei'}, listCounts: new Map(), liveSignedOut: false, signing: null, live: null, offlineBanner: {},
    screenTiming: {start() {}, end() {}}, ui: {appBanner() {}}, signIn: async () => 'mei', liveVisibility() {}, syncOpenAppBanner() {},
    failText: () => 'refused',
    fetch: async (url, options) => { sent.push([url, options]); const answer = answers.shift(); if (!answer) throw new TypeError('Failed to fetch'); return answer; },
  });
  vm.runInContext(section('async function api(', 'const main=document') + section('function upload(', '\n'), context);
  context.file = file('发票.png', 'image/png');
  await assert.rejects(vm.runInContext('upload(file)', context), /^Error: You’re offline: this was not saved/);
  answers.push({status: 401, ok: false}, {status: 201, ok: true, json: async () => ({id: 'f1'})});
  assert.equal((await vm.runInContext('upload(file)', context)).id, 'f1');
  assert.equal(sent.length, 3);
  for (const [url, options] of sent) {
    assert.equal(url, '/api/v1/files');
    assert.equal(options.body, context.file);
    assert.equal(options.headers['Content-Type'], 'image/png');
    assert.equal(decodeURIComponent(options.headers['X-Filename']), '发票.png');
  }
});
