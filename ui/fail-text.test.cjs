// Run with node --test ui/fail-text.test.cjs.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const {section} = require('./record-test-support.cjs');
const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const catalogs = {'ms':require('./i18n/ms.json'),'zh-CN':require('./i18n/zh-CN.json')};

const id = '3f2b8c1a-0d4e-4f6a-9b7c-1a2b3c4d5e6f';
const answer = (status, requestId) => ({status, statusText:'', headers:new Headers(requestId ? {'X-Request-Id':requestId} : {})});
function failText(language = 'en') {
  const ctx = vm.createContext({language, catalogs});
  vm.runInContext(section('function uiText(', 'function languagePicker('), ctx);
  vm.runInContext(html.split('// fail-text:start\n')[1].split('// fail-text:end')[0], ctx);
  return ctx.failText;
}

test('the server\'s own message is shown as it is', () => {
  const fail = failText();
  assert.equal(fail(answer(422, id), {error:{message:'Name is required.'}}), 'Name is required.');
  assert.equal(fail(answer(500), {error:{message:'Something broke.'}}), 'Something broke.');
});

test('an answer without a message never shows an empty error', () => {
  for (const language of ['en','ms','zh-CN']) {
    const fail = failText(language);
    for (const status of [400,403,404,413,500,502,503,522]) for (const body of [null, {}, [], 'text', {error:null}, {error:{message:''}}, {error:{message:7}}, {message:{}}])
      assert.ok(fail(answer(status), body).trim().length > 5, `${language} ${status} ${JSON.stringify(body)}`);
  }
  assert.equal(failText()(answer(502), null), 'Something went wrong on the server. Try again later.');
  assert.equal(failText()(answer(413), null), 'The server did not accept this. Reload the page and try again.');
  assert.notEqual(failText('ms')(answer(502), null), failText()(answer(502), null));
});

test('a message from a proxy in front is used, and the reference is said once', () => {
  const fail = failText();
  assert.equal(fail(answer(503), {message:'This app is closed.'}), 'This app is closed.');
  assert.equal(fail(answer(500, id), null), 'Something went wrong on the server. Try again later. Reference: 3f2b8c1a');
  assert.equal(fail(answer(503, id), {message:'Try again. Reference: 3f2b8c1a'}), 'Try again. Reference: 3f2b8c1a');
  assert.equal(fail(answer(404, id), {error:{message:'Not found.'}}), 'Not found.');
});

test('a field without a label is called what the form calls it', () => {
  const ctx = vm.createContext({language:'en', ftitle:(ent, field) => ent === 'LeaveRequest' && field === 'starts_on' ? 'Starts on' : field});
  vm.runInContext(section('function fieldFailText(', '// fail-text:end'), ctx);
  const text = message => ctx.fieldFailText('LeaveRequest', {field:'starts_on', message});
  assert.equal(text('`starts_on` is required'), 'Starts on is required');
  assert.equal(text('Give a reason'), 'Give a reason');
  assert.equal(text('`ends_on` must be after `starts_on`'), '`ends_on` must be after Starts on');
});

test('what a form says most often is said in the reader\'s language, with the name on the form', () => {
  const text = (language, code, message) => {
    const ctx = vm.createContext({language, catalogs, ftitle:() => ({en:'Deal name', ms:'Tajuk', 'zh-CN':'标题'})[language]});
    vm.runInContext(section('function uiText(', 'function languagePicker('), ctx);
    vm.runInContext(section('function fieldFailText(', '// fail-text:end'), ctx);
    return ctx.fieldFailText('Deal', {code, field:'title', message});
  };
  const said = [
    ['required', 'Deal name is required', 'Tajuk mesti diisi', '请填写标题'],
    ['invalid_number', 'Deal name must be a number', 'Tajuk mestilah nombor', '标题必须是数字'],
  ];
  for (const [code, en, ms, zh] of said) {
    assert.equal(text('en', code, en), en);
    assert.equal(text('ms', code, en), ms);
    assert.equal(text('zh-CN', code, en), zh);
  }
  // any other sentence stays as the server wrote it
  assert.equal(text('ms', 'required', 'Say what you want done'), 'Say what you want done');
  assert.equal(text('ms', 'invariant', 'A deal without a title is required'), 'A deal without a title is required');
});

test('no failed answer falls back to the empty status text', () => {
  assert.doesNotMatch(html, /\|\|\s*r\.statusText/);
});
