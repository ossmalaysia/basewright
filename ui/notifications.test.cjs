// Run with node --test ui/notifications.test.cjs.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const source = html.slice(html.indexOf('const NOTICE_PAGE='), html.indexOf('\n// The Files page'));
const openUrl = html.match(/^async function openUrl.*$/m)[0];

async function notifications(ids, extra = {}) {
  const location = {hash: '#/Notifications'};
  const notice = {ids, id: ids[0], count: ids.length, title: 'Notice', url: '#/Record/1', read_at: null,...extra};
  const posts = [], badges = [], errors = [];
  let finishRead, failRead, refreshes = 0, syncs = 0;
  const read = new Promise((resolve, reject) => { finishRead = resolve; failRead = reject; });
  function el(tag, cls = '', children = []) {
    return {tag, cls, children: Array.isArray(children) ? children : [], dataset: {}, isConnected: true,
      append(...nodes) {this.children.push(...nodes)}, replaceChildren(...nodes) {this.children = nodes}};
  }
  const main = el('main');
  const context = vm.createContext({uiText:key=>key, main, dirty: false, location, leaveOk: async () => true, go: hash => {location.hash = hash},
    screen: {active: () => location.hash === '#/Notifications', work: {request: () => refreshes++}},
    when: () => '', swipeAside() {}, livePageReady() {}, pushBox: async () => el('push'),
    paintCount: () => badges.push(context.unread), syncNotices: () => syncs++,
    ui: {el, card: ({body}) => el('card', '', body), pageHeader: () => el('header'), button: () => el('button'),
      formError: () => ({clear() {}, set: error => errors.push(error)}), chip: () => el('chip'), iconButton: () => el('button')},
    async api(method, path, body) {
      if (method === 'GET') return {items: [notice], unread: ids.length, read: 0, more: false};
      posts.push({method, path, body});
      return read;
    }
  });
  vm.runInContext(`${openUrl}\n${source}`, context);
  await context.notificationsPage();
  const link = main.children[2].children[0].children[0].children[0];
  return {location, posts, badges, errors, finishRead, failRead, refreshes: () => refreshes, syncs: () => syncs,
    click: () => link.onclick({preventDefault() {}})};
}

test('a grouped notification navigates while its single batch read is pending', async () => {
  const ids = Array.from({length: 17}, (_, i) => `n${i + 1}`);
  const page = await notifications(ids);
  page.click();
  await new Promise(setImmediate);
  assert.equal(page.location.hash, '#/Record/1');
  assert.deepEqual(JSON.parse(JSON.stringify(page.posts)), [{method: 'POST', path: '/notifications/read', body: {ids}}]);
  assert.deepEqual(page.badges, [17]);

  page.finishRead({unread: 0, read: 17});
  await new Promise(setImmediate);
  assert.deepEqual(page.badges, [17, 0]);
  assert.equal(page.syncs(), 1);
  assert.equal(page.refreshes(), 0);
});

test('a single notification still navigates when marking it read fails', async () => {
  const page = await notifications(['n/1']);
  page.click();
  page.failRead(new Error('offline'));
  await new Promise(setImmediate);
  assert.equal(page.location.hash, '#/Record/1');
  assert.deepEqual(page.posts, [{method: 'POST', path: '/notifications/n%2F1/read', body: undefined}]);
  assert.deepEqual(page.errors, []);
});

test('download notices navigate to the specific job even without a URL',async()=>{
  const page=await notifications(['d1'],{url:null,entity:'_download',record_id:'a/b'});
  page.click();
  await new Promise(setImmediate);
  assert.equal(page.location.hash,'#/Downloads/a%2Fb');
  page.finishRead({unread:0,read:1});
});
