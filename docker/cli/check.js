'use strict';

// Run by Check in the same container a task gets: can it write its folders,
// reach the Basewright server, and reach the filtering proxy?
const fs = require('node:fs');
const net = require('node:net');

const [gateway, ...folders] = process.argv.slice(2);

// An answer, or a connection that stays open, means that something is listening.
// The relay closes the connection at once when it cannot reach the other side.
const reach = (port, request) => new Promise(resolve => {
  const socket = net.createConnection({ host: gateway, port }, () => socket.write(request));
  const done = ok => {
    socket.destroy();
    resolve(ok);
  };
  socket.setTimeout(3000, () => done(true));
  socket.on('data', () => done(true));
  socket.on('error', () => done(false));
  socket.on('close', () => done(false));
});

const main = async () => {
  for (const folder of folders) {
    const file = `${folder}/.basewright-check`;
    try {
      fs.writeFileSync(file, '');
      fs.unlinkSync(file);
    } catch {
      return 'folders';
    }
  }
  if (!await reach(8480, 'GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n')) return 'server';
  if (!await reach(3128, 'CONNECT example.com:443 HTTP/1.1\r\n\r\n')) return 'proxy';
  return 'ok';
};

main().then(result => {
  console.log(result);
  process.exit(result === 'ok' ? 0 : 1);
}).catch(error => {
  console.error(error);
  process.exit(1);
});
