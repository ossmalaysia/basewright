'use strict';

const net = require('node:net');

for (const target of process.argv.slice(2)) {
  // `port:host:port`, or `port:/path` for a Unix socket
  const [listen, host, port] = target.split(':');
  const to = host.startsWith('/') ? { path: host } : { host, port: Number(port) };
  net.createServer(client => {
    const upstream = net.createConnection(to);
    const close = () => {
      client.destroy();
      upstream.destroy();
    };
    client.on('error', close);
    upstream.on('error', close);
    client.pipe(upstream).pipe(client);
  }).listen(Number(listen), '0.0.0.0');
}
