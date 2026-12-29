const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const {section} = require('./record-test-support.cjs');
const catalogs = {'ms':require('./i18n/ms.json'),'zh-CN':require('./i18n/zh-CN.json')};

test('built-in and template dictionaries have matching keys and replacement slots', () => {
  const check = (ms,zh) => {
    assert.deepEqual(Object.keys(ms).sort(), Object.keys(zh).sort());
    const args = value => value.match(/\{[a-z]+\}/g) || [];
    for (const key of Object.keys(ms)) {
      for (const translated of [ms[key],zh[key]]) {
        assert.ok(translated.trim(), key);
        assert.deepEqual(args(translated),args(key));
      }
    }
  };
  check(catalogs.ms,catalogs['zh-CN']);
  for (const name of fs.readdirSync(__dirname+'/../templates')) {
    const path=__dirname+'/../templates/'+name+'/i18n/';
    if (fs.existsSync(path)) check(require(path+'ms.json'),require(path+'zh-CN.json'));
  }
});

test('each language falls back to original wording and treats interpolated text literally', () => {
  for (const [language,expected] of [['en','Settings'],['ms','Tetapan'],['zh-CN','设置']]) {
    const ctx = vm.createContext({language,catalogs});
    vm.runInContext(section('function uiText(', 'function languagePicker('),ctx);
    assert.equal(ctx.uiText('Settings'),expected);
    assert.equal(ctx.uiText('A new label'),'A new label');
    assert.equal(ctx.uiText('toString'),'toString');
    assert.ok(ctx.uiText('All {name}','$&').endsWith('$&'));
    const moved=ctx.uiText('Move {name} to {stage}?',{name:'{stage}',stage:'$&'});
    assert.ok(moved.includes('{stage}')&&moved.includes('$&'),moved);
  }
});

test('employee labels fall back independently to translated defaults', () => {
  for (const [language,singular,plural] of [
    ['en','Digital employee','Digital employees'],
    ['ms','Pekerja digital','Pekerja digital'],
    ['zh-CN','数字员工','数字员工'],
  ]) {
    const ctx = vm.createContext({language,catalogs,meta:{app:{title:'Workspace'}}});
    vm.runInContext(section('function uiText(', 'function languagePicker('),ctx);
    assert.equal(ctx.empLabel(),singular);
    assert.equal(ctx.empLabel(true),plural);
    assert.equal(ctx.empLabel(true,true),plural.toLowerCase());

    ctx.meta.app.labels = {employee:'workspace assistant'};
    assert.equal(ctx.empLabel(), 'workspace assistant');
    assert.equal(ctx.empLabel(true), plural);
    ctx.meta.app.labels = {employees:'Workspace assistants'};
    assert.equal(ctx.empLabel(), singular);
    assert.equal(ctx.empLabel(true), 'Workspace assistants');
  }
});

test('configured employee labels keep their wording and case inside translated copy', () => {
  const ctx = vm.createContext({language:'ms',catalogs,meta:{app:{labels:{employee:'Settings',employees:' Workspace assistants '}}}});
  vm.runInContext(section('function uiText(', 'function languagePicker('),ctx);
  assert.equal(ctx.empLabel(), 'Settings');
  assert.equal(ctx.uiText('Add {name}',ctx.empLabel(false,true)), 'Tambah Settings');
  assert.equal(ctx.empLabel(true), ' Workspace assistants ');

  ctx.language = 'en';
  ctx.meta.app.labels = {employee:'workspace assistant',employees:'Workspace assistants'};
  assert.equal(ctx.uiText('No {name} yet',ctx.empLabel(true,true)), 'No Workspace assistants yet');
  assert.equal(ctx.uiText('Your access does not include {name}.',ctx.empLabel(true,true)), 'Your access does not include Workspace assistants.');
});

test('a site can pass its language, and the one picked in the workspace wins', () => {
  const open = (address, stored = {}) => {
    const url = new URL(address, 'https://app.example.com'), saved = {...stored};
    const ctx = vm.createContext({URLSearchParams, location: url,
      ls: {get: key => saved[key] ?? null, set: (key, value) => {saved[key] = value}},
      history: {replaceState: (state, title, next) => {ctx.address = next}}});
    vm.runInContext([section('// site-language:start', '// site-language:end'),
      section('const languages=[', 'let locale='), 'globalThis.shown=language;'].join('\n'), ctx);
    return {shown: ctx.shown, address: ctx.address, saved};
  };
  const site = 'basewright.language.site', own = 'basewright.language';
  assert.deepEqual(open('/?lang=ms#/Tasks?q=a%2Bb'), {shown: 'ms', address: '/#/Tasks?q=a%2Bb', saved: {[site]: 'ms'}});
  assert.equal(open('/?a=1&lang=zh-CN&b=2').address, '/?a=1&b=2');
  assert.deepEqual(open('/#/Tasks', {[site]: 'zh-CN'}), {shown: 'zh-CN', address: undefined, saved: {[site]: 'zh-CN'}});
  assert.equal(open('/?lang=ms', {[site]: 'zh-CN'}).shown, 'ms');
  for (const picked of ['en', 'zh-CN']) assert.equal(open('/?lang=ms', {[own]: picked}).shown, picked);
  assert.deepEqual(open('/?lang=th', {[site]: 'ms'}), {shown: 'en', address: '/', saved: {[site]: 'th'}});
  for (const lang of ['', '%3Cb%3E', 'm', 'x'.repeat(5000)])
    assert.deepEqual(open('/?lang=' + lang, {[site]: 'ms'}), {shown: 'ms', address: '/', saved: {[site]: 'ms'}});
  assert.equal(open('/').shown, 'en');
});
