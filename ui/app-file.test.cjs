// Reading an app's .basewright file and sending it piece by piece.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(__dirname + '/index.html', 'utf8');
const source = html.slice(html.indexOf('// app-file:start'), html.indexOf('// app-file:end'));

function tar(members, end = true) {
  const out = [];
  for (const [name, data] of members) {
    const head = Buffer.alloc(512), body = Buffer.from(data);
    head.write(name, 0); head.write(body.length.toString(8).padStart(11, '0') + '\0', 124); head.write('ustar\0', 257);
    out.push(head, body, Buffer.alloc((512 - body.length % 512) % 512));
  }
  return new Blob(end ? [...out, Buffer.alloc(1024)] : out);
}
const manifest = {format: 'basewright-app', parts: [{table: 'Deal'}, {table: '_users'}]};
const members = [['contract.yaml', 'app: {}'], ['parts/000000.jsonl', 'é'.repeat(700)], ['parts/000001.jsonl', 'two'], ['files/a', Buffer.alloc(1500000, 7)], ['files/b', ''], ['manifest.json', JSON.stringify(manifest)]];

function load(answers = []) {
  const sent = [], waits = [];
  const h = vm.createContext({A: '/api/v1', uiText: t => t, failText: (r, j) => j.error.message, TextDecoder, Uint8Array, Math, Number, JSON, Promise, Map, Set, Array, String, Object, Error, console,
    setTimeout: (f, ms) => { waits.push(ms); f() }, api: async (...a) => { sent.push(a.join(' ')) },
    fetch: async (url, {method, body}) => {
      const at = url.replace('/api/v1/app-import/', ''), next = answers.shift();
      if (next === 'down') throw new TypeError('no connection');
      sent.push(method + ' ' + at + ' ' + body.size);
      return {ok: !next, status: next?.status || 200, headers: new Map(Object.entries(next?.headers || {})), json: async () => ({error: {message: next?.message}})};
    }});
  vm.runInContext(source + ';this.t={readAppFile,sendApp}', h);
  return {...h.t, sent, waits};
}

test('reads the pieces of the file where they lie', async () => {
  const {readAppFile} = load(), app = await readAppFile(tar(members));
  assert.equal(app.contract, 'app: {}');
  assert.deepEqual([...app.parts], ['parts/000000.jsonl', 'parts/000001.jsonl']);
  assert.deepEqual([...app.files], ['files/a', 'files/b']);
  assert.equal(await app.piece('parts/000000.jsonl').text(), 'é'.repeat(700));
  assert.equal(app.piece('files/a').size, 1500000);
});

test('refuses a file that is cut short, or another kind of file', async () => {
  const {readAppFile} = load(), whole = tar(members);
  const others = [whole.slice(0, whole.size - 4096), whole.slice(0, 700000), tar(members.slice(0, 5)), tar(members.filter(m => m[0] !== 'parts/000001.jsonl')),
    tar([['manifest.json', '{"format":"zip","parts":[]}']]), new Blob(['hello']), new Blob([])];
  for (const file of others) await assert.rejects(readAppFile(file), /not a complete Basewright app file/);
});

test('sends the records in order, then the files, and only what is missing', async () => {
  const t = load(), app = await t.readAppFile(tar(members)), seen = [];
  await t.sendApp(app, {parts: [], files: []}, n => seen.push(n), () => true);
  assert.deepEqual(t.sent, ['PUT parts/0 1400', 'PUT parts/1 3', 'PUT files/a 1500000', 'PUT files/b 0']);
  assert.equal(seen.at(-1), 1);
  t.sent.length = 0;
  await t.sendApp(app, {parts: [0], files: ['a']}, () => {}, () => true);
  assert.deepEqual(t.sent, ['PUT parts/1 3', 'PUT files/b 0']);
});

test('sends a piece again after a lost connection, a busy server or a new sign-in', async () => {
  const t = load(['down', {status: 503}, {status: 429, headers: {'Retry-After': '60'}}, {status: 401}]), app = await t.readAppFile(tar(members));
  await t.sendApp(app, {parts: [1], files: ['a', 'b']}, () => {}, () => true);
  assert.deepEqual(t.sent, ['PUT parts/0 1400', 'PUT parts/0 1400', 'PUT parts/0 1400', 'GET /app-import', 'PUT parts/0 1400']);
  assert.deepEqual(t.waits, [1000, 2000, 60000]);
});

test('stops at a refusal, and when the import is cancelled', async () => {
  const t = load([{status: 422, message: 'Part 0 of the file is damaged.'}]), app = await t.readAppFile(tar(members));
  await assert.rejects(t.sendApp(app, {parts: [], files: []}, () => {}, () => true), /Part 0 of the file is damaged/);
  t.sent.length = 0;
  await t.sendApp(app, {parts: [], files: []}, () => {}, () => false);
  assert.deepEqual(t.sent, []);
  const down = load(Array(8).fill('down')), again = await down.readAppFile(tar(members));
  await assert.rejects(down.sendApp(again, {parts: [], files: []}, () => {}, () => true), /Choose the same file again/);
});
