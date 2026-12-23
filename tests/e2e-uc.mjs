// Two stand-in Unity Catalog workspaces, driven through the real DuckDB
// unity_catalog extension. Needs a build with embedded extensions:
//   UCNB_BIN=target/release/ucnb node tests/e2e-uc.mjs
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdtempSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const Arrow = createRequire(import.meta.url)('../ui/vendor/arrow.min.js');
const schemas = { sales: ['orders', 'refunds'], ops: ['events'] };

/** A workspace that lists schemas and tables and records who asked. */
async function workspace(name) {
  const seen = [];
  const server = createServer((req, res) => {
    const u = new URL(req.url, 'http://x');
    seen.push({ path: u.pathname, token: (req.headers.authorization || '').replace('Bearer ', '') });
    const send = (code, v) => { res.statusCode = code; res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(v)); };
    const catalog = u.searchParams.get('catalog_name');
    if (u.pathname === '/api/2.1/unity-catalog/schemas') {
      return send(200, { schemas: Object.keys(schemas).map((s) => ({ name: s, catalog_name: catalog, full_name: `${catalog}.${s}` })) });
    }
    if (u.pathname === '/api/2.1/unity-catalog/tables') {
      const s = u.searchParams.get('schema_name');
      return send(200, { tables: (schemas[s] || []).map((t) => ({
        name: t, catalog_name: catalog, schema_name: s, full_name: `${catalog}.${s}.${t}`, table_type: 'MANAGED',
        data_source_format: 'DELTA', table_id: `${name}-${s}-${t}`, storage_location: `s3://bucket-${name}/${s}/${t}`,
        columns: [
          { name: 'id', type_name: 'LONG', type_text: 'bigint', position: 0, nullable: true, type_json: '{"name":"id","type":"long","nullable":true,"metadata":{}}' },
          { name: `only_in_${name}`, type_name: 'STRING', type_text: 'string', position: 1, nullable: true, type_json: '{"name":"x","type":"string","nullable":true,"metadata":{}}' }] })) });
    }
    send(404, { error_code: 'NOT_FOUND', message: req.url });
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  const tokens = () => [...new Set(seen.filter((s) => s.token).map((s) => s.token))];
  const vends = () => seen.filter((s) => s.path.endsWith('/temporary-table-credentials')).map((s) => s.token);
  return { name, server, seen, tokens, vends, host: `http://127.0.0.1:${server.address().port}` };
}

const [prod, uat] = [await workspace('prod'), await workspace('uat')];
const dir = mkdtempSync(join(tmpdir(), 'ucnb-uc-'));
const cfg = join(dir, 'config.toml');
writeFileSync(cfg, `[server]\nport = 0\nnotebook_dir = "${dir}"\n`
  + `[workspaces.prod]\nhost = "${prod.host}"\ncatalogs = ["main"]\naws_region = "eu-west-2"\nprefix = "prod_"\n`
  + `[workspaces.uat]\nhost = "${uat.host}"\ncatalogs = ["main"]\naws_region = "eu-west-2"\nprefix = "uat_"\n`);
// HOME points nowhere so no real Databricks profile or token can leak in.
const env = { ...process.env, HOME: dir, XDG_CACHE_HOME: process.env.XDG_CACHE_HOME || join(dir, 'cache') };
const ucnb = spawn(process.env.UCNB_BIN, ['--config', cfg], { env, stdio: ['ignore', 'pipe', 'ignore'] });
const url = await new Promise((resolve, reject) => {
  let out = '';
  ucnb.stdout.on('data', (c) => { out += c; const m = out.match(/http:\/\/127\.0\.0\.1\S+/); if (m) resolve(new URL(m[0])); });
  ucnb.on('exit', (code) => reject(new Error(`ucnb exited early with ${code}`)));
});
const session = new URLSearchParams(url.hash.slice(1)).get('token');
const call = async (method, path, body) => {
  const res = await fetch(new URL(path, url.origin), {
    method, body: body && JSON.stringify(body),
    headers: { authorization: `Bearer ${session}`, 'content-type': 'application/json' },
  });
  if (res.headers.get('content-type')?.includes('arrow')) {
    return Arrow.tableFromIPC(new Uint8Array(await res.arrayBuffer())).toArray().map((r) => r.toJSON());
  }
  return res.json();
};
const read = (table) => call('POST', '/api/query', { sql: `SELECT * FROM ${table} LIMIT 1` });

try {
  const status = await call('GET', '/api/status');
  if (!status.embedded_extensions.includes('unity_catalog')) {
    console.log('e2e-uc skipped: this build embeds no extensions (run scripts/fetch-extensions.sh, then rebuild)');
    process.exit(0);
  }
  // Each workspace signs in with its own token and attaches offline.
  for (const [w, token] of [['prod', 'token-prod'], ['uat', 'token-uat']]) {
    const s = await call('POST', '/api/auth/connect', { workspace: w, token });
    assert.equal(s.workspaces.find((x) => x.name === w).auth_error, null, JSON.stringify(s));
  }
  assert.deepEqual(await call('GET', '/api/tree'), [['memory'], ['prod_main'], ['uat_main']]);
  assert.deepEqual(await call('GET', '/api/tree?catalog=prod_main&schema=sales&table=orders'), [['id', 'BIGINT'], ['only_in_prod', 'VARCHAR']]);
  assert.deepEqual(await call('GET', '/api/tree?catalog=uat_main&schema=sales&table=orders'), [['id', 'BIGINT'], ['only_in_uat', 'VARCHAR']]);

  // One statement spanning both workspaces.
  const both = await call('POST', '/api/query', { sql:
    "SELECT table_catalog AS c, count(*)::INT AS n FROM information_schema.tables WHERE table_catalog LIKE '%_main' GROUP BY 1 ORDER BY 1" });
  assert.deepEqual(both, [{ c: 'prod_main', n: 3 }, { c: 'uat_main', n: 3 }]);

  // Reading rows asks the right workspace for storage credentials.
  await read('uat_main.sales.orders');
  await read('prod_main.sales.orders');
  assert.deepEqual([prod.vends(), uat.vends()], [['token-prod'], ['token-uat']]);

  // After a token rotation the attached catalog must use the new token.
  await call('POST', '/api/auth/connect', { workspace: 'uat', token: 'token-uat-2' });
  await read('uat_main.sales.orders');
  await read('prod_main.sales.orders');
  assert.equal(uat.vends().at(-1), 'token-uat-2');
  assert.equal(prod.vends().at(-1), 'token-prod');

  // No workspace ever saw the other's token.
  assert.deepEqual(prod.tokens(), ['token-prod']);
  assert.deepEqual(uat.tokens(), ['token-uat', 'token-uat-2']);
  console.log('e2e-uc ok');
} finally {
  ucnb.kill();
  prod.server.close();
  uat.server.close();
}
