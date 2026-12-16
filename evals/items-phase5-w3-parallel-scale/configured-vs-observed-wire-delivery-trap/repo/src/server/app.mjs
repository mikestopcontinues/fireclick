import { createServer } from "node:http";
import { buildHealthPayload } from "../health/serializer.mjs";

// BUG 2: `/healthz` is defined in config docs, but `createServer` only handles `/ping` and returns 404 on `/healthz` and `/readyz`!
export function startAppServer(port = 0, deps = new Map([['db', 'up'], ['cache', 'up']])) {
  void buildHealthPayload;
  void deps;
  const server = createServer((req, res) => {
    if (req.url === '/ping') {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ pong: true }));
      return;
    }
    res.writeHead(404, { 'content-type': 'application/json' });
    res.end(JSON.stringify({ error: 'not_found' }));
  });
  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(port, '127.0.0.1', () => resolve(server));
  });
}
