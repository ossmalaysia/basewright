// Run from crates/basewright-worker with the Wrangler executable and a free port.
import assert from 'node:assert/strict';
import { createDecipheriv, createECDH, createPublicKey, hkdfSync, randomBytes, verify } from 'node:crypto';
import { createServer } from 'node:http';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';

const [, , wrangler, port = '8820'] = process.argv;
const addr = 'http://127.0.0.1:' + port;
const host = 'fcm.googleapis.com';
const subject = 'mailto:push@example.org';
const un64 = s => Buffer.from(s, 'base64url');
const b64 = bytes => bytes.toString('base64url');
const devices = new Map();
const posts = [];
let publicKey, failure;

function subscription(name) {
  const browser = createECDH('prime256v1');
  const keys = { p256dh: b64(browser.generateKeys()), auth: b64(randomBytes(16)) };
  devices.set(name, { browser, keys });
  return { endpoint: 'https://' + host + '/' + name, keys };
}

function open(headers, bytes, name) {
  assert.equal(headers.ttl, '86400');
  assert.equal(headers.topic, 'basewright-notice');
  assert.equal(headers.urgency, 'normal');
  assert.equal(headers['content-type'], 'application/octet-stream');
  assert.equal(headers['content-encoding'], 'aes128gcm');
  const [, jwt, k] = /^vapid t=([^,]+), k=(\S+)$/.exec(headers.authorization);
  assert.equal(k, publicKey);
  const [h, c, sig] = jwt.split('.');
  const point = un64(k);
  const key = createPublicKey({ format: 'jwk', key: {
    kty: 'EC', crv: 'P-256', x: b64(point.subarray(1, 33)), y: b64(point.subarray(33)),
  } });
  assert(verify('sha256', Buffer.from(h + '.' + c), { key, dsaEncoding: 'ieee-p1363' }, un64(sig)));
  assert.deepEqual(JSON.parse(un64(h)), { typ: 'JWT', alg: 'ES256' });
  const claims = JSON.parse(un64(c));
  assert.equal(claims.aud, 'https://' + host);
  assert.equal(claims.sub, subject);
  assert(Math.abs(claims.exp - Date.now() / 1000 - 12 * 3600) < 30);

  assert.equal(bytes.readUInt32BE(16), 4096);
  assert.equal(bytes[20], 65);
  const { browser, keys } = devices.get(name);
  const sender = bytes.subarray(21, 86);
  const info = Buffer.concat([Buffer.from('WebPush: info\0'), browser.getPublicKey(), sender]);
  const ikm = hkdfSync('sha256', browser.computeSecret(sender), un64(keys.auth), info, 32);
  const derive = (label, len) => hkdfSync('sha256', ikm, bytes.subarray(0, 16), 'Content-Encoding: ' + label + '\0', len);
  const aes = createDecipheriv('aes-128-gcm', derive('aes128gcm', 16), derive('nonce', 12));
  aes.setAuthTag(bytes.subarray(-16));
  const plain = Buffer.concat([aes.update(bytes.subarray(86, -16)), aes.final()]);
  assert.equal(plain.at(-1), 2);
  return JSON.parse(plain.subarray(0, -1));
}

const service = createServer(async (req, res) => {
  try {
    assert.equal(req.method, 'POST');
    const [, domain, name] = req.url.split('/');
    assert.equal(domain, host);
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const msg = open(req.headers, Buffer.concat(chunks), name);
    const status = msg.title === 'Gone' ? 410 :
      ['Read', 'Retry'].includes(msg.title) && !posts.some(p => p.id === msg.id) ? 503 : 201;
    posts.push({ ...msg, status, name, at: Date.now() });
    res.writeHead(status).end();
  } catch (err) {
    failure = err;
    res.writeHead(400).end();
  }
});
service.requestTimeout = 10000;
service.listen(Number(port) + 1, '127.0.0.1');
await once(service, 'listening', { signal: AbortSignal.timeout(5000) });

const dir = mkdtempSync(join(tmpdir(), 'worker-push-'));
const config = 'wrangler.push.toml';
const base = readFileSync('wrangler.toml', 'utf8').replace(/^\[build\]\n[^]*?\n\n/m, '');
let child;
async function until(check, ms = 8000) {
  const end = Date.now() + ms;
  do {
    if (failure) throw failure;
    if (await check()) return;
    await sleep(150);
  } while (Date.now() < end);
  assert.fail('Timed out waiting for ' + check);
}

async function start(off = false) {
  writeFileSync(config, base + `
[[r2_buckets]]
binding = "FILES"
bucket_name = "basewright-files-ci"

[vars]
BASEWRIGHT_SETUP_CODE = "PUSH-TEST"
BASEWRIGHT_PUSH_SUBJECT = "${subject}"
BASEWRIGHT_TEST_PUSH_URL = "http://127.0.0.1:${Number(port) + 1}"
${off ? 'BASEWRIGHT_PUSH = "off"' : ''}
`);
  child = spawn(wrangler, ['dev', '-c', config, '--port', port, '--inspector-port', String(Number(port) + 1000),
    '--ip', '127.0.0.1', '--persist-to', join(dir, off ? 'off' : 'on')],
    { detached: true, stdio: ['ignore', 'inherit', 'inherit'], env: { ...process.env, CI: '1', WRANGLER_SEND_METRICS: 'false' } });
  await until(async () => {
    assert.equal(child.exitCode, null);
    try {
      const r = await fetch(addr + '/healthz', { signal: AbortSignal.timeout(2000) });
      await r.text();
      return r.ok;
    } catch { return false; }
  }, 60000);
}

