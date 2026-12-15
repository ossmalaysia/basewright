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
  }
});
