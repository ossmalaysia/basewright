'use strict';

const net = require('node:net');

for (const target of process.argv.slice(2)) {
  const [listen, host, port] = target.split(':');
  net.createServer(client => {
    const upstream = net.createConnection({ host, port: Number(port) });
    const close = () => {
      client.destroy();
      upstream.destroy();
    };
    client.on('error', close);
    upstream.on('error', close);
    client.pipe(upstream).pipe(client);
  }).listen(Number(listen), '0.0.0.0');
}