async function stop() {
  if (child?.pid && child.exitCode === null && !child.signalCode) {
    const exited = once(child, 'exit', { signal: AbortSignal.timeout(5000) });
    process.kill(-child.pid, 'SIGKILL');
    await exited;
  }
  child = undefined;
}

const cookies = new Map();
async function api(path, body, who = 'owner', expected) {
  const r = await fetch(addr + '/api/v1' + path, {
    method: body === undefined ? 'GET' : 'POST',
    headers: { 'Content-Type': 'application/json', Cookie: cookies.get(who) || '' },
    body: JSON.stringify(body), signal: AbortSignal.timeout(12000),
  });
  const data = await r.json();
  assert(expected ? r.status === expected : r.ok, path + ' ' + r.status + ' ' + JSON.stringify(data));
  if (path.startsWith('/auth/')) cookies.set(who, r.headers.get('set-cookie').split(';')[0]);
  return data;
}

const contract = `
app: { title: Notices, timezone: "+08:00" }
roles:
  manager: { title: Manager }
  reader: { title: Reader }
entities:
  Ticket:
    fields:
      label: { type: text, required: true }
      recipient: { type: user, required: true }
      other: { type: user, required: true }
    access:
      - { roles: [manager], allow: [all] }
      - { roles: [reader], allow: [read] }
automations:
  announce:
    run_as: manager
    when: { entity: Ticket, created: true }
    do:
      - notify: { to: [recipient, other], title: "{label}", body: "Ticket ready" }
`;
const key = (who = 'sam') => api('/push/key', undefined, who);
const list = async who => (await api('/notifications', undefined, who)).items;
const create = label => api('/records/Ticket', { label, recipient: 'sam', other: 'lee' });
const forTitle = title => posts.filter(p => p.title === title);
async function setup() {
  cookies.clear();
  await api('/auth/setup', { name: 'owner', password: 'correct horse battery', setup_code: 'PUSH-TEST' });
  await api('/workspace', { template: 'empty' });
  const change = await api('/changes', { contract, summary: 'Tickets' });
  await api('/changes/' + change.id + '/approve', {});
  for (const name of ['sam', 'lee']) {
    const login = { name, password: name + ' long password' };
    await api('/users', { ...login, role: 'use' });
    if (name === 'sam') await api('/users/sam/roles', { roles: ['reader'] });
    await api('/auth/login', login, name);
  }
}

try {
  await start();
  await setup();
  publicKey = (await key()).public_key;
  assert.equal(un64(publicKey).length, 65);
  const sam = subscription('sam');
  for (const endpoint of ['https://example.org/x', 'https://127.0.0.1/x']) {
    await api('/push/subscriptions', { ...sam, endpoint }, 'sam', 422);
  }
  for (const name of ['sam', 'lee', 'owner']) {
    await api('/push/subscriptions', name === 'sam' ? sam : subscription(name), name, 201);
  }
  const test = await api('/push/test', {}, 'sam');
  await until(() => posts.length > 0, 5000);
  assert.equal(posts[0].id, test.id);
  assert.equal(posts[0].title, 'Test notification');
  assert.equal(posts[0].status, 201);
  await create('Ready');
  await until(() => forTitle('Ready').length === 1);
  assert.equal(posts[1].body, 'Ticket ready');
  assert.equal((await list('lee')).length, 0);

  await create('Read');
  await until(() => forTitle('Read').length);
  const read = forTitle('Read')[0];
  assert.equal(read.status, 503);
  await api('/notifications/' + read.id + '/read', {}, 'sam');
  await create('Retry');
  await until(() => forTitle('Retry').length === 2, 90000);
  const [first, second] = forTitle('Retry');
  assert.equal(first.status, 503);
  assert.equal(second.status, 201);
  assert.equal(first.id, second.id);
  assert(second.at - first.at >= 58000);
  await create('Gone');
  await until(async () => (await key()).devices === 0);
  assert.equal(forTitle('Gone')[0].status, 410);
  assert.deepEqual(posts.map(p => p.title), ['Test notification', 'Ready', 'Read', 'Retry', 'Retry', 'Gone']);
  assert(posts.every(p => p.name === 'sam'));
  if (failure) throw failure;
  await stop();
  await start();
  assert.equal((await key()).public_key, publicKey);
  await api('/push/subscriptions', sam, 'sam', 201);
  const restarted = await api('/push/test', {}, 'sam');
  await until(() => posts.at(-1).id === restarted.id, 5000);
  assert.equal(posts.at(-1).name, 'sam');
  assert.equal(posts.at(-1).title, 'Test notification');
  assert.equal(posts.at(-1).status, 201);
  if (failure) throw failure;
  await stop();

  const count = posts.length;
  await start(true);
  await setup();
  assert.equal((await key()).public_key, null);
  await api('/push/subscriptions', sam, 'sam', 501);
  await api('/push/test', {}, 'sam', 501);
  await create('Listed');
  await until(async () => (await list('sam')).some(n => n.title === 'Listed'));
  await sleep(1200);
  if (failure) throw failure;
  assert.equal(posts.length, count);
  console.log('Worker Web Push passed');
} finally {
  await stop();
  service.close();
  service.closeAllConnections();
  rmSync(config, { force: true });
  rmSync(dir, { force: true, recursive: true });
}
