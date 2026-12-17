const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const {section} = require('./record-test-support.cjs');
const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const source = 'function fieldInput(' + html.split('function fieldInput(')[1].split('\nfunction ')[0];
function input(value, record, people, employee_names) {
  const context = vm.createContext({
    people, meta: {employee_names}, me: {actor: 'example-user'}, lazyOptions() {},
    ui: {select({options, value}) {
      return {control: {value: options.some(([id]) => id === value) ? value : '', options}};
    }},
  });
  vm.runInContext(section('const empName=', 'function rememberEmployeeLabel(') + source, context);
  return context.fieldInput('owner', {type: 'user', default: 'current_user'}, value, record).i;
}
test('editing preserves the literal current_user with unloaded or loaded people', () => {
  for (const people of [null, [], ['example-user'], ['current_user']]) {
    assert.equal(input('current_user', {id: 'existing'}, people).value, 'current_user');
  }
});
test('only new-record defaults resolve current_user', () => {
  assert.equal(input('current_user', null, null).value, 'example-user');
  assert.equal(input(null, null, ['example-user']).value, 'example-user');
  assert.equal(input(null, {id: 'existing'}, null).value, '');
});
test('assignee options keep account IDs and show named employees with their roles', () => {
  const control = input('helper', {id: 'existing'}, ['helper', 'another-user'], {
    helper: {display_name: 'Riley', title: 'Support Specialist'},
  });
  assert.equal(control.value, 'helper');
  assert.equal(control.options[0][1], 'Riley · Support Specialist');
  assert.equal(control.options[1][1], 'another-user');
});
