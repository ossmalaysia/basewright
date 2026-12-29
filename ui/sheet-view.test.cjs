// Run with node --test ui/sheet-view.test.cjs.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const zlib = require('node:zlib');
const vm = require('node:vm');
const {section} = require('./record-test-support.cjs');
const context = vm.createContext({locale: 'en-US', uiText: s => s, TextDecoder, Blob, DecompressionStream});
vm.runInContext(section('const isSheet=', 'function sheetXml('), context);
vm.runInContext(section('const xmlAll=', 'function sheetCell('), context);
vm.runInContext(section('function csvQuoted(', 'function sheetMerges('), context);
const isSheet = vm.runInContext('isSheet', context);

// a zip with one stored and one deflated entry, as an .xlsx holds them
function zip(files) {
  const locals = [], central = [];let offset = 0;
  for (const [name, text, deflate] of files) {
    const raw = Buffer.from(text), data = deflate ? zlib.deflateRawSync(raw) : raw, n = Buffer.from(name);
    const local = Buffer.alloc(30);local.writeUInt32LE(0x04034b50, 0);local.writeUInt16LE(deflate ? 8 : 0, 8);
    local.writeUInt32LE(data.length, 18);local.writeUInt32LE(raw.length, 22);local.writeUInt16LE(n.length, 26);
    const dir = Buffer.alloc(46);dir.writeUInt32LE(0x02014b50, 0);dir.writeUInt16LE(deflate ? 8 : 0, 10);
    dir.writeUInt32LE(data.length, 20);dir.writeUInt32LE(raw.length, 24);dir.writeUInt16LE(n.length, 28);dir.writeUInt32LE(offset, 42);
    locals.push(local, n, data);central.push(dir, n);offset += 30 + n.length + data.length;
  }
  const cd = Buffer.concat(central), end = Buffer.alloc(22);end.writeUInt32LE(0x06054b50, 0);
  end.writeUInt16LE(files.length, 8);end.writeUInt16LE(files.length, 10);end.writeUInt32LE(cd.length, 12);end.writeUInt32LE(offset, 16);
  return Buffer.concat([...locals, cd, end]);
}

test('knows a spreadsheet by its type or its name', () => {
  assert.ok(isSheet({name: 'RFQ.xlsx'}));
  assert.ok(isSheet({name: 'a.bin', mime: 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet'}));
  assert.ok(isSheet({name: 'list.CSV'}));
  assert.ok(!isSheet({name: 'old.xls'}));
  assert.ok(!isSheet({name: 'quote.pdf'}));
});

test('reads stored and deflated entries and refuses too much unzipped data', async () => {
  const z = context.unzip(zip([['a.xml', '<a/>', false], ['b.xml', 'x'.repeat(5000), true]]));
  assert.deepEqual(Array.from(z.names), ['a.xml', 'b.xml']);
  assert.equal(new TextDecoder().decode(await z.read('a.xml')), '<a/>');
  assert.equal((await z.read('b.xml')).length, 5000);
  assert.equal(await z.read('missing'), null);
  const small = context.unzip(zip([['b.xml', 'x'.repeat(5000), true]]), 1000);
  await assert.rejects(small.read('b.xml'), /too large/);
  assert.throws(() => context.unzip(Buffer.from('not a zip at all, just some text bytes')), /not a workbook/);
});

test('cell references and column letters', () => {
  assert.deepEqual(Array.from(context.cellRef('C12')), [11, 2]);
  assert.deepEqual(Array.from(context.cellRef('AA1')), [0, 26]);
  assert.equal(context.sheetColumn(0), 'A');assert.equal(context.sheetColumn(25), 'Z');assert.equal(context.sheetColumn(27), 'AB');
});

test('numbers show as their format does', () => {
  const f = context.sheetNumber;
  assert.equal(f(1234.5, 'General'), '1234.5');
  assert.equal(f(0.1 + 0.2, 'General'), '0.3');
  assert.equal(f(1234.5, '#,##0.00'), '1,234.50');
  assert.equal(f(-1234.5, '#,##0.00'), '-1,234.50');
  assert.equal(f(-1234.5, '#,##0.00;(#,##0.00)'), '(1,234.50)');
  assert.equal(f(0.125, '0.0%'), '12.5%');
  assert.equal(f(1500, '"RM"#,##0.00'), 'RM1,500.00');
  assert.equal(f(1500, '[$RM-43E]\\ #,##0.00'), 'RM 1,500.00');
  assert.equal(f(12345678, '#,##0,"K"'), '12,346K');
  assert.equal(f(46373, 'd mmm yyyy'), 'Dec 17, 2026');
  assert.equal(f(46373, 'yyyy-mm-dd'), 'Dec 17, 2026');
  assert.equal(f(0.75, 'h:mm'), '18:00');
  assert.equal(f(0.75, 'h:mm AM/PM'), '6:00 PM');
  assert.equal(f(1.5, '[h]:mm'), '36:00');
  assert.equal(f(12, '@'), '12');
});

test('digits fill every place of a format, with its zeros and its text', () => {
  const money = '_-"RM"* #,##0.00_-;-"RM"* #,##0.00_-;_-"RM"* "-"??_-;_-@_-';
  for (const [value, code, shown] of [
    [900101145678, '000000-00-0000', '900101-14-5678'], [10203045678, '000000-00-0000', '010203-04-5678'],
    [123456789, '000-0000000', '012-3456789'], [60123456789, '(###) ###-####', '(6012) 345-6789'],
    [1234, '00000', '01234'], [7, '"INV-"0000', 'INV-0007'], [-7, '0000', '-0007'], [7, '0,000', '0,007'],
    [0, money, ' RM - '], [1500, money, ' RM 1,500.00 '], [-1500, money, '-RM 1,500.00 '],
    [0, '#,##0;-#,##0;"-"', '-'], [0, '#,##0;-#,##0;', ''], [5, ';;;', ''],
    [0, '#', ''], [0.5, '#.00', '.50'], [0.5, '# ?/?', '0.5'], [-1.25, '# ??/??', '-1.25'],
    [2500000, '0.0,,"M"', '2.5M'], [12345678, '#,##0.0,', '12,345.7'], [0.285, '0%', '29%'], [1234, '0.00E+00', '1.23E+3'],
    [12345.678, '000-000.00', '012-345.68'], [12345678, '#,##0', '12,345,678'],
  ]) assert.equal(context.sheetNumber(value, code), shown, code);
});

test('reads a CSV with quotes, its own separator and a byte-order mark', () => {
  const [s] = context.readCsv('\uFEFFItem;Qty\n"Server, 2U";3\n"Say ""hi""";\n\n', 'RFQ.csv');
  assert.equal(s.name, 'RFQ');
  assert.equal(s.rowCount, 3);assert.equal(s.colCount, 2);
  assert.equal(s.rows[1][0].text, 'Server, 2U');assert.equal(s.rows[1][1].num, true);
  assert.equal(s.rows[2][0].text, 'Say "hi"');assert.equal(s.rows[2][1], undefined);
});

test('reads CRLF and lone CR line ends, and a quoted line break', () => {
  const [s] = context.readCsv('a,b\r\n"x\ny",2\rlast,3', 'f.csv');
  assert.equal(s.rowCount, 3);
  assert.equal(s.rows[1][0].text, 'x\ny');assert.equal(s.rows[2][0].text, 'last');
});
