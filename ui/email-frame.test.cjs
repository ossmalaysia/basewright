const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const source = html.slice(html.indexOf('function emailFrame('), html.indexOf('// The first quote divider'));

test('email frame observes through insertion and disconnects after removal', () => {
  let notify, observed, disconnects = 0;
  const heights = new Map();
  const frame = {offsetHeight: 66, clientHeight: 64, style: {setProperty: (key, value) => heights.set(key, value)}};
  const measure = {isConnected: false, attachShadow: () => ({}), getBoundingClientRect: () => ({height: 100.5})};
  const emailFrame = vm.runInNewContext(`${source}\nemailFrame`, {
    ui: {el: (tag, className, children) => ({'email-frame': frame, 'email-measure': measure}[className] || {children})},
    $: () => ({content: {childNodes: []}}),
    CSSStyleSheet: class { replaceSync() {} },
    ResizeObserver: class {
      constructor(callback) { notify = callback; }
      observe(target) { observed = target; }
      disconnect() { disconnects++; }
    },
  });

  emailFrame('');
  assert.equal(observed, measure);
  notify();
  notify();
  assert.equal(disconnects, 0);
  assert.equal(heights.has('--email-height'), false);

  measure.isConnected = true;
  notify();
  assert.equal(heights.get('--email-height'), '103px');
  assert.equal(disconnects, 0);

  measure.isConnected = false;
  notify();
  assert.equal(disconnects, 1);
});
